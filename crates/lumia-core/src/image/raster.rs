use std::{
    fs::File,
    io::{BufReader, Seek, SeekFrom},
    path::Path,
};

use image::ImageDecoder as _;

use super::{
    heif::{decode_heic_with_limits, read_bounded_file, MAX_HEIC_FILE_BYTES},
    metadata::read_exif_orientation_from_reader,
    orientation::apply_exif_orientation,
    DecodeCancellation, DecodePolicy, DecodedImage, ImageLoadError,
};
use crate::settings::ResampleFilter;

const ROTATE_BLOCK: usize = 32;

pub fn decoded_image_from_rgba(
    mut rgba: Vec<u8>,
    width: u32,
    height: u32,
) -> Result<DecodedImage, ImageLoadError> {
    let expected_len = pixel_buffer_len(width, height)?;
    if rgba.len() != expected_len {
        return Err(invalid_buffer_length("RGBA"));
    }
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Ok(DecodedImage {
        pixels_bgra8: rgba,
        width,
        height,
    })
}

pub fn load_decoded_image_from_path(
    path: impl AsRef<Path>,
) -> Result<DecodedImage, ImageLoadError> {
    load_decoded_image_from_path_with_policy(
        path,
        DecodePolicy {
            max_output_bytes: u64::MAX,
            max_alloc_bytes: 512 * 1024 * 1024,
        },
        &DecodeCancellation::default(),
    )
}

