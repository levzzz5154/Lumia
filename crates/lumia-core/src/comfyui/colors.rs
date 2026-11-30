use serde_json::Value;

const MAX_PALETTE_COLORS: usize = 16;

pub(super) fn parse_hex_palette(val: Option<&Value>) -> Vec<u32> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(MAX_PALETTE_COLORS * 4)
                .filter_map(|v| v.as_str().and_then(parse_hex_color))
                .take(MAX_PALETTE_COLORS)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn parse_hex_color(s: &str) -> Option<u32> {
    let hex = s.trim().strip_prefix('#')?;
    if !hex.is_ascii() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).ok(),
        3 => {
            let r = u32::from_str_radix(&hex[0..1], 16).ok()?;
            let g = u32::from_str_radix(&hex[1..2], 16).ok()?;
            let b = u32::from_str_radix(&hex[2..3], 16).ok()?;
            Some(((r * 17) << 16) | ((g * 17) << 8) | (b * 17))
        }
        _ => None,
    }
}
