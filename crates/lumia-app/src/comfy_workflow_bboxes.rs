use std::time::Duration;

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{
    div, px, rgb, AnyElement, ClipboardItem, ColorExt as _, Context, ElementId, FontWeight,
    InteractiveElement, IntoElement, MouseButton, ParentElement, StatefulInteractiveElement,
    Styled,
};
use lumia_core::ComfyBoundingBox;

use crate::app::LumiaApp;
use crate::palette::Palette;

const FALLBACK_BBOX_COLORS: &[u32] = &[
    0xf87171, // coral red
    0x22d3ee, // cyan
    0xfbbf24, // amber
    0xa78bfa, // violet
    0x4ade80, // emerald
    0xf472b6, // pink
    0x60a5fa, // sky blue
    0xfb923c, // orange
];

impl LumiaApp {
    pub(crate) fn copy_comfy_text(
        &mut self,
        tag: impl Into<String>,
        text: String,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.comfy.copied_generation = self.comfy.copied_generation.wrapping_add(1);
        let generation = self.comfy.copied_generation;
        self.comfy.copied_tag = Some(tag.into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1400))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.comfy.copied_generation == generation {
                    this.comfy.copied_tag = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn render_comfy_copy_button(
        &self,
        id: impl Into<ElementId>,
        tag: impl Into<String>,
        label: &'static str,
        text: String,
        palette: Palette,
    ) -> AnyElement {
        let tag = tag.into();
        let copied = self.comfy.copied_tag.as_deref() == Some(tag.as_str());
        let handle = self.self_handle.clone();
        div()
            .id(id)
            .flex_none()
            .px_2()
            .py(px(2.0))
            .rounded_sm()
            .bg(if copied {
                rgb(0x4ade80).opacity(0.22)
            } else {
                rgb(0xffffff).opacity(0.08)
            })
            .text_color(if copied {
                rgb(0x4ade80)
            } else {
                rgb(palette.text)
            })
            .hover(move |s| {
                s.bg(if copied {
                    rgb(0x4ade80).opacity(0.28)
                } else {
                    rgb(0xffffff).opacity(0.18)
                })
            })
            .text_xs()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                let tag_clone = tag.clone();
                let text_clone = text.clone();
                let _ = handle.update(cx, |this, cx| {
                    this.copy_comfy_text(tag_clone, text_clone, cx);
                });
            })
            .child(if copied { "Copied ✓" } else { label })
            .into_any_element()
    }

    pub(crate) fn comfy_bbox_count(&self) -> usize {
        self.comfy
            .workflow
            .as_ref()
            .and_then(|wf| wf.bbox_source(self.comfy.selected_bbox_source))
            .map_or(0, |src| src.boxes.len())
    }

    pub(crate) fn select_comfy_bbox_source(&mut self, node_id: i64, cx: &mut Context<Self>) {
        self.comfy.selected_bbox_source = Some(node_id);
        self.comfy.show_bboxes = true;
        cx.notify();
    }

    pub(crate) fn render_node_bbox_toggle_button(
        &self,
        node_id: i64,
        count: usize,
        palette: Palette,
    ) -> AnyElement {
        let is_active = self.comfy.show_bboxes
            && self
                .comfy
                .workflow
                .as_ref()
                .and_then(|wf| wf.bbox_source(self.comfy.selected_bbox_source))
                .is_some_and(|s| s.node_id == node_id);
        let handle = self.self_handle.clone();
        div()
            .id("comfy-inspector-render-bboxes")
            .flex_none()
            .px_2()
            .py(px(2.0))
            .rounded_sm()
            .bg(if is_active {
                rgb(palette.accent)
            } else {
                rgb(0xffffff).opacity(0.08)
            })
            .text_color(if is_active {
                rgb(palette.accent_text)
            } else {
                rgb(palette.text)
            })
            .hover(move |s| {
                s.bg(if is_active {
                    rgb(palette.accent_hover)
                } else {
                    rgb(0xffffff).opacity(0.18)
                })
            })
            .text_xs()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                let _ = handle.update(cx, |this, cx| {
                    if is_active {
                        this.comfy.show_bboxes = false;
                        cx.notify();
                    } else {
                        this.select_comfy_bbox_source(node_id, cx);
                    }
                });
            })
            .child(if is_active {
                format!("Showing {count} boxes")
            } else {
                format!("Show {count} boxes")
            })
            .into_any_element()
    }

    pub(crate) fn render_comfy_bbox_source_bar(
        &self,
        workflow: &lumia_core::ComfyWorkflow,
        palette: Palette,
    ) -> Option<AnyElement> {
        if !self.comfy.show_bboxes || workflow.bbox_sources.is_empty() {
            return None;
        }
        let active_id = workflow
            .bbox_source(self.comfy.selected_bbox_source)
            .map(|s| s.node_id);
        let handle = self.self_handle.clone();

        Some(
            div()
                .id("comfy-bbox-source-bar")
                .flex_none()
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(rgb(palette.border))
                .bg(gpui_kit::black().opacity(0.24))
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(palette.muted_text))
                        .child("BBox source:"),
                )
                .children(workflow.bbox_sources.iter().enumerate().map(|(idx, src)| {
                    let selected = active_id == Some(src.node_id);
                    let node_id = src.node_id;
                    let handle_i = handle.clone();
                    let short_title =
                        crate::comfy_workflow_graph::truncate_single_line(&src.title, 22);
                    div()
                        .id(("comfy-bbox-source-pill", idx))
                        .px_2()
                        .py(px(2.0))
                        .rounded_sm()
                        .text_xs()
                        .cursor_pointer()
                        .bg(if selected {
                            rgb(palette.accent)
                        } else {
                            rgb(0xffffff).opacity(0.07)
                        })
                        .text_color(if selected {
                            rgb(palette.accent_text)
                        } else {
                            rgb(palette.text)
                        })
                        .hover(move |s| {
                            s.bg(if selected {
                                rgb(palette.accent_hover)
                            } else {
                                rgb(0xffffff).opacity(0.16)
                            })
                        })
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = handle_i.update(cx, |this, cx| {
                                this.select_comfy_bbox_source(node_id, cx);
                                this.comfy.selected_node_id = Some(node_id);
                                cx.notify();
                            });
                        })
                        .child(format!("#{node_id} {short_title} ({})", src.boxes.len()))
                }))
                .into_any_element(),
        )
    }

    pub(crate) fn toggle_comfy_bboxes(&mut self, cx: &mut Context<Self>) {
        if self.is_viewer_blocked() || self.comparison_active() {
            return;
        }
        if self.comfy_bbox_count() > 0 || self.comfy.show_bboxes {
            self.comfy.show_bboxes = !self.comfy.show_bboxes;
            cx.notify();
        }
    }

    pub(crate) fn render_status_comfy_bboxes_button(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = self.comfy_bbox_count();
        let active = self.comfy.show_bboxes;
        div()
            .id("status-comfy-bboxes")
            .h(px(22.0))
            .px_2()
            .rounded_sm()
            .flex()
            .items_center()
            .gap_1()
            .text_xs()
            .cursor_pointer()
            .bg(if active {
                rgb(palette.accent)
            } else {
                rgb(palette.status_hover)
            })
            .text_color(if active {
                rgb(palette.accent_text)
            } else {
                rgb(palette.text)
            })
            .hover(move |style| {
                style.bg(if active {
                    rgb(palette.accent_hover)
                } else {
                    rgb(palette.accent)
                })
            })
            .tooltip(|window, cx| {
                Tooltip::new("Toggle ComfyUI Bounding Boxes (B)").build(window, cx)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_comfy_bboxes(cx);
                }),
            )
            .child(format!("Boxes ({count})"))
            .into_any_element()
    }

    pub(crate) fn render_comfy_bboxes_overlay(
        &self,
        display_size: Option<(f32, f32)>,
    ) -> Option<AnyElement> {
        if !self.comfy.show_bboxes || self.loads.is_transitioning() {
            return None;
        }
        let workflow = self.comfy.workflow.as_ref()?;
        let source = workflow.bbox_source(self.comfy.selected_bbox_source)?;
        if source.boxes.is_empty() {
            return None;
        }
        let (display_w, display_h) = display_size?;
        let turns = self.viewer.rotation_quarter_turns() % 4;

        let boxes: Vec<AnyElement> = source
            .boxes
            .iter()
            .enumerate()
            .map(|(idx, bbox)| render_single_bbox(idx, bbox, display_w, display_h, turns))
            .collect();

        Some(
            div()
                .id("comfy-bboxes-overlay")
                .absolute()
                .inset_0()
                .overflow_hidden()
                .children(boxes)
                .into_any_element(),
        )
    }
}

