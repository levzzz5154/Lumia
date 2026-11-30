//! Per-pass parameters of the GPU resampler, as laid out in `gpu_resample.wgsl`.

use std::sync::Arc;

use lumia_core::ResampleFilter;

pub(crate) const PARAMS_SIZE: u64 = 48;

pub(crate) fn kernel(filter: ResampleFilter) -> (u32, f64) {
    match filter {
        ResampleFilter::NearestNeighbor => (0, 0.5),
        ResampleFilter::Bilinear => (1, 1.0),
        ResampleFilter::Lanczos => (2, 3.0),
        ResampleFilter::MagicKernelSharp => (3, 4.5),
    }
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
