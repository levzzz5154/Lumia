//! Display resampling on the window's own wgpu device (gpui-ce on Linux).
//!
//! The source image is uploaded once; each visible region is then filtered in
//! two passes straight into a texture that GPUI composites, with no readback.

use std::sync::Arc;

use lumia_core::{ImagePixelRect, ResampleFilter};

use crate::display_resample::{ResampleKey, ResampleRequest, ResampleSlot, ResampleSource};
use crate::gpu_resample_pass::{
    composite_textures, create_resample_bind_group_layout, create_resample_pipeline,
    create_texture_2d, draw_pass, ensure_pooled_texture, kernel, pre_reduce_steps, source_span,
    write_source_texture, CompositeBlit, Pass, PARAMS_SIZE,
};

// Half floats keep the signed, premultiplied sums between passes.
const INTERMEDIATE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const DISPLAY_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;
// Physical pixels per source pixel from which a grid line does not crowd it.
const MIN_GRID_PIXEL: u32 = 8;

struct Source {
    /// Address and length of the pixels the texture was uploaded from.
    identity: (usize, usize),
    dimensions: (u32, u32),
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// Keeps the pixels alive so `identity` cannot be reused by another image.
    _pixels: ResampleSource,
}

#[derive(Default)]
struct Slot {
    source: Option<Source>,
    output: Option<(ResampleKey, Arc<wgpu::Texture>)>,
    output_epoch: u64,
}

pub(crate) struct GpuResampler {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    layout: wgpu::BindGroupLayout,
    pre_reduce_pass: wgpu::RenderPipeline,
    first_pass: wgpu::RenderPipeline,
    second_pass: wgpu::RenderPipeline,
    params: [wgpu::Buffer; 2],
    pre_reduce_params: Vec<wgpu::Buffer>,
    intermediate: Option<wgpu::Texture>,
    pre_reduce_textures: [Option<wgpu::Texture>; 2],
    max_dimension: u32,
    slots: [Slot; 3],
    composite: Option<Arc<wgpu::Texture>>,
}

fn slot_index(slot: ResampleSlot) -> usize {
    match slot {
        ResampleSlot::MainDisplay => 0,
        ResampleSlot::ComparisonLeft => 1,
        ResampleSlot::ComparisonRight => 2,
    }
}

fn source_pixels(source: &ResampleSource) -> Option<(&[u8], (u32, u32))> {
    match source {
        ResampleSource::Raster(raster) => Some((raster.pixels(), raster.dimensions())),
        ResampleSource::Bitmap(image) => {
            let size = image.size(0);
            let dimensions = (
                u32::try_from(size.width.0).ok()?,
                u32::try_from(size.height.0).ok()?,
            );
            Some((image.as_bytes(0)?, dimensions))
        }
    }
}

