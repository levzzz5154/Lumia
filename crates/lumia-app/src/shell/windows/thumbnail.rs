//! Registration of Lumia's SVG thumbnail provider with Windows Explorer.
//!
//! Explorer renders thumbnails for an extension through an `IThumbnailProvider`
//! COM server registered under
//! `HKCU\Software\Classes\.ext\shellex\{E357FCCD-A995-4576-B01F-234630154E96}`.
//! Lumia ships `lumia_svg_thumbnail.dll` next to the main executable and points
//! the shell at it here. Everything lives under HKCU, so no administrator
//! rights are required.

use std::io::ErrorKind;
use std::path::Path;

use anyhow::{bail, Context as _};
use winreg::enums::*;
use winreg::RegKey;

use super::{normalize_windows_path, notify_associations_changed};

/// COM interface id of `IThumbnailProvider`, required by Explorer under
/// `Software\Classes\.{ext}\shellex\{IID}`.
const THUMBNAIL_HANDLER_IID: &str = "{E357FCCD-A995-4576-B01F-234630154E96}";
/// COM class id of `lumia_svg_thumbnail.dll`, as a registry string. Must match
/// `CLSID_SVG_THUMBNAIL` in `crates/lumia-svg-thumbnail/src/com.rs`.
const THUMBNAIL_CLSID: &str = "{0F6F22C8-3077-4B32-A61C-7738E61F242B}";
/// Name of the thumbnail-provider DLL, installed next to `lumia-app.exe`.
const THUMBNAIL_DLL: &str = "lumia_svg_thumbnail.dll";
/// Extensions handed to the provider. `.svgz` is a gzip-compressed SVG, which
/// the provider's parser accepts directly.
const THUMBNAIL_EXTENSIONS: [&str; 2] = ["svg", "svgz"];

fn thumbnail_handler_subkey(extension: &str) -> String {
    format!(r"Software\Classes\.{extension}\shellex\{THUMBNAIL_HANDLER_IID}")
}

fn legacy_thumbnail_handler_subkey(extension: &str) -> String {
    format!(r"Software\Classes\.{extension}\shellex\ThumbnailHandler")
}

fn matches_thumbnail_clsid(value: &str) -> bool {
    normalize_guid(value) == normalize_guid(THUMBNAIL_CLSID)
}

fn remove_handler_subkey_if_owned(hkcu: &RegKey, subkey: &str) -> anyhow::Result<()> {
    let existing = hkcu
        .open_subkey(subkey)
        .ok()
        .and_then(|key| key.get_value::<String, _>("").ok());
    if !existing.as_deref().is_some_and(matches_thumbnail_clsid) {
        return Ok(());
    }
    if let Err(error) = hkcu.delete_subkey_all(subkey) {
        if error.kind() != ErrorKind::NotFound {
            return Err(error).with_context(|| format!("delete registry key {subkey}"));
        }
    }
    Ok(())
}

/// Point Explorer's SVG thumbnail handler at Lumia's provider DLL.
pub(super) fn register_thumbnail_handler(exe_dir: &Path) -> anyhow::Result<()> {
    let dll_path = exe_dir.join(THUMBNAIL_DLL);
    if !dll_path.is_file() {
        bail!(
            "thumbnail provider DLL not found at {}; keep {} next to lumia-app.exe",
            dll_path.display(),
            THUMBNAIL_DLL
        );
    }

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);

    let clsid_key = format!(r"Software\Classes\CLSID\{THUMBNAIL_CLSID}\InprocServer32");
    let (key, _) = hkcu
        .create_subkey(&clsid_key)
        .with_context(|| format!("create registry key {clsid_key}"))?;
    key.set_value("", &dll_path.to_string_lossy().to_string())
        .with_context(|| format!("set {clsid_key}\\ (default)"))?;
    key.set_value("ThreadingModel", &"Apartment".to_string())
        .with_context(|| format!("set {clsid_key}\\ThreadingModel"))?;

    for extension in THUMBNAIL_EXTENSIONS {
        let handler = thumbnail_handler_subkey(extension);
        let (key, _) = hkcu
            .create_subkey(&handler)
            .with_context(|| format!("create registry key {handler}"))?;
        key.set_value("", &THUMBNAIL_CLSID.to_string())
            .with_context(|| format!("set {handler}\\ (default)"))?;
        remove_handler_subkey_if_owned(&hkcu, &legacy_thumbnail_handler_subkey(extension))?;
    }

    notify_associations_changed();
    Ok(())
}

