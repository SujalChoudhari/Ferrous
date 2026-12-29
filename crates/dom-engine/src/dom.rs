//! Live DOM tree, HTML parser, and CSS selector/style matching.

use std::collections::{HashMap, HashSet};

use crate::style::{
    ComputedStyle, CssRule, DisplayMode, apply_declarations_with_viewport, parse_declarations,
    parse_stylesheet,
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
        // Support comma-separated selector lists (e.g. `script,link[data-async-css="1"]`)
        for branch in selector.split(',') {
            let trimmed = branch.trim();
            if trimmed.is_empty() {
                continue;
            }
            if self.matches_selector_branch(id, trimmed) {
                return true;
            }
        }
        false
    }

    fn matches_selector_branch(&self, id: NodeId, selector: &str) -> bool {
        let parts: Vec<&str> = selector.split_whitespace().collect();
        if parts.is_empty() {
            return false;
        }
        if !self.matches_simple(id, parts[parts.len() - 1]) {
            return false;
        }
        let mut cur = self.nodes.get(&id).and_then(|n| n.parent);
        for &anc_sel in parts[..parts.len() - 1].iter().rev() {
            if anc_sel == ">" {
                continue;
            }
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
        if sel == ":root" {
            return node.tag == "html";
        }
        if sel == ">" {
            return true;
        }
        // Support tag#id.class[attr][attr="val"]:not(...)
        let bytes = sel.as_bytes();
        let mut i = 0usize;
        let mut tag_part: Option<&str> = None;
        // Leading tag name
        let start = i;
        while i < bytes.len() && !matches!(bytes[i], b'#' | b'.' | b'[' | b':') {
            i += 1;
        }
        if i > start {
            tag_part = Some(&sel[start..i]);
        }
        if let Some(t) = tag_part
            && t != "*"
            && !node.tag.eq_ignore_ascii_case(t)
        {
            return false;
        }
        while i < bytes.len() {
            match bytes[i] {
                b'#' => {
                    i += 1;
                    let s = i;
                    while i < bytes.len() && !matches!(bytes[i], b'#' | b'.' | b'[' | b':') {
                        i += 1;
                    }
                    let target_id = &sel[s..i];
                    if node.attrs.get("id").map(String::as_str) != Some(target_id) {
                        return false;
                    }
                }
                b'.' => {
                    i += 1;
                    let s = i;
                    while i < bytes.len() && !matches!(bytes[i], b'#' | b'.' | b'[' | b':') {
                        i += 1;
                    }
                    let cls = &sel[s..i];
                    if !node.classes.iter().any(|c| c == cls) {
                        return false;
                    }
                }
                b'[' => {
                    i += 1;
                    let Some(rel_end) = sel[i..].find(']') else {
                        return false;
                    };
                    let inside = sel[i..i + rel_end].trim();
                    i += rel_end + 1;
                    if let Some((k, raw_v)) = inside.split_once('=') {
                        let key = k.trim();
                        let val = raw_v.trim().trim_matches('"').trim_matches('\'');
                        if node.attrs.get(key).map(String::as_str) != Some(val) {
                            return false;
                        }
                    } else if !node.attrs.contains_key(inside) {
                        return false;
                    }
                }
                b':' => {
                    i += 1;
                    if let Some(rest) = sel[i..].strip_prefix("not(") {
                        let mut depth = 1usize;
                        let mut j = 0usize;
                        for (idx, ch) in rest.char_indices() {
                            if ch == '(' {
                                depth += 1;
                            } else if ch == ')' {
                                depth -= 1;
                                if depth == 0 {
                                    j = idx;
                                    break;
                                }
                            }
                        }
                        let inner = rest[..j].trim();
                        if self.matches_simple(id, inner) {
                            return false;
                        }
                        i += 4 + j + 1;
                    } else if sel[i..].starts_with("root") {
                        if node.tag != "html" {
                            return false;
                        }
                        i += 4;
                    } else {
                        // Skip unknown pseudo-class token conservatively
                        while i < bytes.len() && !matches!(bytes[i], b'#' | b'.' | b'[' | b':') {
                            i += 1;
                        }
                    }
                }
                _ => {
                    i += 1;
                }
            }
        }
        true
    }

    /// Collect all CSS rules from `<style>` elements in the document.
    pub fn collect_style_rules(&self) -> Vec<CssRule> {
        self.collect_style_rules_with_extra(&[])
    }

    /// Collect external stylesheets followed by inline `<style>` elements in document order.
    pub fn collect_style_rules_with_extra(&self, extra_css: &[String]) -> Vec<CssRule> {
        let mut rules = Vec::new();
        for css in extra_css {
            rules.extend(parse_stylesheet(css));
        }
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
        self.compute_style_inherited(id, rules, &ComputedStyle::default(), 1024.0, 768.0)
    }

    /// Compute `ComputedStyle` inheriting `color`, `font_size`, `text_align`, and CSS custom props.
    pub fn compute_style_inherited(
        &self,
        id: NodeId,
        rules: &[CssRule],
        parent: &ComputedStyle,
        vw: f32,
        vh: f32,
    ) -> ComputedStyle {
        let mut style = ComputedStyle::inherit_from(parent);
        let Some(node) = self.nodes.get(&id) else {
            return style;
        };
        if matches!(
            node.tag.as_str(),
            "head" | "script" | "style" | "meta" | "link" | "title" | "noscript" | "template"
        ) {
            style.display = DisplayMode::None;
            return style;
        }
        // Inherit CSS custom properties (--*) from ancestors
        if let Some(pid) = node.parent {
            let parent_vars = self.collect_inherited_vars(pid, rules);
            style.vars.extend(parent_vars);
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
        } else if node.tag == "h1" {
            style.font_size = 28.0;
            style.margin = [8.0, 0.0, 8.0, 0.0];
        } else if node.tag == "h2" {
            style.font_size = 22.0;
            style.margin = [6.0, 0.0, 6.0, 0.0];
        } else if node.tag == "h3" {
            style.font_size = 18.0;
            style.margin = [4.0, 0.0, 4.0, 0.0];
        } else if node.tag == "span" || node.tag == "a" || node.tag == "strong" || node.tag == "em"
        {
            style.display = DisplayMode::Inline;
        }

        for rule in rules {
            if self.matches_selector(id, &rule.selector) {
                apply_declarations_with_viewport(&rule.declarations, &mut style, vw, vh);
            }
        }
        let inline: Vec<(String, String)> = node
            .inline_styles
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        apply_declarations_with_viewport(&inline, &mut style, vw, vh);
        style
    }

    /// Serialize an element subtree (e.g. inline `<svg>`) back into valid XML/SVG markup.
    pub fn serialize_svg(&self, id: NodeId, fallback_color: [u8; 4]) -> String {
        fn escape_attr(s: &str) -> String {
            s.replace('&', "&amp;")
                .replace('"', "&quot;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        }
        fn restore_svg_attr(k: &str) -> &str {
            match k {
                "viewbox" => "viewBox",
                "preserveaspectratio" => "preserveAspectRatio",
                "strokewidth" => "stroke-width",
                "strokelinecap" => "stroke-linecap",
                "strokelinejoin" => "stroke-linejoin",
                "fillrule" => "fill-rule",
                "cliprule" => "clip-rule",
                "clippath" => "clip-path",
                "gradientunits" => "gradientUnits",
                "gradienttransform" => "gradientTransform",
                "spreadmethod" => "spreadMethod",
                "stopcolor" => "stop-color",
                "stopopacity" => "stop-opacity",
                "xlink:href" => "href",
                _ => k,
            }
        }
        fn write_node(tree: &DomTree, nid: NodeId, is_root: bool, color_hex: &str, out: &mut String) {
            let Some(n) = tree.nodes.get(&nid) else {
                return;
            };
            if n.kind == NodeKind::Text {
                out.push_str(&escape_attr(&n.text));
                return;
            }
            if n.kind != NodeKind::Element {
                return;
            }
            out.push('<');
            out.push_str(&n.tag);
            if is_root && !n.attrs.contains_key("xmlns") {
                out.push_str(r#" xmlns="http://www.w3.org/2000/svg""#);
            }
            for (k, v) in &n.attrs {
                if k == "aria-hidden" || k == "class" || k == "id" {
                    continue;
                }
                let attr_name = restore_svg_attr(k);
                let attr_val = if v == "currentColor" {
                    color_hex
                } else {
                    v.as_str()
                };
                out.push(' ');
                out.push_str(attr_name);
                out.push_str("=\"");
                out.push_str(&escape_attr(attr_val));
                out.push('"');
            }
            if n.children.is_empty() {
                out.push_str("/>");
            } else {
                out.push('>');
                for &ch in &n.children {
                    write_node(tree, ch, false, color_hex, out);
                }
                out.push_str("</");
                out.push_str(&n.tag);
                out.push('>');
            }
        }
        let color_hex = format!(
            "#{:02x}{:02x}{:02x}",
            fallback_color[0], fallback_color[1], fallback_color[2]
        );
        let mut out = String::new();
        write_node(self, id, true, &color_hex, &mut out);
        out
    }

    pub fn collect_subtree_ids(&self, id: NodeId, out: &mut HashSet<NodeId>) {
        out.insert(id);
        if let Some(n) = self.nodes.get(&id) {
            for &ch in &n.children {
                self.collect_subtree_ids(ch, out);
            }
        }
    }

    fn collect_inherited_vars(&self, id: NodeId, rules: &[CssRule]) -> HashMap<String, String> {
        let mut vars = HashMap::new();
        let mut chain = Vec::new();
        let mut cur = Some(id);
        while let Some(nid) = cur {
            chain.push(nid);
            cur = self.nodes.get(&nid).and_then(|n| n.parent);
        }
        for nid in chain.into_iter().rev() {
            for rule in rules {
                if self.matches_selector(nid, &rule.selector) {
                    for (k, v) in &rule.declarations {
                        if k.starts_with("--") {
                            vars.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
            if let Some(n) = self.nodes.get(&nid) {
                for (k, v) in &n.inline_styles {
                    if k.starts_with("--") {
                        vars.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        vars
    }

    /// Serialize an element subtree (e.g. inline `<svg>`) back to XML/HTML.
    pub fn serialize_element_xml(&self, id: NodeId) -> String {
        let Some(node) = self.nodes.get(&id) else {
            return String::new();
        };
        if node.kind == NodeKind::Text {
            return node.text.clone();
        }
        let mut out = format!("<{}", node.tag);
        for (k, v) in &node.attrs {
            out.push_str(&format!(" {k}=\"{v}\""));
        }
        out.push('>');
        for &ch in &node.children {
            out.push_str(&self.serialize_element_xml(ch));
        }
        out.push_str(&format!("</{}>", node.tag));
        out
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
            // HTML5 implicit </head><body> when encountering body-level content inside <head>.
            if matches!(
                tag_name.as_str(),
                "div" | "span" | "p" | "main" | "section" | "article" | "header" | "footer"
                    | "nav" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "img" | "svg"
                    | "canvas" | "button" | "form" | "input" | "progress" | "table" | "ul" | "ol"
            ) && stack
                .last()
                .and_then(|id| tree.nodes.get(id))
                .is_some_and(|n| n.tag == "head")
            {
                stack.pop();
                let body_id = tree.create_element("body");
                if let Some(&cur) = stack.last() {
                    tree.append_child(cur, body_id);
                }
                stack.push(body_id);
            }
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
