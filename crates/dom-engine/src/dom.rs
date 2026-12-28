//! Live DOM tree, HTML parser, and CSS selector/style matching.

use std::collections::{HashMap, HashSet};

use crate::style::{
    ComputedStyle, CssRule, DisplayMode, apply_declarations, parse_declarations, parse_stylesheet,
};

pub type NodeId = u64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    Document,
    Element,
    Text,
    Comment,
}

#[derive(Debug, Clone)]
pub struct DomNode {
    pub id: NodeId,
    pub kind: NodeKind,
    pub tag: String,
    pub attrs: HashMap<String, String>,
    pub classes: Vec<String>,
    pub inline_styles: HashMap<String, String>,
    pub text: String,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
}

#[derive(Debug)]
pub struct DomTree {
    next_id: NodeId,
    pub root: NodeId,
    pub nodes: HashMap<NodeId, DomNode>,
}

impl Default for DomTree {
    fn default() -> Self {
        Self::new()
    }
}

impl DomTree {
    pub fn new() -> Self {
        let mut nodes = HashMap::new();
        nodes.insert(
            1,
            DomNode {
                id: 1,
                kind: NodeKind::Document,
                tag: "#document".to_string(),
                attrs: HashMap::new(),
                classes: Vec::new(),
                inline_styles: HashMap::new(),
                text: String::new(),
                parent: None,
                children: Vec::new(),
            },
        );
        Self {
            next_id: 2,
            root: 1,
            nodes,
        }
    }

    pub fn create_element(&mut self, tag: &str) -> NodeId {
        let id = self.next_id;
        self.next_id += 1;
        self.nodes.insert(
            id,
            DomNode {
                id,
                kind: NodeKind::Element,
                tag: tag.to_ascii_lowercase(),
                attrs: HashMap::new(),
                classes: Vec::new(),
                inline_styles: HashMap::new(),
                text: String::new(),
                parent: None,
                children: Vec::new(),
            },
        );
        id
    }

    pub fn create_text(&mut self, text: &str) -> NodeId {
        let id = self.next_id;
        self.next_id += 1;
        self.nodes.insert(
            id,
            DomNode {
                id,
                kind: NodeKind::Text,
                tag: "#text".to_string(),
                attrs: HashMap::new(),
                classes: Vec::new(),
                inline_styles: HashMap::new(),
                text: text.to_string(),
                parent: None,
                children: Vec::new(),
            },
        );
        id
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) {
        self.detach(child);
        if let Some(p) = self.nodes.get_mut(&parent) {
            p.children.push(child);
        }
        if let Some(c) = self.nodes.get_mut(&child) {
            c.parent = Some(parent);
        }
    }

    pub fn insert_before(&mut self, parent: NodeId, new_child: NodeId, ref_child: Option<NodeId>) {
        self.detach(new_child);
        if let Some(p) = self.nodes.get_mut(&parent) {
            if let Some(rc) = ref_child
                && let Some(pos) = p.children.iter().position(|&id| id == rc)
            {
                p.children.insert(pos, new_child);
            } else {
                p.children.push(new_child);
            }
        }
        if let Some(c) = self.nodes.get_mut(&new_child) {
            c.parent = Some(parent);
        }
    }

