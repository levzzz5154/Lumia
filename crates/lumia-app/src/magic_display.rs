//! Strict MKS display path: filter only visible output pixels, never an
//! unfiltered preview or an oversized full-image texture as a substitute for
//! that output. Only earlier MKS output may stand in while a job is running.
use std::path::Path;

use gpui_kit::{
    canvas, div, point, px, size, AnyElement, Bounds, Context, IntoElement, ParentElement, Styled,
    Window,
};
use lumia_core::{ImagePixelRect, ResampleFilter};

use crate::{
    app::LumiaApp,
    display_resample::{
        PixelView, ResampleKey, ResamplePreview, ResampleRequest, ResampleSlot, ResampleSource,
    },
    util::is_svg_path,
};

// The filtered region extends past the viewport so a pan is served from
// pixels that already exist. Its edges sit on a coarse grid: the request only
// changes when the view crosses a grid line, and by then the previous region
// still has `OVERSCAN - SNAP` physical pixels of travel left in it.
const SNAP: u32 = 256;
const OVERSCAN: u32 = 512;

#[derive(Clone)]
pub(crate) struct Geometry {
    pub(crate) key: ResampleKey,
    /// Top-left of the visible part of the image, in logical pixels.
    visible: (f32, f32),
    /// Logical display size and pan offset used to place the image in its pane.
    pub(crate) display: (f32, f32),
    pub(crate) pan: (f32, f32),
}

#[allow(clippy::too_many_arguments)]
fn geometry(
    path: &Path,
    filter: ResampleFilter,
    dimensions: (u32, u32),
    rotation_quarter_turns: u8,
    display: (f32, f32),
    viewport: (f32, f32),
    pan: (f32, f32),
    density: f32,
) -> Option<Geometry> {
    if ![display.0, display.1, viewport.0, viewport.1, density]
        .iter()
        .all(|v| v.is_finite() && *v > 0.0)
    {
        return None;
    }
    let width = (display.0 * density).round().max(1.0) as u32;
    let height = (display.1 * density).round().max(1.0) as u32;
    // Work in the full destination's pixel grid, preserving filter phase on pan.
    let left = (viewport.0 - display.0) * 0.5 + pan.0;
    let top = (viewport.1 - display.1) * 0.5 + pan.1;
    let x_scale = width as f32 / display.0;
    let y_scale = height as f32 / display.1;
    let x = ((-left * x_scale).floor().max(0.0) as u32).min(width);
    let y = ((-top * y_scale).floor().max(0.0) as u32).min(height);
    let right = (((viewport.0 - left) * x_scale).ceil().max(0.0) as u32).min(width);
    let bottom = (((viewport.1 - top) * y_scale).ceil().max(0.0) as u32).min(height);
    if x >= right || y >= bottom {
        return None;
    }
    let visible = (x as f32 / x_scale, y as f32 / y_scale);
    let grow = |start: u32, end: u32, limit: u32| {
        (
            (start / SNAP * SNAP).saturating_sub(OVERSCAN),
            (end.div_ceil(SNAP) * SNAP)
                .saturating_add(OVERSCAN)
                .min(limit),
        )
    };
    let (x, right) = grow(x, right, width);
    let (y, bottom) = grow(y, bottom, height);
    Some(Geometry {
        key: ResampleKey {
            path: path.to_path_buf(),
            filter,
            width,
            height,
            region: Some(ImagePixelRect::new(x, y, right - x, bottom - y)),
            source_dimensions: Some(dimensions),
            rotation_quarter_turns: rotation_quarter_turns % 4,
            pixels: None,
        },
        visible,
        display,
        pan,
    })
}

impl LumiaApp {
    pub(crate) fn uses_magic_display(&self) -> bool {
        self.gpu_display.is_active()
            || self.settings.resample_filter == ResampleFilter::MagicKernelSharp
    }

    fn magic_slot_path(&self, slot: ResampleSlot) -> Option<&Path> {
        match slot {
            ResampleSlot::MainDisplay | ResampleSlot::ComparisonLeft => {
                if self.loads.is_transitioning() {
                    self.loads.display_path().or_else(|| self.image_path())
                } else {
                    self.image_path()
                }
            }
            ResampleSlot::ComparisonRight => self.comparison.as_ref().map(|s| s.path.as_path()),
        }
    }

