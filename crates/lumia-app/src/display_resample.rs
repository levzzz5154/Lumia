use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{App, Context, RenderImage, WeakEntity, Window};
use lumia_core::{DecodeCancellation, ImageLoadError, ResampleFilter};

use crate::app::LumiaApp;
use crate::load_state::PreparedImage;
use crate::resample_job::run_resample_job;
use crate::util::is_svg_path;

/// Quiet period after the last zoom change before a resample job runs, so
/// continuous scroll gestures do not queue repeated full-image resizes.
const RESAMPLE_DEBOUNCE: Duration = Duration::from_millis(90);
/// Upper bound on resampled bitmap size; larger targets keep GPU sampling.
const MAX_RESAMPLE_PIXELS: u64 = 16 * 1024 * 1024;

/// Identifies one display-sized bitmap: source file, filter, and the rounded
/// on-screen pixel size it was produced for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResampleKey {
    pub(crate) path: std::path::PathBuf,
    pub(crate) filter: ResampleFilter,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) region: Option<lumia_core::ImagePixelRect>,
    pub(crate) source_dimensions: Option<(u32, u32)>,
    /// Clockwise quarter-turn rotation (0..4) of the source bitmap.
    pub(crate) rotation_quarter_turns: u8,
    /// Draw crisp pixels instead of applying `filter` (GPU path only).
    pub(crate) pixels: Option<PixelView>,
}

/// High-zoom display that keeps source pixels as squares: nearest neighbour
/// with edges blended by coverage, so non-integer zooms do not shimmer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PixelView {
    pub(crate) grid: bool,
}

/// Which cached preview a background job writes back into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResampleSlot {
    MainDisplay,
    ComparisonLeft,
    ComparisonRight,
}

pub(crate) struct ResampleRequest {
    pub(crate) key: ResampleKey,
    pub(crate) source: ResampleSource,
}

pub(crate) enum ResampleSource {
    Bitmap(Arc<RenderImage>),
    Raster(lumia_core::LargeImageRaster),
}

/// Caches one filtered, display-sized bitmap per slot and schedules the
/// debounced background jobs that produce it. While a new scale is being
/// processed, the previous bitmap keeps rendering (stretched by the frame),
/// so the selected filter stays visible during zoom gestures.
#[derive(Default)]
pub(crate) struct ResamplePreview {
    key: Option<ResampleKey>,
    /// Key the cached `image` was actually produced for. Distinct from `key`,
    /// which is overwritten as soon as a new job is scheduled.
    ready_key: Option<ResampleKey>,
    pending: bool,
    generation: u64,
    image: Option<PreparedImage>,
    cancel: Option<DecodeCancellation>,
    pub(crate) error: Option<String>,
}

impl ResamplePreview {
    /// The bitmap for exactly `key`, if one has finished processing.
    pub(crate) fn ready(&self, key: &ResampleKey) -> Option<PreparedImage> {
        match &self.ready_key {
            Some(current) if *current == *key && !self.pending => self.image.clone(),
            _ => None,
        }
    }

    /// The most recent finished region bitmap for `key`'s document, with the
    /// region it covers and the full destination grid that region belongs to.
    pub(crate) fn latest_region(
        &self,
        key: &ResampleKey,
    ) -> Option<(PreparedImage, lumia_core::ImagePixelRect, (u32, u32))> {
        let ready = self.ready_key.as_ref()?;
        let same_source = ready.path == key.path
            && ready.filter == key.filter
            && ready.source_dimensions == key.source_dimensions
            && ready.rotation_quarter_turns == key.rotation_quarter_turns;
        same_source
            .then(|| {
                Some((
                    self.image.clone()?,
                    ready.region?,
                    (ready.width, ready.height),
                ))
            })
            .flatten()
    }

    /// The most recent finished bitmap, but only while it was resampled from
    /// `path`.
    pub(crate) fn latest_for(&self, path: &Path) -> Option<PreparedImage> {
        match &self.ready_key {
            Some(key) if key.path == path => self.image.clone(),
            _ => None,
        }
    }

    pub(crate) fn latest_for_rotation(
        &self,
        path: &Path,
        rotation_quarter_turns: u8,
    ) -> Option<PreparedImage> {
        let turns = rotation_quarter_turns % 4;
        match &self.ready_key {
            Some(key) if key.path == path && key.rotation_quarter_turns == turns => {
                self.image.clone()
            }
            _ => None,
        }
    }

    /// Drop the cached bitmap and abandon any running job, returning the
    /// retired image so callers can drop its GPU sprite-atlas texture.
    pub(crate) fn invalidate(&mut self) -> Option<PreparedImage> {
        self.cancel_job();
        self.generation = self.generation.wrapping_add(1);
        self.key = None;
        self.ready_key = None;
        self.pending = false;
        self.error = None;
        self.image.take()
    }

    pub(crate) fn invalidate_and_drop(&mut self, window: Option<&mut Window>, cx: &mut App) {
        if let Some(image) = self.invalidate() {
            cx.drop_image(image.render_image(), window);
        }
    }

