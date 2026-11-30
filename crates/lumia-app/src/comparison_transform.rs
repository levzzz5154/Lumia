//! Zoom, pan, and rotation transforms for comparison mode, split from
//! `comparison.rs`, which owns the state and pane rendering.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::{Bounds, Context, Pixels, Point, Window};
use lumia_core::{rotate_bgra8, FitMode, ViewportState};

use crate::app::LumiaApp;
use crate::comparison::{retire_comparison_state, ComparisonState};
use crate::display_resample::{pane_fit_scale, ResampleSlot};
use crate::load_state::PreparedImage;

/// Convert FitToWindow into an equivalent ActualSize zoom so the following
/// ZOOM_STEP multiplies the scale actually on screen rather than jumping to
/// a raw 1.2x field value.
fn prepare_for_step(viewport: &mut ViewportState, fit_scale: Option<f32>) {
    if viewport.fit_mode == FitMode::FitToWindow {
        if let Some(fit_scale) = fit_scale {
            viewport.set_zoom(fit_scale);
        }
    }
}

fn usable_scale(scale: f32) -> bool {
    scale > 1e-6 && scale.is_finite()
}

fn effective_pane_scale(
    viewport: &ViewportState,
    dimensions: (u32, u32),
    pane_bounds: Option<Bounds<Pixels>>,
) -> Option<f32> {
    match viewport.fit_mode {
        FitMode::FitToWindow => pane_bounds.map(|bounds| pane_fit_scale(bounds.size, dimensions)),
        _ => Some(viewport.zoom),
    }
}

/// On-screen image frame origin and size derived directly from viewport state
/// and pane bounds so rapid consecutive scroll events never read stale
/// previous-frame `image_bounds`.
fn pane_image_rect(
    pane_bounds: Bounds<Pixels>,
    viewport: &ViewportState,
    dimensions: (u32, u32),
    scale: f32,
) -> (f32, f32, f32, f32) {
    let width = dimensions.0 as f32 * scale;
    let height = dimensions.1 as f32 * scale;
    let origin_x = f32::from(pane_bounds.origin.x)
        + (f32::from(pane_bounds.size.width) - width) * 0.5
        + viewport.pan_x;
    let origin_y = f32::from(pane_bounds.origin.y)
        + (f32::from(pane_bounds.size.height) - height) * 0.5
        + viewport.pan_y;
    (origin_x, origin_y, width, height)
}

/// A cursor offset expressed as a fraction of `extent`, clamped to the frame
/// so an anchor that falls outside it slides to the edge instead of flinging
/// the pane off-screen.
fn relative_position(offset: f32, extent: f32) -> f32 {
    if extent > 1e-6 {
        (offset / extent).clamp(0.0, 1.0)
    } else {
        0.5
    }
}

/// Pan that holds the image point at `fraction` of the frame steady on screen
/// while the display scale moves from `old_scale` to `new_scale`.
fn anchored_pan(
    pre: ViewportState,
    dimensions: (u32, u32),
    old_scale: f32,
    new_scale: f32,
    fraction: (f32, f32),
) -> (f32, f32) {
    let old_width = dimensions.0 as f32 * old_scale;
    let old_height = dimensions.1 as f32 * old_scale;
    let new_width = dimensions.0 as f32 * new_scale;
    let new_height = dimensions.1 as f32 * new_scale;
    (
        pre.pan_x + (new_width - old_width) * (0.5 - fraction.0),
        pre.pan_y + (new_height - old_height) * (0.5 - fraction.1),
    )
}

fn apply_anchored_scroll_zoom(
    viewport: &mut ViewportState,
    dimensions: Option<(u32, u32)>,
    pane_bounds: Option<Bounds<Pixels>>,
    inward: bool,
    fraction: (f32, f32),
) {
    let pre = *viewport;
    let fit_scale = pane_bounds
        .zip(dimensions)
        .map(|(bounds, dims)| pane_fit_scale(bounds.size, dims));
    let old_scale = dimensions.and_then(|dims| effective_pane_scale(&pre, dims, pane_bounds));
    prepare_for_step(viewport, fit_scale);
    if inward {
        viewport.zoom_in();
    } else {
        viewport.zoom_out();
    }
    let new_scale = viewport.zoom;
    if let (Some(dims), Some(old_scale)) = (dimensions, old_scale) {
        if usable_scale(old_scale) && usable_scale(new_scale) {
            let (pan_x, pan_y) = anchored_pan(pre, dims, old_scale, new_scale, fraction);
            viewport.set_pan(pan_x, pan_y);
        }
    }
}

