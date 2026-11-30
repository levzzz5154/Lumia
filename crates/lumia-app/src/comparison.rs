use std::path::PathBuf;

use gpui_kit::{App, Bounds, Context, Pixels, Window};
use lumia_core::{rotate_bgra8, DecodeCancellation, FitMode, FolderNavigation, ViewportState};

use crate::app::LumiaApp;
use crate::display_resample::{pane_fit_scale, ResampleKey};
use crate::load_state::PreparedImage;

#[path = "comparison_render.rs"]
mod render;

pub(crate) const ASYNC_ROTATE_PIXEL_THRESHOLD: u64 = 2_000_000;

pub(crate) struct ComparisonState {
    pub(crate) path: PathBuf,
    /// Canonical decoded image for the right pane. Always stored unrotated.
    pub(crate) image: Option<PreparedImage>,
    /// Rotated copy of `image` for the current `rotation_quarter_turns`.
    /// Cached here so rotation is a one-off cost on user input rather than a
    /// per-frame pixel permutation.
    rotated_image: Option<PreparedImage>,
    pub(crate) viewport: ViewportState,
    pub(crate) rotation_quarter_turns: u8,
    pub(crate) individual_target: Option<bool>,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    /// Monotonic counter rejecting stale right-pane decode/rotation completions.
    pub(crate) generation: u64,
    /// Cancellation token for the in-flight right-pane decode, if any.
    pub(crate) cancellation: Option<DecodeCancellation>,
    /// Siblings of `path` in its own folder, so the right pane steps through
    /// its directory independently of the left pane's.
    pub(crate) navigation: FolderNavigation,
    /// Size of `path` on disk, surfaced beside the left pane's in the status
    /// bar. Read alongside the decode rather than on the render path.
    pub(crate) file_size: Option<u64>,
    /// Defers the fit reset until the incoming decode lands. Navigation must
    /// not re-scale the outgoing image, which stays on screen until then.
    pending_fit_reset: bool,
    /// Screen-space pane bounds captured each frame, used to anchor
    /// scroll-wheel zoom on the cursor position.
    pub(crate) left_pane_bounds: Option<Bounds<Pixels>>,
    pub(crate) right_pane_bounds: Option<Bounds<Pixels>>,
    /// Screen-space bounds of each pane's image frame, including the pan
    /// offset.
    pub(crate) left_image_bounds: Option<Bounds<Pixels>>,
    pub(crate) right_image_bounds: Option<Bounds<Pixels>>,
    pub(crate) left_resample: crate::display_resample::ResamplePreview,
    pub(crate) right_resample: crate::display_resample::ResamplePreview,
}