    /// Schedule (or drop) the pending request for this preview. Passing
    /// `None` clears any completed or in-flight work.
    pub(crate) fn request(
        &mut self,
        request: Option<ResampleRequest>,
        slot: ResampleSlot,
        handle: WeakEntity<LumiaApp>,
        window: Option<&mut Window>,
        cx: &mut Context<LumiaApp>,
    ) {
        let Some(request) = request else {
            if self.key.is_some() || self.image.is_some() {
                self.invalidate_and_drop(window, cx);
            }
            return;
        };
        let already_handled = match &self.key {
            Some(key) => {
                *key == request.key
                    && (self.pending
                        || self.ready_key.as_ref() == Some(&request.key)
                        || self.error.is_some())
            }
            None => false,
        };
        if already_handled {
            return;
        }
        // A pan keeps the destination grid and needs no settling time; only a
        // scale change waits for the gesture to pause.
        let same_grid = self.ready_key.as_ref().is_some_and(|ready| {
            request.key.region.is_some()
                && ready.region.is_some()
                && ready.path == request.key.path
                && ready.rotation_quarter_turns == request.key.rotation_quarter_turns
                && (ready.width, ready.height) == (request.key.width, request.key.height)
        });
        let debounce = if same_grid {
            Duration::ZERO
        } else {
            RESAMPLE_DEBOUNCE
        };
        // Supersede any running job and keep the old bitmap on screen until
        // the replacement finishes.
        self.cancel_job();
        self.generation += 1;
        let generation = self.generation;
        self.key = Some(request.key.clone());
        self.pending = true;
        self.error = None;

        let cancel = DecodeCancellation::default();
        self.cancel = Some(cancel.clone());

        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(debounce).await;
            if cancel.is_cancelled() {
                return;
            }
            let ResampleRequest { key, source } = request;
            let job_key = key.clone();
            let job_cancel = cancel.clone();
            let result = cx
                .background_executor()
                .spawn(async move { run_resample_job(source, &job_key, &job_cancel) })
                .await;
            if cancel.is_cancelled() {
                return;
            }
            let _ = handle.update(cx, |this, cx| {
                if this.complete_resample(slot, generation, key, result, cx) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn cancel_job(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
    }

    fn complete(
        &mut self,
        generation: u64,
        key: ResampleKey,
        result: Result<Option<PreparedImage>, ImageLoadError>,
    ) -> bool {
        if generation != self.generation {
            return false;
        }
        match &self.key {
            Some(current) if *current == key => {}
            _ => return false,
        }
        self.pending = false;
        self.cancel = None;
        // A failed resize leaves the previous bitmap in place.
        match result {
            Ok(prepared) => {
                if prepared.is_some() {
                    self.image = prepared;
                    self.ready_key = Some(key);
                } else {
                    self.error = Some("Image pixels are unavailable for resampling".into());
                }
                true
            }
            Err(ImageLoadError::Cancelled) => false,
            Err(error) => {
                self.error = Some(error.to_string());
                true
            }
        }
    }
}

fn resolve_slot(this: &mut LumiaApp, slot: ResampleSlot) -> Option<&mut ResamplePreview> {
    match slot {
        ResampleSlot::MainDisplay => Some(&mut this.display_resample),
        ResampleSlot::ComparisonLeft => Some(&mut this.comparison.as_mut()?.left_resample),
        ResampleSlot::ComparisonRight => Some(&mut this.comparison.as_mut()?.right_resample),
    }
}

impl LumiaApp {
    pub(crate) fn complete_resample(
        &mut self,
        slot: ResampleSlot,
        generation: u64,
        key: ResampleKey,
        result: Result<Option<PreparedImage>, ImageLoadError>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(preview) = resolve_slot(self, slot) else {
            return false;
        };
        let previous = preview.image.clone();
        let changed = preview.complete(generation, key, result);
        // Release the superseded bitmap's GPU texture; region outputs are
        // replaced often and would otherwise accumulate in the atlas.
        if let Some(previous) = previous.map(|image| image.render_image()) {
            let replaced = preview
                .image
                .as_ref()
                .is_none_or(|image| !Arc::ptr_eq(&image.render_image(), &previous));
            if replaced {
                cx.drop_image(previous, None);
            }
        }
        changed
    }

    /// Refresh the pending resample requests for the main viewer and, when
    /// comparison mode is active, both comparison panes.
    pub(crate) fn schedule_viewer_resamples(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // With a GPU resampler every filter is drawn as a visible region;
        // without one only Magic Kernel Sharp takes that path, on the CPU.
        let gpu = self.gpu_display.prepare(window).is_some();
        if gpu || self.settings.resample_filter == ResampleFilter::MagicKernelSharp {
            self.schedule_magic_resamples(window, cx);
            return;
        }
        if self.comparison.is_some()
            && self.viewer.rotation_quarter_turns() == 0
            && self.large_image.is_preview_ready()
            && self.large_image.begin_raster_build()
        {
            self.start_large_image_raster_build(cx);
        }
        let filter = self.settings.resample_filter;
        let handle = self.self_handle.clone();
        let rotation = self.viewer.rotation_quarter_turns() % 4;

        let main_display = self.scaled_image_size(window);
        // Tiled sources already have a preview and a detail layer. Animated
        // and SVG documents bypass CPU resampling as well.
        let base = self.loads.display_image(rotation).filter(|_| {
            !self.loads.is_animated()
                && !self
                    .image_path()
                    .is_some_and(|path| self.large_image.is_active(path) || is_svg_path(path))
        });
        let main_request =
            plan_display_resample(base, self.image_path(), filter, rotation, main_display);
        let comparison_requests = self.comparison.as_ref().map(|state| {
            let main_viewport = *self.viewer.viewport();
            let mut left_request = match (base, self.image_path(), state.left_pane_bounds) {
                (Some(source), Some(path), Some(bounds)) => crate::comparison::pane_display_size(
                    &main_viewport,
                    source.dimensions(),
                    Some(bounds.size),
                )
                .and_then(|display| build_request(source, path, filter, rotation, display)),
                _ => None,
            };
            if rotation == 0 {
                if let (Some(raster), Some(path), Some(bounds)) = (
                    self.large_image.raster(),
                    self.image_path(),
                    state.left_pane_bounds,
                ) {
                    left_request = crate::comparison::pane_display_size(
                        &main_viewport,
                        raster.dimensions(),
                        Some(bounds.size),
                    )
                    .and_then(|display| {
                        let width = display.0.round().max(1.0) as u32;
                        let height = display.1.round().max(1.0) as u32;
                        (u64::from(width) * u64::from(height) <= MAX_RESAMPLE_PIXELS).then(|| {
                            ResampleRequest {
                                key: ResampleKey {
                                    path: path.to_path_buf(),
                                    filter,
                                    width,
                                    height,
                                    region: None,
                                    source_dimensions: None,
                                    rotation_quarter_turns: 0,
                                    pixels: None,
                                },
                                source: ResampleSource::Raster(raster),
                            }
                        })
                    });
                }
            }
            let right_request = match (state.display_image(), state.right_pane_bounds) {
                (Some(source), Some(bounds)) if !is_svg_path(&state.path) => {
                    crate::comparison::pane_display_size(
                        &state.viewport,
                        source.dimensions(),
                        Some(bounds.size),
                    )
                    .and_then(|display| {
                        build_request(
                            source,
                            &state.path,
                            filter,
                            state.rotation_quarter_turns % 4,
                            display,
                        )
                    })
                }
                _ => None,
            };
            (left_request, right_request)
        });

        self.display_resample.request(
            main_request,
            ResampleSlot::MainDisplay,
            handle.clone(),
            Some(window),
            cx,
        );
        if let (Some(state), Some((left_request, right_request))) =
            (self.comparison.as_mut(), comparison_requests)
        {
            state.left_resample.request(
                left_request,
                ResampleSlot::ComparisonLeft,
                handle.clone(),
                Some(window),
                cx,
            );
            state.right_resample.request(
                right_request,
                ResampleSlot::ComparisonRight,
                handle,
                Some(window),
                cx,
            );
        }
    }
}

fn plan_display_resample(
    source: Option<&PreparedImage>,
    path: Option<&Path>,
    filter: ResampleFilter,
    rotation_quarter_turns: u8,
    display_size: Option<(f32, f32)>,
) -> Option<ResampleRequest> {
    let (source, path) = match (source, path) {
        (Some(source), Some(path)) => (source, path),
        _ => return None,
    };
    build_request(source, path, filter, rotation_quarter_turns, display_size?)
}

fn build_request(
    source: &PreparedImage,
    path: &Path,
    filter: ResampleFilter,
    rotation_quarter_turns: u8,
    display_size: (f32, f32),
) -> Option<ResampleRequest> {
    let (source_width, source_height) = source.dimensions();
    let target_width = display_size.0.round().max(1.0) as u32;
    let target_height = display_size.1.round().max(1.0) as u32;
    if target_width == source_width && target_height == source_height {
        return None;
    }
    if u64::from(target_width) * u64::from(target_height) > MAX_RESAMPLE_PIXELS {
        return None;
    }
    Some(ResampleRequest {
        key: ResampleKey {
            path: path.to_path_buf(),
            filter,
            width: target_width,
            height: target_height,
            region: None,
            source_dimensions: None,
            rotation_quarter_turns: rotation_quarter_turns % 4,
            pixels: None,
        },
        source: ResampleSource::Bitmap(source.render_image()),
    })
}

/// Scale at which an image fits inside a pane of the given size; mirrors the
/// comparison renderer's fit computation.
pub(crate) fn pane_fit_scale(
    pane_size: gpui_kit::Size<gpui_kit::Pixels>,
    dimensions: (u32, u32),
) -> f32 {
    let width = f32::from(pane_size.width).max(1.0);
    let height = f32::from(pane_size.height).max(1.0);
    (width / dimensions.0 as f32).min(height / dimensions.1 as f32)
}

#[cfg(test)]
#[path = "display_resample_tests.rs"]
mod tests;
