pub mod catalog;
mod error;
pub mod installation;
pub mod package;
mod process;
mod ui_validation;
#[cfg(test)]
mod ui_validation_tests;

pub use catalog::{
    jpeg2000_manifest, jpeg_xl_manifest, load_official_ui_plugin,
    load_official_ui_plugin_with_trust, photoshop_manifest, user_plugin_root, InstalledPlugin,
    PluginRegistry,
};
pub use error::{PluginHostError, Result};
pub use installation::{
    install_verified_package, uninstall_plugin, InstallOutcome, PluginInstallationError,
    UninstallOutcome,
};
pub use package::{
    current_target_arch, current_target_os, inspect_official_package_and_manifest,
    validate_compatibility, validate_ed25519_signature_encoding, validate_install_directory,
    validate_official_plugin_manifest, verify_assets, verify_ed25519_signature,
    verify_installed_package_integrity, verify_official_package_file, PluginPackageError,
    PluginPackageFile, PluginPackageManifest, VerifiedPluginPackage, OFFICIAL_PLUGIN_PUBLIC_KEY,
    PACKAGE_MANIFEST_NAME, PACKAGE_SIGNATURE_NAME,
};
pub use process::{
    validate_decode_preview_manifest, validate_initialize, validate_supported_extensions,
    PluginProcess,
};
pub use ui_validation::{
    validate_canvas_state, validate_panel_model, validate_ui_manifest, validate_ui_session,
};
