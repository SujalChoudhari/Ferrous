//! Ferrous DOM & Rendering Engine
//!
//! Provides a live DOM tree, CSS styling, `taffy` layout, `tiny-skia` 2D rasterization,
//! PNG/JPEG/WebP/SVG image decoding, `<canvas>` 2D, and `winit` + `softbuffer` windowing.

pub mod dom;
pub mod layout;
pub mod media;
pub mod raster;
pub mod style;
pub mod text;
pub mod window;

use std::collections::HashMap;

use dom::{DomTree, NodeId, parse_html_into};
use layout::LayoutResult;
use media::{Canvas2d, DecodedImage, decode_image};
use raster::render_to_pixmap;

/// High-level browser document owning the DOM tree, decoded images, canvases, and layout/raster state.
#[derive(Debug)]
pub struct Document {
    pub title: String,
    pub viewport_width: u32,
    pub viewport_height: u32,
    pub tree: DomTree,
    pub body_id: NodeId,
    pub head_id: NodeId,
    pub images: HashMap<String, DecodedImage>,
    pub canvases: HashMap<NodeId, Canvas2d>,
    pub extra_css: Vec<String>,
    cached_rules: Option<Vec<style::CssRule>>,
    pub last_layout: Option<LayoutResult>,
    pub dirty: bool,
}

impl Default for Document {
    fn default() -> Self {
        Self::new("Ferrous")
    }
}

impl Document {
    pub fn new(title: impl Into<String>) -> Self {
        let mut tree = DomTree::new();
        let html = tree.create_element("html");
        let head = tree.create_element("head");
        let body = tree.create_element("body");
        tree.append_child(tree.root, html);
        tree.append_child(html, head);
        tree.append_child(html, body);

        Self {
            title: title.into(),
            viewport_width: 1024,
            viewport_height: 768,
            tree,
            body_id: body,
            head_id: head,
            images: HashMap::new(),
            canvases: HashMap::new(),
            extra_css: Vec::new(),
            cached_rules: None,
            last_layout: None,
            dirty: true,
        }
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn invalidate_styles(&mut self) {
        self.cached_rules = None;
        self.dirty = true;
    }

    /// Append an external stylesheet string loaded from VirtualFs or network.
    pub fn add_stylesheet(&mut self, css: &str) {
        if !css.trim().is_empty() {
            self.extra_css.push(css.to_string());
            self.cached_rules = None;
            self.dirty = true;
        }
    }

    /// Load an `index.html` document string into the DOM tree.
    pub fn load_html(&mut self, html: &str) {
        self.tree = DomTree::new();
        self.extra_css.clear();
        self.cached_rules = None;
        let root = self.tree.root;
        parse_html_into(&mut self.tree, root, html);
        if let Some(b) = self.tree.query_selector(self.tree.root, "body") {
            self.body_id = b;
        } else {
            let b = self.tree.create_element("body");
            let parent = self
                .tree
                .query_selector(self.tree.root, "html")
                .unwrap_or(self.tree.root);
            self.tree.append_child(parent, b);
            self.body_id = b;
        }
        if let Some(h) = self.tree.query_selector(self.tree.root, "head") {
            self.head_id = h;
        } else {
            let h = self.tree.create_element("head");
            let parent = self
                .tree
                .query_selector(self.tree.root, "html")
                .unwrap_or(self.tree.root);
            self.tree.append_child(parent, h);
            self.head_id = h;
        }
        if let Some(t) = self.tree.query_selector(self.tree.root, "title") {
            let title_txt = self.tree.text_content(t);
            if !title_txt.trim().is_empty() {
                self.title = title_txt.trim().to_string();
            }
        }
    }

    /// Register and decode an image asset (`png`, `jpeg`, `webp`, `svg`) under `src`.
    pub fn register_image(&mut self, src: &str, bytes: &[u8]) -> Result<(), String> {
        let decoded = decode_image(bytes)?;
        self.images.insert(src.to_string(), decoded);
        self.dirty = true;
        Ok(())
    }

    fn ensure_rules(&mut self) -> &[style::CssRule] {
        if self.cached_rules.is_none() {
            self.cached_rules = Some(self.tree.collect_style_rules_with_extra(&self.extra_css));
        }
        self.cached_rules.as_deref().unwrap()
    }

    /// Recompute layout for the current viewport and return the `LayoutResult`.
    pub fn layout(&mut self) -> &LayoutResult {
        self.ensure_rules();
        let rules = self.cached_rules.as_deref().unwrap();
        let res = layout::compute_layout_with_rules(
            &self.tree,
            rules,
            self.viewport_width as f32,
            self.viewport_height as f32,
        );
        self.last_layout = Some(res);
        self.last_layout.as_ref().unwrap()
    }

    /// Render the current DOM + layout to an RGBA8 pixel buffer (`width * height * 4`).
    pub fn render_rgba(&mut self) -> Vec<u8> {
        self.ensure_rules();
        let rules = self.cached_rules.as_deref().unwrap();
        let layout = layout::compute_layout_with_rules(
            &self.tree,
            rules,
            self.viewport_width as f32,
            self.viewport_height as f32,
        );
        let pix = render_to_pixmap(
            &self.tree,
            &layout,
            &self.images,
            &self.canvases,
            self.viewport_width,
            self.viewport_height,
        );
        self.last_layout = Some(layout);
        self.dirty = false;
        pix.take()
    }

    /// Render the current viewport and save it as a PNG file.
    pub fn save_png(&mut self, path: &std::path::Path) -> Result<(), String> {
        let rgba = self.render_rgba();
        image::save_buffer(
            path,
            &rgba,
            self.viewport_width,
            self.viewport_height,
            image::ColorType::Rgba8,
        )
        .map_err(|e| format!("failed to save PNG {}: {e}", path.display()))
    }

    /// Hit-test `(x, y)` against the latest layout.
    pub fn hit_test(&mut self, x: f32, y: f32) -> Option<NodeId> {
        if self.last_layout.is_none() {
            self.layout();
        }
        self.last_layout.as_ref()?.hit_test(x, y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_document_and_renders_flexbox_layout() {
        let mut doc = Document::new("Ferrous");
        doc.viewport_width = 320;
        doc.viewport_height = 200;
        doc.load_html(
            r#"<html><body>
                <div id="box" style="display: flex; width: 100px; height: 50px; background-color: #2563eb;">
                    <span>HI</span>
                </div>
            </body></html>"#,
        );
        let box_id = doc.tree.query_selector(doc.tree.root, "#box").unwrap();
        let span_id = doc.tree.query_selector(doc.tree.root, "span").unwrap();
        let rgba = doc.render_rgba();
        assert_eq!(rgba.len(), 320 * 200 * 4);
        let layout_box = doc.last_layout.as_ref().unwrap().boxes.get(&box_id).unwrap();
        assert_eq!(layout_box.width, 100.0);
        assert_eq!(layout_box.height, 50.0);
        assert_eq!(doc.hit_test(5.0, 5.0), Some(span_id));
        assert_eq!(doc.hit_test(50.0, 40.0), Some(box_id));
        let px_idx = (10 * 320 + 50) * 4;
        assert_eq!(&rgba[px_idx..px_idx + 4], &[37, 99, 235, 255]);
    }
}
