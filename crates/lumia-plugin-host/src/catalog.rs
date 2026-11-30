use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use lumia_plugin_api::PluginManifest;
use semver::Version;

use crate::package::{
    validate_official_plugin_manifest, verify_assets, verify_ed25519_signature,
    verify_installed_package_integrity, OFFICIAL_PLUGIN_PUBLIC_KEY, PACKAGE_MANIFEST_NAME,
    PACKAGE_SIGNATURE_NAME,
};
use crate::validate_decode_preview_manifest;

const PHOTOSHOP_MANIFEST: &str =
    include_str!("../../../plugins/lumia-plugin-photoshop/lumia.plugin.json");
const JPEG_XL_MANIFEST: &str =
    include_str!("../../../plugins/lumia-plugin-jpeg-xl/lumia.plugin.json");
const JPEG2000_MANIFEST: &str =
    include_str!("../../../plugins/lumia-plugin-jpeg2000/lumia.plugin.json");

#[derive(Debug, Clone)]
pub struct InstalledPlugin {
    pub manifest: PluginManifest,
    pub root: PathBuf,
}

impl InstalledPlugin {
    pub fn entry_path(&self) -> PathBuf {
        resolved_entry_path(&self.root, &self.manifest.entry)
    }

    pub fn asset_path(&self, asset_id: &str) -> Option<PathBuf> {
        self.manifest
            .assets
            .iter()
            .find(|asset| asset.id == asset_id)
            .map(|asset| self.root.join(&asset.path))
    }
}

#[derive(Debug, Clone, Default)]
pub struct PluginRegistry {
    plugins: Vec<InstalledPlugin>,
}

impl PluginRegistry {
    pub fn discover() -> Self {
        #[cfg_attr(not(debug_assertions), allow(unused_mut))]
        let mut roots = plugin_roots();
        #[cfg(debug_assertions)]
        if let Ok(development_root) = std::env::var("LUMIA_PLUGIN_DEV_DIR") {
            roots.push(PathBuf::from(development_root));
        }

        let mut plugins = Vec::new();
        for root in roots {
            discover_root(&root, &mut plugins);
        }
        dedup_plugins(&mut plugins);
        Self { plugins }
    }

    pub fn all(&self) -> impl Iterator<Item = &InstalledPlugin> {
        self.plugins.iter()
    }

    pub fn ui_plugins(&self) -> impl Iterator<Item = &InstalledPlugin> {
        self.plugins
            .iter()
            .filter(|plugin| !plugin.manifest.contributions.commands.is_empty())
    }

    pub fn decoder_for_extension(&self, extension: &str) -> Option<&InstalledPlugin> {
        use lumia_plugin_api::PluginCapability as Cap;
        let ext = extension.trim_start_matches('.');
        self.plugins.iter().find(|plugin| {
            let caps = &plugin.manifest.capabilities;
            caps.contains(&Cap::Probe)
                && caps.contains(&Cap::DecodePreview)
                && plugin
                    .manifest
                    .supported_extensions
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(ext))
        })
    }

    pub fn get(&self, id: &str) -> Option<&InstalledPlugin> {
        self.plugins.iter().find(|plugin| plugin.manifest.id == id)
    }

    pub fn remove(&mut self, id: &str) {
        self.plugins.retain(|plugin| plugin.manifest.id != id);
    }
}

pub fn photoshop_manifest() -> Result<PluginManifest> {
    bundled_decoder_manifest(PHOTOSHOP_MANIFEST, "Photoshop", "lumia-plugin-photoshop")
}

pub fn jpeg_xl_manifest() -> Result<PluginManifest> {
    bundled_decoder_manifest(JPEG_XL_MANIFEST, "JPEG XL", "lumia-plugin-jpeg-xl")
}

pub fn jpeg2000_manifest() -> Result<PluginManifest> {
    bundled_decoder_manifest(JPEG2000_MANIFEST, "JPEG 2000", "lumia-plugin-jpeg2000")
}

fn bundled_decoder_manifest(raw: &str, label: &str, executable: &str) -> Result<PluginManifest> {
    let mut manifest: PluginManifest =
        serde_json::from_str(raw).with_context(|| format!("parse bundled {label} manifest"))?;
    validate_decode_preview_manifest(&manifest)
        .with_context(|| format!("validate bundled {label} plugin capabilities"))?;
    let current_exe = std::env::current_exe().context("locate Lumia executable")?;
    let candidates = named_entry_candidates(&current_exe, executable);
    manifest.entry = candidates
        .iter()
        .find(|candidate| candidate.is_file())
        .cloned()
        .unwrap_or_else(|| candidates[0].clone());
    Ok(manifest)
}

