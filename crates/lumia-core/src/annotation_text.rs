//! Rasterization of annotation text for export copies.
//!
//! `lumia-core` deliberately has no dependency on the UI text stack, so glyphs
//! are rasterized here with `ttf-parser` (already a transitive dependency) over
//! an embedded open-license font subset (Noto Sans SC, Latin + common CJK, OFL).
//! Characters the subset lacks fall back to a hollow placeholder box so text is
//! always visible in exports.

use std::sync::OnceLock;

use ttf_parser::{Face, GlyphId, OutlineBuilder};

const FONT_BYTES: &[u8] = include_bytes!("../fonts/NotoSansSC-Regular-subset.ttf");
const MAX_TEXT_CHARS: usize = 2_000;
const MAX_FONT_SIZE_PX: f32 = 1_024.0;
const MAX_RASTER_DIM: u32 = 8_192;
const MAX_RASTER_BYTES: usize = 16 * 1024 * 1024;
const FLATNESS_TOLERANCE: f32 = 2.0;
const MAX_SUBDIVISIONS: u8 = 10;

static EMBEDDED_FONT: OnceLock<Option<Face<'static>>> = OnceLock::new();

fn embedded_face() -> Option<&'static Face<'static>> {
    EMBEDDED_FONT
        .get_or_init(|| Face::parse(FONT_BYTES, 0).ok())
        .as_ref()
}

/// A rasterized line of annotation text: a top-left anchored alpha mask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextRaster {
    pub width: u32,
    pub height: u32,
    pub alpha: Vec<u8>,
}

enum GlyphOrBox {
    Glyph(GlyphId, f32),
    Box(f32, f32),
}

struct RasterTarget<'a> {
    width: u32,
    height: u32,
    alpha: &'a mut [u8],
}

/// Rasterize a single text line into an alpha mask at the given pixel size.
pub fn rasterize_text_line(text: &str, font_size_px: f32) -> TextRaster {
    let font_size_px = if font_size_px.is_finite() {
        font_size_px.clamp(1.0, MAX_FONT_SIZE_PX)
    } else {
        1.0
    };
    let Some(face) = embedded_face() else {
        return empty_raster(font_size_px);
    };
    let units_per_em = face.units_per_em().max(1) as f32;
    let scale = font_size_px / units_per_em;
    let ascent = face.ascender() as f32;
    let descent = face.descender() as f32;
    let space_advance = face
        .glyph_index(' ')
        .and_then(|gid| face.glyph_hor_advance(gid))
        .map(f32::from)
        .unwrap_or(units_per_em * 0.33);

    let mut pen = 0.0f32;
    let mut glyphs = Vec::with_capacity(text.len().min(MAX_TEXT_CHARS));
    for ch in text.chars().take(MAX_TEXT_CHARS) {
        if (pen * scale).ceil() >= MAX_RASTER_DIM as f32 {
            break;
        }
        if ch == '\r' {
            continue;
        }
        if ch == '\n' || ch == '\t' {
            pen += space_advance;
            continue;
        }
        if ch.is_whitespace() {
            pen += face
                .glyph_index(ch)
                .and_then(|gid| face.glyph_hor_advance(gid))
                .map(f32::from)
                .unwrap_or(space_advance);
            continue;
        }
        match face.glyph_index(ch) {
            Some(glyph_id) => {
                let advance = face
                    .glyph_hor_advance(glyph_id)
                    .unwrap_or(units_per_em as u16) as f32;
                glyphs.push(GlyphOrBox::Glyph(glyph_id, pen));
                pen += advance;
            }
            None => {
                glyphs.push(GlyphOrBox::Box(pen, units_per_em));
                pen += units_per_em;
            }
        }
    }

    let raw_width = (pen * scale).ceil();
    let raw_height = ((ascent - descent).max(1.0) * scale).ceil();
    if !raw_width.is_finite() || !raw_height.is_finite() {
        return empty_raster(1.0);
    }
    let height = raw_height.clamp(1.0, MAX_RASTER_DIM as f32) as u32;
    let max_width = (MAX_RASTER_BYTES / height.max(1) as usize).max(1) as u32;
    let width = (raw_width.clamp(1.0, MAX_RASTER_DIM as f32) as u32).min(max_width);
    let Some(buf_len) = (width as usize).checked_mul(height as usize) else {
        return empty_raster(1.0);
    };
    if buf_len > MAX_RASTER_BYTES {
        return empty_raster(1.0);
    }
    let mut alpha = vec![0u8; buf_len];
    let mut target = RasterTarget {
        width,
        height,
        alpha: &mut alpha,
    };

    for glyph in &glyphs {
        match *glyph {
            GlyphOrBox::Glyph(glyph_id, pen_x) => {
                let mut builder = ContourBuilder::default();
                if face.outline_glyph(glyph_id, &mut builder).is_some() {
                    rasterize_contours(&builder.contours, pen_x, ascent, scale, &mut target);
                }
            }
            GlyphOrBox::Box(pen_x, advance) => {
                rasterize_placeholder_box(pen_x, advance, scale, &mut target);
            }
        }
    }

    TextRaster {
        width,
        height,
        alpha,
    }
}

