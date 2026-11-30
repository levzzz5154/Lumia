//! Headless SVG rasterization for Explorer thumbnails.
//!
//! The thumbnail provider runs inside `explorer.exe` / `dllhost.exe`, where
//! there is no GPUI or GPU context. This module turns SVG bytes into a
//! premultiplied RGBA buffer using the pure-Rust `resvg`/`usvg` stack, without
//! touching the filesystem or the network.

use std::borrow::Cow;
use std::io::Read;
use std::sync::{Arc, OnceLock};

/// Maximum uncompressed SVG size allowed before parsing (32 MiB).
const MAX_DECOMPRESSED_SVG_BYTES: usize = 32 * 1024 * 1024;
const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

static FONT_DATABASE: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();

fn cached_font_database() -> Arc<usvg::fontdb::Database> {
    Arc::clone(FONT_DATABASE.get_or_init(|| {
        let mut font_database = usvg::fontdb::Database::new();
        font_database.load_system_fonts();
        Arc::new(font_database)
    }))
}

fn prepare_svg_bytes(data: &[u8]) -> Result<Cow<'_, [u8]>, RenderError> {
    if data.starts_with(&GZIP_MAGIC) {
        let mut decoder =
            flate2::read::GzDecoder::new(data).take((MAX_DECOMPRESSED_SVG_BYTES + 1) as u64);
        let mut decompressed = Vec::new();
        decoder
            .read_to_end(&mut decompressed)
            .map_err(|error| RenderError::Parse(error.to_string()))?;
        if decompressed.len() > MAX_DECOMPRESSED_SVG_BYTES {
            return Err(RenderError::Parse(
                "compressed SVG exceeds maximum decompressed size".into(),
            ));
        }
        if decompressed.starts_with(&GZIP_MAGIC) {
            return Err(RenderError::Parse(
                "nested gzip-compressed SVG is not supported".into(),
            ));
        }
        return Ok(Cow::Owned(decompressed));
    }
    if data.len() > MAX_DECOMPRESSED_SVG_BYTES {
        return Err(RenderError::Parse("SVG exceeds maximum size".into()));
    }
    Ok(Cow::Borrowed(data))
}

/// A rasterized SVG frame with premultiplied alpha.
#[allow(dead_code)] // used only on Windows, exercised by cross-platform tests
pub(crate) struct RenderedSvg {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) premultiplied_rgba: Vec<u8>,
}

#[derive(Debug)]
#[allow(dead_code)] // used only on Windows, exercised by cross-platform tests
pub(crate) enum RenderError {
    Parse(String),
    Render(String),
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenderError::Parse(message) => write!(f, "failed to parse SVG: {message}"),
            RenderError::Render(message) => write!(f, "failed to render SVG: {message}"),
        }
    }
}

impl std::error::Error for RenderError {}

