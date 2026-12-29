//! Image decoding (PNG, JPEG, WebP, SVG) and `<canvas>` 2D raster context.

use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::style::parse_color;

#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Decode PNG, JPEG, WebP, or SVG bytes into an RGBA8 buffer.
pub fn decode_image(bytes: &[u8]) -> Result<DecodedImage, String> {
    let trimmed = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map(|i| &bytes[i..])
        .unwrap_or(bytes);

    if trimmed.starts_with(b"<svg") || trimmed.starts_with(b"<?xml") {
        let opt = resvg::usvg::Options::default();
        let tree = resvg::usvg::Tree::from_data(bytes, &opt)
            .map_err(|e| format!("SVG parse error: {e}"))?;
        let size = tree.size().to_int_size();
        let mut pixmap = Pixmap::new(size.width().max(1), size.height().max(1))
            .ok_or_else(|| "failed to allocate SVG pixmap".to_string())?;
        resvg::render(&tree, Transform::default(), &mut pixmap.as_mut());
        return Ok(DecodedImage {
            width: pixmap.width(),
            height: pixmap.height(),
            rgba: pixmap.take(),
        });
    }

    let img = image::load_from_memory(bytes).map_err(|e| format!("image decode error: {e}"))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(DecodedImage {
        width,
        height,
        rgba: rgba.into_raw(),
    })
}

/// 2D raster canvas backed by `tiny_skia::Pixmap`.
#[derive(Debug, Clone)]
pub struct Canvas2d {
    pub width: u32,
    pub height: u32,
    pub pixmap: Pixmap,
    pub fill_color: [u8; 4],
    pub stroke_color: [u8; 4],
    pub line_width: f32,
    path_builder: Option<PathBuilder>,
}

impl Canvas2d {
    pub fn new(width: u32, height: u32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        Self {
            width: w,
            height: h,
            pixmap: Pixmap::new(w, h).expect("valid canvas dimensions"),
            fill_color: [0, 0, 0, 255],
            stroke_color: [0, 0, 0, 255],
            line_width: 1.0,
            path_builder: None,
        }
    }

    pub fn set_fill_style(&mut self, color_str: &str) {
        if let Some(c) = parse_color(color_str) {
            self.fill_color = c;
        }
    }

    pub fn set_stroke_style(&mut self, color_str: &str) {
        if let Some(c) = parse_color(color_str) {
            self.stroke_color = c;
        }
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let Some(rect) = Rect::from_xywh(x, y, w, h) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(
            self.fill_color[0],
            self.fill_color[1],
            self.fill_color[2],
            self.fill_color[3],
        ));
        self.pixmap
            .fill_rect(rect, &paint, Transform::identity(), None);
    }

    pub fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let Some(rect) = Rect::from_xywh(x, y, w, h) else {
            return;
        };
        let mut pb = PathBuilder::new();
        pb.push_rect(rect);
        let Some(path) = pb.finish() else {
            return;
        };
        let mut paint = Paint {
            anti_alias: true,
            ..Paint::default()
        };
        paint.set_color(Color::from_rgba8(
            self.stroke_color[0],
            self.stroke_color[1],
            self.stroke_color[2],
            self.stroke_color[3],
        ));
        let stroke = Stroke {
            width: self.line_width.max(1.01),
            ..Stroke::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    pub fn clear_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let Some(rect) = Rect::from_xywh(x, y, w, h) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(0, 0, 0, 0));
        paint.blend_mode = tiny_skia::BlendMode::Clear;
        self.pixmap
            .fill_rect(rect, &paint, Transform::identity(), None);
    }

    pub fn begin_path(&mut self) {
        self.path_builder = Some(PathBuilder::new());
    }

    pub fn move_to(&mut self, x: f32, y: f32) {
        if let Some(pb) = &mut self.path_builder {
            pb.move_to(x, y);
        }
    }

    pub fn line_to(&mut self, x: f32, y: f32) {
        if let Some(pb) = &mut self.path_builder {
            pb.line_to(x, y);
        }
    }

    pub fn fill(&mut self) {
        let Some(pb) = self.path_builder.take() else {
            return;
        };
        let Some(path) = pb.finish() else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(
            self.fill_color[0],
            self.fill_color[1],
            self.fill_color[2],
            self.fill_color[3],
        ));
        self.pixmap.fill_path(
            &path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    pub fn stroke(&mut self) {
        let Some(pb) = self.path_builder.take() else {
            return;
        };
        let Some(path) = pb.finish() else {
            return;
        };
        let mut paint = Paint {
            anti_alias: true,
            ..Paint::default()
        };
        paint.set_color(Color::from_rgba8(
            self.stroke_color[0],
            self.stroke_color[1],
            self.stroke_color[2],
            self.stroke_color[3],
        ));
        let stroke = Stroke {
            width: self.line_width.max(1.01),
            ..Stroke::default()
        };
        self.pixmap
            .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}
