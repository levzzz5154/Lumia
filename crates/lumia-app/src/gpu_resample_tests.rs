use std::path::Path;

use lumia_core::{DecodedImage, ResampleFilter};

use super::*;
use crate::load_state::PreparedImage;

#[test]
fn source_span_covers_every_tap_and_stays_in_bounds() {
    // Enlarging 100 -> 1000 with a 4.5 radius: texel 500 centres on 49.75.
    let (start, end) = source_span(100, 1000, 500, 10, 4.5);
    assert!(start <= 45 && end >= 56);
    // Reducing 1000 -> 100 widens the kernel tenfold.
    let (start, end) = source_span(1000, 100, 50, 1, 4.5);
    assert!(start <= 460 && end >= 550);
    assert_eq!(source_span(100, 1000, 0, 1000, 4.5), (0, 100));
    assert_eq!(source_span(64, 64, 10, 20, 4.5), (10, 30));
}

#[test]
fn pass_parameters_match_the_shader_layout() {
    let bytes = Pass {
        source_len: 3,
        target_len: 7,
        target_offset: 1,
        tap_origin: 2,
        cross_offset: 5,
        kernel: 3,
        axis: 1,
        premultiply: 1,
        grid: Some((9, 72, 4)),
    }
    .bytes();
    assert_eq!(bytes[0..4], 3.0_f32.to_le_bytes());
    assert_eq!(bytes[16..20], 5.0_f32.to_le_bytes());
    assert_eq!(bytes[20..24], 3_u32.to_le_bytes());
    assert_eq!(bytes[28..32], 1_u32.to_le_bytes());
    assert_eq!(bytes[36..40], 72.0_f32.to_le_bytes());
    assert_eq!(bytes[44..48], 1_u32.to_le_bytes());
}

/// A real device without a window, or `None` on machines that have no GPU.
fn headless() -> Option<GpuResampler> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = futures::executor::block_on(
        instance.request_adapter(&wgpu::RequestAdapterOptions::default()),
    )
    .ok()?;
    eprintln!("GPU resample tests run on {}", adapter.get_info().name);
    let (device, queue) =
        futures::executor::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .ok()?;
    Some(GpuResampler::new(Arc::new(device), Arc::new(queue)))
}

const SOURCE: (u32, u32) = (61, 47);

/// Smooth gradients with hard edges and noise, so every kernel lobe matters.
fn source(translucent: bool) -> DecodedImage {
    let mut pixels = Vec::new();
    for y in 0..SOURCE.1 {
        for x in 0..SOURCE.0 {
            let noise = (x * 73 + y * 151 + x * y * 7) % 256;
            let edge = if (x / 9 + y / 7) % 2 == 0 { 230 } else { 20 };
            let alpha = if translucent {
                40 + (x * 3 + y * 2) % 216
            } else {
                255
            };
            pixels.extend([noise as u8, edge as u8, (x * 4) as u8, alpha as u8]);
        }
    }
    DecodedImage {
        pixels_bgra8: pixels,
        width: SOURCE.0,
        height: SOURCE.1,
    }
}

fn key(filter: ResampleFilter, target: (u32, u32), region: ImagePixelRect) -> ResampleKey {
    ResampleKey {
        path: Path::new("a.png").to_path_buf(),
        filter,
        width: target.0,
        height: target.1,
        region: Some(region),
        source_dimensions: Some(SOURCE),
        rotation_quarter_turns: 0,
        pixels: None,
    }
}

fn read_back(gpu: &GpuResampler, texture: &wgpu::Texture) -> Vec<u8> {
    let (width, height) = (texture.width(), texture.height());
    let stride = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(stride) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    gpu.queue.submit([encoder.finish()]);
    buffer.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let mapped = buffer.get_mapped_range(..);
    mapped
        .chunks_exact(stride as usize)
        .flat_map(|row| row[..width as usize * 4].to_vec())
        .collect()
}

fn on_gpu(gpu: &mut GpuResampler, image: &DecodedImage, key: ResampleKey) -> Vec<u8> {
    let source = ResampleSource::Bitmap(PreparedImage::from_decoded(image.clone()).render_image());
    assert!(gpu
        .render(
            ResampleSlot::MainDisplay,
            ResampleRequest {
                key: key.clone(),
                source
            }
        )
        .is_ok());
    let (ready, texture) = gpu.slots[0].output.clone().unwrap();
    assert_eq!(ready, key);
    read_back(gpu, &texture)
}

