use std::collections::HashMap;

use serde_json::{Map, Value};

use super::colors::{parse_hex_color, parse_hex_palette};
use super::layout::{infer_canvas_dimensions, nodes_feeding_samplers};
use super::parser::PromptNodeData;
use super::{ComfyNodeMode, ComfyWorkflow};

pub(super) const MAX_BOXES_PER_SOURCE: usize = 512;

#[derive(Debug, Clone, PartialEq)]
pub struct ComfyBoundingBox {
    pub node_id: i64,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub label: String,
    pub kind: Option<String>,
    pub color: Option<u32>,
    pub palette: Vec<u32>,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComfyBBoxSource {
    pub node_id: i64,
    pub title: String,
    pub active: bool,
    pub feeds_sampler: bool,
    pub boxes: Vec<ComfyBoundingBox>,
}

pub(crate) fn extract_bbox_sources(
    workflow: &ComfyWorkflow,
    raw_nodes: Option<&[Value]>,
    prompt_map: &HashMap<i64, PromptNodeData<'_>>,
) -> Vec<ComfyBBoxSource> {
    let canvas_dims = infer_canvas_dimensions(workflow);
    let sampler_ancestors = nodes_feeding_samplers(workflow);
    let raw_widgets = collect_raw_widgets(raw_nodes);

    let mut sources = Vec::new();
    for node in &workflow.nodes {
        let active = node.mode == ComfyNodeMode::Active;
        let mut boxes = Vec::new();
        let tl = node.node_type.to_ascii_lowercase();

        // 1. UC_CreateBoundingBoxes (`box_data`) & CreateBoundingBoxes (`editor_state`).
        if let Some(inputs) = prompt_map.get(&node.id).and_then(|p| p.inputs) {
            if let Some(parsed) = find_input_str(inputs, "box_data")
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
            {
                extract_uc_boxes(node.id, active, &parsed, &mut boxes);
            }
            if boxes.is_empty() {
                if let Some(editor_state) = find_input_val(inputs, "editor_state") {
                    let cw = find_input_f32(inputs, "width").unwrap_or(canvas_dims.0);
                    let ch = find_input_f32(inputs, "height").unwrap_or(canvas_dims.1);
                    extract_editor_state_boxes(node.id, active, editor_state, cw, ch, &mut boxes);
                }
            }
        }

        if boxes.is_empty() {
            if let Some(Value::Array(arr)) = raw_widgets.get(&node.id) {
                extract_widget_boxes(node.id, active, arr, canvas_dims, &mut boxes);
            }
        }

        // 2. Standard ComfyUI ConditioningSetAreaPercentage / ConditioningSetArea.
        if boxes.is_empty() && tl.contains("conditioningsetarea") {
            extract_conditioning_area_box(node, active, &tl, canvas_dims, &mut boxes);
        }

        // 3. Regular prompt / string nodes containing embedded `"bbox": [...]` definitions.
        if boxes.is_empty() {
            for param in &node.params {
                if param.value.contains("\"bbox\"") {
                    super::prompt_bboxes::extract_prompt_text_bboxes(
                        node.id,
                        active,
                        &param.value,
                        canvas_dims.0,
                        canvas_dims.1,
                        &mut boxes,
                    );
                    if !boxes.is_empty() {
                        break;
                    }
                }
            }
        }

        if !boxes.is_empty() {
            sources.push(ComfyBBoxSource {
                node_id: node.id,
                title: node.display_title().to_string(),
                active,
                feeds_sampler: sampler_ancestors.contains(&node.id),
                boxes,
            });
        }
    }

    // Prefer active nodes that actually feed a sampler/save chain first.
    sources.sort_by(|a, b| {
        b.feeds_sampler
            .cmp(&a.feeds_sampler)
            .then_with(|| b.active.cmp(&a.active))
            .then_with(|| b.boxes.len().cmp(&a.boxes.len()))
            .then_with(|| a.node_id.cmp(&b.node_id))
    });
    sources
}

fn collect_raw_widgets(raw_nodes: Option<&[Value]>) -> HashMap<i64, &Value> {
    let mut raw_widgets = HashMap::new();
    if let Some(nodes) = raw_nodes {
        for n in nodes {
            if let (Some(id), Some(wv)) =
                (n.get("id").and_then(Value::as_i64), n.get("widgets_values"))
            {
                raw_widgets.insert(id, wv);
            }
        }
    }
    raw_widgets
}

fn extract_widget_boxes(
    node_id: i64,
    active: bool,
    arr: &[Value],
    canvas_dims: (f32, f32),
    boxes: &mut Vec<ComfyBoundingBox>,
) {
    let cw = arr
        .first()
        .and_then(Value::as_f64)
        .map(|v| v as f32)
        .filter(|v| v.is_finite() && *v >= 1.0)
        .unwrap_or(canvas_dims.0);
    let ch = arr
        .get(1)
        .and_then(Value::as_f64)
        .map(|v| v as f32)
        .filter(|v| v.is_finite() && *v >= 1.0)
        .unwrap_or(canvas_dims.1);
    for item in arr {
        if let Some(s) = item.as_str() {
            if s.contains("\"boxes\"") {
                if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                    if extract_uc_boxes(node_id, active, &parsed, boxes) {
                        break;
                    }
                }
            }
        } else if item.is_array()
            && extract_editor_state_boxes(node_id, active, item, cw, ch, boxes)
        {
            break;
        }
    }
}

