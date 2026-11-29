mod bboxes;
mod chunks;
mod parser;
mod prompt_bboxes;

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
        let w = self.size[0].clamp(140.0, 1400.0);
        let h = if self.collapsed {
            34.0
        } else {
            self.size[1].clamp(52.0, 1000.0)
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

        if min_x.is_finite() && min_y.is_finite() && max_x > min_x && max_y > min_y {
            Some([min_x, min_y, max_x - min_x, max_y - min_y])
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn make_png_chunk(chunk_type: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + data.len());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(chunk_type);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0, 0, 0, 0]);
        out
    }

    #[test]
    fn parses_workflow_and_merges_prompt_params() {
        let workflow_json = r##"{
            "nodes": [
                {
                    "id": 11,
                    "type": "CLIPTextEncode",
                    "title": "CLIP Text Encode (Positive Prompt)",
                    "pos": [100, 200],
                    "size": [400, 160],
                    "mode": 0,
                    "inputs": [{"name": "clip", "type": "CLIP", "link": 1}],
                    "outputs": [{"name": "CONDITIONING", "type": "CONDITIONING", "links": [2]}],
                    "widgets_values": ["masterpiece, 1girl, blue sky"]
                },
                {
                    "id": 12,
                    "type": "CLIPTextEncode",
                    "title": "Negative",
                    "pos": {"0": 100, "1": 400},
                    "size": {"0": 400, "1": 100},
                    "mode": 4,
                    "inputs": [],
                    "outputs": [],
                    "widgets_values": ["worst quality, blurry"]
                },
                {
                    "id": 13,
                    "type": "UNETLoader",
                    "pos": [-200, 200],
                    "size": [260, 80],
                    "mode": 0,
                    "widgets_values": ["anima-base-v1.0.safetensors"]
                }
            ],
            "links": [[2, 11, 0, 20, 0, "CONDITIONING"]],
            "groups": [{"title": "Prompts", "bounding": [80, 160, 440, 360], "color": "#3f789e"}]
        }"##;
        let prompt_json = r#"{
            "11": {"class_type": "CLIPTextEncode", "inputs": {"clip": ["45", 0], "text": "masterpiece, 1girl, blue sky"}},
            "13": {"class_type": "UNETLoader", "inputs": {"unet_name": "anima-base-v1.0.safetensors"}}
        }"#;

        let wf = parse_comfy_metadata(
            Some(workflow_json.to_string()),
            Some(prompt_json.to_string()),
        )
        .expect("workflow should parse");

        assert_eq!(wf.nodes.len(), 3);
        assert_eq!(wf.groups.len(), 1);
        assert_eq!(wf.groups[0].color, Some(0x3f789e));
        assert_eq!(wf.node_by_id(11).unwrap().params[0].name, "text");
        assert_eq!(wf.node_by_id(12).unwrap().mode, ComfyNodeMode::Bypassed);
        assert_eq!(wf.prompts.len(), 2);
        assert_eq!(wf.prompts[0].role, ComfyPromptRole::Positive);
        assert_eq!(wf.prompts[1].role, ComfyPromptRole::Negative);
    }

    #[test]
    fn scans_png_text_chunks_skipping_idat() {
        let mut png = Vec::new();
        png.extend_from_slice(&make_png_chunk(b"IHDR", &[0u8; 13]));
        png.extend_from_slice(&make_png_chunk(b"IDAT", &[0xAA; 1024]));
        let mut text_payload = b"workflow\0".to_vec();
        text_payload.extend_from_slice(
            br#"{"nodes":[{"id":1,"type":"SaveImage","pos":[0,0],"size":[200,100]}]}"#,
        );
        png.extend_from_slice(&make_png_chunk(b"tEXt", &text_payload));
        png.extend_from_slice(&make_png_chunk(b"IEND", &[]));

        let mut cursor = Cursor::new(png);
        let (wf_raw, prompt_raw) =
            chunks::read_png_comfy_chunks(&mut cursor).expect("should find chunk");
        assert!(wf_raw.is_some());
        assert!(prompt_raw.is_none());
        let wf = parse_comfy_metadata(wf_raw, prompt_raw).expect("should parse");
        assert_eq!(wf.nodes.len(), 1);
    }

    #[test]
    fn extracts_uc_and_editor_state_bounding_boxes() {
        let prompt_uc = r##"{
            "52": {
                "class_type": "UC_CreateBoundingBoxes",
                "inputs": {
                    "width": 1024,
                    "height": 1024,
                    "box_data": "{\"version\":1,\"boxes\":[{\"x\":0.05,\"y\":0.03,\"w\":0.44,\"h\":0.74,\"type\":\"obj\",\"desc\":\"hakurei reimu\",\"outline_color\":\"#9c3a3a\",\"included\":true},{\"x\":0.1,\"y\":0.1,\"w\":0.2,\"h\":0.2,\"desc\":\"excluded\",\"included\":false}]}"
                }
            }
        }"##;
        let wf = parse_comfy_metadata(None, Some(prompt_uc.to_string())).unwrap();
        assert_eq!(wf.bbox_sources.len(), 1);
        assert_eq!(wf.bbox_sources[0].boxes.len(), 1);
        assert_eq!(wf.bbox_sources[0].boxes[0].label, "hakurei reimu");
        assert_eq!(wf.bbox_sources[0].boxes[0].color, Some(0x9c3a3a));
        assert!((wf.bbox_sources[0].boxes[0].x - 0.05).abs() < 1e-4);

        let prompt_ed = r#"{
            "27": {
                "class_type": "CreateBoundingBoxes",
                "inputs": {
                    "width": 1024,
                    "height": 1024,
                    "editor_state": [{"x": 64, "y": 64, "width": 512, "height": 512, "metadata": {"type": "obj", "desc": "marisa"}}]
                }
            }
        }"#;
        let wf2 = parse_comfy_metadata(None, Some(prompt_ed.to_string())).unwrap();
        assert_eq!(wf2.bbox_sources.len(), 1);
        assert_eq!(wf2.bbox_sources[0].boxes[0].label, "marisa");
        assert!((wf2.bbox_sources[0].boxes[0].w - 0.5).abs() < 1e-4);

        let prompt_moss = r##"{
            "6": {"class_type": "EmptyFlux2LatentImage", "inputs": {"width": 1920, "height": 1072}},
            "65": {
                "class_type": "PrimitiveStringMultiline",
                "inputs": {
                    "value": "{\"items\":[{\"label\":\"character\",\"caption\":\"Sumireko Usami\",\"bbox\":[-536,-960,0,0]}],\"bbox_coord_space\":\"abs_centralized\",\"bbox_format\":\"yxyx\"}"
                }
            }
        }"##;
        let wf3 = parse_comfy_metadata(None, Some(prompt_moss.to_string())).unwrap();
        assert_eq!(wf3.bbox_sources.len(), 1);
        let b = &wf3.bbox_sources[0].boxes[0];
        assert_eq!(b.label, "Sumireko Usami");
        assert!(b.x.abs() < 1e-3 && b.y.abs() < 1e-3);
        assert!((b.w - 0.5).abs() < 1e-3 && (b.h - 0.5).abs() < 1e-3);
    }
}