/// Blend a text raster into a BGRA8 image at (x, y), top-left anchored.
#[allow(clippy::too_many_arguments)]
pub fn blend_text_raster(
    raster: &TextRaster,
    pixels: &mut [u8],
    image_width: u32,
    image_height: u32,
    x: f32,
    y: f32,
    color: u32,
    opacity: f32,
) {
    if !x.is_finite() || !y.is_finite() || !opacity.is_finite() {
        return;
    }
    let Some(expected_pixels) = (image_width as usize)
        .checked_mul(image_height as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return;
    };
    let Some(expected_alpha) = (raster.width as usize).checked_mul(raster.height as usize) else {
        return;
    };
    if pixels.len() < expected_pixels || raster.alpha.len() < expected_alpha {
        return;
    }

    let rgb = [
        ((color >> 16) & 0xff) as f32,
        ((color >> 8) & 0xff) as f32,
        (color & 0xff) as f32,
    ];
    let raster_width = raster.width as usize;
    for dy in 0..raster.height {
        let iy = (y + dy as f32).round() as i32;
        if iy < 0 || iy >= image_height as i32 {
            continue;
        }
        let row_offset = dy as usize * raster_width;
        for dx in 0..raster.width {
            let coverage = raster.alpha[row_offset + dx as usize] as f32 / 255.0;
            if coverage <= 0.0 {
                continue;
            }
            let ix = (x + dx as f32).round() as i32;
            if ix < 0 || ix >= image_width as i32 {
                continue;
            }
            let offset = (iy as usize * image_width as usize + ix as usize) * 4;
            blend_pixel(&mut pixels[offset..offset + 4], rgb, coverage * opacity);
        }
    }
}

fn blend_pixel(pixel: &mut [u8], rgb: [f32; 3], source_alpha: f32) {
    let alpha = source_alpha.clamp(0.0, 1.0);
    let dst_alpha = pixel[3] as f32 / 255.0;
    let out_alpha = alpha + dst_alpha * (1.0 - alpha);
    let blend = |src: f32, dst: u8| {
        if out_alpha <= f32::EPSILON {
            0
        } else {
            ((src * alpha + dst as f32 * dst_alpha * (1.0 - alpha)) / out_alpha)
                .round()
                .clamp(0.0, 255.0) as u8
        }
    };
    pixel[0] = blend(rgb[2], pixel[0]);
    pixel[1] = blend(rgb[1], pixel[1]);
    pixel[2] = blend(rgb[0], pixel[2]);
    pixel[3] = (out_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
}

fn empty_raster(font_size_px: f32) -> TextRaster {
    let height = if font_size_px.is_finite() {
        font_size_px.ceil().clamp(1.0, MAX_RASTER_DIM as f32) as u32
    } else {
        1
    };
    TextRaster {
        width: 1,
        height,
        alpha: vec![0; height as usize],
    }
}

type Pt = (f32, f32);

#[derive(Default)]
struct ContourBuilder {
    contours: Vec<Vec<Pt>>,
    current: Vec<Pt>,
}

impl ContourBuilder {
    fn close_contour(&mut self) {
        if self.current.is_empty() {
            return;
        }
        if self.current.first() != self.current.last() {
            self.current.push(self.current[0]);
        }
        self.contours.push(std::mem::take(&mut self.current));
    }
}

impl OutlineBuilder for ContourBuilder {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close_contour();
        self.current.push((x, y));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.current.push((x, y));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let start = *self.current.last().unwrap_or(&(0.0, 0.0));
        flatten_quad(start, (x1, y1), (x, y), 0, &mut self.current);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let start = *self.current.last().unwrap_or(&(0.0, 0.0));
        flatten_cubic(start, (x1, y1), (x2, y2), (x, y), 0, &mut self.current);
    }
    fn close(&mut self) {
        self.close_contour();
    }
}

