use serde_json::Value;

use super::bboxes::MAX_BOXES_PER_SOURCE;
use super::colors::{parse_hex_color, parse_hex_palette};
use super::ComfyBoundingBox;

pub(super) fn extract_prompt_text_bboxes(
    node_id: i64,
    active: bool,
    text: &str,
    canvas_w: f32,
    canvas_h: f32,
    out: &mut Vec<ComfyBoundingBox>,
) {
    // Fast path: valid JSON with `"items"` / `"objects"` / `"elements"` / `"regions"` array.
    if let Ok(parsed) = serde_json::from_str::<Value>(text) {
        let coord_space = parsed
            .get("bbox_coord_space")
            .and_then(Value::as_str)
            .unwrap_or("");
        let bbox_format = parsed
            .get("bbox_format")
            .and_then(Value::as_str)
            .unwrap_or("xyxy");
        let is_centralized = coord_space.eq_ignore_ascii_case("abs_centralized")
            || coord_space.to_ascii_lowercase().contains("central");
        let is_yxyx = bbox_format.eq_ignore_ascii_case("yxyx");

        if let Some(obj) = parsed.as_object() {
            for (_, val) in obj {
                let Some(arr) = val.as_array() else { continue };
                for (idx, item) in arr.iter().enumerate() {
                    if out.len() >= MAX_BOXES_PER_SOURCE {
                        break;
                    }
                    let Some(item_obj) = item.as_object() else {
                        continue;
                    };
                    let Some(coords) = item_obj.get("bbox").and_then(parse_f32_quad) else {
                        continue;
                    };
                    if let Some((x, y, w, h)) =
                        normalize_quad(coords, is_yxyx, is_centralized, canvas_w, canvas_h)
                    {
                        let caption = item_obj
                            .get("caption")
                            .or_else(|| item_obj.get("desc"))
                            .or_else(|| item_obj.get("text"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        let kind = item_obj
                            .get("label")
                            .or_else(|| item_obj.get("type"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let label = if !caption.is_empty() {
                            caption.to_string()
                        } else if let Some(k) = kind.as_deref() {
                            format!("{k} {}", idx + 1)
                        } else {
                            format!("Box {}", idx + 1)
                        };
                        let palette = parse_hex_palette(item_obj.get("palette"));
                        let color = item_obj
                            .get("outline_color")
                            .or_else(|| item_obj.get("color"))
                            .and_then(Value::as_str)
                            .and_then(parse_hex_color)
                            .or_else(|| palette.first().copied());
                        out.push(ComfyBoundingBox {
                            node_id,
                            x,
                            y,
                            w,
                            h,
                            label,
                            kind,
                            color,
                            palette,
                            active,
                        });
                    }
                }
                if !out.is_empty() {
                    return;
                }
            }
        }
    }

    // Fallback for brace-stripped prompt text (e.g. CLIPTextEncode with `{}` removed).
    let lower = text.to_ascii_lowercase();
    let is_centralized = lower.contains("abs_centralized") || lower.contains("centralized");
    let is_yxyx = lower.contains("\"yxyx\"");
    let mut search_from = 0usize;
    let mut idx = 0usize;
    while out.len() < MAX_BOXES_PER_SOURCE {
        let Some(rel) = text[search_from..].find("\"bbox\"") else {
            break;
        };
        let pos = search_from + rel;
        let after = &text[pos + 6..];
        let Some(open) = after.find('[') else { break };
        let Some(close) = after[open + 1..].find(']') else {
            break;
        };
        let inner = &after[open + 1..open + 1 + close];
        let nums: Vec<f32> = inner
            .split(',')
            .filter_map(|s| s.trim().parse::<f32>().ok().filter(|v| v.is_finite()))
            .collect();
        if nums.len() == 4 {
            let coords = [nums[0], nums[1], nums[2], nums[3]];
            if let Some((x, y, w, h)) =
                normalize_quad(coords, is_yxyx, is_centralized, canvas_w, canvas_h)
            {
                let lookback_start = text.floor_char_boundary(pos.saturating_sub(600));
                let lookback = &text[lookback_start..pos];
                let caption = extract_last_json_string_field(lookback, "\"caption\"")
                    .or_else(|| extract_last_json_string_field(lookback, "\"desc\""))
                    .unwrap_or_else(|| format!("Box {}", idx + 1));
                let kind = extract_last_json_string_field(lookback, "\"label\"");
                out.push(ComfyBoundingBox {
                    node_id,
                    x,
                    y,
                    w,
                    h,
                    label: caption,
                    kind,
                    color: None,
                    palette: Vec::new(),
                    active,
                });
                idx += 1;
            }
        }
        search_from = pos + 6 + open + 1 + close + 1;
    }
}

fn normalize_quad(
    coords: [f32; 4],
    is_yxyx: bool,
    is_centralized: bool,
    canvas_w: f32,
    canvas_h: f32,
) -> Option<(f32, f32, f32, f32)> {
    if !coords.iter().all(|v| v.is_finite()) || !canvas_w.is_finite() || !canvas_h.is_finite() {
        return None;
    }
    let (mut x1, mut y1, mut x2, mut y2) = if is_yxyx {
        (coords[1], coords[0], coords[3], coords[2])
    } else {
        (coords[0], coords[1], coords[2], coords[3])
    };
    let cw = canvas_w.max(1.0);
    let ch = canvas_h.max(1.0);
    let is_pixel_scale = x1.abs() > 1.0 || y1.abs() > 1.0 || x2.abs() > 1.0 || y2.abs() > 1.0;

    if is_centralized {
        if is_pixel_scale {
            x1 = (x1 + cw * 0.5) / cw;
            x2 = (x2 + cw * 0.5) / cw;
            y1 = (y1 + ch * 0.5) / ch;
            y2 = (y2 + ch * 0.5) / ch;
        } else {
            x1 += 0.5;
            x2 += 0.5;
            y1 += 0.5;
            y2 += 0.5;
        }
    } else if is_pixel_scale {
        x1 /= cw;
        x2 /= cw;
        y1 /= ch;
        y2 /= ch;
    } else {
        let min_c = x1.min(y1).min(x2).min(y2);
        let max_c = x1.max(y1).max(x2).max(y2);
        // Only treat unflagged normalized quads as centered around [-0.5, 0.5] when
        // they have substantial negative coordinates and remain within [-0.55, 0.55].
        if (-0.55..-0.1).contains(&min_c) && max_c <= 0.55 {
            x1 += 0.5;
            x2 += 0.5;
            y1 += 0.5;
            y2 += 0.5;
        }
    }

    let left = x1.min(x2).clamp(0.0, 1.0);
    let top = y1.min(y2).clamp(0.0, 1.0);
    let right = x1.max(x2).clamp(0.0, 1.0);
    let bottom = y1.max(y2).clamp(0.0, 1.0);
    let w = right - left;
    let h = bottom - top;
    (w > 0.002 && h > 0.002).then_some((left, top, w, h))
}

fn extract_last_json_string_field(slice: &str, key: &str) -> Option<String> {
    let idx = slice.rfind(key)?;
    let rest = slice[idx + key.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return (!out.trim().is_empty()).then(|| out.trim().to_string());
        } else {
            out.push(ch);
        }
    }
    None
}

fn parse_f32_quad(val: &Value) -> Option<[f32; 4]> {
    let arr = val.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    let quad = [
        arr[0].as_f64()? as f32,
        arr[1].as_f64()? as f32,
        arr[2].as_f64()? as f32,
        arr[3].as_f64()? as f32,
    ];
    quad.iter().all(|v| v.is_finite()).then_some(quad)
}
