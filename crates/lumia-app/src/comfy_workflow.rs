use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{
    div, px, rgb, AnyElement, Bounds, Context, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Pixels, Point, StatefulInteractiveElement, Styled,
};
use lumia_core::{read_comfy_workflow_from_path, ComfyWorkflow};

use crate::app::LumiaApp;
use crate::palette::Palette;

#[path = "comfy_workflow_inspector.rs"]
mod inspector;

pub(crate) const COMFY_PANEL_MIN_WIDTH: f32 = 320.0;
pub(crate) const COMFY_PANEL_WIDTH: f32 = 540.0;
pub(crate) const COMFY_PANEL_WIDE_WIDTH: f32 = 820.0;
pub(crate) const COMFY_PROMPTS_MIN_HEIGHT: f32 = 60.0;
pub(crate) const COMFY_PROMPTS_DEFAULT_HEIGHT: f32 = 136.0;
pub(crate) const COMFY_INSPECTOR_MIN_HEIGHT: f32 = 100.0;
pub(crate) const COMFY_INSPECTOR_DEFAULT_HEIGHT: f32 = 240.0;
const MIN_GRAPH_ZOOM: f32 = 0.08;
const MAX_GRAPH_ZOOM: f32 = 2.5;

pub(crate) type ComfyNodeRectMap = HashMap<i64, ([f32; 2], [f32; 2], usize, usize)>;
pub(crate) type FileFingerprint = (Option<SystemTime>, u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComfyResizeDrag {
    PanelWidth,
    PromptsHeight,
    InspectorHeight,
}

pub(crate) struct ComfyWorkflowState {
    pub(crate) workflow: Option<Arc<ComfyWorkflow>>,
    pub(crate) node_rects: Arc<ComfyNodeRectMap>,
    pub(crate) source_path: Option<PathBuf>,
    pub(crate) source_fingerprint: Option<FileFingerprint>,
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
            node_rects: Arc::new(HashMap::new()),
            source_path: None,
            source_fingerprint: None,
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
    /// Close the workflow panel and clear any transient drag or pan state.
    pub(crate) fn close_panel(&mut self) {
        self.panel_open = false;
        self.is_panning = false;
        self.last_mouse_pos = None;
        self.resize_drag = None;
    }

    /// Clear loaded workflow data while preserving the user's preferred panel
    /// dimensions.
    pub(crate) fn reset(&mut self) {
        self.workflow = None;
        self.node_rects = Arc::new(HashMap::new());
        self.source_path = None;
        self.source_fingerprint = None;
        self.show_bboxes = false;
        self.selected_bbox_source = None;
        self.selected_node_id = None;
        self.needs_fit = true;
        self.canvas_bounds = None;
        self.copied_tag = None;
        self.close_panel();
    }

    pub(crate) fn fit_to_viewport(&mut self, width: f32, height: f32) {
        // Always clear `needs_fit` even when the workflow is missing or has no
        // finite bounds so prepaint never enters an infinite redraw loop.
        self.needs_fit = false;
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
        let target_zoom = self.zoom.clamp(0.45, 1.0);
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
        if self.is_viewer_blocked() || self.comparison_active() {
            return;
        }
        if self.comfy.panel_open {
            self.comfy.close_panel();
        } else if self.comfy.workflow.is_some() {
            self.close_plugin_session(cx);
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
        fingerprint: Option<FileFingerprint>,
        cx: &mut Context<Self>,
    ) {
        if !self.loads.is_current(generation) || self.image_path() != Some(path) {
            return;
        }
        let default_selected = workflow.as_ref().and_then(|wf| {
            wf.prompts
                .first()
                .map(|p| p.node_id)
                .or_else(|| wf.nodes.first().map(|n| n.id))
        });
        let default_bbox_source = workflow
            .as_ref()
            .and_then(|wf| wf.bbox_sources.first().map(|s| s.node_id));
        let node_rects = Arc::new(build_node_rects(workflow.as_ref()));
        self.comfy.workflow = workflow.map(Arc::new);
        self.comfy.node_rects = node_rects;
        self.comfy.source_path = Some(path.to_path_buf());
        self.comfy.source_fingerprint = fingerprint;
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
        let is_same_path = self.comfy.source_path.as_deref() == Some(path.as_path());
        let cached_fingerprint = if is_same_path {
            self.comfy.source_fingerprint
        } else {
            self.comfy.workflow = None;
            self.comfy.node_rects = Arc::new(HashMap::new());
            self.comfy.source_path = None;
            self.comfy.source_fingerprint = None;
            self.comfy.selected_node_id = None;
            self.comfy.selected_bbox_source = None;
            self.comfy.needs_fit = true;
            None
        };

        cx.spawn(async move |this, cx| {
            let scan_path = path.clone();
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let fingerprint = file_fingerprint(&scan_path);
                    if is_same_path
                        && cached_fingerprint.is_some()
                        && cached_fingerprint == fingerprint
                    {
                        return None;
                    }
                    Some((read_comfy_workflow_from_path(&scan_path), fingerprint))
                })
                .await;
            let Some((workflow, fingerprint)) = loaded else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.install_comfy_workflow(generation, &path, workflow, fingerprint, cx);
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
}

fn build_node_rects(workflow: Option<&ComfyWorkflow>) -> ComfyNodeRectMap {
    let Some(workflow) = workflow else {
        return HashMap::new();
    };
    workflow
        .nodes
        .iter()
        .map(|n| {
            (
                n.id,
                (n.pos, n.effective_size(), n.inputs.len(), n.outputs.len()),
            )
        })
        .collect()
}

fn file_fingerprint(path: &Path) -> Option<FileFingerprint> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_workflow() -> ComfyWorkflow {
        ComfyWorkflow {
            nodes: Vec::new(),
            links: Vec::new(),
            groups: Vec::new(),
            prompts: Vec::new(),
            bbox_sources: Vec::new(),
            raw_workflow_json: None,
            raw_prompt_json: None,
            has_layout: false,
        }
    }

    #[test]
    fn fit_to_viewport_with_empty_workflow_clears_needs_fit() {
        let mut state = ComfyWorkflowState::default();
        assert!(state.needs_fit);
        state.fit_to_viewport(600.0, 400.0);
        assert!(
            !state.needs_fit,
            "missing workflow must still clear needs_fit"
        );

        state.workflow = Some(Arc::new(empty_workflow()));
        state.needs_fit = true;
        state.fit_to_viewport(600.0, 400.0);
        assert!(
            !state.needs_fit,
            "empty workflow without bounds must clear needs_fit to avoid infinite redraws"
        );
    }

    #[test]
    fn close_panel_clears_drag_and_pan_state() {
        let mut state = ComfyWorkflowState {
            panel_open: true,
            is_panning: true,
            resize_drag: Some(ComfyResizeDrag::PanelWidth),
            last_mouse_pos: Some(gpui_kit::point(px(12.0), px(34.0))),
            ..ComfyWorkflowState::default()
        };
        state.close_panel();
        assert!(!state.panel_open);
        assert!(!state.is_panning);
        assert!(state.resize_drag.is_none());
        assert!(state.last_mouse_pos.is_none());
    }
}