/// Remove Lumia's SVG thumbnail handler from Explorer without clobbering
/// third-party handlers registered by other applications.
pub(super) fn unregister_thumbnail_handler() -> anyhow::Result<()> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);

    let clsid_tree = format!(r"Software\Classes\CLSID\{THUMBNAIL_CLSID}");
    if let Err(error) = hkcu.delete_subkey_all(&clsid_tree) {
        if error.kind() != ErrorKind::NotFound {
            return Err(error).with_context(|| format!("delete registry key {clsid_tree}"));
        }
    }

    for extension in THUMBNAIL_EXTENSIONS {
        remove_handler_subkey_if_owned(&hkcu, &thumbnail_handler_subkey(extension))?;
        remove_handler_subkey_if_owned(&hkcu, &legacy_thumbnail_handler_subkey(extension))?;
    }

    notify_associations_changed();
    Ok(())
}

/// Whether Explorer's SVG thumbnail handler is currently pointed at the DLL in
/// `exe_dir`. Path-aware so a portable install that moves directories re-registers
/// itself.
pub(super) fn thumbnail_handler_configured(exe_dir: &Path) -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let expected_clsid = normalize_guid(THUMBNAIL_CLSID);

    for extension in THUMBNAIL_EXTENSIONS {
        let handler = hkcu
            .open_subkey(thumbnail_handler_subkey(extension))
            .ok()
            .and_then(|key| key.get_value::<String, _>("").ok())
            .map(|value| normalize_guid(&value));
        if handler.as_deref() != Some(expected_clsid.as_str()) {
            return false;
        }
    }

    let expected = normalize_windows_path(&exe_dir.join(THUMBNAIL_DLL).to_string_lossy());
    let inproc = hkcu
        .open_subkey(format!(
            r"Software\Classes\CLSID\{THUMBNAIL_CLSID}\InprocServer32"
        ))
        .ok()
        .and_then(|key| key.get_value::<String, _>("").ok())
        .map(|value| normalize_windows_path(&value));
    inproc.as_deref() == Some(expected.as_str())
}

fn normalize_guid(value: &str) -> String {
    value.trim_matches(['{', '}']).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guid_comparison_is_brace_and_case_insensitive() {
        assert!(matches_thumbnail_clsid(THUMBNAIL_CLSID));
        assert!(matches_thumbnail_clsid(
            "{0f6f22c8-3077-4B32-a61c-7738e61f242b}"
        ));
        assert!(matches_thumbnail_clsid(
            "0F6F22C8-3077-4B32-A61C-7738E61F242B"
        ));
        assert!(!matches_thumbnail_clsid(
            "{11111111-2222-3333-4444-555555555555}"
        ));
        let normalized_expected = normalize_guid(THUMBNAIL_CLSID);
        assert_ne!(normalized_expected, THUMBNAIL_CLSID);
        assert_eq!(
            Some(normalize_guid("{0F6F22C8-3077-4B32-A61C-7738E61F242B}")).as_deref(),
            Some(normalized_expected.as_str())
        );
    }

    #[test]
    fn thumbnail_subkey_uses_ithumbnailprovider_iid() {
        assert_eq!(
            thumbnail_handler_subkey("svg"),
            r"Software\Classes\.svg\shellex\{E357FCCD-A995-4576-B01F-234630154E96}"
        );
        assert_eq!(
            thumbnail_handler_subkey("svgz"),
            r"Software\Classes\.svgz\shellex\{E357FCCD-A995-4576-B01F-234630154E96}"
        );
        assert_eq!(
            legacy_thumbnail_handler_subkey("svg"),
            r"Software\Classes\.svg\shellex\ThumbnailHandler"
        );
    }

    #[test]
    fn registered_extensions_cover_svg_and_svgz() {
        assert_eq!(THUMBNAIL_EXTENSIONS, ["svg", "svgz"]);
    }
}
