use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::{ComfyNodeMode, ComfyWorkflow};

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
    prompt_inputs: &HashMap<i64, Vec<(String, Value)>>,
) -> Vec<ComfyBBoxSource> {
    let canvas_dims = infer_canvas_dimensions(workflow);
    let sampler_ancestors = nodes_feeding_samplers(workflow);

    let mut raw_widgets: HashMap<i64, &Value> = HashMap::new();
    if let Some(nodes) = raw_nodes {
        for n in nodes {
            if let (Some(id), Some(wv)) = (
                n.get("id").and_then(Value::as_i64),
                n.get("widgets_values"),
            ) {
                raw_widgets.insert(id, wv);
            }
        }
    }

    let mut sources = Vec::new();
    for node in &workflow.nodes {
        let active = node.mode == ComfyNodeMode::Active;
        let mut boxes = Vec::new();
        let tl = node.node_type.to_ascii_lowercase();

        // 1. UC_CreateBoundingBoxes (`box_data`) & CreateBoundingBoxes (`editor_state`).
        if let Some(inputs) = prompt_inputs.get(&node.id) {
            if let Some(box_data) = find_input_str(inputs, "box_data") {
                if let Ok(parsed) = serde_json::from_str::<Value>(box_data) {
                    extract_uc_boxes(node.id, active, &parsed, &mut boxes);
                }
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
                let cw = arr.first().and_then(Value::as_f64).map(|v| v as f32).unwrap_or(canvas_dims.0);
                let ch = arr.get(1).and_then(Value::as_f64).map(|v| v as f32).unwrap_or(canvas_dims.1);
                for item in arr {
                    if let Some(s) = item.as_str() {
                        if s.contains("\"boxes\"") {
                            if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                                if extract_uc_boxes(node.id, active, &parsed, &mut boxes) {
                                    break;
                                }
                            }
                        }
                    } else if item.is_array()
                        && extract_editor_state_boxes(node.id, active, item, cw, ch, &mut boxes)
                    {
                        break;
                    }
                }
            }
        }

        // 2. Standard ComfyUI ConditioningSetAreaPercentage / ConditioningSetArea.
        if boxes.is_empty() && tl.contains("conditioningsetarea") {
            let is_pct = tl.contains("percentage");
            if let (Some(x), Some(y), Some(w), Some(h)) = (
                find_param_f32(node, "x"),
                find_param_f32(node, "y"),
                find_param_f32(node, "width"),
                find_param_f32(node, "height"),
            ) {
                let (nx, ny, nw, nh) = if is_pct {
                    (x, y, w, h)
                } else {
                    (
                        x / canvas_dims.0.max(1.0),
                        y / canvas_dims.1.max(1.0),
                        w / canvas_dims.0.max(1.0),
                        h / canvas_dims.1.max(1.0),
                    )
                };
                if nw > 0.0 && nh > 0.0 {
                    boxes.push(ComfyBoundingBox {
                        node_id: node.id,
                        x: nx.clamp(0.0, 1.0),
                        y: ny.clamp(0.0, 1.0),
                        w: nw.clamp(0.0, 1.0),
                        h: nh.clamp(0.0, 1.0),
                        label: node.display_title().to_string(),
                        kind: Some("area".to_string()),
                        color: node.color,
                        palette: Vec::new(),
                        active,
                    });
                }
            }
        }

        // 3. Regular prompt / string nodes containing embedded `"bbox": [...]` definitions
        //    (e.g. MOSS-Image JSON layout prompts, both valid JSON and brace-stripped text).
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

fn nodes_feeding_samplers(workflow: &ComfyWorkflow) -> HashSet<i64> {
    let mut parents: HashMap<i64, Vec<i64>> = HashMap::new();
    for link in &workflow.links {
        parents.entry(link.target_id).or_default().push(link.origin_id);
    }
    let mut stack: Vec<i64> = workflow
        .nodes
        .iter()
        .filter(|n| {
            let tl = n.node_type.to_ascii_lowercase();
            n.mode == ComfyNodeMode::Active
                && (tl.contains("sampler") || tl.contains("saveimage"))
        })
        .map(|n| n.id)
        .collect();
    let mut visited = HashSet::new();
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        if let Some(ps) = parents.get(&id) {
            for &p in ps {
                if !visited.contains(&p) {
                    stack.push(p);
                }
            }
        }
    }
    visited
}

