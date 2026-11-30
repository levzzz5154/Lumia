use std::io::{Cursor, Write};

use flate2::write::ZlibEncoder;
use flate2::Compression;

use super::colors::parse_hex_color;
use super::prompt_bboxes::extract_prompt_text_bboxes;
use super::*;

fn make_png_chunk(chunk_type: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + data.len());
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    out.extend_from_slice(&[0, 0, 0, 0]);
    out
}

fn make_webp_chunk(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + data.len() + 1);
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    out
}

fn zlib_compress(input: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(input).unwrap();
    enc.finish().unwrap()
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

#[test]
fn parse_hex_color_handles_multibyte_utf8_without_panicking() {
    assert_eq!(parse_hex_color("#你"), None);
    assert_eq!(parse_hex_color("#+12"), None);
    assert_eq!(parse_hex_color("#abc"), Some(0xaabbcc));
    assert_eq!(parse_hex_color("#3f789e"), Some(0x3f789e));
}

#[test]
fn prompt_text_bboxes_multibyte_cjk_lookback_does_not_panic() {
    let prefix = "你".repeat(300); // 900 bytes (> 600) of 3-byte UTF-8 chars
    let text = format!("{prefix}\"caption\":\"测试对象\", \"bbox\":[100, 100, 500, 500]");
    let mut out = Vec::new();
    extract_prompt_text_bboxes(1, true, &text, 1000.0, 1000.0, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].label, "测试对象");
    assert!((out[0].x - 0.1).abs() < 1e-3);
    assert!((out[0].w - 0.4).abs() < 1e-3);
}

#[test]
fn extreme_float_coords_are_rejected_and_bounds_never_returns_infinity() {
    let workflow_json = r#"{
        "nodes": [
            {"id": 1, "type": "SaveImage", "pos": [1e40, 0], "size": [1e40, 100]},
            {"id": 2, "type": "KSampler", "pos": [100, 200], "size": [300, 150]}
        ],
        "groups": [
            {"title": "Huge", "bounding": [0, 0, 1e40, 100]}
        ]
    }"#;
    let wf = parse_comfy_metadata(Some(workflow_json.to_string()), None).unwrap();
    assert_eq!(wf.nodes[0].pos, [0.0, 0.0]);
    assert_eq!(wf.nodes[0].size, [240.0, 120.0]);
    assert!(wf.groups.is_empty());
    let bounds = wf.bounds().expect("valid bounds");
    assert!(bounds.iter().all(|v| v.is_finite()));

    let mut inf_wf = wf;
    inf_wf.nodes[0].pos = [f32::INFINITY, 0.0];
    assert!(inf_wf.bounds().is_none());
}

#[test]
fn prompt_only_layout_handles_deep_chain_and_cycles_with_slot_links() {
    let mut chain = serde_json::Map::new();
    chain.insert(
        "1".into(),
        serde_json::json!({"class_type": "Loader", "inputs": {}}),
    );
    for id in 2..=40 {
        chain.insert(
            id.to_string(),
            serde_json::json!({
                "class_type": "Step",
                "inputs": {"prev": [(id - 1).to_string(), 0]}
            }),
        );
    }
    let wf = parse_comfy_metadata(None, Some(serde_json::Value::Object(chain).to_string()))
        .expect("40-node chain parses");
    assert_eq!(wf.nodes.len(), 40);
    for id in 2..=40 {
        let prev_x = wf.node_by_id(id - 1).unwrap().pos[0];
        let curr_x = wf.node_by_id(id).unwrap().pos[0];
        assert!(
            curr_x > prev_x,
            "node {id} should be strictly right of {}",
            id - 1
        );
    }

    let cycle_and_slots = r#"{
        "1": {"class_type": "A", "inputs": {"back": ["3", 2]}},
        "2": {"class_type": "B", "inputs": {"in_a": ["1", 0]}},
        "3": {"class_type": "C", "inputs": {"in_b": ["2", 1]}}
    }"#;
    let wf_cycle = parse_comfy_metadata(None, Some(cycle_and_slots.to_string())).unwrap();
    assert_eq!(wf_cycle.nodes.len(), 3);
    assert_eq!(wf_cycle.node_by_id(3).unwrap().outputs.len(), 3);
    assert!(wf_cycle.node_by_id(3).unwrap().outputs[2].link_id.is_some());
    assert!(wf_cycle.node_by_id(1).unwrap().inputs[0].link_id.is_some());
    assert!(wf_cycle.node_by_id(1).unwrap().pos[0] < wf_cycle.node_by_id(2).unwrap().pos[0]);
    assert!(wf_cycle.node_by_id(2).unwrap().pos[0] < wf_cycle.node_by_id(3).unwrap().pos[0]);
}

