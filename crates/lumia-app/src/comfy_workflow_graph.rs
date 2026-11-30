use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    canvas, div, px, rgb, AnyElement, ColorExt as _, Context, FontWeight, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, ScrollDelta,
    ScrollWheelEvent, Styled,
};
use lumia_core::{ComfyNode, ComfyNodeMode, ComfyPromptRole, ComfyWorkflow};

use crate::app::LumiaApp;
use crate::palette::Palette;

#[path = "comfy_workflow_graph_paint.rs"]
mod paint;

use paint::{paint_graph_background_and_links, rect_intersects_viewport, GRAPH_CULL_MARGIN};

impl LumiaApp {
    pub(crate) fn render_comfy_graph_canvas(
        &self,
        workflow: &Arc<ComfyWorkflow>,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pan_x = self.comfy.pan_x;
        let pan_y = self.comfy.pan_y;
        let zoom = self.comfy.zoom;
        let selected_id = self.comfy.selected_node_id;
        let self_handle = self.self_handle.clone();
        let workflow_for_paint = Arc::clone(workflow);
        let node_rects_for_paint = Arc::clone(&self.comfy.node_rects);
        let view_size = self
            .comfy
            .canvas_bounds
            .map(|b| (f32::from(b.size.width), f32::from(b.size.height)));

        let background_canvas = canvas(
            move |bounds, _window, cx| {
                let _ = self_handle.update(cx, |this, cx| {
                    this.comfy.canvas_bounds = Some(bounds);
                    if this.comfy.needs_fit {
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
                    &workflow_for_paint,
                    &node_rects_for_paint,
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
            .filter_map(|(idx, group)| {
                let gx = group.bounds[0] * zoom + pan_x;
                let gy = group.bounds[1] * zoom + pan_y;
                let gw = group.bounds[2] * zoom;
                let gh = group.bounds[3] * zoom;
                if let Some((view_w, view_h)) = view_size {
                    if !rect_intersects_viewport(gx, gy, gw, gh, view_w, view_h, GRAPH_CULL_MARGIN)
                    {
                        return None;
                    }
                }
                let color = group.color.unwrap_or(0x6b8cae);
                Some(
                    div()
                        .id(("comfy-group-label", idx))
                        .absolute()
                        .left(px(gx + 6.0))
                        .top(px(gy + 4.0))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(color))
                        .child(group.title.clone())
                        .into_any_element(),
                )
            })
            .collect();

        let node_cards: Vec<AnyElement> = workflow
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(idx, node)| {
                let [raw_w, raw_h] = node.effective_size();
                let x = node.pos[0] * zoom + pan_x;
                let y = node.pos[1] * zoom + pan_y;
                let w = (raw_w * zoom).max(26.0);
                let h = (raw_h * zoom).max(16.0);
                if let Some((view_w, view_h)) = view_size {
                    if !rect_intersects_viewport(x, y, w, h, view_w, view_h, GRAPH_CULL_MARGIN) {
                        return None;
                    }
                }
                Some(self.render_comfy_node_card(
                    idx,
                    node,
                    (x, y, w, h),
                    zoom,
                    selected_id == Some(node.id),
                    cx,
                ))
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
        idx: usize,
        node: &ComfyNode,
        (x, y, w, h): (f32, f32, f32, f32),
        zoom: f32,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
            .id(("comfy-node", idx))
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
    if t.contains("sampler")
        || t.contains("scheduler")
        || t.contains("guider")
        || t.contains("noise")
    {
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