fn crop(full: &DecodedImage, region: ImagePixelRect) -> Vec<u8> {
    (region.y..region.y + region.height)
        .flat_map(|y| {
            let start = ((y * full.width + region.x) * 4) as usize;
            full.pixels_bgra8[start..start + region.width as usize * 4].to_vec()
        })
        .collect()
}

fn worst(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap()
}

type ResampleCase = ((u32, u32), (u32, u32, u32, u32));

// Targets and regions cover enlarging and reducing, both pass orders (wide and
// tall regions), offsets, and an axis left at its original length.
const CASES: [ResampleCase; 5] = [
    ((244, 188), (30, 20, 160, 40)),
    ((244, 188), (100, 10, 30, 170)),
    ((23, 17), (2, 1, 20, 15)),
    ((61, 141), (5, 30, 50, 90)),
    ((150, 47), (0, 0, 150, 47)),
];

#[test]
fn magic_kernel_sharp_matches_the_cpu_filter() {
    let Some(mut gpu) = headless() else { return };
    let image = source(false);
    for (target, (x, y, width, height)) in CASES {
        let region = ImagePixelRect::new(x, y, width, height);
        let cpu = lumia_core::resize_magic_kernel_sharp_region(
            &image.pixels_bgra8,
            SOURCE,
            target,
            region,
        )
        .unwrap();
        let gpu_pixels = on_gpu(
            &mut gpu,
            &image,
            key(ResampleFilter::MagicKernelSharp, target, region),
        );
        let worst = worst(&gpu_pixels, &cpu.pixels_bgra8);
        assert!(
            worst <= 1,
            "target {target:?} region {region:?}: off by {worst}"
        );
    }
}

#[test]
fn other_filters_match_the_cpu_resize() {
    let Some(mut gpu) = headless() else { return };
    let image = source(false);
    for filter in [
        ResampleFilter::NearestNeighbor,
        ResampleFilter::Bilinear,
        ResampleFilter::Lanczos,
    ] {
        for (target, (x, y, width, height)) in CASES {
            let region = ImagePixelRect::new(x, y, width, height);
            let full =
                lumia_core::resize_decoded_image(&image, filter, target.0, target.1).unwrap();
            let gpu_pixels = on_gpu(&mut gpu, &image, key(filter, target, region));
            let worst = worst(&gpu_pixels, &crop(&full, region));
            assert!(
                worst <= 2,
                "{filter:?} target {target:?} region {region:?}: off by {worst}"
            );
        }
    }
}

#[test]
fn translucent_pixels_match_the_cpu_filter_once_premultiplied() {
    let Some(mut gpu) = headless() else { return };
    let image = source(true);
    let target = (244, 188);
    let region = ImagePixelRect::new(30, 20, 160, 40);
    let cpu =
        lumia_core::resize_magic_kernel_sharp_region(&image.pixels_bgra8, SOURCE, target, region)
            .unwrap();
    let gpu_pixels = on_gpu(
        &mut gpu,
        &image,
        key(ResampleFilter::MagicKernelSharp, target, region),
    );
    let premultiplied = |pixels: &[u8]| -> Vec<u8> {
        pixels
            .chunks_exact(4)
            .flat_map(|p| {
                let alpha = u32::from(p[3]);
                [0, 1, 2]
                    .map(|c| ((u32::from(p[c]) * alpha + 127) / 255) as u8)
                    .into_iter()
                    .chain([p[3]])
            })
            .collect()
    };
    let worst = worst(
        &premultiplied(&gpu_pixels),
        &premultiplied(&cpu.pixels_bgra8),
    );
    assert!(worst <= 2, "off by {worst}");
}

#[test]
fn unscaled_regions_are_copied_exactly() {
    let Some(mut gpu) = headless() else { return };
    let image = source(true);
    let region = ImagePixelRect::new(7, 5, 40, 30);
    for filter in [ResampleFilter::Lanczos, ResampleFilter::MagicKernelSharp] {
        let gpu_pixels = on_gpu(&mut gpu, &image, key(filter, SOURCE, region));
        assert_eq!(gpu_pixels, crop(&image, region));
    }
}

fn pixel_key(target: (u32, u32), region: ImagePixelRect, grid: bool) -> ResampleKey {
    ResampleKey {
        pixels: Some(crate::display_resample::PixelView { grid }),
        ..key(ResampleFilter::MagicKernelSharp, target, region)
    }
}

