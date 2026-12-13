//! Text rasterised by the WM.
//!
//! The bar and the menus draw their own glyphs instead of asking the server for
//! a core font, for the same reason the theme is SVG: a bar glyph has to be
//! rendered at the output's scale factor. A core font would be one fixed pixel
//! size for the whole display.
//!
//! Coverage is Latin-style left-to-right shaping. Ligatures, bidi and complex
//! script shaping are not implemented; that is a known gap, recorded in
//! `docs/GAPS.md`, and it is why the font size is a render-time argument rather
//! than a cached bitmap.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use anyhow::{Result, anyhow};
use fontdue::{Font, FontSettings};

use crate::theme::{Raster, Rgba, div255};

const GLYPH_CACHE_BUDGET: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    bold: bool,
    ch: char,
    px_bits: u32,
}

struct CachedGlyph {
    metrics: fontdue::Metrics,
    coverage: Vec<u8>,
    bytes: usize,
}

#[derive(Default)]
struct GlyphCache {
    current: HashMap<GlyphKey, Rc<CachedGlyph>>,
    previous: HashMap<GlyphKey, Rc<CachedGlyph>>,
    bytes: usize,
}

impl GlyphCache {
    fn get(&mut self, key: GlyphKey) -> Option<Rc<CachedGlyph>> {
        if let Some(glyph) = self.current.get(&key) {
            return Some(glyph.clone());
        }
        let glyph = self.previous.remove(&key)?;
        self.bytes = self.bytes.saturating_add(glyph.bytes);
        self.current.insert(key, glyph.clone());
        Some(glyph)
    }

    fn insert(&mut self, key: GlyphKey, glyph: Rc<CachedGlyph>) {
        self.bytes = self.bytes.saturating_add(glyph.bytes);
        self.current.insert(key, glyph);
        if self.bytes > GLYPH_CACHE_BUDGET {
            self.previous = std::mem::take(&mut self.current);
            self.bytes = 0;
        }
    }
}

pub struct TextEngine {
    font: Font,
    bold: Option<Font>,
    glyphs: RefCell<GlyphCache>,
}

impl TextEngine {
    /// Load `family` by name, falling back to any sans-serif the system has.
    pub fn new(family: &str) -> Result<Self> {
        let mut database = fontdb::Database::new();
        database.load_system_fonts();

        let wanted = if family.is_empty() {
            vec![
                fontdb::Family::Name("Inter"),
                fontdb::Family::Name("Cantarell"),
                fontdb::Family::Name("Noto Sans"),
                fontdb::Family::Name("DejaVu Sans"),
                fontdb::Family::SansSerif,
            ]
        } else {
            vec![fontdb::Family::Name(family), fontdb::Family::SansSerif]
        };

        let font = load_font(&database, &wanted, fontdb::Weight::NORMAL)
            .ok_or_else(|| anyhow!("no usable font found (tried {wanted:?})"))?;
        let bold = load_font(&database, &wanted, fontdb::Weight::BOLD).filter(|bold| {
            // The query may return the regular face when the family has no
            // bold member; keeping it would silently draw regular text.
            bold.file_hash() != font.file_hash()
        });
        if bold.is_none() {
            tracing::debug!("no bold face for the selected family; using regular");
        }

        tracing::debug!("text engine ready");

        Ok(Self {
            font,
            bold,
            glyphs: RefCell::new(GlyphCache::default()),
        })
    }

    fn font(&self, bold: bool) -> &Font {
        if bold {
            self.bold.as_ref().unwrap_or(&self.font)
        } else {
            &self.font
        }
    }

    fn glyph(&self, bold: bool, ch: char, px: f32) -> Rc<CachedGlyph> {
        let key = GlyphKey {
            bold,
            ch,
            px_bits: px.to_bits(),
        };
        if let Some(glyph) = self.glyphs.borrow_mut().get(key) {
            return glyph;
        }
        let (metrics, coverage) = self.font(bold).rasterize(ch, px);
        let bytes = coverage.len();
        let glyph = Rc::new(CachedGlyph {
            metrics,
            coverage,
            bytes,
        });
        self.glyphs.borrow_mut().insert(key, glyph.clone());
        glyph
    }

    fn measure_cached(&self, bold: bool, text: &str, px: f32) -> (f32, f32) {
        let mut width = 0.0f32;
        let mut height = 0.0f32;
        for ch in text.chars() {
            let glyph = self.glyph(bold, ch, px);
            width += glyph.metrics.advance_width;
            height = height.max(glyph.metrics.height as f32);
        }
        let ascent = self
            .font(bold)
            .horizontal_line_metrics(px)
            .map_or(px, |line| line.ascent);
        (width, height.max(ascent))
    }