fn extract_conditioning_area_box(
    node: &super::ComfyNode,
    active: bool,
    type_lower: &str,
    canvas_dims: (f32, f32),
    boxes: &mut Vec<ComfyBoundingBox>,
) {
    let is_pct = type_lower.contains("percentage");
    let (Some(x), Some(y), Some(w), Some(h)) = (
        find_param_f32(node, "x"),
        find_param_f32(node, "y"),
        find_param_f32(node, "width"),
        find_param_f32(node, "height"),
    ) else {
        return;
    };
    let (nx, ny, nw, nh) = if is_pct {
        (x, y, w, h)
    } else {
        let (cw, ch) = (canvas_dims.0.max(1.0), canvas_dims.1.max(1.0));
        (x / cw, y / ch, w / cw, h / ch)
    };
    if let Some((cx, cy, cw, ch)) = clamp_normalized_rect(nx, ny, nw, nh) {
        boxes.push(ComfyBoundingBox {
            node_id: node.id,
            x: cx,
            y: cy,
            w: cw,
            h: ch,
            label: node.display_title().to_string(),
            kind: Some("area".to_string()),
            color: node.color,
            palette: Vec::new(),
            active,
        });
    }
}

fn clamp_normalized_rect(x: f32, y: f32, w: f32, h: f32) -> Option<(f32, f32, f32, f32)> {
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0
    {
        return None;
    }
    let x0 = x.clamp(0.0, 1.0);
    let y0 = y.clamp(0.0, 1.0);
    let x1 = (x + w).clamp(x0, 1.0);
    let y1 = (y + h).clamp(y0, 1.0);
    let (cw, ch) = (x1 - x0, y1 - y0);
    (cw > 0.0 && ch > 0.0).then_some((x0, y0, cw, ch))
}