#[test]
fn pixel_view_is_exact_nearest_neighbour_at_integer_zoom() {
    let Some(mut gpu) = headless() else { return };
    let image = source(false);
    let target = (SOURCE.0 * 8, SOURCE.1 * 8);
    let region = ImagePixelRect::new(16, 24, 200, 120);
    let nearest = lumia_core::resize_decoded_image(
        &image,
        ResampleFilter::NearestNeighbor,
        target.0,
        target.1,
    )
    .unwrap();
    let expected = crop(&nearest, region);
    assert_eq!(
        on_gpu(&mut gpu, &image, pixel_key(target, region, false)),
        expected
    );

    // The grid tints the last row and column of every source pixel, nothing else.
    let with_grid = on_gpu(&mut gpu, &image, pixel_key(target, region, true));
    for y in 0..region.height {
        for x in 0..region.width {
            let at = ((y * region.width + x) * 4) as usize;
            let on_line = (region.x + x) % 8 == 7 || (region.y + y) % 8 == 7;
            let same = with_grid[at..at + 4] == expected[at..at + 4];
            assert_eq!(same, !on_line, "texel {x},{y}");
        }
    }
}

#[test]
fn pixel_view_blends_edges_by_coverage_at_fractional_zoom() {
    let Some(mut gpu) = headless() else { return };
    let image = source(false);
    // 2.5x: target texel 2 spans source 0.8..1.2, half in each neighbour.
    let target = (SOURCE.0 * 5 / 2, SOURCE.1 * 5);
    let region = ImagePixelRect::new(0, 0, 10, 5);
    let pixels = on_gpu(&mut gpu, &image, pixel_key(target, region, true));
    let source_texel = |x: usize| &image.pixels_bgra8[x * 4..x * 4 + 4];
    assert_eq!(&pixels[0..4], source_texel(0));
    assert_eq!(&pixels[4..8], source_texel(0));
    assert_eq!(&pixels[12..16], source_texel(1));
    for c in 0..3 {
        let average = (u16::from(source_texel(0)[c]) + u16::from(source_texel(1)[c])) / 2;
        assert!(u16::from(pixels[8 + c]).abs_diff(average) <= 1);
    }
}

#[test]
fn composite_blit_clips_to_pane_and_canvas() {
    use crate::gpu_resample_pass::clip_composite_blit;

    // Region overflows the left and right edges of a 100x80 left pane.
    let blit = clip_composite_blit((-10, 5), (130, 50), (0, 0), (100, 80), (201, 80)).unwrap();
    assert_eq!(blit.src_origin, (10, 0));
    assert_eq!(blit.dst_origin, (0, 5));
    assert_eq!(blit.size, (100, 50));

    // Region placed in the right pane must not bleed across the divider at x=100.
    let blit = clip_composite_blit((90, 10), (40, 30), (101, 0), (100, 80), (201, 80)).unwrap();
    assert_eq!(blit.src_origin, (11, 0));
    assert_eq!(blit.dst_origin, (101, 10));
    assert_eq!(blit.size, (29, 30));

    // Completely outside the pane clips to None.
    assert!(clip_composite_blit((150, 0), (30, 30), (0, 0), (100, 80), (201, 80)).is_none());
}

#[test]
fn composite_slots_places_both_comparison_panes_into_one_texture() {
    use crate::gpu_resample_pass::clip_composite_blit;

    let Some(mut gpu) = headless() else { return };
    let solid = |bgra: [u8; 4]| DecodedImage {
        pixels_bgra8: bgra.repeat(16 * 16),
        width: 16,
        height: 16,
    };
    let left_color = [10, 40, 220, 255];
    let right_color = [230, 180, 20, 255];
    let left_img = solid(left_color);
    let right_img = solid(right_color);
    let region = ImagePixelRect::new(0, 0, 16, 16);

    for (slot, img, name) in [
        (ResampleSlot::ComparisonLeft, &left_img, "left.png"),
        (ResampleSlot::ComparisonRight, &right_img, "right.png"),
    ] {
        let req = ResampleRequest {
            key: ResampleKey {
                path: Path::new(name).to_path_buf(),
                filter: ResampleFilter::NearestNeighbor,
                width: 16,
                height: 16,
                region: Some(region),
                source_dimensions: Some((16, 16)),
                rotation_quarter_turns: 0,
                pixels: None,
            },
            source: ResampleSource::Bitmap(PreparedImage::from_decoded(img.clone()).render_image()),
        };
        assert!(gpu.render(slot, req).is_ok());
    }

    let canvas = (41, 20);
    let left_blit = clip_composite_blit((2, 2), (16, 16), (0, 0), (20, 20), canvas).unwrap();
    let right_blit = clip_composite_blit((23, 2), (16, 16), (21, 0), (20, 20), canvas).unwrap();
    let texture = gpu
        .composite_slots(
            canvas,
            &[
                (ResampleSlot::ComparisonLeft, left_blit),
                (ResampleSlot::ComparisonRight, right_blit),
            ],
        )
        .unwrap();
    let pixels = read_back(&gpu, &texture);
    let at = |x: usize, y: usize| &pixels[(y * 41 + x) * 4..(y * 41 + x) * 4 + 4];

    assert_eq!(at(5, 5), &left_color);
    assert_eq!(at(20, 5), &[0, 0, 0, 0]);
    assert_eq!(at(30, 5), &right_color);
    assert_eq!(at(0, 0), &[0, 0, 0, 0]);
}

