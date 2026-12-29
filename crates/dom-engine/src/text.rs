//! TrueType/OpenType system font discovery, glyph measurement, and anti-aliased rasterization.

use std::sync::OnceLock;

use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Transform};
use ttf_parser::{Face, OutlineBuilder};

struct LoadedFont {
    data: Vec<u8>,
    face_index: u32,
}

static UI_FONT: OnceLock<Option<LoadedFont>> = OnceLock::new();

fn load_system_ui_font() -> Option<LoadedFont> {
    // Fast direct paths for crisp modern UI sans-serif fonts on Windows/Linux/macOS.
    let direct_candidates = [
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arial.ttf",
        r"C:\Windows\Fonts\calibri.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
        "/System/Library/Fonts/Helvetica.ttc",
    ];
    for path in direct_candidates {
        if let Ok(bytes) = std::fs::read(path)
            && Face::parse(&bytes, 0).is_ok()
        {
            return Some(LoadedFont {
                data: bytes,
                face_index: 0,
            });
        }
    }

    // Fallback: query fontdb for any system sans-serif face.
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let query = fontdb::Query {
        families: &[
            fontdb::Family::Name("Segoe UI"),
            fontdb::Family::Name("Roboto"),
            fontdb::Family::Name("Helvetica Neue"),
            fontdb::Family::Name("Arial"),
            fontdb::Family::SansSerif,
        ],
        weight: fontdb::Weight::NORMAL,
        stretch: fontdb::Stretch::Normal,
        style: fontdb::Style::Normal,
    };
    let id = db.query(&query)?;
    let face_info = db.face(id)?;
    let face_index = face_info.index;
    let data = match &face_info.source {
        fontdb::Source::Binary(b) => b.as_ref().as_ref().to_vec(),
        fontdb::Source::File(p) => std::fs::read(p).ok()?,
        fontdb::Source::SharedFile(p, _) => std::fs::read(p).ok()?,
    };
    Face::parse(&data, face_index).ok()?;
    Some(LoadedFont { data, face_index })
}

fn ui_font() -> Option<&'static LoadedFont> {
    UI_FONT.get_or_init(load_system_ui_font).as_ref()
}

struct SkiaOutlineBuilder {
    pb: PathBuilder,
    scale: f32,
    tx: f32,
    ty: f32,
}

impl SkiaOutlineBuilder {
    #[inline]
    fn px(&self, x: f32) -> f32 {
        self.tx + x * self.scale
    }
    #[inline]
    fn py(&self, y: f32) -> f32 {
        self.ty - y * self.scale
    }
}

impl OutlineBuilder for SkiaOutlineBuilder {
    fn move_to(&mut self, x: f32, y: f32) {
        self.pb.move_to(self.px(x), self.py(y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.pb.line_to(self.px(x), self.py(y));
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.pb
            .quad_to(self.px(x1), self.py(y1), self.px(x), self.py(y));
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.pb.cubic_to(
            self.px(x1),
            self.py(y1),
            self.px(x2),
            self.py(y2),
            self.px(x),
            self.py(y),
        );
    }

    fn close(&mut self) {
        self.pb.close();
    }
}

/// Normalize HTML text whitespace (collapse runs of newlines/tabs/spaces).
pub fn normalize_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Measure `(width, height)` in pixels of a single line of text at `font_size`.
pub fn measure_text(text: &str, font_size: f32) -> (f32, f32) {
    let clean = normalize_whitespace(text);
    if clean.is_empty() {
        return (0.0, 0.0);
    }
    let size = font_size.max(8.0);
    if let Some(font) = ui_font()
        && let Ok(face) = Face::parse(&font.data, font.face_index)
    {
        let upem = f32::from(face.units_per_em().max(1));
        let scale = size / upem;
        let mut width = 0.0f32;
        for ch in clean.chars() {
            if let Some(gid) = face.glyph_index(ch) {
                width += f32::from(face.glyph_hor_advance(gid).unwrap_or(0)) * scale;
            } else {
                width += size * 0.5;
            }
        }
        let line_h = (size * 1.35).ceil();
        return (width.ceil(), line_h);
    }
    let bmp_scale = (size / 8.0).round().max(1.0);
    let width = (clean.chars().count() as f32) * 6.0 * bmp_scale;
    (width, (7.0 * bmp_scale + 4.0).ceil())
}

/// Render crisp anti-aliased text using the loaded system TrueType font.
/// Returns `true` if rendered via TTF, or `false` if no system font is available.
pub fn draw_text_ttf(
    pixmap: &mut Pixmap,
    text: &str,
    x: f32,
    y: f32,
    font_size: f32,
    rgba: [u8; 4],
) -> bool {
    let Some(font) = ui_font() else {
        return false;
    };
    let Ok(face) = Face::parse(&font.data, font.face_index) else {
        return false;
    };
    let clean = normalize_whitespace(text);
    if clean.is_empty() {
        return true;
    }

    let size = font_size.max(8.0);
    let upem = f32::from(face.units_per_em().max(1));
    let scale = size / upem;
    let ascender = f32::from(face.ascender()) * scale;
    let baseline_y = y + ascender;

    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    paint.set_color(Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]));

    let mut cx = x;
    for ch in clean.chars() {
        if let Some(gid) = face.glyph_index(ch) {
            let mut builder = SkiaOutlineBuilder {
                pb: PathBuilder::new(),
                scale,
                tx: cx,
                ty: baseline_y,
            };
            if face.outline_glyph(gid, &mut builder).is_some()
                && let Some(path) = builder.pb.finish()
            {
                pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
            }
            cx += f32::from(face.glyph_hor_advance(gid).unwrap_or(0)) * scale;
        } else {
            cx += size * 0.5;
        }
    }
    true
}
