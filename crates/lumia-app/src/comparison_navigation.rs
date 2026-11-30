//! Folder navigation and hardened right-pane loading for comparison mode.
//!
//! The two panes hold images from independent folders, so each one walks its
//! own sibling list. With no pane selected a step advances both; with one
//! selected only that pane moves, matching how zoom, pan and rotation already
//! narrow to the selection.

use std::path::{Path, PathBuf};

use gpui_kit::{Context, Window};
use lumia_core::{DecodeCancellation, DecodePolicy, FolderNavigation, ImageLoadError};
use lumia_plugin_api::PluginManifest;
use lumia_plugin_host::{jpeg2000_manifest, jpeg_xl_manifest, photoshop_manifest};

use crate::app::LumiaApp;
use crate::display_resample::ResampleSlot;
use crate::large_image::large_image_cache_dir;
use crate::load_state::PreparedImage;
use crate::professional_decode::is_professional_path;
use crate::professional_preview::{decode_professional_preview, ProfessionalDecodeError};
use crate::util::{format_load_error, is_svg_path};

const COMPARISON_PREVIEW_EDGE: u32 = 2048;

enum ComparisonDecodeOutcome {
    Ready(PreparedImage),
    Cancelled,
    Failed(String),
}

impl LumiaApp {
    /// Step the comparison panes. Falls back to single-pane stepping outside
    /// comparison mode.
    pub(crate) fn navigate_comparison(
        &mut self,
        step: i32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .comparison
            .as_ref()
            .and_then(|state| state.individual_target);
        if target != Some(true) {
            self.navigate_current_image(step, window, cx);
        }
        if target != Some(false) {
            self.navigate_comparison_pane(step, cx);
        }
    }

    /// Whether a step would move at least one pane. Panes walk their own
    /// folders, so a step is offered whenever either of them can advance.
    pub(crate) fn comparison_can_step(&self, step: i32) -> bool {
        if step == 0 {
            return false;
        }
        let Some(state) = self.comparison.as_ref() else {
            return false;
        };
        let target = state.individual_target;
        let left_can = target != Some(true) && self.navigation.len() > 1;
        let right_can = target != Some(false) && state.navigation.len() > 1;
        match target {
            Some(true) => right_can,
            Some(false) => left_can,
            None => left_can || right_can,
        }
    }

    /// Step the right pane through its own folder.
    fn navigate_comparison_pane(&mut self, step: i32, cx: &mut Context<Self>) {
        let next = self.comparison.as_ref().and_then(|state| {
            state
                .navigation
                .step_path(&state.path, step)
                .map(Path::to_path_buf)
        });
        let Some(path) = next else {
            return;
        };
        if self
            .comparison
            .as_ref()
            .is_some_and(|state| state.path == path)
        {
            return;
        }
        self.load_comparison_image(path, cx);
    }

