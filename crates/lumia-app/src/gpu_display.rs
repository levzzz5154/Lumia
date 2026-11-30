//! Owns the GPU resampler of one viewer window.

use std::sync::Arc;

use gpui_kit::{canvas, point, px, size, AnyElement, Bounds, IntoElement, Pixels, Styled, Window};
use lumia_core::ImagePixelRect;

use crate::app::LumiaApp;
use crate::display_resample::{ResampleKey, ResampleSlot};
use crate::gpu_resample::GpuResampler;
use crate::gpu_resample_pass::{clip_composite_blit, CompositeBlit};

/// Combined comparison-view GPU texture painted in a single `paint_surface` call.
#[derive(Clone)]
pub(crate) struct ComparisonComposite {
    pub(crate) texture: Arc<wgpu::Texture>,
    pub(crate) bounds: Bounds<Pixels>,
    pub(crate) pixel_size: (u32, u32),
    pub(crate) left_included: bool,
    pub(crate) right_included: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct CompositeKey {
    canvas_size: (u32, u32),
    left: Option<(ResampleKey, u64, Option<CompositeBlit>)>,
    right: Option<(ResampleKey, u64, Option<CompositeBlit>)>,
}

/// The resampler for one viewer window, created on first use.
#[derive(Default)]
pub(crate) struct GpuDisplay {
    tried: bool,
    resampler: Option<GpuResampler>,
    comparison_composite: Option<ComparisonComposite>,
    composite_key: Option<CompositeKey>,
    comparison_composite_unavailable: bool,
}

impl GpuDisplay {
    /// Acquire the window's device once; drop everything if it was lost so the
    /// next frame starts over on the recovered device.
    pub(crate) fn prepare(&mut self, window: &Window) -> Option<&mut GpuResampler> {
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            if window.gpu_device_lost() == Some(true) {
                *self = Self::default();
                return None;
            }
            if !self.tried {
                self.tried = true;
                let disabled = std::env::var_os("LUMIA_GPU_RESAMPLE").is_some_and(|v| v == "0");
                self.resampler = (!disabled)
                    .then(|| window.gpu_context())
                    .flatten()
                    .and_then(|context| {
                        context
                            .downcast::<(Arc<wgpu::Device>, Arc<wgpu::Queue>)>()
                            .ok()
                    })
                    .map(|context| GpuResampler::new(context.0, context.1));
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
        let _ = window;
        self.resampler.as_mut()
    }

    pub(crate) fn is_active(&self) -> bool {
        self.resampler.is_some()
    }

    pub(crate) fn max_dimension(&self) -> Option<u32> {
        self.resampler.as_ref().map(GpuResampler::max_dimension)
    }

    pub(crate) fn output_ready(&self, slot: ResampleSlot) -> bool {
        self.resampler
            .as_ref()
            .is_some_and(|resampler| resampler.has_output(slot))
    }

    pub(crate) fn output(
        &self,
        slot: ResampleSlot,
        key: &ResampleKey,
    ) -> Option<(Arc<wgpu::Texture>, ImagePixelRect)> {
        self.resampler.as_ref()?.output(slot, key)
    }

    pub(crate) fn output_epoch(&self, slot: ResampleSlot) -> u64 {
        self.resampler
            .as_ref()
            .map_or(0, |resampler| resampler.output_epoch(slot))
    }

    pub(crate) fn clear_slot(&mut self, slot: ResampleSlot) {
        if let Some(resampler) = self.resampler.as_mut() {
            resampler.clear(slot);
        }
    }

    pub(crate) fn is_comparison_composite_unavailable(&self) -> bool {
        self.comparison_composite_unavailable
    }

    pub(crate) fn mark_comparison_composite_unavailable(&mut self) {
        self.comparison_composite = None;
        self.composite_key = None;
        self.comparison_composite_unavailable = true;
        if let Some(resampler) = self.resampler.as_mut() {
            resampler.clear_composite();
            resampler.clear_output(ResampleSlot::ComparisonLeft);
            resampler.clear_output(ResampleSlot::ComparisonRight);
        }
    }

    pub(crate) fn clear_comparison_composite(&mut self) {
        self.comparison_composite = None;
        self.composite_key = None;
        self.comparison_composite_unavailable = false;
        if let Some(resampler) = self.resampler.as_mut() {
            resampler.clear_composite();
        }
    }

    fn set_comparison_composite(
        &mut self,
        key: CompositeKey,
        bounds: Bounds<Pixels>,
        pixel_size: (u32, u32),
        layers: &[(ResampleSlot, CompositeBlit)],
        left_included: bool,
        right_included: bool,
    ) {
        if self.composite_key.as_ref() == Some(&key) {
            if let Some(existing) = self.comparison_composite.as_mut() {
                existing.bounds = bounds;
                existing.left_included = left_included;
                existing.right_included = right_included;
                return;
            }
        }
        let Some(resampler) = self.resampler.as_mut() else {
            self.clear_comparison_composite();
            return;
        };
        let Some(texture) = resampler.composite_slots(pixel_size, layers) else {
            self.mark_comparison_composite_unavailable();
            return;
        };
        self.comparison_composite_unavailable = false;
        self.composite_key = Some(key);
        self.comparison_composite = Some(ComparisonComposite {
            texture,
            bounds,
            pixel_size,
            left_included,
            right_included,
        });
    }

    pub(crate) fn comparison_composite(&self) -> Option<&ComparisonComposite> {
        self.comparison_composite.as_ref()
    }

    pub(crate) fn comparison_includes(&self, slot: ResampleSlot) -> bool {
        self.comparison_composite
            .as_ref()
            .is_some_and(|composite| match slot {
                ResampleSlot::ComparisonLeft => composite.left_included,
                ResampleSlot::ComparisonRight => composite.right_included,
                ResampleSlot::MainDisplay => false,
            })
    }
}

struct ComparisonCanvasGeometry {
    left_bounds: Bounds<Pixels>,
    right_bounds: Bounds<Pixels>,
    view_x0: i32,
    view_y0: i32,
    canvas_size: (u32, u32),
    target_bounds: Bounds<Pixels>,
}

impl LumiaApp {
    fn comparison_canvas_geometry(&self, window: &Window) -> Option<ComparisonCanvasGeometry> {
        let (left_bounds, right_bounds) = self
            .comparison
            .as_ref()
            .and_then(|s| s.left_pane_bounds.zip(s.right_pane_bounds))?;
        let density = window.scale_factor();
        let to_phys = |v: Pixels| (f32::from(v) * density).round() as i32;
        let view_x0 = to_phys(left_bounds.origin.x).min(to_phys(right_bounds.origin.x));
        let view_y0 = to_phys(left_bounds.origin.y).min(to_phys(right_bounds.origin.y));
        let view_x1 = to_phys(left_bounds.origin.x + left_bounds.size.width)
            .max(to_phys(right_bounds.origin.x + right_bounds.size.width));
        let view_y1 = to_phys(left_bounds.origin.y + left_bounds.size.height)
            .max(to_phys(right_bounds.origin.y + right_bounds.size.height));
        if view_x1 <= view_x0 || view_y1 <= view_y0 {
            return None;
        }
        let canvas_size = ((view_x1 - view_x0) as u32, (view_y1 - view_y0) as u32);
        let target_bounds = Bounds::new(
            point(px(view_x0 as f32 / density), px(view_y0 as f32 / density)),
            size(
                px(canvas_size.0 as f32 / density),
                px(canvas_size.1 as f32 / density),
            ),
        );
        Some(ComparisonCanvasGeometry {
            left_bounds,
            right_bounds,
            view_x0,
            view_y0,
            canvas_size,
            target_bounds,
        })
    }