impl ComparisonState {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            image: None,
            rotated_image: None,
            viewport: ViewportState::default(),
            rotation_quarter_turns: 0,
            individual_target: None,
            loading: true,
            error: None,
            generation: 0,
            cancellation: None,
            navigation: FolderNavigation::default(),
            file_size: None,
            pending_fit_reset: false,
            left_pane_bounds: None,
            right_pane_bounds: None,
            left_image_bounds: None,
            right_image_bounds: None,
            left_resample: Default::default(),
            right_resample: Default::default(),
        }
    }

    /// Cancel any running right-pane decode and advance the generation counter.
    pub(crate) fn cancel_in_flight(&mut self) {
        if let Some(cancel) = self.cancellation.take() {
            cancel.cancel();
        }
        self.generation = self.generation.wrapping_add(1);
    }

    /// Point the pane at a new file, cancelling any earlier decode. The
    /// previous bitmap stays in `image` until the replacement decodes so
    /// navigation does not flash an empty frame.
    pub(crate) fn begin_load(
        &mut self,
        path: PathBuf,
    ) -> (u64, DecodeCancellation, Option<PreparedImage>) {
        self.cancel_in_flight();
        let cancellation = DecodeCancellation::default();
        self.cancellation = Some(cancellation.clone());
        self.path = path;
        self.loading = true;
        self.error = None;
        self.file_size = None;
        self.rotation_quarter_turns = 0;
        let retired_rotated = self.rotated_image.take();
        self.pending_fit_reset = true;
        (self.generation, cancellation, retired_rotated)
    }

    /// Consume a deferred fit reset. Taking rather than reading makes this a
    /// no-op on every later call, so animation frames are safe.
    pub(crate) fn take_pending_fit_reset(&mut self) -> bool {
        std::mem::take(&mut self.pending_fit_reset)
    }

    /// Drop both bitmaps and release their GPUI sprite-atlas textures.
    pub(crate) fn clear_image_and_drop(&mut self, mut window: Option<&mut Window>, cx: &mut App) {
        if let Some(image) = self.image.take() {
            cx.drop_image(image.render_image(), window.as_deref_mut());
        }
        if let Some(rotated) = self.rotated_image.take() {
            cx.drop_image(rotated.render_image(), window);
        }
    }

    /// Replace the right-pane canonical bitmap and release the previous texture.
    pub(crate) fn replace_image_and_drop(
        &mut self,
        image: PreparedImage,
        window: Option<&mut Window>,
        cx: &mut App,
    ) {
        if let Some(previous) = self.image.replace(image) {
            cx.drop_image(previous.render_image(), window);
        }
    }

    /// Replace the cached rotated bitmap and release the previous texture.
    pub(crate) fn set_rotated_image_and_drop(
        &mut self,
        image: Option<PreparedImage>,
        window: Option<&mut Window>,
        cx: &mut App,
    ) {
        if let Some(previous) = self.rotated_image.take() {
            cx.drop_image(previous.render_image(), window);
        }
        self.rotated_image = image;
    }

    /// Image the right pane should draw: the rotated copy while a rotation is
    /// active, otherwise the canonical decode. Frame geometry and resample
    /// keys must both derive from this so they agree with the bitmap actually
    /// on screen.
    pub(crate) fn display_image(&self) -> Option<&PreparedImage> {
        if self.rotation_quarter_turns.is_multiple_of(4) {
            self.image.as_ref()
        } else {
            self.rotated_image.as_ref().or(self.image.as_ref())
        }
    }

    /// Rebuild `rotated_image` from `image`. Large bitmaps return
    /// `Some((source, turns, generation))` so the caller can offload
    /// `rotate_bgra8` to a background thread.
    pub(crate) fn rebuild_rotated_image(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut App,
    ) -> Option<(PreparedImage, u8, u64)> {
        self.set_rotated_image_and_drop(None, window, cx);
        let turns = self.rotation_quarter_turns % 4;
        if turns == 0 {
            return None;
        }
        let image = self.image.as_ref()?;
        let (width, height) = image.dimensions();
        if u64::from(width).saturating_mul(u64::from(height)) > ASYNC_ROTATE_PIXEL_THRESHOLD {
            return Some((image.clone(), turns, self.generation));
        }
        self.rotated_image = image
            .pixels_bgra8()
            .and_then(|pixels| rotate_bgra8(pixels, width, height, turns).ok())
            .map(PreparedImage::from_decoded);
        None
    }
}

/// Release all GPUI sprite-atlas textures and cancel in-flight CPU jobs owned
/// by an exiting or replaced comparison session.
pub(crate) fn retire_comparison_state(
    mut state: ComparisonState,
    mut window: Option<&mut Window>,
    cx: &mut App,
) {
    state.cancel_in_flight();
    state
        .left_resample
        .invalidate_and_drop(window.as_deref_mut(), cx);
    state
        .right_resample
        .invalidate_and_drop(window.as_deref_mut(), cx);
    state.clear_image_and_drop(window, cx);
}

/// Next target after a pane chip is clicked: clicking the pane that is
/// already targeted clears the target so both panes move together again,
/// clicking the other pane moves the target across.
pub(crate) fn next_pane_target(current: Option<bool>, clicked_right: bool) -> Option<bool> {
    if current == Some(clicked_right) {
        None
    } else {
        Some(clicked_right)
    }
}

/// Per-pane figures rendered as a status-bar chip while comparing.
///
/// Every field is optional: a pane that has not decoded yet still gets a chip
/// so the two panes keep their places instead of the bar reflowing once the
/// image arrives.
pub(crate) struct PaneSummary {
    pub(crate) label: &'static str,
    pub(crate) position: Option<(usize, usize)>,
    pub(crate) dimensions: Option<(u32, u32)>,
    pub(crate) file_size: Option<u64>,
    /// True when this pane receives the current transform commands. Both chips
    /// read as selected while no pane is individually targeted.
    pub(crate) selected: bool,
}

