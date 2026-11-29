use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::bboxes::parse_hex_color;
use super::{
    ComfyGroup, ComfyLink, ComfyNode, ComfyNodeMode, ComfyParam, ComfyPromptEntry,
    ComfyPromptRole, ComfySlot, ComfyWorkflow,
};

struct PromptNodeData {
    class_type: String,
    title: Option<String>,
    inputs: Vec<(String, Value)>,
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

    let prompt_inputs: HashMap<i64, Vec<(String, Value)>> = prompt_map
        .iter()
        .map(|(&id, data)| (id, data.inputs.clone()))
        .collect();

    if let Some(wf) = workflow_json.as_ref() {
        let mut workflow = parse_workflow_graph(wf, &prompt_map)?;
        workflow.raw_workflow_json = workflow_raw;
        workflow.raw_prompt_json = prompt_raw;
        classify_prompts(&mut workflow);
        let raw_nodes = wf.get("nodes").and_then(Value::as_array).map(Vec::as_slice);
        workflow.bbox_sources =
            super::bboxes::extract_bbox_sources(&workflow, raw_nodes, &prompt_inputs);
        Some(workflow)
    } else if !prompt_map.is_empty() {
        let mut workflow = build_graph_from_prompt_only(&prompt_map);
        workflow.raw_prompt_json = prompt_raw;
        classify_prompts(&mut workflow);
        workflow.bbox_sources =
            super::bboxes::extract_bbox_sources(&workflow, None, &prompt_inputs);
        Some(workflow)
    } else {
        None
    }
}

fn extract_prompt_node_map(prompt_json: Option<&Value>) -> HashMap<i64, PromptNodeData> {
    let mut map = HashMap::new();
    let Some(obj) = prompt_json.and_then(Value::as_object) else {
        return map;
    };
    for (key, val) in obj {
        let (Ok(id), Some(node_obj)) = (key.parse::<i64>(), val.as_object()) else {
            continue;
        };
        let class_type = node_obj
            .get("class_type")
            .and_then(Value::as_str)
            .unwrap_or("Node")
            .to_string();
        let title = node_obj
            .get("_meta")
            .and_then(Value::as_object)
            .and_then(|m| m.get("title"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let inputs = node_obj
            .get("inputs")
            .and_then(Value::as_object)
            .map(|inp| inp.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        map.insert(id, PromptNodeData { class_type, title, inputs });
    }
    map
}

fn parse_workflow_graph(
    wf: &Value,
    prompt_map: &HashMap<i64, PromptNodeData>,
) -> Option<ComfyWorkflow> {
    let nodes_val = wf.get("nodes")?.as_array()?;
    let mut nodes = Vec::with_capacity(nodes_val.len());

    for n in nodes_val {
        let Some(obj) = n.as_object() else { continue };
        let Some(id) = obj.get("id").and_then(Value::as_i64) else { continue };
        let node_type = obj
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("Unknown")
            .to_string();
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| prompt_map.get(&id).and_then(|p| p.title.clone()));
        let pos = parse_vec2(obj.get("pos")).unwrap_or([0.0, 0.0]);
        let size = parse_vec2(obj.get("size")).unwrap_or([240.0, 120.0]);
        let color = obj.get("color").and_then(Value::as_str).and_then(parse_hex_color);
        let bgcolor = obj.get("bgcolor").and_then(Value::as_str).and_then(parse_hex_color);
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
                        color: obj.get("color").and_then(Value::as_str).and_then(parse_hex_color),
                    })
                })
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

