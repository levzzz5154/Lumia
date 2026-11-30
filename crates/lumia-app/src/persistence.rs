use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs, io};

use lumia_core::AppSettings;
#[cfg(target_os = "windows")]
use lumia_core::Language;

use crate::shell::FileAssociationPreferences;
#[cfg(any(target_os = "windows", target_os = "macos"))]
use crate::APP_TITLE;

pub(crate) fn load_settings() -> AppSettings {
    let saved = settings_path().and_then(|path| load_settings_from_path(&path));
    saved.unwrap_or_else(installed_default_settings)
}

pub(crate) fn save_settings(settings: &AppSettings) -> io::Result<()> {
    let Some(path) = settings_path() else {
        return Ok(());
    };
    save_settings_to_path(&path, settings)
}

pub(crate) fn load_file_association_preferences() -> FileAssociationPreferences {
    associations_path()
        .and_then(|path| load_file_association_preferences_from_path(&path))
        .unwrap_or_default()
}

pub(crate) fn save_file_association_preferences(
    preferences: &FileAssociationPreferences,
) -> io::Result<()> {
    let Some(path) = associations_path() else {
        return Ok(());
    };
    save_file_association_preferences_to_path(&path, preferences)
}

fn load_settings_from_path(path: &Path) -> Option<AppSettings> {
    let json = fs::read_to_string(path).ok()?;
    serde_json::from_str(&json).ok()
}

fn save_settings_to_path(path: &Path, settings: &AppSettings) -> io::Result<()> {
    let json = serde_json::to_string_pretty(settings).map_err(io::Error::other)?;
    write_atomic_json(path, &json)
}

fn load_file_association_preferences_from_path(path: &Path) -> Option<FileAssociationPreferences> {
    let json = fs::read_to_string(path).ok()?;
    serde_json::from_str(&json).ok()
}

fn save_file_association_preferences_to_path(
    path: &Path,
    preferences: &FileAssociationPreferences,
) -> io::Result<()> {
    let json = serde_json::to_string_pretty(preferences).map_err(io::Error::other)?;
    write_atomic_json(path, &json)
}

fn write_atomic_json(path: &Path, json: &str) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temp.as_file_mut().write_all(json.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

/// Create a private per-user directory (`0700` on Unix, rejecting symlinks and
/// foreign owners) and a fresh `create_new` file (`0600` on Unix) inside a
/// unique UUIDv7 subdirectory.
pub(crate) fn create_private_staging_file(
    root: &Path,
    filename: &str,
) -> io::Result<(PathBuf, PathBuf, fs::File)> {
    ensure_private_dir(root)?;
    let run_dir = root.join(uuid::Uuid::now_v7().to_string());
    ensure_private_dir(&run_dir)?;
    let dest = run_dir.join(filename);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let file = opts.open(&dest)?;
    Ok((run_dir, dest, file))
}

fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
        let meta = fs::symlink_metadata(dir)?;
        if meta.file_type().is_symlink()
            || !meta.is_dir()
            || meta.uid() != unsafe { libc::geteuid() }
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("private directory {} failed ownership check", dir.display()),
            ));
        }
        if (meta.mode() & 0o777) != 0o700 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    #[cfg(not(unix))]
    fs::create_dir_all(dir)?;
    Ok(())
}

fn settings_path() -> Option<PathBuf> {
    platform_config_dir().map(|dir| dir.join("settings.json"))
}

fn associations_path() -> Option<PathBuf> {
    platform_config_dir().map(|dir| dir.join("associations.json"))
}

fn platform_config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|path| path.join(APP_TITLE))
    }

    #[cfg(target_os = "macos")]
    {
        env::var_os("HOME").map(PathBuf::from).map(|path| {
            path.join("Library")
                .join("Application Support")
                .join(APP_TITLE)
        })
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .map(|path| path.join("lumia"))
    }
}

fn installed_default_settings() -> AppSettings {
    #[cfg(target_os = "windows")]
    {
        let mut settings = AppSettings::default();
        if let Some(language) = installed_language() {
            settings.language = language;
        }
        settings
    }
    #[cfg(not(target_os = "windows"))]
    {
        AppSettings::default()
    }
}

#[cfg(target_os = "windows")]
fn installed_language() -> Option<Language> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let installer = hkcu.open_subkey(r"Software\Lumia\Installer").ok()?;
    match installer
        .get_value::<String, _>("InstallLanguage")
        .ok()?
        .as_str()
    {
        "zh-CN" => Some(Language::Chinese),
        "en-US" => Some(Language::English),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_defaults_change_only_language() {
        let defaults = installed_default_settings();
        let baseline = AppSettings::default();
        assert_eq!(defaults.theme_accent, baseline.theme_accent);
        assert_eq!(defaults.shortcuts, baseline.shortcuts);
    }

    #[test]
    fn atomic_settings_save_round_trips_and_overwrites_cleanly() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("config").join("settings.json");

        let initial = AppSettings {
            check_updates_on_startup: false,
            ..AppSettings::default()
        };
        save_settings_to_path(&path, &initial).unwrap();

        let loaded = load_settings_from_path(&path).expect("saved settings");
        assert!(!loaded.check_updates_on_startup);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let mut updated = loaded;
        updated.skipped_update_version = Some("9.9.9".into());
        save_settings_to_path(&path, &updated).unwrap();

        let reloaded = load_settings_from_path(&path).expect("overwritten settings");
        assert_eq!(reloaded.skipped_update_version.as_deref(), Some("9.9.9"));

        let entries = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn atomic_file_association_preferences_round_trip() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("associations.json");

        let mut prefs = FileAssociationPreferences {
            configured: true,
            ..FileAssociationPreferences::default()
        };
        prefs.selected_extensions.insert("png".into());
        prefs
            .previous_handlers
            .insert("image/png".into(), "org.gnome.Loupe.desktop".into());

        save_file_association_preferences_to_path(&path, &prefs).unwrap();
        let loaded = load_file_association_preferences_from_path(&path).expect("saved prefs");
        assert_eq!(loaded, prefs);

        let entries = fs::read_dir(temp.path())
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(entries.len(), 1);
    }
}
