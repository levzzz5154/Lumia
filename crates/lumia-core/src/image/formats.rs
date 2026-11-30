#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageFormatGroup {
    pub id: &'static str,
    pub name: &'static str,
    pub extensions: &'static [&'static str],
}

pub const SUPPORTED_IMAGE_FORMAT_GROUPS: &[ImageFormatGroup] = &[
    ImageFormatGroup {
        id: "avif",
        name: "AVIF",
        extensions: &["avif"],
    },
    ImageFormatGroup {
        id: "jpeg",
        name: "JPEG",
        extensions: &["jpg", "jpeg"],
    },
    ImageFormatGroup {
        id: "png",
        name: "PNG",
        extensions: &["png", "apng"],
    },
    ImageFormatGroup {
        id: "gif",
        name: "GIF",
        extensions: &["gif"],
    },
    ImageFormatGroup {
        id: "webp",
        name: "WebP",
        extensions: &["webp"],
    },
    ImageFormatGroup {
        id: "tiff",
        name: "TIFF",
        extensions: &["tif", "tiff"],
    },
    ImageFormatGroup {
        id: "tga",
        name: "TGA",
        extensions: &["tga"],
    },
    ImageFormatGroup {
        id: "dds",
        name: "DDS",
        extensions: &["dds"],
    },
    ImageFormatGroup {
        id: "bmp",
        name: "BMP",
        extensions: &["bmp"],
    },
    ImageFormatGroup {
        id: "ico",
        name: "ICO",
        extensions: &["ico"],
    },
    ImageFormatGroup {
        id: "hdr",
        name: "HDR",
        extensions: &["hdr"],
    },
    ImageFormatGroup {
        id: "exr",
        name: "OpenEXR",
        extensions: &["exr"],
    },
    ImageFormatGroup {
        id: "pnm",
        name: "Netpbm",
        extensions: &["pbm", "pam", "ppm", "pgm"],
    },
    ImageFormatGroup {
        id: "farbfeld",
        name: "Farbfeld",
        extensions: &["ff", "farbfeld"],
    },
    ImageFormatGroup {
        id: "qoi",
        name: "QOI",
        extensions: &["qoi"],
    },
    ImageFormatGroup {
        id: "svg",
        name: "SVG",
        extensions: &["svg"],
    },
    ImageFormatGroup {
        id: "heif",
        name: "HEIF",
        extensions: &["heic", "heif"],
    },
    ImageFormatGroup {
        id: "jpeg-xl",
        name: "JPEG XL",
        extensions: &["jxl"],
    },
    ImageFormatGroup {
        id: "jpeg2000",
        name: "JPEG 2000",
        extensions: &["jp2", "j2k", "j2c", "jpc"],
    },
    ImageFormatGroup {
        id: "photoshop",
        name: "Adobe Photoshop",
        extensions: &["psd", "psb"],
    },
    ImageFormatGroup {
        id: "raw",
        name: "Camera RAW",
        extensions: RAW_IMAGE_EXTENSIONS,
    },
];

pub const SUPPORTED_IMAGE_EXTENSIONS: &[&str] = &[
    "avif", "jpg", "jpeg", "png", "apng", "gif", "webp", "tif", "tiff", "tga", "dds", "bmp", "ico",
    "hdr", "exr", "pbm", "pam", "ppm", "pgm", "ff", "farbfeld", "qoi", "svg", "heic", "heif",
    "jxl", "jp2", "j2k", "j2c", "jpc", "psd", "psb", "dng", "cr2", "cr3", "crw", "nef", "nrw",
    "arw", "sr2", "srf", "raf", "orf", "rw2", "rwl", "pef", "srw", "3fr", "fff", "mef", "mos",
    "mrw", "kdc", "dcr", "erf", "x3f", "iiq",
];

pub const RAW_IMAGE_EXTENSIONS: &[&str] = &[
    "dng", "cr2", "cr3", "crw", "nef", "nrw", "arw", "sr2", "srf", "raf", "orf", "rw2", "rwl",
    "pef", "srw", "3fr", "fff", "mef", "mos", "mrw", "kdc", "dcr", "erf", "x3f", "iiq",
];

pub fn supported_image_format_groups() -> &'static [ImageFormatGroup] {
    SUPPORTED_IMAGE_FORMAT_GROUPS
}

pub fn supported_image_extensions() -> &'static [&'static str] {
    SUPPORTED_IMAGE_EXTENSIONS
}

pub fn is_supported_image_extension(extension: &str) -> bool {
    SUPPORTED_IMAGE_EXTENSIONS
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(extension))
}

