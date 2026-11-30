mod bboxes;
mod chunks;
mod colors;
mod layout;
mod parser;
mod prompt_bboxes;
mod prompts;
#[cfg(test)]
mod tests;

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

pub use bboxes::{ComfyBBoxSource, ComfyBoundingBox};
pub use parser::parse_comfy_metadata;

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComfyNodeMode {
    Active,
    Muted,
    Bypassed,
}

impl ComfyNodeMode {
    pub(crate) fn from_raw(mode: i64) -> Self {
        match mode {
            2 => Self::Muted,
            4 => Self::Bypassed,
            _ => Self::Active,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Muted => "Muted",
            Self::Bypassed => "Bypassed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ComfyPromptRole {
    Positive,
    Negative,
    Text,
}

impl ComfyPromptRole {
    pub fn label(self) -> &'static str {
        match self {
            Self::Positive => "Positive",
            Self::Negative => "Negative",
            Self::Text => "Prompt",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComfySlot {
    pub name: String,
    pub data_type: String,
    pub link_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComfyParam {
    pub name: String,
    pub value: String,
    pub is_multiline: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComfyNode {
    pub id: i64,
    pub node_type: String,
    pub title: Option<String>,
    pub pos: [f32; 2],
    pub size: [f32; 2],
    pub color: Option<u32>,
    pub bgcolor: Option<u32>,
    pub mode: ComfyNodeMode,
    pub collapsed: bool,
    pub inputs: Vec<ComfySlot>,
    pub outputs: Vec<ComfySlot>,
    pub params: Vec<ComfyParam>,
    pub prompt_role: Option<ComfyPromptRole>,
}

impl ComfyNode {
    pub fn display_title(&self) -> &str {
        self.title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(&self.node_type)
    }

    pub fn effective_size(&self) -> [f32; 2] {
        let w = if self.size[0].is_finite() {
            self.size[0].clamp(140.0, 1400.0)
        } else {
            240.0
        };
        let h = if self.collapsed {
            34.0
        } else if self.size[1].is_finite() {
            self.size[1].clamp(52.0, 1000.0)
        } else {
            120.0
        };
        [w, h]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComfyLink {
    pub id: i64,
    pub origin_id: i64,
    pub origin_slot: usize,
    pub target_id: i64,
    pub target_slot: usize,
    pub data_type: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComfyGroup {
    pub title: String,
    pub bounds: [f32; 4],
    pub color: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComfyPromptEntry {
    pub node_id: i64,
    pub label: String,
    pub role: ComfyPromptRole,
    pub text: String,
    pub mode: ComfyNodeMode,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComfyWorkflow {
    pub nodes: Vec<ComfyNode>,
    pub links: Vec<ComfyLink>,
    pub groups: Vec<ComfyGroup>,
    pub prompts: Vec<ComfyPromptEntry>,
    pub bbox_sources: Vec<ComfyBBoxSource>,
    pub raw_workflow_json: Option<String>,
    pub raw_prompt_json: Option<String>,
    pub has_layout: bool,
}

impl ComfyWorkflow {
    pub fn node_by_id(&self, id: i64) -> Option<&ComfyNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn bbox_source(&self, node_id: Option<i64>) -> Option<&ComfyBBoxSource> {
        if let Some(id) = node_id {
            if let Some(src) = self.bbox_sources.iter().find(|s| s.node_id == id) {
                return Some(src);
            }
        }
        self.bbox_sources.first()
    }

    pub fn bbox_source_by_node(&self, node_id: i64) -> Option<&ComfyBBoxSource> {
        self.bbox_sources.iter().find(|s| s.node_id == node_id)
    }

    pub fn bounds(&self) -> Option<[f32; 4]> {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for node in &self.nodes {
            let [w, h] = node.effective_size();
            min_x = min_x.min(node.pos[0]);
            min_y = min_y.min(node.pos[1]);
            max_x = max_x.max(node.pos[0] + w);
            max_y = max_y.max(node.pos[1] + h);
        }
        for group in &self.groups {
            min_x = min_x.min(group.bounds[0]);
            min_y = min_y.min(group.bounds[1]);
            max_x = max_x.max(group.bounds[0] + group.bounds[2]);
            max_y = max_y.max(group.bounds[1] + group.bounds[3]);
        }

        let width = max_x - min_x;
        let height = max_y - min_y;
        if min_x.is_finite()
            && min_y.is_finite()
            && max_x.is_finite()
            && max_y.is_finite()
            && width.is_finite()
            && height.is_finite()
            && max_x > min_x
            && max_y > min_y
        {
            Some([min_x, min_y, width, height])
        } else {
            None
        }
    }
}

pub fn read_comfy_workflow_from_path(path: &Path) -> Option<ComfyWorkflow> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);

    let mut magic = [0u8; 12];
    let n = reader.read(&mut magic).ok()?;
    if n < 8 {
        return None;
    }

    let (workflow_raw, prompt_raw) = if &magic[..8] == PNG_SIGNATURE {
        reader.seek(SeekFrom::Start(8)).ok()?;
        chunks::read_png_comfy_chunks(&mut reader)?
    } else if n >= 12 && &magic[..4] == b"RIFF" && &magic[8..12] == b"WEBP" {
        reader.seek(SeekFrom::Start(12)).ok()?;
        chunks::read_webp_comfy_chunks(&mut reader)?
    } else {
        return None;
    };

    parse_comfy_metadata(workflow_raw, prompt_raw)
}
