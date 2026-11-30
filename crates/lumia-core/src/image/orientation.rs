use super::{rotate_bgra8, DecodedImage, ImageLoadError};

const TRANSPOSE_BLOCK: usize = 32;

/// Return the display `(width, height)` after applying EXIF orientation `1..=8`.
pub(super) const fn oriented_dimensions(width: u32, height: u32, orientation: u16) -> (u32, u32) {
    match orientation {
        5..=8 => (height, width),
        _ => (width, height),
    }
}

/// Apply EXIF orientation `1..=8` to a decoded BGRA8 image so pixels are upright.
pub(super) fn apply_exif_orientation(
    decoded: DecodedImage,
    orientation: u16,
) -> Result<DecodedImage, ImageLoadError> {
    match orientation {
        1 => Ok(decoded),
        2 => flip_horizontal(&decoded),
        3 => rotate_bgra8(&decoded.pixels_bgra8, decoded.width, decoded.height, 2),
        4 => flip_vertical(&decoded),
        5 => transpose(&decoded),
        6 => rotate_bgra8(&decoded.pixels_bgra8, decoded.width, decoded.height, 1),
        7 => transverse(&decoded),
        8 => rotate_bgra8(&decoded.pixels_bgra8, decoded.width, decoded.height, 3),
        _ => Ok(decoded),
    }
}

fn validate_len(decoded: &DecodedImage) -> Result<usize, ImageLoadError> {
    let expected = (decoded.width as usize)
        .checked_mul(decoded.height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| ImageLoadError::HeifMetadata {
            path: "(memory)".into(),
            message: "pixel buffer size overflow".into(),
        })?;
    if decoded.pixels_bgra8.len() != expected {
        return Err(ImageLoadError::HeifMetadata {
            path: "(memory)".into(),
            message: "BGRA pixel buffer has an unexpected length".into(),
        });
    }
    Ok(expected)
}

fn flip_horizontal(decoded: &DecodedImage) -> Result<DecodedImage, ImageLoadError> {
    let len = validate_len(decoded)?;
    let width = decoded.width as usize;
    let height = decoded.height as usize;
    let mut output = vec![0_u8; len];
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let src = (row + x) * 4;
            let dst = (row + (width - 1 - x)) * 4;
            output[dst..dst + 4].copy_from_slice(&decoded.pixels_bgra8[src..src + 4]);
        }
    }
    Ok(DecodedImage {
        pixels_bgra8: output,
        width: decoded.width,
        height: decoded.height,
    })
}

fn flip_vertical(decoded: &DecodedImage) -> Result<DecodedImage, ImageLoadError> {
    let len = validate_len(decoded)?;
    let row_bytes = decoded.width as usize * 4;
    let height = decoded.height as usize;
    let mut output = vec![0_u8; len];
    for y in 0..height {
        let src_start = y * row_bytes;
        let dst_start = (height - 1 - y) * row_bytes;
        output[dst_start..dst_start + row_bytes]
            .copy_from_slice(&decoded.pixels_bgra8[src_start..src_start + row_bytes]);
    }
    Ok(DecodedImage {
        pixels_bgra8: output,
        width: decoded.width,
        height: decoded.height,
    })
}

fn transpose(decoded: &DecodedImage) -> Result<DecodedImage, ImageLoadError> {
    let len = validate_len(decoded)?;
    let src_w = decoded.width as usize;
    let src_h = decoded.height as usize;
    let dst_w = src_h;
    let mut output = vec![0_u8; len];
    for by in (0..src_h).step_by(TRANSPOSE_BLOCK) {
        let y_end = (by + TRANSPOSE_BLOCK).min(src_h);
        for bx in (0..src_w).step_by(TRANSPOSE_BLOCK) {
            let x_end = (bx + TRANSPOSE_BLOCK).min(src_w);
            for sy in by..y_end {
                let src_row = sy * src_w;
                for sx in bx..x_end {
                    let src = (src_row + sx) * 4;
                    let dst = (sx * dst_w + sy) * 4;
                    output[dst..dst + 4].copy_from_slice(&decoded.pixels_bgra8[src..src + 4]);
                }
            }
        }
    }
    Ok(DecodedImage {
        pixels_bgra8: output,
        width: decoded.height,
        height: decoded.width,
    })
}

fn transverse(decoded: &DecodedImage) -> Result<DecodedImage, ImageLoadError> {
    let len = validate_len(decoded)?;
    let src_w = decoded.width as usize;
    let src_h = decoded.height as usize;
    let dst_w = src_h;
    let mut output = vec![0_u8; len];
    for by in (0..src_h).step_by(TRANSPOSE_BLOCK) {
        let y_end = (by + TRANSPOSE_BLOCK).min(src_h);
        for bx in (0..src_w).step_by(TRANSPOSE_BLOCK) {
            let x_end = (bx + TRANSPOSE_BLOCK).min(src_w);
            for sy in by..y_end {
                let tx = src_h - 1 - sy;
                let src_row = sy * src_w;
                for sx in bx..x_end {
                    let ty = src_w - 1 - sx;
                    let src = (src_row + sx) * 4;
                    let dst = (ty * dst_w + tx) * 4;
                    output[dst..dst + 4].copy_from_slice(&decoded.pixels_bgra8[src..src + 4]);
                }
            }
        }
    }
    Ok(DecodedImage {
        pixels_bgra8: output,
        width: decoded.height,
        height: decoded.width,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_3x2() -> DecodedImage {
        // Layout (3 wide x 2 tall):
        // [1, 2, 3]
        // [4, 5, 6]
        let mut pixels = Vec::new();
        for id in 1_u8..=6 {
            pixels.extend_from_slice(&[id, 0, 0, 255]);
        }
        DecodedImage {
            pixels_bgra8: pixels,
            width: 3,
            height: 2,
        }
    }

    fn ids(image: &DecodedImage) -> Vec<u8> {
        image.pixels_bgra8.chunks_exact(4).map(|p| p[0]).collect()
    }

    #[test]
    fn exif_orientations_transform_dimensions_and_pixels() {
        let cases: &[(u16, (u32, u32), &[u8])] = &[
            (1, (3, 2), &[1, 2, 3, 4, 5, 6]),
            (2, (3, 2), &[3, 2, 1, 6, 5, 4]),
            (3, (3, 2), &[6, 5, 4, 3, 2, 1]),
            (4, (3, 2), &[4, 5, 6, 1, 2, 3]),
            (5, (2, 3), &[1, 4, 2, 5, 3, 6]),
            (6, (2, 3), &[4, 1, 5, 2, 6, 3]),
            (7, (2, 3), &[6, 3, 5, 2, 4, 1]),
            (8, (2, 3), &[3, 6, 2, 5, 1, 4]),
        ];
        for &(orientation, expected_dims, expected_ids) in cases {
            assert_eq!(oriented_dimensions(3, 2, orientation), expected_dims);
            let out = apply_exif_orientation(sample_3x2(), orientation).unwrap();
            assert_eq!(
                (out.width, out.height),
                expected_dims,
                "orientation {orientation}"
            );
            assert_eq!(ids(&out), expected_ids, "orientation {orientation}");
        }
    }
}
