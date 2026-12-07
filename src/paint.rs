//! `paint`: CPU RGBA canvas, TrueType glyph rasterization, and a softbuffer present path.
//!
//! This module owns pixels only. It deliberately knows nothing about the DOM, CSS or layout:
//! callers hand it absolute rectangles and positioned text runs.
//!
//! Public API (the surface other modules may use):
//! - [`Color`] and [`Color::over`] for straight-alpha compositing
//! - [`Canvas`]: `fill_rect`, `draw_text`, `measure_text`, `blend_pixel`, `export_ppm`, `export_png`
//! - [`FontArc`] re-export, [`load_font`] and [`system_font`] for TrueType loading
//! - [`Presenter`]: draws a [`Canvas`] into a tao window through softbuffer
//! - [`PaintError`]

#![allow(dead_code)] // the rest of the binary is wired up by the main agent

use std::fmt;
use std::io;
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::OnceLock;

use ab_glyph::{Font, Glyph, GlyphId, PxScale, ScaleFont};

pub use ab_glyph::FontArc;

/// Straight (non-premultiplied) 8-bit RGBA color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);
    pub const BLACK: Self = Self::rgba(0, 0, 0, 255);
    pub const WHITE: Self = Self::rgba(255, 255, 255, 255);

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::rgba(r, g, b, 255)
    }

    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    /// Source-over composite: `self` drawn on top of `dst`, straight alpha in and out.
    pub fn over(self, dst: Self) -> Self {
        if self.a == 0 {
            return dst;
        }
        if self.a == 255 {
            return self;
        }
        if dst.a == 0 {
            return self;
        }
        let sa = self.a as u32;
        let da = dst.a as u32;
        let inv = 255 - sa;
        let out_a = sa + div255(da * inv);
        let den = out_a * 255;
        let channel = |s: u8, d: u8| -> u8 {
            let num = s as u32 * sa * 255 + d as u32 * da * inv;
            ((num + den / 2) / den) as u8
        };
        Self {
            r: channel(self.r, dst.r),
            g: channel(self.g, dst.g),
            b: channel(self.b, dst.b),
            a: out_a as u8,
        }
    }
}

/// Rounded division by 255 (exact for `x <= 255 * 255`).
fn div255(x: u32) -> u32 {
    (x + 127) / 255
}

/// A CPU-rendered RGBA8 canvas: row-major, straight alpha, top-left origin.
#[derive(Clone)]
pub struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    font: Option<FontArc>,
}

impl Canvas {
    /// A transparent canvas. Loads the system font on a best-effort basis so `draw_text`
    /// works out of the box; use [`Canvas::set_font`] to pick a different face.
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .expect("canvas dimensions overflow");
        Self {
            width,
            height,
            pixels: vec![0; len],
            font: system_font(),
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Bytes per row (`width * 4`).
    pub fn stride(&self) -> usize {
        self.width as usize * 4
    }

    /// Raw RGBA8 pixels, row-major.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub fn font(&self) -> Option<&FontArc> {
        self.font.as_ref()
    }

    pub fn set_font(&mut self, font: FontArc) {
        self.font = Some(font);
    }

