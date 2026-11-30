use std::io::{Read, Seek, SeekFrom};

use flate2::read::ZlibDecoder;

const MAX_METADATA_CHUNK_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOTAL_METADATA_BYTES: usize = 32 * 1024 * 1024;
const MAX_CHUNKS_SCANNED: usize = 4096;
const INITIAL_READ_CAPACITY: usize = 64 * 1024;

pub(crate) fn read_png_comfy_chunks<R: Read + Seek>(
    reader: &mut R,
) -> Option<(Option<String>, Option<String>)> {
    let total_len = stream_total_len(reader)?;
    let mut workflow_raw = None;
    let mut prompt_raw = None;
    let mut header = [0u8; 8];
    let mut chunks_scanned = 0usize;
    let mut total_metadata_bytes = 0usize;

    while chunks_scanned < MAX_CHUNKS_SCANNED && reader.read_exact(&mut header).is_ok() {
        chunks_scanned += 1;
        let length = u64::from(u32::from_be_bytes([
            header[0], header[1], header[2], header[3],
        ]));
        let chunk_type = &header[4..8];

        if chunk_type == b"IEND" {
            break;
        }

        let Some(cur_pos) = reader.stream_position().ok() else {
            break;
        };
        let Some(chunk_end_with_crc) = cur_pos.checked_add(length).and_then(|v| v.checked_add(4))
        else {
            break;
        };
        if chunk_end_with_crc > total_len {
            break;
        }

        let is_text = chunk_type == b"tEXt" || chunk_type == b"zTXt" || chunk_type == b"iTXt";
        let remaining_budget = MAX_TOTAL_METADATA_BYTES.saturating_sub(total_metadata_bytes);
        let length_usize = usize::try_from(length).ok();
        let can_read = is_text
            && length_usize
                .is_some_and(|len| len <= MAX_METADATA_CHUNK_BYTES && len <= remaining_budget);

        if !can_read {
            if !seek_forward_bounded(reader, cur_pos, length.saturating_add(4), total_len) {
                break;
            }
            continue;
        }

        let len = length_usize.unwrap_or(0);
        let Some(data) = read_exact_bounded(reader, len) else {
            break;
        };
        total_metadata_bytes = total_metadata_bytes.saturating_add(data.len());
        if reader.seek(SeekFrom::Current(4)).is_err() {
            break;
        }

        let max_decompressed = MAX_METADATA_CHUNK_BYTES
            .min(MAX_TOTAL_METADATA_BYTES.saturating_sub(total_metadata_bytes));
        let parsed = match chunk_type {
            b"tEXt" => parse_png_text_chunk(&data),
            b"zTXt" => parse_png_ztxt_chunk(&data, max_decompressed),
            b"iTXt" => parse_png_itxt_chunk(&data, max_decompressed),
            _ => None,
        };

        if let Some((key, value, decompressed_bytes)) = parsed {
            total_metadata_bytes = total_metadata_bytes.saturating_add(decompressed_bytes);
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

fn parse_png_text_chunk(data: &[u8]) -> Option<(String, String, usize)> {
    let sep = data.iter().position(|&b| b == 0)?;
    let key = String::from_utf8_lossy(&data[..sep]).into_owned();
    let val = String::from_utf8_lossy(&data[sep + 1..]).into_owned();
    Some((key, val, 0))
}

fn parse_png_ztxt_chunk(data: &[u8], max_decompressed: usize) -> Option<(String, String, usize)> {
    let sep = data.iter().position(|&b| b == 0)?;
    let key = String::from_utf8_lossy(&data[..sep]).into_owned();
    if !is_comfy_key(&key) {
        return None;
    }
    let rest = data.get(sep + 1..)?;
    if rest.is_empty() || rest[0] != 0 {
        return None;
    }
    let decompressed = decompress_zlib_bounded(&rest[1..], max_decompressed)?;
    let decompressed_len = decompressed.len();
    let val = String::from_utf8_lossy(&decompressed).into_owned();
    Some((key, val, decompressed_len))
}

fn parse_png_itxt_chunk(data: &[u8], max_decompressed: usize) -> Option<(String, String, usize)> {
    let sep = data.iter().position(|&b| b == 0)?;
    let key = String::from_utf8_lossy(&data[..sep]).into_owned();
    let rest = data.get(sep + 1..)?;
    if rest.len() < 2 {
        return None;
    }
    let compression_flag = rest[0];
    let compression_method = rest[1];
    if compression_flag > 1 || (compression_flag == 1 && compression_method != 0) {
        return None;
    }
    let after_lang = rest.get(2..)?;
    let lang_end = after_lang.iter().position(|&b| b == 0)?;
    let after_trans = after_lang.get(lang_end + 1..)?;
    let trans_end = after_trans.iter().position(|&b| b == 0)?;
    let text_bytes = after_trans.get(trans_end + 1..)?;

    if compression_flag == 1 {
        if !is_comfy_key(&key) {
            return None;
        }
        let decompressed = decompress_zlib_bounded(text_bytes, max_decompressed)?;
        let decompressed_len = decompressed.len();
        let val = String::from_utf8_lossy(&decompressed).into_owned();
        Some((key, val, decompressed_len))
    } else {
        let val = String::from_utf8_lossy(text_bytes).into_owned();
        Some((key, val, 0))
    }
}

fn is_comfy_key(key: &str) -> bool {
    matches!(key, "workflow" | "prompt")
}

fn decompress_zlib_bounded(compressed: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    if max_bytes == 0 {
        return None;
    }
    let cap = max_bytes.min(MAX_METADATA_CHUNK_BYTES);
    let decoder = ZlibDecoder::new(compressed);
    let mut out = Vec::new();
    let limit = (cap as u64).saturating_add(1);
    decoder.take(limit).read_to_end(&mut out).ok()?;
    if out.len() > cap {
        return None;
    }
    Some(out)
}

pub(crate) fn read_webp_comfy_chunks<R: Read + Seek>(
    reader: &mut R,
) -> Option<(Option<String>, Option<String>)> {
    let total_len = stream_total_len(reader)?;
    let mut workflow_raw = None;
    let mut prompt_raw = None;
    let mut header = [0u8; 8];
    let mut chunks_scanned = 0usize;
    let mut total_metadata_bytes = 0usize;

    while chunks_scanned < MAX_CHUNKS_SCANNED && reader.read_exact(&mut header).is_ok() {
        chunks_scanned += 1;
        let fourcc = &header[0..4];
        let length = u64::from(u32::from_le_bytes([
            header[4], header[5], header[6], header[7],
        ]));
        let Some(padded) = length.checked_add(length & 1) else {
            break;
        };
        let Some(cur_pos) = reader.stream_position().ok() else {
            break;
        };
        let Some(chunk_end) = cur_pos.checked_add(length) else {
            break;
        };
        if chunk_end > total_len {
            break;
        }

        let is_meta = fourcc == b"EXIF" || fourcc == b"XMP ";
        let remaining_budget = MAX_TOTAL_METADATA_BYTES.saturating_sub(total_metadata_bytes);
        let length_usize = usize::try_from(length).ok();
        let can_read = is_meta
            && length_usize
                .is_some_and(|len| len <= MAX_METADATA_CHUNK_BYTES && len <= remaining_budget);

        if can_read {
            let len = length_usize.unwrap_or(0);
            let Some(data) = read_exact_bounded(reader, len) else {
                break;
            };
            total_metadata_bytes = total_metadata_bytes.saturating_add(data.len());
            if padded > length && cur_pos.checked_add(padded).is_some_and(|e| e <= total_len) {
                let _ = reader.seek(SeekFrom::Current(1));
            }
            let text = String::from_utf8_lossy(&data);
            let mut excluded_spans = Vec::new();
            if workflow_raw.is_none() {
                if let Some((json, span)) = extract_prefixed_json_span(&text, "Workflow:", &[])
                    .or_else(|| extract_prefixed_json_span(&text, "workflow:", &[]))
                {
                    excluded_spans.push(span);
                    workflow_raw = Some(json);
                }
            }
            if prompt_raw.is_none() {
                if let Some((json, _)) =
                    extract_prefixed_json_span(&text, "Prompt:", &excluded_spans)
                        .or_else(|| extract_prefixed_json_span(&text, "prompt:", &excluded_spans))
                {
                    prompt_raw = Some(json);
                }
            }
        } else if !seek_forward_bounded(reader, cur_pos, padded, total_len) {
            break;
        }
    }

    if workflow_raw.is_some() || prompt_raw.is_some() {
        Some((workflow_raw, prompt_raw))
    } else {
        None
    }
}

fn stream_total_len<R: Seek>(reader: &mut R) -> Option<u64> {
    let cur = reader.stream_position().ok()?;
    let end = reader.seek(SeekFrom::End(0)).ok()?;
    reader.seek(SeekFrom::Start(cur)).ok()?;
    Some(end)
}

fn seek_forward_bounded<R: Seek>(
    reader: &mut R,
    cur_pos: u64,
    offset: u64,
    total_len: u64,
) -> bool {
    let Some(target) = cur_pos.checked_add(offset) else {
        return false;
    };
    if target > total_len {
        return false;
    }
    reader.seek(SeekFrom::Start(target)).is_ok()
}

fn read_exact_bounded<R: Read>(reader: &mut R, length: usize) -> Option<Vec<u8>> {
    let mut data = Vec::with_capacity(length.min(INITIAL_READ_CAPACITY));
    let read = reader.take(length as u64).read_to_end(&mut data).ok()?;
    (read == length).then_some(data)
}

fn extract_prefixed_json_span(
    haystack: &str,
    prefix: &str,
    excluded: &[(usize, usize)],
) -> Option<(String, (usize, usize))> {
    let mut search_from = 0usize;
    while let Some(rel) = haystack[search_from..].find(prefix) {
        let match_start = search_from + rel;
        let after_prefix = match_start + prefix.len();
        search_from = after_prefix;

        if excluded
            .iter()
            .any(|&(ex_start, ex_end)| match_start >= ex_start && match_start < ex_end)
        {
            continue;
        }

        let rest = &haystack[after_prefix..];
        let trimmed = rest.trim_start();
        if !trimmed.starts_with('{') {
            continue;
        }
        let after_brace = trimmed[1..].trim_start();
        if !after_brace.starts_with('"') && !after_brace.starts_with('}') {
            continue;
        }
        let json_offset = after_prefix + (rest.len() - trimmed.len());
        if let Some(end_rel) = find_balanced_json_object_end(trimmed) {
            let span = (match_start, json_offset + end_rel);
            return Some((trimmed[..end_rel].to_string(), span));
        }
    }
    None
}

fn find_balanced_json_object_end(rest: &str) -> Option<usize> {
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
                        return Some(idx + ch.len_utf8());
                    }
                }
                _ => {}
            }
        }
    }
    None
}
