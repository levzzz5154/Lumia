use std::collections::HashMap;

use serde_json::{Map, Value};

use super::colors::parse_hex_color;
use super::{
    ComfyGroup, ComfyLink, ComfyNode, ComfyNodeMode, ComfyParam, ComfySlot, ComfyWorkflow,
};

pub(super) const MAX_NODES: usize = 4096;
pub(super) const MAX_LINKS: usize = 16384;
const MAX_GROUPS: usize = 256;
pub(super) const MAX_SLOTS_PER_NODE: usize = 256;
pub(super) const MAX_PARAM_VALUE_CHARS: usize = 64 * 1024;
const MAX_COORD_MAGNITUDE: f64 = 1e6;

pub(super) struct PromptNodeData<'a> {
    pub(super) class_type: &'a str,
    pub(super) title: Option<&'a str>,
    pub(super) inputs: Option<&'a Map<String, Value>>,
}

pub fn parse_comfy_metadata(
    workflow_raw: Option<String>,
    prompt_raw: Option<String>,
) -> Option<ComfyWorkflow> {
    let workflow_json = workflow_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let prompt_json = prompt_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let prompt_map = extract_prompt_node_map(prompt_json.as_ref());

    if let Some((mut workflow, raw_nodes)) = workflow_json.as_ref().and_then(|wf| {
        let raw_nodes = wf.get("nodes").and_then(Value::as_array).map(Vec::as_slice);
        parse_workflow_graph(wf, &prompt_map).map(|graph| (graph, raw_nodes))
    }) {
        workflow.raw_workflow_json = workflow_raw;
        workflow.raw_prompt_json = prompt_raw;
        super::prompts::classify_prompts(&mut workflow);
        workflow.bbox_sources =
            super::bboxes::extract_bbox_sources(&workflow, raw_nodes, &prompt_map);
        Some(workflow)
    } else if !prompt_map.is_empty() {
        let mut workflow = super::layout::build_graph_from_prompt_only(&prompt_map);
        workflow.raw_workflow_json = workflow_raw;
        workflow.raw_prompt_json = prompt_raw;
        super::prompts::classify_prompts(&mut workflow);
        workflow.bbox_sources = super::bboxes::extract_bbox_sources(&workflow, None, &prompt_map);
        Some(workflow)
    } else {
        None
    }
}

fn extract_prompt_node_map(prompt_json: Option<&Value>) -> HashMap<i64, PromptNodeData<'_>> {
    let mut map = HashMap::new();
    let Some(obj) = prompt_json.and_then(Value::as_object) else {
        return map;
    };
    for (key, val) in obj {
        if map.len() >= MAX_NODES {
            break;
        }
        let (Ok(id), Some(node_obj)) = (key.parse::<i64>(), val.as_object()) else {
            continue;
        };
        let class_type = node_obj
            .get("class_type")
            .and_then(Value::as_str)
            .unwrap_or("Node");
        let title = node_obj
            .get("_meta")
            .and_then(Value::as_object)
            .and_then(|m| m.get("title"))
            .and_then(Value::as_str);
        let inputs = node_obj.get("inputs").and_then(Value::as_object);
        map.insert(
            id,
            PromptNodeData {
                class_type,
                title,
                inputs,
            },
        );
    }
    map
}

fn parse_workflow_graph(
    wf: &Value,
    prompt_map: &HashMap<i64, PromptNodeData<'_>>,
) -> Option<ComfyWorkflow> {
    let nodes_val = wf.get("nodes")?.as_array()?;
    let mut nodes = Vec::with_capacity(nodes_val.len().min(MAX_NODES));

    for n in nodes_val {
        if nodes.len() >= MAX_NODES {
            break;
        }
        let Some(obj) = n.as_object() else { continue };
        let Some(id) = obj.get("id").and_then(Value::as_i64) else {
            continue;
        };
        let node_type = obj
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("Unknown")
            .to_string();
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                prompt_map
                    .get(&id)
                    .and_then(|p| p.title)
                    .map(str::to_string)
            });
        let pos = parse_vec2(obj.get("pos")).unwrap_or([0.0, 0.0]);
        let size = parse_vec2(obj.get("size")).unwrap_or([240.0, 120.0]);
        let color = obj
            .get("color")
            .and_then(Value::as_str)
            .and_then(parse_hex_color);
        let bgcolor = obj
            .get("bgcolor")
            .and_then(Value::as_str)
            .and_then(parse_hex_color);
        let mode = ComfyNodeMode::from_raw(obj.get("mode").and_then(Value::as_i64).unwrap_or(0));
        let collapsed = obj
            .get("flags")
            .and_then(Value::as_object)
            .and_then(|f| f.get("collapsed"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

        nodes.push(ComfyNode {
            id,
            node_type,
            title,
            pos,
            size,
            color,
            bgcolor,
            mode,
            collapsed,
            inputs: parse_slots(obj.get("inputs")),
            outputs: parse_slots(obj.get("outputs")),
            params: extract_node_params(id, obj.get("widgets_values"), prompt_map),
            prompt_role: None,
        });
    }

    if nodes.is_empty() {
        return None;
    }

    let links = wf
        .get("links")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|l| {
                    let a = l.as_array()?;
                    if a.len() < 5 {
                        return None;
                    }
                    Some(ComfyLink {
                        id: a[0].as_i64()?,
                        origin_id: a[1].as_i64()?,
                        origin_slot: a[2].as_u64().unwrap_or(0) as usize,
                        target_id: a[3].as_i64()?,
                        target_slot: a[4].as_u64().unwrap_or(0) as usize,
                        data_type: a.get(5).and_then(Value::as_str).unwrap_or("*").to_string(),
                    })
                })
                .take(MAX_LINKS)
                .collect()
        })
        .unwrap_or_default();

    let groups = wf
        .get("groups")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|g| {
                    let obj = g.as_object()?;
                    Some(ComfyGroup {
                        title: obj
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or("Group")
                            .to_string(),
                        bounds: parse_vec4(obj.get("bounding"))?,
                        color: obj
                            .get("color")
                            .and_then(Value::as_str)
                            .and_then(parse_hex_color),
                    })
                })
                .take(MAX_GROUPS)
                .collect()
        })
        .unwrap_or_default();

    Some(ComfyWorkflow {
        nodes,
        links,
        groups,
        prompts: Vec::new(),
        bbox_sources: Vec::new(),
        raw_workflow_json: None,
        raw_prompt_json: None,
        has_layout: true,
    })
}

