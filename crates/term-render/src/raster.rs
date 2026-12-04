//! Safe-Rust ANSI-to-PNG/WebP rasteriser using `cosmic-text` + `tiny-skia`.
//!
//! COMPLEXITY: per-frame cost is O(cols × rows + |ansi|). A bounded cell-glyph
//! cache (`MAX_CACHED_GLYPHS`) keeps repeated text shaping O(1) across frames
//! and memory strictly O(1).

use std::collections::HashMap;

use cosmic_text::{
    Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, SwashContent, Weight,
};
use image_webp::{ColorType as WebpColorType, WebPEncoder};
use tiny_skia::{Color as SkiaColor, FillRule, Paint, PathBuilder, Pixmap, Rect, Transform};

use crate::palette::{self, Palette, Rgb};
use crate::{ImageFormat, RenderError, RenderedScreenshot, TextRender, check, extract_text};

const FONT_SIZE: f32 = 14.0;
const LINE_HEIGHT: f32 = 20.0;
const PADDING: u16 = 12;
const MAX_CACHED_GLYPHS: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    /// UTF-8 cluster (usually 1 char).
    ch: [u8; 16],
    len: u8,
    bold: bool,
    italic: bool,
}

impl GlyphKey {
    fn from_str(s: &str, bold: bool, italic: bool) -> Option<Self> {
        let bytes = s.as_bytes();
        let len = u8::try_from(bytes.len()).ok()?;
        if len == 0 || len > 16 {
            return None;
        }
        let mut ch = [0u8; 16];
        ch[..bytes.len()].copy_from_slice(bytes);
        Some(Self {
            ch,
            len,
            bold,
            italic,
        })
    }
}

#[derive(Debug, Clone)]
struct RasterPiece {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    is_color: bool,
    data: Vec<u8>,
}

/// Reusable font & glyph rasterizer. Keep one per worker thread in the gateway
/// render pool so font discovery happens once at startup.
pub struct RenderEngine {
    font_system: FontSystem,
    swash_cache: SwashCache,
    cell_width: f32,
    cell_height: f32,
    /// Bounded glyph bitmap cache (cleared if it hits `MAX_CACHED_GLYPHS`).
    glyph_cache: HashMap<GlyphKey, Vec<RasterPiece>>,
}

impl std::fmt::Debug for RenderEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RenderEngine")
            .field("cell_width", &self.cell_width)
            .field("cell_height", &self.cell_height)
            .field("cached_glyphs", &self.glyph_cache.len())
            .finish_non_exhaustive()
    }
}

impl Default for RenderEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderEngine {
    /// Initializes font database once and measures monospace cell metrics.
    pub fn new() -> Self {
        let mut font_system = FontSystem::new();
        let swash_cache = SwashCache::new();
        let cell_width = measure_cell_width(&mut font_system);
        Self {
            font_system,
            swash_cache,
            cell_width,
            cell_height: LINE_HEIGHT,
            glyph_cache: HashMap::with_capacity(256),
        }
    }