    pub(crate) fn magic_geometry(&self, slot: ResampleSlot, window: &Window) -> Option<Geometry> {
        let main = !matches!(slot, ResampleSlot::ComparisonRight);
        let state = self.comparison.as_ref();
        let (path, dimensions, rotation, display, viewport_size, viewport) = if main {
            let dimensions = self.displayed_source_dimensions()?;
            let rotation = self
                .loads
                .display_rotation_quarter_turns(self.viewer.rotation_quarter_turns());
            let viewport = self.viewer.viewport();
            let path = self.magic_slot_path(slot)?;
            if matches!(slot, ResampleSlot::ComparisonLeft) {
                let bounds = state?.left_pane_bounds?;
                (
                    path,
                    dimensions,
                    rotation,
                    crate::comparison::pane_display_size(viewport, dimensions, Some(bounds.size))?,
                    (f32::from(bounds.size.width), f32::from(bounds.size.height)),
                    viewport,
                )
            } else {
                (
                    path,
                    dimensions,
                    rotation,
                    self.scaled_image_size(window)?,
                    self.viewer_available_size(window),
                    viewport,
                )
            }
        } else {
            let state = state?;
            let dimensions = state.display_image()?.dimensions();
            let bounds = state.right_pane_bounds?;
            (
                &*state.path,
                dimensions,
                state.rotation_quarter_turns % 4,
                crate::comparison::pane_display_size(
                    &state.viewport,
                    dimensions,
                    Some(bounds.size),
                )?,
                (f32::from(bounds.size.width), f32::from(bounds.size.height)),
                &state.viewport,
            )
        };
        let source_dimensions = self
            .magic_source(slot)
            .map(|source| match source {
                ResampleSource::Raster(raster) => raster.dimensions(),
                ResampleSource::Bitmap(image) => {
                    let size = image.size(0);
                    (size.width.0 as u32, size.height.0 as u32)
                }
            })
            .unwrap_or(dimensions);
        let mut geometry = geometry(
            path,
            self.settings.resample_filter,
            source_dimensions,
            rotation,
            display,
            viewport_size,
            (viewport.pan_x, viewport.pan_y),
            window.scale_factor(),
        )?;
        // Pixel view is drawn by the GPU shader only; the CPU job has no
        // equivalent and keeps the selected filter.
        let zoom_percent = display.0 / dimensions.0.max(1) as f32 * 100.0;
        geometry.key.pixels = self
            .settings
            .pixel_view_zoom
            .filter(|from| self.gpu_display.is_active() && zoom_percent >= *from as f32)
            .map(|_| PixelView {
                grid: self.settings.pixel_grid,
            });
        Some(geometry)
    }

    fn magic_source(&self, slot: ResampleSlot) -> Option<ResampleSource> {
        if matches!(slot, ResampleSlot::ComparisonRight) {
            return Some(ResampleSource::Bitmap(
                self.comparison.as_ref()?.display_image()?.render_image(),
            ));
        }
        if !self.loads.is_transitioning() && self.viewer.rotation_quarter_turns() == 0 {
            if let Some(raster) = self.large_image.raster() {
                return Some(ResampleSource::Raster(raster));
            }
            if self
                .image_path()
                .is_some_and(|p| self.large_image.is_active(p))
                && !self.large_image.is_preview_ready()
            {
                return None;
            }
        }
        self.loads
            .display_image(self.viewer.rotation_quarter_turns())
            .map(|image| ResampleSource::Bitmap(image.render_image()))
    }

    pub(crate) fn schedule_magic_resamples(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.viewer.rotation_quarter_turns() == 0
            && self.large_image.is_preview_ready()
            && self.large_image.begin_raster_build()
        {
            self.start_large_image_raster_build(cx);
        }
        let comparison_gpu_blocked =
            self.comparison.is_some() && self.comparison_canvas_exceeds_gpu(window);
        if comparison_gpu_blocked {
            self.gpu_display.mark_comparison_composite_unavailable();
        }
        for slot in [
            ResampleSlot::MainDisplay,
            ResampleSlot::ComparisonLeft,
            ResampleSlot::ComparisonRight,
        ] {
            if self.magic_slot_path(slot).is_some_and(is_svg_path) {
                continue;
            }
            if matches!(slot, ResampleSlot::MainDisplay)
                && self.loads.is_animated()
                && !self.gpu_display.is_active()
            {
                self.display_resample.invalidate_and_drop(Some(window), cx);
                continue;
            }
            let active = matches!(slot, ResampleSlot::MainDisplay) == self.comparison.is_none();
            let request = active
                .then(|| {
                    let geometry = self.magic_geometry(slot, window)?;
                    Some(ResampleRequest {
                        key: geometry.key,
                        source: self.magic_source(slot)?,
                    })
                })
                .flatten();
            let allow_gpu = !(comparison_gpu_blocked && !matches!(slot, ResampleSlot::MainDisplay));
            // The GPU filters the region within this frame; anything it
            // cannot hold falls through to the background CPU job.
            let request = match (request, allow_gpu, self.gpu_display.prepare(window)) {
                (Some(request), true, Some(gpu)) => gpu.render(slot, request).err().map(|r| *r),
                (request, _, gpu) => {
                    if let Some(gpu) = gpu {
                        if active {
                            gpu.clear_output(slot);
                        } else {
                            gpu.clear(slot);
                        }
                    }
                    request
                }
            };
            let on_gpu = request.is_none() && allow_gpu && self.gpu_display.output_ready(slot);
            let handle = self.self_handle.clone();
            let preview = match slot {
                ResampleSlot::MainDisplay => &mut self.display_resample,
                ResampleSlot::ComparisonLeft => {
                    let Some(state) = self.comparison.as_mut() else {
                        continue;
                    };
                    &mut state.left_resample
                }
                ResampleSlot::ComparisonRight => {
                    let Some(state) = self.comparison.as_mut() else {
                        continue;
                    };
                    &mut state.right_resample
                }
            };
            if on_gpu {
                preview.invalidate_and_drop(Some(window), cx);
            } else {
                preview.request(request, slot, handle, Some(window), cx);
            }
        }
        self.update_comparison_composite(window);
    }