impl GpuResampler {
    pub(crate) fn new(device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lumia_resample"),
            source: wgpu::ShaderSource::Wgsl(include_str!("gpu_resample.wgsl").into()),
        });
        let layout = create_resample_bind_group_layout(&device);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lumia_resample_pipeline_layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let params = [(); 2].map(|_| Self::params_buffer(&device));
        Self {
            pre_reduce_pass: create_resample_pipeline(
                &device,
                &pipeline_layout,
                &module,
                "fs_pre_reduce",
                INTERMEDIATE_FORMAT,
            ),
            first_pass: create_resample_pipeline(
                &device,
                &pipeline_layout,
                &module,
                "fs_first",
                INTERMEDIATE_FORMAT,
            ),
            second_pass: create_resample_pipeline(
                &device,
                &pipeline_layout,
                &module,
                "fs_second",
                DISPLAY_FORMAT,
            ),
            max_dimension: device.limits().max_texture_dimension_2d,
            layout,
            params,
            pre_reduce_params: Vec::new(),
            intermediate: None,
            pre_reduce_textures: [None, None],
            slots: Default::default(),
            composite: None,
            device,
            queue,
        }
    }

    fn params_buffer(device: &wgpu::Device) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lumia_resample_params"),
            size: PARAMS_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    pub(crate) fn max_dimension(&self) -> u32 {
        self.max_dimension
    }

    /// The slot's display texture, when it holds exactly `key`.
    pub(crate) fn output(
        &self,
        slot: ResampleSlot,
        key: &ResampleKey,
    ) -> Option<(Arc<wgpu::Texture>, ImagePixelRect)> {
        let (ready, texture) = self.slots[slot_index(slot)].output.as_ref()?;
        (ready == key).then(|| Some((texture.clone(), key.region?)))?
    }

    pub(crate) fn output_epoch(&self, slot: ResampleSlot) -> u64 {
        self.slots[slot_index(slot)].output_epoch
    }

    pub(crate) fn has_output(&self, slot: ResampleSlot) -> bool {
        self.slots[slot_index(slot)].output.is_some()
    }

    /// Drop the rendered region texture while keeping the uploaded source
    /// texture resident (e.g. when an image pans temporarily off-screen).
    pub(crate) fn clear_output(&mut self, slot: ResampleSlot) {
        let slot = &mut self.slots[slot_index(slot)];
        if slot.output.take().is_some() {
            slot.output_epoch = slot.output_epoch.wrapping_add(1);
        }
    }

    /// Drop both the uploaded source texture and the rendered output.
    pub(crate) fn clear(&mut self, slot: ResampleSlot) {
        let slot = &mut self.slots[slot_index(slot)];
        slot.source = None;
        slot.output = None;
        slot.output_epoch = slot.output_epoch.wrapping_add(1);
    }

    pub(crate) fn clear_composite(&mut self) {
        self.composite = None;
    }

    pub(crate) fn composite_slots(
        &mut self,
        canvas_size: (u32, u32),
        layers: &[(ResampleSlot, CompositeBlit)],
    ) -> Option<Arc<wgpu::Texture>> {
        let resolved: Vec<(&wgpu::Texture, CompositeBlit)> = layers
            .iter()
            .filter_map(|&(slot, blit)| {
                let (_, texture) = self.slots[slot_index(slot)].output.as_ref()?;
                Some((texture.as_ref(), blit))
            })
            .collect();
        composite_textures(
            &self.device,
            &self.queue,
            &mut self.composite,
            self.max_dimension,
            canvas_size,
            &resolved,
        )
    }

    fn upload(&self, pixels: &[u8], dimensions: (u32, u32)) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = create_texture_2d(
            &self.device,
            "lumia_resample_source",
            dimensions,
            DISPLAY_FORMAT,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        write_source_texture(&self.queue, &texture, pixels, dimensions);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    /// Filter `request`'s region into the slot's display texture. The request
    /// is handed back when this device cannot hold the image, so the caller
    /// can fall back to the CPU path.
    pub(crate) fn render(
        &mut self,
        slot: ResampleSlot,
        request: ResampleRequest,
    ) -> Result<(), Box<ResampleRequest>> {
        let index = slot_index(slot);
        let max = self.max_dimension;
        let (Some(region), Some((pixels, dimensions))) =
            (request.key.region, source_pixels(&request.source))
        else {
            return Err(Box::new(request));
        };
        let ResampleKey { width, height, .. } = request.key;
        let valid_region = width > 0
            && height > 0
            && region
                .x
                .checked_add(region.width)
                .is_some_and(|e| e <= width)
            && region
                .y
                .checked_add(region.height)
                .is_some_and(|e| e <= height);
        let expected_len = u64::from(dimensions.0)
            .checked_mul(u64::from(dimensions.1))
            .and_then(|n| n.checked_mul(4))
            .and_then(|n| usize::try_from(n).ok());
        let fits = valid_region
            && [dimensions.0, dimensions.1, region.width, region.height]
                .iter()
                .all(|side| (1..=max).contains(side))
            && expected_len == Some(pixels.len());
        if !fits {
            self.clear(slot);
            return Err(Box::new(request));
        }

        let identity = (pixels.as_ptr() as usize, pixels.len());
        let same_source = self.slots[index]
            .source
            .as_ref()
            .is_some_and(|source| source.identity == identity);
        if same_source
            && self.slots[index]
                .output
                .as_ref()
                .is_some_and(|(ready, _)| *ready == request.key)
        {
            return Ok(());
        }
        if !same_source {
            let can_reuse = self.slots[index]
                .source
                .as_ref()
                .is_some_and(|source| source.dimensions == dimensions);
            if can_reuse {
                let source = self.slots[index].source.as_mut().expect("existing source");
                write_source_texture(&self.queue, &source.texture, pixels, dimensions);
                source.identity = identity;
                source._pixels = request.source;
            } else {
                let (texture, view) = self.upload(pixels, dimensions);
                self.slots[index].source = Some(Source {
                    identity,
                    dimensions,
                    texture,
                    view,
                    _pixels: request.source,
                });
            }
        }

        // Pixel view only makes sense while every source pixel is enlarged.
        let pixel_view = request
            .key
            .pixels
            .filter(|_| width >= dimensions.0 && height >= dimensions.1);
        let (kernel, radius) = match pixel_view {
            Some(_) => (4, 1.0),
            None => kernel(request.key.filter),
        };
        let grid = pixel_view.is_some_and(|view| {
            view.grid
                && width / dimensions.0 >= MIN_GRID_PIXEL
                && height / dimensions.1 >= MIN_GRID_PIXEL
        });

        let steps = if pixel_view.is_none() && request.key.filter != ResampleFilter::NearestNeighbor
        {
            pre_reduce_steps(dimensions, (width, height))
        } else {
            Vec::new()
        };
        while self.pre_reduce_params.len() < steps.len() {
            self.pre_reduce_params
                .push(Self::params_buffer(&self.device));
        }
        let attachment =
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let pre_views: [Option<wgpu::TextureView>; 2] = if steps.is_empty() {
            self.pre_reduce_textures = [None, None];
            [None, None]
        } else {
            let v0 = ensure_pooled_texture(
                &self.device,
                &mut self.pre_reduce_textures[0],
                "lumia_resample_pre0",
                steps[0],
                INTERMEDIATE_FORMAT,
                attachment,
                max,
            )
            .create_view(&wgpu::TextureViewDescriptor::default());
            let v1 = steps.get(1).map(|&size| {
                ensure_pooled_texture(
                    &self.device,
                    &mut self.pre_reduce_textures[1],
                    "lumia_resample_pre1",
                    size,
                    INTERMEDIATE_FORMAT,
                    attachment,
                    max,
                )
                .create_view(&wgpu::TextureViewDescriptor::default())
            });
            [Some(v0), v1]
        };

        let effective = steps.last().copied().unwrap_or(dimensions);
        let span_x = source_span(effective.0, width, region.x, region.width, radius);
        let span_y = source_span(effective.1, height, region.y, region.height, radius);
        let x_first = u64::from(region.width) * u64::from(span_y.1 - span_y.0)
            <= u64::from(span_x.1 - span_x.0) * u64::from(region.height);
        let (intermediate_size, first, second) = if x_first {
            (
                (region.width, span_y.1 - span_y.0),
                (effective.0, width, region.x, span_y.0),
                (effective.1, height, region.y, span_y.0),
            )
        } else {
            (
                (span_x.1 - span_x.0, region.height),
                (effective.1, height, region.y, span_x.0),
                (effective.0, width, region.x, span_x.0),
            )
        };
        let first_axis = u32::from(!x_first);

        let intermediate = ensure_pooled_texture(
            &self.device,
            &mut self.intermediate,
            "lumia_resample_intermediate",
            intermediate_size,
            INTERMEDIATE_FORMAT,
            attachment,
            max,
        )
        .create_view(&wgpu::TextureViewDescriptor::default());

        let output = self.slots[index]
            .output
            .take()
            .map(|(_, texture)| texture)
            .filter(|texture| (texture.width(), texture.height()) == (region.width, region.height))
            .unwrap_or_else(|| {
                Arc::new(create_texture_2d(
                    &self.device,
                    "lumia_resample_output",
                    (region.width, region.height),
                    DISPLAY_FORMAT,
                    attachment | wgpu::TextureUsages::COPY_SRC,
                ))
            });
        let output_view = output.create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("lumia_resample"),
            });
        let source = self.slots[index].source.as_ref().expect("uploaded source");
        debug_assert_eq!(source.dimensions, dimensions);

        let mut current_dims = dimensions;
        let mut current_view = &source.view;
        for (stage, &next_dims) in steps.iter().enumerate() {
            let target_view = pre_views[stage % 2].as_ref().expect("pre-reduce view");
            draw_pass(
                &self.device,
                &self.queue,
                &self.layout,
                &mut encoder,
                &self.pre_reduce_pass,
                &self.pre_reduce_params[stage],
                Pass::pre_reduce(current_dims, next_dims, u32::from(stage == 0)),
                current_view,
                target_view,
                next_dims,
            );
            current_dims = next_dims;
            current_view = target_view;
        }
        draw_pass(
            &self.device,
            &self.queue,
            &self.layout,
            &mut encoder,
            &self.first_pass,
            &self.params[0],
            Pass {
                source_len: first.0,
                target_len: first.1,
                target_offset: first.2,
                tap_origin: 0,
                cross_offset: first.3,
                kernel,
                axis: first_axis,
                premultiply: u32::from(steps.is_empty()),
                grid: None,
            },
            current_view,
            &intermediate,
            intermediate_size,
        );
        draw_pass(
            &self.device,
            &self.queue,
            &self.layout,
            &mut encoder,
            &self.second_pass,
            &self.params[1],
            Pass {
                source_len: second.0,
                target_len: second.1,
                target_offset: second.2,
                tap_origin: second.3,
                cross_offset: 0,
                kernel,
                axis: 1 - first_axis,
                premultiply: 0,
                grid: grid.then_some((first.0, first.1, first.2)),
            },
            &intermediate,
            &output_view,
            (region.width, region.height),
        );
        self.queue.submit([encoder.finish()]);
        self.slots[index].output = Some((request.key, output));
        self.slots[index].output_epoch = self.slots[index].output_epoch.wrapping_add(1);
        Ok(())
    }
}

#[cfg(test)]
#[path = "gpu_resample_tests.rs"]
mod tests;
