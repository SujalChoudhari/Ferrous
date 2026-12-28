//! CSS property parser and `ComputedStyle` for layout and rasterization.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayMode {
    Block,
    Flex,
    Grid,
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dim {
    Auto,
    Px(f32),
    Percent(f32),
}

#[derive(Debug, Clone)]
pub struct ComputedStyle {
    pub display: DisplayMode,
    pub flex_direction: FlexDir,
    pub justify_content: AlignMode,
    pub align_items: AlignMode,
    pub flex_grow: f32,
    pub gap: f32,
    pub width: Dim,
    pub height: Dim,
    pub min_width: Dim,
    pub min_height: Dim,
    pub padding: [f32; 4], // top, right, bottom, left
    pub margin: [f32; 4],
    pub border_width: f32,
    pub border_color: [u8; 4],
    pub border_radius: f32,
    pub background_color: Option<[u8; 4]>,
    pub color: [u8; 4],
    pub font_size: f32,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: DisplayMode::Block,
            flex_direction: FlexDir::Row,
            justify_content: AlignMode::Start,
            align_items: AlignMode::Stretch,
            flex_grow: 0.0,
            gap: 0.0,
            width: Dim::Auto,
            height: Dim::Auto,
            min_width: Dim::Auto,
            min_height: Dim::Auto,
            padding: [0.0; 4],
            margin: [0.0; 4],
            border_width: 0.0,
            border_color: [0, 0, 0, 255],
            border_radius: 0.0,
            background_color: None,
            color: [24, 24, 27, 255],
            font_size: 14.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CssRule {
    pub selector: String,
    pub declarations: Vec<(String, String)>,
}

/// Parse a stylesheet into simple selector -> declarations rules.
pub fn parse_stylesheet(css: &str) -> Vec<CssRule> {
    let mut rules = Vec::new();
    let mut rest = css;
    while let Some(open) = rest.find('{') {
        let sel = rest[..open].trim().to_string();
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            break;
        };
        let body = &after[..close];
        let decls = parse_declarations(body);
        if !sel.is_empty() && !decls.is_empty() {
            for part in sel.split(',') {
                let s = part.trim().to_string();
                if !s.is_empty() {
                    rules.push(CssRule {
                        selector: s,
                        declarations: decls.clone(),
                    });
                }
            }
        }
        rest = &after[close + 1..];
    }
    rules
}

pub fn parse_declarations(input: &str) -> Vec<(String, String)> {
    input
        .split(';')
        .filter_map(|decl| {
            let (k, v) = decl.split_once(':')?;
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if key.is_empty() || val.is_empty() {
                None
            } else {
                Some((key, val))
            }
        })
        .collect()
}

pub fn apply_declarations(decls: &[(String, String)], style: &mut ComputedStyle) {
    for (k, v) in decls {
        apply_property(k, v, style);
    }
}

pub fn apply_property(key: &str, val: &str, style: &mut ComputedStyle) {
    let v = val.trim();
    match key {
        "display" => {
            style.display = match v.to_ascii_lowercase().as_str() {
                "flex" | "inline-flex" => DisplayMode::Flex,
                "grid" => DisplayMode::Grid,
                "none" => DisplayMode::None,
                _ => DisplayMode::Block,
            };
        }
        "flex-direction" => {
            style.flex_direction = if v.eq_ignore_ascii_case("column") {
                FlexDir::Column
            } else {
                FlexDir::Row
            };
        }
        "justify-content" => {
            style.justify_content = parse_align(v);
        }
        "align-items" => {
            style.align_items = parse_align(v);
        }
        "flex" | "flex-grow" => {
            if let Ok(n) = v.split_whitespace().next().unwrap_or("0").parse::<f32>() {
                style.flex_grow = n.max(0.0);
            }
        }
        "gap" => {
            if let Some(px) = parse_px(v) {
                style.gap = px;
            }
        }
        "width" => style.width = parse_dim(v),
        "height" => style.height = parse_dim(v),
        "min-width" => style.min_width = parse_dim(v),
        "min-height" => style.min_height = parse_dim(v),
        "padding" => style.padding = parse_box_edges(v),
        "margin" => style.margin = parse_box_edges(v),
        "border" => {
            for token in v.split_whitespace() {
                if let Some(px) = parse_px(token) {
                    style.border_width = px;
                } else if let Some(c) = parse_color(token) {
                    style.border_color = c;
                }
            }
        }
        "border-width" => {
            if let Some(px) = parse_px(v) {
                style.border_width = px;
            }
        }
        "border-color" => {
            if let Some(c) = parse_color(v) {
                style.border_color = c;
            }
        }
        "border-radius" => {
            if let Some(px) = parse_px(v) {
                style.border_radius = px;
            }
        }
        "background" | "background-color" => {
            if v.eq_ignore_ascii_case("transparent") {
                style.background_color = None;
            } else if let Some(c) = parse_color(v) {
                style.background_color = Some(c);
            }
        }
        "color" => {
            if let Some(c) = parse_color(v) {
                style.color = c;
            }
        }
        "font-size" => {
            if let Some(px) = parse_px(v) {
                style.font_size = px.max(8.0);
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

fn parse_dim(v: &str) -> Dim {
    if v.eq_ignore_ascii_case("auto") {
        return Dim::Auto;
    }
    if let Some(pct) = v.strip_suffix('%').and_then(|n| n.trim().parse::<f32>().ok()) {
        return Dim::Percent(pct / 100.0);
    }
    if let Some(px) = parse_px(v) {
        return Dim::Px(px);
    }
    Dim::Auto
}

pub fn parse_px(v: &str) -> Option<f32> {
    let s = v.trim();
    if s == "0" {
        return Some(0.0);
    }
    s.strip_suffix("px")
        .unwrap_or(s)
        .trim()
        .parse::<f32>()
        .ok()
}

fn parse_box_edges(v: &str) -> [f32; 4] {
    let vals: Vec<f32> = v.split_whitespace().filter_map(parse_px).collect();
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
        let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
        if parts.len() >= 3 {
            let r = parts[0].parse::<u8>().ok()?;
            let g = parts[1].parse::<u8>().ok()?;
            let b = parts[2].parse::<u8>().ok()?;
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