    pub fn remove_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        let removed = if let Some(p) = self.nodes.get_mut(&parent) {
            if let Some(pos) = p.children.iter().position(|&id| id == child) {
                p.children.remove(pos);
                true
            } else {
                false
            }
        } else {
            false
        };
        if removed && let Some(c) = self.nodes.get_mut(&child) {
            c.parent = None;
        }
        removed
    }

    fn detach(&mut self, child: NodeId) {
        if let Some(old_parent) = self.nodes.get(&child).and_then(|n| n.parent)
            && let Some(p) = self.nodes.get_mut(&old_parent)
        {
            p.children.retain(|&id| id != child);
        }
        if let Some(c) = self.nodes.get_mut(&child) {
            c.parent = None;
        }
    }

    pub fn set_attribute(&mut self, id: NodeId, name: &str, value: &str) {
        let key = name.to_ascii_lowercase();
        if let Some(node) = self.nodes.get_mut(&id) {
            if key == "class" {
                node.classes = value.split_whitespace().map(str::to_string).collect();
            } else if key == "style" {
                node.inline_styles.clear();
                for (k, v) in parse_declarations(value) {
                    node.inline_styles.insert(k, v);
                }
            }
            node.attrs.insert(key, value.to_string());
        }
    }

    pub fn get_attribute(&self, id: NodeId, name: &str) -> Option<String> {
        let key = name.to_ascii_lowercase();
        self.nodes.get(&id)?.attrs.get(&key).cloned()
    }

    pub fn remove_attribute(&mut self, id: NodeId, name: &str) {
        let key = name.to_ascii_lowercase();
        if let Some(node) = self.nodes.get_mut(&id) {
            node.attrs.remove(&key);
            if key == "class" {
                node.classes.clear();
            } else if key == "style" {
                node.inline_styles.clear();
            }
        }
    }

    pub fn text_content(&self, id: NodeId) -> String {
        let Some(node) = self.nodes.get(&id) else {
            return String::new();
        };
        if node.kind == NodeKind::Text {
            return node.text.clone();
        }
        let mut out = String::new();
        for &ch in &node.children {
            out.push_str(&self.text_content(ch));
        }
        out
    }

    pub fn set_text_content(&mut self, id: NodeId, text: &str) {
        let Some(node) = self.nodes.get(&id) else {
            return;
        };
        if node.kind == NodeKind::Text {
            if let Some(n) = self.nodes.get_mut(&id) {
                n.text = text.to_string();
            }
            return;
        }
        let old_children = node.children.clone();
        for ch in old_children {
            self.remove_child(id, ch);
        }
        if !text.is_empty() {
            let t = self.create_text(text);
            self.append_child(id, t);
        }
    }

    /// Parse an HTML fragment and replace `id`'s children.
    pub fn set_inner_html(&mut self, id: NodeId, html: &str) {
        let old = self
            .nodes
            .get(&id)
            .map(|n| n.children.clone())
            .unwrap_or_default();
        for ch in old {
            self.remove_child(id, ch);
        }
        parse_html_into(self, id, html);
    }

    pub fn query_selector(&self, scope: NodeId, selector: &str) -> Option<NodeId> {
        self.query_selector_all(scope, selector).into_iter().next()
    }

    pub fn query_selector_all(&self, scope: NodeId, selector: &str) -> Vec<NodeId> {
        let mut out = Vec::new();
        let selectors: Vec<&str> = selector.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        self.walk_elements(scope, &mut |id| {
            if id != scope && selectors.iter().any(|s| self.matches_selector(id, s)) {
                out.push(id);
            }
        });
        out
    }

    fn walk_elements<F: FnMut(NodeId)>(&self, id: NodeId, f: &mut F) {
        let Some(node) = self.nodes.get(&id) else {
            return;
        };
        if node.kind == NodeKind::Element {
            f(id);
        }
        for &ch in &node.children {
            self.walk_elements(ch, f);
        }
    }

    pub fn matches_selector(&self, id: NodeId, selector: &str) -> bool {
        let parts: Vec<&str> = selector.split_whitespace().collect();
        if parts.is_empty() {
            return false;
        }
        if !self.matches_simple(id, parts[parts.len() - 1]) {
            return false;
        }
        let mut cur = self.nodes.get(&id).and_then(|n| n.parent);
        for &anc_sel in parts[..parts.len() - 1].iter().rev() {
            let mut matched = false;
            while let Some(pid) = cur {
                if self.matches_simple(pid, anc_sel) {
                    matched = true;
                    cur = self.nodes.get(&pid).and_then(|n| n.parent);
                    break;
                }
                cur = self.nodes.get(&pid).and_then(|n| n.parent);
            }
            if !matched {
                return false;
            }
        }
        true
    }

    fn matches_simple(&self, id: NodeId, sel: &str) -> bool {
        let Some(node) = self.nodes.get(&id) else {
            return false;
        };
        if node.kind != NodeKind::Element {
            return false;
        }
        if sel == "*" {
            return true;
        }
        // Support tag#id.class1.class2
        let mut rest = sel;
        let mut tag_part = None;
        let mut id_part = None;
        let mut class_parts = Vec::new();

        if let Some(idx) = rest.find(['#', '.']) {
            if idx > 0 {
                tag_part = Some(&rest[..idx]);
            }
            rest = &rest[idx..];
        } else {
            tag_part = Some(rest);
            rest = "";
        }

        while !rest.is_empty() {
            let kind = rest.as_bytes()[0];
            let after = &rest[1..];
            let next_idx = after.find(['#', '.']).unwrap_or(after.len());
            let token = &after[..next_idx];
            if kind == b'#' {
                id_part = Some(token);
            } else if kind == b'.' {
                class_parts.push(token);
            }
            rest = &after[next_idx..];
        }

        if let Some(t) = tag_part
            && !node.tag.eq_ignore_ascii_case(t)
        {
            return false;
        }
        if let Some(target_id) = id_part
            && node.attrs.get("id").map(String::as_str) != Some(target_id)
        {
            return false;
        }
        for cls in class_parts {
            if !node.classes.iter().any(|c| c == cls) {
                return false;
            }
        }
        true
    }

    /// Collect all CSS rules from `<style>` elements in the document.
    pub fn collect_style_rules(&self) -> Vec<CssRule> {
        let mut rules = Vec::new();
        self.walk_elements(self.root, &mut |id| {
            if let Some(n) = self.nodes.get(&id)
                && n.tag == "style"
            {
                let css = self.text_content(id);
                rules.extend(parse_stylesheet(&css));
            }
        });
        rules
    }

    /// Compute `ComputedStyle` for an element given stylesheet rules.
    pub fn compute_style(&self, id: NodeId, rules: &[CssRule]) -> ComputedStyle {
        let mut style = ComputedStyle::default();
        let Some(node) = self.nodes.get(&id) else {
            return style;
        };
        if matches!(
            node.tag.as_str(),
            "head" | "script" | "style" | "meta" | "link" | "title"
        ) {
            style.display = DisplayMode::None;
            return style;
        }
        if node.tag == "button" {
            style.padding = [6.0, 12.0, 6.0, 12.0];
            style.background_color = Some([228, 228, 231, 255]);
            style.border_width = 1.0;
            style.border_color = [161, 161, 170, 255];
            style.border_radius = 4.0;
        } else if node.tag == "input" {
            style.padding = [6.0, 8.0, 6.0, 8.0];
            style.background_color = Some([255, 255, 255, 255]);
            style.border_width = 1.0;
            style.border_color = [161, 161, 170, 255];
            style.border_radius = 4.0;
        }

        for rule in rules {
            if self.matches_selector(id, &rule.selector) {
                apply_declarations(&rule.declarations, &mut style);
            }
        }
        let inline: Vec<(String, String)> = node
            .inline_styles
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        apply_declarations(&inline, &mut style);
        style
    }

    pub fn collect_subtree_ids(&self, id: NodeId, out: &mut HashSet<NodeId>) {
        out.insert(id);
        if let Some(n) = self.nodes.get(&id) {
            for &ch in &n.children {
                self.collect_subtree_ids(ch, out);
            }
        }
    }
}

