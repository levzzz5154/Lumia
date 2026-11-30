use std::path::{Path, PathBuf};

use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::text::TextView;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    div, px, rgb, AnyElement, Bounds, ColorExt as _, Context, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Pixels, Point, StatefulInteractiveElement, Styled,
};
use lumia_core::{read_comfy_workflow_from_path, ComfyNode, ComfyNodeMode, ComfyWorkflow};

use crate::app::LumiaApp;
use crate::comfy_workflow_graph::node_accent_color;
use crate::palette::Palette;

pub(crate) const COMFY_PANEL_MIN_WIDTH: f32 = 320.0;
pub(crate) const COMFY_PANEL_WIDTH: f32 = 540.0;
pub(crate) const COMFY_PANEL_WIDE_WIDTH: f32 = 820.0;
pub(crate) const COMFY_PROMPTS_MIN_HEIGHT: f32 = 60.0;
pub(crate) const COMFY_PROMPTS_DEFAULT_HEIGHT: f32 = 136.0;
pub(crate) const COMFY_INSPECTOR_MIN_HEIGHT: f32 = 100.0;
pub(crate) const COMFY_INSPECTOR_DEFAULT_HEIGHT: f32 = 240.0;
const MIN_GRAPH_ZOOM: f32 = 0.08;
const MAX_GRAPH_ZOOM: f32 = 2.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComfyResizeDrag {
    PanelWidth,
    PromptsHeight,
    InspectorHeight,
}

pub(crate) struct ComfyWorkflowState {
    pub(crate) workflow: Option<ComfyWorkflow>,
    pub(crate) source_path: Option<PathBuf>,
    pub(crate) panel_open: bool,
    pub(crate) panel_width: f32,
    pub(crate) prompts_height: f32,
    pub(crate) inspector_height: f32,
    pub(crate) resize_drag: Option<ComfyResizeDrag>,
    pub(crate) resize_start_pos: f32,
    pub(crate) resize_start_size: f32,
    pub(crate) show_bboxes: bool,
    pub(crate) selected_bbox_source: Option<i64>,
    pub(crate) selected_node_id: Option<i64>,
    pub(crate) pan_x: f32,
    pub(crate) pan_y: f32,
    pub(crate) zoom: f32,
    pub(crate) needs_fit: bool,
    pub(crate) is_panning: bool,
    pub(crate) last_mouse_pos: Option<Point<Pixels>>,
    pub(crate) canvas_bounds: Option<Bounds<Pixels>>,
    pub(crate) show_prompts_strip: bool,
    pub(crate) copied_tag: Option<String>,
    pub(crate) copied_generation: u64,
}

impl Default for ComfyWorkflowState {
    fn default() -> Self {
        Self {
            workflow: None,
            source_path: None,
            panel_open: false,
            panel_width: COMFY_PANEL_WIDTH,
            prompts_height: COMFY_PROMPTS_DEFAULT_HEIGHT,
            inspector_height: COMFY_INSPECTOR_DEFAULT_HEIGHT,
            resize_drag: None,
            resize_start_pos: 0.0,
            resize_start_size: COMFY_PANEL_WIDTH,
            show_bboxes: false,
            selected_bbox_source: None,
            selected_node_id: None,
            pan_x: 24.0,
            pan_y: 24.0,
            zoom: 0.35,
            needs_fit: true,
            is_panning: false,
            last_mouse_pos: None,
            canvas_bounds: None,
            show_prompts_strip: true,
            copied_tag: None,
            copied_generation: 0,
        }
    }
}

impl ComfyWorkflowState {
    pub(crate) fn fit_to_viewport(&mut self, width: f32, height: f32) {
        let Some(workflow) = self.workflow.as_ref() else {
            return;
        };
        let Some([min_x, min_y, graph_w, graph_h]) = workflow.bounds() else {
            return;
        };
        let pad = 28.0;
        let avail_w = (width - pad * 2.0).max(80.0);
        let avail_h = (height - pad * 2.0).max(80.0);
        let zoom = (avail_w / graph_w)
            .min(avail_h / graph_h)
            .clamp(MIN_GRAPH_ZOOM, 1.0);
        let scaled_w = graph_w * zoom;
        let scaled_h = graph_h * zoom;
        self.zoom = zoom;
        self.pan_x = (width - scaled_w) * 0.5 - min_x * zoom;
        self.pan_y = (height - scaled_h) * 0.5 - min_y * zoom;
        self.needs_fit = false;
    }

