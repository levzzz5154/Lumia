use std::collections::{HashMap, HashSet};

use super::{ComfyNodeMode, ComfyPromptEntry, ComfyPromptRole, ComfyWorkflow};

pub(super) fn classify_prompts(workflow: &mut ComfyWorkflow) {
    let node_index: HashMap<i64, usize> = workflow
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id, i))
        .collect();

    let mut inferred_roles: HashMap<i64, ComfyPromptRole> = HashMap::new();
    for link in &workflow.links {
        if let Some(&target_idx) = node_index.get(&link.target_id) {
            if let Some(slot) = workflow.nodes[target_idx].inputs.get(link.target_slot) {
                let name = slot.name.to_ascii_lowercase();
                if name.contains("negative") {
                    inferred_roles.insert(link.origin_id, ComfyPromptRole::Negative);
                } else if name.contains("positive") {
                    inferred_roles
                        .entry(link.origin_id)
                        .or_insert(ComfyPromptRole::Positive);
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
            let qualifies = (is_prompt_type && is_text_param && trimmed.len() >= 3)
                || (trimmed.len() >= 24 && (trimmed.contains(' ') || trimmed.contains(',')));
            if qualifies && best_text.is_none_or(|prev| trimmed.len() > prev.len()) {
                best_text = Some(trimmed);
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
        ".safetensors",
        ".ckpt",
        ".pt",
        ".pth",
        ".bin",
        ".gguf",
        ".onnx",
        ".sft",
        ".png",
        ".jpg",
        ".jpeg",
        ".webp",
        ".mp4",
        ".json",
        ".yaml",
        ".yml",
    ];
    !s.contains('\n') && !s.contains(',') && EXTS.iter().any(|ext| lower.ends_with(ext))
}