    /// Parses `ansi` once and produces PNG or WebP bytes + optional text preview.
    pub fn render_screen(
        &mut self,
        ansi: &[u8],
        cols: u16,
        rows: u16,
        format: ImageFormat,
        dark: bool,
        include_text_preview: bool,
    ) -> Result<RenderedScreenshot, RenderError> {
        let (nz_cols, nz_rows) = check(cols, rows)?;
        let mut parser = vt100::Parser::new(nz_rows, nz_cols, 0);
        parser.process(ansi);
        let screen = parser.screen();

        let cw = self.cell_width.ceil().max(6.0);
        let ch = self.cell_height;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let width = (u32::from(PADDING) * 2 + (f32::from(cols) * cw).ceil() as u32).max(1);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let height = (u32::from(PADDING) * 2 + (f32::from(rows) * ch).ceil() as u32).max(1);

        let pal = palette::theme(dark);
        let mut pixmap = Pixmap::new(width, height).ok_or(RenderError::TooLarge { cols, rows })?;
        pixmap.fill(SkiaColor::from_rgba8(
            pal.default_bg.r,
            pal.default_bg.g,
            pal.default_bg.b,
            255,
        ));

        let pad = f32::from(PADDING);
        let (cur_row, cur_col) = screen.cursor_position();

        // Pass 1: cell backgrounds, underlines, cursor.
        for r in 0..rows {
            let y = pad + f32::from(r) * ch;
            for c in 0..cols {
                let Some(cell) = screen.cell(r, c) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let span_cols = if cell.is_wide() && c + 1 < cols {
                    2.0
                } else {
                    1.0
                };
                let x = pad + f32::from(c) * cw;
                let w = cw * span_cols;
                let (fg, bg) = resolve_colors(cell, pal);
                if bg != pal.default_bg {
                    fill_rect(&mut pixmap, x, y, w, ch, bg);
                }
                if cell.underline() {
                    fill_rect(&mut pixmap, x, y + ch - 2.0, w, 1.5, fg);
                }
            }
        }

        if !screen.hide_cursor() && cur_row < rows && cur_col < cols {
            let cx = pad + f32::from(cur_col) * cw;
            let cy = pad + f32::from(cur_row) * ch;
            fill_rect(&mut pixmap, cx, cy, cw, ch, pal.cursor);
        }

        // Pass 2: glyphs.
        for r in 0..rows {
            let y = pad + f32::from(r) * ch;
            for c in 0..cols {
                let Some(cell) = screen.cell(r, c) else {
                    continue;
                };
                if cell.is_wide_continuation() || !cell.has_contents() {
                    continue;
                }
                let text = cell.contents();
                if text.trim().is_empty() {
                    continue;
                }
                let (mut fg, _) = resolve_colors(cell, pal);
                if !screen.hide_cursor() && r == cur_row && c == cur_col {
                    fg = pal.default_bg;
                }
                let x = pad + f32::from(c) * cw;
                self.draw_cell_text(&mut pixmap, cell, x, y, fg);
            }
        }

        let bytes = encode_pixmap(&pixmap, format)?;
        let text_preview = include_text_preview.then(|| extract_text(screen, cols, rows));
        Ok(RenderedScreenshot {
            bytes,
            width,
            height,
            text_preview,
        })
    }

    fn draw_cell_text(
        &mut self,
        pixmap: &mut Pixmap,
        cell: &vt100::Cell,
        cell_x: f32,
        cell_y: f32,
        fg: Rgb,
    ) {
        let text = cell.contents();
        let bold = cell.bold();
        let italic = cell.italic();
        if let Some(key) = GlyphKey::from_str(text, bold, italic) {
            if !self.glyph_cache.contains_key(&key) {
                if self.glyph_cache.len() >= MAX_CACHED_GLYPHS {
                    self.glyph_cache.clear();
                }
                let pieces = self.rasterize_pieces(text, bold, italic);
                self.glyph_cache.insert(key, pieces);
            }
            if let Some(pieces) = self.glyph_cache.get(&key) {
                for p in pieces {
                    blit_piece(pixmap, p, cell_x, cell_y, fg);
                }
            }
            return;
        }
        let pieces = self.rasterize_pieces(text, bold, italic);
        for p in &pieces {
            blit_piece(pixmap, p, cell_x, cell_y, fg);
        }
    }