    pub(crate) fn focus_node(&mut self, node_id: i64) {
        self.selected_node_id = Some(node_id);
        let Some(bounds) = self.canvas_bounds else {
            return;
        };
        let Some(node) = self.workflow.as_ref().and_then(|wf| wf.node_by_id(node_id)) else {
            return;
        };
        let cw = f32::from(bounds.size.width);
        let ch = f32::from(bounds.size.height);
        let [nw, nh] = node.effective_size();
        let target_zoom = self.zoom.max(0.45).min(1.0);
        self.zoom = target_zoom;
        let center_x = node.pos[0] + nw * 0.5;
        let center_y = node.pos[1] + nh * 0.5;
        self.pan_x = cw * 0.5 - center_x * target_zoom;
        self.pan_y = ch * 0.5 - center_y * target_zoom;
        self.needs_fit = false;
    }

    pub(crate) fn zoom_at_point(&mut self, zoom_in: bool, window_pos: Point<Pixels>) {
        let Some(bounds) = self.canvas_bounds else {
            return;
        };
        let local_x = f32::from(window_pos.x - bounds.origin.x);
        let local_y = f32::from(window_pos.y - bounds.origin.y);
        let old_zoom = self.zoom;
        let factor = if zoom_in { 1.15 } else { 1.0 / 1.15 };
        let new_zoom = (old_zoom * factor).clamp(MIN_GRAPH_ZOOM, MAX_GRAPH_ZOOM);
        let world_x = (local_x - self.pan_x) / old_zoom;
        let world_y = (local_y - self.pan_y) / old_zoom;
        self.zoom = new_zoom;
        self.pan_x = local_x - world_x * new_zoom;
        self.pan_y = local_y - world_y * new_zoom;
        self.needs_fit = false;
    }
}

impl LumiaApp {
    pub(crate) fn has_comfy_workflow(&self) -> bool {
        self.comfy.workflow.is_some()
    }

    pub(crate) fn toggle_comfy_workflow_panel(&mut self, cx: &mut Context<Self>) {
        if self.comparison_active() {
            return;
        }
        if self.comfy.panel_open {
            self.comfy.panel_open = false;
            self.comfy.is_panning = false;
            self.comfy.last_mouse_pos = None;
        } else if self.comfy.workflow.is_some() {
            self.comfy.panel_open = true;
            self.comfy.needs_fit = true;
            self.ui.context_menu_position = None;
        }
        cx.notify();
    }

    pub(crate) fn install_comfy_workflow(
        &mut self,
        generation: u64,
        path: &Path,
        workflow: Option<ComfyWorkflow>,
        cx: &mut Context<Self>,
    ) {
        if !self.loads.is_current(generation) || self.image_path() != Some(path) {
            return;
        }
        let default_selected = workflow
            .as_ref()
            .and_then(|wf| {
                wf.prompts
                    .first()
                    .map(|p| p.node_id)
                    .or_else(|| wf.nodes.first().map(|n| n.id))
            });
        let default_bbox_source = workflow
            .as_ref()
            .and_then(|wf| wf.bbox_sources.first().map(|s| s.node_id));
        self.comfy.workflow = workflow;
        self.comfy.source_path = Some(path.to_path_buf());
        self.comfy.selected_node_id = default_selected;
        self.comfy.selected_bbox_source = default_bbox_source;
        self.comfy.needs_fit = true;
        self.comfy.is_panning = false;
        self.comfy.last_mouse_pos = None;
        cx.notify();
    }

    pub(crate) fn start_comfy_workflow_load(
        &mut self,
        path: PathBuf,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.comfy.source_path.as_deref() == Some(path.as_path()) {
            return;
        }
        self.comfy.workflow = None;
        self.comfy.source_path = None;
        self.comfy.selected_node_id = None;
        self.comfy.selected_bbox_source = None;
        self.comfy.needs_fit = true;

        cx.spawn(async move |this, cx| {
            let scan_path = path.clone();
            let workflow = cx
                .background_executor()
                .spawn(async move { read_comfy_workflow_from_path(&scan_path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.install_comfy_workflow(generation, &path, workflow, cx);
            });
        })
        .detach();
    }

    pub(crate) fn render_status_comfy_button(
        &self,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let node_count = self
            .comfy
            .workflow
            .as_ref()
            .map(|wf| wf.nodes.len())
            .unwrap_or(0);
        let active = self.comfy.panel_open;
        div()
            .id("status-comfy-workflow")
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
            .tooltip(|window, cx| Tooltip::new("ComfyUI Workflow (W)").build(window, cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_comfy_workflow_panel(cx);
                }),
            )
            .child(format!("ComfyUI ({node_count})"))
            .into_any_element()
    }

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
                            .child(div().w(px(8.0)).h(px(8.0)).rounded_full().flex_none().bg(rgb(accent)))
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
                                self.render_node_bbox_toggle_button(node.id, src.boxes.len(), palette)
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
    let mut out = format!("{} (#{}, {})", node.display_title(), node.id, node.node_type);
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