    pub fn pixel(&self, x: i32, y: i32) -> Option<Color> {
        if x < 0 || y < 0 || x as u32 >= self.width || y as u32 >= self.height {
            return None;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        Some(Color::rgba(
            self.pixels[i],
            self.pixels[i + 1],
            self.pixels[i + 2],
            self.pixels[i + 3],
        ))
    }

    /// Replace every pixel, alpha included (unlike a fill, this does not blend).
    pub fn clear(&mut self, color: Color) {
        let px = [color.r, color.g, color.b, color.a];
        for pixel in self.pixels.chunks_exact_mut(4) {
            pixel.copy_from_slice(&px);
        }
    }

    /// Blend `color` over one pixel. Out-of-bounds coordinates are ignored.
    /// Returns whether the pixel was inside the canvas.
    pub fn blend_pixel(&mut self, x: i32, y: i32, color: Color) -> bool {
        let Some(dst) = self.pixel(x, y) else {
            return false;
        };
        let out = color.over(dst);
        let i = (y as usize * self.width as usize + x as usize) * 4;
        self.pixels[i..i + 4].copy_from_slice(&[out.r, out.g, out.b, out.a]);
        true
    }

    /// Blend a solid rectangle, clipped to the canvas.
    pub fn fill_rect(&mut self, x: i32, y: i32, width: u32, height: u32, color: Color) {
        if width == 0 || height == 0 || color.a == 0 {
            return;
        }
        let x0 = x.max(0) as i64;
        let y0 = y.max(0) as i64;
        let x1 = (x as i64 + width as i64).min(self.width as i64);
        let y1 = (y as i64 + height as i64).min(self.height as i64);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        for py in y0..y1 {
            for px in x0..x1 {
                if color.a == 255 {
                    let i = (py as usize * self.width as usize + px as usize) * 4;
                    self.pixels[i..i + 4].copy_from_slice(&[color.r, color.g, color.b, 255]);
                } else {
                    self.blend_pixel(px as i32, py as i32, color);
                }
            }
        }
    }

    /// Draw one line of text with `y` as the glyph baseline (not the top of the text).
    ///
    /// Glyph advances and kerning come from the font; coverage is alpha-blended into the
    /// canvas. `\n` moves to the next line. Returns the pen x after the last glyph.
    /// Does nothing (and returns `x`) when the canvas has no font.
    pub fn draw_text(&mut self, x: f32, y: f32, text: &str, size: f32, color: Color) -> f32 {
        let Some(font) = self.font.clone() else {
            return x;
        };
        if color.a == 0 || size <= 0.0 {
            return x;
        }
        let scaled = font.as_scaled(PxScale::from(size));
        let line_height = scaled.height();
        let line_start = x;
        let mut caret = x;
        let mut baseline = y;
        let mut prev: Option<GlyphId> = None;
        for ch in text.chars() {
            if ch == '\n' {
                caret = line_start;
                baseline += line_height;
                prev = None;
                continue;
            }
            let id = scaled.glyph_id(ch);
            if let Some(prev) = prev {
                caret += scaled.kern(prev, id);
            }
            let glyph = Glyph {
                id,
                scale: scaled.scale(),
                position: ab_glyph::point(caret, baseline),
            };
            if let Some(outlined) = scaled.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                outlined.draw(|gx, gy, coverage| {
                    let a = (color.a as f32 * coverage).round().clamp(0.0, 255.0) as u8;
                    let _ = self.blend_pixel(
                        bounds.min.x as i32 + gx as i32,
                        bounds.min.y as i32 + gy as i32,
                        Color { a, ..color },
                    );
                });
            }
            caret += scaled.h_advance(id);
            prev = Some(id);
        }
        caret
    }

    /// Width in pixels of the widest line of `text` at `size`, kerning included.
    /// Returns `0.0` when the canvas has no font.
    pub fn measure_text(&self, text: &str, size: f32) -> f32 {
        let Some(font) = &self.font else {
            return 0.0;
        };
        let scaled = font.as_scaled(PxScale::from(size.max(0.0)));
        let mut widest: f32 = 0.0;
        let mut line: f32 = 0.0;
        let mut prev: Option<GlyphId> = None;
        for ch in text.chars() {
            if ch == '\n' {
                widest = widest.max(line);
                line = 0.0;
                prev = None;
                continue;
            }
            let id = scaled.glyph_id(ch);
            if let Some(prev) = prev {
                line += scaled.kern(prev, id);
            }
            line += scaled.h_advance(id);
            prev = Some(id);
        }
        widest.max(line)
    }

    /// Binary RGB PPM (P6). Alpha is dropped, not composited.
    pub fn export_ppm(&self) -> Vec<u8> {
        let mut out = format!("P6\n{} {}\n255\n", self.width, self.height).into_bytes();
        out.reserve(self.width as usize * self.height as usize * 3);
        for px in self.pixels.chunks_exact(4) {
            out.extend_from_slice(&px[..3]);
        }
        out
    }

    /// RGBA8 PNG. Deflate blocks are stored uncompressed, so this needs no codec dependency;
    /// it is meant for test/debug screenshots, not for shipping assets.
    pub fn export_png(&self) -> Vec<u8> {
        let (width, height) = (self.width.max(1), self.height.max(1));
        let mut raw = Vec::with_capacity((width as usize * 4 + 1) * height as usize);
        if self.width == 0 || self.height == 0 {
            raw.extend_from_slice(&[0, 0, 0, 0, 0]); // one transparent pixel
        } else {
            for row in self.pixels.chunks_exact(self.stride()) {
                raw.push(0); // filter: none
                raw.extend_from_slice(row);
            }
        }

        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA, deflate, adaptive filters, no interlace
        png_chunk(&mut out, b"IHDR", &ihdr);
        png_chunk(&mut out, b"IDAT", &zlib_stored(&raw));
        png_chunk(&mut out, b"IEND", &[]);
        out
    }

