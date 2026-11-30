use super::*;

#[test]
fn high_zoom_keeps_full_scale_but_allocates_only_visible_pixels() {
    let g = geometry(
        Path::new("a.png"),
        ResampleFilter::MagicKernelSharp,
        (4000, 3000),
        0,
        (40000.0, 30000.0),
        (1200.0, 800.0),
        (0.0, 0.0),
        2.0,
    )
    .unwrap();
    assert_eq!((g.key.width, g.key.height), (80000, 60000));
    // Visible 38800..41200 x 29200..30800, snapped out and overscanned.
    assert_eq!(
        g.key.region,
        Some(ImagePixelRect::new(38144, 28672, 3584, 2816))
    );
    assert_eq!(g.visible, (19400.0, 14600.0));
}

#[test]
fn panning_reuses_the_region_until_the_view_crosses_a_snap_line() {
    let at = |pan_x: f32| {
        geometry(
            Path::new("a.png"),
            ResampleFilter::MagicKernelSharp,
            (100, 100),
            0,
            (10000.0, 10000.0),
            (1000.0, 800.0),
            (pan_x, 0.0),
            1.0,
        )
        .unwrap()
    };
    // Visible x is 4500..5500 at rest: snapped to 4352..5632, then overscanned.
    let rest = at(0.0);
    assert_eq!(rest.key.region.unwrap().x, 3840);
    assert_eq!(rest.key.region.unwrap().width, 2304);
    assert_eq!(rest.key, at(100.0).key);
    assert_eq!(rest.key, at(-100.0).key);

    // Past a snap line the region moves by whole steps of the same grid,
    // and the old one still covers the new view.
    let moved = at(200.0);
    assert_eq!(moved.key.width, rest.key.width);
    assert_eq!(moved.key.region.unwrap().x, 3840 - SNAP);
    assert!(rest.key.region.unwrap().x <= 4300);
}

#[test]
fn fitting_and_offscreen_images_have_bounded_regions() {
    let g = geometry(
        Path::new("a.png"),
        ResampleFilter::MagicKernelSharp,
        (100, 100),
        0,
        (200.0, 200.0),
        (1000.0, 800.0),
        (0.0, 0.0),
        1.5,
    )
    .unwrap();
    assert_eq!(g.key.region, Some(ImagePixelRect::new(0, 0, 300, 300)));
    assert!(geometry(
        Path::new("a.png"),
        ResampleFilter::MagicKernelSharp,
        (100, 100),
        0,
        (200.0, 200.0),
        (1000.0, 800.0),
        (2000.0, 0.0),
        1.0
    )
    .is_none());
}
