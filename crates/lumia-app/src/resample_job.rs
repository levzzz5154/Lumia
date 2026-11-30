//! Runs one display resample on a background thread.

use std::f64::consts::PI;

use lumia_core::{
    checked_bgra8_len, resize_bgra8, resize_magic_kernel_sharp_region_with_cancellation,
    DecodeCancellation, DecodedImage, ImageLoadError, ImagePixelRect, ResampleFilter,
};

use crate::display_resample::{ResampleKey, ResampleSource};
use crate::load_state::PreparedImage;

pub(crate) fn run_resample_job(
    source: ResampleSource,
    key: &ResampleKey,
    cancellation: &DecodeCancellation,
) -> Result<Option<PreparedImage>, ImageLoadError> {
    if cancellation.is_cancelled() {
        return Err(ImageLoadError::Cancelled);
    }
    let (pixels, (source_width, source_height)) = match &source {
        ResampleSource::Raster(raster) => (raster.pixels(), raster.dimensions()),
        ResampleSource::Bitmap(image) => {
            let Some(pixels) = image.as_bytes(0) else {
                return Ok(None);
            };
            let size = image.size(0);
            let Ok(width) = u32::try_from(size.width.0) else {
                return Ok(None);
            };
            let Ok(height) = u32::try_from(size.height.0) else {
                return Ok(None);
            };
            (pixels, (width, height))
        }
    };
    if source_width == 0 || source_height == 0 {
        return Ok(None);
    }
    if let Some(region) = key.region {
        let decoded = match key.filter {
            ResampleFilter::MagicKernelSharp => resize_magic_kernel_sharp_region_with_cancellation(
                pixels,
                (source_width, source_height),
                (key.width, key.height),
                region,
                cancellation,
            )?,
            ResampleFilter::NearestNeighbor => resize_nearest_region(
                pixels,
                (source_width, source_height),
                (key.width, key.height),
                region,
                cancellation,
            )?,
            ResampleFilter::Bilinear | ResampleFilter::Lanczos => resize_separable_region(
                pixels,
                (source_width, source_height),
                (key.width, key.height),
                region,
                key.filter,
                cancellation,
            )?,
        };
        return Ok(Some(PreparedImage::from_decoded(decoded)));
    }
    resize_bgra8(
        pixels,
        source_width,
        source_height,
        key.filter,
        key.width,
        key.height,
    )
    .map(|resized| Some(PreparedImage::from_decoded(resized)))
}

fn validate_region(
    pixels: &[u8],
    source: (u32, u32),
    target: (u32, u32),
    region: ImagePixelRect,
) -> Result<usize, ImageLoadError> {
    let (src_w, src_h) = source;
    let (dst_w, dst_h) = target;
    let valid = src_w > 0
        && src_h > 0
        && dst_w > 0
        && dst_h > 0
        && region.width > 0
        && region.height > 0
        && region
            .x
            .checked_add(region.width)
            .is_some_and(|v| v <= dst_w)
        && region
            .y
            .checked_add(region.height)
            .is_some_and(|v| v <= dst_h)
        && checked_bgra8_len(src_w, src_h) == Some(pixels.len());
    if !valid {
        return Err(ImageLoadError::HeifMetadata {
            path: "(memory)".into(),
            message: "invalid resample source or output region".into(),
        });
    }
    checked_bgra8_len(region.width, region.height).ok_or(ImageLoadError::MemoryLimit {
        bytes: u64::MAX,
        limit: isize::MAX as u64,
    })
}