fn render_single_bbox(
    idx: usize,
    bbox: &ComfyBoundingBox,
    display_w: f32,
    display_h: f32,
    quarter_turns: u8,
) -> AnyElement {
    let (nx, ny, nw, nh) = rotate_normalized_rect(bbox.x, bbox.y, bbox.w, bbox.h, quarter_turns);
    let left = nx * display_w;
    let top = ny * display_h;
    let width = (nw * display_w).max(6.0);
    let height = (nh * display_h).max(6.0);

    let color = bbox
        .color
        .or_else(|| bbox.palette.first().copied())
        .unwrap_or_else(|| FALLBACK_BBOX_COLORS[idx % FALLBACK_BBOX_COLORS.len()]);

    let mut card = div()
        .id(("comfy-bbox", idx))
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(width))
        .h(px(height))
        .border_2()
        .border_color(rgb(color).opacity(0.95))
        .bg(rgb(color).opacity(0.10))
        .rounded(px(3.0));

    if !bbox.active {
        card = card.border_dashed();
    }

    if (!bbox.label.is_empty() || !bbox.palette.is_empty()) && width >= 36.0 && height >= 20.0 {
        let short_label = crate::comfy_workflow_graph::truncate_single_line(&bbox.label, 42);
        let swatches: Vec<AnyElement> = bbox
            .palette
            .iter()
            .enumerate()
            .map(|(sidx, &swatch)| {
                div()
                    .id(format!("comfy-bbox-swatch-{idx}-{sidx}"))
                    .flex_none()
                    .w(px(10.0))
                    .h(px(10.0))
                    .rounded(px(2.0))
                    .border_1()
                    .border_color(rgb(0xffffff).opacity(0.75))
                    .bg(rgb(swatch))
                    .into_any_element()
            })
            .collect();
        card = card.child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .max_w_full()
                .px_1p5()
                .py(px(1.5))
                .rounded_br(px(4.0))
                .bg(gpui_kit::black().opacity(0.78))
                .border_r_1()
                .border_b_1()
                .border_color(rgb(color).opacity(0.88))
                .overflow_hidden()
                .flex()
                .items_center()
                .gap_1()
                .children(swatches)
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xf8fafc))
                        .child(short_label),
                ),
        );
    }

    card.into_any_element()
}

