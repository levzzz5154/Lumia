use std::io::{Read, Seek, SeekFrom};

const MAX_METADATA_CHUNK_BYTES: usize = 16 * 1024 * 1024;

pub(crate) fn read_png_comfy_chunks<R: Read + Seek>(
    reader: &mut R,
) -> Option<(Option<String>, Option<String>)> {
    let mut workflow_raw = None;
    let mut prompt_raw = None;
    let mut header = [0u8; 8];

    while reader.read_exact(&mut header).is_ok() {
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let chunk_type = &header[4..8];

        if chunk_type == b"IEND" {
            break;
        }

        let is_text = chunk_type == b"tEXt" || chunk_type == b"iTXt";
        if !is_text || length > MAX_METADATA_CHUNK_BYTES {
            if reader.seek(SeekFrom::Current(length as i64 + 4)).is_err() {
                break;
            }
            continue;
        }

        let mut data = vec![0u8; length];
        if reader.read_exact(&mut data).is_err() {
            break;
        }
        if reader.seek(SeekFrom::Current(4)).is_err() {
            break;
        }

        let parsed = if chunk_type == b"tEXt" {
            parse_png_text_chunk(&data)
        } else {
            parse_png_itxt_chunk(&data)
        };

        if let Some((key, value)) = parsed {
            match key.as_str() {
                "workflow" => workflow_raw = Some(value),
                "prompt" => prompt_raw = Some(value),
                _ => {}
            }
        }
    }

    if workflow_raw.is_some() || prompt_raw.is_some() {
        Some((workflow_raw, prompt_raw))
    } else {
        None
    }
}

fn parse_png_text_chunk(data: &[u8]) -> Option<(String, String)> {
    let sep = data.iter().position(|&b| b == 0)?;
    let key = String::from_utf8_lossy(&data[..sep]).into_owned();
    let val = String::from_utf8_lossy(&data[sep + 1..]).into_owned();
    Some((key, val))
}

fn parse_png_itxt_chunk(data: &[u8]) -> Option<(String, String)> {
    let sep = data.iter().position(|&b| b == 0)?;
    let key = String::from_utf8_lossy(&data[..sep]).into_owned();
    let rest = data.get(sep + 1..)?;
    if rest.len() < 2 || rest[0] != 0 {
        return None;
    }
    let after_lang = rest.get(2..)?;
    let lang_end = after_lang.iter().position(|&b| b == 0)?;
    let after_trans = after_lang.get(lang_end + 1..)?;
    let trans_end = after_trans.iter().position(|&b| b == 0)?;
    let text_bytes = after_trans.get(trans_end + 1..)?;
    let val = String::from_utf8_lossy(text_bytes).into_owned();
    Some((key, val))
}

pub(crate) fn read_webp_comfy_chunks<R: Read + Seek>(
    reader: &mut R,
) -> Option<(Option<String>, Option<String>)> {
    let mut workflow_raw = None;
    let mut prompt_raw = None;
    let mut header = [0u8; 8];

    while reader.read_exact(&mut header).is_ok() {
        let fourcc = &header[0..4];
        let length = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let padded = length + (length & 1);

        if (fourcc == b"EXIF" || fourcc == b"XMP ") && length <= MAX_METADATA_CHUNK_BYTES {
            let mut data = vec![0u8; length];
            if reader.read_exact(&mut data).is_err() {
                break;
            }
            if padded > length {
                let _ = reader.seek(SeekFrom::Current(1));
            }
            let text = String::from_utf8_lossy(&data);
            if workflow_raw.is_none() {
                workflow_raw = extract_prefixed_json(&text, "Workflow:")
                    .or_else(|| extract_prefixed_json(&text, "workflow:"));
            }
            if prompt_raw.is_none() {
                prompt_raw = extract_prefixed_json(&text, "Prompt:")
                    .or_else(|| extract_prefixed_json(&text, "prompt:"));
            }
        } else if reader.seek(SeekFrom::Current(padded as i64)).is_err() {
            break;
        }
    }

    if workflow_raw.is_some() || prompt_raw.is_some() {
        Some((workflow_raw, prompt_raw))
    } else {
        None
    }
}

fn extract_prefixed_json(haystack: &str, prefix: &str) -> Option<String> {
    let start = haystack.find(prefix)? + prefix.len();
    let rest = haystack[start..].trim_start();
    if !rest.starts_with('{') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, ch) in rest.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else {
            match ch {
                '"' => in_string = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(rest[..=idx].to_string());
                    }
                }
                _ => {}
            }
        }
    }
    None
}