/// Lightweight HTML parser that populates `parent` inside `DomTree`.
pub fn parse_html_into(tree: &mut DomTree, parent: NodeId, html: &str) {
    let void_tags: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source",
        "track", "wbr",
    ];

    let mut stack = vec![parent];
    let mut pos = 0;

    while pos < html.len() {
        if let Some(rel_lt) = html[pos..].find('<') {
            if rel_lt > 0 {
                let text = &html[pos..pos + rel_lt];
                if !text.trim().is_empty() {
                    let tid = tree.create_text(text);
                    if let Some(&cur) = stack.last() {
                        tree.append_child(cur, tid);
                    }
                }
            }
            let tag_start = pos + rel_lt;
            if html[tag_start..].starts_with("<!--") {
                if let Some(end) = html[tag_start..].find("-->") {
                    pos = tag_start + end + 3;
                    continue;
                }
                break;
            }
            if html[tag_start..].starts_with("<!") {
                if let Some(end) = html[tag_start..].find('>') {
                    pos = tag_start + end + 1;
                    continue;
                }
                break;
            }
            let Some(rel_gt) = html[tag_start..].find('>') else {
                break;
            };
            let inside = html[tag_start + 1..tag_start + rel_gt].trim();
            pos = tag_start + rel_gt + 1;

            if let Some(close_name) = inside.strip_prefix('/') {
                let name = close_name.trim().to_ascii_lowercase();
                while stack.len() > 1 {
                    let top = *stack.last().unwrap();
                    let top_tag = tree.nodes.get(&top).map(|n| n.tag.as_str()).unwrap_or("");
                    stack.pop();
                    if top_tag == name {
                        break;
                    }
                }
                continue;
            }

            let self_closing = inside.ends_with('/');
            let clean = inside.trim_end_matches('/').trim();
            let mut parts = clean.splitn(2, char::is_whitespace);
            let tag_name = parts.next().unwrap_or("").to_ascii_lowercase();
            if tag_name.is_empty() {
                continue;
            }
            let attr_str = parts.next().unwrap_or("");
            let eid = tree.create_element(&tag_name);
            for (k, v) in parse_html_attrs(attr_str) {
                tree.set_attribute(eid, &k, &v);
            }
            if let Some(&cur) = stack.last() {
                tree.append_child(cur, eid);
            }

            // Raw text elements (<script>, <style>)
            if tag_name == "script" || tag_name == "style" {
                let close_pat = format!("</{tag_name}>");
                if let Some(rel_end) = html[pos..].to_ascii_lowercase().find(&close_pat) {
                    let raw = &html[pos..pos + rel_end];
                    if !raw.is_empty() {
                        let tid = tree.create_text(raw);
                        tree.append_child(eid, tid);
                    }
                    pos += rel_end + close_pat.len();
                    continue;
                }
            }

            if !self_closing && !void_tags.contains(&tag_name.as_str()) {
                stack.push(eid);
            }
        } else {
            let text = &html[pos..];
            if !text.trim().is_empty() {
                let tid = tree.create_text(text);
                if let Some(&cur) = stack.last() {
                    tree.append_child(cur, tid);
                }
            }
            break;
        }
    }
}

