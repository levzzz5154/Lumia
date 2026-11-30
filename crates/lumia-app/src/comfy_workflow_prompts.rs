use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::{
    div, px, rgb, AnyElement, ColorExt as _, Context, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Styled,
};
use lumia_core::{ComfyNodeMode, ComfyWorkflow};

use crate::app::LumiaApp;
use crate::comfy_workflow_graph::{prompt_role_color, truncate_single_line};
use crate::palette::Palette;

impl LumiaApp {
    pub(crate) fn render_comfy_prompts_strip(
        &self,
        workflow: &ComfyWorkflow,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected_id = self.comfy.selected_node_id;

        div()
            .flex_none()
            .h(px(self.comfy.prompts_height))
            .w_full()
            .overflow_hidden()
            .bg(gpui_kit::black().opacity(0.18))
            .child(
                div()
                    .size_full()
                    .overflow_y_scrollbar()
                    .px_3()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .children(workflow.prompts.iter().enumerate().map(|(idx, entry)| {
                        let role_color = prompt_role_color(entry.role);
                        let is_selected = selected_id == Some(entry.node_id);
                        let node_id = entry.node_id;
                        let text_for_copy = entry.text.clone();
                        let preview = truncate_single_line(&entry.text, 110);
                        let dimmed = entry.mode != ComfyNodeMode::Active;

                        div()
                            .id(("comfy-prompt-row", idx))
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .border_1()
                            .border_color(if is_selected {
                                rgb(role_color)
                            } else {
                                rgb(0xffffff).opacity(0.08)
                            })
                            .bg(if is_selected {
                                rgb(role_color).opacity(0.14)
                            } else {
                                rgb(0xffffff).opacity(0.03)
                            })
                            .cursor_pointer()
                            .hover(|s| s.bg(gpui_kit::white().opacity(0.08)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.comfy.focus_node(node_id);
                                    cx.notify();
                                }),
                            )
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_none()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(rgb(role_color).opacity(if dimmed { 0.14 } else { 0.28 }))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(role_color))
                                    .child(entry.role.label()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_xs()
                                    .text_color(if dimmed {
                                        rgb(palette.muted_text)
                                    } else {
                                        rgb(palette.text)
                                    })
                                    .child(preview),
                            )
                            .child(self.render_comfy_copy_button(
                                ("comfy-prompt-copy", idx),
                                format!("prompt-{idx}"),
                                "Copy",
                                text_for_copy,
                                palette,
                            ))
                    })),
            )
            .into_any_element()
    }
}
