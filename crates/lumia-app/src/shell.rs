use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

mod association_formats;
#[cfg(all(unix, not(target_os = "macos")))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(all(unix, not(target_os = "macos")))]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "windows")]
use windows as platform;

/// Register Lumia in the operating-system context menu.
pub(crate) fn register_context_menu() -> anyhow::Result<()> {
    platform::register(&std::env::current_exe()?)
}

/// Remove Lumia from the operating-system context menu.
pub(crate) fn unregister_context_menu() -> anyhow::Result<()> {
    platform::unregister()
}

/// Register Lumia's SVG thumbnail provider with Explorer, so `.svg`/`.svgz`
/// files get thumbnails in large-icon views.
#[cfg(target_os = "windows")]
pub(crate) fn register_svg_thumbnail_handler() -> anyhow::Result<()> {
    platform::register_thumbnail_handler(&std::env::current_exe()?)
}

/// Remove Lumia's SVG thumbnail provider from Explorer.
#[cfg(target_os = "windows")]
pub(crate) fn unregister_svg_thumbnail_handler() -> anyhow::Result<()> {
    platform::unregister_thumbnail_handler()
}

/// Whether Explorer's SVG thumbnail handler currently targets Lumia's DLL.
#[cfg(target_os = "windows")]
pub(crate) fn svg_thumbnail_handler_configured() -> bool {
    std::env::current_exe()
        .ok()
        .map(|exe| platform::thumbnail_handler_configured(&exe))
        .unwrap_or(false)
}

pub(crate) fn apply_native_dark_theme() {
    #[cfg(target_os = "macos")]
    macos::apply_native_dark_theme();
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileAssociationSnapshot {
    pub(crate) configured: bool,
    pub(crate) registered_extensions: BTreeSet<String>,
    pub(crate) selected_extensions: BTreeSet<String>,
    pub(crate) effective_extensions: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileAssociationApplyResult {
    pub(crate) snapshot: FileAssociationSnapshot,
    pub(crate) system_confirmation_required: bool,
    pub(crate) manual_restore_extensions: BTreeSet<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileAssociationPreferences {
    #[serde(default)]
    pub(crate) configured: bool,
    #[serde(default)]
    pub(crate) selected_extensions: BTreeSet<String>,
    #[serde(default)]
    pub(crate) previous_handlers: BTreeMap<String, String>,
}

pub(crate) fn query_file_associations() -> anyhow::Result<FileAssociationSnapshot> {
    platform::query(&std::env::current_exe()?)
}

pub(crate) fn apply_file_associations(
    selected_extensions: &BTreeSet<String>,
) -> anyhow::Result<FileAssociationApplyResult> {
    platform::apply(&std::env::current_exe()?, selected_extensions)
}

pub(crate) fn open_default_apps_settings() -> anyhow::Result<()> {
    platform::open_default_apps_settings()
}

/// Validate that `url` is a well-formed `http://` or `https://` URL with a host
/// and no ASCII control characters before passing it to OS shell launchers.
pub(super) fn validate_http_url(url: &str) -> anyhow::Result<&str> {
    anyhow::ensure!(
        !url.bytes().any(|byte| byte.is_ascii_control()),
        "refusing to open URL containing control characters"
    );
    let rest = if url
        .as_bytes()
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"https://"))
    {
        &url[8..]
    } else if url
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"http://"))
    {
        &url[7..]
    } else {
        anyhow::bail!("refusing to open non-HTTP(S) URL: {url:?}");
    };
    anyhow::ensure!(
        !rest.is_empty() && !rest.starts_with(['/', '\\']),
        "refusing to open malformed HTTP(S) URL: {url:?}"
    );
    let parsed = url::Url::parse(url).with_context(|| format!("invalid HTTP(S) URL: {url:?}"))?;
    anyhow::ensure!(
        matches!(parsed.scheme(), "http" | "https") && parsed.has_host(),
        "refusing to open invalid HTTP(S) URL: {url:?}"
    );
    Ok(url)
}

/// Open `url` in the user's default system browser. Only `http://` and
/// `https://` URLs are accepted.
pub(crate) fn open_url_in_browser(url: &str) -> anyhow::Result<()> {
    validate_http_url(url)?;
    platform::open_url_in_browser(url)
}

/// Launch a cryptographically verified local installer file downloaded by the
/// self-updater. Rejects relative paths, symlinks, directories, and missing files.
pub(crate) fn launch_verified_installer(path: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        path.is_absolute(),
        "refusing to launch non-absolute installer path {}",
        path.display()
    );
    let meta = std::fs::symlink_metadata(path)
        .with_context(|| format!("inspect verified installer {}", path.display()))?;
    anyhow::ensure!(
        !meta.file_type().is_symlink() && meta.is_file(),
        "refusing to launch non-regular installer path {}",
        path.display()
    );
    platform::launch_verified_installer(path)
}

/// Reveal `path` in the system file manager, selecting the file when the
/// platform supports it.
pub(crate) fn open_file_location(path: &Path) -> anyhow::Result<()> {
    platform::open_file_location(path)
}

/// Move `path` to the operating system's trash / recycle bin so it can be
/// recovered later, rather than deleting it permanently.
pub(crate) fn delete_file_to_trash(path: &Path) -> anyhow::Result<()> {
    trash::delete(path)?;
    Ok(())
}

#[cfg(target_os = "windows")]
pub(crate) fn repair_legacy_file_associations() -> anyhow::Result<()> {
    platform::repair_legacy_associations(&std::env::current_exe()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_http_url_allows_only_http_and_https_urls() {
        assert!(validate_http_url("https://github.com/iFence/lumia").is_ok());
        assert!(validate_http_url("http://127.0.0.1:8080/test").is_ok());
        assert!(validate_http_url(
            "https://www.openstreetmap.org/?mlat=-33.8567844&mlon=151.2152967#map=16/-33.8567844/151.2152967"
        )
        .is_ok());

        for bad in [
            "",
            "file:///etc/passwd",
            r"C:\Windows\System32\calc.exe",
            r"\\attacker\share\payload.exe",
            "javascript:alert(1)",
            "ms-msdt:/id PCWDiagnostic",
            "http:relative",
            "https:///missing-host",
            "--help",
            " https://example.com",
            "https://example.com/\nevil",
            "https://example.com/\0evil",
        ] {
            assert!(
                validate_http_url(bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn launch_verified_installer_rejects_relative_missing_and_directory_paths() {
        assert!(launch_verified_installer(Path::new("relative-installer.exe")).is_err());

        let temp = tempfile::TempDir::new().unwrap();
        assert!(launch_verified_installer(temp.path()).is_err());
        assert!(launch_verified_installer(&temp.path().join("missing.tar.gz")).is_err());

        #[cfg(unix)]
        {
            let file = temp.path().join("real.tar.gz");
            std::fs::write(&file, b"archive").unwrap();
            let link = temp.path().join("link.tar.gz");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert!(launch_verified_installer(&link).is_err());
        }
    }
}
