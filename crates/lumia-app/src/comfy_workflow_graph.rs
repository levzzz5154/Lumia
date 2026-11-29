use std::collections::HashMap;

use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    canvas, div, point, px, rgb, AnyElement, Bounds, ColorExt as _, Context, FontWeight,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement,
    PathBuilder, Pixels, Point, Rgba, ScrollDelta, ScrollWheelEvent, Styled, Window,
};
use lumia_core::{ComfyGroup, ComfyLink, ComfyNode, ComfyNodeMode, ComfyPromptRole, ComfyWorkflow};

use crate::app::LumiaApp;
use crate::palette::Palette;

impl LumiaApp {
    pub(crate) fn render_comfy_graph_canvas(
        &self,
        workflow: &ComfyWorkflow,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pan_x = self.comfy.pan_x;
        let pan_y = self.comfy.pan_y;
        let zoom = self.comfy.zoom;
        let selected_id = self.comfy.selected_node_id;
        let needs_fit = self.comfy.needs_fit;
        let self_handle = self.self_handle.clone();

        let node_rects: HashMap<i64, ([f32; 2], [f32; 2], usize, usize)> = workflow
            .nodes
            .iter()
            .map(|n| (n.id, (n.pos, n.effective_size(), n.inputs.len(), n.outputs.len())))
            .collect();

        let groups_for_paint = workflow.groups.clone();
        let links_for_paint = workflow.links.clone();

        let background_canvas = canvas(
            move |bounds, _window, cx| {
                let _ = self_handle.update(cx, |this, cx| {
                    let prev_size = this.comfy.canvas_bounds.map(|b| b.size);
                    this.comfy.canvas_bounds = Some(bounds);
                    if needs_fit || (prev_size != Some(bounds.size) && this.comfy.needs_fit) {
                        let w = f32::from(bounds.size.width);
                        let h = f32::from(bounds.size.height);
                        if w > 10.0 && h > 10.0 {
                            this.comfy.fit_to_viewport(w, h);
                            cx.notify();
                        }
                    }
                });
                bounds
            },
            move |bounds, _prepaint, window, _cx| {
                paint_graph_background_and_links(
                    bounds,
                    pan_x,
                    pan_y,
                    zoom,
                    selected_id,
                    &groups_for_paint,
                    &links_for_paint,
                    &node_rects,
                    window,
                );
            },
        )
        .absolute()
        .inset_0()
        .size_full();

        let group_labels: Vec<AnyElement> = workflow
            .groups
            .iter()
            .enumerate()
            .map(|(idx, group)| {
                let x = group.bounds[0] * zoom + pan_x + 6.0;
                let y = group.bounds[1] * zoom + pan_y + 4.0;
                let color = group.color.unwrap_or(0x6b8cae);
                div()
                    .id(("comfy-group-label", idx))
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(color))
                    .child(group.title.clone())
                    .into_any_element()
            })
            .collect();

        let node_cards: Vec<AnyElement> = workflow
            .nodes
            .iter()
            .map(|node| {
                self.render_comfy_node_card(node, pan_x, pan_y, zoom, selected_id == Some(node.id), cx)
            })
            .collect();