fn copy_unscaled_region(
    pixels: &[u8],
    src_w: u32,
    region: ImagePixelRect,
    cancellation: &DecodeCancellation,
) -> Result<DecodedImage, ImageLoadError> {
    let out_len =
        checked_bgra8_len(region.width, region.height).ok_or(ImageLoadError::MemoryLimit {
            bytes: u64::MAX,
            limit: isize::MAX as u64,
        })?;
    let mut output = vec![0_u8; out_len];
    let row_bytes = region.width as usize * 4;
    for y in 0..region.height as usize {
        if cancellation.is_cancelled() {
            return Err(ImageLoadError::Cancelled);
        }
        let src = ((region.y as usize + y) * src_w as usize + region.x as usize) * 4;
        let dst = y * row_bytes;
        output[dst..dst + row_bytes].copy_from_slice(&pixels[src..src + row_bytes]);
    }
    Ok(DecodedImage {
        pixels_bgra8: output,
        width: region.width,
        height: region.height,
    })
}

fn resize_nearest_region(
    pixels: &[u8],
    source: (u32, u32),
    target: (u32, u32),
    region: ImagePixelRect,
    cancellation: &DecodeCancellation,
) -> Result<DecodedImage, ImageLoadError> {
    let out_len = validate_region(pixels, source, target, region)?;
    if source == target {
        return copy_unscaled_region(pixels, source.0, region, cancellation);
    }
    let (src_w, src_h) = source;
    let (dst_w, dst_h) = target;
    let scale_x = f64::from(src_w) / f64::from(dst_w);
    let scale_y = f64::from(src_h) / f64::from(dst_h);
    let x_map: Vec<usize> = (0..region.width)
        .map(|ox| {
            (((f64::from(region.x + ox) + 0.5) * scale_x).floor() as i64)
                .clamp(0, i64::from(src_w) - 1) as usize
        })
        .collect();
    let mut output = vec![0_u8; out_len];
    for oy in 0..region.height {
        if cancellation.is_cancelled() {
            return Err(ImageLoadError::Cancelled);
        }
        let sy = (((f64::from(region.y + oy) + 0.5) * scale_y).floor() as i64)
            .clamp(0, i64::from(src_h) - 1) as usize;
        let src_row = sy * src_w as usize * 4;
        let dst_row = oy as usize * region.width as usize * 4;
        for (ox, &sx) in x_map.iter().enumerate() {
            let s = src_row + sx * 4;
            let d = dst_row + ox * 4;
            output[d..d + 4].copy_from_slice(&pixels[s..s + 4]);
        }
    }
    Ok(DecodedImage {
        pixels_bgra8: output,
        width: region.width,
        height: region.height,
    })
}

struct TapEntry {
    first: usize,
    weights: Vec<f32>,
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 {
        1.0
    } else {
        let t = PI * x;
        t.sin() / t
    }
}

fn build_taps(
    source_len: u32,
    target_len: u32,
    start: u32,
    count: u32,
    filter: ResampleFilter,
) -> Vec<TapEntry> {
    if source_len == target_len {
        return (0..count)
            .map(|offset| TapEntry {
                first: (start + offset) as usize,
                weights: vec![1.0],
            })
            .collect();
    }
    let radius = match filter {
        ResampleFilter::Bilinear => 1.0_f64,
        ResampleFilter::Lanczos => 3.0_f64,
        _ => unreachable!(),
    };
    let scale = f64::from(source_len) / f64::from(target_len);
    let stretch = scale.max(1.0);
    let reach = radius * stretch;
    (0..count)
        .map(|offset| {
            let center = (f64::from(start + offset) + 0.5) * scale - 0.5;
            let first = ((center - reach).ceil() as i64).max(0);
            let last = ((center + reach).floor() as i64).min(i64::from(source_len) - 1);
            let mut weights = Vec::with_capacity((last - first + 1).max(1) as usize);
            let mut sum = 0.0_f64;
            for tap in first..=last {
                let d = (tap as f64 - center) / stretch;
                let w = match filter {
                    ResampleFilter::Bilinear => (1.0 - d.abs()).max(0.0),
                    ResampleFilter::Lanczos => {
                        let ax = d.abs();
                        if ax >= 3.0 {
                            0.0
                        } else {
                            sinc(ax) * sinc(ax / 3.0)
                        }
                    }
                    _ => 0.0,
                };
                sum += w;
                weights.push(w as f32);
            }
            if sum == 0.0 {
                let nearest = (center.round() as i64).clamp(0, i64::from(source_len) - 1) as usize;
                TapEntry {
                    first: nearest,
                    weights: vec![1.0],
                }
            } else {
                let inv = (1.0 / sum) as f32;
                for w in &mut weights {
                    *w *= inv;
                }
                TapEntry {
                    first: first as usize,
                    weights,
                }
            }
        })
        .collect()
}

