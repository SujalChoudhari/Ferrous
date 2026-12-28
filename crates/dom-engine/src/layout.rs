//! Flexbox/Grid/Block layout engine powered by `taffy`.

use std::collections::HashMap;

use taffy::{
    AlignContent, AlignItems, AvailableSpace, Dimension, Display, FlexDirection,
    JustifyContent, LengthPercentage, LengthPercentageAuto, Position, Rect, Size, Style, TaffyTree,
};

use crate::{
    dom::{DomTree, NodeId, NodeKind},
    style::{AlignMode, ComputedStyle, Dim, DisplayMode, FlexDir, PositionMode},
    text::measure_text,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone)]
pub struct LayoutResult {
    pub boxes: HashMap<NodeId, LayoutBox>,
    pub styles: HashMap<NodeId, ComputedStyle>,
    pub order: Vec<NodeId>,
}

impl LayoutResult {
    /// Return the deepest visible element containing `(x, y)`.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<NodeId> {
        let mut hit = None;
        for &id in &self.order {
            if let Some(b) = self.boxes.get(&id)
                && x >= b.x
                && x <= b.x + b.width
                && y >= b.y
                && y <= b.y + b.height
            {
                hit = Some(id);
            }
        }
        hit
    }
}

fn to_dim(d: Dim) -> Dimension {
    match d {
        Dim::Auto => Dimension::auto(),
        Dim::Px(v) => Dimension::length(v),
        Dim::Percent(p) => Dimension::percent(p),
    }
}

fn to_lpa_dim(d: Dim) -> LengthPercentageAuto {
    match d {
        Dim::Auto => LengthPercentageAuto::auto(),
        Dim::Px(v) => LengthPercentageAuto::length(v),
        Dim::Percent(p) => LengthPercentageAuto::percent(p),
    }
}

fn to_lpa(v: f32) -> LengthPercentageAuto {
    LengthPercentageAuto::length(v)
}

fn to_lp(v: f32) -> LengthPercentage {
    LengthPercentage::length(v)
}

fn parse_svg_intrinsic(attrs: &HashMap<String, String>) -> (Option<f32>, Option<f32>) {
    let w = attrs
        .get("width")
        .and_then(|v| v.trim_end_matches("px").trim().parse::<f32>().ok());
    let h = attrs
        .get("height")
        .and_then(|v| v.trim_end_matches("px").trim().parse::<f32>().ok());
    if w.is_some() && h.is_some() {
        return (w, h);
    }
    if let Some(vb) = attrs.get("viewbox").or_else(|| attrs.get("viewBox")) {
        let nums: Vec<f32> = vb
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter_map(|p| p.trim().parse::<f32>().ok())
            .collect();
        if nums.len() == 4 {
            return (w.or(Some(nums[2])), h.or(Some(nums[3])));
        }
    }
    (w, h)
}

fn to_taffy_style(
    cs: &ComputedStyle,
    intrinsic_w: Option<f32>,
    intrinsic_h: Option<f32>,
    in_flex_row: bool,
    parent_centers_cross: bool,
) -> Style {
    let mut s = Style {
        display: match cs.display {
            DisplayMode::None => Display::None,
            DisplayMode::Flex => Display::Flex,
            DisplayMode::Grid => Display::Grid,
            DisplayMode::Block | DisplayMode::Inline => Display::Block,
        },
        position: match cs.position {
            PositionMode::Absolute => Position::Absolute,
            PositionMode::Relative => Position::Relative,
        },
        inset: Rect {
            top: to_lpa_dim(cs.inset[0]),
            right: to_lpa_dim(cs.inset[1]),
            bottom: to_lpa_dim(cs.inset[2]),
            left: to_lpa_dim(cs.inset[3]),
        },
        flex_direction: match cs.flex_direction {
            FlexDir::Row => FlexDirection::Row,
            FlexDir::Column => FlexDirection::Column,
        },
        justify_content: match cs.justify_content {
            AlignMode::Center => JustifyContent::CENTER,
            AlignMode::End => JustifyContent::FLEX_END,
            AlignMode::SpaceBetween => JustifyContent::SPACE_BETWEEN,
            AlignMode::Start | AlignMode::Stretch => JustifyContent::FLEX_START,
        },
        align_items: match cs.align_items {
            AlignMode::Center => AlignItems::CENTER,
            AlignMode::End => AlignItems::FLEX_END,
            AlignMode::Start | AlignMode::SpaceBetween => AlignItems::FLEX_START,
            AlignMode::Stretch => AlignItems::STRETCH,
        },
        align_content: AlignContent::FLEX_START,
        flex_grow: cs.flex_grow,
        gap: Size {
            width: to_lp(cs.gap),
            height: to_lp(cs.gap),
        },
        size: Size {
            width: match cs.width {
                Dim::Auto => intrinsic_w.map(Dimension::length).unwrap_or_else(Dimension::auto),
                other => to_dim(other),
            },
            height: match cs.height {
                Dim::Auto => intrinsic_h.map(Dimension::length).unwrap_or_else(Dimension::auto),
                other => to_dim(other),
            },
        },
        min_size: Size {
            width: to_lpa_dim(cs.min_width),
            height: to_lpa_dim(cs.min_height),
        },
        max_size: Size {
            width: to_lpa_dim(cs.max_width),
            height: to_lpa_dim(cs.max_height),
        },
        padding: Rect {
            top: to_lp(cs.padding[0]),
            right: to_lp(cs.padding[1]),
            bottom: to_lp(cs.padding[2]),
            left: to_lp(cs.padding[3]),
        },
        margin: Rect {
            top: to_lpa(cs.margin[0]),
            right: to_lpa(cs.margin[1]),
            bottom: to_lpa(cs.margin[2]),
            left: to_lpa(cs.margin[3]),
        },
        border: Rect {
            top: to_lp(cs.border_width),
            right: to_lp(cs.border_width),
            bottom: to_lp(cs.border_width),
            left: to_lp(cs.border_width),
        },
        ..Style::default()
    };
    if cs.display == DisplayMode::Block
        && !in_flex_row
        && !parent_centers_cross
        && cs.position != PositionMode::Absolute
        && cs.width == Dim::Auto
        && intrinsic_w.is_none()
    {
        s.size.width = Dimension::percent(1.0);
    }
    s
}

