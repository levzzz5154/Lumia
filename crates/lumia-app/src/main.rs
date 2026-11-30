#![windows_subsystem = "windows"]

// The `#[derive(Action)]` / `#[action(...)]` macros expand to `gpui::...` paths.
// GPUI now reaches the app through the `gpui-kit` facade, so expose the kit
// under the `gpui` name for those macro expansions to resolve.
extern crate gpui_kit as gpui;

mod annotation_export;
mod annotation_overlay;
mod annotation_text_input;
mod app;
mod bootstrap;
mod cli;
mod comfy_workflow;
mod comfy_workflow_bboxes;
mod comfy_workflow_graph;
mod comfy_workflow_panel;
mod common_decode;
mod community_index;
mod community_plugins;
mod community_text;
mod comparison;
mod comparison_navigation;
mod comparison_transform;
mod crop_overlay;
mod custom_icons;
mod display_resample;
mod edit_discard;
mod editing;
mod editing_export;
mod editing_panel;
mod file_association_actions;
mod file_association_state;
#[cfg(target_os = "windows")]
mod first_launch;
mod gpu_display;
mod gpu_resample;
mod gpu_resample_pass;
mod i18n;
mod image_decode_policy;
mod image_info;
mod image_loading;
mod image_metadata;
mod image_overview;
mod large_image;
mod large_image_render;
mod layout;
mod load_state;
mod location;
mod magic_display;
mod palette;
mod persistence;
mod platform_open;
mod plugin_controls;
mod plugin_management;
mod plugin_panel;
mod plugin_state;
mod preferences;
mod preview_cache;
mod professional_decode;
mod professional_preview;
mod render;
mod resample_job;
mod settings_about;
mod settings_association_formats;
mod settings_associations;
mod settings_general;
mod settings_installed_plugins;
mod settings_plugins;
mod settings_shortcuts;
mod settings_ui;
mod shell;
mod single_instance;
mod slideshow;
mod status_bar;
mod status_bar_comparison;
mod tile_cache;
mod ui_state;
mod update_check;
mod util;
mod viewer_actions;
mod viewer_files;
mod viewer_overlays;
mod widgets;
mod window_actions;

use gpui_kit::{actions, Action};
use lumia_core::{Language, ResampleFilter, ThemeAccent};
use serde::Deserialize;

pub(crate) use layout::*;

#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = lumia, no_json)]
pub(crate) struct SelectLanguage(pub(crate) Language);

#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = lumia, no_json)]
pub(crate) struct SelectThemeAccent(pub(crate) ThemeAccent);

#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = lumia, no_json)]
pub(crate) struct SelectResampleFilter(pub(crate) ResampleFilter);

#[derive(Action, Clone, PartialEq, Eq, Deserialize)]
#[action(namespace = lumia, no_json)]
pub(crate) struct SelectPixelViewZoom(pub(crate) Option<u32>);

actions!(
    lumia,
    [
        OpenFile,
        NextImage,
        PreviousImage,
        ZoomIn,
        ZoomOut,
        ZoomFit,
        RotateClockwise,
        RotateCounterClockwise,
        ToggleFullscreen,
        ExitFullscreen,
        ToggleImageInfo,
        ToggleComfyWorkflow,
        ToggleComfyBBoxes,
        OpenSettings,
        About,
        CheckForUpdates,
        CompareImages,
        ToggleComparisonTarget,
        CloseComparison,
        Quit
    ]
);

fn main() -> anyhow::Result<()> {
    let command = cli::parse();

    match command {
        cli::CliCommand::RegisterContextMenu => {
            shell::register_context_menu()?;
            println!("Lumia registered for supported image formats.");
            Ok(())
        }
        cli::CliCommand::UnregisterContextMenu => {
            shell::unregister_context_menu()?;
            println!("Lumia removed from system context menu.");
            Ok(())
        }
        cli::CliCommand::VerifyPluginPackage(path) => {
            let package = lumia_plugin_host::verify_official_package_file(&path)?;
            println!(
                "Verified signed plugin package {} {} for {}/{}.",
                package.manifest.plugin_id,
                package.manifest.version,
                package.manifest.target_os,
                package.manifest.target_arch
            );
            Ok(())
        }
        #[cfg(target_os = "windows")]
        cli::CliCommand::RepairFileAssociations => shell::repair_legacy_file_associations(),
        #[cfg(target_os = "windows")]
        cli::CliCommand::RegisterThumbnailHandler => {
            shell::register_svg_thumbnail_handler()?;
            println!("Lumia registered the SVG thumbnail provider for Explorer.");
            Ok(())
        }
        #[cfg(target_os = "windows")]
        cli::CliCommand::UnregisterThumbnailHandler => {
            shell::unregister_svg_thumbnail_handler()?;
            println!("Lumia removed the SVG thumbnail provider from Explorer.");
            Ok(())
        }
        cli::CliCommand::OpenFile(path) => bootstrap::run_gui(Some(path)),
        cli::CliCommand::Normal => {
            #[cfg(target_os = "windows")]
            first_launch::run_windows_first_launch_checks();
            bootstrap::run_gui(None)
        }
    }
}
