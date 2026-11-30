//! Community plugin browser: state, index fetching/caching, search input, and
//! download-then-install. Pure index data/query logic lives in
//! [`crate::community_index`]; this module holds gpui state and network/file I/O.

use std::future::Future;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context as _};
use futures::{io::AsyncReadExt as _, FutureExt as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{AppContext, BackgroundExecutor, Context, Entity, Subscription, Window};
use http_client::{AsyncBody, HttpClient};
use lumia_core::SettingsGroup;
use semver::Version;
use sha2::{Digest, Sha256};

use crate::app::LumiaApp;
pub(crate) use crate::community_index::CommunityAction;
use crate::community_index::{
    best_compatible_artifact_for_host, community_action_for_plugin, incompatible_plugin_message,
    load_cached_index, matches_query, parse_index, plugin_downloads_dir, save_cached_index,
    validate_community_artifact_url, CommunityIndex, CommunityPlugin,
};
use crate::community_text::{tr_community, CommunityTextKey};
use crate::persistence::create_private_staging_file;

const COMMUNITY_INDEX_URL: &str =
    "https://raw.githubusercontent.com/iFence/awesome-lumia-plugin/main/plugins.json";
const MAX_COMMUNITY_INDEX_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PACKAGE_DOWNLOAD_BYTES: u64 = 128 * 1024 * 1024;
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CommunityTab {
    #[default]
    Community,
    Installed,
}

#[derive(Debug, Clone, Default)]
pub(crate) enum CommunityStatus {
    #[default]
    Idle,
    Loading,
    Loaded,
    Downloading {
        plugin_id: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Error(String),
}

impl CommunityStatus {
    pub(crate) fn is_busy(&self) -> bool {
        matches!(
            self,
            CommunityStatus::Loading | CommunityStatus::Downloading { .. }
        )
    }
}

#[derive(Default)]
pub(crate) struct CommunityPluginsState {
    pub(crate) index: Option<Arc<CommunityIndex>>,
    pub(crate) search_query: String,
    pub(crate) status: CommunityStatus,
    pub(crate) active_tab: CommunityTab,
    pub(crate) search_input: Option<Entity<InputState>>,
    pub(crate) search_input_subscription: Option<Subscription>,
    pub(crate) generation: u64,
}

impl CommunityPluginsState {
    fn begin_load(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.status = CommunityStatus::Loading;
        self.generation
    }

    fn is_current(&self, generation: u64) -> bool {
        self.generation == generation
    }
}

impl LumiaApp {
    fn community_browser_visible(&self) -> bool {
        self.ui.show_settings_panel
            && matches!(self.ui.active_settings_group, SettingsGroup::Plugins)
    }

    pub(crate) fn sync_community_search_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.community_browser_visible() {
            if self.community_plugins.search_input.is_none() {
                let placeholder = tr_community(
                    self.settings.language,
                    CommunityTextKey::CommunitySearchPlaceholder,
                )
                .to_string();
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
                let subscription =
                    cx.subscribe_in(&input, window, Self::handle_community_search_input);
                self.community_plugins.search_input = Some(input);
                self.community_plugins.search_input_subscription = Some(subscription);
            }
        } else if self.community_plugins.search_input.is_some() {
            self.community_plugins.search_input = None;
            self.community_plugins.search_input_subscription = None;
        }
    }

    fn handle_community_search_input(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(event, InputEvent::Change) {
            return;
        }
        self.community_plugins.search_query = input.read(cx).value().to_string();
        cx.notify();
    }

    pub(crate) fn load_community_index(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.community_plugins.status.is_busy() {
            return;
        }
        if self.community_plugins.index.is_none() {
            self.community_plugins.index = load_cached_index();
        }
        let generation = self.community_plugins.begin_load();
        cx.notify();

        let client = crate::bootstrap::http_client(cx);
        let bg = cx.background_executor().clone();
        let task_bg = bg.clone();
        let handle = self.self_handle.clone();
        let task = bg.spawn(async move {
            let index = fetch_index(&client, &task_bg).await?;
            save_cached_index(&index);
            Ok::<_, anyhow::Error>(index)
        });
        cx.spawn(async move |_this, cx| {
            let result = task.await;
            let _ = handle.update(cx, |this, cx| {
                if !this.community_plugins.is_current(generation) {
                    return;
                }
                match result {
                    Ok(index) => {
                        this.community_plugins.index = Some(Arc::new(index));
                        this.community_plugins.status = CommunityStatus::Loaded;
                    }
                    Err(error) => {
                        this.community_plugins.status = if manual {
                            CommunityStatus::Error(format!("{error:#}"))
                        } else if this.community_plugins.index.is_some() {
                            CommunityStatus::Loaded
                        } else {
                            CommunityStatus::Idle
                        };
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn refresh_community_index(&mut self, cx: &mut Context<Self>) {
        self.load_community_index(true, cx);
    }

    pub(crate) fn set_community_tab(&mut self, tab: CommunityTab, cx: &mut Context<Self>) {
        self.community_plugins.active_tab = tab;
        cx.notify();
    }

    pub(crate) fn install_community_plugin(&mut self, plugin_id: String, cx: &mut Context<Self>) {
        if self.community_plugins.status.is_busy() || self.plugin_management.status.is_busy() {
            return;
        }
        let Some(index) = self.community_plugins.index.clone() else {
            return;
        };
        let Some(plugin) = index.plugins.iter().find(|plugin| plugin.id == plugin_id) else {
            return;
        };
        let current =
            Version::parse(env!("CARGO_PKG_VERSION")).expect("CARGO_PKG_VERSION is valid semver");
        let Some((_version, artifact)) = best_compatible_artifact_for_host(plugin, &current) else {
            let message = incompatible_plugin_message(self.settings.language, plugin);
            self.community_plugins.status = CommunityStatus::Error(message);
            cx.notify();
            return;
        };
        if let Err(error) = validate_community_artifact_url(&artifact.url) {
            self.community_plugins.status = CommunityStatus::Error(format!("{error:#}"));
            cx.notify();
            return;
        }
        if artifact.size > MAX_PACKAGE_DOWNLOAD_BYTES {
            self.community_plugins.status = CommunityStatus::Error(format!(
                "package exceeds the {} MiB download limit",
                MAX_PACKAGE_DOWNLOAD_BYTES / 1024 / 1024
            ));
            cx.notify();
            return;
        }

        let client = crate::bootstrap::http_client(cx);
        let bg = cx.background_executor().clone();
        let task_bg = bg.clone();
        let handle = self.self_handle.clone();
        let (url, sha256, size) = (artifact.url.clone(), artifact.sha256.clone(), artifact.size);
        let download_id = plugin.id.clone();
        let total_bytes = (size > 0).then_some(size);
        self.community_plugins.status = CommunityStatus::Downloading {
            plugin_id: download_id.clone(),
            downloaded_bytes: 0,
            total_bytes,
        };
        cx.notify();

        let (progress_tx, progress_rx) = async_channel::bounded::<u64>(4);
        let download_task = bg.spawn(async move {
            download_verified_package(&client, &task_bg, &url, &sha256, size, &progress_tx).await
        });

        cx.spawn(async move |_this, cx| {
            while let Ok(downloaded) = progress_rx.recv().await {
                let _ = handle.update(cx, |this, cx| {
                    if let CommunityStatus::Downloading { .. } = this.community_plugins.status {
                        this.community_plugins.status = CommunityStatus::Downloading {
                            plugin_id: download_id.clone(),
                            downloaded_bytes: downloaded,
                            total_bytes,
                        };
                        cx.notify();
                    }
                });
            }
            let result = download_task.await;
            let _ = handle.update(cx, |this, cx| match result {
                Ok((run_dir, path)) => {
                    this.community_plugins.status = CommunityStatus::Loaded;
                    this.community_plugins.active_tab = CommunityTab::Installed;
                    this.inspect_downloaded_plugin_package(path, run_dir, cx);
                }
                Err(error) => {
                    this.community_plugins.status = CommunityStatus::Error(format!("{error:#}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn community_search_results(&self) -> Vec<(&CommunityPlugin, CommunityAction)> {
        let Some(index) = self.community_plugins.index.as_ref() else {
            return Vec::new();
        };
        let query = self.community_plugins.search_query.clone();
        let current =
            Version::parse(env!("CARGO_PKG_VERSION")).expect("CARGO_PKG_VERSION is valid semver");
        let mut results: Vec<&CommunityPlugin> = index
            .plugins
            .iter()
            .filter(|plugin| matches_query(plugin, &query))
            .collect();
        results.sort_by(|left, right| left.name.cmp(&right.name));
        results
            .into_iter()
            .map(|plugin| {
                let installed = self
                    .plugin_management
                    .installed
                    .iter()
                    .find(|managed| managed.id == plugin.id)
                    .map(|managed| managed.version.as_str());
                (
                    plugin,
                    community_action_for_plugin(plugin, installed, &current),
                )
            })
            .collect()
    }
}

async fn with_timeout<T>(
    exec: &BackgroundExecutor,
    label: &str,
    future: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let (fut, timer) = (future.fuse(), exec.timer(HTTP_READ_TIMEOUT).fuse());
    futures::pin_mut!(fut, timer);
    futures::select! {
        res = fut => res,
        _ = timer => bail!("{label} timed out after {}s", HTTP_READ_TIMEOUT.as_secs()),
    }
}

async fn stream_http_bounded(
    client: &Arc<dyn HttpClient>,
    exec: &BackgroundExecutor,
    url: &str,
    max_bytes: u64,
    label: &str,
    mut on_chunk: impl FnMut(&[u8], u64) -> anyhow::Result<()>,
) -> anyhow::Result<u64> {
    let req = client.get(url, AsyncBody::from(()), true);
    let response = with_timeout(exec, label, req).await?;
    ensure!(
        response.status().is_success(),
        "http status {}",
        response.status()
    );
    let (_parts, mut body) = response.into_parts();
    let (mut total, mut buffer) = (0_u64, [0_u8; 16 * 1024]);
    loop {
        let n = with_timeout(exec, label, async {
            body.read(&mut buffer).await.map_err(anyhow::Error::from)
        })
        .await?;
        if n == 0 {
            return Ok(total);
        }
        total = total.checked_add(n as u64).context("size overflow")?;
        ensure!(total <= max_bytes, "{label} exceeds {max_bytes} bytes");
        on_chunk(&buffer[..n], total)?;
    }
}

async fn download_verified_package(
    client: &Arc<dyn HttpClient>,
    exec: &BackgroundExecutor,
    url: &str,
    expected_sha256: &str,
    expected_size: u64,
    progress_tx: &async_channel::Sender<u64>,
) -> anyhow::Result<(PathBuf, PathBuf)> {
    validate_community_artifact_url(url)?;
    let filename = format!("{}.lumiaplugin", uuid::Uuid::now_v7());
    let (run_dir, dest, mut file) = create_private_staging_file(&plugin_downloads_dir(), &filename)
        .context("create private plugin download file")?;
    let outcome: anyhow::Result<()> = async {
        let mut hasher = Sha256::new();
        let mut last_notify = Instant::now();
        let downloaded = stream_http_bounded(
            client,
            exec,
            url,
            MAX_PACKAGE_DOWNLOAD_BYTES,
            "plugin download",
            |chunk, total| {
                file.write_all(chunk)?;
                hasher.update(chunk);
                if last_notify.elapsed() >= DOWNLOAD_PROGRESS_INTERVAL {
                    last_notify = Instant::now();
                    let _ = progress_tx.try_send(total);
                }
                Ok(())
            },
        )
        .await?;
        file.sync_all()?;
        drop(file);
        ensure!(
            expected_size == 0 || downloaded == expected_size,
            "download incomplete: {downloaded}/{expected_size} bytes"
        );
        let digest = hex::encode(hasher.finalize());
        ensure!(
            digest.eq_ignore_ascii_case(expected_sha256),
            "download failed SHA-256 verification"
        );
        Ok(())
    }
    .await;
    if let Err(error) = outcome {
        let _ = std::fs::remove_dir_all(&run_dir);
        return Err(error);
    }
    Ok((run_dir, dest))
}

async fn fetch_index(
    client: &Arc<dyn HttpClient>,
    exec: &BackgroundExecutor,
) -> anyhow::Result<CommunityIndex> {
    let mut bytes = Vec::new();
    stream_http_bounded(
        client,
        exec,
        COMMUNITY_INDEX_URL,
        MAX_COMMUNITY_INDEX_BYTES,
        "community index",
        |chunk, _| {
            bytes.extend_from_slice(chunk);
            Ok(())
        },
    )
    .await?;
    parse_index(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::community_index::{is_newer_version, CommunityArtifact, CommunityPluginVersion};
    use lumia_core::Language;
    use lumia_plugin_host::{current_target_arch, current_target_os};

    #[test]
    fn url_validation_rejects_http_credentials_ports_and_untrusted_hosts() {
        for ok in [
            "https://github.com/iFence/lumia/releases/download/v0.2.3/pkg.lumiaplugin",
            "https://objects.githubusercontent.com/bucket/pkg.lumiaplugin",
            "https://release-assets.githubusercontent.com/pkg.lumiaplugin",
            "https://raw.githubusercontent.com/iFence/awesome-lumia-plugin/main/pkg.lumiaplugin",
        ] {
            validate_community_artifact_url(ok).unwrap();
        }
        for bad in [
            "http://github.com/iFence/lumia/pkg.lumiaplugin",
            "https://evil.example.com/pkg.lumiaplugin",
            "https://user:pass@github.com/iFence/lumia/pkg.lumiaplugin",
            "https://github.com:8443/iFence/lumia/pkg.lumiaplugin",
            "file:///tmp/pkg.lumiaplugin",
        ] {
            assert!(validate_community_artifact_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn semver_action_and_incompatible_messages_behave_correctly() {
        let mut plugin = CommunityPlugin {
            id: "com.example.foo".into(),
            name: "Foo".into(),
            description: String::new(),
            author: None,
            tags: Vec::new(),
            permissions: Vec::new(),
            repository: None,
            website: None,
            versions: Vec::new(),
        };
        assert_eq!(
            incompatible_plugin_message(Language::English, &plugin),
            tr_community(Language::English, CommunityTextKey::CommunityIncompatible)
        );
        plugin.versions.push(CommunityPluginVersion {
            version: "1.2.0".into(),
            minimum_lumia_version: "0.1.0".into(),
            plugin_api_version: lumia_plugin_api::PROTOCOL_VERSION,
            install_directory: "foo".into(),
            artifacts: vec![CommunityArtifact {
                target_os: current_target_os().into(),
                target_arch: current_target_arch().into(),
                url: "https://github.com/iFence/lumia/releases/download/v1.2.0/foo.lumiaplugin"
                    .into(),
                sha256: "a".repeat(64),
                size: 10,
            }],
        });
        let lumia = Version::new(0, 2, 3);
        let action = |installed| community_action_for_plugin(&plugin, installed, &lumia);
        assert_eq!(action(None), CommunityAction::Install);
        assert_eq!(action(Some("1.1.0")), CommunityAction::Update);
        assert_eq!(action(Some("1.2.0")), CommunityAction::Installed);
        assert_eq!(action(Some("2.0.0")), CommunityAction::Installed);
        assert!(!is_newer_version("1.2.0", "2.0.0"));

        plugin.versions[0].minimum_lumia_version = "9.0.0".into();
        let needs = incompatible_plugin_message(Language::English, &plugin);
        assert!(needs.contains(tr_community(
            Language::English,
            CommunityTextKey::CommunityRequiresLumia
        )));
    }
}