/// Effective on-screen size of an image in a pane, following the renderer's
/// fit-or-zoom rule. Returns `None` while dimensions are unknown.
pub(crate) fn pane_display_size(
    viewport: &ViewportState,
    dimensions: (u32, u32),
    pane_size: Option<gpui_kit::Size<Pixels>>,
) -> Option<(f32, f32)> {
    let scale = match viewport.fit_mode {
        FitMode::FitToWindow => {
            let pane_size = pane_size?;
            pane_fit_scale(pane_size, dimensions)
        }
        _ => viewport.zoom,
    };
    let width = dimensions.0 as f32 * scale;
    let height = dimensions.1 as f32 * scale;
    (width > 0.0 && height > 0.0).then_some((width, height))
}

fn pane_resample_key(
    dimensions: (u32, u32),
    path: &std::path::Path,
    filter: lumia_core::ResampleFilter,
    rotation_quarter_turns: u8,
    viewport: &ViewportState,
    pane_bounds: Option<Bounds<Pixels>>,
) -> Option<ResampleKey> {
    let (width, height) = pane_display_size(viewport, dimensions, pane_bounds.map(|b| b.size))?;
    Some(ResampleKey {
        path: path.to_path_buf(),
        filter,
        width: width.round().max(1.0) as u32,
        height: height.round().max(1.0) as u32,
        region: None,
        source_dimensions: None,
        rotation_quarter_turns: rotation_quarter_turns % 4,
        pixels: None,
    })
}

impl LumiaApp {
    /// Summaries for the left (A) and right (B) panes, in display order.
    /// `None` outside comparison mode, where the status bar shows a single
    /// folder position instead.
    pub(crate) fn comparison_pane_summaries(&self) -> Option<[PaneSummary; 2]> {
        let state = self.comparison.as_ref()?;
        let target = state.individual_target;
        let right_position = state
            .navigation
            .current_index(&state.path)
            .map(|index| (index + 1, state.navigation.len()));
        Some([
            PaneSummary {
                label: "A",
                position: self.current_image_position(),
                dimensions: self.viewer.display_dimensions(),
                file_size: self.loads.file_metadata().map(|meta| meta.size_bytes),
                selected: target != Some(true),
            },
            PaneSummary {
                label: "B",
                position: right_position,
                dimensions: state.display_image().map(PreparedImage::dimensions),
                file_size: state.file_size,
                selected: target != Some(false),
            },
        ])
    }

    /// Select a pane as the target for transform commands, or clear the
    /// selection when the same pane is clicked again.
    pub(crate) fn select_comparison_pane(&mut self, right: bool, cx: &mut Context<Self>) {
        let Some(state) = self.comparison.as_mut() else {
            return;
        };
        state.individual_target = next_pane_target(state.individual_target, right);
        cx.notify();
    }

    /// Viewport currently targeted by zoom and fit controls: the right pane
    /// when individually targeted in comparison mode, otherwise the main viewer.
    pub(crate) fn active_target_viewport(&self) -> &ViewportState {
        match self.comparison.as_ref() {
            Some(state) if state.individual_target == Some(true) => &state.viewport,
            _ => self.viewer.viewport(),
        }
    }

    /// Effective scale of the viewport comparison input currently targets;
    /// drives the status-bar zoom readout.
    pub(crate) fn comparison_zoom_fraction(&self) -> Option<f32> {
        let state = self.comparison.as_ref()?;
        let (viewport, dimensions, bounds) = match state.individual_target {
            Some(true) => (
                &state.viewport,
                state.display_image().map(PreparedImage::dimensions),
                state.right_pane_bounds,
            ),
            _ => (
                self.viewer.viewport(),
                self.viewer.display_dimensions(),
                state.left_pane_bounds,
            ),
        };
        match viewport.fit_mode {
            lumia_core::FitMode::FitToWindow => {
                let dimensions = dimensions?;
                bounds.map(|bounds| pane_fit_scale(bounds.size, dimensions))
            }
            _ => Some(viewport.zoom),
        }
    }
}