fn named_entry_candidates(current_exe: &Path, executable: &str) -> Vec<PathBuf> {
    let directory = current_exe.parent().unwrap_or_else(|| Path::new("."));
    let binary = if cfg!(windows) {
        format!("{executable}.exe")
    } else {
        executable.to_string()
    };
    vec![
        directory.join(&binary),
        directory.join("plugins").join(&binary),
        directory.join("plugins").join(executable).join(&binary),
    ]
}

fn bundled_plugin_root() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(|d| d.join("plugins"))
}

fn plugin_roots() -> Vec<PathBuf> {
    user_plugin_root()
        .into_iter()
        .chain(bundled_plugin_root())
        .collect()
}

pub fn user_plugin_root() -> Option<PathBuf> {
    let dir = if cfg!(target_os = "linux") {
        "lumia"
    } else {
        "Lumia"
    };
    dirs::data_dir().map(|data_dir| data_dir.join(dir).join("plugins"))
}

fn dedup_plugins(plugins: &mut Vec<InstalledPlugin>) {
    plugins.sort_by(|left, right| {
        left.manifest.id.cmp(&right.manifest.id).then_with(|| {
            let right_ver = Version::parse(&right.manifest.version).ok();
            let left_ver = Version::parse(&left.manifest.version).ok();
            right_ver.cmp(&left_ver)
        })
    });
    plugins.dedup_by(|left, right| left.manifest.id == right.manifest.id);
}

fn discover_root(root: &Path, plugins: &mut Vec<InstalledPlugin>) {
    if root.join("lumia.plugin.json").is_file() {
        if let Ok(plugin) = load_official_ui_plugin(root) {
            plugins.push(plugin);
        }
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with('.'))
        {
            continue;
        }
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            if let Ok(plugin) = load_official_ui_plugin(&entry.path()) {
                plugins.push(plugin);
            }
        }
    }
}

pub fn load_official_ui_plugin(root: &Path) -> Result<InstalledPlugin> {
    let bundled_dir = bundled_plugin_root();
    let user_root = user_plugin_root();
    load_official_ui_plugin_with_trust(
        root,
        &OFFICIAL_PLUGIN_PUBLIC_KEY,
        bundled_dir.as_deref(),
        user_root.as_deref(),
    )
}

pub fn load_official_ui_plugin_with_trust(
    root: &Path,
    public_key: &[u8],
    bundled_dir: Option<&Path>,
    user_root: Option<&Path>,
) -> Result<InstalledPlugin> {
    let manifest_path = root.join("lumia.plugin.json");
    let manifest_bytes =
        fs::read(&manifest_path).with_context(|| format!("read {}", manifest_path.display()))?;
    let manifest: PluginManifest =
        serde_json::from_slice(&manifest_bytes).context("parse plugin manifest")?;

    let mut trusted_bundled = false;
    if let Err(signature_error) =
        verify_manifest_signature_with_key(root, &manifest_bytes, public_key)
    {
        if bundled_dir
            .is_some_and(|dir| is_trusted_bundled_in(root, dir, &manifest.id, &manifest_bytes))
        {
            trusted_bundled = true;
        } else {
            return Err(signature_error.context(format!(
                "plugin {} is not signed by the official Lumia key",
                manifest.id
            )));
        }
    }

    validate_official_plugin_manifest(&manifest)?;
    let entry = resolved_entry_path(root, &manifest.entry);
    if !entry.is_file() {
        anyhow::bail!("plugin entry is missing: {}", entry.display());
    }
    let canonical_root = root
        .canonicalize()
        .context("canonicalize plugin directory")?;
    let canonical_entry = entry.canonicalize().context("canonicalize plugin entry")?;
    if !canonical_entry.starts_with(&canonical_root) {
        anyhow::bail!("plugin entry escapes its package");
    }

    let has_package_metadata =
        root.join(PACKAGE_MANIFEST_NAME).exists() || root.join(PACKAGE_SIGNATURE_NAME).exists();
    let under_user_root = user_root
        .and_then(|dir| dir.canonicalize().ok())
        .is_some_and(|canonical_user| canonical_root.starts_with(&canonical_user));
    if has_package_metadata || (!trusted_bundled && under_user_root) {
        verify_installed_package_integrity(
            root,
            &canonical_root,
            &canonical_entry,
            &manifest,
            public_key,
        )?;
    }

    verify_assets(root, &manifest)?;
    Ok(InstalledPlugin {
        manifest,
        root: root.to_path_buf(),
    })
}

