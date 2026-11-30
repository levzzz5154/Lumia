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

/// The resampler for one viewer window, created on first use.
#[derive(Default)]
pub(crate) struct GpuDisplay {
    tried: bool,
    resampler: Option<GpuResampler>,
    comparison_composite: Option<ComparisonComposite>,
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
                eprintln!(
                    "lumia: display resampling on {}",
                    if self.resampler.is_some() {
                        "GPU"
                    } else {
                        "CPU"
                    }
                );
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
        let _ = window;
        self.resampler.as_mut()
    }

    pub(crate) fn is_active(&self) -> bool {
        self.resampler.is_some()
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

    pub(crate) fn clear_comparison_composite(&mut self) {
        self.comparison_composite = None;
        if let Some(resampler) = self.resampler.as_mut() {
            resampler.clear_composite();
        }
    }

    pub(crate) fn set_comparison_composite(
        &mut self,
        bounds: Bounds<Pixels>,
        pixel_size: (u32, u32),
        layers: &[(ResampleSlot, CompositeBlit)],
        left_included: bool,
        right_included: bool,
    ) {
        let Some(resampler) = self.resampler.as_mut() else {
            self.comparison_composite = None;
            return;
        };
        let Some(texture) = resampler.composite_slots(pixel_size, layers) else {
            self.comparison_composite = None;
            return;
        };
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

impl LumiaApp {
    pub(crate) fn update_comparison_composite(&mut self, window: &Window) {
        if !self.gpu_display.is_active() {
            self.gpu_display.clear_comparison_composite();
            return;
        }
        let Some((left_bounds, right_bounds)) = self
            .comparison
            .as_ref()
            .and_then(|s| s.left_pane_bounds.zip(s.right_pane_bounds))
        else {
            self.gpu_display.clear_comparison_composite();
            return;
        };
        let density = window.scale_factor();
        let to_phys = |v: Pixels| (f32::from(v) * density).round() as i32;
        let view_x0 = to_phys(left_bounds.origin.x);
        let view_y0 = to_phys(left_bounds.origin.y);
        let view_x1 = to_phys(right_bounds.origin.x + right_bounds.size.width);
        let view_y1 = to_phys(left_bounds.origin.y + left_bounds.size.height)
            .max(to_phys(right_bounds.origin.y + right_bounds.size.height));
        if view_x1 <= view_x0 || view_y1 <= view_y0 {
            self.gpu_display.clear_comparison_composite();
            return;
        }
        let canvas_size = ((view_x1 - view_x0) as u32, (view_y1 - view_y0) as u32);

        let mut layers = Vec::with_capacity(2);
        let mut included = [false; 2];
        for (idx, (slot, pane_bounds)) in [
            (ResampleSlot::ComparisonLeft, left_bounds),
            (ResampleSlot::ComparisonRight, right_bounds),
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
            let clip_origin = (pane_x0 - view_x0, pane_y0 - view_y0);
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
                (img_x * density).round() as i32 - view_x0 + region.x as i32,
                (img_y * density).round() as i32 - view_y0 + region.y as i32,
            );
            if let Some(blit) = clip_composite_blit(
                dst_origin,
                (region.width, region.height),
                clip_origin,
                clip_size,
                canvas_size,
            ) {
                layers.push((slot, blit));
            }
        }
        if !included[0] && !included[1] {
            self.gpu_display.clear_comparison_composite();
            return;
        }
        let target_bounds = Bounds::new(
            point(px(view_x0 as f32 / density), px(view_y0 as f32 / density)),
            size(
                px(canvas_size.0 as f32 / density),
                px(canvas_size.1 as f32 / density),
            ),
        );
        self.gpu_display.set_comparison_composite(
            target_bounds,
            canvas_size,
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
