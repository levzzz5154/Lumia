//! Per-pass parameters of the GPU resampler, as laid out in `gpu_resample.wgsl`.

use std::sync::Arc;

use lumia_core::ResampleFilter;

pub(crate) const PARAMS_SIZE: u64 = 48;
pub(crate) const MAX_SINGLE_PASS_DOWNSCALE: f64 = 4.0;

pub(crate) fn kernel(filter: ResampleFilter) -> (u32, f64) {
    match filter {
        ResampleFilter::NearestNeighbor => (0, 0.5),
        ResampleFilter::Bilinear => (1, 1.0),
        ResampleFilter::Lanczos => (2, 3.0),
        ResampleFilter::MagicKernelSharp => (3, 4.5),
    }
}

/// Iterative 2× downscale stages used before the final separable pass when
/// either axis reduces by more than `MAX_SINGLE_PASS_DOWNSCALE`, keeping tap
/// counts bounded even on extreme zoom-outs.
pub(crate) fn pre_reduce_steps(source: (u32, u32), target: (u32, u32)) -> Vec<(u32, u32)> {
    let mut steps = Vec::new();
    let (mut cur_w, mut cur_h) = source;
    if target.0 == 0 || target.1 == 0 {
        return steps;
    }
    while f64::from(cur_w) / f64::from(target.0) > MAX_SINGLE_PASS_DOWNSCALE
        || f64::from(cur_h) / f64::from(target.1) > MAX_SINGLE_PASS_DOWNSCALE
    {
        let next_w = if f64::from(cur_w) / f64::from(target.0) > MAX_SINGLE_PASS_DOWNSCALE {
            (cur_w / 2).max(1)
        } else {
            cur_w
        };
        let next_h = if f64::from(cur_h) / f64::from(target.1) > MAX_SINGLE_PASS_DOWNSCALE {
            (cur_h / 2).max(1)
        } else {
            cur_h
        };
        if (next_w, next_h) == (cur_w, cur_h) {
            break;
        }
        steps.push((next_w, next_h));
        cur_w = next_w;
        cur_h = next_h;
    }
    steps
}

pub(crate) fn create_resample_bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("lumia_resample_layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(PARAMS_SIZE),
                },
                count: None,
            },
        ],
    })
}

pub(crate) fn create_resample_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    entry: &str,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(entry),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_fullscreen"),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(entry),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

pub(crate) fn create_texture_2d(
    device: &wgpu::Device,
    label: &str,
    (width, height): (u32, u32),
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

pub(crate) fn write_source_texture(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    pixels: &[u8],
    dimensions: (u32, u32),
) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(dimensions.0 * 4),
            rows_per_image: None,
        },
        wgpu::Extent3d {
            width: dimensions.0,
            height: dimensions.1,
            depth_or_array_layers: 1,
        },
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_pass(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    params: &wgpu::Buffer,
    pass: Pass,
    input: &wgpu::TextureView,
    target: &wgpu::TextureView,
    viewport: (u32, u32),
) {
    queue.write_buffer(params, 0, &pass.bytes());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("lumia_resample_bind_group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(input),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: params.as_entire_binding(),
            },
        ],
    });
    let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("lumia_resample_pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: wgpu::StoreOp::Store,
            },
            depth_slice: None,
        })],
        depth_stencil_attachment: None,
        ..Default::default()
    });
    render_pass.set_viewport(0.0, 0.0, viewport.0 as f32, viewport.1 as f32, 0.0, 1.0);
    render_pass.set_scissor_rect(0, 0, viewport.0, viewport.1);
    render_pass.set_pipeline(pipeline);
    render_pass.set_bind_group(0, &bind_group, &[]);
    render_pass.draw(0..3, 0..1);
}

pub(crate) fn ensure_pooled_texture<'a>(
    device: &wgpu::Device,
    cache: &'a mut Option<wgpu::Texture>,
    label: &str,
    (width, height): (u32, u32),
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
    max_dimension: u32,
) -> &'a wgpu::Texture {
    let reusable = cache.as_ref().is_some_and(|texture| {
        let tw = texture.width();
        let th = texture.height();
        tw >= width
            && th >= height
            && tw <= width.saturating_mul(2).max(256)
            && th <= height.saturating_mul(2).max(256)
    });
    if !reusable {
        *cache = Some(device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: width.min(max_dimension),
                height: height.min(max_dimension),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        }));
    }
    cache.as_ref().expect("pooled texture just allocated")
}

/// Source texels `[start, end)` that destination texels `[first, first + len)`
/// can read on one axis, padded by one for float rounding in the shader.
pub(crate) fn source_span(
    source: u32,
    target: u32,
    first: u32,
    len: u32,
    radius: f64,
) -> (u32, u32) {
    if source == target {
        return (first.min(source - 1), (first + len).min(source));
    }
    let scale = f64::from(source) / f64::from(target);
    let reach = radius * scale.max(1.0) + 1.0;
    let center = |index: u32| (f64::from(index) + 0.5) * scale - 0.5;
    let start = (center(first) - reach).floor().max(0.0) as u32;
    let end = ((center(first + len - 1) + reach).ceil() as u32 + 1).min(source);
    (start.min(source - 1), end)
}