/// Compute layout for `tree` inside `(viewport_w, viewport_h)`.
pub fn compute_layout(tree: &DomTree, viewport_w: f32, viewport_h: f32) -> LayoutResult {
    compute_layout_with_css(tree, &[], viewport_w, viewport_h)
}

/// Compute layout using external stylesheets plus inline `<style>` rules.
pub fn compute_layout_with_css(
    tree: &DomTree,
    extra_css: &[String],
    viewport_w: f32,
    viewport_h: f32,
) -> LayoutResult {
    let rules = tree.collect_style_rules_with_extra(extra_css);
    compute_layout_with_rules(tree, &rules, viewport_w, viewport_h)
}

/// Compute layout using pre-parsed CSS rules (avoids re-parsing large stylesheets per frame).
pub fn compute_layout_with_rules(
    tree: &DomTree,
    rules: &[crate::style::CssRule],
    viewport_w: f32,
    viewport_h: f32,
) -> LayoutResult {
    let mut taffy: TaffyTree<NodeId> = TaffyTree::new();
    let mut styles: HashMap<NodeId, ComputedStyle> = HashMap::new();
    let mut dom_to_taffy: HashMap<NodeId, taffy::NodeId> = HashMap::new();
    let mut order = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn build_node(
        id: NodeId,
        tree: &DomTree,
        rules: &[crate::style::CssRule],
        parent_style: &ComputedStyle,
        in_flex_row: bool,
        parent_centers_cross: bool,
        vw: f32,
        vh: f32,
        taffy: &mut TaffyTree<NodeId>,
        styles: &mut HashMap<NodeId, ComputedStyle>,
        dom_to_taffy: &mut HashMap<NodeId, taffy::NodeId>,
        order: &mut Vec<NodeId>,
    ) -> Option<taffy::NodeId> {
        let node = tree.nodes.get(&id)?;
        if node.kind == NodeKind::Comment {
            return None;
        }
        if node.kind == NodeKind::Text {
            let (text_w, text_h) = measure_text(&node.text, parent_style.font_size);
            let st = Style {
                size: Size {
                    width: Dimension::length(text_w),
                    height: Dimension::length(text_h),
                },
                ..Style::default()
            };
            let tid = taffy.new_leaf_with_context(st, id).ok()?;
            dom_to_taffy.insert(id, tid);
            order.push(id);
            return Some(tid);
        }

        let cs = if node.kind == NodeKind::Document {
            ComputedStyle {
                display: DisplayMode::Flex,
                flex_direction: FlexDir::Column,
                width: Dim::Px(0.0),
                ..ComputedStyle::default()
            }
        } else {
            tree.compute_style_inherited(id, rules, parent_style, vw, vh)
        };

        let mut intrinsic_w = None;
        let mut intrinsic_h = None;
        if node.tag == "input" || node.tag == "button" {
            let label = node
                .attrs
                .get("value")
                .cloned()
                .unwrap_or_else(|| tree.text_content(id));
            let (tw, th) = measure_text(&label, cs.font_size);
            intrinsic_w = Some(tw.max(36.0) + cs.padding[1] + cs.padding[3]);
            intrinsic_h = Some(th.max(cs.font_size + 4.0) + cs.padding[0] + cs.padding[2]);
        } else if node.tag == "svg" {
            let (sw, sh) = parse_svg_intrinsic(&node.attrs);
            intrinsic_w = sw.or(Some(24.0));
            intrinsic_h = sh.or(Some(24.0));
        } else if (node.tag == "img" || node.tag == "canvas")
            && let (Some(w), Some(h)) = (
                node.attrs.get("width").and_then(|v| v.parse::<f32>().ok()),
                node.attrs.get("height").and_then(|v| v.parse::<f32>().ok()),
            )
        {
            intrinsic_w = Some(w);
            intrinsic_h = Some(h);
        }

        styles.insert(id, cs.clone());

        let mut child_tids = Vec::new();
        let mut cs_for_taffy = cs.clone();
        // If a Block element directly mixes inline/span/svg elements with text, lay out inline as a row.
        if cs_for_taffy.display == DisplayMode::Block && node.children.len() > 1 {
            let has_text = node.children.iter().any(|&cid| {
                tree.nodes
                    .get(&cid)
                    .is_some_and(|cn| cn.kind == NodeKind::Text && !cn.text.trim().is_empty())
            });
            let has_inline_el = node.children.iter().any(|&cid| {
                tree.nodes.get(&cid).is_some_and(|cn| {
                    cn.kind == NodeKind::Element
                        && matches!(cn.tag.as_str(), "span" | "a" | "strong" | "em" | "svg" | "img")
                })
            });
            if has_text && has_inline_el {
                cs_for_taffy.display = DisplayMode::Flex;
                cs_for_taffy.flex_direction = FlexDir::Row;
                cs_for_taffy.align_items = AlignMode::Center;
                cs_for_taffy.gap = 6.0;
            }
        }
        let child_in_flex_row =
            cs_for_taffy.display == DisplayMode::Flex && cs_for_taffy.flex_direction == FlexDir::Row;
        let child_centers_cross = cs_for_taffy.display == DisplayMode::Flex
            && cs_for_taffy.flex_direction == FlexDir::Column
            && cs_for_taffy.align_items == AlignMode::Center;
        // Treat <svg> as an atomic vector leaf — resvg renders its subtree.
        if node.tag != "svg" && cs.display != DisplayMode::None {
            for &ch in &node.children {
                if let Some(ctid) = build_node(
                    ch,
                    tree,
                    rules,
                    &cs,
                    child_in_flex_row,
                    child_centers_cross,
                    vw,
                    vh,
                    taffy,
                    styles,
                    dom_to_taffy,
                    order,
                ) {
                    child_tids.push(ctid);
                }
            }
        }

        let mut t_style = to_taffy_style(
            &cs_for_taffy,
            intrinsic_w,
            intrinsic_h,
            in_flex_row,
            parent_centers_cross,
        );
        if node.kind == NodeKind::Document {
            t_style.size.width = Dimension::length(vw);
            t_style.size.height = Dimension::length(vh);
        }

        let tid = taffy.new_with_children(t_style, &child_tids).ok()?;
        let _ = taffy.set_node_context(tid, Some(id));
        dom_to_taffy.insert(id, tid);
        order.push(id);
        Some(tid)
    }

    let root_default = ComputedStyle::default();
    let mut boxes = HashMap::new();
    if let Some(root_tid) = build_node(
        tree.root,
        tree,
        &rules,
        &root_default,
        false,
        false,
        viewport_w,
        viewport_h,
        &mut taffy,
        &mut styles,
        &mut dom_to_taffy,
        &mut order,
    ) {
        let _ = taffy.compute_layout(
            root_tid,
            Size {
                width: AvailableSpace::Definite(viewport_w),
                height: AvailableSpace::Definite(viewport_h),
            },
        );

        fn collect_boxes(
            tid: taffy::NodeId,
            offset_x: f32,
            offset_y: f32,
            taffy: &TaffyTree<NodeId>,
            boxes: &mut HashMap<NodeId, LayoutBox>,
        ) {
            let Ok(layout) = taffy.layout(tid) else {
                return;
            };
            let x = offset_x + layout.location.x;
            let y = offset_y + layout.location.y;
            if let Some(&dom_id) = taffy.get_node_context(tid) {
                boxes.insert(
                    dom_id,
                    LayoutBox {
                        x,
                        y,
                        width: layout.size.width,
                        height: layout.size.height,
                    },
                );
            }
            if let Ok(children) = taffy.children(tid) {
                for child in children {
                    collect_boxes(child, x, y, taffy, boxes);
                }
            }
        }

        collect_boxes(root_tid, 0.0, 0.0, &taffy, &mut boxes);
    }

    // Reorder `order` pre-order from root so hit_test returns deepest child last
    let mut pre_order = Vec::new();
    fn collect_pre(id: NodeId, tree: &DomTree, styles: &HashMap<NodeId, ComputedStyle>, out: &mut Vec<NodeId>) {
        if let Some(n) = tree.nodes.get(&id) {
            if let Some(cs) = styles.get(&id)
                && cs.display == DisplayMode::None
            {
                return;
            }
            if n.kind == NodeKind::Element {
                out.push(id);
            }
            // Don't recurse into <svg> children — rendered atomically by resvg.
            if n.tag == "svg" {
                return;
            }
            for &ch in &n.children {
                collect_pre(ch, tree, styles, out);
            }
        }
    }
    collect_pre(tree.root, tree, &styles, &mut pre_order);

    LayoutResult {
        boxes,
        styles,
        order: pre_order,
    }
}