fn flatten_quad(p0: Pt, p1: Pt, p2: Pt, depth: u8, out: &mut Vec<Pt>) {
    if depth >= MAX_SUBDIVISIONS || distance_point_to_line(p1, p0, p2) <= FLATNESS_TOLERANCE {
        out.push(p2);
        return;
    }
    let (m1, m2) = (mid(p0, p1), mid(p1, p2));
    let m = mid(m1, m2);
    flatten_quad(p0, m1, m, depth + 1, out);
    flatten_quad(m, m2, p2, depth + 1, out);
}

fn flatten_cubic(p0: Pt, p1: Pt, p2: Pt, p3: Pt, depth: u8, out: &mut Vec<Pt>) {
    if depth >= MAX_SUBDIVISIONS
        || (distance_point_to_line(p1, p0, p3) <= FLATNESS_TOLERANCE
            && distance_point_to_line(p2, p0, p3) <= FLATNESS_TOLERANCE)
    {
        out.push(p3);
        return;
    }
    let (m01, m12, m23) = (mid(p0, p1), mid(p1, p2), mid(p2, p3));
    let (m012, m123) = (mid(m01, m12), mid(m12, m23));
    let m = mid(m012, m123);
    flatten_cubic(p0, m01, m012, m, depth + 1, out);
    flatten_cubic(m, m123, m23, p3, depth + 1, out);
}

fn mid(a: Pt, b: Pt) -> Pt {
    ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5)
}

fn distance_point_to_line(point: Pt, a: Pt, b: Pt) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-6 {
        return ((point.0 - a.0).powi(2) + (point.1 - a.1).powi(2)).sqrt();
    }
    ((dx * (a.1 - point.1) - dy * (a.0 - point.0)) / len_sq.sqrt()).abs()
}

/// Fills `target` with an anti-aliased non-zero winding fill of the given glyph
/// contours, converted from font units (origin at the pen, y-up) to image
/// pixels (top-left anchored at `(pen_x, ascent)`).
fn rasterize_contours(
    contours: &[Vec<Pt>],
    pen_x: f32,
    ascent: f32,
    scale: f32,
    target: &mut RasterTarget<'_>,
) {
    let mut polys: Vec<Vec<Pt>> = Vec::with_capacity(contours.len());
    let mut b = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    for contour in contours {
        let mut poly = Vec::with_capacity(contour.len());
        for &(x, y) in contour {
            let (px, py) = ((pen_x + x) * scale, (ascent - y) * scale);
            b = [b[0].min(px), b[1].min(py), b[2].max(px), b[3].max(py)];
            poly.push((px, py));
        }
        if poly.len() >= 3 {
            polys.push(poly);
        }
    }
    let (x0, y0) = (b[0].floor().max(0.0) as u32, b[1].floor().max(0.0) as u32);
    let (x1, y1) = (
        b[2].ceil().min(target.width as f32) as u32,
        b[3].ceil().min(target.height as f32) as u32,
    );
    let stride = target.width as usize;
    for py in y0..y1 {
        let row_offset = py as usize * stride;
        for px in x0..x1 {
            let mut hits = 0u8;
            for sy in 0..2 {
                for sx in 0..2 {
                    let sx = px as f32 + (sx as f32 + 0.5) * 0.5;
                    let sy = py as f32 + (sy as f32 + 0.5) * 0.5;
                    if point_in_polygons(sx, sy, &polys) {
                        hits += 1;
                    }
                }
            }
            let index = row_offset + px as usize;
            target.alpha[index] = target.alpha[index].max((hits as u32 * 255 / 4) as u8);
        }
    }
}

/// Fills a hollow box (em-width × line-height) for a character the font lacks.
fn rasterize_placeholder_box(pen_x: f32, advance: f32, scale: f32, target: &mut RasterTarget<'_>) {
    let (x0, x1) = (pen_x * scale, (pen_x + advance) * scale);
    let stroke = (advance * scale * 0.08).max(1.0);
    let start_x = x0.floor().max(0.0) as u32;
    let end_x = x1.ceil().min(target.width as f32) as u32;
    let stride = target.width as usize;
    for py in 0..target.height {
        let row_offset = py as usize * stride;
        for px in start_x..end_x {
            let on_edge = (px as f32 - x0).abs() <= stroke
                || (x1 - px as f32).abs() <= stroke
                || (py as f32).abs() <= stroke
                || (target.height as f32 - 1.0 - py as f32).abs() <= stroke;
            if on_edge {
                target.alpha[row_offset + px as usize] = 255;
            }
        }
    }
}