fn build_graph_from_prompt_only(prompt_map: &HashMap<i64, PromptNodeData>) -> ComfyWorkflow {
    let mut ids: Vec<i64> = prompt_map.keys().copied().collect();
    ids.sort_unstable();

    let mut links = Vec::new();
    let mut deps: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut next_link_id = 1i64;

    for &target_id in &ids {
        let mut target_slot = 0usize;
        for (name, val) in &prompt_map[&target_id].inputs {
            if let Some((origin_id, origin_slot)) = parse_prompt_link_ref(val) {
                links.push(ComfyLink {
                    id: next_link_id,
                    origin_id,
                    origin_slot,
                    target_id,
                    target_slot,
                    data_type: name.to_uppercase(),
                });
                next_link_id += 1;
                target_slot += 1;
                deps.entry(target_id).or_default().push(origin_id);
            }
        }
    }

    let mut depth: HashMap<i64, usize> = HashMap::new();
    for _ in 0..ids.len().min(32) {
        let mut changed = false;
        for &id in &ids {
            let max_dep = deps
                .get(&id)
                .into_iter()
                .flatten()
                .filter_map(|d| depth.get(d).copied())
                .max()
                .map(|d| d + 1)
                .unwrap_or(0);
            if depth.get(&id).copied().unwrap_or(0) < max_dep {
                depth.insert(id, max_dep);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut col_counts: HashMap<usize, usize> = HashMap::new();
    let mut nodes = Vec::with_capacity(ids.len());
    for &id in &ids {
        let data = &prompt_map[&id];
        let col = depth.get(&id).copied().unwrap_or(0);
        let row = *col_counts.entry(col).or_insert(0);
        *col_counts.get_mut(&col).unwrap() += 1;

        let mut inputs = Vec::new();
        let mut params = Vec::new();
        for (k, v) in &data.inputs {
            if parse_prompt_link_ref(v).is_some() {
                inputs.push(ComfySlot {
                    name: k.clone(),
                    data_type: k.to_uppercase(),
                    link_id: None,
                });
            } else if let Some(value) = format_json_value(v) {
                let is_multiline = value.contains('\n') || value.len() > 60;
                params.push(ComfyParam { name: k.clone(), value, is_multiline });
            }
        }
        nodes.push(ComfyNode {
            id,
            node_type: data.class_type.clone(),
            title: data.title.clone(),
            pos: [col as f32 * 340.0, row as f32 * 180.0],
            size: [270.0, 120.0],
            color: None,
            bgcolor: None,
            mode: ComfyNodeMode::Active,
            collapsed: false,
            inputs,
            outputs: vec![ComfySlot { name: "out".into(), data_type: "*".into(), link_id: None }],
            params,
            prompt_role: None,
        });
    }

    ComfyWorkflow {
        nodes,
        links,
        groups: Vec::new(),
        prompts: Vec::new(),
        bbox_sources: Vec::new(),
        raw_workflow_json: None,
        raw_prompt_json: None,
        has_layout: false,
    }
}

fn extract_node_params(
    node_id: i64,
    widgets_values: Option<&Value>,
    prompt_map: &HashMap<i64, PromptNodeData>,
) -> Vec<ComfyParam> {
    if let Some(prompt_node) = prompt_map.get(&node_id) {
        let params: Vec<ComfyParam> = prompt_node
            .inputs
            .iter()
            .filter(|(_, v)| parse_prompt_link_ref(v).is_none())
            .filter_map(|(name, v)| {
                let value = format_json_value(v)?;
                let is_multiline = value.contains('\n') || value.len() > 60;
                Some(ComfyParam { name: name.clone(), value, is_multiline })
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
                Some(ComfyParam { name: format!("widget_{idx}"), value, is_multiline })
            })
            .collect(),
        Some(Value::Object(map)) => map
            .iter()
            .filter_map(|(k, v)| {
                let value = format_json_value(v)?;
                let is_multiline = value.contains('\n') || value.len() > 60;
                Some(ComfyParam { name: k.clone(), value, is_multiline })
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn classify_prompts(workflow: &mut ComfyWorkflow) {
    let node_index: HashMap<i64, usize> =
        workflow.nodes.iter().enumerate().map(|(i, n)| (n.id, i)).collect();

    let mut inferred_roles: HashMap<i64, ComfyPromptRole> = HashMap::new();
    for link in &workflow.links {
        if let Some(&target_idx) = node_index.get(&link.target_id) {
            if let Some(slot) = workflow.nodes[target_idx].inputs.get(link.target_slot) {
                let name = slot.name.to_ascii_lowercase();
                if name.contains("negative") {
                    inferred_roles.insert(link.origin_id, ComfyPromptRole::Negative);
                } else if name.contains("positive") {
                    inferred_roles.entry(link.origin_id).or_insert(ComfyPromptRole::Positive);
                }
            }
        }
    }

    let mut prompts = Vec::new();
    let mut seen = HashSet::new();

    for node in &mut workflow.nodes {
        let title_lower = node.display_title().to_ascii_lowercase();
        let type_lower = node.node_type.to_ascii_lowercase();
        let is_prompt_type = type_lower.contains("cliptextencode")
            || type_lower.contains("prompt")
            || type_lower.contains("textencode")
            || type_lower.contains("showtext")
            || type_lower.contains("note")
            || type_lower == "string"
            || type_lower.contains("stringmultiline")
            || type_lower.contains("primitivestring");

        let role = if title_lower.contains("negative") {
            Some(ComfyPromptRole::Negative)
        } else if title_lower.contains("positive") {
            Some(ComfyPromptRole::Positive)
        } else {
            inferred_roles.get(&node.id).copied()
        };

        let mut best_text: Option<&str> = None;
        for param in &node.params {
            let trimmed = param.value.trim();
            if trimmed.is_empty() || looks_like_asset_path(trimmed) {
                continue;
            }
            let pname = param.name.to_ascii_lowercase();
            let is_text_param = matches!(
                pname.as_str(),
                "text" | "prompt" | "positive" | "negative" | "string" | "value" | "widget_0"
            );
            if (is_prompt_type && is_text_param && trimmed.len() >= 3)
                || (trimmed.len() >= 24 && (trimmed.contains(' ') || trimmed.contains(',')))
            {
                if best_text.is_none_or(|prev| trimmed.len() > prev.len()) {
                    best_text = Some(trimmed);
                }
            }
        }

        if let Some(text) = best_text {
            let final_role = role.unwrap_or(ComfyPromptRole::Text);
            node.prompt_role = Some(final_role);
            if seen.insert((final_role, text.to_string())) {
                prompts.push(ComfyPromptEntry {
                    node_id: node.id,
                    label: node.display_title().to_string(),
                    role: final_role,
                    text: text.to_string(),
                    mode: node.mode,
                });
            }
        } else if is_prompt_type {
            node.prompt_role = role.or(Some(ComfyPromptRole::Text));
        }
    }

    prompts.sort_by(|a, b| {
        (b.mode == ComfyNodeMode::Active)
            .cmp(&(a.mode == ComfyNodeMode::Active))
            .then_with(|| a.role.cmp(&b.role))
            .then_with(|| a.node_id.cmp(&b.node_id))
    });
    workflow.prompts = prompts;
}

fn looks_like_asset_path(s: &str) -> bool {
    if (s.starts_with('{') && s.ends_with('}')) || (s.starts_with('[') && s.ends_with(']')) {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    const EXTS: &[&str] = &[
        ".safetensors", ".ckpt", ".pt", ".pth", ".bin", ".gguf", ".onnx", ".sft",
        ".png", ".jpg", ".jpeg", ".webp", ".mp4", ".json", ".yaml", ".yml",
    ];
    !s.contains('\n') && !s.contains(',') && EXTS.iter().any(|ext| lower.ends_with(ext))
}

fn parse_slots(val: Option<&Value>) -> Vec<ComfySlot> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let obj = item.as_object()?;
                    Some(ComfySlot {
                        name: obj.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                        data_type: obj
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("*")
                            .to_string(),
                        link_id: obj.get("link").and_then(Value::as_i64),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_vec2(val: Option<&Value>) -> Option<[f32; 2]> {
    match val? {
        Value::Array(arr) if arr.len() >= 2 => {
            Some([arr[0].as_f64()? as f32, arr[1].as_f64()? as f32])
        }
        Value::Object(map) => Some([map.get("0")?.as_f64()? as f32, map.get("1")?.as_f64()? as f32]),
        _ => None,
    }
}

fn parse_vec4(val: Option<&Value>) -> Option<[f32; 4]> {
    let arr = val?.as_array()?;
    (arr.len() >= 4).then(|| {
        Some([
            arr[0].as_f64()? as f32,
            arr[1].as_f64()? as f32,
            arr[2].as_f64()? as f32,
            arr[3].as_f64()? as f32,
        ])
    })?
}

fn parse_prompt_link_ref(val: &Value) -> Option<(i64, usize)> {
    let arr = val.as_array()?;
    if arr.len() != 2 {
        return None;
    }
    let origin_id = arr[0]
        .as_str()
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| arr[0].as_i64())?;
    Some((origin_id, arr[1].as_u64()? as usize))
}

fn format_json_value(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(val).ok(),
    }
}
