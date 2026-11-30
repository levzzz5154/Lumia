use super::*;

#[test]
fn regional_output_matches_full_resize_at_every_scale() {
    let pixels: Vec<u8> = (0..13 * 11 * 4).map(|i| ((i * 71) % 256) as u8).collect();
    for (w, h) in [(7, 5), (31, 29), (13, 11), (13, 31), (31, 11)] {
        let full = resize(&pixels, 13, 11, w, h).unwrap();
        for (x, y) in [(0, 0), (w / 2, h / 2), (w - 1, h - 1)] {
            let region = super::super::ImagePixelRect::new(x, y, (w - x).min(5), (h - y).min(4));
            let crop = resize_magic_kernel_sharp_region(&pixels, (13, 11), (w, h), region).unwrap();
            for row in 0..region.height as usize {
                let start = ((y as usize + row) * w as usize + x as usize) * 4;
                let dst = row * region.width as usize * 4;
                assert_eq!(
                    &crop.pixels_bgra8[dst..dst + region.width as usize * 4],
                    &full.pixels_bgra8[start..start + region.width as usize * 4]
                );
            }
        }
    }
}

#[test]
fn banded_output_matches_a_single_band_when_enlarging_and_reducing() {
    let pixels: Vec<u8> = (0..40 * 50 * 4).map(|i| ((i * 37) % 256) as u8).collect();
    let cancel = DecodeCancellation::default();
    for (w, h) in [(90u32, 131u32), (17, 23)] {
        let x_taps = TapTable::build(40, w, 0, w);
        let y_taps = TapTable::build(50, h, 0, h);
        let mut single = vec![0; (w * h * 4) as usize];
        let mut banded = single.clone();
        filter_rows(
            &pixels,
            40,
            x_taps.as_slice(),
            y_taps.as_slice(),
            &mut single,
            1,
            &cancel,
        )
        .unwrap();
        filter_rows(
            &pixels,
            40,
            x_taps.as_slice(),
            y_taps.as_slice(),
            &mut banded,
            5,
            &cancel,
        )
        .unwrap();
        assert_eq!(single, banded);
    }
}

#[test]
fn cancellation_stops_resampling_and_flat_taps_match_opaque_fast_path() {
    let pixels: Vec<u8> = (0..16 * 12)
        .flat_map(|i| [(i * 13) as u8, (i * 29) as u8, (i * 43) as u8, 255])
        .collect();
    let cancel = DecodeCancellation::default();
    cancel.cancel();
    let region = super::super::ImagePixelRect::new(0, 0, 8, 6);
    assert!(matches!(
        resize_magic_kernel_sharp_region_with_cancellation(
            &pixels,
            (16, 12),
            (8, 6),
            region,
            &cancel
        ),
        Err(ImageLoadError::Cancelled)
    ));
    let full = resize(&pixels, 16, 12, 24, 18).unwrap();
    assert!(full.pixels_bgra8.chunks_exact(4).all(|p| p[3] == 255));
    let sub = super::super::ImagePixelRect::new(5, 4, 9, 7);
    let crop = resize_magic_kernel_sharp_region(&pixels, (16, 12), (24, 18), sub).unwrap();
    for row in 0..sub.height as usize {
        let full_start = ((sub.y as usize + row) * 24 + sub.x as usize) * 4;
        let crop_start = row * sub.width as usize * 4;
        assert_eq!(
            &crop.pixels_bgra8[crop_start..crop_start + sub.width as usize * 4],
            &full.pixels_bgra8[full_start..full_start + sub.width as usize * 4]
        );
    }
}

#[test]
fn invalid_regions_and_sources_return_errors() {
    for region in [
        super::super::ImagePixelRect::new(9, 0, 2, 1),
        super::super::ImagePixelRect::new(u32::MAX, 0, 2, 1),
        super::super::ImagePixelRect::new(0, 0, 0, 1),
    ] {
        assert!(resize_magic_kernel_sharp_region(&[0; 4], (1, 1), (10, 10), region).is_err());
    }
    assert!(resize(&[], 0, 0, 1, 1).is_err());
}

#[test]
fn full_kernel_matches_magic_convolved_with_seven_tap_sharp() {
    // Independent construction: quadratic B-spline plus the 2021
    // discrete Sharp coefficients, rather than the piecewise polynomial.
    let sharp = [-1.0, 6.0, -35.0, 204.0, -35.0, 6.0, -1.0];
    for sample in -500..=500 {
        let x = f64::from(sample) / 100.0;
        let expected: f64 = sharp
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let t = (x - (i as f64 - 3.0)).abs();
                let magic = if t < 0.5 {
                    0.75 - t * t
                } else if t < 1.5 {
                    0.5 * (t - 1.5).powi(2)
                } else {
                    0.0
                };
                c / 144.0 * magic
            })
            .sum();
        assert!((kernel(x) - expected).abs() < 1e-12, "x={x}");
    }
}

#[test]
fn identity_preserves_all_bytes_including_hidden_colors() {
    let pixels = [255, 7, 19, 0, 30, 90, 170, 128, 0, 255, 0, 255];
    assert_eq!(resize(&pixels, 3, 1, 3, 1).unwrap().pixels_bgra8, pixels);
}

#[test]
fn alpha_ringing_preserves_visible_color() {
    let pixels = [40, 80, 120, 0, 40, 80, 120, 255];
    let result = resize(&pixels, 2, 1, 32, 1).unwrap();
    for p in result.pixels_bgra8.chunks_exact(4) {
        if p[3] != 0 {
            assert_eq!(&p[..3], &[40, 80, 120]);
        } else {
            assert_eq!(&p[..3], &[0, 0, 0]);
        }
    }
}

#[test]
fn reduction_suppresses_checkerboard_aliasing() {
    let pixels: Vec<u8> = (0..64)
        .flat_map(|i| {
            let value = if i % 2 == 0 { 0 } else { 255 };
            [value, value, value, 255]
        })
        .collect();
    let result = resize(&pixels, 64, 1, 8, 1).unwrap();
    for p in result.pixels_bgra8.chunks_exact(4).skip(2).take(4) {
        assert!((i32::from(p[0]) - 128).abs() <= 1);
        assert_eq!(p[3], 255);
    }
}

#[test]
fn constant_image_stays_constant_at_both_scales() {
    let pixels = [40, 80, 160, 255].repeat(16);
    for (width, height) in [(2, 2), (9, 7)] {
        let resized = resize(&pixels, 4, 4, width, height).unwrap();
        assert!(resized
            .pixels_bgra8
            .chunks_exact(4)
            .all(|p| p == [40, 80, 160, 255]));
    }
}

#[test]
fn transparent_colors_do_not_bleed_into_opaque_pixels() {
    let pixels = [255, 0, 0, 0, 0, 0, 255, 255];
    let resized = resize(&pixels, 2, 1, 7, 1).unwrap();
    for pixel in resized.pixels_bgra8.chunks_exact(4) {
        if pixel[3] > 0 {
            assert_eq!(pixel[0], 0);
            assert_eq!(pixel[1], 0);
        }
    }
}
