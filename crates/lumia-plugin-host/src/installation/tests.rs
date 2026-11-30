use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use ring::signature::{Ed25519KeyPair, KeyPair};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::*;
use crate::catalog::load_official_ui_plugin_with_trust;
use crate::package::{
    current_target_arch, current_target_os, inspect_package_with_key, PluginPackageFile,
    PluginPackageManifest, PACKAGE_MANIFEST_NAME, PACKAGE_SIGNATURE_NAME,
};

const INSTALL_DIRECTORY: &str = "lumia-plugin-annotation";
const PAYLOAD_PATH: &str = "lumia-plugin-annotation/plugin.bin";
const TEST_SEED: [u8; 32] = [11; 32];

#[test]
fn installs_reinstalls_and_upgrades_atomically() {
    let root = tempfile::tempdir().unwrap();
    let package = package_fixture("0.1.0", b"first");
    let outcome = install_for_test(&package.package, root.path()).unwrap();
    assert_eq!(outcome.previous_version, None);
    assert_eq!(fs::read(root.path().join(PAYLOAD_PATH)).unwrap(), b"first");
    assert!(root
        .path()
        .join(INSTALL_DIRECTORY)
        .join(PACKAGE_MANIFEST_NAME)
        .is_file());
    assert!(root
        .path()
        .join(INSTALL_DIRECTORY)
        .join(PACKAGE_SIGNATURE_NAME)
        .is_file());

    write_installed_manifest(root.path(), "0.1.0");
    let replacement = package_fixture("0.1.0", b"replacement");
    let outcome = install_for_test(&replacement.package, root.path()).unwrap();
    assert_eq!(outcome.previous_version.as_deref(), Some("0.1.0"));
    assert_eq!(
        fs::read(root.path().join(PAYLOAD_PATH)).unwrap(),
        b"replacement"
    );

    write_installed_manifest(root.path(), "0.1.0");
    let upgrade = package_fixture("0.2.0", b"upgrade");
    let outcome = install_for_test(&upgrade.package, root.path()).unwrap();
    assert_eq!(outcome.installed_version, "0.2.0");
    assert_eq!(
        fs::read(root.path().join(PAYLOAD_PATH)).unwrap(),
        b"upgrade"
    );
}

#[test]
fn downgrade_is_rejected_without_changing_installed_files() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join(INSTALL_DIRECTORY);
    fs::create_dir_all(&target).unwrap();
    write_installed_manifest(root.path(), "0.2.0");
    fs::write(target.join("marker"), b"current").unwrap();

    let downgrade = package_fixture("0.1.0", b"old");
    let error = install_for_test(&downgrade.package, root.path()).unwrap_err();
    assert!(matches!(
        error,
        PluginInstallationError::Package(PluginPackageError::DowngradeBlocked { .. })
    ));
    assert_eq!(fs::read(target.join("marker")).unwrap(), b"current");
}

#[test]
fn commit_failure_restores_previous_version() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join(INSTALL_DIRECTORY);
    fs::create_dir_all(&target).unwrap();
    write_installed_manifest(root.path(), "0.1.0");
    fs::write(target.join("marker"), b"current").unwrap();
    let update = package_fixture("0.2.0", b"new");

    let error = install_with_hooks(
        &update.package,
        root.path(),
        |_| Ok(None),
        || Err("injected commit failure".into()),
    )
    .unwrap_err();

    assert!(matches!(error, PluginInstallationError::Commit(_)));
    assert_eq!(fs::read(target.join("marker")).unwrap(), b"current");
}

#[test]
fn abandoned_staging_is_cleaned_before_install() {
    let root = tempfile::tempdir().unwrap();
    let abandoned = root.path().join(STAGING_DIRECTORY).join("abandoned");
    fs::create_dir_all(&abandoned).unwrap();
    fs::write(abandoned.join("partial"), b"partial").unwrap();

    let package = package_fixture("0.1.0", b"installed");
    install_for_test(&package.package, root.path()).unwrap();

    assert!(!abandoned.exists());
    assert!(root.path().join(PAYLOAD_PATH).is_file());
}

#[test]
fn concurrent_install_preserves_active_staging_directory() {
    let root = tempfile::tempdir().unwrap();
    let first = package_fixture("0.1.0", b"first");
    let second = package_fixture("0.2.0", b"second");

    install_with_hooks(
        &first.package,
        root.path(),
        |staged_plugin| {
            // While install #1 holds `.install.lock`, cleanup must not delete
            // active staging and a concurrent install must fail cleanly.
            cleanup_abandoned_staging(root.path()).unwrap();
            assert!(staged_plugin.is_dir());
            let err = install_for_test(&second.package, root.path()).unwrap_err();
            assert!(matches!(err, PluginInstallationError::Commit(_)));
            assert!(staged_plugin.is_dir());
            Ok(None)
        },
        || Ok(()),
    )
    .unwrap();
    assert_eq!(fs::read(root.path().join(PAYLOAD_PATH)).unwrap(), b"first");
}