#[test]
fn pre_reduce_steps_halves_until_final_scale_stays_within_four() {
    assert!(pre_reduce_steps((400, 300), (100, 100)).is_empty());
    assert_eq!(
        pre_reduce_steps((8192, 8192), (100, 100)),
        vec![
            (4096, 4096),
            (2048, 2048),
            (1024, 1024),
            (512, 512),
            (256, 256)
        ]
    );
    // Only the axis exceeding 4x is reduced.
    assert_eq!(
        pre_reduce_steps((1024, 64), (64, 64)),
        vec![(512, 64), (256, 64)]
    );
}

#[test]
fn zero_dimension_and_out_of_bounds_regions_are_rejected() {
    let Some(mut gpu) = headless() else { return };
    let img = source(false);
    let invalid_cases = [
        ((0, 10), ImagePixelRect::new(0, 0, 1, 1)),
        ((10, 0), ImagePixelRect::new(0, 0, 1, 1)),
        ((10, 10), ImagePixelRect::new(5, 0, 6, 5)),
        ((10, 10), ImagePixelRect::new(0, 8, 5, 4)),
    ];
    for (target, region) in invalid_cases {
        let req = ResampleRequest {
            key: key(ResampleFilter::MagicKernelSharp, target, region),
            source: ResampleSource::Bitmap(PreparedImage::from_decoded(img.clone()).render_image()),
        };
        assert!(gpu.render(ResampleSlot::MainDisplay, req).is_err());
    }
}

#[test]
fn multi_stage_downscale_matches_cpu_and_preserves_solid_and_gradients() {
    let Some(mut gpu) = headless() else { return };
    let (sw, sh) = (512_u32, 512_u32);
    let mut pixels = Vec::with_capacity((sw * sh * 4) as usize);
    for y in 0..sh {
        for x in 0..sw {
            pixels.extend([(x / 2) as u8, (y / 2) as u8, 128, 255]);
        }
    }
    let image = DecodedImage {
        pixels_bgra8: pixels,
        width: sw,
        height: sh,
    };
    let (target, region) = ((32, 32), ImagePixelRect::new(0, 0, 32, 32));
    for filter in [
        ResampleFilter::Bilinear,
        ResampleFilter::Lanczos,
        ResampleFilter::MagicKernelSharp,
    ] {
        let mut req_key = key(filter, target, region);
        req_key.source_dimensions = Some((sw, sh));
        let gpu_out = on_gpu(&mut gpu, &image, req_key);
        let cpu_out = lumia_core::resize_decoded_image(&image, filter, target.0, target.1).unwrap();
        let diff = worst(&gpu_out, &cpu_out.pixels_bgra8);
        assert!(diff <= 3, "{filter:?} 16x downscale differed by {diff}");
    }
}

#[test]
fn high_zoom_pixel_grid_stays_aligned_and_draws_on_transparent_pixels() {
    let Some(mut gpu) = headless() else { return };
    let mut img = DecodedImage {
        pixels_bgra8: [20, 180, 220, 255].repeat(16),
        width: 4,
        height: 4,
    };
    img.pixels_bgra8[4..8].copy_from_slice(&[0, 0, 0, 0]);
    let (target, region) = ((400, 400), ImagePixelRect::new(0, 0, 200, 100));
    let mut req_key = pixel_key(target, region, true);
    req_key.source_dimensions = Some((4, 4));
    let out = on_gpu(&mut gpu, &img, req_key);
    let px_at = |x: u32, y: u32| {
        let i = ((y * region.width + x) * 4) as usize;
        &out[i..i + 4]
    };
    assert_eq!(px_at(98, 50), &[20, 180, 220, 255]);
    assert_ne!(px_at(99, 50), &[20, 180, 220, 255]);
    assert_eq!(px_at(150, 50), &[0, 0, 0, 0]);
    assert!(px_at(199, 50)[3] > 0, "grid line must render on alpha=0");
}
