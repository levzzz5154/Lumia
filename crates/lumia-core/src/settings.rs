use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutId {
    OpenFile,
    ZoomIn,
    ZoomOut,
    ZoomFit,
    ToggleFullscreen,
    ExitFullscreen,
    ToggleImageInfo,
    NextImage,
    PreviousImage,
    OpenSettings,
    About,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    pub language: Language,
    #[serde(default)]
    pub theme_accent: ThemeAccent,
    /// Filter applied when resampling images for display.
    #[serde(default)]
    pub resample_filter: ResampleFilter,
    #[serde(
        default = "default_shortcuts",
        deserialize_with = "deserialize_shortcuts"
    )]
    pub shortcuts: HashMap<ShortcutId, String>,
    /// Zoom, in percent, from which the image is drawn as crisp pixels instead
    /// of with `resample_filter`. `None` never switches.
    #[serde(default = "default_pixel_view_zoom")]
    pub pixel_view_zoom: Option<u32>,
    /// Draw a grid between pixels once pixel view is active and they are large.
    #[serde(default = "default_pixel_grid")]
    pub pixel_grid: bool,
    #[serde(default = "default_check_updates_on_startup")]
    pub check_updates_on_startup: bool,
    #[serde(default = "default_load_community_index_on_startup")]
    pub load_community_index_on_startup: bool,
    #[serde(default)]
    pub skipped_update_version: Option<String>,
}

fn default_pixel_view_zoom() -> Option<u32> {
    Some(400)
}

fn default_pixel_grid() -> bool {
    true
}

fn default_check_updates_on_startup() -> bool {
    true
}

fn default_load_community_index_on_startup() -> bool {
    false
}

fn deserialize_shortcuts<'de, D>(deserializer: D) -> Result<HashMap<ShortcutId, String>, D::Error>
where
    D: Deserializer<'de>,
{
    let saved = HashMap::<ShortcutId, String>::deserialize(deserializer)?;
    let mut shortcuts = default_shortcuts();
    shortcuts.extend(saved);
    Ok(shortcuts)
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            language: Language::English,
            theme_accent: ThemeAccent::default(),
            resample_filter: ResampleFilter::default(),
            pixel_view_zoom: default_pixel_view_zoom(),
            pixel_grid: default_pixel_grid(),
            shortcuts: default_shortcuts(),
            check_updates_on_startup: default_check_updates_on_startup(),
            load_community_index_on_startup: default_load_community_index_on_startup(),
            skipped_update_version: None,
        }
    }
}