    pub(crate) fn render_magic_content(
        &self,
        slot: ResampleSlot,
        window: &Window,
    ) -> Option<AnyElement> {
        if !self.uses_magic_display() {
            return None;
        }
        if self.magic_slot_path(slot).is_some_and(is_svg_path) {
            return None;
        }
        if matches!(slot, ResampleSlot::MainDisplay)
            && self.loads.is_animated()
            && !self.gpu_display.is_active()
        {
            return None;
        }
        let mut content = div().relative().size_full();
        let preview: Option<&ResamplePreview> = match slot {
            ResampleSlot::MainDisplay => Some(&self.display_resample),
            ResampleSlot::ComparisonLeft => self.comparison.as_ref().map(|s| &s.left_resample),
            ResampleSlot::ComparisonRight => self.comparison.as_ref().map(|s| &s.right_resample),
        };
        let geometry = self.magic_geometry(slot, window);
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if !(self.gpu_display.is_comparison_composite_unavailable()
            && !matches!(slot, ResampleSlot::MainDisplay))
        {
            if let Some((texture, region)) = geometry
                .as_ref()
                .and_then(|geometry| self.gpu_display.output(slot, &geometry.key))
            {
                let density = window.scale_factor();
                content = content.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let origin = point(
                                px((f32::from(bounds.origin.x) * density).round() / density),
                                px((f32::from(bounds.origin.y) * density).round() / density),
                            );
                            let target = Bounds::new(
                                origin
                                    + point(
                                        px(region.x as f32 / density),
                                        px(region.y as f32 / density),
                                    ),
                                size(
                                    px(region.width as f32 / density),
                                    px(region.height as f32 / density),
                                ),
                            );
                            window.paint_surface(
                                target,
                                texture,
                                size(
                                    gpui_kit::DevicePixels(region.width as i32),
                                    gpui_kit::DevicePixels(region.height as i32),
                                ),
                            );
                        },
                    )
                    .absolute()
                    .size_full(),
                );
                return Some(content.into_any_element());
            }
        }
        if let (Some(geometry), Some(preview)) = (geometry, preview) {
            if let Some((image, region, grid)) = preview.latest_region(&geometry.key) {
                let x_scale = geometry.key.width as f32 / grid.0 as f32;
                let y_scale = geometry.key.height as f32 / grid.1 as f32;
                let image = image.render_image();
                let density = window.scale_factor();
                content = content.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let origin = point(
                                px((f32::from(bounds.origin.x) * density).round() / density),
                                px((f32::from(bounds.origin.y) * density).round() / density),
                            );
                            let target = Bounds::new(
                                origin
                                    + point(
                                        px(region.x as f32 * x_scale / density),
                                        px(region.y as f32 * y_scale / density),
                                    ),
                                size(
                                    px(region.width as f32 * x_scale / density),
                                    px(region.height as f32 * y_scale / density),
                                ),
                            );
                            if let Err(error) = window.paint_image(
                                target,
                                target,
                                Default::default(),
                                image,
                                0,
                                false,
                            ) {
                                eprintln!("Magic Kernel Sharp display failed: {error}");
                            }
                        },
                    )
                    .absolute()
                    .size_full(),
                );
            } else if !matches!(slot, ResampleSlot::ComparisonRight)
                && self
                    .image_path()
                    .is_some_and(|p| self.large_image.is_active(p))
                && self.large_image.is_preview_ready()
                && self.large_image.raster().is_none()
            {
                return None;
            } else {
                let message = preview.error.clone().unwrap_or_else(|| {
                    crate::i18n::tr(self.settings.language, crate::i18n::TextKey::LoadingImage)
                        .to_string()
                });
                content = content.child(
                    div()
                        .absolute()
                        .left(px(geometry.visible.0))
                        .top(px(geometry.visible.1))
                        .child(message),
                );
            }
        }
        Some(content.into_any_element())
    }
}

#[cfg(test)]
#[path = "magic_display_tests.rs"]
mod tests;
