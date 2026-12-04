//! Terminal rendering: ANSI byte stream → screen grid → text / raster image.
//!
//! All APIs are synchronous and CPU-bound. Async callers MUST run them on
//! `tokio::task::spawn_blocking` behind a `Semaphore` (see `AGENTS.md` §3.2).
//! Cost is O(cols × rows + input) per call and independent of history length.

pub mod palette;
pub mod raster;

use std::cell::RefCell;
use std::num::NonZeroU16;

pub use raster::RenderEngine;

/// Hard bounds on the grid we are willing to render (keeps per-call cost O(1)).
pub const MAX_COLS: u16 = 500;
pub const MAX_ROWS: u16 = 300;

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("grid {cols}x{rows} exceeds {MAX_COLS}x{MAX_ROWS}")]
    TooLarge { cols: u16, rows: u16 },
    #[error("image encode error: {0}")]
    Encode(String),
}

/// Plain-text view of a rendered screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextRender {
    pub cols: u16,
    pub rows: u16,
    /// Visible screen contents, rows joined by `\n`, trailing blanks trimmed.
    pub text: String,
    /// `(x, y)` zero-based cursor position.
    pub cursor: (u16, u16),
}

/// Output image encodings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Webp,
}

/// Combined raster + optional text preview output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedScreenshot {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub text_preview: Option<TextRender>,
}

pub(crate) fn check(cols: u16, rows: u16) -> Result<(NonZeroU16, NonZeroU16), RenderError> {
    let err = RenderError::TooLarge { cols, rows };
    if cols > MAX_COLS || rows > MAX_ROWS {
        return Err(err);
    }
    match (NonZeroU16::new(cols), NonZeroU16::new(rows)) {
        (Some(c), Some(r)) => Ok((c, r)),
        _ => Err(err),
    }
}

pub(crate) fn extract_text(screen: &vt100::Screen, cols: u16, rows: u16) -> TextRender {
    raster::screen_to_text(screen, cols, rows)
}

/// Interprets `ansi` on a fresh `cols × rows` grid and returns the final screen as text.
pub fn render_text(ansi: &[u8], cols: u16, rows: u16) -> Result<TextRender, RenderError> {
    let (c, r) = check(cols, rows)?;
    let mut parser = vt100::Parser::new(r, c, 0);
    parser.process(ansi);
    Ok(extract_text(parser.screen(), cols, rows))
}

thread_local! {
    static TLS_ENGINE: RefCell<RenderEngine> = RefCell::new(RenderEngine::new());
}

/// Rasterises an ANSI screen into PNG or WebP bytes using a thread-local
/// [`RenderEngine`]. For explicit pooling/bounds, prefer [`RenderEngine`] directly.
pub fn render_image(
    ansi: &[u8],
    cols: u16,
    rows: u16,
    format: ImageFormat,
    dark: bool,
) -> Result<Vec<u8>, RenderError> {
    TLS_ENGINE.with(|cell| {
        Ok(cell
            .borrow_mut()
            .render_screen(ansi, cols, rows, format, dark, false)?
            .bytes)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_sgr_and_tracks_cursor() {
        let r = render_text(b"\x1b[31mred\x1b[0m\r\nok", 20, 5).unwrap();
        assert_eq!(r.text, "red\nok");
        assert_eq!(r.cursor, (2, 1));
    }

    #[test]
    fn rejects_huge_grids() {
        assert!(render_text(b"", 1000, 10).is_err());
    }
}