    /// Width and height of `text` at `px`, in pixels.
    pub fn measure(&self, text: &str, px: f32) -> (f32, f32) {
        self.measure_cached(false, text, px)
    }

    pub fn measure_bold(&self, text: &str, px: f32) -> (f32, f32) {
        self.measure_cached(true, text, px)
    }

    /// Baseline that vertically centres a line of `px` text at `centre`.
    pub fn baseline_at(&self, centre: f32, px: f32) -> f32 {
        self.font
            .horizontal_line_metrics(px)
            .map_or(centre, |line| centre + (line.ascent - line.descent) / 2.0)
    }

    /// Baseline that centres the actual glyph bounds of `text` at `centre`.
    ///
    /// Line metrics include accents and leading, which makes short UI labels
    /// look low in a title bar. This uses the rasterised glyph boxes instead.
    pub fn baseline_for(&self, text: &str, centre: f32, px: f32) -> f32 {
        let mut top = f32::INFINITY;
        let mut bottom = f32::NEG_INFINITY;

        for ch in text.chars() {
            if ch.is_whitespace() {
                continue;
            }
            let glyph = self.glyph(false, ch, px);
            let metrics = glyph.metrics;
            if metrics.height == 0 {
                continue;
            }
            let glyph_top = -(metrics.height as f32) - metrics.ymin as f32;
            let glyph_bottom = -(metrics.ymin as f32);
            top = top.min(glyph_top);
            bottom = bottom.max(glyph_bottom);
        }

        if top.is_finite() && bottom.is_finite() {
            centre - (top + bottom) / 2.0
        } else {
            self.baseline_at(centre, px)
        }
    }

    /// Size of the box [`Self::draw_rotated_cw`] needs, in device pixels.
    pub fn rotated_size(&self, text: &str, px: f32) -> (u16, u16) {
        let (text_width, line_height, _) = self.rotated_cached(text, px);
        (line_height, text_width)
    }

    fn rotated_cached(&self, text: &str, px: f32) -> (u16, u16, f32) {
        let (text_width, _) = self.measure_cached(false, text, px);
        let line = self.font.horizontal_line_metrics(px);
        let ascent = line.map_or(px, |line| line.ascent);
        let descent = line.map_or(0.0, |line| line.descent);
        let width = (text_width.ceil() as u16).saturating_add(2).max(1);
        let height = ((ascent - descent).ceil() as u16).saturating_add(2).max(1);
        let baseline = ascent + 1.0;
        (width, height, baseline)
    }

    /// Draw `text` rotated clockwise, with its top-left corner at `left`,
    /// `top`. Vertical bars use this so labels stay readable without making the
    /// bar as wide as its longest string.
    pub fn draw_rotated_cw(
        &self,
        raster: &mut Raster,
        text: &str,
        left: i32,
        top: i32,
        px: f32,
        colour: Rgba,
    ) {
        let (text_width, line_height, baseline) = self.rotated_cached(text, px);

        let mut source = Raster::new(text_width, line_height);
        self.draw_cached(false, &mut source, text, 1.0, baseline, px, colour);
        if source.data.iter().all(|byte| *byte == 0) {
            return;
        }

        // Clockwise rotation: the horizontal advance becomes downward, and the
        // glyph's vertical extent becomes the target x axis.
        for sy in 0..i32::from(source.height) {
            for sx in 0..i32::from(source.width) {
                let offset = ((sy * i32::from(source.width) + sx) * 4) as usize;
                let alpha = source.data[offset + 3];
                if alpha == 0 {
                    continue;
                }

                let x = left + i32::from(source.height) - 1 - sy;
                let y = top + sx;
                if x < 0 || y < 0 || x >= i32::from(raster.width) || y >= i32::from(raster.height) {
                    continue;
                }

                let target = ((y * i32::from(raster.width) + x) * 4) as usize;
                composite(raster, target, &source.data[offset..offset + 4]);
            }
        }
    }

    /// Draw `text` with its baseline at `baseline_y`, starting at `x`.
    ///
    /// Blending is source-over onto a premultiplied RGBA buffer, which is the
    /// format `put_rgba` hands to the server.
    pub fn draw(
        &self,
        raster: &mut Raster,
        text: &str,
        x: f32,
        baseline_y: f32,
        px: f32,
        colour: Rgba,
    ) {
        self.draw_cached(false, raster, text, x, baseline_y, px, colour);
    }

