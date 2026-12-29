//! 2D software rasterizer powered by `tiny-skia`, `resvg`, and system TrueType fonts.

use std::collections::HashMap;

use tiny_skia::{
    Color, FillRule, Paint, PathBuilder, Pixmap, PixmapPaint, Rect, Stroke, Transform,
};

use crate::{
    dom::{DomTree, NodeId, NodeKind},
    layout::LayoutResult,
    media::{Canvas2d, DecodedImage},
    style::{DisplayMode, TextAlign},
    text::{draw_text_ttf, measure_text, normalize_whitespace},
};

fn apply_opacity(rgba: [u8; 4], opacity: f32) -> [u8; 4] {
    if opacity >= 0.999 {
        rgba
    } else {
        let a = (f32::from(rgba[3]) * opacity.clamp(0.0, 1.0)).round() as u8;
        [rgba[0], rgba[1], rgba[2], a]
    }
}

/// Render `tree` + `layout` into an RGBA8 `Pixmap` of size `(width, height)`.
pub fn render_to_pixmap(
    tree: &DomTree,
    layout: &LayoutResult,
    images: &HashMap<String, DecodedImage>,
    canvases: &HashMap<NodeId, Canvas2d>,
    width: u32,
    height: u32,
) -> Pixmap {
    let mut pixmap = Pixmap::new(width.max(1), height.max(1)).expect("valid viewport");

    // Fill viewport with body/html background color if specified, otherwise crisp white.
    let mut root_bg = Color::WHITE;
    for tag in ["html", "body"] {
        if let Some(id) = tree.query_selector(tree.root, tag)
            && let Some(st) = layout.styles.get(&id)
            && let Some(bg) = st.background_color
            && bg[3] > 0
        {
            root_bg = Color::from_rgba8(bg[0], bg[1], bg[2], bg[3]);
        }
    }
    pixmap.fill(root_bg);

    for &id in &layout.order {
        let Some(node) = tree.nodes.get(&id) else {
            continue;
        };
        let Some(b) = layout.boxes.get(&id) else {
            continue;
        };
        let style = layout.styles.get(&id).cloned().unwrap_or_default();
        if style.display == DisplayMode::None || style.opacity <= 0.01 || b.width <= 0.0 || b.height <= 0.0 {
            continue;
        }

        // Background fill
        if let Some(bg) = style.background_color {
            let bg = apply_opacity(bg, style.opacity);
            if bg[3] > 0 {
                fill_rounded_rect(&mut pixmap, b.x, b.y, b.width, b.height, style.border_radius, bg);
            }
        }

        // Border stroke
        if style.border_width > 0.0 {
            let bc = apply_opacity(style.border_color, style.opacity);
            if bc[3] > 0 {
                stroke_rounded_rect(
                    &mut pixmap,
                    b.x,
                    b.y,
                    b.width,
                    b.height,
                    style.border_radius,
                    style.border_width,
                    bc,
                );
            }
        }

        // <progress> bar rendering
        if node.tag == "progress" {
            let track_bg = style.background_color.unwrap_or([226, 232, 240, 255]);
            let r = (b.height * 0.5).max(style.border_radius);
            fill_rounded_rect(&mut pixmap, b.x, b.y, b.width, b.height, r, track_bg);
            let max_v = node
                .attrs
                .get("max")
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(100.0)
                .max(0.001);
            let val = node
                .attrs
                .get("value")
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(0.0)
                .clamp(0.0, max_v);
            let frac = (val / max_v).clamp(0.0, 1.0);
            if frac > 0.01 {
                fill_rounded_rect(
                    &mut pixmap,
                    b.x,
                    b.y,
                    (b.width * frac).max(b.height),
                    b.height,
                    r,
                    [0, 168, 132, 255],
                );
            }
            continue;
        }

        // Inline <svg> rendering via resvg
        if node.tag == "svg" {
            let svg_markup = tree.serialize_svg(id, style.color);
            draw_inline_svg(&mut pixmap, &svg_markup, b.x, b.y, b.width, b.height);
            continue;
        }

        // <img> rendering
        if node.tag == "img"
            && let Some(src) = node.attrs.get("src")
            && let Some(decoded) = images.get(src)
        {
            draw_rgba_scaled(
                &mut pixmap,
                &decoded.rgba,
                decoded.width,
                decoded.height,
                b.x,
                b.y,
                b.width,
                b.height,
            );
        }

        // <canvas> rendering
        if node.tag == "canvas"
            && let Some(canvas) = canvases.get(&id)
        {
            draw_rgba_scaled(
                &mut pixmap,
                canvas.pixmap.data(),
                canvas.width,
                canvas.height,
                b.x,
                b.y,
                b.width,
                b.height,
            );
        }

        let fg = apply_opacity(style.color, style.opacity);
        let content_w = (b.width - style.padding[1] - style.padding[3]).max(0.0);

        // <input> value text
        if node.tag == "input"
            && let Some(val) = node.attrs.get("value")
        {
            draw_aligned_text(
                &mut pixmap,
                val,
                b.x + style.padding[3],
                b.y + style.padding[0],
                content_w,
                style.font_size,
                fg,
                style.text_align,
            );
        }

        // Direct text children — draw each at its own taffy layout box so sibling icons don't overlap.
        for &ch_id in &node.children {
            if let Some(ch) = tree.nodes.get(&ch_id)
                && ch.kind == NodeKind::Text
            {
                let clean = normalize_whitespace(&ch.text);
                if !clean.is_empty() {
                    let (tx, ty, tw_box) = if let Some(tb) = layout.boxes.get(&ch_id) {
                        if node.children.len() == 1 {
                            (tb.x, tb.y, content_w)
                        } else {
                            (tb.x, tb.y, tb.width)
                        }
                    } else {
                        (b.x + style.padding[3], b.y + style.padding[0], content_w)
                    };
                    draw_aligned_text(
                        &mut pixmap,
                        &clean,
                        tx,
                        ty,
                        tw_box,
                        style.font_size,
                        fg,
                        style.text_align,
                    );
                }
            }
        }
    }

    pixmap
}

