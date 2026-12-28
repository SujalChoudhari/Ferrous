//! CSS property parser and `ComputedStyle` for layout and rasterization.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayMode {
    Block,
    Flex,
    Grid,
    Inline,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexDir {
    Row,
    Column,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignMode {
    Stretch,
    Start,
    Center,
    End,
    SpaceBetween,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionMode {
    Relative,
    Absolute,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dim {
    Auto,
    Px(f32),
    Percent(f32),
}

#[derive(Debug, Clone)]
pub struct ComputedStyle {
    pub display: DisplayMode,
    pub position: PositionMode,
    pub flex_direction: FlexDir,
    pub justify_content: AlignMode,
    pub align_items: AlignMode,
    pub flex_grow: f32,
    pub gap: f32,
    pub width: Dim,
    pub height: Dim,
    pub min_width: Dim,
    pub min_height: Dim,
    pub max_width: Dim,
    pub max_height: Dim,
    pub inset: [Dim; 4], // top, right, bottom, left
    pub padding: [f32; 4], // top, right, bottom, left
    pub margin: [f32; 4],
    pub border_width: f32,
    pub border_color: [u8; 4],
    pub border_radius: f32,
    pub background_color: Option<[u8; 4]>,
    pub color: [u8; 4],
    pub font_size: f32,
    pub text_align: TextAlign,
    pub opacity: f32,
    pub vars: HashMap<String, String>,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: DisplayMode::Block,
            position: PositionMode::Relative,
            flex_direction: FlexDir::Row,
            justify_content: AlignMode::Start,
            align_items: AlignMode::Stretch,
            flex_grow: 0.0,
            gap: 0.0,
            width: Dim::Auto,
            height: Dim::Auto,
            min_width: Dim::Auto,
            min_height: Dim::Auto,
            max_width: Dim::Auto,
            max_height: Dim::Auto,
            inset: [Dim::Auto; 4],
            padding: [0.0; 4],
            margin: [0.0; 4],
            border_width: 0.0,
            border_color: [0, 0, 0, 255],
            border_radius: 0.0,
            background_color: None,
            color: [24, 24, 27, 255],
            font_size: 14.0,
            text_align: TextAlign::Left,
            opacity: 1.0,
            vars: HashMap::new(),
        }
    }
}

impl ComputedStyle {
    /// Inherit inheritable properties (`color`, `font_size`, `text_align`, custom `--*` vars) from parent.
    pub fn inherit_from(parent: &ComputedStyle) -> Self {
        Self {
            color: parent.color,
            font_size: parent.font_size,
            text_align: parent.text_align,
            vars: parent.vars.clone(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone)]
pub struct CssRule {
    pub selector: String,
    pub declarations: Vec<(String, String)>,
}

/// Remove `/* ... */` CSS comments.
fn strip_css_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("*/") {
            rest = &after[end + 2..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// Find the matching `}` for an opening `{` at byte index `open_idx`.
fn find_matching_brace(s: &str, open_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, ch) in s[open_idx..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(open_idx + i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Parse a stylesheet into simple selector -> declarations rules.
/// Strips CSS comments and safely handles nested `@`-rules (`@keyframes`, `@font-face`, `@media`).
pub fn parse_stylesheet(css: &str) -> Vec<CssRule> {
    let cleaned = strip_css_comments(css);
    let mut rules = Vec::new();
    parse_rules_into(&cleaned, &mut rules);
    rules
}

/// Split a selector list on top-level commas (ignoring commas inside `(...)` or `[...]`).
fn split_selector_list(sel: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth_p = 0usize;
    let mut depth_b = 0usize;
    let mut start = 0usize;
    for (i, ch) in sel.char_indices() {
        match ch {
            '(' => depth_p += 1,
            ')' => depth_p = depth_p.saturating_sub(1),
            '[' => depth_b += 1,
            ']' => depth_b = depth_b.saturating_sub(1),
            ',' if depth_p == 0 && depth_b == 0 => {
                let part = sel[start..i].trim();
                if !part.is_empty() {
                    out.push(part.to_string());
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = sel[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_string());
    }
    out
}

/// Skip selectors that require pseudo-elements, interactive states, or functional pseudos.
fn is_supported_selector(sel: &str) -> bool {
    if sel.is_empty()
        || sel == "*"
        || sel.contains('(')
        || sel.contains(')')
        || sel.contains('[')
        || sel.contains(']')
        || sel.contains("::")
    {
        return false;
    }
    for tok in sel.split_whitespace() {
        if let Some(idx) = tok.find(':')
            && &tok[idx..] != ":root"
        {
            return false;
        }
    }
    true
}

fn parse_rules_into(css: &str, out: &mut Vec<CssRule>) {
    let mut rest = css;
    while let Some(open) = rest.find('{') {
        let sel_raw = rest[..open].trim();
        let Some(close) = find_matching_brace(rest, open) else {
            break;
        };
        let body = &rest[open + 1..close];
        rest = &rest[close + 1..];

        // Skip stray top-level at-statement prefix ending with `;` (e.g. `@charset "...";`)
        let sel = sel_raw
            .rsplit(';')
            .next()
            .unwrap_or(sel_raw)
            .trim();

        if sel.starts_with('@') {
            // Skip @keyframes/@font-face/@page/@property; skip @media dark-mode overrides for now.
            let lower = sel.to_ascii_lowercase();
            if (lower.starts_with("@media") && !lower.contains("prefers-color-scheme"))
                || lower.starts_with("@supports")
                || lower.starts_with("@layer")
            {
                parse_rules_into(body, out);
            }
            continue;
        }

        let decls = parse_declarations(body);
        if !sel.is_empty() && !decls.is_empty() {
            for s in split_selector_list(sel) {
                if is_supported_selector(&s) {
                    out.push(CssRule {
                        selector: s,
                        declarations: decls.clone(),
                    });
                }
            }
        }
    }
}

pub fn parse_declarations(input: &str) -> Vec<(String, String)> {
    input
        .split(';')
        .filter_map(|decl| {
            let (k, v) = decl.split_once(':')?;
            let raw_key = k.trim();
            let key = if raw_key.starts_with("--") {
                raw_key.to_string()
            } else {
                raw_key.to_ascii_lowercase()
            };
            let val = v.replace("!important", "").trim().to_string();
            if key.is_empty() || val.is_empty() {
                None
            } else {
                Some((key, val))
            }
        })
        .collect()
}

/// Resolve `var(--name)` and `var(--name, fallback)` expressions against `vars`.
pub fn resolve_vars(input: &str, vars: &HashMap<String, String>) -> String {
    let mut current = input.trim().to_string();
    for _ in 0..8 {
        let Some(start) = current.find("var(") else {
            break;
        };
        let inner_start = start + 4;
        // Find matching closing paren for `var(...)`
        let mut depth = 1usize;
        let mut end_rel = None;
        for (i, ch) in current[inner_start..].char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end_rel = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(er) = end_rel else {
            break;
        };
        let inner = &current[inner_start..inner_start + er];
        let (var_name, fallback) = if let Some((n, fb)) = inner.split_once(',') {
            (n.trim(), Some(fb.trim()))
        } else {
            (inner.trim(), None)
        };
        let replacement = vars
            .get(var_name)
            .map(String::as_str)
            .or(fallback)
            .unwrap_or("");
        let mut next = String::with_capacity(current.len());
        next.push_str(&current[..start]);
        next.push_str(replacement);
        next.push_str(&current[inner_start + er + 1..]);
        current = next;
    }
    current
}

pub fn apply_declarations(decls: &[(String, String)], style: &mut ComputedStyle) {
    apply_declarations_with_viewport(decls, style, 1024.0, 768.0);
}

pub fn apply_declarations_with_viewport(
    decls: &[(String, String)],
    style: &mut ComputedStyle,
    vw: f32,
    vh: f32,
) {
    // First pass: capture custom properties (`--*`) so later declarations in the same rule see them.
    for (k, v) in decls {
        if k.starts_with("--") {
            let resolved = resolve_vars(v, &style.vars);
            style.vars.insert(k.clone(), resolved);
        }
    }
    for (k, v) in decls {
        if !k.starts_with("--") {
            let resolved = resolve_vars(v, &style.vars);
            apply_property_with_viewport(k, &resolved, style, vw, vh);
        }
    }
}

pub fn apply_property(key: &str, val: &str, style: &mut ComputedStyle) {
    apply_property_with_viewport(key, val, style, 1024.0, 768.0);
}

pub fn apply_property_with_viewport(
    key: &str,
    val: &str,
    style: &mut ComputedStyle,
    vw: f32,
    vh: f32,
) {
    let v = val.trim();
    match key {
        "display" => {
            style.display = match v.to_ascii_lowercase().as_str() {
                "flex" | "inline-flex" => DisplayMode::Flex,
                "grid" | "inline-grid" => DisplayMode::Grid,
                "inline" | "inline-block" => DisplayMode::Inline,
                "none" => DisplayMode::None,
                _ => DisplayMode::Block,
            };
        }
        "position" => {
            style.position = match v.to_ascii_lowercase().as_str() {
                "absolute" | "fixed" => PositionMode::Absolute,
                _ => PositionMode::Relative,
            };
        }
        "top" => style.inset[0] = parse_dim_vp(v, style.font_size, vw, vh),
        "right" => style.inset[1] = parse_dim_vp(v, style.font_size, vw, vh),
        "bottom" => style.inset[2] = parse_dim_vp(v, style.font_size, vw, vh),
        "left" => style.inset[3] = parse_dim_vp(v, style.font_size, vw, vh),
        "flex-direction" => {
            style.flex_direction = if v.eq_ignore_ascii_case("column")
                || v.eq_ignore_ascii_case("column-reverse")
            {
                FlexDir::Column
            } else {
                FlexDir::Row
            };
        }
        "justify-content" => style.justify_content = parse_align(v),
        "align-items" => style.align_items = parse_align(v),
        "flex" | "flex-grow" => {
            if let Ok(n) = v.split_whitespace().next().unwrap_or("0").parse::<f32>() {
                style.flex_grow = n.max(0.0);
            }
        }
        "gap" | "column-gap" | "row-gap" => {
            if let Some(px) = parse_px_vp(v, style.font_size, vw, vh) {
                style.gap = px;
            }
        }
        "width" => style.width = parse_dim_vp(v, style.font_size, vw, vh),
        "height" => style.height = parse_dim_vp(v, style.font_size, vw, vh),
        "min-width" => style.min_width = parse_dim_vp(v, style.font_size, vw, vh),
        "min-height" => style.min_height = parse_dim_vp(v, style.font_size, vw, vh),
        "max-width" => style.max_width = parse_dim_vp(v, style.font_size, vw, vh),
        "max-height" => style.max_height = parse_dim_vp(v, style.font_size, vw, vh),
        "padding" => style.padding = parse_box_edges_vp(v, style.font_size, vw, vh),
        "padding-top" => {
            if let Some(px) = parse_px_vp(v, style.font_size, vw, vh) {
                style.padding[0] = px;
            }
        }
        "padding-right" => {
            if let Some(px) = parse_px_vp(v, style.font_size, vw, vh) {
                style.padding[1] = px;
            }
        }
        "padding-bottom" => {
            if let Some(px) = parse_px_vp(v, style.font_size, vw, vh) {
                style.padding[2] = px;
            }
        }
        "padding-left" => {
            if let Some(px) = parse_px_vp(v, style.font_size, vw, vh) {
                style.padding[3] = px;
            }
        }
        "margin" => style.margin = parse_box_edges_vp(v, style.font_size, vw, vh),
        "margin-top" => {
            if let Some(px) = parse_px_vp(v, style.font_size, vw, vh) {
                style.margin[0] = px;
            }
        }
        "margin-right" => {
            if let Some(px) = parse_px_vp(v, style.font_size, vw, vh) {
                style.margin[1] = px;
            }
        }
        "margin-bottom" => {
            if let Some(px) = parse_px_vp(v, style.font_size, vw, vh) {
                style.margin[2] = px;
            }
        }
        "margin-left" => {
            if let Some(px) = parse_px_vp(v, style.font_size, vw, vh) {
                style.margin[3] = px;
            }
        }
        "border" => {
            if v.eq_ignore_ascii_case("none") || v == "0" {
                style.border_width = 0.0;
            } else {
                for token in v.split_whitespace() {
                    if let Some(px) = parse_px_vp(token, style.font_size, vw, vh) {
                        style.border_width = px;
                    } else if let Some(c) = parse_color(token) {
                        style.border_color = c;
                    }
                }
            }
        }
        "border-width" => {
            if let Some(px) = parse_px_vp(v, style.font_size, vw, vh) {
                style.border_width = px;
            }
        }
        "border-color" => {
            if let Some(c) = parse_color(v) {
                style.border_color = c;
            }
        }
        "border-radius" => {
            if let Some(px) = parse_px_vp(v, style.font_size, vw, vh) {
                style.border_radius = px;
            }
        }
        "background" | "background-color" => {
            if v.eq_ignore_ascii_case("transparent") || v.eq_ignore_ascii_case("none") {
                style.background_color = None;
            } else if let Some(c) = parse_color(v) {
                style.background_color = Some(c);
            } else {
                // Handle shorthand like `background: #fff url(...) no-repeat`
                for tok in v.split_whitespace() {
                    if let Some(c) = parse_color(tok) {
                        style.background_color = Some(c);
                        break;
                    }
                }
            }
        }
        "color" => {
            if let Some(c) = parse_color(v) {
                style.color = c;
            }
        }
        "font-size" => {
            if let Some(px) = parse_px_vp(v, style.font_size, vw, vh) {
                style.font_size = px.max(8.0);
            }
        }
        "text-align" => {
            style.text_align = match v.to_ascii_lowercase().as_str() {
                "center" => TextAlign::Center,
                "right" | "end" => TextAlign::Right,
                _ => TextAlign::Left,
            };
        }
        "opacity" => {
            if let Ok(o) = v.parse::<f32>() {
                style.opacity = o.clamp(0.0, 1.0);
            }
        }
        _ => {}
    }
}

fn parse_align(v: &str) -> AlignMode {
    match v.to_ascii_lowercase().as_str() {
        "center" => AlignMode::Center,
        "flex-end" | "end" => AlignMode::End,
        "space-between" => AlignMode::SpaceBetween,
        "stretch" => AlignMode::Stretch,
        _ => AlignMode::Start,
    }
}

fn parse_dim_vp(v: &str, font_size: f32, vw: f32, vh: f32) -> Dim {
    if v.eq_ignore_ascii_case("auto") {
        return Dim::Auto;
    }
    if let Some(pct) = v.strip_suffix('%').and_then(|n| n.trim().parse::<f32>().ok()) {
        return Dim::Percent(pct / 100.0);
    }
    if let Some(px) = parse_px_vp(v, font_size, vw, vh) {
        return Dim::Px(px);
    }
    Dim::Auto
}

pub fn parse_px(v: &str) -> Option<f32> {
    parse_px_vp(v, 14.0, 1024.0, 768.0)
}

fn parse_px_vp(v: &str, font_size: f32, vw: f32, vh: f32) -> Option<f32> {
    let s = v.trim();
    if s == "0" {
        return Some(0.0);
    }
    if s.eq_ignore_ascii_case("auto") {
        return None;
    }
    if let Some(n) = s.strip_suffix("px") {
        return n.trim().parse::<f32>().ok();
    }
    if let Some(n) = s.strip_suffix("rem") {
        return n.trim().parse::<f32>().ok().map(|r| r * 16.0);
    }
    if let Some(n) = s.strip_suffix("em") {
        return n.trim().parse::<f32>().ok().map(|e| e * font_size);
    }
    if let Some(n) = s.strip_suffix("vh") {
        return n.trim().parse::<f32>().ok().map(|p| p * vh / 100.0);
    }
    if let Some(n) = s.strip_suffix("vw") {
        return n.trim().parse::<f32>().ok().map(|p| p * vw / 100.0);
    }
    s.parse::<f32>().ok()
}

fn parse_box_edges_vp(v: &str, font_size: f32, vw: f32, vh: f32) -> [f32; 4] {
    let vals: Vec<f32> = v
        .split_whitespace()
        .filter_map(|t| parse_px_vp(t, font_size, vw, vh))
        .collect();
    match vals.len() {
        1 => [vals[0]; 4],
        2 => [vals[0], vals[1], vals[0], vals[1]],
        3 => [vals[0], vals[1], vals[2], vals[1]],
        4 => [vals[0], vals[1], vals[2], vals[3]],
        _ => [0.0; 4],
    }
}

pub fn parse_color(v: &str) -> Option<[u8; 4]> {
    let s = v.trim();
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 6 {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            return Some([r, g, b, 255]);
        }
        if hex.len() == 8 {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            return Some([r, g, b, a]);
        }
        if hex.len() == 3 {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            return Some([r, g, b, 255]);
        }
    }
    if let Some(inner) = s
        .strip_prefix("rgb(")
        .or_else(|| s.strip_prefix("rgba("))
        .and_then(|r| r.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner
            .split(|c: char| c == ',' || c == '/')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 3 {
            let r = parts[0].parse::<f32>().ok()?.clamp(0.0, 255.0) as u8;
            let g = parts[1].parse::<f32>().ok()?.clamp(0.0, 255.0) as u8;
            let b = parts[2].parse::<f32>().ok()?.clamp(0.0, 255.0) as u8;
            let a = if parts.len() >= 4 {
                (parts[3].parse::<f32>().ok()?.clamp(0.0, 1.0) * 255.0) as u8
            } else {
                255
            };
            return Some([r, g, b, a]);
        }
    }
    match s.to_ascii_lowercase().as_str() {
        "black" => Some([0, 0, 0, 255]),
        "white" => Some([255, 255, 255, 255]),
        "red" => Some([220, 38, 38, 255]),
        "green" => Some([22, 163, 74, 255]),
        "blue" => Some([37, 99, 235, 255]),
        "gray" | "grey" => Some([113, 113, 122, 255]),
        "yellow" => Some([234, 179, 8, 255]),
        "orange" => Some([234, 88, 12, 255]),
        "transparent" => Some([0, 0, 0, 0]),
        _ => None,
    }
}

/// Convert a `ComputedStyle` map back to inline CSS string when needed.
pub fn style_map_to_string(map: &HashMap<String, String>) -> String {
    map.iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join("; ")
}