/// Trusts unsigned bundled decoder manifests only when BOTH paths canonicalize
/// inside `<exe>/plugins` AND the on-disk `lumia.plugin.json` matches the
/// compiled-in `include_str!` manifest verbatim (ignoring CRLF vs LF).
fn is_trusted_bundled_in(
    root: &Path,
    bundled_dir: &Path,
    manifest_id: &str,
    manifest_bytes: &[u8],
) -> bool {
    let expected = match manifest_id {
        "lumia.photoshop" => PHOTOSHOP_MANIFEST,
        "lumia.jpeg-xl" => JPEG_XL_MANIFEST,
        "lumia.jpeg2000" => JPEG2000_MANIFEST,
        _ => return false,
    };
    let (Ok(canon_root), Ok(canon_bundled)) = (root.canonicalize(), bundled_dir.canonicalize())
    else {
        return false;
    };
    canon_root.starts_with(&canon_bundled)
        && std::str::from_utf8(manifest_bytes)
            .is_ok_and(|actual| actual.replace("\r\n", "\n") == expected.replace("\r\n", "\n"))
}

fn verify_manifest_signature_with_key(
    root: &Path,
    manifest_bytes: &[u8],
    public_key: &[u8],
) -> Result<()> {
    let signature_path = root.join("lumia.plugin.sig");
    let signature_text = fs::read_to_string(&signature_path)
        .with_context(|| format!("read {}", signature_path.display()))?;
    verify_ed25519_signature(public_key, manifest_bytes, signature_text.trim())
        .map_err(anyhow::Error::from)
}