#[test]
fn uninstall_removes_only_the_exact_plugin_directory() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join(INSTALL_DIRECTORY);
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("plugin.bin"), b"plugin").unwrap();
    fs::write(root.path().join("keep"), b"keep").unwrap();

    let outcome = uninstall_plugin(root.path(), INSTALL_DIRECTORY).unwrap();
    assert_eq!(outcome.install_directory, INSTALL_DIRECTORY);
    assert!(!target.exists());
    assert_eq!(fs::read(root.path().join("keep")).unwrap(), b"keep");
}

#[test]
fn uninstall_rejects_traversal_and_dot_directories() {
    let parent = tempfile::tempdir().unwrap();
    let plugin_root = parent.path().join("plugins");
    let outside = parent.path().join("escape");
    fs::create_dir_all(&plugin_root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("important"), b"do not delete").unwrap();

    for bad in [
        "../escape",
        ".staging",
        ".backup",
        ".removing",
        "a/b",
        "/tmp",
    ] {
        let err = uninstall_plugin(&plugin_root, bad).unwrap_err();
        assert!(
            matches!(
                err,
                PluginInstallationError::Package(PluginPackageError::UnsafeInstallDirectory(_))
            ),
            "expected UnsafeInstallDirectory for {bad:?}, got {err:?}"
        );
    }
    assert!(outside.join("important").is_file());
}

