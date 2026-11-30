use std::collections::{HashMap, HashSet, VecDeque};

use super::parser::{
    format_json_value, parse_prompt_link_ref, PromptNodeData, MAX_LINKS, MAX_NODES,
    MAX_SLOTS_PER_NODE,
};
use super::{ComfyLink, ComfyNode, ComfyNodeMode, ComfyParam, ComfySlot, ComfyWorkflow};

pub(super) fn build_graph_from_prompt_only(
    prompt_map: &HashMap<i64, PromptNodeData<'_>>,
) -> ComfyWorkflow {
    let mut ids: Vec<i64> = prompt_map.keys().copied().collect();
    ids.sort_unstable();
    ids.truncate(MAX_NODES);

    let n = ids.len();
    let id_to_idx: HashMap<i64, usize> = ids.iter().enumerate().map(|(i, &id)| (id, i)).collect();

    let mut links = Vec::new();
    let mut out_edges: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_degree: Vec<usize> = vec![0; n];
    let mut seen_edges: HashSet<(usize, usize)> = HashSet::new();
    let mut node_inputs: Vec<Vec<ComfySlot>> = vec![Vec::new(); n];
    let mut node_params: Vec<Vec<ComfyParam>> = vec![Vec::new(); n];
    let mut max_output_slot: HashMap<i64, usize> = HashMap::new();
    let mut output_slot_links: HashMap<(i64, usize), (i64, String)> = HashMap::new();
    let mut next_link_id = 1i64;

    for (target_idx, &target_id) in ids.iter().enumerate() {
        let Some(inputs) = prompt_map[&target_id].inputs else {
            continue;
        };
        let mut target_slot = 0usize;
        for (name, val) in inputs {
            if let Some((origin_id, origin_slot)) = parse_prompt_link_ref(val) {
                if links.len() >= MAX_LINKS || target_slot >= MAX_SLOTS_PER_NODE {
                    continue;
                }
                let link_id = next_link_id;
                next_link_id += 1;
                let data_type = name.to_uppercase();
                links.push(ComfyLink {
                    id: link_id,
                    origin_id,
                    origin_slot,
                    target_id,
                    target_slot,
                    data_type: data_type.clone(),
                });
                node_inputs[target_idx].push(ComfySlot {
                    name: name.clone(),
                    data_type: data_type.clone(),
                    link_id: Some(link_id),
                });
                target_slot += 1;

                if origin_slot < MAX_SLOTS_PER_NODE {
                    max_output_slot
                        .entry(origin_id)
                        .and_modify(|max_slot| *max_slot = (*max_slot).max(origin_slot))
                        .or_insert(origin_slot);
                    output_slot_links
                        .entry((origin_id, origin_slot))
                        .or_insert((link_id, data_type));
                }

                if let Some(&origin_idx) = id_to_idx.get(&origin_id) {
                    if origin_idx != target_idx && seen_edges.insert((origin_idx, target_idx)) {
                        out_edges[origin_idx].push(target_idx);
                        in_degree[target_idx] += 1;
                    }
                }
            } else if let Some(value) = format_json_value(val) {
                let is_multiline = value.contains('\n') || value.len() > 60;
                node_params[target_idx].push(ComfyParam {
                    name: name.clone(),
                    value,
                    is_multiline,
                });
            }
        }
    }

    let depth = kahn_depths_with_cycle_breaking(&out_edges, &mut in_degree);

    let mut col_counts: HashMap<usize, usize> = HashMap::new();
    let mut nodes = Vec::with_capacity(n);
    for (idx, &id) in ids.iter().enumerate() {
        let data = &prompt_map[&id];
        let col = depth[idx];
        let row = *col_counts.entry(col).or_insert(0);
        *col_counts.get_mut(&col).unwrap() += 1;

        let output_count = max_output_slot
            .get(&id)
            .map(|&max_slot| (max_slot + 1).min(MAX_SLOTS_PER_NODE))
            .unwrap_or(1);
        let outputs: Vec<ComfySlot> = (0..output_count)
            .map(|slot_idx| {
                let (link_id, data_type) = output_slot_links
                    .get(&(id, slot_idx))
                    .map(|(lid, dt)| (Some(*lid), dt.clone()))
                    .unwrap_or_else(|| (None, "*".to_string()));
                let name = if output_count == 1 {
                    "out".to_string()
                } else {
                    format!("out_{slot_idx}")
                };
                ComfySlot {
                    name,
                    data_type,
                    link_id,
                }
            })
            .collect();

        nodes.push(ComfyNode {
            id,
            node_type: data.class_type.to_string(),
            title: data.title.map(str::to_string),
            pos: [col as f32 * 340.0, row as f32 * 180.0],
            size: [270.0, 120.0],
            color: None,
            bgcolor: None,
            mode: ComfyNodeMode::Active,
            collapsed: false,
            inputs: std::mem::take(&mut node_inputs[idx]),
            outputs,
            params: std::mem::take(&mut node_params[idx]),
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

fn kahn_depths_with_cycle_breaking(
    out_edges: &[Vec<usize>],
    in_degree: &mut [usize],
) -> Vec<usize> {
    let n = out_edges.len();
    let mut depth = vec![0usize; n];
    let mut visited = vec![false; n];
    let mut queue = VecDeque::new();
    let mut remaining = n;

    for i in 0..n {
        if in_degree[i] == 0 {
            visited[i] = true;
            queue.push_back(i);
        }
    }

    while remaining > 0 {
        if queue.is_empty() {
            // Break cycles explicitly: prefer cycle entry nodes (depth > 0), then lowest
            // remaining in-degree, then lowest index for deterministic output.
            if let Some(pick) = (0..n)
                .filter(|&i| !visited[i])
                .min_by_key(|&i| (depth[i] == 0, in_degree[i], i))
            {
                visited[pick] = true;
                queue.push_back(pick);
            } else {
                break;
            }
        }

        while let Some(u) = queue.pop_front() {
            remaining -= 1;
            let next_depth = depth[u] + 1;
            for &v in &out_edges[u] {
                if !visited[v] {
                    if depth[v] < next_depth {
                        depth[v] = next_depth;
                    }
                    in_degree[v] = in_degree[v].saturating_sub(1);
                    if in_degree[v] == 0 {
                        visited[v] = true;
                        queue.push_back(v);
                    }
                }
            }
        }
    }

    depth
}

pub(super) fn nodes_feeding_samplers(workflow: &ComfyWorkflow) -> HashSet<i64> {
    let active_ids: HashSet<i64> = workflow
        .nodes
        .iter()
        .filter(|n| n.mode == ComfyNodeMode::Active)
        .map(|n| n.id)
        .collect();
    let mut parents: HashMap<i64, Vec<i64>> = HashMap::new();
    for link in &workflow.links {
        if active_ids.contains(&link.origin_id) && active_ids.contains(&link.target_id) {
            parents
                .entry(link.target_id)
                .or_default()
                .push(link.origin_id);
        }
    }
    let mut stack: Vec<i64> = workflow
        .nodes
        .iter()
        .filter(|n| {
            let tl = n.node_type.to_ascii_lowercase();
            n.mode == ComfyNodeMode::Active && (tl.contains("sampler") || tl.contains("saveimage"))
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

pub(super) fn infer_canvas_dimensions(workflow: &ComfyWorkflow) -> (f32, f32) {
    for node in &workflow.nodes {
        if node.mode != ComfyNodeMode::Active {
            continue;
        }
        let tl = node.node_type.to_ascii_lowercase();
        if tl.contains("latent") || tl.contains("boundingbox") || tl.contains("layoutprompt") {
            let w = node
                .params
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case("width"))
                .and_then(|p| p.value.parse::<f32>().ok())
                .filter(|v| v.is_finite());
            let h = node
                .params
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case("height"))
                .and_then(|p| p.value.parse::<f32>().ok())
                .filter(|v| v.is_finite());
            if let (Some(w), Some(h)) = (w, h) {
                if w >= 64.0 && h >= 64.0 {
                    return (w, h);
                }
            }
        }
    }
    (1024.0, 1024.0)
}