impl LumiaApp {
    pub(crate) fn comparison_active(&self) -> bool {
        self.comparison.is_some()
    }

    pub(crate) fn start_comparison(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.is_viewer_blocked()
            || self.image_path().is_none()
            || self.image_path() == Some(path.as_path())
        {
            return;
        }
        self.close_comparison(cx);
        self.close_plugin_session(cx);
        self.stop_slideshow(cx);
        self.comfy.close_panel();
        self.editing.show_menu = false;
        self.ui.show_zoom_menu = false;
        self.ui.context_menu_position = None;
        self.comparison = Some(ComparisonState::new(path.clone()));
        self.load_comparison_image(path, cx);
    }

    pub(crate) fn toggle_comparison_target(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.comparison.as_mut() {
            state.individual_target = match state.individual_target {
                None => Some(true),
                Some(true) => Some(false),
                Some(false) => None,
            };
            cx.notify();
        }
    }

    pub(crate) fn close_comparison(&mut self, cx: &mut Context<Self>) {
        self.close_comparison_with_window(None, cx);
    }

    pub(crate) fn close_comparison_with_window(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.comparison.take() else {
            return;
        };
        retire_comparison_state(state, window, cx);
        self.gpu_display.clear_comparison_composite();
        self.gpu_display.clear_slot(ResampleSlot::ComparisonLeft);
        self.gpu_display.clear_slot(ResampleSlot::ComparisonRight);
        cx.notify();
    }

    /// One zoom step for every viewport affected by the current target mode,
    /// converting out of FitToWindow first so steps stay proportional.
    fn compare_zoom_step(&mut self, inward: bool, cx: &mut Context<Self>) {
        let left_dims = self.viewer.display_dimensions();
        let (individual, left_pane, right_pane, right_dims) = match self.comparison.as_ref() {
            Some(state) => (
                state.individual_target,
                state.left_pane_bounds,
                state.right_pane_bounds,
                state.display_image().map(PreparedImage::dimensions),
            ),
            None => return,
        };
        let left_fit = left_pane
            .zip(left_dims)
            .map(|(bounds, dims)| pane_fit_scale(bounds.size, dims));
        let right_fit = right_pane
            .zip(right_dims)
            .map(|(bounds, dims)| pane_fit_scale(bounds.size, dims));

        let Some(state) = self.comparison.as_mut() else {
            return;
        };
        let step_viewport = |viewport: &mut ViewportState, fit: Option<f32>| {
            prepare_for_step(viewport, fit);
            if inward {
                viewport.zoom_in();
            } else {
                viewport.zoom_out();
            }
        };
        match individual {
            None => {
                step_viewport(self.viewer.viewport_mut(), left_fit);
                step_viewport(&mut state.viewport, right_fit);
            }
            Some(true) => step_viewport(&mut state.viewport, right_fit),
            Some(false) => step_viewport(self.viewer.viewport_mut(), left_fit),
        }
        cx.notify();
    }

    pub(crate) fn compare_zoom_in(&mut self, _window: &Window, cx: &mut Context<Self>) {
        self.compare_zoom_step(true, cx);
    }

    pub(crate) fn compare_zoom_out(&mut self, _window: &Window, cx: &mut Context<Self>) {
        self.compare_zoom_step(false, cx);
    }

    /// Reset fit on every viewport comparison input targets.
    pub(crate) fn compare_reset_fit(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.comparison.as_mut() else {
            return;
        };
        match state.individual_target {
            None => {
                self.viewer.viewport_mut().reset_fit();
                state.viewport.reset_fit();
            }
            Some(true) => state.viewport.reset_fit(),
            Some(false) => self.viewer.viewport_mut().reset_fit(),
        }
        self.ui.show_zoom_menu = false;
        cx.notify();
    }