#[test]
fn empty_workflow_nodes_falls_back_to_prompt_graph() {
    let prompt_json = r#"{
        "1": {"class_type": "CLIPTextEncode", "inputs": {"text": "sunrise over mountains"}}
    }"#;
    for empty_wf in [r#"{"nodes": []}"#, r#"{}"#] {
        let wf = parse_comfy_metadata(Some(empty_wf.to_string()), Some(prompt_json.to_string()))
            .expect("should fall back to prompt graph");
        assert!(!wf.has_layout);
        assert_eq!(wf.nodes.len(), 1);
        assert_eq!(wf.prompts.len(), 1);
    }
}

#[test]
fn reads_compressed_png_ztxt_and_itxt_chunks() {
    let wf_body = br#"{"nodes":[{"id":1,"type":"SaveImage","pos":[0,0],"size":[200,100]}]}"#;
    let prompt_body = br#"{"1":{"class_type":"SaveImage","inputs":{}}}"#;

    let mut ztxt = b"workflow\0".to_vec();
    ztxt.push(0); // zlib compression method
    ztxt.extend_from_slice(&zlib_compress(wf_body));

    let mut itxt = b"prompt\0".to_vec();
    itxt.push(1); // compression_flag = compressed
    itxt.push(0); // compression_method = zlib
    itxt.push(0); // empty language tag
    itxt.push(0); // empty translated keyword
    itxt.extend_from_slice(&zlib_compress(prompt_body));

    let mut png = Vec::new();
    png.extend_from_slice(&make_png_chunk(b"IHDR", &[0u8; 13]));
    png.extend_from_slice(&make_png_chunk(b"zTXt", &ztxt));
    png.extend_from_slice(&make_png_chunk(b"iTXt", &itxt));
    png.extend_from_slice(&make_png_chunk(b"IEND", &[]));

    let mut cursor = Cursor::new(png);
    let (wf_raw, prompt_raw) =
        chunks::read_png_comfy_chunks(&mut cursor).expect("compressed chunks should extract");
    assert_eq!(
        wf_raw.as_deref(),
        Some(std::str::from_utf8(wf_body).unwrap())
    );
    assert_eq!(
        prompt_raw.as_deref(),
        Some(std::str::from_utf8(prompt_body).unwrap())
    );
}

#[test]
fn webp_extracts_later_occurrence_and_ignores_prompt_inside_workflow() {
    let payload = concat!(
        "Note: Workflow: v2 preview; ",
        r#"Workflow: {"nodes":[{"id":1,"type":"CLIPTextEncode","pos":[0,0],"size":[200,100],"widgets_values":["Prompt: {\"99\":{\"class_type\":\"Fake\",\"inputs\":{}}}"]}]} "#,
        "Extra Prompt: not json yet ",
        r#"Prompt: {"1":{"class_type":"CLIPTextEncode","inputs":{"text":"real prompt"}}}"#,
    );
    let webp_chunks = make_webp_chunk(b"EXIF", payload.as_bytes());
    let mut cursor = Cursor::new(webp_chunks);
    let (wf_raw, prompt_raw) =
        chunks::read_webp_comfy_chunks(&mut cursor).expect("should parse webp");
    let wf = parse_comfy_metadata(wf_raw, prompt_raw).expect("should build workflow");
    assert_eq!(wf.node_by_id(1).unwrap().params[0].value, "real prompt");
    assert!(wf.node_by_id(99).is_none());
}

