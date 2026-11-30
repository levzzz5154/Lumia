use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    div, px, rgb, AnyElement, ColorExt as _, Context, FontWeight, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, StatefulInteractiveElement, Styled,
};
use lumia_core::{ComfyNodeMode, ComfyWorkflow};

use crate::app::LumiaApp;
use crate::comfy_workflow::{ComfyResizeDrag, COMFY_PANEL_WIDE_WIDTH, COMFY_PANEL_WIDTH};
use crate::comfy_workflow_graph::{prompt_role_color, truncate_single_line};
use crate::palette::Palette;
use crate::STATUS_BAR_HEIGHT;

impl LumiaApp {
    pub(crate) fn render_comfy_workflow_panel(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.comfy.panel_open || self.comparison_active() {
            return None;
        }

        let panel_width = self.comfy.panel_width;
        let active_drag = self.comfy.resize_drag;
        let resize_handle = div()
            .id("comfy-panel-resize-handle")
            .w(px(6.0))
            .h_full()
            .flex_none()
            .cursor_col_resize()
            .bg(if active_drag == Some(ComfyResizeDrag::PanelWidth) {
                rgb(palette.accent).opacity(0.65)
            } else {
                rgb(palette.border).opacity(0.55)
            })
            .hover(move |s| s.bg(rgb(palette.accent).opacity(0.65)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.comfy.resize_drag = Some(ComfyResizeDrag::PanelWidth);
                    this.comfy.resize_start_pos = f32::from(event.position.x);
                    this.comfy.resize_start_size = this.comfy.panel_width;
                    cx.notify();
                }),
            );