    fn rasterize_pieces(&mut self, text: &str, bold: bool, italic: bool) -> Vec<RasterPiece> {
        let mut buf = Buffer::new(&mut self.font_system, Metrics::new(FONT_SIZE, LINE_HEIGHT));
        buf.set_size(Some(self.cell_width * 4.0), Some(LINE_HEIGHT * 2.0));
        let mut attrs = Attrs::new().family(Family::Monospace);
        if bold {
            attrs = attrs.weight(Weight::BOLD);
        }
        if italic {
            attrs = attrs.style(Style::Italic);
        }
        buf.set_text(text, &attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(&mut self.font_system, false);

        let mut pieces = Vec::new();
        for run in buf.layout_runs() {
            for glyph in run.glyphs {
                let phys = glyph.physical((0.0, run.line_y), 1.0);
                if let Some(img) = self
                    .swash_cache
                    .get_image(&mut self.font_system, phys.cache_key)
                {
                    if img.placement.width == 0 || img.placement.height == 0 {
                        continue;
                    }
                    let is_color = matches!(img.content, SwashContent::Color);
                    pieces.push(RasterPiece {
                        left: phys.x + img.placement.left,
                        top: phys.y - img.placement.top,
                        width: img.placement.width,
                        height: img.placement.height,
                        is_color,
                        data: img.data.clone(),
                    });
                }
            }
        }
        pieces
    }
}

fn measure_cell_width(font_system: &mut FontSystem) -> f32 {
    let mut buf = Buffer::new(font_system, Metrics::new(FONT_SIZE, LINE_HEIGHT));
    buf.set_size(Some(200.0), Some(LINE_HEIGHT * 2.0));
    let attrs = Attrs::new().family(Family::Monospace);
    buf.set_text("MMMMMMMMMM", &attrs, Shaping::Advanced, None);
    buf.shape_until_scroll(font_system, false);
    if let Some(run) = buf.layout_runs().next()
        && run.line_w > 0.0
    {
        return (run.line_w / 10.0).max(6.0);
    }
    8.5
}

fn resolve_colors(cell: &vt100::Cell, pal: &Palette) -> (Rgb, Rgb) {
    let mut fg = palette::resolve(cell.fgcolor(), pal.default_fg, pal);
    let mut bg = palette::resolve(cell.bgcolor(), pal.default_bg, pal);
    if cell.inverse() {
        std::mem::swap(&mut fg, &mut bg);
    }
    if cell.dim() {
        fg = fg.dim();
    }
    (fg, bg)
}

fn fill_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: Rgb) {
    let Some(rect) = Rect::from_xywh(x, y, w, h) else {
        return;
    };
    let mut pb = PathBuilder::new();
    pb.push_rect(rect);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.r, color.g, color.b, 255);
    paint.anti_alias = false;
    pixmap.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn blit_piece(pixmap: &mut Pixmap, piece: &RasterPiece, cell_x: f32, cell_y: f32, fg: Rgb) {
    let pw = pixmap.width().cast_signed();
    let ph = pixmap.height().cast_signed();
    let ox = cell_x.round() as i32 + piece.left;
    let oy = cell_y.round() as i32 + piece.top;
    let data = pixmap.data_mut();

    for py in 0..piece.height.cast_signed() {
        let dy = oy + py;
        if dy < 0 || dy >= ph {
            continue;
        }
        for px in 0..piece.width.cast_signed() {
            let dx = ox + px;
            if dx < 0 || dx >= pw {
                continue;
            }
            let src_idx = (py as usize) * (piece.width as usize) + (px as usize);
            let dst_off = ((dy as usize) * (pw as usize) + (dx as usize)) * 4;
            if piece.is_color {
                let off = src_idx * 4;
                if off + 3 >= piece.data.len() {
                    continue;
                }
                let sa = u16::from(piece.data[off + 3]);
                if sa == 0 {
                    continue;
                }
                blend_pixel(
                    &mut data[dst_off..dst_off + 4],
                    piece.data[off],
                    piece.data[off + 1],
                    piece.data[off + 2],
                    sa,
                );
            } else {
                let Some(&alpha) = piece.data.get(src_idx) else {
                    continue;
                };
                if alpha == 0 {
                    continue;
                }
                blend_pixel(
                    &mut data[dst_off..dst_off + 4],
                    fg.r,
                    fg.g,
                    fg.b,
                    u16::from(alpha),
                );
            }
        }
    }
}

#[inline]
#[allow(clippy::cast_possible_truncation)]
fn blend_pixel(dst: &mut [u8], sr: u8, sg: u8, sb: u8, alpha: u16) {
    let inv = 255 - alpha;
    dst[0] = ((u16::from(sr) * alpha + u16::from(dst[0]) * inv + 127) / 255) as u8;
    dst[1] = ((u16::from(sg) * alpha + u16::from(dst[1]) * inv + 127) / 255) as u8;
    dst[2] = ((u16::from(sb) * alpha + u16::from(dst[2]) * inv + 127) / 255) as u8;
    dst[3] = 255;
}

fn encode_pixmap(pixmap: &Pixmap, format: ImageFormat) -> Result<Vec<u8>, RenderError> {
    match format {
        ImageFormat::Png => pixmap
            .encode_png()
            .map_err(|e| RenderError::Encode(e.to_string())),
        ImageFormat::Webp => {
            let mut out = Vec::new();
            WebPEncoder::new(&mut out)
                .encode(
                    pixmap.data(),
                    pixmap.width(),
                    pixmap.height(),
                    WebpColorType::Rgba8,
                )
                .map_err(|e| RenderError::Encode(e.to_string()))?;
            Ok(out)
        }
    }
}

/// Text helper exposed for `RenderEngine::render_screen`.
pub(crate) fn screen_to_text(screen: &vt100::Screen, cols: u16, rows: u16) -> TextRender {
    let (y, x) = screen.cursor_position();
    let text = screen
        .contents()
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    TextRender {
        cols,
        rows,
        text: text.trim_end().to_owned(),
        cursor: (x, y),
    }
}
