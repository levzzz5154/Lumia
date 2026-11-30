use super::*;
use gpui_kit::{point, size};

#[test]
fn annotation_geometry_prefers_prepainted_image_bounds() {
    let bounds = Bounds::new(point(px(120.0), px(40.0)), size(px(500.0), px(250.0)));
    let geom = annotation_geometry_from_bounds(
        Some(bounds),
        Some((400.0, 200.0)),
        (1000.0, 800.0),
        (0.0, 0.0),
        (1000, 500),
    )
    .expect("geometry from prepainted bounds");

    assert!(geom.contains(370.0, 165.0));
    assert!(!geom.contains(119.0, 165.0));
    assert_eq!(geom.pointer_to_source(370.0, 165.0), (500.0, 250.0));
    assert_eq!(geom.pointer_to_source(120.0, 40.0), (0.0, 0.0));
    assert_eq!(geom.pointer_to_source(620.0, 290.0), (1000.0, 500.0));
}

#[test]
fn annotation_geometry_fallback_accounts_for_viewer_panel_width_and_pan() {
    let geom = annotation_geometry_from_bounds(
        None,
        Some((400.0, 200.0)),
        (800.0, 600.0),
        (30.0, -20.0),
        (800, 400),
    )
    .expect("fallback geometry");

    assert_eq!((geom.left, geom.top), (230.0, 180.0));
    assert_eq!(geom.pointer_to_source(430.0, 280.0), (400.0, 200.0));
}

#[test]
fn source_space_drag_rect_handles_reverse_drag_and_clamping() {
    let drag = AnnotationDrag {
        start_x: 300.0,
        start_y: 200.0,
        current_x: 100.0,
        current_y: 50.0,
    };
    assert_eq!(
        drag_source_rect(drag, (400, 300)),
        (100.0, 50.0, 200.0, 150.0)
    );
}