fn extract_uc_boxes(
    node_id: i64,
    active: bool,
    parsed: &Value,
    out: &mut Vec<ComfyBoundingBox>,
) -> bool {
    let Some(boxes) = parsed.get("boxes").and_then(Value::as_array) else { return false };
    let mut added = false;
    for (idx, b) in boxes.iter().enumerate() {
        let Some(obj) = b.as_object() else { continue };
        if obj.get("included").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let (Some(x), Some(y), Some(w), Some(h)) = (
            obj.get("x").and_then(Value::as_f64).map(|v| v as f32),
            obj.get("y").and_then(Value::as_f64).map(|v| v as f32),
            obj.get("w").or_else(|| obj.get("width")).and_then(Value::as_f64).map(|v| v as f32),
            obj.get("h").or_else(|| obj.get("height")).and_then(Value::as_f64).map(|v| v as f32),
        ) else {
            continue;
        };
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        let desc = obj.get("desc").and_then(Value::as_str).unwrap_or("").trim();
        let text = obj.get("text").and_then(Value::as_str).unwrap_or("").trim();
        let label = if !desc.is_empty() {
            desc.to_string()
        } else if !text.is_empty() {
            text.to_string()
        } else {
            format!("Box {}", idx + 1)
        };
        let palette = parse_hex_palette(obj.get("palette"));
        let color = obj
            .get("outline_color")
            .or_else(|| obj.get("color"))
            .and_then(Value::as_str)
            .and_then(parse_hex_color)
            .or_else(|| palette.first().copied());
        out.push(ComfyBoundingBox {
            node_id,
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
            w: w.clamp(0.0, 1.0),
            h: h.clamp(0.0, 1.0),
            label,
            kind: obj.get("type").and_then(Value::as_str).map(str::to_string),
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
    let Some(arr) = val.as_array() else { return false };
    let (cw, ch) = (canvas_w.max(1.0), canvas_h.max(1.0));
    let mut added = false;
    for (idx, b) in arr.iter().enumerate() {
        let Some(obj) = b.as_object() else { continue };
        let (Some(x), Some(y), Some(w), Some(h)) = (
            obj.get("x").and_then(Value::as_f64).map(|v| v as f32),
            obj.get("y").and_then(Value::as_f64).map(|v| v as f32),
            obj.get("width").or_else(|| obj.get("w")).and_then(Value::as_f64).map(|v| v as f32),
            obj.get("height").or_else(|| obj.get("h")).and_then(Value::as_f64).map(|v| v as f32),
        ) else {
            continue;
        };
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        let is_norm = x <= 1.0 && y <= 1.0 && w <= 1.0 && h <= 1.0;
        let (nx, ny, nw, nh) = if is_norm { (x, y, w, h) } else { (x / cw, y / ch, w / cw, h / ch) };
        let meta = obj.get("metadata").and_then(Value::as_object);
        let desc = meta.and_then(|m| m.get("desc")).and_then(Value::as_str).unwrap_or("").trim();
        let text = meta.and_then(|m| m.get("text")).and_then(Value::as_str).unwrap_or("").trim();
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
        out.push(ComfyBoundingBox {
            node_id,
            x: nx.clamp(0.0, 1.0),
            y: ny.clamp(0.0, 1.0),
            w: nw.clamp(0.0, 1.0),
            h: nh.clamp(0.0, 1.0),
            label,
            kind: meta.and_then(|m| m.get("type")).and_then(Value::as_str).map(str::to_string),
            color,
            palette,
            active,
        });
        added = true;
    }
    added
}

fn infer_canvas_dimensions(workflow: &ComfyWorkflow) -> (f32, f32) {
    for node in &workflow.nodes {
        let tl = node.node_type.to_ascii_lowercase();
        if tl.contains("latent") || tl.contains("boundingbox") || tl.contains("layoutprompt") {
            if let (Some(w), Some(h)) = (find_param_f32(node, "width"), find_param_f32(node, "height")) {
                if w >= 64.0 && h >= 64.0 {
                    return (w, h);
                }
            }
        }
    }
    (1024.0, 1024.0)
}

fn find_param_f32(node: &super::ComfyNode, name: &str) -> Option<f32> {
    node.params.iter().find(|p| p.name.eq_ignore_ascii_case(name)).and_then(|p| p.value.parse().ok())
}
fn find_input_str<'a>(inputs: &'a [(String, Value)], name: &str) -> Option<&'a str> {
    inputs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).and_then(|(_, v)| v.as_str())
}
fn find_input_val<'a>(inputs: &'a [(String, Value)], name: &str) -> Option<&'a Value> {
    inputs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
}
fn find_input_f32(inputs: &[(String, Value)], name: &str) -> Option<f32> {
    inputs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).and_then(|(_, v)| v.as_f64()).map(|v| v as f32)
}

pub(super) fn parse_hex_palette(val: Option<&Value>) -> Vec<u32> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().and_then(parse_hex_color))
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn parse_hex_color(s: &str) -> Option<u32> {
    let hex = s.trim().strip_prefix('#')?;
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).ok(),
        3 => {
            let r = u32::from_str_radix(&hex[0..1], 16).ok()?;
            let g = u32::from_str_radix(&hex[1..2], 16).ok()?;
            let b = u32::from_str_radix(&hex[2..3], 16).ok()?;
            Some(((r * 17) << 16) | ((g * 17) << 8) | (b * 17))
        }
        _ => None,
    }
}