#[test]
fn installed_package_persists_metadata_and_detects_tampered_binary() {
    let root = tempfile::tempdir().unwrap();
    let key = Ed25519KeyPair::from_seed_unchecked(&TEST_SEED).unwrap();
    let pub_key = key.public_key().as_ref();

    let entry_name = if cfg!(windows) {
        "plugin.exe"
    } else {
        "plugin"
    };
    let entry_bytes = b"verified-plugin-executable";
    let plugin_manifest = lumia_plugin_api::PluginManifest {
        id: "com.test.signed".into(),
        name: "Signed Test".into(),
        version: "0.3.0".into(),
        entry: PathBuf::from("plugin"),
        capabilities: vec![
            lumia_plugin_api::PluginCapability::Probe,
            lumia_plugin_api::PluginCapability::DecodePreview,
        ],
        permissions: vec![
            lumia_plugin_api::PluginPermission::ReadInputPath,
            lumia_plugin_api::PluginPermission::WriteTemporaryOutput,
        ],
        supported_inputs: vec!["image/x-test".into()],
        supported_extensions: vec!["tst".into()],
        supported_outputs: vec!["image/png".into()],
        contributions: Default::default(),
        assets: Vec::new(),
    };
    let plugin_manifest_bytes = serde_json::to_vec(&plugin_manifest).unwrap();
    let plugin_sig_bytes = base64::engine::general_purpose::STANDARD
        .encode(key.sign(&plugin_manifest_bytes))
        .into_bytes();

    let dir_name = "signed-test";
    let files = vec![
        (
            format!("{dir_name}/lumia.plugin.json"),
            plugin_manifest_bytes,
        ),
        (format!("{dir_name}/lumia.plugin.sig"), plugin_sig_bytes),
        (format!("{dir_name}/{entry_name}"), entry_bytes.to_vec()),
    ];
    let pkg_manifest = PluginPackageManifest {
        schema_version: 1,
        plugin_id: "com.test.signed".into(),
        version: "0.3.0".into(),
        plugin_api_version: lumia_plugin_api::PROTOCOL_VERSION,
        minimum_lumia_version: env!("CARGO_PKG_VERSION").into(),
        target_os: current_target_os().into(),
        target_arch: current_target_arch().into(),
        install_directory: dir_name.into(),
        files: files
            .iter()
            .map(|(path, bytes)| PluginPackageFile {
                path: path.clone(),
                size: bytes.len() as u64,
                sha256: hex::encode(Sha256::digest(bytes)),
            })
            .collect(),
    };
    let pkg_manifest_bytes = serde_json::to_vec(&pkg_manifest).unwrap();
    let pkg_sig_bytes = base64::engine::general_purpose::STANDARD
        .encode(key.sign(&pkg_manifest_bytes))
        .into_bytes();

    let archive_dir = tempfile::tempdir().unwrap();
    let archive_path = archive_dir.path().join("signed.lumiaplugin");
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    {
        let mut writer = ZipWriter::new(File::create(&archive_path).unwrap());
        writer.start_file(PACKAGE_MANIFEST_NAME, opts).unwrap();
        writer.write_all(&pkg_manifest_bytes).unwrap();
        writer.start_file(PACKAGE_SIGNATURE_NAME, opts).unwrap();
        writer.write_all(&pkg_sig_bytes).unwrap();
        for (path, bytes) in &files {
            writer.start_file(path, opts).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }

    let verified = inspect_package_with_key(&archive_path, None, pub_key).unwrap();
    let plugin_root = root.path().join("user-plugins");
    install_with_hooks(
        &verified,
        &plugin_root,
        |staged| {
            load_official_ui_plugin_with_trust(staged, pub_key, None, Some(&plugin_root))
                .map(|plugin| Some(plugin.entry_path()))
                .map_err(|err| err.to_string())
        },
        || Ok(()),
    )
    .unwrap();

    let installed = plugin_root.join(dir_name);
    assert!(installed.join(PACKAGE_MANIFEST_NAME).is_file());
    assert!(installed.join(PACKAGE_SIGNATURE_NAME).is_file());
    load_official_ui_plugin_with_trust(&installed, pub_key, None, Some(&plugin_root)).unwrap();

    // Tamper with installed binary after installation — runtime load must fail!
    fs::write(installed.join(entry_name), b"tampered-plugin-executable").unwrap();
    assert!(
        load_official_ui_plugin_with_trust(&installed, pub_key, None, Some(&plugin_root)).is_err()
    );
}

fn install_for_test(
    package: &VerifiedPluginPackage,
    root: &Path,
) -> Result<InstallOutcome, PluginInstallationError> {
    install_with_hooks(package, root, |_| Ok(None), || Ok(()))
}

struct PackageFixture {
    _directory: TempDir,
    package: VerifiedPluginPackage,
}

fn package_fixture(version: &str, payload: &[u8]) -> PackageFixture {
    let directory = tempfile::tempdir().unwrap();
    let archive_path = directory.path().join("package.lumiaplugin");
    let key = Ed25519KeyPair::from_seed_unchecked(&TEST_SEED).unwrap();
    let manifest = PluginPackageManifest {
        schema_version: 1,
        plugin_id: "lumia.annotation".into(),
        version: version.into(),
        plugin_api_version: lumia_plugin_api::PROTOCOL_VERSION,
        minimum_lumia_version: env!("CARGO_PKG_VERSION").into(),
        target_os: current_target_os().into(),
        target_arch: current_target_arch().into(),
        install_directory: INSTALL_DIRECTORY.into(),
        files: vec![PluginPackageFile {
            path: PAYLOAD_PATH.into(),
            size: payload.len() as u64,
            sha256: hex::encode(Sha256::digest(payload)),
        }],
    };
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
    let signature_bytes = base64::engine::general_purpose::STANDARD
        .encode(key.sign(&manifest_bytes))
        .into_bytes();
    let file = File::create(&archive_path).unwrap();
    let mut writer = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer.start_file(PACKAGE_MANIFEST_NAME, opts).unwrap();
    writer.write_all(&manifest_bytes).unwrap();
    writer.start_file(PACKAGE_SIGNATURE_NAME, opts).unwrap();
    writer.write_all(&signature_bytes).unwrap();
    writer.start_file(PAYLOAD_PATH, opts).unwrap();
    writer.write_all(payload).unwrap();
    writer.finish().unwrap();
    PackageFixture {
        _directory: directory,
        package: VerifiedPluginPackage {
            archive_path,
            manifest,
            manifest_bytes,
            signature_bytes,
        },
    }
}

fn write_installed_manifest(plugin_root: &Path, version: &str) {
    let target = plugin_root.join(INSTALL_DIRECTORY);
    fs::create_dir_all(&target).unwrap();
    let manifest = lumia_plugin_api::PluginManifest {
        id: "lumia.annotation".into(),
        name: "Annotation".into(),
        version: version.into(),
        entry: "plugin.bin".into(),
        capabilities: Vec::new(),
        permissions: Vec::new(),
        supported_inputs: Vec::new(),
        supported_extensions: Vec::new(),
        supported_outputs: Vec::new(),
        contributions: Default::default(),
        assets: Vec::new(),
    };
    fs::write(
        target.join("lumia.plugin.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
}
