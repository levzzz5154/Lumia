use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use anyhow::Context as _;
use lumia_plugin_api::PluginManifest;
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use crate::{validate_decode_preview_manifest, validate_ui_manifest};

use super::{
    inspect_package_with_key_from_archive, io_error, read_error, validate_archive_entries,
    validate_declarations, validate_install_directory, verify_ed25519_signature, zip_error,
    PluginPackageError, PluginPackageManifest, VerifiedPluginPackage, HASH_BUFFER_BYTES,
    MAX_COMPRESSED_PACKAGE_BYTES, MAX_METADATA_BYTES, OFFICIAL_PLUGIN_PUBLIC_KEY,
    PACKAGE_MANIFEST_NAME, PACKAGE_SCHEMA_VERSION, PACKAGE_SIGNATURE_NAME,
};

pub(crate) fn open_checked_archive(
    archive_path: &Path,
) -> Result<ZipArchive<File>, PluginPackageError> {
    let file = File::open(archive_path).map_err(io_error)?;
    let metadata = file.metadata().map_err(io_error)?;
    if metadata.len() > MAX_COMPRESSED_PACKAGE_BYTES {
        return Err(PluginPackageError::PackageTooLarge);
    }
    let mut archive = ZipArchive::new(file).map_err(zip_error)?;
    validate_archive_entries(&mut archive)?;
    Ok(archive)
}

pub fn inspect_official_package_and_manifest(
    archive_path: &Path,
) -> Result<(VerifiedPluginPackage, PluginManifest), PluginPackageError> {
    let mut archive = open_checked_archive(archive_path)?;
    let package = inspect_package_with_key_from_archive(
        &mut archive,
        archive_path,
        None,
        &OFFICIAL_PLUGIN_PUBLIC_KEY,
    )?;
    let manifest = inspect_packaged_plugin_manifest_with_key(
        &mut archive,
        &package.manifest,
        &OFFICIAL_PLUGIN_PUBLIC_KEY,
    )?;
    Ok((package, manifest))
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn inspect_packaged_plugin_manifest(
    package: &VerifiedPluginPackage,
) -> Result<PluginManifest, PluginPackageError> {
    let mut archive = open_checked_archive(&package.archive_path)?;
    inspect_packaged_plugin_manifest_with_key(
        &mut archive,
        &package.manifest,
        &OFFICIAL_PLUGIN_PUBLIC_KEY,
    )
}

pub(super) fn inspect_packaged_plugin_manifest_with_key(
    archive: &mut ZipArchive<File>,
    package: &PluginPackageManifest,
    public_key: &[u8],
) -> Result<PluginManifest, PluginPackageError> {
    let manifest_path = format!("{}/lumia.plugin.json", package.install_directory);
    let signature_path = format!("{}/lumia.plugin.sig", package.install_directory);
    let manifest_bytes = read_bounded_entry(archive, &manifest_path)?;
    let signature_bytes = read_bounded_entry(archive, &signature_path)?;
    let signature_text = std::str::from_utf8(&signature_bytes)
        .map_err(|_| PluginPackageError::InvalidSignatureEncoding)?;
    verify_ed25519_signature(public_key, &manifest_bytes, signature_text)?;
    let manifest: PluginManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|error| PluginPackageError::InvalidPluginManifest(error.to_string()))?;
    if manifest.id != package.plugin_id || manifest.version != package.version {
        return Err(PluginPackageError::PluginManifestMismatch);
    }
    Ok(manifest)
}