fn parse_html_attrs(input: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let mut rest = input.trim();
    while !rest.is_empty() {
        let eq_or_ws = rest.find(|c: char| c == '=' || c.is_whitespace());
        let Some(idx) = eq_or_ws else {
            attrs.push((rest.to_string(), String::new()));
            break;
        };
        let name = rest[..idx].trim().to_string();
        let after = rest[idx..].trim_start();
        if let Some(after_eq) = after.strip_prefix('=') {
            let val_part = after_eq.trim_start();
            if let Some(q) = val_part.strip_prefix('"') {
                if let Some(end) = q.find('"') {
                    attrs.push((name, q[..end].to_string()));
                    rest = q[end + 1..].trim_start();
                } else {
                    break;
                }
            } else if let Some(q) = val_part.strip_prefix('\'') {
                if let Some(end) = q.find('\'') {
                    attrs.push((name, q[..end].to_string()));
                    rest = q[end + 1..].trim_start();
                } else {
                    break;
                }
            } else {
                let end = val_part
                    .find(char::is_whitespace)
                    .unwrap_or(val_part.len());
                attrs.push((name, val_part[..end].to_string()));
                rest = val_part[end..].trim_start();
            }
        } else {
            attrs.push((name, String::new()));
            rest = after;
        }
    }
    attrs
}
