//! Separable Magic Kernel Sharp 2021 display resampling.

use super::{DecodeCancellation, DecodedImage, ImageLoadError};

// Full direct MKS2021 kernel (support radius 4.5), including all Sharp lobes.
// https://johncostella.com/magic/
// Also independently implemented as MagicKernelSharp2021 in ImageMagick.
// Widen the entire kernel when reducing to suppress aliasing.
fn kernel(x: f64) -> f64 {
    let x = x.abs();
    if x < 0.5 {
        577.0 / 576.0 - 239.0 / 144.0 * x * x
    } else if x < 1.5 {
        35.0 / 36.0 * (x - 1.0) * (x - 239.0 / 140.0)
    } else if x < 2.5 {
        (x - 2.0) * (65.0 / 24.0 - x) / 6.0
    } else if x < 3.5 {
        (x - 3.0) * (x - 3.75) / 36.0
    } else if x < 4.5 {
        -(x - 4.5).powi(2) / 288.0
    } else {
        0.0
    }
}

/// Contiguous tap range into a flat [`TapTable`] weight buffer.
#[derive(Clone, Copy)]
struct TapRange {
    first: usize,
    offset: usize,
    len: usize,
}

/// Flat table of normalized kernel weights for all output samples along one axis.
struct TapTable {
    ranges: Vec<TapRange>,
    weights: Vec<f32>,
}

impl TapTable {
    fn build(source_len: u32, target_len: u32, start: u32, count: u32) -> Self {
        let mut ranges = Vec::with_capacity(count as usize);
        let mut weights = Vec::new();
        // An unchanged axis must not acquire the small residual blur/sharpening
        // of this finite approximation to the exact interpolating kernel.
        if source_len == target_len {
            weights.reserve_exact(count as usize);
            for offset in 0..count {
                ranges.push(TapRange {
                    first: (start + offset) as usize,
                    offset: weights.len(),
                    len: 1,
                });
                weights.push(1.0);
            }
            return Self { ranges, weights };
        }
        let scale = f64::from(source_len) / f64::from(target_len);
        let stretch = scale.max(1.0);
        let radius = 4.5 * stretch;
        let est_per_sample = (2.0 * radius).ceil() as usize + 2;
        weights.reserve(est_per_sample.saturating_mul(count as usize));
        let mut scratch = Vec::with_capacity(est_per_sample);
        for offset in 0..count {
            let target = start + offset;
            let center = (f64::from(target) + 0.5) * scale - 0.5;
            let first = ((center - radius).ceil() as i64).max(0);
            let last = ((center + radius).floor() as i64).min(i64::from(source_len) - 1);
            scratch.clear();
            let mut sum = 0.0_f64;
            for i in first..=last {
                let weight = kernel((i as f64 - center) / stretch);
                sum += weight;
                scratch.push(weight);
            }
            let weight_offset = weights.len();
            for &weight in &scratch {
                weights.push((weight / sum) as f32);
            }
            ranges.push(TapRange {
                first: first as usize,
                offset: weight_offset,
                len: scratch.len(),
            });
        }
        Self { ranges, weights }
    }

    fn as_slice(&self) -> TapSlice<'_> {
        TapSlice {
            ranges: &self.ranges,
            weights: &self.weights,
        }
    }
}

#[derive(Clone, Copy)]
struct TapSlice<'a> {
    ranges: &'a [TapRange],
    weights: &'a [f32],
}

impl<'a> TapSlice<'a> {
    fn weights_for(&self, tap: TapRange) -> &'a [f32] {
        &self.weights[tap.offset..tap.offset + tap.len]
    }
}

struct FilteredRow {
    data: Vec<f32>,
    opaque: bool,
}

// Below this many output rows a band is not worth its own thread.
const MIN_BAND_ROWS: usize = 32;