pub(super) fn read_bounded(
    reader: &mut impl Read,
    limit: u64,
    too_large: impl FnOnce() -> PluginPackageError,
) -> Result<Vec<u8>, PluginPackageError> {
    let mut bytes = Vec::new();
    Read::take(reader, limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(bytes)
}

pub(super) fn read_bounded_entry(
    archive: &mut ZipArchive<File>,
    name: &str,
) -> Result<Vec<u8>, PluginPackageError> {
    let mut entry = archive
        .by_name(name)
        .map_err(|_| PluginPackageError::MissingPayload(name.into()))?;
    if entry.size() > MAX_METADATA_BYTES {
        return Err(PluginPackageError::FileTooLarge(name.into()));
    }
    read_bounded(&mut entry, MAX_METADATA_BYTES, || {
        PluginPackageError::FileTooLarge(name.into())
    })
}

pub(super) fn hash_reader(
    reader: &mut impl Read,
    expected_size: u64,
    path: &str,
) -> Result<String, PluginPackageError> {
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; HASH_BUFFER_BYTES];
    let mut total = 0_u64;
    loop {
        let read = reader.read(&mut buffer).map_err(read_error)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > expected_size {
            return Err(PluginPackageError::SizeMismatch(path.into()));
        }
        hasher.update(&buffer[..read]);
    }
    if total != expected_size {
        return Err(PluginPackageError::SizeMismatch(path.into()));
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn verify_installed_package_integrity(
    root: &Path,
    canonical_root: &Path,
    canonical_entry: &Path,
    manifest: &PluginManifest,
    public_key: &[u8],
) -> anyhow::Result<()> {
    let package_bytes = read_regular_file_bounded(
        &root.join(PACKAGE_MANIFEST_NAME),
        canonical_root,
        PACKAGE_MANIFEST_NAME,
    )?;
    let sig_bytes = read_regular_file_bounded(
        &root.join(PACKAGE_SIGNATURE_NAME),
        canonical_root,
        PACKAGE_SIGNATURE_NAME,
    )?;
    let sig_text = std::str::from_utf8(&sig_bytes)
        .map_err(|_| PluginPackageError::InvalidSignatureEncoding)?;
    verify_ed25519_signature(public_key, &package_bytes, sig_text)
        .context("verify installed package signature")?;
    let package: PluginPackageManifest =
        serde_json::from_slice(&package_bytes).context("parse installed package manifest")?;
    anyhow::ensure!(
        package.schema_version == PACKAGE_SCHEMA_VERSION,
        "unsupported installed package schema {}",
        package.schema_version
    );
    anyhow::ensure!(
        package.plugin_id == manifest.id && package.version == manifest.version,
        "installed package metadata does not match plugin manifest"
    );
    validate_install_directory(&package.install_directory)?;
    let declarations = validate_declarations(&package)?;

    let mut verified_files = HashSet::with_capacity(declarations.len());
    for declared in declarations.values() {
        let relative = Path::new(&declared.path)
            .strip_prefix(&package.install_directory)
            .map_err(|_| PluginPackageError::UnsafePath(declared.path.clone()))?;
        let disk_path = root.join(relative);
        let meta = fs::symlink_metadata(&disk_path)
            .with_context(|| format!("locate installed file {}", declared.path))?;
        anyhow::ensure!(
            !meta.file_type().is_symlink() && meta.is_file(),
            "installed payload {} must be a regular file",
            declared.path
        );
        let canonical_file = disk_path
            .canonicalize()
            .with_context(|| format!("canonicalize installed file {}", declared.path))?;
        anyhow::ensure!(
            canonical_file.starts_with(canonical_root),
            "installed payload {} escapes plugin directory",
            declared.path
        );
        let mut file = File::open(&canonical_file)
            .with_context(|| format!("open installed file {}", declared.path))?;
        let digest = hash_reader(&mut file, declared.size, &declared.path)?;
        anyhow::ensure!(
            digest == declared.sha256,
            "installed payload {} failed SHA-256 verification",
            declared.path
        );
        verified_files.insert(canonical_file);
    }
    anyhow::ensure!(
        verified_files.contains(canonical_entry),
        "plugin entry is not covered by signed package manifest"
    );
    Ok(())
}

fn read_regular_file_bounded(
    path: &Path,
    canonical_root: &Path,
    label: &'static str,
) -> anyhow::Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path).with_context(|| format!("read {label}"))?;
    anyhow::ensure!(
        !meta.file_type().is_symlink() && meta.is_file(),
        "{label} must be a regular file"
    );
    let canonical = path
        .canonicalize()
        .with_context(|| format!("canonicalize {label}"))?;
    anyhow::ensure!(
        canonical.starts_with(canonical_root),
        "{label} escapes plugin directory"
    );
    let mut file = File::open(&canonical).with_context(|| format!("open {label}"))?;
    anyhow::ensure!(
        file.metadata()?.len() <= MAX_METADATA_BYTES,
        "{label} exceeds metadata size limit"
    );
    Ok(read_bounded(&mut file, MAX_METADATA_BYTES, || {
        PluginPackageError::MetadataTooLarge(label)
    })?)
}

pub fn validate_official_plugin_manifest(manifest: &PluginManifest) -> anyhow::Result<()> {
    let decoder = manifest
        .capabilities
        .contains(&lumia_plugin_api::PluginCapability::Probe)
        && manifest
            .capabilities
            .contains(&lumia_plugin_api::PluginCapability::DecodePreview);
    let ui = manifest
        .capabilities
        .contains(&lumia_plugin_api::PluginCapability::UiContributions)
        || !manifest.contributions.commands.is_empty()
        || !manifest.contributions.viewer_context_menu.is_empty()
        || !manifest.contributions.right_panels.is_empty()
        || !manifest.contributions.canvas_tools.is_empty();

    if !decoder && !ui {
        anyhow::bail!("plugin declares neither decoder nor UI capabilities");
    }
    if decoder {
        validate_decode_preview_manifest(manifest).context("validate decoder capabilities")?;
        if manifest.supported_extensions.is_empty() {
            anyhow::bail!("decoder plugin declares no supported extensions");
        }
    }
    if ui {
        validate_ui_manifest(manifest).context("validate UI contributions")?;
    }
    Ok(())
}

pub fn verify_assets(root: &Path, manifest: &PluginManifest) -> anyhow::Result<()> {
    let canonical_root = root
        .canonicalize()
        .context("canonicalize plugin directory")?;
    for asset in &manifest.assets {
        let path = root.join(&asset.path);
        let canonical_path = path
            .canonicalize()
            .with_context(|| format!("locate plugin asset {}", asset.id))?;
        if !canonical_path.starts_with(&canonical_root) {
            anyhow::bail!("plugin asset {} escapes its package", asset.id);
        }
        let bytes = fs::read(&canonical_path)?;
        let digest = hex::encode(Sha256::digest(bytes));
        if digest != asset.sha256 {
            anyhow::bail!("plugin asset {} failed integrity validation", asset.id);
        }
    }
    Ok(())
}