fn rotate_normalized_rect(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    quarter_turns: u8,
) -> (f32, f32, f32, f32) {
    match quarter_turns % 4 {
        1 => (1.0 - (y + h), x, h, w),
        2 => (1.0 - (x + w), 1.0 - (y + h), w, h),
        3 => (y, 1.0 - (x + w), h, w),
        _ => (x, y, w, h),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotate_normalized_rect_stays_within_unit_bounds() {
        let (x, y, w, h) = (0.1, 0.2, 0.35, 0.45);
        for turns in 0..4 {
            let (rx, ry, rw, rh) = rotate_normalized_rect(x, y, w, h, turns);
            assert!((0.0..=1.0).contains(&rx), "turn {turns}: rx={rx}");
            assert!((0.0..=1.0).contains(&ry), "turn {turns}: ry={ry}");
            assert!(rw >= 0.0 && rx + rw <= 1.0 + 1e-6, "turn {turns}");
            assert!(rh >= 0.0 && ry + rh <= 1.0 + 1e-6, "turn {turns}");
        }
        let mut rect = (x, y, w, h);
        for _ in 0..4 {
            rect = rotate_normalized_rect(rect.0, rect.1, rect.2, rect.3, 1);
        }
        assert!((rect.0 - x).abs() < 1e-5);
        assert!((rect.1 - y).abs() < 1e-5);
        assert!((rect.2 - w).abs() < 1e-5);
        assert!((rect.3 - h).abs() < 1e-5);
    }
}