        div()
            .id("comfy-graph-viewport")
            .relative()
            .flex_1()
            .min_h(px(120.0))
            .overflow_hidden()
            .bg(rgb(0x13151a))
            .border_b_1()
            .border_color(rgb(palette.border))
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _, cx| {
                cx.stop_propagation();
                let delta = match event.delta {
                    ScrollDelta::Pixels(d) => f32::from(d.y),
                    ScrollDelta::Lines(d) => d.y,
                };
                if delta.abs() > 0.0 {
                    this.comfy.zoom_at_point(delta > 0.0, event.position);
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if event.click_count >= 2 {
                        if let Some(bounds) = this.comfy.canvas_bounds {
                            this.comfy.fit_to_viewport(
                                f32::from(bounds.size.width),
                                f32::from(bounds.size.height),
                            );
                        }
                        this.comfy.is_panning = false;
                        this.comfy.last_mouse_pos = None;
                        cx.notify();
                        return;
                    }
                    this.comfy.is_panning = true;
                    this.comfy.last_mouse_pos = Some(event.position);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.comfy.is_panning && event.dragging() {
                    if let Some(last) = this.comfy.last_mouse_pos {
                        this.comfy.pan_x += f32::from(event.position.x - last.x);
                        this.comfy.pan_y += f32::from(event.position.y - last.y);
                        this.comfy.last_mouse_pos = Some(event.position);
                        this.comfy.needs_fit = false;
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.comfy.is_panning {
                        this.comfy.is_panning = false;
                        this.comfy.last_mouse_pos = None;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.comfy.is_panning {
                        this.comfy.is_panning = false;
                        this.comfy.last_mouse_pos = None;
                        cx.notify();
                    }
                }),
            )
            .child(background_canvas)
            .children(group_labels)
            .children(node_cards)
            .child(
                div()
                    .absolute()
                    .right_2()
                    .bottom_2()
                    .px_2()
                    .py(px(2.0))
                    .rounded_sm()
                    .bg(gpui_kit::black().opacity(0.55))
                    .text_xs()
                    .text_color(rgb(palette.muted_text))
                    .child(format!(
                        "{}% · Drag to pan · Scroll to zoom · Double-click to fit",
                        (zoom * 100.0).round() as i32
                    )),
            )
            .into_any_element()
    }

    fn render_comfy_node_card(
        &self,
        node: &ComfyNode,
        pan_x: f32,
        pan_y: f32,
        zoom: f32,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let [raw_w, raw_h] = node.effective_size();
        let x = node.pos[0] * zoom + pan_x;
        let y = node.pos[1] * zoom + pan_y;
        let w = (raw_w * zoom).max(26.0);
        let h = (raw_h * zoom).max(16.0);

        let accent = node_accent_color(node);
        let is_bypassed = node.mode == ComfyNodeMode::Bypassed;
        let is_muted = node.mode == ComfyNodeMode::Muted;
        let dimmed = is_bypassed || is_muted;

        let body_bg = if let Some(bg) = node.bgcolor {
            rgb(bg).opacity(if dimmed { 0.45 } else { 0.92 })
        } else if is_bypassed {
            rgb(0x2a1f36).opacity(0.75)
        } else {
            rgb(0x1f232b).opacity(if dimmed { 0.52 } else { 0.94 })
        };

        let header_bg = if let Some(c) = node.color {
            rgb(c).opacity(if dimmed { 0.55 } else { 0.95 })
        } else {
            rgb(accent).opacity(if dimmed { 0.28 } else { 0.42 })
        };

        let border_color = if selected {
            rgb(0xffffff)
        } else if is_bypassed {
            rgb(0x9b6bd6).opacity(0.7)
        } else {
            rgb(accent).opacity(if dimmed { 0.35 } else { 0.65 })
        };

        let show_title = w >= 42.0 && h >= 18.0;
        let show_body = w >= 72.0 && h >= 36.0 && !node.collapsed;
        let header_h = (22.0 * zoom).clamp(13.0, 24.0);
        let title_font = (11.0 * zoom).clamp(8.0, 12.0);
        let body_font = (10.0 * zoom).clamp(8.0, 11.0);

        let summary_text = show_body.then(|| node_body_preview(node)).flatten();
        let node_id = node.id;
        let title_str = node.display_title().to_string();

        div()
            .id(("comfy-node", node.id as usize))
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(w))
            .h(px(h))
            .rounded(px((5.0 * zoom).clamp(2.0, 6.0)))
            .border(px(if selected { 2.0 } else { 1.0 }))
            .border_color(border_color)
            .bg(body_bg)
            .overflow_hidden()
            .cursor_pointer()
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.comfy.selected_node_id = Some(node_id);
                    cx.notify();
                }),
            )
            .child(
                div()
                    .h(px(header_h))
                    .flex_none()
                    .px(px((5.0 * zoom).clamp(2.0, 6.0)))
                    .bg(header_bg)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .overflow_hidden()
                    .when(show_title, |hdr| {
                        hdr.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_size(px(title_font))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(if dimmed { 0xb8bec9 } else { 0xf2f4f8 }))
                                .child(title_str),
                        )
                    })
                    .when(show_title && dimmed && w >= 64.0, |hdr| {
                        hdr.child(
                            div()
                                .flex_none()
                                .text_size(px((9.0 * zoom).clamp(7.0, 10.0)))
                                .text_color(rgb(0xd4b5ff))
                                .child(if is_bypassed { "BYP" } else { "MUTE" }),
                        )
                    }),
            )
            .children(summary_text.map(|preview| {
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .px(px((5.0 * zoom).clamp(3.0, 6.0)))
                    .py(px((3.0 * zoom).clamp(2.0, 4.0)))
                    .text_size(px(body_font))
                    .text_color(rgb(if dimmed { 0x8e95a3 } else { 0xcbd2de }))
                    .child(preview)
            }))
            .into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_graph_background_and_links(
    bounds: Bounds<Pixels>,
    pan_x: f32,
    pan_y: f32,
    zoom: f32,
    selected_id: Option<i64>,
    groups: &[ComfyGroup],
    links: &[ComfyLink],
    node_rects: &HashMap<i64, ([f32; 2], [f32; 2], usize, usize)>,
    window: &mut Window,
) {
    let ox = f32::from(bounds.origin.x);
    let oy = f32::from(bounds.origin.y);

    for group in groups {
        let gx = ox + group.bounds[0] * zoom + pan_x;
        let gy = oy + group.bounds[1] * zoom + pan_y;
        let gw = group.bounds[2] * zoom;
        let gh = group.bounds[3] * zoom;
        if gw < 2.0 || gh < 2.0 {
            continue;
        }
        let color = group.color.unwrap_or(0x3f789e);
        window.paint_quad(gpui_kit::quad(
            Bounds::new(point(px(gx), px(gy)), gpui_kit::size(px(gw), px(gh))),
            gpui_kit::Corners::all(px(6.0)),
            rgb(color).opacity(0.12),
            gpui_kit::Edges::all(px(1.0)),
            rgb(color).opacity(0.45),
            gpui_kit::BorderStyle::Solid,
        ));
    }

    for link in links {
        let Some(&(orig_pos, orig_size, _, orig_outputs)) = node_rects.get(&link.origin_id) else {
            continue;
        };
        let Some(&(targ_pos, targ_size, targ_inputs, _)) = node_rects.get(&link.target_id) else {
            continue;
        };

        let start = slot_anchor(
            ox, oy, pan_x, pan_y, zoom, orig_pos, orig_size, link.origin_slot, orig_outputs.max(1), true,
        );
        let end = slot_anchor(
            ox, oy, pan_x, pan_y, zoom, targ_pos, targ_size, link.target_slot, targ_inputs.max(1), false,
        );

        let is_highlighted =
            selected_id == Some(link.origin_id) || selected_id == Some(link.target_id);
        let stroke_w = if is_highlighted {
            (2.6 * zoom.sqrt()).clamp(2.0, 3.5)
        } else {
            (1.6 * zoom.sqrt()).clamp(1.1, 2.4)
        };

        let dx = (f32::from(end.x) - f32::from(start.x)).abs();
        let ctrl_offset = (dx * 0.45).clamp(24.0 * zoom.max(0.4), 180.0 * zoom.max(0.4));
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

pub(crate) fn prompt_role_color(role: ComfyPromptRole) -> u32 {
    match role {
        ComfyPromptRole::Positive => 0x4ade80,
        ComfyPromptRole::Negative => 0xf87171,
        ComfyPromptRole::Text => 0x60a5fa,
    }
}

pub(crate) fn node_accent_color(node: &ComfyNode) -> u32 {
    if let Some(role) = node.prompt_role {
        return prompt_role_color(role);
    }
    let t = node.node_type.to_ascii_lowercase();
    if t.contains("sampler") || t.contains("scheduler") || t.contains("guider") || t.contains("noise") {
        0xa78bfa
    } else if t.contains("loader") || t.contains("lora") || t.contains("checkpoint") {
        0x38bdf8
    } else if t.contains("save") || t.contains("preview") {
        0x2dd4bf
    } else if t.contains("vae") {
        0xfb7185
    } else if t.contains("latent") {
        0xe879f9
    } else {
        0x64748b
    }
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

fn node_body_preview(node: &ComfyNode) -> Option<String> {
    if let Some(p) = node
        .params
        .iter()
        .find(|p| p.is_multiline || p.name.eq_ignore_ascii_case("text"))
    {
        return Some(truncate_single_line(&p.value, 90));
    }
    Some(truncate_single_line(&node.params.first()?.value, 48))
}

pub(crate) fn truncate_single_line(s: &str, max_chars: usize) -> String {
    let collapsed: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}
