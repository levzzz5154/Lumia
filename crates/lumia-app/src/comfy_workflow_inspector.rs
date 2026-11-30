use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::text::TextView;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    div, px, rgb, AnyElement, ColorExt as _, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Styled,
};
use lumia_core::{ComfyNode, ComfyNodeMode, ComfyWorkflow};

use crate::app::LumiaApp;
use crate::comfy_workflow_graph::node_accent_color;
use crate::palette::Palette;

impl LumiaApp {
    pub(crate) fn render_comfy_node_inspector(
        &self,
        workflow: &ComfyWorkflow,
        palette: Palette,
    ) -> AnyElement {
        let inspector_h = self.comfy.inspector_height;
        let Some(node) = self
            .comfy
            .selected_node_id
            .and_then(|id| workflow.node_by_id(id))
        else {
            return div()
                .h(px(inspector_h))
                .flex_none()
                .p_4()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgb(palette.muted_text))
                .child("Click any node on the graph to inspect its prompt and parameters.")
                .into_any_element();
        };

        let accent = node_accent_color(node);
        let all_node_text = format_node_copy_text(node);

        div()
            .id("comfy-node-inspector")
            .h(px(inspector_h))
            .flex_none()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(palette.panel_bg))
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(palette.border))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .w(px(8.0))
                                    .h(px(8.0))
                                    .rounded_full()
                                    .flex_none()
                                    .bg(rgb(accent)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(node.display_title().to_string()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(rgb(palette.muted_text))
                                    .child(format!("#{}", node.id)),
                            )
                            .when(node.mode != ComfyNodeMode::Active, |row| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .px_1p5()
                                        .py(px(1.0))
                                        .rounded_sm()
                                        .bg(rgb(0x9b6bd6).opacity(0.25))
                                        .text_xs()
                                        .text_color(rgb(0xd4b5ff))
                                        .child(node.mode.label()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .children(workflow.bbox_source_by_node(node.id).map(|src| {
                                self.render_node_bbox_toggle_button(
                                    node.id,
                                    src.boxes.len(),
                                    palette,
                                )
                            }))
                            .child(self.render_comfy_copy_button(
                                "comfy-inspector-copy-all",
                                "node",
                                "Copy Node",
                                all_node_text,
                                palette,
                            )),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .px_3()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when(node.title.is_some(), |list| {
                        list.child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted_text))
                                .child(format!("Type: {}", node.node_type)),
                        )
                    })
                    .when(node.params.is_empty(), |list| {
                        list.child(
                            div()
                                .text_xs()
                                .text_color(rgb(palette.muted_text))
                                .child("No scalar parameters on this node."),
                        )
                    })
                    .children(node.params.iter().enumerate().map(|(idx, param)| {
                        let copy_val = param.value.clone();
                        div()
                            .p_2()
                            .rounded_sm()
                            .bg(gpui_kit::black().opacity(0.22))
                            .border_1()
                            .border_color(gpui_kit::white().opacity(0.06))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(palette.muted_text))
                                            .child(param.name.clone()),
                                    )
                                    .child(self.render_comfy_copy_button(
                                        ("comfy-param-copy", idx),
                                        format!("param-{}-{idx}", node.id),
                                        "Copy",
                                        copy_val,
                                        palette,
                                    )),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(rgb(palette.text))
                                    .child(
                                        TextView::html(
                                            format!("comfy-param-text-{}-{idx}", node.id),
                                            escape_html_plain(&param.value),
                                        )
                                        .w_full()
                                        .min_w_0()
                                        .selectable(true),
                                    ),
                            )
                    })),
            )
            .into_any_element()
    }
}

fn format_node_copy_text(node: &ComfyNode) -> String {
    let mut out = format!(
        "{} (#{}, {})",
        node.display_title(),
        node.id,
        node.node_type
    );
    if node.mode != ComfyNodeMode::Active {
        out.push_str(&format!(" [{}]", node.mode.label()));
    }
    for param in &node.params {
        out.push_str(&format!("\n{}: {}", param.name, param.value));
    }
    out
}

fn escape_html_plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    out.push_str("<p>");
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\n' => out.push_str("<br/>"),
            _ => out.push(ch),
        }
    }
    out.push_str("</p>");
    out
}