fn point_in_polygons(x: f32, y: f32, polys: &[Vec<Pt>]) -> bool {
    let mut winding = 0i32;
    for poly in polys {
        let n = poly.len();
        for i in 0..n {
            let (x1, y1) = poly[i];
            let (x2, y2) = poly[(i + 1) % n];
            if (y1 > y) != (y2 > y) {
                let x_intersection = x1 + (y - y1) * (x2 - x1) / (y2 - y1);
                if x_intersection > x {
                    winding += if y2 > y1 { 1 } else { -1 };
                }
            }
        }
    }
    winding != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterized_text_and_placeholder_box_and_blend() {
        let raster = rasterize_text_line("A标", 32.0);
        assert!(raster.width > 0 && raster.height > 0 && raster.alpha.iter().any(|&v| v > 0));

        // "\u{2FFFF}" is not in the subset, so it must still produce a placeholder box.
        let missing = rasterize_text_line("\u{2FFFF}", 24.0);
        assert!(missing.alpha.iter().any(|&v| v > 0));

        let a = rasterize_text_line("A", 24.0);
        let mut pixels = vec![0u8; 64 * 64 * 4];
        blend_text_raster(&a, &mut pixels, 64, 64, 8.0, 8.0, 0xff0000, 1.0);
        assert!(pixels.iter().any(|&v| v > 0));
    }

    #[test]
    fn spaces_and_whitespace_have_zero_ink() {
        let hello = rasterize_text_line("Hello", 24.0);
        let hello_sp = rasterize_text_line("Hello ", 24.0);
        let full = rasterize_text_line("Hello World", 24.0);
        assert!(hello_sp.width > hello.width + 2);
        let stride = full.width as usize;
        for py in 0..full.height as usize {
            for px in (hello.width as usize + 1)..(hello_sp.width as usize - 1) {
                assert_eq!(full.alpha[py * stride + px], 0);
            }
        }
        let ws = rasterize_text_line(" \t\r\n ", 24.0);
        assert!(ws.width > 1 && ws.alpha.iter().all(|&a| a == 0));
    }

    #[test]
    fn cjk_stroke_intersection_is_filled_with_nonzero_winding() {
        let r = rasterize_text_line("十", 48.0);
        let (w, h) = (r.width as usize, r.height as usize);
        let hy = (0..h)
            .max_by_key(|&y| (0..w).filter(|&x| r.alpha[y * w + x] > 0).count())
            .unwrap();
        let vx = (0..w)
            .max_by_key(|&x| (0..h).filter(|&y| r.alpha[y * w + x] > 0).count())
            .unwrap();
        assert!(r.alpha[hy * w + vx] > 0, "center of '十' must be filled");

        let o = rasterize_text_line("O", 48.0);
        let (ow, oh) = (o.width as usize, o.height as usize);
        let xs: Vec<usize> = (0..ow)
            .filter(|&x| (0..oh).any(|y| o.alpha[y * ow + x] > 0))
            .collect();
        let ys: Vec<usize> = (0..oh)
            .filter(|&y| (0..ow).any(|x| o.alpha[y * ow + x] > 0))
            .collect();
        assert_eq!(
            o.alpha[((ys[0] + ys[ys.len() - 1]) / 2) * ow + (xs[0] + xs[xs.len() - 1]) / 2],
            0
        );
    }

    #[test]
    fn extreme_string_length_and_font_size_are_bounded() {
        let r1 = rasterize_text_line(&"A".repeat(10_000), 24.0);
        assert!(
            r1.width <= MAX_RASTER_DIM && r1.alpha.len() == r1.width as usize * r1.height as usize
        );
        let r2 = rasterize_text_line("A", 1_000_000.0);
        assert!(
            r2.width <= MAX_RASTER_DIM
                && r2.height <= MAX_RASTER_DIM
                && r2.alpha.len() <= MAX_RASTER_BYTES
        );
        let r3 = rasterize_text_line("A", f32::NAN);
        assert!(r3.width >= 1 && r3.height >= 1);
    }
}