fn resolved_entry_path(root: &Path, entry: &Path) -> PathBuf {
    let entry = root.join(entry);
    if cfg!(windows) && entry.extension().is_none() {
        entry.with_extension("exe")
    } else {
        entry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate_ui_manifest;
    use base64::Engine as _;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use sha2::{Digest, Sha256};

    #[test]
    fn bundled_manifests_declare_safe_preview_contracts() {
        for (raw, id) in [
            (PHOTOSHOP_MANIFEST, "lumia.photoshop"),
            (JPEG_XL_MANIFEST, "lumia.jpeg-xl"),
            (JPEG2000_MANIFEST, "lumia.jpeg2000"),
        ] {
            let manifest: PluginManifest = serde_json::from_str(raw).unwrap();
            assert_eq!(manifest.id, id);
            validate_decode_preview_manifest(&manifest).unwrap();
            assert_eq!(manifest.supported_outputs, ["image/png"]);
        }
    }

    #[test]
    fn entry_candidates_and_resolution_work() {
        let candidates = named_entry_candidates(
            Path::new(r"C:\Lumia\lumia-app.exe"),
            "lumia-plugin-photoshop",
        );
        assert_eq!(
            candidates[0].file_stem().and_then(|name| name.to_str()),
            Some("lumia-plugin-photoshop")
        );
        let path = resolved_entry_path(Path::new("plugins/annotation"), Path::new("plugin"));
        assert_eq!(
            path.extension().and_then(|v| v.to_str()),
            if cfg!(windows) { Some("exe") } else { None }
        );
    }

    #[test]
    fn annotation_package_signature_and_assets_are_valid() {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/lumia-plugin-annotation");
        let manifest_bytes = fs::read(root.join("lumia.plugin.json")).unwrap();
        verify_manifest_signature_with_key(&root, &manifest_bytes, &OFFICIAL_PLUGIN_PUBLIC_KEY)
            .unwrap();
        let manifest: PluginManifest = serde_json::from_slice(&manifest_bytes).unwrap();
        validate_ui_manifest(&manifest).unwrap();
        verify_assets(&root, &manifest).unwrap();
    }

    #[test]
    fn unsigned_plugins_outside_bundled_root_are_rejected() {
        for id in ["com.example.foo", "lumia.photoshop"] {
            let dir = tempfile::tempdir().unwrap();
            let bytes = serde_json::to_vec(&unsigned_manifest(id, "0.1.0")).unwrap();
            fs::write(dir.path().join("lumia.plugin.json"), bytes).unwrap();
            assert!(load_official_ui_plugin(dir.path()).is_err());
        }
    }

    #[test]
    fn trusted_bundled_rejects_traversal_and_modified_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let bundled = tmp.path().join("exe").join("plugins");
        let (ps_dir, evil_dir) = (
            bundled.join("lumia-plugin-photoshop"),
            tmp.path().join("evil"),
        );
        fs::create_dir_all(&ps_dir).unwrap();
        fs::create_dir_all(&evil_dir).unwrap();

        let crlf = PHOTOSHOP_MANIFEST.replace('\n', "\r\n");
        let ps = "lumia.photoshop";
        assert!(is_trusted_bundled_in(
            &ps_dir,
            &bundled,
            ps,
            crlf.as_bytes()
        ));

        let traversal = bundled.join("..").join("..").join("evil");
        assert!(!is_trusted_bundled_in(
            &traversal,
            &bundled,
            ps,
            PHOTOSHOP_MANIFEST.as_bytes()
        ));

        let mut tampered: serde_json::Value = serde_json::from_str(PHOTOSHOP_MANIFEST).unwrap();
        tampered["entry"] = serde_json::json!("evil-binary");
        let tampered_bytes = serde_json::to_vec(&tampered).unwrap();
        assert!(!is_trusted_bundled_in(
            &ps_dir,
            &bundled,
            ps,
            &tampered_bytes
        ));
    }

    #[test]
    fn user_plugin_requires_package_metadata_and_detects_tampering() {
        let tmp = tempfile::tempdir().unwrap();
        let user_root = tmp.path().join("user-plugins");
        let dir = user_root.join("test-plugin");
        fs::create_dir_all(&dir).unwrap();

        let key = Ed25519KeyPair::from_seed_unchecked(&[9; 32]).unwrap();
        let pub_key = key.public_key().as_ref();
        let sign = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(key.sign(b));
        let manifest_bytes =
            serde_json::to_vec(&unsigned_manifest("com.test.dec", "0.2.0")).unwrap();
        let entry_name = if cfg!(windows) {
            "plugin.exe"
        } else {
            "plugin"
        };
        let entry_bytes = b"trusted-decoder-binary";

        fs::write(dir.join("lumia.plugin.json"), &manifest_bytes).unwrap();
        fs::write(dir.join("lumia.plugin.sig"), sign(&manifest_bytes)).unwrap();
        fs::write(dir.join(entry_name), entry_bytes).unwrap();
        let load = || load_official_ui_plugin_with_trust(&dir, pub_key, None, Some(&user_root));
        assert!(load().is_err());

        let pkg_bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1, "plugin_id": "com.test.dec", "version": "0.2.0",
            "plugin_api_version": lumia_plugin_api::PROTOCOL_VERSION,
            "minimum_lumia_version": env!("CARGO_PKG_VERSION"),
            "target_os": crate::package::current_target_os(),
            "target_arch": crate::package::current_target_arch(),
            "install_directory": "test-plugin",
            "files": [{ "path": format!("test-plugin/{entry_name}"),
                "size": entry_bytes.len(), "sha256": hex::encode(Sha256::digest(entry_bytes)) }]
        }))
        .unwrap();
        fs::write(dir.join(PACKAGE_MANIFEST_NAME), &pkg_bytes).unwrap();
        fs::write(dir.join(PACKAGE_SIGNATURE_NAME), sign(&pkg_bytes)).unwrap();
        load().unwrap();

        fs::write(dir.join(entry_name), b"trojan-decoder-binary!").unwrap();
        assert!(load().is_err());
    }

    #[test]
    fn dedup_plugins_prefers_higher_version_and_user_root() {
        let mut plugins = vec![
            InstalledPlugin {
                manifest: unsigned_manifest("lumia.photoshop", "0.2.0"),
                root: PathBuf::from("/user/ps"),
            },
            InstalledPlugin {
                manifest: unsigned_manifest("lumia.photoshop", "0.1.0"),
                root: PathBuf::from("/bundled/ps"),
            },
        ];
        dedup_plugins(&mut plugins);
        assert_eq!(
            (plugins.len(), plugins[0].manifest.version.as_str()),
            (1, "0.2.0")
        );
    }

    fn unsigned_manifest(id: &str, version: &str) -> PluginManifest {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "version": version, "entry": "plugin",
            "capabilities": ["probe", "decode_preview"],
            "permissions": ["read_input_path", "write_temporary_output"],
            "supported_inputs": ["image/x-test"], "supported_extensions": ["tst"],
            "supported_outputs": ["image/png"]
        }))
        .unwrap()
    }
}