/// Rasterize `data` (an SVG document, or a gzip-compressed SVG) to fit within a
/// `target`-pixel square, preserving the SVG's aspect ratio.
#[allow(dead_code)] // used only on Windows, exercised by cross-platform tests
pub(crate) fn svg_bytes_to_rgba(data: &[u8], target: u32) -> Result<RenderedSvg, RenderError> {
    let target = target.clamp(16, 512) as f32;
    let svg_bytes = prepare_svg_bytes(data)?;

    let options = usvg::Options {
        fontdb: cached_font_database(),
        // Never load external resources referenced by the SVG: the provider runs
        // in a shell process and must not perform network or arbitrary file access.
        resources_dir: None,
        ..usvg::Options::default()
    };

    let tree = usvg::Tree::from_data(&svg_bytes, &options)
        .map_err(|error| RenderError::Parse(error.to_string()))?;

    let size = tree.size();
    let (svg_width, svg_height) = (size.width(), size.height());
    if !(svg_width > 0.0 && svg_height > 0.0) {
        return Err(RenderError::Parse("SVG has empty bounds".into()));
    }

    // Contain the thumbnail within the requested square box, preserving aspect
    // ratio. This also keeps the output buffer bounded for extreme aspect
    // ratios or large intrinsic sizes.
    let scale = (target / svg_width).min(target / svg_height);
    let out_width = (svg_width * scale).round().max(1.0) as u32;
    let out_height = (svg_height * scale).round().max(1.0) as u32;

    let mut pixmap = resvg::tiny_skia::Pixmap::new(out_width, out_height)
        .ok_or_else(|| RenderError::Render("could not allocate output buffer".into()))?;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    Ok(RenderedSvg {
        width: out_width,
        height: out_height,
        premultiplied_rgba: pixmap.data().to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED_RECT: &str = r##"
        <svg xmlns="http://www.w3.org/2000/svg" width="100" height="50">
            <rect x="0" y="0" width="100" height="50" fill="#ff0000"/>
        </svg>"##;

    #[test]
    fn renders_opaque_red_rect_at_requested_size() {
        let rendered = svg_bytes_to_rgba(RED_RECT.as_bytes(), 256).unwrap();
        assert_eq!((rendered.width, rendered.height), (256, 128));
        let pixel = &rendered.premultiplied_rgba[..4];
        assert_eq!([pixel[0], pixel[1], pixel[2], pixel[3]], [255, 0, 0, 255]);
    }

    #[test]
    fn clamps_oversized_requests_to_512() {
        let rendered = svg_bytes_to_rgba(RED_RECT.as_bytes(), 8192).unwrap();
        assert_eq!((rendered.width, rendered.height), (512, 256));
    }

    #[test]
    fn contains_wide_svg_within_square_box() {
        let wide = r##"
            <svg xmlns="http://www.w3.org/2000/svg" width="1000" height="100">
                <rect width="1000" height="100" fill="#00ff00"/>
            </svg>"##;
        let rendered = svg_bytes_to_rgba(wide.as_bytes(), 256).unwrap();
        assert_eq!((rendered.width, rendered.height), (256, 26));
    }

    #[test]
    fn bounds_extreme_vertical_svg() {
        let tall = r##"
            <svg xmlns="http://www.w3.org/2000/svg" width="10" height="10000">
                <rect width="10" height="10000" fill="#0000ff"/>
            </svg>"##;
        let rendered = svg_bytes_to_rgba(tall.as_bytes(), 256).unwrap();
        assert_eq!((rendered.width, rendered.height), (1, 256));
    }

    #[test]
    fn rejects_invalid_svg() {
        assert!(svg_bytes_to_rgba(b"not an svg", 64).is_err());
    }

    #[test]
    fn accepts_gzip_compressed_svg() {
        use std::io::Write;

        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(RED_RECT.as_bytes()).unwrap();
        let compressed = gzip.finish().unwrap();

        let rendered = svg_bytes_to_rgba(&compressed, 128).unwrap();
        assert_eq!((rendered.width, rendered.height), (128, 64));
    }

    #[test]
    fn rejects_oversized_gzip_svg_bomb() {
        use std::io::Write;

        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        gzip.write_all(b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\">")
            .unwrap();
        let padding = vec![b' '; 64 * 1024];
        let mut written = 0usize;
        while written <= MAX_DECOMPRESSED_SVG_BYTES {
            gzip.write_all(&padding).unwrap();
            written += padding.len();
        }
        gzip.write_all(b"</svg>").unwrap();
        let compressed = gzip.finish().unwrap();
        assert!(
            compressed.len() < 512 * 1024,
            "compressed bomb fixture should stay tiny"
        );

        let error = svg_bytes_to_rgba(&compressed, 128)
            .err()
            .expect("oversized svgz should be rejected");
        assert!(matches!(error, RenderError::Parse(_)));
    }

    #[test]
    fn rejects_nested_gzip_svg() {
        use std::io::Write;

        let mut inner = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        inner.write_all(RED_RECT.as_bytes()).unwrap();
        let once = inner.finish().unwrap();

        let mut outer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        outer.write_all(&once).unwrap();
        let twice = outer.finish().unwrap();

        assert!(svg_bytes_to_rgba(&twice, 128).is_err());
    }

    #[test]
    fn reuses_cached_font_database() {
        let first = cached_font_database();
        let second = cached_font_database();
        assert!(Arc::ptr_eq(&first, &second));
    }
}