#[test]
fn bbox_clamping_non_centralized_negative_and_muted_filtering() {
    let workflow_json = r##"{
        "nodes": [
            {
                "id": 1,
                "type": "EmptyLatentImage",
                "pos": [0, 0],
                "size": [200, 100],
                "mode": 2,
                "widgets_values": [512, 512]
            },
            {
                "id": 2,
                "type": "EmptyLatentImage",
                "pos": [0, 150],
                "size": [200, 100],
                "mode": 0,
                "widgets_values": [1000, 1000]
            },
            {
                "id": 3,
                "type": "UC_CreateBoundingBoxes",
                "pos": [300, 0],
                "size": [200, 100],
                "mode": 0
            },
            {
                "id": 4,
                "type": "Reroute",
                "pos": [600, 0],
                "size": [150, 60],
                "mode": 4
            },
            {
                "id": 5,
                "type": "KSampler",
                "pos": [900, 0],
                "size": [200, 100],
                "mode": 0
            },
            {
                "id": 6,
                "type": "PrimitiveStringMultiline",
                "pos": [300, 200],
                "size": [200, 100],
                "mode": 0
            }
        ],
        "links": [
            [1, 3, 0, 4, 0, "BOX"],
            [2, 4, 0, 5, 0, "BOX"]
        ]
    }"##;
    let prompt_json = r##"{
        "1": {"class_type": "EmptyLatentImage", "inputs": {"width": 512, "height": 512}},
        "2": {"class_type": "EmptyLatentImage", "inputs": {"width": 1000, "height": 1000}},
        "3": {
            "class_type": "UC_CreateBoundingBoxes",
            "inputs": {
                "box_data": "{\"boxes\":[{\"x\":0.8,\"y\":0.75,\"w\":0.5,\"h\":0.6,\"desc\":\"overhang\"},{\"x\":-0.1,\"y\":0.2,\"w\":0.4,\"h\":0.5,\"desc\":\"left-clip\"}]}"
            }
        },
        "6": {
            "class_type": "PrimitiveStringMultiline",
            "inputs": {
                "value": "{\"items\":[{\"caption\":\"slight-neg\",\"bbox\":[-10, 100, 500, 600]},{\"caption\":\"centered-norm\",\"bbox\":[-0.4,-0.3,0.2,0.3]}]}"
            }
        }
    }"##;

    let wf = parse_comfy_metadata(
        Some(workflow_json.to_string()),
        Some(prompt_json.to_string()),
    )
    .unwrap();
    let uc_src = wf.bbox_source_by_node(3).expect("UC bbox source");
    assert!(
        !uc_src.feeds_sampler,
        "bypassed intermediary breaks sampler feed"
    );
    for b in &uc_src.boxes {
        assert!(b.x >= 0.0 && b.y >= 0.0);
        assert!(b.x + b.w <= 1.0 + 1e-6, "x+w={} exceeds 1.0", b.x + b.w);
        assert!(b.y + b.h <= 1.0 + 1e-6, "y+h={} exceeds 1.0", b.y + b.h);
    }
    assert!((uc_src.boxes[0].w - 0.2).abs() < 1e-4);
    assert!((uc_src.boxes[1].x - 0.0).abs() < 1e-4);
    assert!((uc_src.boxes[1].w - 0.3).abs() < 1e-4);

    let prompt_src = wf.bbox_source_by_node(6).expect("prompt bbox source");
    assert_eq!(prompt_src.boxes.len(), 2);
    let b = &prompt_src.boxes[0];
    // Muted 512x512 latent is skipped; active 1000x1000 is used.
    // Slightly negative xyxy [-10, 100, 500, 600] clips to [0, 0.1, 0.5, 0.5], NOT +50%.
    assert!(b.x.abs() < 1e-4 && (b.y - 0.1).abs() < 1e-4);
    assert!((b.w - 0.5).abs() < 1e-4 && (b.h - 0.5).abs() < 1e-4);
    let centered = &prompt_src.boxes[1];
    assert!((centered.x - 0.1).abs() < 1e-4 && (centered.y - 0.2).abs() < 1e-4);
    assert!((centered.w - 0.6).abs() < 1e-4 && (centered.h - 0.6).abs() < 1e-4);
}

#[test]
fn malformed_chunk_headers_and_nonfinite_prompt_bboxes_do_not_panic_or_oom() {
    // Truncated PNG tEXt chunk claiming 16 MiB length in a tiny buffer.
    let mut bad_png = Vec::new();
    bad_png.extend_from_slice(&(16 * 1024 * 1024u32).to_be_bytes());
    bad_png.extend_from_slice(b"tEXtworkflow\0{}");
    assert!(chunks::read_png_comfy_chunks(&mut Cursor::new(bad_png)).is_none());

    // WebP chunk claiming u32::MAX length (tests u64 checked_add padding).
    let mut bad_webp = Vec::new();
    bad_webp.extend_from_slice(b"EXIF");
    bad_webp.extend_from_slice(&u32::MAX.to_le_bytes());
    bad_webp.extend_from_slice(b"Workflow:{}");
    assert!(chunks::read_webp_comfy_chunks(&mut Cursor::new(bad_webp)).is_none());

    // NaN / inf in brace-stripped prompt bbox text must be rejected.
    let mut out = Vec::new();
    extract_prompt_text_bboxes(
        1,
        true,
        r#""bbox":[NaN, 0, 100, 100] "bbox":[inf, 0, 100, 100]"#,
        1024.0,
        1024.0,
        &mut out,
    );
    assert!(out.is_empty());
}