        let top_divider = div()
            .id("comfy-graph-top-resize")
            .h(px(6.0))
            .w_full()
            .flex_none()
            .cursor_row_resize()
            .bg(if active_drag == Some(ComfyResizeDrag::PromptsHeight) {
                rgb(palette.accent).opacity(0.65)
            } else {
                rgb(palette.border).opacity(0.55)
            })
            .hover(move |s| s.bg(rgb(palette.accent).opacity(0.65)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.comfy.resize_drag = Some(ComfyResizeDrag::PromptsHeight);
                    this.comfy.resize_start_pos = f32::from(event.position.y);
                    this.comfy.resize_start_size = this.comfy.prompts_height;
                    cx.notify();
                }),
            );

        let bottom_divider = div()
            .id("comfy-graph-bottom-resize")
            .h(px(6.0))
            .w_full()
            .flex_none()
            .cursor_row_resize()
            .bg(if active_drag == Some(ComfyResizeDrag::InspectorHeight) {
                rgb(palette.accent).opacity(0.65)
            } else {
                rgb(palette.border).opacity(0.55)
            })
            .hover(move |s| s.bg(rgb(palette.accent).opacity(0.65)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.comfy.resize_drag = Some(ComfyResizeDrag::InspectorHeight);
                    this.comfy.resize_start_pos = f32::from(event.position.y);
                    this.comfy.resize_start_size = this.comfy.inspector_height;
                    cx.notify();
                }),
            );

        let header = self.render_comfy_header(palette);
        let body: AnyElement = if let Some(workflow) = self.comfy.workflow.as_ref() {
            let show_prompts = self.comfy.show_prompts_strip && !workflow.prompts.is_empty();
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .overflow_hidden()
                .children(self.render_comfy_bbox_source_bar(workflow, palette))
                .children(show_prompts.then(|| self.render_comfy_prompts_strip(workflow, palette, cx)))
                .children(show_prompts.then_some(top_divider))
                .child(self.render_comfy_graph_canvas(workflow, palette, cx))
                .child(bottom_divider)
                .child(self.render_comfy_node_inspector(workflow, palette))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .text_sm()
                .text_color(rgb(palette.muted_text))
                .child("No ComfyUI workflow metadata found in this image.")
                .into_any_element()
        };

        Some(
            div()
                .id("comfy-workflow-panel")
                .w(px(panel_width))
                .h_full()
                .when(
                    !self.ui.status_bar_locked && self.status_bar_visible(),
                    |panel| panel.pb(px(STATUS_BAR_HEIGHT)),
                )
                .flex_none()
                .flex()
                .flex_row()
                .bg(rgb(palette.panel_bg))
                .text_color(rgb(palette.text))
                .child(resize_handle)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(header)
                        .child(body),
                )
                .into_any_element(),
        )
    }

    fn render_comfy_header(&self, palette: Palette) -> AnyElement {
        let node_count = self.comfy.workflow.as_ref().map_or(0, |wf| wf.nodes.len());
        let prompt_count = self.comfy.workflow.as_ref().map_or(0, |wf| wf.prompts.len());
        let bbox_count = self.comfy_bbox_count();
        let has_json = self
            .comfy
            .workflow
            .as_ref()
            .is_some_and(|wf| wf.raw_workflow_json.is_some() || wf.raw_prompt_json.is_some());
        let wide = self.comfy.panel_width >= (COMFY_PANEL_WIDTH + COMFY_PANEL_WIDE_WIDTH) * 0.5;
        let show_prompts = self.comfy.show_prompts_strip;
        let show_bboxes = self.comfy.show_bboxes;

        let h_prompts = self.self_handle.clone();
        let h_bboxes = self.self_handle.clone();
        let h_fit = self.self_handle.clone();
        let h_copy = self.self_handle.clone();
        let h_wide = self.self_handle.clone();
        let h_close = self.self_handle.clone();

        div()
            .h(px(46.0))
            .flex_none()
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .border_b_1()
            .border_color(rgb(palette.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("ComfyUI"))
                    .when(node_count > 0, |row| {
                        row.child(
                            div()
                                .px_1p5()
                                .py(px(1.0))
                                .rounded_sm()
                                .bg(gpui_kit::white().opacity(0.08))
                                .text_xs()
                                .text_color(rgb(palette.muted_text))
                                .child(format!("{node_count} nodes")),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(prompt_count > 0, |bar| {
                        bar.child(
                            div()
                                .id("comfy-toggle-prompts")
                                .px_2()
                                .h(px(24.0))
                                .rounded_sm()
                                .flex()
                                .items_center()
                                .text_xs()
                                .cursor_pointer()
                                .bg(gpui_kit::white().opacity(if show_prompts { 0.14 } else { 0.04 }))
                                .hover(|s| s.bg(gpui_kit::white().opacity(0.18)))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    cx.stop_propagation();
                                    let _ = h_prompts.update(cx, |this, cx| {
                                        this.comfy.show_prompts_strip = !this.comfy.show_prompts_strip;
                                        cx.notify();
                                    });
                                })
                                .child(format!("Prompts ({prompt_count})")),
                        )
                    })
                    .when(bbox_count > 0, |bar| {
                        bar.child(
                            div()
                                .id("comfy-toggle-bboxes")
                                .px_2()
                                .h(px(24.0))
                                .rounded_sm()
                                .flex()
                                .items_center()
                                .text_xs()
                                .cursor_pointer()
                                .bg(if show_bboxes {
                                    rgb(palette.accent)
                                } else {
                                    rgb(0xffffff).opacity(0.06)
                                })
                                .text_color(if show_bboxes {
                                    rgb(palette.accent_text)
                                } else {
                                    rgb(palette.text)
                                })
                                .hover(move |s| {
                                    s.bg(if show_bboxes {
                                        rgb(palette.accent_hover)
                                    } else {
                                        rgb(0xffffff).opacity(0.16)
                                    })
                                })
                                .tooltip(|w, cx| {
                                    Tooltip::new("Toggle bounding boxes overlay (B)").build(w, cx)
                                })
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    cx.stop_propagation();
                                    let _ = h_bboxes.update(cx, |this, cx| {
                                        this.toggle_comfy_bboxes(cx);
                                    });
                                })
                                .child(format!("Boxes ({bbox_count})")),
                        )
                    })
                    .when(node_count > 0, |bar| {
                        bar.child(
                            div()
                                .id("comfy-fit-graph")
                                .px_2()
                                .h(px(24.0))
                                .rounded_sm()
                                .flex()
                                .items_center()
                                .text_xs()
                                .cursor_pointer()
                                .bg(gpui_kit::white().opacity(0.06))
                                .hover(|s| s.bg(gpui_kit::white().opacity(0.16)))
                                .tooltip(|w, cx| Tooltip::new("Fit workflow to view").build(w, cx))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    cx.stop_propagation();
                                    let _ = h_fit.update(cx, |this, cx| {
                                        if let Some(bounds) = this.comfy.canvas_bounds {
                                            this.comfy.fit_to_viewport(
                                                f32::from(bounds.size.width),
                                                f32::from(bounds.size.height),
                                            );
                                        } else {
                                            this.comfy.needs_fit = true;
                                        }
                                        cx.notify();
                                    });
                                })
                                .child("Fit"),
                        )
                    })
                    .when(has_json, |bar| {
                        let copied_json = self.comfy.copied_tag.as_deref() == Some("json");
                        bar.child(
                            div()
                                .id("comfy-copy-json")
                                .px_2()
                                .h(px(24.0))
                                .rounded_sm()
                                .flex()
                                .items_center()
                                .text_xs()
                                .cursor_pointer()
                                .bg(if copied_json {
                                    rgb(0x4ade80).opacity(0.22)
                                } else {
                                    rgb(0xffffff).opacity(0.06)
                                })
                                .text_color(if copied_json {
                                    rgb(0x4ade80)
                                } else {
                                    rgb(palette.text)
                                })
                                .hover(move |s| {
                                    s.bg(if copied_json {
                                        rgb(0x4ade80).opacity(0.28)
                                    } else {
                                        rgb(0xffffff).opacity(0.16)
                                    })
                                })
                                .tooltip(|w, cx| {
                                    Tooltip::new("Copy raw ComfyUI workflow JSON").build(w, cx)
                                })
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    cx.stop_propagation();
                                    let _ = h_copy.update(cx, |this, cx| {
                                        if let Some(json) = this.comfy.workflow.as_ref().and_then(|wf| {
                                            wf.raw_workflow_json
                                                .clone()
                                                .or_else(|| wf.raw_prompt_json.clone())
                                        }) {
                                            this.copy_comfy_text("json", json, cx);
                                        }
                                    });
                                })
                                .child(if copied_json { "Copied ✓" } else { "Copy JSON" }),
                        )
                    })
                    .child(
                        div()
                            .id("comfy-toggle-wide")
                            .w(px(26.0))
                            .h(px(24.0))
                            .rounded_sm()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(gpui_kit::white().opacity(0.14)))
                            .tooltip(move |w, cx| {
                                Tooltip::new(if wide { "Compact panel width" } else { "Expand panel width" })
                                    .build(w, cx)
                            })
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                cx.stop_propagation();
                                let _ = h_wide.update(cx, |this, cx| {
                                    this.comfy.panel_width = if wide {
                                        COMFY_PANEL_WIDTH
                                    } else {
                                        COMFY_PANEL_WIDE_WIDTH
                                    };
                                    this.comfy.needs_fit = true;
                                    cx.notify();
                                });
                            })
                            .child(
                                Icon::new(if wide { IconName::Minimize } else { IconName::Maximize })
                                    .size(px(13.0))
                                    .text_color(rgb(palette.text)),
                            ),
                    )
                    .child(Button::new("comfy-panel-close").ghost().icon(IconName::Close).on_click(
                        move |_, _, cx| {
                            let _ = h_close.update(cx, |this, cx| {
                                this.comfy.panel_open = false;
                                this.comfy.is_panning = false;
                                cx.notify();
                            });
                        },
                    )),
            )
            .into_any_element()
    }

    fn render_comfy_prompts_strip(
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