    pub(crate) fn comparison_canvas_exceeds_gpu(&self, window: &Window) -> bool {
        let Some(max_dim) = self.gpu_display.max_dimension() else {
            return false;
        };
        let Some(geom) = self.comparison_canvas_geometry(window) else {
            return false;
        };
        geom.canvas_size.0 > max_dim || geom.canvas_size.1 > max_dim
    }

    pub(crate) fn update_comparison_composite(&mut self, window: &Window) {
        if !self.gpu_display.is_active() {
            self.gpu_display.clear_comparison_composite();
            return;
        }
        let Some(geom) = self.comparison_canvas_geometry(window) else {
            self.gpu_display.clear_comparison_composite();
            return;
        };
        if self
            .gpu_display
            .max_dimension()
            .is_some_and(|max| geom.canvas_size.0 > max || geom.canvas_size.1 > max)
        {
            self.gpu_display.mark_comparison_composite_unavailable();
            return;
        }

        let density = window.scale_factor();
        let to_phys = |v: Pixels| (f32::from(v) * density).round() as i32;
        let mut layers = Vec::with_capacity(2);
        let mut included = [false; 2];
        let mut slot_keys: [Option<(ResampleKey, u64, Option<CompositeBlit>)>; 2] = [None, None];
        for (idx, (slot, pane_bounds)) in [
            (ResampleSlot::ComparisonLeft, geom.left_bounds),
            (ResampleSlot::ComparisonRight, geom.right_bounds),
        ]
        .into_iter()
        .enumerate()
        {
            let Some(geometry) = self.magic_geometry(slot, window) else {
                continue;
            };
            let Some((_, region)) = self.gpu_display.output(slot, &geometry.key) else {
                continue;
            };
            included[idx] = true;
            let pane_x0 = to_phys(pane_bounds.origin.x);
            let pane_y0 = to_phys(pane_bounds.origin.y);
            let pane_x1 = to_phys(pane_bounds.origin.x + pane_bounds.size.width);
            let pane_y1 = to_phys(pane_bounds.origin.y + pane_bounds.size.height);
            let clip_origin = (pane_x0 - geom.view_x0, pane_y0 - geom.view_y0);
            let clip_size = (
                (pane_x1 - pane_x0).max(0) as u32,
                (pane_y1 - pane_y0).max(0) as u32,
            );
            let img_x = f32::from(pane_bounds.origin.x)
                + (f32::from(pane_bounds.size.width) - geometry.display.0) * 0.5
                + geometry.pan.0;
            let img_y = f32::from(pane_bounds.origin.y)
                + (f32::from(pane_bounds.size.height) - geometry.display.1) * 0.5
                + geometry.pan.1;
            let dst_origin = (
                (img_x * density).round() as i32 - geom.view_x0 + region.x as i32,
                (img_y * density).round() as i32 - geom.view_y0 + region.y as i32,
            );
            let blit = clip_composite_blit(
                dst_origin,
                (region.width, region.height),
                clip_origin,
                clip_size,
                geom.canvas_size,
            );
            if let Some(blit) = blit {
                layers.push((slot, blit));
            }
            slot_keys[idx] = Some((geometry.key, self.gpu_display.output_epoch(slot), blit));
        }
        if !included[0] && !included[1] {
            self.gpu_display.clear_comparison_composite();
            return;
        }
        let [left_key, right_key] = slot_keys;
        let composite_key = CompositeKey {
            canvas_size: geom.canvas_size,
            left: left_key,
            right: right_key,
        };
        self.gpu_display.set_comparison_composite(
            composite_key,
            geom.target_bounds,
            geom.canvas_size,
            &layers,
            included[0],
            included[1],
        );
    }

    pub(crate) fn render_comparison_gpu_composite(&self) -> Option<AnyElement> {
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            let composite = self.gpu_display.comparison_composite()?.clone();
            Some(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        window.paint_surface(
                            composite.bounds,
                            composite.texture,
                            size(
                                gpui_kit::DevicePixels(composite.pixel_size.0 as i32),
                                gpui_kit::DevicePixels(composite.pixel_size.1 as i32),
                            ),
                        );
                    },
                )
                .absolute()
                .size_full()
                .into_any_element(),
            )
        }
        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
        None
    }
}