    /// Apply an explicit zoom preset to every viewport comparison input targets.
    pub(crate) fn compare_set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        let Some(state) = self.comparison.as_mut() else {
            return;
        };
        match state.individual_target {
            None => {
                self.viewer.viewport_mut().set_zoom(zoom);
                state.viewport.set_zoom(zoom);
            }
            Some(true) => state.viewport.set_zoom(zoom),
            Some(false) => self.viewer.viewport_mut().set_zoom(zoom),
        }
        self.ui.show_zoom_menu = false;
        cx.notify();
    }

    /// Toggle fit/actual-size on every viewport comparison input targets.
    pub(crate) fn compare_toggle_fit(&mut self, cx: &mut Context<Self>) {
        fn toggle(viewport: &mut ViewportState) {
            if viewport.fit_mode == FitMode::FitToWindow {
                viewport.reset_actual_size();
            } else {
                viewport.reset_fit();
            }
        }
        let Some(state) = self.comparison.as_mut() else {
            return;
        };
        match state.individual_target {
            None => {
                toggle(self.viewer.viewport_mut());
                toggle(&mut state.viewport);
            }
            Some(true) => toggle(&mut state.viewport),
            Some(false) => toggle(self.viewer.viewport_mut()),
        }
        self.ui.show_zoom_menu = false;
        cx.notify();
    }

    /// Scroll-wheel zoom anchored on the cursor. The hovered pane supplies the
    /// anchor fraction; each affected viewport independently computes its own
    /// proportional pan from its own pre-zoom scale and dimensions so mismatched
    /// resolutions stay anchored together.
    pub(crate) fn compare_scroll_zoom(
        &mut self,
        inward: bool,
        cursor: Point<Pixels>,
        _window: &Window,
        cx: &mut Context<Self>,
    ) {
        let left_dims = self.viewer.display_dimensions();
        let left_pre = *self.viewer.viewport();
        let (individual, left_pane, right_pane, right_dims, right_pre) =
            match self.comparison.as_ref() {
                Some(state) => (
                    state.individual_target,
                    state.left_pane_bounds,
                    state.right_pane_bounds,
                    state.display_image().map(PreparedImage::dimensions),
                    state.viewport,
                ),
                None => return,
            };
        let hovered_left = left_pane.is_some_and(|bounds| bounds.contains(&cursor));
        let hovered_right = right_pane.is_some_and(|bounds| bounds.contains(&cursor));

        if individual.is_none() && !hovered_left && !hovered_right {
            self.compare_zoom_step(inward, cx);
            return;
        }

        let anchor_fraction =
            |pane: Option<Bounds<Pixels>>, viewport: &ViewportState, dims: Option<(u32, u32)>| {
                let (Some(bounds), Some(dims)) = (pane, dims) else {
                    return (0.5, 0.5);
                };
                let Some(scale) = effective_pane_scale(viewport, dims, Some(bounds)) else {
                    return (0.5, 0.5);
                };
                if !usable_scale(scale) {
                    return (0.5, 0.5);
                }
                let (origin_x, origin_y, width, height) =
                    pane_image_rect(bounds, viewport, dims, scale);
                (
                    relative_position(f32::from(cursor.x) - origin_x, width),
                    relative_position(f32::from(cursor.y) - origin_y, height),
                )
            };
        let fraction = if hovered_right {
            anchor_fraction(right_pane, &right_pre, right_dims)
        } else if hovered_left {
            anchor_fraction(left_pane, &left_pre, left_dims)
        } else {
            (0.5, 0.5)
        };

        let Some(state) = self.comparison.as_mut() else {
            return;
        };
        match individual {
            None => {
                apply_anchored_scroll_zoom(
                    self.viewer.viewport_mut(),
                    left_dims,
                    left_pane,
                    inward,
                    fraction,
                );
                apply_anchored_scroll_zoom(
                    &mut state.viewport,
                    right_dims,
                    right_pane,
                    inward,
                    fraction,
                );
            }
            Some(true) => apply_anchored_scroll_zoom(
                &mut state.viewport,
                right_dims,
                right_pane,
                inward,
                fraction,
            ),
            Some(false) => apply_anchored_scroll_zoom(
                self.viewer.viewport_mut(),
                left_dims,
                left_pane,
                inward,
                fraction,
            ),
        }
        self.ui.show_zoom_menu = false;
        cx.notify();
    }

    pub(crate) fn compare_pan(&mut self, dx: f32, dy: f32, cx: &mut Context<Self>) {
        if let Some(state) = self.comparison.as_mut() {
            match state.individual_target {
                None => {
                    self.viewer.viewport_mut().pan_by(dx, dy);
                    state.viewport.pan_by(dx, dy);
                }
                Some(true) => state.viewport.pan_by(dx, dy),
                Some(false) => self.viewer.viewport_mut().pan_by(dx, dy),
            }
            cx.notify();
        }
    }

    /// Rotate whichever panes comparison input currently targets, invalidating
    /// resample caches and offloading large pixel rotations off the UI thread.
    pub(crate) fn compare_rotate(
        &mut self,
        quarter_turns: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(individual) = self
            .comparison
            .as_ref()
            .map(|state| state.individual_target)
        else {
            return;
        };
        let affects_left = matches!(individual, None | Some(false));
        let affects_right = matches!(individual, None | Some(true));

        if affects_left {
            let previous_dimensions = self.viewer.display_dimensions();
            self.viewer.rotate_by(quarter_turns);
            if let Some((width, height)) = previous_dimensions {
                self.annotations.rotate_by(quarter_turns, width, height);
            }
            self.ui.pending_text_point = None;
            self.ui.annotation_drag = None;
            self.display_resample.invalidate_and_drop(Some(window), cx);
            self.gpu_display.clear_slot(ResampleSlot::MainDisplay);
            self.gpu_display.clear_slot(ResampleSlot::ComparisonLeft);
        }
        let mut async_right = None;
        if let Some(state) = self.comparison.as_mut() {
            if affects_left {
                state.left_resample.invalidate_and_drop(Some(window), cx);
            }
            if affects_right {
                state.rotation_quarter_turns = (state.rotation_quarter_turns + quarter_turns) % 4;
                state.right_resample.invalidate_and_drop(Some(window), cx);
                self.gpu_display.clear_slot(ResampleSlot::ComparisonRight);
                async_right = state.rebuild_rotated_image(Some(window), cx);
            }
        }
        self.gpu_display.clear_comparison_composite();
        if let Some((source, turns, generation)) = async_right {
            self.spawn_comparison_right_rotation(source, turns, generation, cx);
        }
        if affects_left {
            self.rebuild_rotated_image(Some(window), cx);
            self.refresh_large_image_tiles(window, cx);
        }
        self.ui.show_zoom_menu = false;
        cx.notify();
    }

    pub(crate) fn spawn_comparison_right_rotation(
        &mut self,
        source: PreparedImage,
        turns: u8,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let source_ref = source.render_image();
        let (width, height) = source.dimensions();
        cx.spawn(async move |this, cx| {
            let rotated = cx
                .background_executor()
                .spawn(async move {
                    let pixels = source.pixels_bgra8()?;
                    rotate_bgra8(pixels, width, height, turns)
                        .ok()
                        .map(PreparedImage::from_decoded)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(state) = this.comparison.as_mut() else {
                    if let Some(img) = rotated {
                        cx.drop_image(img.render_image(), None);
                    }
                    return;
                };
                let same_source = state
                    .image
                    .as_ref()
                    .is_some_and(|img| Arc::ptr_eq(&img.render_image(), &source_ref));
                if state.generation != generation
                    || state.rotation_quarter_turns % 4 != turns
                    || !same_source
                {
                    if let Some(img) = rotated {
                        cx.drop_image(img.render_image(), None);
                    }
                    return;
                }
                state.right_resample.invalidate_and_drop(None, cx);
                state.set_rotated_image_and_drop(rotated, None, cx);
                this.gpu_display.clear_slot(ResampleSlot::ComparisonRight);
                this.gpu_display.clear_comparison_composite();
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
#[path = "comparison_transform_tests.rs"]
mod tests;
