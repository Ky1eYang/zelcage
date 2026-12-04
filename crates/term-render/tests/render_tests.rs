#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;
use std::io::Cursor;
use std::time::Instant;

use image_webp::WebPDecoder;
use term_render::{ImageFormat, RenderEngine, render_image};

const SAMPLE_ANSI: &[u8] = b"\
\x1b[1;36m+----------+--------+--------+\x1b[0m\r\n\
\x1b[1;36m|\x1b[0m \x1b[1mService\x1b[0m  \x1b[1;36m|\x1b[0m \x1b[1mStatus\x1b[0m \x1b[1;36m|\x1b[0m \x1b[1mMemory\x1b[0m \x1b[1;36m|\x1b[0m\r\n\
\x1b[1;36m+----------+--------+--------+\x1b[0m\r\n\
\x1b[1;36m|\x1b[0m gateway  \x1b[1;36m|\x1b[0m \x1b[32mOK\x1b[0m     \x1b[1;36m|\x1b[0m \x1b[38;5;214m18 MiB\x1b[0m \x1b[1;36m|\x1b[0m\r\n\
\x1b[1;36m|\x1b[0m sandbox  \x1b[1;36m|\x1b[0m \x1b[7;33mWAIT\x1b[0m   \x1b[1;36m|\x1b[0m \x1b[38;2;137;180;250m64 MiB\x1b[0m \x1b[1;36m|\x1b[0m\r\n\
\x1b[1;36m+----------+--------+--------+\x1b[0m\r\n";

fn decode_png(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("valid png");
    let mut buf = vec![0; reader.output_buffer_size().expect("buf size")];
    let info = reader.next_frame(&mut buf).expect("png frame");
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

#[test]
fn renders_valid_png_with_colors_and_text_preview() {
    let mut engine = RenderEngine::new();
    let out = engine
        .render_screen(SAMPLE_ANSI, 80, 24, ImageFormat::Png, true, true)
        .expect("render png");

    let (w, h, pixels) = decode_png(&out.bytes);
    assert_eq!((w, h), (out.width, out.height));
    assert!(w > 200 && h > 100);

    // Must contain multiple distinct pixel colors (background, border, text, cursor).
    let (chunks, _) = pixels.as_chunks::<4>();
    let distinct: HashSet<[u8; 4]> = chunks.iter().copied().collect();
    assert!(
        distinct.len() > 8,
        "expected colored glyphs, got {} colors",
        distinct.len()
    );

    let preview = out.text_preview.expect("text preview");
    assert!(preview.text.contains("gateway"));
    assert!(preview.text.contains("18 MiB"));
    assert!(!preview.text.contains("\x1b["));
}

#[test]
fn renders_valid_webp() {
    let bytes = render_image(SAMPLE_ANSI, 60, 16, ImageFormat::Webp, true).expect("render webp");
    assert!(bytes.starts_with(b"RIFF"));
    assert_eq!(&bytes[8..12], b"WEBP");

    let mut dec = WebPDecoder::new(Cursor::new(&bytes)).expect("webp decoder");
    let (w, h) = dec.dimensions();
    assert!(w > 100 && h > 50);
    let mut buf = vec![0u8; dec.output_buffer_size().expect("webp buf")];
    dec.read_image(&mut buf).expect("decode webp pixels");
}

#[test]
fn dark_and_light_themes_differ() {
    let mut engine = RenderEngine::new();
    let dark = engine
        .render_screen(b"hi", 40, 10, ImageFormat::Png, true, false)
        .unwrap();
    let light = engine
        .render_screen(b"hi", 40, 10, ImageFormat::Png, false, false)
        .unwrap();
    let (_, _, dp) = decode_png(&dark.bytes);
    let (_, _, lp) = decode_png(&light.bytes);
    assert_ne!(
        &dp[..4],
        &lp[..4],
        "corner background pixels must reflect theme"
    );
}

#[test]
fn rejects_invalid_grid_dimensions() {
    let mut engine = RenderEngine::new();
    assert!(
        engine
            .render_screen(b"", 0, 10, ImageFormat::Png, true, false)
            .is_err()
    );
    assert!(
        engine
            .render_screen(b"", 600, 10, ImageFormat::Png, true, false)
            .is_err()
    );
}

#[test]
fn warm_render_120x40_is_fast() {
    let mut engine = RenderEngine::new();
    // Warm up font & glyph cache once.
    let _ = engine
        .render_screen(SAMPLE_ANSI, 120, 40, ImageFormat::Png, true, true)
        .unwrap();

    let t0 = Instant::now();
    let res = engine
        .render_screen(SAMPLE_ANSI, 120, 40, ImageFormat::Png, true, true)
        .unwrap();
    let elapsed = t0.elapsed();
    assert_ne!(res.bytes, [] as [u8; 0]);
    assert!(
        elapsed.as_millis() < 500,
        "warm 120x40 render took {elapsed:?}"
    );
}