    pub fn draw_bold(
        &self,
        raster: &mut Raster,
        text: &str,
        x: f32,
        baseline_y: f32,
        px: f32,
        colour: Rgba,
    ) {
        self.draw_cached(true, raster, text, x, baseline_y, px, colour);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_cached(
        &self,
        bold: bool,
        raster: &mut Raster,
        text: &str,
        x: f32,
        baseline_y: f32,
        px: f32,
        colour: Rgba,
    ) {
        let mut pen = x;
        let width = i32::from(raster.width);
        let height = i32::from(raster.height);
        // The premultiplied source for every coverage value, computed once per
        // draw call instead of per glyph pixel. Text is the largest source of
        // blended pixels on the bar, the launcher and the title strips.
        let brush = Brush::new(colour);

        for ch in text.chars() {
            let glyph = self.glyph(bold, ch, px);
            let metrics = glyph.metrics;

            let left = pen.round() as i32 + metrics.xmin;
            let top = baseline_y.round() as i32 - metrics.height as i32 - metrics.ymin;

            // Clip the columns once: the loop below then indexes a row of the
            // destination without a per-pixel bounds test.
            let start = (-left).max(0) as usize;
            let end = ((width - left).min(metrics.width as i32)).max(0) as usize;

            for row in 0..metrics.height {
                let y = top + row as i32;
                if y < 0 || y >= height || start >= end {
                    continue;
                }

                let coverage = &glyph.coverage[row * metrics.width + start..];
                let dst_row = (y as usize * width as usize + left as usize + start) * 4;

                for (col, &alpha) in coverage.iter().take(end - start).enumerate() {
                    if alpha == 0 {
                        continue;
                    }
                    brush.blend(&mut raster.data, dst_row + col * 4, alpha);
                }
            }

            pen += metrics.advance_width;
        }
    }
}

/// A colour premultiplied by every possible glyph coverage.
///
/// Glyph pixels carry an 8-bit coverage value, so the source-over operands come
/// from a 256-entry table rather than from four multiplications and divisions
/// per pixel.
struct Brush {
    alpha: [u8; 256],
    red: [u8; 256],
    green: [u8; 256],
    blue: [u8; 256],
}

impl Brush {
    fn new(colour: Rgba) -> Self {
        let mut brush = Self {
            alpha: [0; 256],
            red: [0; 256],
            green: [0; 256],
            blue: [0; 256],
        };
        for coverage in 0..=255u32 {
            let alpha = div255(u32::from(colour.a) * coverage);
            let index = coverage as usize;
            brush.alpha[index] = alpha as u8;
            brush.red[index] = div255(u32::from(colour.r) * alpha) as u8;
            brush.green[index] = div255(u32::from(colour.g) * alpha) as u8;
            brush.blue[index] = div255(u32::from(colour.b) * alpha) as u8;
        }
        brush
    }

    #[inline]
    fn blend(&self, data: &mut [u8], offset: usize, coverage: u8) {
        let src_a = u32::from(self.alpha[usize::from(coverage)]);
        if src_a == 0 {
            return;
        }
        let inv = 255 - src_a;

        data[offset] = (u32::from(self.red[usize::from(coverage)])
            + div255(u32::from(data[offset]) * inv))
        .min(255) as u8;
        data[offset + 1] = (u32::from(self.green[usize::from(coverage)])
            + div255(u32::from(data[offset + 1]) * inv))
        .min(255) as u8;
        data[offset + 2] = (u32::from(self.blue[usize::from(coverage)])
            + div255(u32::from(data[offset + 2]) * inv))
        .min(255) as u8;
        data[offset + 3] = (src_a + div255(u32::from(data[offset + 3]) * inv)).min(255) as u8;
    }
}

fn load_font(
    database: &fontdb::Database,
    wanted: &[fontdb::Family<'_>],
    weight: fontdb::Weight,
) -> Option<Font> {
    let query = fontdb::Query {
        families: wanted,
        weight,
        stretch: fontdb::Stretch::Normal,
        style: fontdb::Style::Normal,
    };

    let id = database.query(&query)?;
    let (bytes, index) = database.with_face_data(id, |data, index| (data.to_vec(), index))?;
    tracing::debug!(index, weight = weight.0, "font face loaded");
    Font::from_bytes(bytes, FontSettings::default()).ok()
}

/// Source-over a premultiplied RGBA pixel onto a premultiplied destination.
fn composite(raster: &mut Raster, target: usize, source: &[u8]) {
    let alpha = u32::from(source[3]);
    if alpha == 0 {
        return;
    }
    let inv = 255 - alpha;
    for (channel, source_channel) in source.iter().take(3).enumerate() {
        raster.data[target + channel] = (u32::from(*source_channel)
            + div255(u32::from(raster.data[target + channel]) * inv))
        .min(255) as u8;
    }
    raster.data[target + 3] =
        (alpha + div255(u32::from(raster.data[target + 3]) * inv)).min(255) as u8;
}