pub(crate) struct Pass {
    pub(crate) source_len: u32,
    pub(crate) target_len: u32,
    pub(crate) target_offset: u32,
    pub(crate) tap_origin: u32,
    pub(crate) cross_offset: u32,
    pub(crate) kernel: u32,
    pub(crate) axis: u32,
    pub(crate) premultiply: u32,
    /// `(source_len, target_len, target_offset)` of the other axis when the
    /// pixel grid is drawn.
    pub(crate) grid: Option<(u32, u32, u32)>,
}

impl Pass {
    pub(crate) fn pre_reduce(source: (u32, u32), target: (u32, u32), premultiply: u32) -> Self {
        Self {
            source_len: source.0,
            target_len: target.0,
            target_offset: 0,
            tap_origin: 0,
            cross_offset: 0,
            kernel: 0,
            axis: 0,
            premultiply,
            grid: Some((source.1, target.1, 0)),
        }
    }

    pub(crate) fn bytes(&self) -> [u8; PARAMS_SIZE as usize] {
        let mut bytes = [0; PARAMS_SIZE as usize];
        let floats = [
            self.source_len,
            self.target_len,
            self.target_offset,
            self.tap_origin,
            self.cross_offset,
        ];
        for (chunk, value) in bytes.chunks_exact_mut(4).zip(floats) {
            chunk.copy_from_slice(&(value as f32).to_le_bytes());
        }
        for (chunk, value) in
            bytes[20..]
                .chunks_exact_mut(4)
                .zip([self.kernel, self.axis, self.premultiply])
        {
            chunk.copy_from_slice(&value.to_le_bytes());
        }
        if let Some((source_len, target_len, target_offset)) = self.grid {
            for (chunk, value) in
                bytes[32..]
                    .chunks_exact_mut(4)
                    .zip([source_len, target_len, target_offset])
            {
                chunk.copy_from_slice(&(value as f32).to_le_bytes());
            }
            bytes[44..].copy_from_slice(&1_u32.to_le_bytes());
        }
        bytes
    }
}

/// Physical-pixel copy from one slot's output texture into a shared composite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CompositeBlit {
    pub(crate) src_origin: (u32, u32),
    pub(crate) dst_origin: (u32, u32),
    pub(crate) size: (u32, u32),
}

/// Intersect a placed region rectangle with a pane clip rectangle and the
/// composite canvas, returning the exact texel copy or `None` if clipped out.
pub(crate) fn clip_composite_blit(
    dst_origin: (i32, i32),
    region_size: (u32, u32),
    clip_origin: (i32, i32),
    clip_size: (u32, u32),
    canvas_size: (u32, u32),
) -> Option<CompositeBlit> {
    let clip_x0 = clip_origin.0.max(0);
    let clip_y0 = clip_origin.1.max(0);
    let clip_x1 = clip_origin
        .0
        .saturating_add(clip_size.0 as i32)
        .min(canvas_size.0 as i32);
    let clip_y1 = clip_origin
        .1
        .saturating_add(clip_size.1 as i32)
        .min(canvas_size.1 as i32);

    let x0 = dst_origin.0.max(clip_x0);
    let y0 = dst_origin.1.max(clip_y0);
    let x1 = dst_origin
        .0
        .saturating_add(region_size.0 as i32)
        .min(clip_x1);
    let y1 = dst_origin
        .1
        .saturating_add(region_size.1 as i32)
        .min(clip_y1);

    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    Some(CompositeBlit {
        src_origin: ((x0 - dst_origin.0) as u32, (y0 - dst_origin.1) as u32),
        dst_origin: (x0 as u32, y0 as u32),
        size: ((x1 - x0) as u32, (y1 - y0) as u32),
    })
}

/// Composite layer textures into one `canvas_size` texture so GPUI draws them
/// in a single `paint_surface` call (working around `gpui_ce_wgpu`'s shared
/// surface uniform buffer overwriting earlier surfaces in the same frame).
pub(crate) fn composite_textures(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    cache: &mut Option<Arc<wgpu::Texture>>,
    max_dimension: u32,
    canvas_size: (u32, u32),
    layers: &[(&wgpu::Texture, CompositeBlit)],
) -> Option<Arc<wgpu::Texture>> {
    let (width, height) = canvas_size;
    if width == 0 || height == 0 || width > max_dimension || height > max_dimension {
        *cache = None;
        return None;
    }
    let texture = cache
        .take()
        .filter(|t| (t.width(), t.height()) == (width, height))
        .unwrap_or_else(|| {
            Arc::new(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("lumia_comparison_composite"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            }))
        });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("lumia_comparison_composite"),
    });
    {
        let _clear = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("lumia_comparison_clear"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            ..Default::default()
        });
    }
    for &(source, blit) in layers {
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: source,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: blit.src_origin.0,
                    y: blit.src_origin.1,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: blit.dst_origin.0,
                    y: blit.dst_origin.1,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: blit.size.0,
                height: blit.size.1,
                depth_or_array_layers: 1,
            },
        );
    }
    queue.submit([encoder.finish()]);
    *cache = Some(texture.clone());
    Some(texture)
}