pub fn requires_plugin_preview_extension(extension: &str) -> bool {
    extension.eq_ignore_ascii_case("jxl")
        || ["jp2", "j2k", "j2c", "jpc"]
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(extension))
        || extension.eq_ignore_ascii_case("psd")
        || extension.eq_ignore_ascii_case("psb")
        || is_raw_image_extension(extension)
}

pub fn is_raw_image_extension(extension: &str) -> bool {
    RAW_IMAGE_EXTENSIONS
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(extension))
}

pub fn is_built_in_editable_extension(extension: &str) -> bool {
    let ext = extension.trim().trim_start_matches('.');
    is_supported_image_extension(ext)
        && !ext.eq_ignore_ascii_case("gif")
        && !ext.eq_ignore_ascii_case("apng")
        && !ext.eq_ignore_ascii_case("svg")
        && !requires_plugin_preview_extension(ext)
}

pub fn extension_from_url(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let name = path.rsplit('/').next()?;
    let (_, extension) = name.rsplit_once('.')?;
    if extension.is_empty() || !is_supported_image_extension(extension) {
        return None;
    }
    Some(extension.to_ascii_lowercase())
}

pub fn extension_for_magic_bytes(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.starts_with(b"\x89PNG") {
        return Some("png");
    }
    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return Some("jpg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    if bytes.starts_with(b"BM") {
        return Some("bmp");
    }
    if bytes.starts_with(b"II\x2a\x00") || bytes.starts_with(b"MM\x00\x2a") {
        return Some("tiff");
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Some("ico");
    }
    if bytes.starts_with(b"8BPS") {
        return Some(if bytes.get(4..6) == Some(&[0x00, 0x02]) {
            "psb"
        } else {
            "psd"
        });
    }
    if bytes.starts_with(b"qoif") {
        return Some("qoi");
    }
    if bytes.starts_with(&[0x76, 0x2f, 0x31, 0x01]) {
        return Some("exr");
    }
    if bytes.starts_with(&[0xff, 0x0a])
        || bytes.starts_with(&[
            0x00, 0x00, 0x00, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a,
        ])
    {
        return Some("jxl");
    }
    if bytes.starts_with(&[
        0x00, 0x00, 0x00, 0x0c, b'j', b'P', b' ', b' ', 0x0d, 0x0a, 0x87, 0x0a,
    ]) {
        return Some("jp2");
    }
    if bytes.starts_with(&[0xff, 0x4f, 0xff, 0x51]) {
        return Some("j2k");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return match &bytes[8..12] {
            b"avif" | b"avis" => Some("avif"),
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1" => Some("heic"),
            _ => None,
        };
    }
    if bytes.starts_with(b"DDS ") {
        return Some("dds");
    }
    if bytes.starts_with(b"farbfeld") {
        return Some("ff");
    }
    if bytes.starts_with(b"#?RADIANCE") || bytes.starts_with(b"#?RGBE") {
        return Some("hdr");
    }
    if looks_like_svg(bytes) {
        return Some("svg");
    }
    None
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    let prefix = &bytes[..bytes.len().min(512)];
    let Ok(text) = std::str::from_utf8(prefix) else {
        return false;
    };
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && trimmed.contains("<svg"))
}