pub fn load_decoded_image_from_path_with_policy(
    path: impl AsRef<Path>,
    policy: DecodePolicy,
    cancellation: &DecodeCancellation,
) -> Result<DecodedImage, ImageLoadError> {
    let path = path.as_ref();
    if cancellation.is_cancelled() {
        return Err(ImageLoadError::Cancelled);
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .ok_or_else(|| ImageLoadError::MissingExtension(path.to_path_buf()))?;

    if extension.eq_ignore_ascii_case("heic") || extension.eq_ignore_ascii_case("heif") {
        let file_bytes = read_bounded_file(path, MAX_HEIC_FILE_BYTES)?;
        if cancellation.is_cancelled() {
            return Err(ImageLoadError::Cancelled);
        }
        return decode_heic_with_limits(&file_bytes, policy.max_output_bytes, cancellation);
    }

    let file = File::open(path).map_err(|source| ImageLoadError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut buf_reader = BufReader::new(file);
    let orientation = read_exif_orientation_from_reader(&mut buf_reader);
    buf_reader
        .seek(SeekFrom::Start(0))
        .map_err(|source| ImageLoadError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if cancellation.is_cancelled() {
        return Err(ImageLoadError::Cancelled);
    }

    let reader = match image::ImageFormat::from_path(path) {
        Ok(format) => image::ImageReader::with_format(buf_reader, format),
        Err(_) => image::ImageReader::new(buf_reader),
    };
    let mut reader = reader
        .with_guessed_format()
        .map_err(|source| ImageLoadError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(policy.max_alloc_bytes);
    reader.limits(limits);
    let decoder = reader
        .into_decoder()
        .map_err(|source| ImageLoadError::Metadata {
            path: path.to_path_buf(),
            source,
        })?;
    let (width, height) = decoder.dimensions();
    validate_output_size(width, height, policy.max_output_bytes)?;
    if cancellation.is_cancelled() {
        return Err(ImageLoadError::Cancelled);
    }

    let image =
        image::DynamicImage::from_decoder(decoder).map_err(|source| ImageLoadError::Metadata {
            path: path.to_path_buf(),
            source,
        })?;
    if cancellation.is_cancelled() {
        return Err(ImageLoadError::Cancelled);
    }
    let rgba = image.into_rgba8();
    let width = rgba.width();
    let height = rgba.height();
    let decoded = decoded_image_from_rgba(rgba.into_raw(), width, height)?;
    apply_exif_orientation(decoded, orientation)
}

fn validate_output_size(width: u32, height: u32, limit: u64) -> Result<(), ImageLoadError> {
    let bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .unwrap_or(u64::MAX);
    if bytes > limit {
        Err(ImageLoadError::MemoryLimit { bytes, limit })
    } else {
        Ok(())
    }
}

pub fn rotate_decoded_image(
    decoded: &DecodedImage,
    quarter_turns: u8,
) -> Result<DecodedImage, ImageLoadError> {
    rotate_bgra8(
        &decoded.pixels_bgra8,
        decoded.width,
        decoded.height,
        quarter_turns,
    )
}

/// Resample a decoded image to `target_width` x `target_height` with the
/// given filter. Channel order is preserved byte-for-byte; only pixel
/// positions change.
pub fn resize_decoded_image(
    decoded: &DecodedImage,
    filter: ResampleFilter,
    target_width: u32,
    target_height: u32,
) -> Result<DecodedImage, ImageLoadError> {
    resize_bgra8(
        &decoded.pixels_bgra8,
        decoded.width,
        decoded.height,
        filter,
        target_width,
        target_height,
    )
}

pub fn resize_bgra8(
    pixels: &[u8],
    width: u32,
    height: u32,
    filter: ResampleFilter,
    target_width: u32,
    target_height: u32,
) -> Result<DecodedImage, ImageLoadError> {
    if target_width == 0 || target_height == 0 {
        return Err(invalid_buffer_length("target"));
    }
    let source_len = pixel_buffer_len(width, height)?;
    if pixels.len() != source_len {
        return Err(invalid_buffer_length("BGRA"));
    }
    if filter == ResampleFilter::MagicKernelSharp {
        return super::magic_kernel_sharp::resize(
            pixels,
            width,
            height,
            target_width,
            target_height,
        );
    }
    let filter_type = match filter {
        ResampleFilter::NearestNeighbor => image::imageops::FilterType::Nearest,
        ResampleFilter::Bilinear => image::imageops::FilterType::Triangle,
        ResampleFilter::Lanczos => image::imageops::FilterType::Lanczos3,
        ResampleFilter::MagicKernelSharp => unreachable!(),
    };
    let source = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(width, height, pixels)
        .ok_or_else(invalid_buffer_length_bgra)?;
    let resized = image::imageops::resize(&source, target_width, target_height, filter_type);
    Ok(DecodedImage {
        pixels_bgra8: resized.into_raw(),
        width: target_width,
        height: target_height,
    })
}

fn invalid_buffer_length_bgra() -> ImageLoadError {
    invalid_buffer_length("BGRA")
}

pub fn rotate_bgra8(
    source_bgra8: &[u8],
    source_width: u32,
    source_height: u32,
    quarter_turns: u8,
) -> Result<DecodedImage, ImageLoadError> {
    let source_len = pixel_buffer_len(source_width, source_height)?;
    if source_bgra8.len() != source_len {
        return Err(invalid_buffer_length("BGRA"));
    }

    match quarter_turns % 4 {
        0 => Ok(DecodedImage {
            pixels_bgra8: source_bgra8.to_vec(),
            width: source_width,
            height: source_height,
        }),
        turns => {
            let src_w = source_width as usize;
            let src_h = source_height as usize;
            let (width, height) = if turns % 2 == 1 {
                (source_height, source_width)
            } else {
                (source_width, source_height)
            };
            let dst_w = width as usize;
            let mut pixels_bgra8 = vec![0_u8; source_len];
            match turns {
                1 => {
                    for by in (0..src_h).step_by(ROTATE_BLOCK) {
                        let y_end = (by + ROTATE_BLOCK).min(src_h);
                        for bx in (0..src_w).step_by(ROTATE_BLOCK) {
                            let x_end = (bx + ROTATE_BLOCK).min(src_w);
                            for sy in by..y_end {
                                let tx = src_h - 1 - sy;
                                let src_row = sy * src_w;
                                for sx in bx..x_end {
                                    let src_off = (src_row + sx) * 4;
                                    let dst_off = (sx * dst_w + tx) * 4;
                                    pixels_bgra8[dst_off..dst_off + 4]
                                        .copy_from_slice(&source_bgra8[src_off..src_off + 4]);
                                }
                            }
                        }
                    }
                }
                2 => {
                    for sy in 0..src_h {
                        let src_row = sy * src_w;
                        let dst_row = (src_h - 1 - sy) * dst_w;
                        for sx in 0..src_w {
                            let src_off = (src_row + sx) * 4;
                            let dst_off = (dst_row + (src_w - 1 - sx)) * 4;
                            pixels_bgra8[dst_off..dst_off + 4]
                                .copy_from_slice(&source_bgra8[src_off..src_off + 4]);
                        }
                    }
                }
                3 => {
                    for by in (0..src_h).step_by(ROTATE_BLOCK) {
                        let y_end = (by + ROTATE_BLOCK).min(src_h);
                        for bx in (0..src_w).step_by(ROTATE_BLOCK) {
                            let x_end = (bx + ROTATE_BLOCK).min(src_w);
                            for sy in by..y_end {
                                let src_row = sy * src_w;
                                for sx in bx..x_end {
                                    let ty = src_w - 1 - sx;
                                    let src_off = (src_row + sx) * 4;
                                    let dst_off = (ty * dst_w + sy) * 4;
                                    pixels_bgra8[dst_off..dst_off + 4]
                                        .copy_from_slice(&source_bgra8[src_off..src_off + 4]);
                                }
                            }
                        }
                    }
                }
                _ => unreachable!(),
            }
            Ok(DecodedImage {
                pixels_bgra8,
                width,
                height,
            })
        }
    }
}

fn pixel_buffer_len(width: u32, height: u32) -> Result<usize, ImageLoadError> {
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| ImageLoadError::HeifMetadata {
            path: "(memory)".into(),
            message: "pixel buffer size overflow".into(),
        })
}

fn invalid_buffer_length(layout: &str) -> ImageLoadError {
    ImageLoadError::HeifMetadata {
        path: "(memory)".into(),
        message: format!("{layout} pixel buffer has an unexpected length"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgba_conversion_swaps_red_and_blue() {
        let decoded = decoded_image_from_rgba(vec![1, 2, 3, 4], 1, 1).unwrap();
        assert_eq!(decoded.pixels_bgra8, [3, 2, 1, 4]);
    }

    #[test]
    fn rotation_preserves_bgra_pixels_and_dimensions() {
        let decoded = DecodedImage {
            pixels_bgra8: vec![1, 0, 0, 255, 2, 0, 0, 255],
            width: 2,
            height: 1,
        };
        let clockwise = rotate_decoded_image(&decoded, 1).unwrap();
        assert_eq!((clockwise.width, clockwise.height), (1, 2));
        assert_eq!(clockwise.pixels_bgra8, decoded.pixels_bgra8);

        let reversed = rotate_decoded_image(&decoded, 2).unwrap();
        assert_eq!(reversed.pixels_bgra8, [2, 0, 0, 255, 1, 0, 0, 255]);
    }

    #[test]
    fn rotate_bgra8_validates_arm_zero_and_multi_block_rotations() {
        assert!(rotate_bgra8(&[0; 4], 2, 1, 0).is_err());
        assert!(rotate_bgra8(&[0; 4], 2, 1, 4).is_err());

        let width = 37_u32;
        let height = 35_u32;
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&[(x % 256) as u8, (y % 256) as u8, 42, 255]);
            }
        }
        let rot90 = rotate_bgra8(&pixels, width, height, 1).unwrap();
        assert_eq!((rot90.width, rot90.height), (height, width));
        let rot180 = rotate_bgra8(&rot90.pixels_bgra8, rot90.width, rot90.height, 1).unwrap();
        let direct180 = rotate_bgra8(&pixels, width, height, 2).unwrap();
        assert_eq!(rot180, direct180);
        let rot270 = rotate_bgra8(&rot180.pixels_bgra8, rot180.width, rot180.height, 1).unwrap();
        let direct270 = rotate_bgra8(&pixels, width, height, 3).unwrap();
        assert_eq!(rot270, direct270);
        let full_circle =
            rotate_bgra8(&rot270.pixels_bgra8, rot270.width, rot270.height, 1).unwrap();
        assert_eq!((full_circle.width, full_circle.height), (width, height));
        assert_eq!(full_circle.pixels_bgra8, pixels);
    }

    #[test]
    fn load_applies_exif_orientation_to_jpeg_dimensions_and_pixels() {
        use image::{codecs::jpeg::JpegEncoder, ExtendedColorType, ImageEncoder};
        // 4x2 image with red on left half, blue on right half, and EXIF Orientation=6 (90° CW)
        let mut rgb = Vec::with_capacity(4 * 2 * 3);
        for _y in 0..2 {
            for x in 0..4 {
                if x < 2 {
                    rgb.extend_from_slice(&[250, 10, 10]);
                } else {
                    rgb.extend_from_slice(&[10, 10, 250]);
                }
            }
        }
        let mut encoded = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut encoded, 100);
        let tiff_exif: [u8; 26] = [
            b'I', b'I', 0x2a, 0x00, 0x08, 0x00, 0x00, 0x00, 0x01, 0x00, 0x12, 0x01, 0x03, 0x00,
            0x01, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        encoder.set_exif_metadata(tiff_exif.to_vec()).unwrap();
        encoder
            .write_image(&rgb, 4, 2, ExtendedColorType::Rgb8)
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oriented.jpg");
        std::fs::write(&path, &encoded).unwrap();

        let probe = crate::ImageDocument::probe_layout_from_path(&path).unwrap();
        let meta = probe.document.metadata.unwrap();
        assert_eq!((meta.width, meta.height), (2, 4));

        let decoded = load_decoded_image_from_path(&path).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 4));
        // After 90° CW rotation, top row (y=0) is red (R high, B low), bottom row (y=3) is blue.
        let top_pixel = &decoded.pixels_bgra8[0..4];
        let bottom_start = (3 * 2) * 4;
        let bottom_pixel = &decoded.pixels_bgra8[bottom_start..bottom_start + 4];
        assert!(
            top_pixel[2] > top_pixel[0],
            "top should be reddish: {top_pixel:?}"
        );
        assert!(
            bottom_pixel[0] > bottom_pixel[2],
            "bottom should be bluish: {bottom_pixel:?}"
        );
    }

    #[test]
    fn output_size_policy_rejects_oversized_decode() {
        assert!(matches!(
            validate_output_size(2, 2, 15),
            Err(ImageLoadError::MemoryLimit {
                bytes: 16,
                limit: 15
            })
        ));
        assert!(validate_output_size(2, 2, 16).is_ok());
    }

    #[test]
    fn resize_preserves_channel_order_and_target_dimensions() {
        // Two horizontal pixels: red then blue (BGRA-named buffer, channels
        // must survive untouched).
        let decoded = DecodedImage {
            pixels_bgra8: vec![1, 2, 3, 255, 4, 5, 6, 255],
            width: 2,
            height: 1,
        };

        let resized =
            resize_decoded_image(&decoded, ResampleFilter::NearestNeighbor, 4, 2).unwrap();

        assert_eq!(resized.width, 4);
        assert_eq!(resized.height, 2);
        for pixel in resized.pixels_bgra8.chunks_exact(4) {
            assert!(
                pixel == [1, 2, 3, 255] || pixel == [4, 5, 6, 255],
                "unexpected pixel {pixel:?}"
            );
        }
    }

    #[test]
    fn resize_rejects_zero_targets_and_bad_buffers() {
        let decoded = DecodedImage {
            pixels_bgra8: vec![0; 8],
            width: 2,
            height: 1,
        };
        assert!(resize_decoded_image(&decoded, ResampleFilter::Lanczos, 0, 4).is_err());
        assert!(resize_decoded_image(&decoded, ResampleFilter::Lanczos, 4, 0).is_err());
        let short = DecodedImage {
            pixels_bgra8: vec![0; 4],
            width: 2,
            height: 1,
        };
        assert!(resize_decoded_image(&short, ResampleFilter::Bilinear, 4, 4).is_err());
    }
}