fn extract_node_params(
    node_id: i64,
    widgets_values: Option<&Value>,
    prompt_map: &HashMap<i64, PromptNodeData<'_>>,
) -> Vec<ComfyParam> {
    if let Some(inputs) = prompt_map.get(&node_id).and_then(|p| p.inputs) {
        let params: Vec<ComfyParam> = inputs
            .iter()
            .filter(|(_, v)| parse_prompt_link_ref(v).is_none())
            .filter_map(|(name, v)| {
                let value = format_json_value(v)?;
                let is_multiline = value.contains('\n') || value.len() > 60;
                Some(ComfyParam {
                    name: name.clone(),
                    value,
                    is_multiline,
                })
            })
            .collect();
        if !params.is_empty() {
            return params;
        }
    }

    match widgets_values {
        Some(Value::Array(arr)) => arr
            .iter()
            .enumerate()
            .filter_map(|(idx, v)| {
                let value = format_json_value(v)?;
                let is_multiline = value.contains('\n') || value.len() > 60;
                Some(ComfyParam {
                    name: format!("widget_{idx}"),
                    value,
                    is_multiline,
                })
            })
            .collect(),
        Some(Value::Object(map)) => map
            .iter()
            .filter_map(|(k, v)| {
                let value = format_json_value(v)?;
                let is_multiline = value.contains('\n') || value.len() > 60;
                Some(ComfyParam {
                    name: k.clone(),
                    value,
                    is_multiline,
                })
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_slots(val: Option<&Value>) -> Vec<ComfySlot> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let obj = item.as_object()?;
                    Some(ComfySlot {
                        name: obj
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        data_type: obj
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("*")
                            .to_string(),
                        link_id: obj.get("link").and_then(Value::as_i64),
                    })
                })
                .take(MAX_SLOTS_PER_NODE)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_finite_coord(val: &Value) -> Option<f32> {
    let v = val.as_f64()?;
    if !v.is_finite() || v.abs() > MAX_COORD_MAGNITUDE {
        return None;
    }
    let f = v as f32;
    f.is_finite().then_some(f)
}

fn parse_vec2(val: Option<&Value>) -> Option<[f32; 2]> {
    match val? {
        Value::Array(arr) if arr.len() >= 2 => {
            Some([parse_finite_coord(&arr[0])?, parse_finite_coord(&arr[1])?])
        }
        Value::Object(map) => Some([
            parse_finite_coord(map.get("0")?)?,
            parse_finite_coord(map.get("1")?)?,
        ]),
        _ => None,
    }
}

fn parse_vec4(val: Option<&Value>) -> Option<[f32; 4]> {
    let arr = val?.as_array()?;
    (arr.len() >= 4).then(|| {
        Some([
            parse_finite_coord(&arr[0])?,
            parse_finite_coord(&arr[1])?,
            parse_finite_coord(&arr[2])?,
            parse_finite_coord(&arr[3])?,
        ])
    })?
}

pub(super) fn parse_prompt_link_ref(val: &Value) -> Option<(i64, usize)> {
    let arr = val.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    let origin_id = arr[0]
        .as_str()
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| arr[0].as_i64())?;
    let slot = usize::try_from(arr[1].as_u64()?).ok()?;
    Some((origin_id, slot))
}

pub(super) fn format_json_value(val: &Value) -> Option<String> {
    let raw = match val {
        Value::Null => return None,
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(val).ok()?,
    };
    Some(truncate_param_value(raw))
}

fn truncate_param_value(mut s: String) -> String {
    if s.len() <= MAX_PARAM_VALUE_CHARS {
        return s;
    }
    if let Some((byte_idx, _)) = s.char_indices().nth(MAX_PARAM_VALUE_CHARS) {
        s.truncate(byte_idx);
    }
    s
}