    /// The canvas as `0x00RRGGBB` words, the layout softbuffer expects. Alpha is dropped;
    /// composite the canvas over an opaque background first if it is not fully opaque.
    pub fn to_rgb_u32(&self) -> Vec<u32> {
        self.pixels.chunks_exact(4).map(rgb_u32).collect()
    }
}

fn rgb_u32(px: &[u8]) -> u32 {
    (px[0] as u32) << 16 | (px[1] as u32) << 8 | px[2] as u32
}

/// Font files tried by [`system_font`], in order.
const SYSTEM_FONT_PATHS: &[&str] = &[
    r"C:\Windows\Fonts\segoeui.ttf",
    r"C:\Windows\Fonts\arial.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/TTF/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/noto/NotoSans-Regular.ttf",
    "/System/Library/Fonts/Supplemental/Arial.ttf",
    "/System/Library/Fonts/Helvetica.ttc",
];

/// Load a TrueType/OpenType font from disk.
pub fn load_font(path: impl AsRef<Path>) -> Result<FontArc, PaintError> {
    let bytes = std::fs::read(path)?;
    FontArc::try_from_vec(bytes).map_err(PaintError::Font)
}

/// The first readable system font, cached for the life of the process.
pub fn system_font() -> Option<FontArc> {
    static FONT: OnceLock<Option<FontArc>> = OnceLock::new();
    FONT.get_or_init(|| {
        SYSTEM_FONT_PATHS
            .iter()
            .find_map(|path| load_font(path).ok())
    })
    .clone()
}

/// Owns the softbuffer surface for one window. Create once, then call
/// [`Presenter::present`] each frame; the surface keeps its back buffer between frames.
pub struct Presenter<'w> {
    surface: softbuffer::Surface<&'w tao::window::Window, &'w tao::window::Window>,
    _context: softbuffer::Context<&'w tao::window::Window>,
}

impl<'w> Presenter<'w> {
    pub fn new(window: &'w tao::window::Window) -> Result<Self, PaintError> {
        let context = softbuffer::Context::new(window).map_err(present_error)?;
        let surface = softbuffer::Surface::new(&context, window).map_err(present_error)?;
        Ok(Self {
            surface,
            _context: context,
        })
    }

    /// Upload the canvas to the window. The canvas size becomes the surface size, so a
    /// canvas smaller than the window is drawn in the top-left corner.
    pub fn present(&mut self, canvas: &Canvas) -> Result<(), PaintError> {
        let (Some(width), Some(height)) = (
            NonZeroU32::new(canvas.width),
            NonZeroU32::new(canvas.height),
        ) else {
            return Ok(());
        };
        self.surface.resize(width, height).map_err(present_error)?;
        let mut buffer = self.surface.buffer_mut().map_err(present_error)?;
        for (dst, src) in buffer.iter_mut().zip(canvas.pixels.chunks_exact(4)) {
            *dst = rgb_u32(src);
        }
        buffer.present().map_err(present_error)
    }
}

fn present_error(error: softbuffer::SoftBufferError) -> PaintError {
    PaintError::Present(error.to_string())
}

/// Errors from font loading, file output or window presentation.
#[derive(Debug)]
pub enum PaintError {
    Io(io::Error),
    Font(ab_glyph::InvalidFont),
    Present(String),
}

impl fmt::Display for PaintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "paint io error: {e}"),
            Self::Font(e) => write!(f, "paint font error: {e}"),
            Self::Present(e) => write!(f, "paint present error: {e}"),
        }
    }
}

impl std::error::Error for PaintError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Font(e) => Some(e),
            Self::Present(_) => None,
        }
    }
}

impl From<io::Error> for PaintError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