fn resize_separable_region(
    pixels: &[u8],
    source: (u32, u32),
    target: (u32, u32),
    region: ImagePixelRect,
    filter: ResampleFilter,
    cancellation: &DecodeCancellation,
) -> Result<DecodedImage, ImageLoadError> {
    let out_len = validate_region(pixels, source, target, region)?;
    if source == target {
        return copy_unscaled_region(pixels, source.0, region, cancellation);
    }
    let (src_w, src_h) = source;
    let x_taps = build_taps(src_w, target.0, region.x, region.width, filter);
    let y_taps = build_taps(src_h, target.1, region.y, region.height, filter);
    let min_sy = y_taps.iter().map(|t| t.first).min().unwrap_or(0);
    let max_sy = y_taps
        .iter()
        .map(|t| t.first + t.weights.len().saturating_sub(1))
        .max()
        .unwrap_or(0);
    let rw = region.width as usize;
    let row_floats = rw * 4;
    let span_rows = max_sy - min_sy + 1;
    let mut horiz = vec![0.0_f32; span_rows * row_floats];
    let inv255 = 1.0_f32 / 255.0;

    for (row_idx, sy) in (min_sy..=max_sy).enumerate() {
        if cancellation.is_cancelled() {
            return Err(ImageLoadError::Cancelled);
        }
        let src_row = sy * src_w as usize * 4;
        let dst_row = &mut horiz[row_idx * row_floats..(row_idx + 1) * row_floats];
        for (ox, tap) in x_taps.iter().enumerate() {
            let mut acc = [0.0_f32; 4];
            for (k, &w) in tap.weights.iter().enumerate() {
                let s = src_row + (tap.first + k) * 4;
                let a = f32::from(pixels[s + 3]) * inv255;
                acc[0] += f32::from(pixels[s]) * inv255 * a * w;
                acc[1] += f32::from(pixels[s + 1]) * inv255 * a * w;
                acc[2] += f32::from(pixels[s + 2]) * inv255 * a * w;
                acc[3] += a * w;
            }
            dst_row[ox * 4..ox * 4 + 4].copy_from_slice(&acc);
        }
    }

    let mut output = vec![0_u8; out_len];
    for (oy, tap) in y_taps.iter().enumerate() {
        if cancellation.is_cancelled() {
            return Err(ImageLoadError::Cancelled);
        }
        let dst_row = &mut output[oy * row_floats..(oy + 1) * row_floats];
        for ox in 0..rw {
            let mut acc = [0.0_f32; 4];
            for (k, &w) in tap.weights.iter().enumerate() {
                let h = ((tap.first + k - min_sy) * row_floats) + ox * 4;
                acc[0] += horiz[h] * w;
                acc[1] += horiz[h + 1] * w;
                acc[2] += horiz[h + 2] * w;
                acc[3] += horiz[h + 3] * w;
            }
            let a = acc[3].clamp(0.0, 1.0);
            let out = &mut dst_row[ox * 4..ox * 4 + 4];
            if a <= 0.0 {
                out.copy_from_slice(&[0, 0, 0, 0]);
            } else {
                let inv_a = 1.0 / acc[3];
                out[0] = ((acc[0] * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[1] = ((acc[1] * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[2] = ((acc[2] * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[3] = (a * 255.0).round() as u8;
            }
        }
    }
    Ok(DecodedImage {
        pixels_bgra8: output,
        width: region.width,
        height: region.height,
    })
}