/// Filter `y_taps.ranges.len()` output rows into `output`. Horizontally filtered
/// source rows are kept only while a later output row still needs them.
fn filter_band(
    pixels: &[u8],
    width: usize,
    x_taps: TapSlice<'_>,
    y_taps: TapSlice<'_>,
    output: &mut [u8],
    cancellation: &DecodeCancellation,
) -> Result<(), ImageLoadError> {
    let row_len = x_taps.ranges.len() * 4;
    let span_start = x_taps.ranges.iter().map(|t| t.first).min().unwrap_or(0);
    let span_end = x_taps
        .ranges
        .iter()
        .map(|t| t.first + t.len)
        .max()
        .unwrap_or(0);
    let span_bytes = (span_end - span_start) * 4;
    // One source row, premultiplied when translucent, so horizontal taps are plain sums.
    let mut line = allocate::<f32>(span_bytes)?;
    let mut rows = std::collections::VecDeque::<FilteredRow>::new();
    let mut spare = Vec::<Vec<f32>>::new();
    let mut base = 0;
    let mut sums = allocate::<f32>(row_len)?;
    for (&taps, out) in y_taps.ranges.iter().zip(output.chunks_exact_mut(row_len)) {
        if cancellation.is_cancelled() {
            return Err(ImageLoadError::Cancelled);
        }
        while base < taps.first {
            match rows.pop_front() {
                Some(row) => spare.push(row.data),
                None => {
                    base = taps.first;
                    break;
                }
            }
            base += 1;
        }
        for src_y in base + rows.len()..taps.first + taps.len {
            let start = (src_y * width + span_start) * 4;
            let src_span = &pixels[start..start + span_bytes];
            let opaque = src_span.chunks_exact(4).all(|pixel| pixel[3] == 255);
            let mut row = match spare.pop() {
                Some(row) => row,
                None => allocate::<f32>(row_len)?,
            };
            if opaque {
                for (dst, src) in line.chunks_exact_mut(4).zip(src_span.chunks_exact(4)) {
                    dst[0] = f32::from(src[0]);
                    dst[1] = f32::from(src[1]);
                    dst[2] = f32::from(src[2]);
                    dst[3] = 255.0;
                }
                for (dst, &horizontal) in row.chunks_exact_mut(4).zip(x_taps.ranges) {
                    let mut channels = [0.0_f32; 3];
                    let offset = (horizontal.first - span_start) * 4;
                    for (src, &weight) in line[offset..]
                        .chunks_exact(4)
                        .zip(x_taps.weights_for(horizontal))
                    {
                        channels[0] += src[0] * weight;
                        channels[1] += src[1] * weight;
                        channels[2] += src[2] * weight;
                    }
                    dst[0] = channels[0];
                    dst[1] = channels[1];
                    dst[2] = channels[2];
                    dst[3] = 255.0;
                }
            } else {
                for (dst, src) in line.chunks_exact_mut(4).zip(src_span.chunks_exact(4)) {
                    let alpha = f32::from(src[3]) / 255.0;
                    for c in 0..3 {
                        dst[c] = f32::from(src[c]) * alpha;
                    }
                    dst[3] = f32::from(src[3]);
                }
                for (dst, &horizontal) in row.chunks_exact_mut(4).zip(x_taps.ranges) {
                    let mut channels = [0.0_f32; 4];
                    let offset = (horizontal.first - span_start) * 4;
                    for (src, &weight) in line[offset..]
                        .chunks_exact(4)
                        .zip(x_taps.weights_for(horizontal))
                    {
                        for c in 0..4 {
                            channels[c] += src[c] * weight;
                        }
                    }
                    dst.copy_from_slice(&channels);
                }
            }
            rows.push_back(FilteredRow { data: row, opaque });
        }
        let out_opaque = rows
            .iter()
            .skip(taps.first - base)
            .take(taps.len)
            .all(|row| row.opaque);
        sums.fill(0.0);
        for (row, &weight) in rows
            .iter()
            .skip(taps.first - base)
            .zip(y_taps.weights_for(taps))
        {
            for (sum, &value) in sums.iter_mut().zip(&row.data) {
                *sum += value * weight;
            }
        }
        if out_opaque {
            for (dst, channels) in out.chunks_exact_mut(4).zip(sums.chunks_exact(4)) {
                dst[0] = channels[0].clamp(0.0, 255.0).round() as u8;
                dst[1] = channels[1].clamp(0.0, 255.0).round() as u8;
                dst[2] = channels[2].clamp(0.0, 255.0).round() as u8;
                dst[3] = 255;
            }
        } else {
            for (dst, channels) in out.chunks_exact_mut(4).zip(sums.chunks_exact(4)) {
                dst[3] = channels[3].clamp(0.0, 255.0).round() as u8;
                if dst[3] > 0 {
                    for c in 0..3 {
                        dst[c] = (channels[c] * 255.0 / channels[3])
                            .clamp(0.0, 255.0)
                            .round() as u8;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Split the output rows into `bands` and filter them on separate threads.
/// Bands share no state, so the result does not depend on the band count.
fn filter_rows(
    pixels: &[u8],
    width: usize,
    x_taps: TapSlice<'_>,
    y_taps: TapSlice<'_>,
    output: &mut [u8],
    bands: usize,
    cancellation: &DecodeCancellation,
) -> Result<(), ImageLoadError> {
    let bands = bands.max(1);
    let band_rows = y_taps.ranges.len().div_ceil(bands).max(1);
    if bands == 1 || y_taps.ranges.len() <= band_rows {
        return filter_band(pixels, width, x_taps, y_taps, output, cancellation);
    }
    let row_len = x_taps.ranges.len() * 4;
    std::thread::scope(|scope| {
        let jobs: Vec<_> = y_taps
            .ranges
            .chunks(band_rows)
            .zip(output.chunks_mut(band_rows * row_len))
            .map(|(ranges, out)| {
                let band_y = TapSlice {
                    ranges,
                    weights: y_taps.weights,
                };
                scope.spawn(move || filter_band(pixels, width, x_taps, band_y, out, cancellation))
            })
            .collect();
        jobs.into_iter()
            .try_for_each(|job| job.join().expect("Magic Kernel Sharp band panicked"))
    })
}

pub(super) fn resize(
    pixels: &[u8],
    width: u32,
    height: u32,
    target_width: u32,
    target_height: u32,
) -> Result<DecodedImage, ImageLoadError> {
    resize_magic_kernel_sharp_region(
        pixels,
        (width, height),
        (target_width, target_height),
        super::ImagePixelRect::new(0, 0, target_width, target_height),
    )
}

/// Resample a rectangle in the full output coordinate system. Kernel phase and
/// support are identical to a full resize; source pixels outside the visible
/// rectangle still contribute. Scratch storage is bounded to filtered rows.
pub fn resize_magic_kernel_sharp_region(
    pixels: &[u8],
    source: (u32, u32),
    target: (u32, u32),
    region: super::ImagePixelRect,
) -> Result<DecodedImage, ImageLoadError> {
    resize_magic_kernel_sharp_region_with_cancellation(
        pixels,
        source,
        target,
        region,
        &DecodeCancellation::default(),
    )
}

pub fn resize_magic_kernel_sharp_region_with_cancellation(
    pixels: &[u8],
    source: (u32, u32),
    target: (u32, u32),
    region: super::ImagePixelRect,
    cancellation: &DecodeCancellation,
) -> Result<DecodedImage, ImageLoadError> {
    if cancellation.is_cancelled() {
        return Err(ImageLoadError::Cancelled);
    }
    let (width, height) = source;
    let (target_width, target_height) = target;
    let valid = width > 0
        && height > 0
        && target_width > 0
        && target_height > 0
        && region.width > 0
        && region.height > 0
        && region
            .x
            .checked_add(region.width)
            .is_some_and(|v| v <= target_width)
        && region
            .y
            .checked_add(region.height)
            .is_some_and(|v| v <= target_height)
        && super::checked_bgra8_len(width, height) == Some(pixels.len());
    if !valid {
        return Err(ImageLoadError::HeifMetadata {
            path: "(memory)".into(),
            message: "invalid Magic Kernel Sharp source or output region".into(),
        });
    }
    let output_len = super::checked_bgra8_len(region.width, region.height).ok_or(
        ImageLoadError::MemoryLimit {
            bytes: u64::MAX,
            limit: isize::MAX as u64,
        },
    )?;
    let mut output = allocate::<u8>(output_len)?;
    if source == target {
        for y in 0..region.height as usize {
            if cancellation.is_cancelled() {
                return Err(ImageLoadError::Cancelled);
            }
            let src = ((region.y as usize + y) * width as usize + region.x as usize) * 4;
            let dst = y * region.width as usize * 4;
            output[dst..dst + region.width as usize * 4]
                .copy_from_slice(&pixels[src..src + region.width as usize * 4]);
        }
    } else {
        let x_taps = TapTable::build(width, target_width, region.x, region.width);
        let y_taps = TapTable::build(height, target_height, region.y, region.height);
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
        let bands = threads.min(y_taps.ranges.len() / MIN_BAND_ROWS).max(1);
        filter_rows(
            pixels,
            width as usize,
            x_taps.as_slice(),
            y_taps.as_slice(),
            &mut output,
            bands,
            cancellation,
        )?;
    }
    Ok(DecodedImage {
        pixels_bgra8: output,
        width: region.width,
        height: region.height,
    })
}

// Reserve fallibly, including the element size in the overflow check.
fn allocate<T: Default + Clone>(len: usize) -> Result<Vec<T>, ImageLoadError> {
    let bytes = (len as u64).saturating_mul(std::mem::size_of::<T>() as u64);
    let mut buffer = Vec::new();
    buffer
        .try_reserve_exact(len)
        .map_err(|_| ImageLoadError::MemoryLimit {
            bytes,
            limit: isize::MAX as u64,
        })?;
    buffer.resize(len, T::default());
    Ok(buffer)
}

#[cfg(test)]
#[path = "magic_kernel_sharp_tests.rs"]
mod tests;