    fn comparison_professional_manifest(&self, path: &Path) -> Option<PluginManifest> {
        let extension = path.extension()?.to_str()?;
        if let Some(plugin) = self.plugins.registry.decoder_for_extension(extension) {
            let mut manifest = plugin.manifest.clone();
            manifest.entry = plugin.entry_path();
            return Some(manifest);
        }
        if extension.eq_ignore_ascii_case("jxl") {
            jpeg_xl_manifest().ok()
        } else if ["jp2", "j2k", "j2c", "jpc"]
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(extension))
        {
            jpeg2000_manifest().ok()
        } else if extension.eq_ignore_ascii_case("psd") || extension.eq_ignore_ascii_case("psb") {
            photoshop_manifest().ok()
        } else {
            None
        }
    }

    /// Decode `path` into the right pane and rescan its folder concurrently
    /// when the step lands outside the list currently held.
    pub(crate) fn load_comparison_image(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let manifest = is_professional_path(&path)
            .then(|| self.comparison_professional_manifest(&path))
            .flatten();
        let Some(state) = self.comparison.as_mut() else {
            return;
        };
        let needs_scan = !state.navigation.contains(&path);
        let (generation, cancellation, retired_rotated) = state.begin_load(path.clone());
        if let Some(retired) = retired_rotated {
            cx.drop_image(retired.render_image(), None);
        }

        let handle = self.self_handle.clone();
        cx.spawn(async move |_, cx| {
            let decode_path = path.clone();
            let decode_cancel = cancellation.clone();
            let decode_task = cx.background_executor().spawn(async move {
                decode_comparison_image(&decode_path, manifest, &decode_cancel)
            });
            let scan_task = needs_scan.then(|| {
                let scan_path = path.clone();
                cx.background_executor()
                    .spawn(async move { FolderNavigation::scan(&scan_path).ok() })
            });
            let size_task = {
                let size_path = path.clone();
                cx.background_executor()
                    .spawn(async move { std::fs::metadata(&size_path).map(|meta| meta.len()).ok() })
            };
            let scan_future = async {
                match scan_task {
                    Some(task) => task.await,
                    None => None,
                }
            };
            let (outcome, catalog, size) = futures::join!(decode_task, scan_future, size_task);

            let _ = handle.update(cx, |this, cx| {
                let Some(state) = this.comparison.as_mut() else {
                    if let ComparisonDecodeOutcome::Ready(img) = outcome {
                        cx.drop_image(img.render_image(), None);
                    }
                    return;
                };
                // Reject stale completions by generation so stepping A -> B -> A
                // never lets an older decode overwrite a newer one.
                if state.generation != generation || cancellation.is_cancelled() {
                    if let ComparisonDecodeOutcome::Ready(img) = outcome {
                        cx.drop_image(img.render_image(), None);
                    }
                    return;
                }
                state.cancellation = None;
                if let Some(catalog) = catalog {
                    state.navigation = catalog;
                }
                state.file_size = size;
                state.loading = false;
                state.right_resample.invalidate_and_drop(None, cx);
                this.gpu_display.clear_slot(ResampleSlot::ComparisonRight);
                this.gpu_display.clear_comparison_composite();

                let mut async_rotation = None;
                match outcome {
                    ComparisonDecodeOutcome::Ready(prepared) => {
                        state.error = None;
                        state.replace_image_and_drop(prepared, None, cx);
                        async_rotation = state.rebuild_rotated_image(None, cx);
                    }
                    ComparisonDecodeOutcome::Cancelled => return,
                    ComparisonDecodeOutcome::Failed(message) => {
                        state.error = Some(message);
                        state.clear_image_and_drop(None, cx);
                    }
                }
                if state.take_pending_fit_reset() {
                    state.viewport.reset_fit();
                }
                if let Some((source, turns, rot_gen)) = async_rotation {
                    this.spawn_comparison_right_rotation(source, turns, rot_gen, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn decode_comparison_image(
    path: &Path,
    manifest: Option<PluginManifest>,
    cancellation: &DecodeCancellation,
) -> ComparisonDecodeOutcome {
    if cancellation.is_cancelled() {
        return ComparisonDecodeOutcome::Cancelled;
    }
    if is_svg_path(path) {
        return ComparisonDecodeOutcome::Failed(
            "SVG images are not supported in comparison view".to_string(),
        );
    }
    if is_professional_path(path) {
        let Some(manifest) = manifest else {
            return ComparisonDecodeOutcome::Failed(
                "Install the required preview plugin to compare this format".to_string(),
            );
        };
        return match decode_professional_preview(path, &manifest, cancellation) {
            Ok(preview) => ComparisonDecodeOutcome::Ready(preview.image),
            Err(ProfessionalDecodeError::Cancelled) => ComparisonDecodeOutcome::Cancelled,
            Err(error) => ComparisonDecodeOutcome::Failed(error.to_string()),
        };
    }

    match lumia_core::load_decoded_image_from_path_with_policy(
        path,
        DecodePolicy::default(),
        cancellation,
    ) {
        Ok(decoded) => ComparisonDecodeOutcome::Ready(PreparedImage::from_decoded(decoded)),
        Err(ImageLoadError::Cancelled) => ComparisonDecodeOutcome::Cancelled,
        Err(ImageLoadError::MemoryLimit { .. }) => {
            let cache_dir = large_image_cache_dir();
            match lumia_core::decode_large_image_preview(
                path,
                COMPARISON_PREVIEW_EDGE,
                COMPARISON_PREVIEW_EDGE,
                &cache_dir,
                cancellation,
            ) {
                Ok(decoded) => ComparisonDecodeOutcome::Ready(PreparedImage::from_decoded(decoded)),
                Err(_) if cancellation.is_cancelled() => ComparisonDecodeOutcome::Cancelled,
                Err(error) => ComparisonDecodeOutcome::Failed(error.to_string()),
            }
        }
        Err(error) => ComparisonDecodeOutcome::Failed(format_load_error(&error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comparison::{next_pane_target, ComparisonState};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("lumia-compare-nav-{tag}-{nonce}"))
    }

    fn comparison(path: PathBuf, navigation: FolderNavigation) -> ComparisonState {
        let mut state = ComparisonState::new(path);
        state.navigation = navigation;
        state
    }

    #[test]
    fn clicking_a_pane_chip_toggles_its_target() {
        assert_eq!(next_pane_target(None, true), Some(true));
        assert_eq!(next_pane_target(None, false), Some(false));
        assert_eq!(next_pane_target(Some(true), true), None);
        assert_eq!(next_pane_target(Some(true), false), Some(false));
        assert_eq!(next_pane_target(Some(false), false), None);
        assert_eq!(next_pane_target(Some(false), true), Some(true));
    }

    #[test]
    fn begin_load_advances_generation_and_cancels_previous_decode() {
        let mut state = ComparisonState::new(PathBuf::from("a.png"));
        let (gen1, cancel1, _) = state.begin_load(PathBuf::from("a.png"));
        assert!(!cancel1.is_cancelled());
        let (gen2, cancel2, _) = state.begin_load(PathBuf::from("b.png"));
        assert!(cancel1.is_cancelled());
        assert!(!cancel2.is_cancelled());
        assert_ne!(gen1, gen2);
        state.cancel_in_flight();
        assert!(cancel2.is_cancelled());
    }

    #[test]
    fn svg_right_pane_returns_clear_error_without_raw_decode() {
        let outcome = decode_comparison_image(
            Path::new("diagram.svg"),
            None,
            &DecodeCancellation::default(),
        );
        assert!(matches!(outcome, ComparisonDecodeOutcome::Failed(_)));
    }

    #[test]
    fn can_step_requires_a_sibling_somewhere() {
        let dir = temp_dir("step");
        std::fs::create_dir(&dir).unwrap();
        for name in ["a.jpg", "b.jpg"] {
            std::fs::write(dir.join(name), []).unwrap();
        }
        let navigation = FolderNavigation::scan(&dir.join("a.jpg")).unwrap();
        let state = comparison(dir.join("a.jpg"), navigation);
        assert!(state.navigation.len() > 1);
        assert_eq!(
            state.navigation.step_path(&dir.join("a.jpg"), 1),
            Some(dir.join("b.jpg").as_path())
        );

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_pane_with_no_siblings_never_steps() {
        let dir = temp_dir("lonely");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("only.jpg"), []).unwrap();
        let navigation = FolderNavigation::scan(&dir.join("only.jpg")).unwrap();
        assert_eq!(navigation.len(), 1);
        let current = dir.join("only.jpg");
        assert_eq!(
            navigation.step_path(&current, 1),
            Some(current.as_path()),
            "wraparound keeps a single-image folder in place"
        );

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn both_panes_step_independently_through_their_own_folders() {
        let left_dir = temp_dir("left");
        let right_dir = temp_dir("right");
        std::fs::create_dir(&left_dir).unwrap();
        std::fs::create_dir(&right_dir).unwrap();
        for name in ["l1.jpg", "l2.jpg", "l3.jpg"] {
            std::fs::write(left_dir.join(name), []).unwrap();
        }
        for name in ["r1.png", "r2.png"] {
            std::fs::write(right_dir.join(name), []).unwrap();
        }

        let left = FolderNavigation::scan(&left_dir.join("l1.jpg")).unwrap();
        let right = FolderNavigation::scan(&right_dir.join("r1.png")).unwrap();
        let mut left_path = left_dir.join("l1.jpg");
        let mut right_path = right_dir.join("r1.png");

        for expected in [
            ("l2.jpg", "r2.png"),
            ("l3.jpg", "r1.png"),
            ("l1.jpg", "r2.png"),
        ] {
            left_path = left
                .step_path(&left_path, 1)
                .expect("left folder has three images")
                .to_path_buf();
            right_path = right
                .step_path(&right_path, 1)
                .expect("right folder has two images")
                .to_path_buf();
            assert_eq!(left_path.file_name().unwrap(), expected.0);
            assert_eq!(right_path.file_name().unwrap(), expected.1);
        }

        std::fs::remove_dir_all(left_dir).unwrap();
        std::fs::remove_dir_all(right_dir).unwrap();
    }
}
