use super::*;
use gpui_kit::{point, px, size};

#[test]
fn proportional_partner_pan_keeps_same_fraction_pinned_across_resolutions() {
    let left_bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(800.0), px(600.0)));
    let right_bounds = Bounds::new(point(px(800.0), px(0.0)), size(px(800.0), px(600.0)));
    let mut left = ViewportState::default();
    let mut right = ViewportState::default();
    left.set_zoom(0.5); // 2000x1000 -> 1000x500
    right.set_zoom(0.5); // 1000x1000 -> 500x500

    let fraction = (0.25, 0.25);
    apply_anchored_scroll_zoom(
        &mut left,
        Some((2000, 1000)),
        Some(left_bounds),
        true,
        fraction,
    );
    apply_anchored_scroll_zoom(
        &mut right,
        Some((1000, 1000)),
        Some(right_bounds),
        true,
        fraction,
    );

    // Width grew 2x more on left than right, so left pan_x must be 2x right pan_x.
    assert!((left.pan_x - 2.0 * right.pan_x).abs() < 1e-3);
    // Height grew equally on both panes, so pan_y matches.
    assert!((left.pan_y - right.pan_y).abs() < 1e-3);
}

#[test]
fn rapid_consecutive_scroll_steps_use_updated_viewport_scale() {
    let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(1000.0), px(800.0)));
    let mut viewport = ViewportState::default();
    let dims = (2000, 1000);
    apply_anchored_scroll_zoom(&mut viewport, Some(dims), Some(bounds), true, (0.2, 0.2));
    let first_pan = viewport.pan_x;
    apply_anchored_scroll_zoom(&mut viewport, Some(dims), Some(bounds), true, (0.2, 0.2));
    assert!(viewport.pan_x > first_pan);
    assert!(viewport.zoom > 0.65);
}