fn extract_box_meta(
    meta: Option<&Map<String, Value>>,
    idx: usize,
) -> (String, Option<String>, Option<u32>, Vec<u32>) {
    let desc = meta
        .and_then(|m| m.get("desc"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let text = meta
        .and_then(|m| m.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let label = if !desc.is_empty() {
        desc.to_string()
    } else if !text.is_empty() {
        text.to_string()
    } else {
        format!("Box {}", idx + 1)
    };
    let palette = parse_hex_palette(meta.and_then(|m| m.get("palette")));
    let color = meta
        .and_then(|m| m.get("outline_color").or_else(|| m.get("color")))
        .and_then(Value::as_str)
        .and_then(parse_hex_color)
        .or_else(|| palette.first().copied());
    let kind = meta
        .and_then(|m| m.get("type"))
        .and_then(Value::as_str)
        .map(str::to_string);
    (label, kind, color, palette)
}

fn extract_uc_boxes(
    node_id: i64,
    active: bool,
    parsed: &Value,
    out: &mut Vec<ComfyBoundingBox>,
) -> bool {
    let Some(boxes) = parsed.get("boxes").and_then(Value::as_array) else {
        return false;
    };
    let mut added = false;
    for (idx, b) in boxes.iter().enumerate() {
        if out.len() >= MAX_BOXES_PER_SOURCE {
            break;
        }
        let Some(obj) = b.as_object() else { continue };
        if obj.get("included").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let Some((x, y, w, h)) = parse_box_xywh(obj, false) else {
            continue;
        };
        let Some((cx, cy, cw, ch)) = clamp_normalized_rect(x, y, w, h) else {
            continue;
        };
        let (label, kind, color, palette) = extract_box_meta(Some(obj), idx);
        out.push(ComfyBoundingBox {
            node_id,
            x: cx,
            y: cy,
            w: cw,
            h: ch,
            label,
            kind,
            color,
            palette,
            active,
        });
        added = true;
    }
    added
}

fn extract_editor_state_boxes(
    node_id: i64,
    active: bool,
    val: &Value,
    canvas_w: f32,
    canvas_h: f32,
    out: &mut Vec<ComfyBoundingBox>,
) -> bool {
    let Some(arr) = val.as_array() else {
        return false;
    };
    let (cw, ch) = (canvas_w.max(1.0), canvas_h.max(1.0));
    let has_pixel_box = arr.iter().take(MAX_BOXES_PER_SOURCE).any(|item| {
        item.as_object()
            .and_then(|o| parse_box_xywh(o, true))
            .is_some_and(|(x, y, w, h)| !looks_normalized_editor_box(x, y, w, h))
    });

    let mut added = false;
    for (idx, b) in arr.iter().enumerate() {
        if out.len() >= MAX_BOXES_PER_SOURCE {
            break;
        }
        let Some(obj) = b.as_object() else { continue };
        let Some((x, y, w, h)) = parse_box_xywh(obj, true) else {
            continue;
        };
        let all_whole_non_origin = cw > 1.0
            && ch > 1.0
            && x.fract() == 0.0
            && y.fract() == 0.0
            && w.fract() == 0.0
            && h.fract() == 0.0
            && (x > 0.0 || y > 0.0);
        let is_norm =
            !has_pixel_box && looks_normalized_editor_box(x, y, w, h) && !all_whole_non_origin;
        let (nx, ny, nw, nh) = if is_norm {
            (x, y, w, h)
        } else {
            (x / cw, y / ch, w / cw, h / ch)
        };
        let Some((cx, cy, rw, rh)) = clamp_normalized_rect(nx, ny, nw, nh) else {
            continue;
        };
        let meta = obj.get("metadata").and_then(Value::as_object);
        let (label, kind, color, palette) = extract_box_meta(meta, idx);
        out.push(ComfyBoundingBox {
            node_id,
            x: cx,
            y: cy,
            w: rw,
            h: rh,
            label,
            kind,
            color,
            palette,
            active,
        });
        added = true;
    }
    added
}

fn parse_box_xywh(
    obj: &Map<String, Value>,
    prefer_long_names: bool,
) -> Option<(f32, f32, f32, f32)> {
    let x = obj.get("x")?.as_f64()? as f32;
    let y = obj.get("y")?.as_f64()? as f32;
    let (w_val, h_val) = if prefer_long_names {
        (
            obj.get("width").or_else(|| obj.get("w"))?,
            obj.get("height").or_else(|| obj.get("h"))?,
        )
    } else {
        (
            obj.get("w").or_else(|| obj.get("width"))?,
            obj.get("h").or_else(|| obj.get("height"))?,
        )
    };
    let (w, h) = (w_val.as_f64()? as f32, h_val.as_f64()? as f32);
    let ok = x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0;
    ok.then_some((x, y, w, h))
}

fn looks_normalized_editor_box(x: f32, y: f32, w: f32, h: f32) -> bool {
    x >= 0.0
        && y >= 0.0
        && w > 0.0
        && h > 0.0
        && x <= 1.01
        && y <= 1.01
        && w <= 1.01
        && h <= 1.01
        && (x + w) <= 1.05
        && (y + h) <= 1.05
}

fn find_param_f32(node: &super::ComfyNode, name: &str) -> Option<f32> {
    node.params
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name))
        .and_then(|p| p.value.parse::<f32>().ok())
        .filter(|v| v.is_finite())
}

fn find_input_val<'a>(inputs: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    inputs.get(name).or_else(|| {
        inputs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    })
}

fn find_input_str<'a>(inputs: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    find_input_val(inputs, name).and_then(Value::as_str)
}

fn find_input_f32(inputs: &Map<String, Value>, name: &str) -> Option<f32> {
    find_input_val(inputs, name)
        .and_then(Value::as_f64)
        .map(|v| v as f32)
        .filter(|v| v.is_finite())
}
