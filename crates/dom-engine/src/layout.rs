//! Flexbox/Grid/Block layout engine powered by `taffy`.

use std::collections::HashMap;

use taffy::{
    AlignContent, AlignItems, AvailableSpace, Dimension, Display, FlexDirection,
    JustifyContent, LengthPercentage, LengthPercentageAuto, Rect, Size, Style, TaffyTree,
};

use crate::{
    dom::{DomTree, NodeId, NodeKind},
    style::{AlignMode, ComputedStyle, Dim, DisplayMode, FlexDir},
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

fn to_taffy_style(cs: &ComputedStyle, intrinsic_w: Option<f32>, intrinsic_h: Option<f32>) -> Style {
    let mut s = Style {
        display: match cs.display {
            DisplayMode::None => Display::None,
            DisplayMode::Flex => Display::Flex,
            DisplayMode::Grid => Display::Grid,
            DisplayMode::Block => Display::Block,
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
    if cs.display == DisplayMode::Block && cs.width == Dim::Auto && intrinsic_w.is_none() {
        s.size.width = Dimension::percent(1.0);
    }
    s
}

/// Compute layout for `tree` inside `(viewport_w, viewport_h)`.
pub fn compute_layout(tree: &DomTree, viewport_w: f32, viewport_h: f32) -> LayoutResult {
    let rules = tree.collect_style_rules();
    let mut taffy: TaffyTree<NodeId> = TaffyTree::new();
    let mut styles: HashMap<NodeId, ComputedStyle> = HashMap::new();
    let mut dom_to_taffy: HashMap<NodeId, taffy::NodeId> = HashMap::new();
    let mut order = Vec::new();

    fn build_node(
        id: NodeId,
        tree: &DomTree,
        rules: &[crate::style::CssRule],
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
            let text_w = (node.text.trim().len() as f32) * 7.0;
            let text_h = if node.text.trim().is_empty() { 0.0 } else { 18.0 };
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
            tree.compute_style(id, rules)
        };

        let mut intrinsic_w = None;
        let mut intrinsic_h = None;
        if node.tag == "input" || node.tag == "button" {
            let label_len = node
                .attrs
                .get("value")
                .map(|s| s.len())
                .unwrap_or_else(|| tree.text_content(id).len());
            intrinsic_w = Some((label_len.max(6) as f32) * 8.0 + cs.padding[1] + cs.padding[3]);
            intrinsic_h = Some(cs.font_size + cs.padding[0] + cs.padding[2] + 6.0);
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
        for &ch in &node.children {
            if let Some(ctid) = build_node(ch, tree, rules, taffy, styles, dom_to_taffy, order) {
                child_tids.push(ctid);
            }
        }

        let mut t_style = to_taffy_style(&cs, intrinsic_w, intrinsic_h);
        if node.kind == NodeKind::Document {
            t_style.size.width = Dimension::percent(1.0);
            t_style.size.height = Dimension::auto();
        }

        let tid = taffy.new_with_children(t_style, &child_tids).ok()?;
        let _ = taffy.set_node_context(tid, Some(id));
        dom_to_taffy.insert(id, tid);
        order.push(id);
        Some(tid)
    }

    let mut boxes = HashMap::new();
    if let Some(root_tid) = build_node(
        tree.root,
        tree,
        &rules,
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
    fn collect_pre(id: NodeId, tree: &DomTree, out: &mut Vec<NodeId>) {
        if let Some(n) = tree.nodes.get(&id) {
            if n.kind == NodeKind::Element {
                out.push(id);
            }
            for &ch in &n.children {
                collect_pre(ch, tree, out);
            }
        }
    }
    collect_pre(tree.root, tree, &mut pre_order);

    LayoutResult {
        boxes,
        styles,
        order: pre_order,
    }
}