fn draw_inline_svg(dst: &mut Pixmap, svg: &str, x: f32, y: f32, w: f32, h: f32) {
    let opt = resvg::usvg::Options::default();
    let Ok(tree) = resvg::usvg::Tree::from_str(svg, &opt) else {
        return;
    };
    let size = tree.size();
    let sw = size.width().max(1.0);
    let sh = size.height().max(1.0);
    let sx = w / sw;
    let sy = h / sh;
    let ts = Transform::from_scale(sx, sy).post_translate(x, y);
    resvg::render(&tree, ts, &mut dst.as_mut());
}

#[allow(clippy::too_many_arguments)]
fn draw_aligned_text(
    pixmap: &mut Pixmap,
    text: &str,
    x: f32,
    y: f32,
    box_w: f32,
    font_size: f32,
    rgba: [u8; 4],
    align: TextAlign,
) {
    let draw_x = match align {
        TextAlign::Left => x,
        TextAlign::Center => {
            let (tw, _) = measure_text(text, font_size);
            x + ((box_w - tw) * 0.5).max(0.0)
        }
        TextAlign::Right => {
            let (tw, _) = measure_text(text, font_size);
            x + (box_w - tw).max(0.0)
        }
    };
    if !draw_text_ttf(pixmap, text, draw_x, y, font_size, rgba) {
        draw_text_bitmap(pixmap, text, draw_x, y, font_size, rgba);
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let mut pb = PathBuilder::new();
    if r <= 0.1 {
        let rect = Rect::from_xywh(x, y, w, h)?;
        pb.push_rect(rect);
    } else {
        let k = 0.5522848 * r;
        pb.move_to(x + r, y);
        pb.line_to(x + w - r, y);
        pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
        pb.line_to(x + w, y + h - r);
        pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
        pb.line_to(x + r, y + h);
        pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
        pb.line_to(x, y + r);
        pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
        pb.close();
    }
    pb.finish()
}

fn fill_rounded_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, rgba: [u8; 4]) {
    let Some(path) = rounded_rect_path(x, y, w, h, r) else {
        return;
    };
    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    paint.set_color(Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]));
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}

#[allow(clippy::too_many_arguments)]
fn stroke_rounded_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    width: f32,
    rgba: [u8; 4],
) {
    let Some(path) = rounded_rect_path(x, y, w, h, r) else {
        return;
    };
    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    paint.set_color(Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]));
    // Avoid tiny-skia 0.11 hairline_aa debug_assert panic when stroke width <= 1.0 on subpixel geometry.
    let stroke = Stroke {
        width: width.max(1.01),
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

#[allow(clippy::too_many_arguments)]
fn draw_rgba_scaled(
    dst: &mut Pixmap,
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) {
    if src_w == 0 || src_h == 0 || rgba.len() != (src_w * src_h * 4) as usize {
        return;
    }
    let Some(mut src_pix) = Pixmap::new(src_w, src_h) else {
        return;
    };
    // Convert straight RGBA to premultiplied RGBA for tiny-skia
    let dst_bytes = src_pix.data_mut();
    for (src_px, dst_px) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst_bytes.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = u16::from(src_px[3]);
        dst_px[0] = ((u16::from(src_px[0]) * a) / 255) as u8;
        dst_px[1] = ((u16::from(src_px[1]) * a) / 255) as u8;
        dst_px[2] = ((u16::from(src_px[2]) * a) / 255) as u8;
        dst_px[3] = src_px[3];
    }
    let sx = w / (src_w as f32);
    let sy = h / (src_h as f32);
    let ts = Transform::from_scale(sx, sy).post_translate(x, y);
    dst.draw_pixmap(0, 0, src_pix.as_ref(), &PixmapPaint::default(), ts, None);
}

/// Fallback crisp 5x7 bitmap glyph renderer when no system TrueType font is found.
fn draw_text_bitmap(pixmap: &mut Pixmap, text: &str, x: f32, y: f32, font_size: f32, rgba: [u8; 4]) {
    let scale = (font_size / 8.0).round().max(1.0);
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]));
    let mut cx = x.round();
    let py = y.round();
    for ch in text.chars() {
        if ch == ' ' {
            cx += 6.0 * scale;
            continue;
        }
        let glyph = glyph_5x7(ch);
        for (row, &bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits >> (4 - col)) & 1 == 1
                    && let Some(rect) = Rect::from_xywh(
                        cx + (col as f32) * scale,
                        py + (row as f32) * scale,
                        scale,
                        scale,
                    )
                {
                    pixmap.fill_rect(rect, &paint, Transform::identity(), None);
                }
            }
        }
        cx += 6.0 * scale;
    }
}

fn glyph_5x7(c: char) -> [u8; 7] {
    match c.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0E],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x04],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x08],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        _ => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F],
    }
}
