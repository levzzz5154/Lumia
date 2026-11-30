use gpui_kit::{point, px, rgb, Bounds, ColorExt as _, PathBuilder, Pixels, Point, Rgba, Window};
use lumia_core::ComfyWorkflow;

use crate::comfy_workflow::ComfyNodeRectMap;

pub(crate) const GRAPH_CULL_MARGIN: f32 = 96.0;

pub(crate) fn rect_intersects_viewport(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    view_w: f32,
    view_h: f32,
    margin: f32,
) -> bool {
    x + w >= -margin && x <= view_w + margin && y + h >= -margin && y <= view_h + margin
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_graph_background_and_links(
    bounds: Bounds<Pixels>,
    pan_x: f32,
    pan_y: f32,
    zoom: f32,
    selected_id: Option<i64>,
    workflow: &ComfyWorkflow,
    node_rects: &ComfyNodeRectMap,
    window: &mut Window,
) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);
    let view_w = f32::from(bounds.size.width);
    let view_h = f32::from(bounds.size.height);

    for group in &workflow.groups {
        let local_x = group.bounds[0] * zoom + pan_x;
        let local_y = group.bounds[1] * zoom + pan_y;
        let gw = group.bounds[2] * zoom;
        let gh = group.bounds[3] * zoom;
        if gw < 2.0
            || gh < 2.0
            || !rect_intersects_viewport(
                local_x,
                local_y,
                gw,
                gh,
                view_w,
                view_h,
                GRAPH_CULL_MARGIN,
            )
        {
            continue;
        }
        let color = group.color.unwrap_or(0x3f789e);
        window.paint_quad(gpui_kit::quad(
            Bounds::new(
                point(px(ox + local_x), px(oy + local_y)),
                gpui_kit::size(px(gw), px(gh)),
            ),
            gpui_kit::Corners::all(px(6.0)),
            rgb(color).opacity(0.12),
            gpui_kit::Edges::all(px(1.0)),
            rgb(color).opacity(0.45),
            gpui_kit::BorderStyle::Solid,
        ));
    }

    for link in &workflow.links {
        let Some(&(orig_pos, orig_size, _, orig_outputs)) = node_rects.get(&link.origin_id) else {
            continue;
        };
        let Some(&(targ_pos, targ_size, targ_inputs, _)) = node_rects.get(&link.target_id) else {
            continue;
        };

        let start = slot_anchor(
            ox,
            oy,
            pan_x,
            pan_y,
            zoom,
            orig_pos,
            orig_size,
            link.origin_slot,
            orig_outputs.max(1),
            true,
        );
        let end = slot_anchor(
            ox,
            oy,
            pan_x,
            pan_y,
            zoom,
            targ_pos,
            targ_size,
            link.target_slot,
            targ_inputs.max(1),
            false,
        );

        let dx = (f32::from(end.x) - f32::from(start.x)).abs();
        let ctrl_offset = (dx * 0.45).clamp(24.0 * zoom.max(0.4), 180.0 * zoom.max(0.4));
        let min_x = f32::from(start.x).min(f32::from(end.x)) - ctrl_offset - ox;
        let max_x = f32::from(start.x).max(f32::from(end.x)) + ctrl_offset - ox;
        let min_y = f32::from(start.y).min(f32::from(end.y)) - oy;
        let max_y = f32::from(start.y).max(f32::from(end.y)) - oy;
        if !rect_intersects_viewport(
            min_x,
            min_y,
            max_x - min_x,
            max_y - min_y,
            view_w,
            view_h,
            GRAPH_CULL_MARGIN,
        ) {
            continue;
        }

        let is_highlighted =
            selected_id == Some(link.origin_id) || selected_id == Some(link.target_id);
        let stroke_w = if is_highlighted {
            (2.6 * zoom.sqrt()).clamp(2.0, 3.5)
        } else {
            (1.6 * zoom.sqrt()).clamp(1.1, 2.4)
        };

        let ctrl1 = point(start.x + px(ctrl_offset), start.y);
        let ctrl2 = point(end.x - px(ctrl_offset), end.y);

        let mut pb = PathBuilder::stroke(px(stroke_w));
        pb.move_to(start);
        pb.cubic_bezier_to(end, ctrl1, ctrl2);
        if let Ok(path) = pb.build() {
            let color = link_type_color(&link.data_type);
            let alpha = if is_highlighted { 0.95 } else { 0.55 };
            window.paint_path(path, Rgba::from(rgb(color)).opacity(alpha));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn slot_anchor(
    ox: f32,
    oy: f32,
    pan_x: f32,
    pan_y: f32,
    zoom: f32,
    pos: [f32; 2],
    size: [f32; 2],
    slot_idx: usize,
    slot_count: usize,
    is_output: bool,
) -> Point<Pixels> {
    let x = if is_output { pos[0] + size[0] } else { pos[0] };
    let header_world = 24.0;
    let body_h = (size[1] - header_world).max(16.0);
    let frac = (slot_idx as f32 + 0.5) / (slot_count as f32);
    let y = pos[1] + header_world + body_h * frac.clamp(0.1, 0.9);
    point(px(ox + x * zoom + pan_x), px(oy + y * zoom + pan_y))
}

fn link_type_color(data_type: &str) -> u32 {
    match data_type.to_ascii_uppercase().as_str() {
        "MODEL" => 0x60a5fa,
        "CLIP" => 0xfacc15,
        "VAE" => 0xf87171,
        "CONDITIONING" => 0xfb923c,
        "LATENT" => 0xe879f9,
        "IMAGE" | "MASK" => 0x22d3ee,
        "STRING" => 0x4ade80,
        "INT" | "FLOAT" | "NUMBER" => 0x94a3b8,
        "SIGMAS" | "NOISE" | "SAMPLER" | "GUIDER" => 0xc084fc,
        _ => 0x9ca3af,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frustum_culling_keeps_visible_and_margin_rects_and_drops_far_offscreen() {
        assert!(rect_intersects_viewport(
            10.0, 10.0, 100.0, 80.0, 500.0, 400.0, 50.0
        ));
        assert!(rect_intersects_viewport(
            -120.0, 10.0, 100.0, 80.0, 500.0, 400.0, 50.0
        ));
        assert!(!rect_intersects_viewport(
            -200.0, 10.0, 100.0, 80.0, 500.0, 400.0, 50.0
        ));
        assert!(!rect_intersects_viewport(
            600.0, 10.0, 100.0, 80.0, 500.0, 400.0, 50.0
        ));
        assert!(!rect_intersects_viewport(
            10.0, 500.0, 100.0, 80.0, 500.0, 400.0, 50.0
        ));
    }
}