pub fn media_type_for_extension(extension: &str) -> &'static str {
    let normalized = extension
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    match normalized.as_str() {
        "avif" => "image/avif",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "apng" => "image/apng",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "tif" | "tiff" => "image/tiff",
        "tga" => "image/x-tga",
        "dds" => "image/vnd.ms-dds",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "hdr" => "image/vnd.radiance",
        "exr" => "image/x-exr",
        "pbm" => "image/x-portable-bitmap",
        "pgm" => "image/x-portable-graymap",
        "ppm" => "image/x-portable-pixmap",
        "pam" => "image/x-portable-arbitrarymap",
        "ff" | "farbfeld" => "image/x-farbfeld",
        "qoi" => "image/qoi",
        "svg" => "image/svg+xml",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "jxl" => "image/jxl",
        "jp2" | "j2k" | "j2c" | "jpc" => "image/jp2",
        "psd" | "psb" => "image/vnd.adobe.photoshop",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn format_groups_cover_supported_extensions_exactly_once() {
        let grouped = SUPPORTED_IMAGE_FORMAT_GROUPS
            .iter()
            .flat_map(|group| group.extensions.iter().copied())
            .collect::<Vec<_>>();
        let unique = grouped.iter().copied().collect::<BTreeSet<_>>();
        let supported = SUPPORTED_IMAGE_EXTENSIONS
            .iter()
            .copied()
            .collect::<BTreeSet<_>>();

        assert_eq!(
            grouped.len(),
            unique.len(),
            "format groups contain duplicates"
        );
        assert_eq!(unique, supported);
    }

    #[test]
    fn format_group_ids_are_unique() {
        let ids = SUPPORTED_IMAGE_FORMAT_GROUPS
            .iter()
            .map(|group| group.id)
            .collect::<Vec<_>>();
        let unique = ids.iter().copied().collect::<BTreeSet<_>>();
        assert_eq!(ids.len(), unique.len());
    }

    #[test]
    fn photoshop_group_exposes_psd_and_psb() {
        let group = SUPPORTED_IMAGE_FORMAT_GROUPS
            .iter()
            .find(|group| group.id == "photoshop")
            .expect("Photoshop format group should be registered");
        assert_eq!(group.name, "Adobe Photoshop");
        assert_eq!(group.extensions, ["psd", "psb"]);
        assert!(is_supported_image_extension("PSD"));
        assert!(is_supported_image_extension("psb"));
        assert!(requires_plugin_preview_extension("PSD"));
    }

    #[test]
    fn raw_group_is_always_recognized_as_plugin_preview() {
        let group = SUPPORTED_IMAGE_FORMAT_GROUPS
            .iter()
            .find(|group| group.id == "raw")
            .expect("RAW format group should be registered");
        assert_eq!(group.name, "Camera RAW");
        assert_eq!(group.extensions, RAW_IMAGE_EXTENSIONS);
        assert!(is_supported_image_extension("DNG"));
        assert!(is_raw_image_extension("Cr3"));
        assert!(requires_plugin_preview_extension("NEF"));
    }

    #[test]
    fn centralized_format_helpers_identify_urls_magic_bytes_media_types_and_editability() {
        assert_eq!(
            extension_from_url("https://example.com/assets/Photo.WEBP?w=1200#top").as_deref(),
            Some("webp")
        );
        assert_eq!(extension_from_url("https://example.com/file.txt"), None);
        assert_eq!(extension_from_url("https://example.com/noext"), None);

        assert_eq!(extension_for_magic_bytes(b"\x89PNG\r\n\x1a\n"), Some("png"));
        assert_eq!(
            extension_for_magic_bytes(&[0xff, 0xd8, 0xff, 0xe0]),
            Some("jpg")
        );
        assert_eq!(extension_for_magic_bytes(b"GIF89a..."), Some("gif"));
        assert_eq!(extension_for_magic_bytes(b"RIFF\0\0\0\0WEBP"), Some("webp"));
        assert_eq!(extension_for_magic_bytes(b"8BPS\x00\x01"), Some("psd"));
        assert_eq!(extension_for_magic_bytes(b"8BPS\x00\x02"), Some("psb"));
        assert_eq!(extension_for_magic_bytes(&[0xff, 0x0a, 0x00]), Some("jxl"));
        assert_eq!(
            extension_for_magic_bytes(b"\0\0\0\x18ftypavif"),
            Some("avif")
        );
        assert_eq!(
            extension_for_magic_bytes(b"\0\0\0\x18ftypheic"),
            Some("heic")
        );
        assert_eq!(extension_for_magic_bytes(b"<svg xmlns='x'/>"), Some("svg"));
        assert_eq!(extension_for_magic_bytes(b"plain text"), None);

        assert_eq!(media_type_for_extension("JXL"), "image/jxl");
        assert_eq!(media_type_for_extension("jp2"), "image/jp2");
        assert_eq!(media_type_for_extension("j2k"), "image/jp2");
        assert_eq!(media_type_for_extension("j2c"), "image/jp2");
        assert_eq!(media_type_for_extension("jpc"), "image/jp2");
        assert_eq!(media_type_for_extension("psd"), "image/vnd.adobe.photoshop");
        assert_eq!(media_type_for_extension("PSB"), "image/vnd.adobe.photoshop");
        assert_eq!(media_type_for_extension("cr3"), "application/octet-stream");
        assert_eq!(media_type_for_extension("dng"), "application/octet-stream");
        assert_eq!(media_type_for_extension(".png"), "image/png");

        assert!(is_built_in_editable_extension("png"));
        assert!(is_built_in_editable_extension("JPG"));
        assert!(is_built_in_editable_extension("webp"));
        assert!(!is_built_in_editable_extension("gif"));
        assert!(!is_built_in_editable_extension("apng"));
        assert!(!is_built_in_editable_extension("svg"));
        assert!(!is_built_in_editable_extension("psd"));
        assert!(!is_built_in_editable_extension("jxl"));
        assert!(!is_built_in_editable_extension("dng"));
        assert!(!is_built_in_editable_extension("txt"));
    }
}
