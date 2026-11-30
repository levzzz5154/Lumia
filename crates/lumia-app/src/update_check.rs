use std::future::Future;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context as _};
use futures::{io::AsyncReadExt as _, FutureExt as _};
use gpui_kit::{BackgroundExecutor, Context, Window};
use http_client::{AsyncBody, HttpClient};
use lumia_core::Language;
use lumia_plugin_host::{
    validate_ed25519_signature_encoding, verify_ed25519_signature, OFFICIAL_PLUGIN_PUBLIC_KEY,
};
use semver::Version;

use crate::app::LumiaApp;
use crate::persistence::{create_private_staging_file, save_settings};

const RELEASES_LATEST_URL: &str = "https://api.github.com/repos/iFence/lumia/releases/latest";
const DEFAULT_BRANCH: &str = "master";
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_TEXT_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SIGNATURE_BYTES: usize = 4 * 1024;
const MAX_INSTALLER_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
const TRUSTED_RELEASE_HOSTS: [&str; 3] = [
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

fn changelog_url(language: Language) -> String {
    let f = match language {
        Language::English => "Changelog.md",
        Language::Chinese => "Changelog-zh-CN.md",
    };
    format!("https://raw.githubusercontent.com/iFence/lumia/{DEFAULT_BRANCH}/{f}")
}

#[derive(Debug, Clone, Default)]
pub(crate) enum UpdateState {
    #[default]
    Idle,
    Checking,
    Available {
        latest_version: Version,
        release_notes: String,
        asset: UpdateAsset,
    },
    Downloading {
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Installing,
    UpToDate,
    Error(String),
}

#[derive(Debug, Clone, Default)]
pub(crate) struct UpdateCheckUiState {
    pub(crate) state: UpdateState,
}

impl UpdateCheckUiState {
    pub(crate) fn is_busy(&self) -> bool {
        use UpdateState::*;
        matches!(self.state, Checking | Downloading { .. } | Installing)
    }

    pub(crate) fn has_update(&self) -> bool {
        matches!(self.state, UpdateState::Available { .. })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct UpdateAsset {
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) size: u64,
    pub(crate) sig_url: Option<String>,
}

#[derive(serde::Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct GithubRelease {
    tag_name: String,
    body: Option<String>,
    assets: Vec<GithubAsset>,
    draft: bool,
    prerelease: bool,
}

pub(crate) fn validate_asset_name(name: &str) -> anyhow::Result<()> {
    let bad = name.is_empty()
        || name.len() > 255
        || name.bytes().any(|b| b.is_ascii_control())
        || name.contains(['/', '\\', '\0', ':'])
        || name.contains("..")
        || name.starts_with(['.', '-']);
    let mut parts = Path::new(name).components();
    let single = matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none();
    ensure!(!bad && single, "unsafe release asset filename {name:?}");
    Ok(())
}

pub(crate) fn validate_release_url(url: &str) -> anyhow::Result<()> {
    let u = url::Url::parse(url).context("invalid release URL")?;
    ensure!(u.scheme() == "https", "release URL must use HTTPS");
    let clean = u.username().is_empty() && u.password().is_none() && u.port().is_none();
    ensure!(clean, "release URL must not set credentials or port");
    let host = u.host_str().context("release URL missing host")?;
    let trusted = TRUSTED_RELEASE_HOSTS.contains(&host);
    ensure!(trusted, "untrusted host {host:?}");
    Ok(())
}

fn validate_download_asset(asset: &UpdateAsset) -> anyhow::Result<&str> {
    validate_asset_name(&asset.name)?;
    validate_release_url(&asset.url)?;
    let under_limit = asset.size <= MAX_INSTALLER_DOWNLOAD_BYTES;
    ensure!(under_limit, "installer exceeds size limit");
    let sig = asset
        .sig_url
        .as_deref()
        .context("release artifact is missing cryptographic signature (.sig)")?;
    validate_release_url(sig)?;
    Ok(sig)
}

fn validate_signature_encoding(sig: &str) -> anyhow::Result<()> {
    validate_ed25519_signature_encoding(sig).context("invalid cryptographic signature encoding")
}

fn verify_installer_signature_with_key(
    public_key: &[u8],
    installer_bytes: &[u8],
    signature_text: &str,
) -> anyhow::Result<()> {
    validate_signature_encoding(signature_text)?;
    verify_ed25519_signature(public_key, installer_bytes, signature_text)
        .map_err(|err| anyhow::anyhow!("installer signature verification failed: {err}"))
}

fn is_platform_asset(name: &str) -> bool {
    #[cfg(target_os = "windows")]
    return name.starts_with("Lumia-Setup-") && name.ends_with("-x64.exe");
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    return name == "Lumia-macos-arm64.dmg";
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    return name == "Lumia-macos-x64.dmg";
    #[cfg(all(unix, not(target_os = "macos")))]
    return name == "lumia-linux-x64.tar.gz";
}

fn select_asset(assets: &[GithubAsset]) -> Option<UpdateAsset> {
    let a = assets.iter().find(|a| {
        is_platform_asset(&a.name)
            && validate_asset_name(&a.name).is_ok()
            && validate_release_url(&a.browser_download_url).is_ok()
    })?;
    let sig_name = format!("{}.sig", a.name);
    let sig_url = assets
        .iter()
        .find(|c| c.name == sig_name && validate_release_url(&c.browser_download_url).is_ok())
        .map(|c| c.browser_download_url.clone());
    Some(UpdateAsset {
        name: a.name.clone(),
        url: a.browser_download_url.clone(),
        size: a.size,
        sig_url,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChangelogEntry {
    pub(crate) version: Version,
    pub(crate) body: String,
}

pub(crate) fn parse_changelog(content: &str) -> Vec<ChangelogEntry> {
    let mut entries = Vec::new();
    let mut cur: Option<ChangelogEntry> = None;
    for line in content.lines() {
        let trimmed = line.trim_start();
        let next = trimmed.strip_prefix("## ").and_then(|rest| {
            let token = rest.split_whitespace().next()?;
            Version::parse(token.strip_prefix(['v', 'V']).unwrap_or(token)).ok()
        });
        if let Some(version) = next {
            let fresh = ChangelogEntry {
                version,
                body: String::new(),
            };
            entries.extend(cur.replace(fresh));
        } else if trimmed == "---" {
            entries.extend(cur.take());
        } else if let Some(entry) = cur.as_mut() {
            entry.body.push_str(line);
            entry.body.push('\n');
        }
    }
    entries.extend(cur);
    for e in &mut entries {
        e.body = e.body.trim_end().into();
    }
    entries
}

pub(crate) fn aggregate_release_notes(
    entries: &[ChangelogEntry],
    current: &Version,
    latest: &Version,
    fallback_body: Option<&str>,
) -> String {
    let mut matched: Vec<_> = entries
        .iter()
        .filter(|e| e.version > *current && e.version <= *latest)
        .collect();
    matched.sort_by(|a, b| b.version.cmp(&a.version));
    if matched.is_empty() {
        return fallback_body.map(str::trim).unwrap_or_default().into();
    }
    matched
        .into_iter()
        .map(|e| format!("## v{}\n\n{}", e.version, e.body.trim()))
        .collect::<Vec<_>>()
        .join("\n\n---\n\n")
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

async fn stream_http(
    client: &Arc<dyn HttpClient>,
    exec: &BackgroundExecutor,
    url: &str,
    max_bytes: u64,
    mut on_chunk: impl FnMut(&[u8], u64) -> anyhow::Result<()>,
) -> anyhow::Result<u64> {
    let req = client.get(url, AsyncBody::from(()), true);
    let resp = with_timeout(exec, "HTTP request", req).await?;
    ensure!(resp.status().is_success(), "http status {}", resp.status());
    let (_parts, mut body) = resp.into_parts();
    let (mut total, mut buf) = (0_u64, vec![0_u8; 64 * 1024]);
    loop {
        let n = with_timeout(exec, "HTTP read", async {
            body.read(&mut buf).await.map_err(anyhow::Error::from)
        })
        .await?;
        if n == 0 {
            return Ok(total);
        }
        total = total.checked_add(n as u64).context("size overflow")?;
        ensure!(total <= max_bytes, "response exceeds {max_bytes} bytes");
        on_chunk(&buf[..n], total)?;
    }
}

async fn fetch_text(
    client: &Arc<dyn HttpClient>,
    exec: &BackgroundExecutor,
    url: &str,
    max_bytes: usize,
) -> anyhow::Result<String> {
    let mut bytes = Vec::new();
    stream_http(client, exec, url, max_bytes as u64, |c, _| {
        bytes.extend_from_slice(c);
        Ok(())
    })
    .await?;
    Ok(String::from_utf8(bytes)?)
}

fn create_private_download_file(
    root: &Path,
    asset_name: &str,
) -> anyhow::Result<(PathBuf, PathBuf, std::fs::File)> {
    validate_asset_name(asset_name)?;
    create_private_staging_file(root, asset_name).context("create private installer file")
}

async fn download_verified_installer(
    client: &Arc<dyn HttpClient>,
    exec: &BackgroundExecutor,
    asset: &UpdateAsset,
    sig_url: &str,
    progress_tx: &async_channel::Sender<u64>,
) -> anyhow::Result<PathBuf> {
    let sig_text = fetch_text(client, exec, sig_url, MAX_SIGNATURE_BYTES)
        .await
        .context("download release signature (.sig)")?;
    validate_signature_encoding(&sig_text)?;
    let base = dirs::cache_dir().unwrap_or_else(std::env::temp_dir);
    let (run_dir, dest, mut file) =
        create_private_download_file(&base.join("lumia/updates"), &asset.name)?;
    let res: anyhow::Result<()> = async {
        let mut last = Instant::now();
        let limit = MAX_INSTALLER_DOWNLOAD_BYTES;
        let got = stream_http(client, exec, &asset.url, limit, |c, t| {
            file.write_all(c)?;
            if last.elapsed() >= Duration::from_millis(100) {
                last = Instant::now();
                let _ = progress_tx.try_send(t);
            }
            Ok(())
        })
        .await?;
        file.sync_all()?;
        drop(file);
        ensure!(asset.size == 0 || got == asset.size, "download incomplete");
        let bytes = std::fs::read(&dest)?;
        verify_installer_signature_with_key(&OFFICIAL_PLUGIN_PUBLIC_KEY, &bytes, &sig_text)
    }
    .await;
    if let Err(err) = res {
        let _ = std::fs::remove_file(&dest);
        let _ = std::fs::remove_dir(&run_dir);
        return Err(err);
    }
    Ok(dest)
}

async fn check_update(
    client: &Arc<dyn HttpClient>,
    exec: &BackgroundExecutor,
    current: &Version,
    language: Language,
) -> anyhow::Result<Option<(Version, String, UpdateAsset)>> {
    let json = fetch_text(client, exec, RELEASES_LATEST_URL, MAX_TEXT_RESPONSE_BYTES).await?;
    let rel: GithubRelease = serde_json::from_str(&json).context("parse GitHub release")?;
    if rel.draft || rel.prerelease {
        return Ok(None);
    }
    let tag = rel.tag_name.trim();
    let latest = Version::parse(tag.strip_prefix(['v', 'V']).unwrap_or(tag))
        .with_context(|| format!("parse release tag {tag:?}"))?;
    if latest <= *current {
        return Ok(None);
    }
    let asset = select_asset(&rel.assets).context("no matching installer for platform")?;
    let url = changelog_url(language);
    let notes = fetch_text(client, exec, &url, MAX_TEXT_RESPONSE_BYTES)
        .await
        .map(|s| {
            aggregate_release_notes(&parse_changelog(&s), current, &latest, rel.body.as_deref())
        })
        .unwrap_or_else(|_| rel.body.unwrap_or_default());
    Ok(Some((latest, notes, asset)))
}

impl LumiaApp {
    fn set_update_state(&mut self, state: UpdateState, cx: &mut Context<Self>) {
        self.ui.update_check.state = state;
        cx.notify();
    }

    pub(crate) fn check_for_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.ui.update_check.is_busy() {
            return;
        }
        self.set_update_state(UpdateState::Checking, cx);
        let client = crate::bootstrap::http_client(cx);
        let exec = cx.background_executor().clone();
        let handle = self.self_handle.clone();
        let current = Version::parse(env!("CARGO_PKG_VERSION")).expect("valid CARGO_PKG_VERSION");
        let lang = self.settings.language;

        cx.spawn(async move |_this, cx| {
            let result = check_update(&client, &exec, &current, lang).await;
            let _ = handle.update(cx, |this, cx| {
                let next = match result {
                    Ok(Some((ver, notes, asset))) => {
                        let skipped = this
                            .settings
                            .skipped_update_version
                            .as_deref()
                            .and_then(|v| Version::parse(v.trim_start_matches('v')).ok());
                        match (skipped.as_ref() == Some(&ver), manual) {
                            (true, true) => UpdateState::UpToDate,
                            (true, false) => UpdateState::Idle,
                            (false, _) => UpdateState::Available {
                                latest_version: ver,
                                release_notes: notes,
                                asset,
                            },
                        }
                    }
                    Ok(None) => UpdateState::UpToDate,
                    Err(err) if manual => UpdateState::Error(format!("{err:#}")),
                    Err(_) => UpdateState::Idle,
                };
                this.set_update_state(next, cx);
            });
        })
        .detach();
    }

    pub(crate) fn maybe_check_for_updates_on_startup(&mut self, cx: &mut Context<Self>) {
        if self.settings.check_updates_on_startup {
            self.check_for_updates(false, cx);
        }
    }

    pub(crate) fn handle_check_for_updates(
        &mut self,
        _: &crate::CheckForUpdates,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.check_for_updates(true, cx);
    }

    pub(crate) fn download_and_install(&mut self, cx: &mut Context<Self>) {
        let UpdateState::Available { asset, .. } = &self.ui.update_check.state else {
            return;
        };
        let asset = asset.clone();
        let sig_url = match validate_download_asset(&asset) {
            Ok(url) => url.to_string(),
            Err(err) => return self.set_update_state(UpdateState::Error(format!("{err:#}")), cx),
        };
        let total_bytes = (asset.size > 0).then_some(asset.size);
        let initial = UpdateState::Downloading {
            downloaded_bytes: 0,
            total_bytes,
        };
        self.set_update_state(initial, cx);

        let (client, handle) = (crate::bootstrap::http_client(cx), self.self_handle.clone());
        let bg = cx.background_executor().clone();
        let task_bg = bg.clone();
        let (tx, rx) = async_channel::bounded::<u64>(4);
        let task = bg.spawn(async move {
            download_verified_installer(&client, &task_bg, &asset, &sig_url, &tx).await
        });

        cx.spawn(async move |_this, cx| {
            while let Ok(got) = rx.recv().await {
                let _ = handle.update(cx, |this, cx| {
                    if let UpdateState::Downloading {
                        downloaded_bytes, ..
                    } = &mut this.ui.update_check.state
                    {
                        *downloaded_bytes = got;
                        cx.notify();
                    }
                });
            }
            let outcome = match task.await {
                Ok(dest) => {
                    let _ =
                        handle.update(cx, |t, cx| t.set_update_state(UpdateState::Installing, cx));
                    crate::shell::launch_verified_installer(&dest)
                }
                Err(err) => Err(err),
            };
            let _ = handle.update(cx, |this, cx| match outcome {
                Ok(()) => cx.quit(),
                Err(err) => this.set_update_state(UpdateState::Error(format!("{err:#}")), cx),
            });
        })
        .detach();
    }

    pub(crate) fn skip_update(&mut self, cx: &mut Context<Self>) {
        if let UpdateState::Available { latest_version, .. } = &self.ui.update_check.state {
            self.settings.skipped_update_version = Some(latest_version.to_string());
            let _ = save_settings(&self.settings);
        }
        self.set_update_state(UpdateState::Idle, cx);
    }
}

#[cfg(test)]
#[path = "update_check_tests.rs"]
mod update_check_tests;