/// Platform-appropriate default keybindings.
pub fn default_shortcuts() -> HashMap<ShortcutId, String> {
    let mut map = HashMap::new();

    // On Windows, use ctrl-; on macOS the user can re-record to cmd-
    #[cfg(target_os = "macos")]
    {
        map.insert(ShortcutId::OpenFile, "cmd-o".into());
        map.insert(ShortcutId::ZoomIn, "cmd-=".into());
        map.insert(ShortcutId::ZoomOut, "cmd--".into());
        map.insert(ShortcutId::ZoomFit, "cmd-0".into());
        map.insert(ShortcutId::ToggleFullscreen, "cmd-enter".into());
        map.insert(ShortcutId::ExitFullscreen, "escape".into());
        map.insert(ShortcutId::ToggleImageInfo, "tab".into());
        map.insert(ShortcutId::NextImage, "right".into());
        map.insert(ShortcutId::PreviousImage, "left".into());
        map.insert(ShortcutId::OpenSettings, "cmd-,".into());
        map.insert(ShortcutId::About, "cmd-h".into());
        map.insert(ShortcutId::Quit, "cmd-q".into());
    }
    #[cfg(not(target_os = "macos"))]
    {
        map.insert(ShortcutId::OpenFile, "ctrl-o".into());
        map.insert(ShortcutId::ZoomIn, "ctrl-=".into());
        map.insert(ShortcutId::ZoomOut, "ctrl--".into());
        map.insert(ShortcutId::ZoomFit, "ctrl-0".into());
        map.insert(ShortcutId::ToggleFullscreen, "f11".into());
        map.insert(ShortcutId::ExitFullscreen, "escape".into());
        map.insert(ShortcutId::ToggleImageInfo, "tab".into());
        map.insert(ShortcutId::NextImage, "right".into());
        map.insert(ShortcutId::PreviousImage, "left".into());
        map.insert(ShortcutId::OpenSettings, "ctrl-,".into());
        map.insert(ShortcutId::About, "ctrl-h".into());
        map.insert(ShortcutId::Quit, "ctrl-q".into());
    }
    map
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    English,
    Chinese,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeAccent {
    #[default]
    Blue,
    Green,
    Orange,
    Rose,
}

/// Resampling filter used when preparing display-sized image bitmaps.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResampleFilter {
    NearestNeighbor,
    Bilinear,
    Lanczos,
    #[default]
    MagicKernelSharp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsGroup {
    General,
    Plugins,
    FileAssociations,
    Shortcuts,
    About,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_settings_default_to_english_and_blue_accent() {
        let settings = AppSettings::default();

        assert_eq!(settings.language, Language::English);
        assert_eq!(settings.theme_accent, ThemeAccent::Blue);
        assert_eq!(settings.resample_filter, ResampleFilter::MagicKernelSharp);
        assert!(!settings.shortcuts.is_empty());
        assert!(settings.check_updates_on_startup);
        assert!(!settings.load_community_index_on_startup);
    }

    #[test]
    fn pixel_view_defaults_apply_only_when_the_fields_are_missing() {
        let missing: AppSettings =
            serde_json::from_str(r#"{"language":"English"}"#).expect("deserialize old settings");
        assert_eq!(missing.pixel_view_zoom, Some(400));
        assert!(missing.pixel_grid);
        assert!(!missing.load_community_index_on_startup);

        let off: AppSettings = serde_json::from_str(
            r#"{"language":"English","pixel_view_zoom":null,"pixel_grid":false}"#,
        )
        .expect("deserialize disabled pixel view");
        assert_eq!(off.pixel_view_zoom, None);
        assert!(!off.pixel_grid);
    }

    #[test]
    fn app_settings_round_trip_through_json() {
        let settings = AppSettings {
            language: Language::Chinese,
            theme_accent: ThemeAccent::Rose,
            resample_filter: ResampleFilter::NearestNeighbor,
            pixel_view_zoom: None,
            pixel_grid: false,
            shortcuts: default_shortcuts(),
            check_updates_on_startup: false,
            load_community_index_on_startup: true,
            skipped_update_version: Some("0.1.1".into()),
        };

        let json = serde_json::to_string(&settings).expect("serialize settings");
        let parsed: AppSettings = serde_json::from_str(&json).expect("deserialize settings");

        assert_eq!(parsed, settings);
    }

    #[test]
    fn missing_resample_filter_in_json_defaults_to_magic_kernel_sharp() {
        let json = r#"{"language":"English","theme":"Light"}"#;
        let parsed: AppSettings =
            serde_json::from_str(json).expect("deserialize without resample filter");
        assert_eq!(parsed.resample_filter, ResampleFilter::MagicKernelSharp);
    }

    #[test]
    fn missing_shortcuts_in_json_uses_defaults() {
        let json = r#"{"language":"English","theme":"Light"}"#;
        let parsed: AppSettings =
            serde_json::from_str(json).expect("deserialize without shortcuts field");
        assert_eq!(parsed.theme_accent, ThemeAccent::Blue);
        assert_eq!(parsed.shortcuts, default_shortcuts());
        assert!(parsed.check_updates_on_startup);
    }

    #[test]
    fn explicitly_empty_shortcuts_use_defaults() {
        let json = r#"{"language":"English","theme":"Light","shortcuts":{}}"#;
        let parsed: AppSettings =
            serde_json::from_str(json).expect("deserialize with empty shortcuts");
        assert_eq!(parsed.theme_accent, ThemeAccent::Blue);
        assert_eq!(parsed.shortcuts, default_shortcuts());
    }

    #[test]
    fn partial_shortcuts_preserve_overrides_and_fill_missing_defaults() {
        let json = r#"{"language":"English","theme":"Light","shortcuts":{"open_file":"alt-o"}}"#;
        let parsed: AppSettings =
            serde_json::from_str(json).expect("deserialize with partial shortcuts");
        let defaults = default_shortcuts();

        assert_eq!(
            parsed.shortcuts.get(&ShortcutId::OpenFile),
            Some(&"alt-o".to_string())
        );
        assert_eq!(
            parsed.shortcuts.get(&ShortcutId::OpenSettings),
            defaults.get(&ShortcutId::OpenSettings)
        );
        assert_eq!(parsed.shortcuts.len(), defaults.len());
    }

    #[test]
    fn shortcut_id_serializes_as_snake_case() {
        let id = ShortcutId::OpenFile;
        let json = serde_json::to_string(&id).expect("serialize");
        assert_eq!(json, r#""open_file""#);
    }

    #[test]
    fn shortcut_id_deserializes_from_snake_case() {
        let json = r#""open_file""#;
        let id: ShortcutId = serde_json::from_str(json).expect("deserialize");
        assert_eq!(id, ShortcutId::OpenFile);
    }
}