// --- minimal PNG encoder ---------------------------------------------------

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// A zlib stream whose deflate payload is stored (uncompressed) in 64 KiB blocks.
fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01]; // CMF/FLG: deflate, 32K window, no dictionary, fastest
    if raw.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    }
    let mut chunks = raw.chunks(0xFFFF).peekable();
    while let Some(chunk) = chunks.next() {
        let last = chunks.peek().is_none();
        out.push(u8::from(last));
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, entry) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *entry = c;
    }
    let mut crc = u32::MAX;
    for &byte in data {
        crc = table[((crc ^ byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn black_canvas(width: u32, height: u32) -> Canvas {
        let mut canvas = Canvas::new(width, height);
        canvas.clear(Color::BLACK);
        canvas
    }

    fn white_pixels(canvas: &Canvas) -> usize {
        canvas
            .pixels()
            .chunks_exact(4)
            .filter(|p| *p == [255, 255, 255, 255])
            .count()
    }

    fn require_font() -> bool {
        if system_font().is_none() {
            eprintln!("skipping: no system font found");
            return false;
        }
        true
    }

    #[test]
    fn opaque_source_replaces_destination() {
        let out = Color::rgb(10, 20, 30).over(Color::rgba(200, 100, 50, 128));
        assert_eq!(out, Color::rgb(10, 20, 30));
    }

    #[test]
    fn transparent_source_is_a_noop() {
        let dst = Color::rgba(12, 34, 56, 78);
        assert_eq!(Color::TRANSPARENT.over(dst), dst);
    }

    #[test]
    fn source_over_transparent_is_the_source() {
        let src = Color::rgba(12, 34, 56, 78);
        assert_eq!(src.over(Color::TRANSPARENT), src);
    }

    #[test]
    fn half_alpha_white_over_black_is_mid_gray() {
        let out = Color::WHITE.with_alpha(128).over(Color::BLACK);
        assert_eq!(out, Color::rgba(128, 128, 128, 255));
    }

    #[test]
    fn blended_alpha_never_drops_below_either_input() {
        let alphas = [0u8, 1, 64, 128, 200, 254, 255];
        for sa in alphas {
            for da in alphas {
                let out = Color::rgba(10, 20, 30, sa).over(Color::rgba(200, 100, 50, da));
                assert!(
                    out.a >= sa.max(da),
                    "src {sa} over dst {da} gave alpha {}",
                    out.a
                );
            }
        }
    }

    #[test]
    fn canvas_blending_writes_expected_pixel() {
        let mut canvas = black_canvas(2, 2);
        assert!(canvas.blend_pixel(1, 1, Color::WHITE.with_alpha(128)));
        assert_eq!(canvas.pixel(1, 1), Some(Color::rgba(128, 128, 128, 255)));
        assert!(!canvas.blend_pixel(-1, 0, Color::WHITE));
        assert!(!canvas.blend_pixel(0, 2, Color::WHITE));
    }

    #[test]
    fn rect_is_clipped_to_canvas() {
        let mut canvas = black_canvas(10, 10);

        canvas.fill_rect(-3, -3, 5, 5, Color::WHITE);
        assert_eq!(white_pixels(&canvas), 4, "only the 2x2 corner is visible");

        canvas.fill_rect(8, 8, 10, 10, Color::WHITE);
        assert_eq!(white_pixels(&canvas), 8, "clipped to the 2x2 bottom-right");

        canvas.fill_rect(20, 20, 5, 5, Color::WHITE);
        canvas.fill_rect(0, 0, 0, 5, Color::WHITE);
        canvas.fill_rect(0, 0, 5, 0, Color::WHITE);
        canvas.fill_rect(0, 0, 5, 5, Color::TRANSPARENT);
        assert_eq!(white_pixels(&canvas), 8, "nothing outside or empty is drawn");
    }

    #[test]
    fn rect_with_alpha_blends_over_background() {
        let mut canvas = black_canvas(1, 1);
        canvas.fill_rect(0, 0, 1, 1, Color::WHITE.with_alpha(128));
        assert_eq!(canvas.pixel(0, 0), Some(Color::rgba(128, 128, 128, 255)));
    }

    #[test]
    fn text_produces_non_zero_coverage() {
        if !require_font() {
            return;
        }
        let mut canvas = Canvas::new(96, 96);
        canvas.clear(Color::TRANSPARENT);
        canvas.draw_text(4.0, 72.0, "Ag", 48.0, Color::WHITE);
        let covered = canvas.pixels().chunks_exact(4).filter(|p| p[3] > 0).count();
        assert!(covered > 100, "expected glyph coverage, got {covered} pixels");
        // Partial coverage means anti-aliased edges, not just fully covered pixels.
        let partial = canvas
            .pixels()
            .chunks_exact(4)
            .filter(|p| p[3] > 0 && p[3] < 255)
            .count();
        assert!(partial > 0, "expected anti-aliased edge pixels");
    }

    #[test]
    fn advances_increase_monotonically() {
        if !require_font() {
            return;
        }
        let mut canvas = Canvas::new(240, 96);
        let prefixes = ["H", "He", "Hel", "Hell", "Hello"];
        let widths: Vec<f32> = prefixes
            .iter()
            .map(|s| canvas.measure_text(s, 32.0))
            .collect();
        assert!(widths[0] > 0.0, "a glyph must advance");
        assert!(canvas.measure_text(" ", 32.0) > 0.0, "a space must advance");
        for pair in widths.windows(2) {
            assert!(pair[1] > pair[0], "{:?} must advance", pair);
        }
        let end = canvas.draw_text(2.0, 64.0, "Hello", 32.0, Color::WHITE);
        assert!(
            (end - 2.0 - widths[4]).abs() < 0.01,
            "draw_text pen {end} should match measured width {}",
            2.0 + widths[4]
        );
    }

    #[test]
    fn text_moves_with_x() {
        if !require_font() {
            return;
        }
        let leftmost = |x: f32| {
            let mut canvas = Canvas::new(120, 64);
            canvas.draw_text(x, 48.0, "M", 40.0, Color::WHITE);
            (0..canvas.width() as i32)
                .find(|&px| (0..canvas.height() as i32).any(|py| {
                    canvas.pixel(px, py).is_some_and(|p| p.a > 0)
                }))
                .expect("glyph must cover something")
        };
        let (a, b) = (leftmost(0.0), leftmost(20.0));
        assert_eq!(b - a, 20, "subpixel positioning should shift the glyph by x");
    }

    #[test]
    fn ppm_has_header_and_rgb_payload() {
        let canvas = black_canvas(2, 2);
        let ppm = canvas.export_ppm();
        assert!(ppm.starts_with(b"P6\n2 2\n255\n"));
        assert_eq!(ppm.len(), 11 + 2 * 2 * 3);
        assert!(ppm[11..].iter().all(|&b| b == 0));
    }

    #[test]
    fn png_round_trips_through_stored_deflate() {
        let mut canvas = black_canvas(3, 2);
        canvas.fill_rect(1, 1, 1, 1, Color::rgb(255, 0, 128));

        let png = canvas.export_png();
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

        let mut pos = 8;
        let mut kinds = Vec::new();
        let mut idat = Vec::new();
        while pos < png.len() {
            let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
            let kind = &png[pos + 4..pos + 8];
            let data = &png[pos + 8..pos + 8 + len];
            let crc = u32::from_be_bytes(png[pos + 8 + len..pos + 12 + len].try_into().unwrap());
            assert_eq!(crc, crc32(&png[pos + 4..pos + 8 + len]), "chunk CRC");
            kinds.push(kind.to_vec());
            if kind == b"IDAT" {
                idat.extend_from_slice(data);
            }
            pos += 12 + len;
        }
        assert_eq!(pos, png.len());
        assert_eq!(kinds, [b"IHDR".to_vec(), b"IDAT".to_vec(), b"IEND".to_vec()]);
        assert_eq!(&png[16..20], &3u32.to_be_bytes(), "IHDR width");
        assert_eq!(&png[20..24], &2u32.to_be_bytes(), "IHDR height");

        // Decode the stored-block zlib stream and unfilter the scanlines.
        assert_eq!(&idat[..2], &[0x78, 0x01]);
        let mut raw = Vec::new();
        let mut pos = 2;
        loop {
            let header = idat[pos];
            assert_eq!(header >> 1, 0, "expected a stored deflate block");
            let len = u16::from_le_bytes([idat[pos + 1], idat[pos + 2]]) as usize;
            let nlen = u16::from_le_bytes([idat[pos + 3], idat[pos + 4]]);
            assert_eq!(nlen, !(len as u16));
            raw.extend_from_slice(&idat[pos + 5..pos + 5 + len]);
            pos += 5 + len;
            if header & 1 == 1 {
                break;
            }
        }
        assert_eq!(
            u32::from_be_bytes(idat[pos..pos + 4].try_into().unwrap()),
            adler32(&raw)
        );
        assert_eq!(pos + 4, idat.len());

        let stride = canvas.stride();
        assert_eq!(raw.len(), (stride + 1) * canvas.height() as usize);
        for (row, filtered) in raw.chunks_exact(stride + 1).enumerate() {
            assert_eq!(filtered[0], 0, "filter type none");
            assert_eq!(&filtered[1..], &canvas.pixels()[row * stride..(row + 1) * stride]);
        }
    }

    #[test]
    fn rgb_words_are_packed_0rgb() {
        let mut canvas = Canvas::new(2, 1);
        canvas.clear(Color::rgba(0x12, 0x34, 0x56, 0x7F));
        canvas.fill_rect(1, 0, 1, 1, Color::rgb(0xAB, 0xCD, 0xEF));
        assert_eq!(canvas.to_rgb_u32(), vec![0x0012_3456, 0x00AB_CDEF]);
    }

    #[test]
    fn png_of_empty_canvas_is_one_transparent_pixel() {
        let png = Canvas::new(0, 0).export_png();
        assert_eq!(&png[16..20], &1u32.to_be_bytes());
        assert_eq!(&png[20..24], &1u32.to_be_bytes());
    }
}
