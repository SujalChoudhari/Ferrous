//! Ferrous Native Web Host for FerricJS AOT + FerricVM executables.
//!
//! ZERO Boa engine. ZERO V8 app execution.
//! - Static JS bundles execute as AOT-compiled Rust modules sharing `crate::runtime::global_this()`.
//! - Dynamic JS (`eval`, `new Function`, runtime-fetched `<script src>`) compiles & runs in `crate::ferric_vm`.
//! - DOM mutations are emitted as typed JSON patches to either the zero-app-JS WebView2 painter or `dom-engine`.

#![allow(dead_code, unused_variables, unused_mut)]

#[path = "web_apis.rs"]
mod web_apis;

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::Engine as _;
use ferrous_dom_engine::dom::{DomTree, NodeId, NodeKind, parse_html_into};
use serde_json::{Value as JsonVal, json};

use ferric_rt::runtime::{self, JsResult, JsText, Value, get, set_property};

static NEXT_TIMER_ID: AtomicU64 = AtomicU64::new(1);

fn js_key(s: &str) -> JsText {
    JsText::Owned(Rc::new(s.encode_utf16().collect()))
}

fn js_str(s: &str) -> Value {
    Value::text_vec(s.encode_utf16().collect())
}

fn val_to_string(v: &Value) -> String {
    match v {
        Value::Text(t) => String::from_utf16_lossy(t),
        Value::Undefined => "undefined".to_string(),
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if n.is_nan() {
                "NaN".to_string()
            } else if *n == 0.0 {
                "0".to_string()
            } else {
                ryu_js::Buffer::new().format(*n).to_string()
            }
        }
        other => other
            .primitive_text()
            .map(|t| String::from_utf16_lossy(&t))
            .unwrap_or_default(),
    }
}

fn val_to_f64(v: &Value) -> f64 {
    match v {
        Value::Number(n) => *n,
        Value::Bool(b) => if *b { 1.0 } else { 0.0 },
        Value::Text(t) => String::from_utf16_lossy(t).trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn obj_set(obj: &Value, name: &str, val: Value) {
    if let Value::Object(h) = obj {
        h.borrow_mut().insert(js_key(name), val);
    } else {
        let _ = set_property(obj, &js_str(name), val, false);
    }
}

fn obj_accessor(
    obj: &Value,
    name: &str,
    getter: impl Fn(Value, Value, &[Value]) -> JsResult<Value> + 'static,
    setter: impl Fn(Value, Value, &[Value]) -> JsResult<Value> + 'static,
) {
    if let Value::Object(h) = obj {
        h.borrow_mut().define_accessor(
            js_key(name),
            runtime::Accessor {
                getter: fn_val(getter),
                setter: fn_val(setter),
            },
            runtime::PropertyAttributes {
                writable: false,
                enumerable: true,
                configurable: true,
            },
        );
    }
}

fn obj_get(obj: &Value, name: &str) -> Value {
    get(obj, &js_str(name)).unwrap_or(Value::Undefined)
}

fn fn_val(f: impl Fn(Value, Value, &[Value]) -> JsResult<Value> + 'static) -> Value {
    Value::compiled_function(false, f)
}

fn ctor_val(f: impl Fn(Value, Value, &[Value]) -> JsResult<Value> + 'static) -> Value {
    Value::compiled_function(true, f)
}

pub struct TimerEntry {
    id: u64,
    due: Instant,
    interval: Option<Duration>,
    callback: Value,
    args: Vec<Value>,
}

pub struct HostState {
    pub tree: DomTree,
    pub body_id: NodeId,
    pub head_id: NodeId,
    pub html_id: NodeId,
    pub title: String,
    pub base_origin: String,
    pub trace: bool,
    pub patches: Vec<JsonVal>,
    pub timers: Vec<TimerEntry>,
    pub local_storage: BTreeMap<String, String>,
    pub session_storage: BTreeMap<String, String>,
    pub cookies: BTreeMap<String, String>,
    pub perf_marks: Vec<(String, f64)>,
    pub listeners: HashMap<(NodeId, String), Vec<Value>>,
    pub window_listeners: HashMap<String, Vec<Value>>,
    pub node_wrappers: HashMap<NodeId, Value>,
    pub executed_scripts: Vec<String>,
    pub start_instant: Instant,
    pub viewport_w: f64,
    pub viewport_h: f64,
    pub error_log: Vec<String>,
    pub idb_stores: BTreeMap<(String, String), BTreeMap<String, JsonVal>>,
    pub vfs: HashMap<String, Vec<u8>>,
}

thread_local! {
    pub static HOST: RefCell<HostState> = RefCell::new(HostState::new());
}

impl HostState {
    fn new() -> Self {
        let mut tree = DomTree::new();
        let html = tree.create_element("html");
        let head = tree.create_element("head");
        let body = tree.create_element("body");
        tree.append_child(tree.root, html);
        tree.append_child(html, head);
        tree.append_child(html, body);
        let trace = std::env::var_os("FERROUS_TRACE").is_some_and(|v| v != "0" && !v.is_empty());
        Self {
            tree,
            body_id: body,
            head_id: head,
            html_id: html,
            title: "Ferrous".to_string(),
            base_origin: "https://ferrous.local".to_string(),
            trace,
            patches: Vec::new(),
            timers: Vec::new(),
            local_storage: BTreeMap::new(),
            session_storage: BTreeMap::new(),
            cookies: BTreeMap::new(),
            perf_marks: Vec::new(),
            listeners: HashMap::new(),
            window_listeners: HashMap::new(),
            node_wrappers: HashMap::new(),
            executed_scripts: Vec::new(),
            start_instant: Instant::now(),
            viewport_w: 1100.0,
            viewport_h: 760.0,
            error_log: Vec::new(),
            idb_stores: BTreeMap::new(),
            vfs: HashMap::new(),
        }
    }

    pub fn trace_msg(&self, cat: &str, msg: &str) {
        if self.trace {
            let ms = self.start_instant.elapsed().as_millis();
            eprintln!("[ferrous-aot:{cat} +{ms}ms] {msg}");
        }
    }

    pub fn emit_patch(&mut self, patch: JsonVal) {
        self.patches.push(patch);
    }

    pub fn take_patches(&mut self) -> Vec<JsonVal> {
        std::mem::take(&mut self.patches)
    }

    pub fn now_ms(&self) -> f64 {
        self.start_instant.elapsed().as_secs_f64() * 1000.0
    }
}

/// Hydrate initial HTML document into both our Rust DOM tree and the painter patch stream.
pub fn load_html(html: &str, base_origin: Option<&str>) {
    HOST.with(|h| {
        let mut st = h.borrow_mut();
        if let Some(o) = base_origin {
            st.base_origin = o.to_string();
        }
        st.tree = DomTree::new();
        let root = st.tree.root;
        parse_html_into(&mut st.tree, root, html);
        st.html_id = st
            .tree
            .query_selector(root, "html")
            .unwrap_or_else(|| {
                let id = st.tree.create_element("html");
                st.tree.append_child(root, id);
                id
            });
        st.head_id = st
            .tree
            .query_selector(root, "head")
            .unwrap_or_else(|| {
                let id = st.tree.create_element("head");
                let html_id = st.html_id;
                st.tree.append_child(html_id, id);
                id
            });
        st.body_id = st
            .tree
            .query_selector(root, "body")
            .unwrap_or_else(|| {
                let id = st.tree.create_element("body");
                let html_id = st.html_id;
                st.tree.append_child(html_id, id);
                id
            });
        if let Some(t) = st.tree.query_selector(root, "title") {
            let txt = st.tree.text_content(t);
            if !txt.trim().is_empty() {
                st.title = txt.trim().to_string();
            }
        }
        st.node_wrappers.clear();
        let html_id = st.html_id;
        let head_id = st.head_id;
        let body_id = st.body_id;
        let snapshot = serialize_dom_node(&st.tree, root);
        st.emit_patch(json!({
            "op": "resetTree",
            "htmlId": html_id,
            "headId": head_id,
            "bodyId": body_id,
            "tree": snapshot,
        }));
        let title = st.title.clone();
        st.emit_patch(json!({ "op": "title", "value": title }));
        // Inject any offline-ingested CSS assets into the painter head.
        let css_assets: Vec<String> = st
            .vfs
            .iter()
            .filter(|(k, _)| k.to_ascii_lowercase().ends_with(".css"))
            .filter_map(|(_, v)| String::from_utf8(v.clone()).ok())
            .collect();
        for css in css_assets {
            st.emit_patch(json!({ "op": "css", "css": css }));
        }
    });
}

fn serialize_dom_node(tree: &DomTree, id: NodeId) -> Option<JsonVal> {
    let n = tree.nodes.get(&id)?;
    match n.kind {
        NodeKind::Document => {
            let children: Vec<JsonVal> = n
                .children
                .iter()
                .filter_map(|&cid| serialize_dom_node(tree, cid))
                .collect();
            Some(json!({ "id": id, "kind": "doc", "children": children }))
        }
        NodeKind::Text => Some(json!({ "id": id, "kind": "text", "text": n.text })),
        NodeKind::Comment => Some(json!({ "id": id, "kind": "comment", "text": n.text })),
        NodeKind::Element => {
            let mut attrs = serde_json::Map::new();
            for (k, v) in &n.attrs {
                if !k.to_ascii_lowercase().starts_with("on") {
                    attrs.insert(k.clone(), JsonVal::String(v.clone()));
                }
            }
            let children: Vec<JsonVal> = if n.tag == "script" {
                Vec::new()
            } else {
                n.children
                    .iter()
                    .filter_map(|&cid| serialize_dom_node(tree, cid))
                    .collect()
            };
            Some(json!({
                "id": id,
                "kind": "el",
                "tag": n.tag,
                "attrs": attrs,
                "children": children,
            }))
        }
    }
}

pub fn register_asset(path: &str, bytes: &[u8]) {
    HOST.with(|h| {
        h.borrow_mut().vfs.insert(path.to_string(), bytes.to_vec());
    });
}

/// Drain FerricJS Promise jobs + due timers. Returns true if any timer fired.
pub fn drain_timers_and_jobs(max_steps: usize) -> bool {
    let mut fired_any = false;
    web_apis::drain_websockets();
    for _ in 0..max_steps {
        let _ = runtime::promise::drain_jobs();
        let now = Instant::now();
        let due_cb: Option<(Value, Vec<Value>)> = HOST.with(|h| {
            let mut st = h.borrow_mut();
            let pos = st
                .timers
                .iter()
                .enumerate()
                .filter(|(_, t)| t.due <= now)
                .min_by_key(|(_, t)| t.due)
                .map(|(i, _)| i);
            let idx = pos?;
            let entry = st.timers.remove(idx);
            let cb = entry.callback.clone();
            let args = entry.args.clone();
            if let Some(iv) = entry.interval {
                st.timers.push(TimerEntry {
                    id: entry.id,
                    due: now + iv,
                    interval: Some(iv),
                    callback: entry.callback,
                    args: entry.args,
                });
            }
            Some((cb, args))
        });
        let Some((cb, args)) = due_cb else {
            break;
        };
        fired_any = true;
        if let Err(err) = cb.call(&args) {
            record_error("timer", &err.to_string());
        }
    }
    let _ = runtime::promise::drain_jobs();
    fired_any
}

pub fn record_error(ctx: &str, msg: &str) {
    HOST.with(|h| {
        let mut st = h.borrow_mut();
        st.trace_msg("error", &format!("{ctx}: {msg}"));
        if st.error_log.len() < 100 {
            st.error_log.push(format!("{ctx}: {msg}"));
        }
    });
}

pub fn take_patches() -> Vec<JsonVal> {
    HOST.with(|h| h.borrow_mut().take_patches())
}

pub fn title() -> String {
    HOST.with(|h| h.borrow().title.clone())
}

/// Open an external http(s) URL in the OS default browser without shell interpolation.
pub fn open_external_url(raw_url: &str) {
    let trimmed = raw_url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return;
    }
    HOST.with(|h| h.borrow().trace_msg("open-external", trimmed));
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", trimmed])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(trimmed).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(trimmed).spawn();
    }
}

fn find_anchor_href(node_id: NodeId) -> Option<String> {
    HOST.with(|h| {
        let st = h.borrow();
        let mut cur = Some(node_id);
        while let Some(id) = cur {
            let n = st.tree.nodes.get(&id)?;
            if n.tag.eq_ignore_ascii_case("a")
                && let Some(href) = n.attrs.get("href")
                && !href.is_empty()
            {
                return Some(href.clone());
            }
            cur = n.parent;
        }
        None
    })
}

pub fn next_timer_due() -> Option<Instant> {
    HOST.with(|h| h.borrow().timers.iter().map(|t| t.due).min())
}

pub fn dispatch_ui_event(target_id: NodeId, ev_type: &str, key: &str, value: &str, x: f64, y: f64) {
    dispatch_ui_event_with_href(target_id, ev_type, key, value, x, y, None);
}

pub fn dispatch_ui_event_with_href(
    target_id: NodeId,
    ev_type: &str,
    key: &str,
    value: &str,
    x: f64,
    y: f64,
    fallback_href: Option<&str>,
) {
    let ev = make_event(ev_type, true, true);
    obj_set(&ev, "key", js_str(key));
    obj_set(&ev, "clientX", Value::Number(x));
    obj_set(&ev, "clientY", Value::Number(y));
    obj_set(&ev, "pageX", Value::Number(x));
    obj_set(&ev, "pageY", Value::Number(y));
    obj_set(&ev, "screenX", Value::Number(x));
    obj_set(&ev, "screenY", Value::Number(y));
    obj_set(&ev, "x", Value::Number(x));
    obj_set(&ev, "y", Value::Number(y));
    if target_id > 0 {
        let el = wrap_node(target_id);
        if ev_type == "input" {
            HOST.with(|h| h.borrow_mut().tree.set_attribute(target_id, "value", value));
            obj_set(&el, "value", js_str(value));
        }
        if ev_type == "click" {
            let doc = obj_get(&runtime::global_this(), "document");
            obj_set(&doc, "activeElement", el.clone());
        }
        obj_set(&ev, "target", el.clone());
        obj_set(&ev, "srcElement", el.clone());
        let _ = dispatch_node_event(target_id, ev_type, ev.clone());
    } else {
        dispatch_window_event(ev_type, ev.clone());
    }
    if ev_type == "click" && !matches!(obj_get(&ev, "defaultPrevented"), Value::Bool(true)) {
        let href = (target_id > 0)
            .then(|| find_anchor_href(target_id))
            .flatten()
            .or_else(|| fallback_href.map(str::to_string));
        if let Some(h) = href {
            let resolved = resolve_script_url(&h);
            if resolved.starts_with("http://") || resolved.starts_with("https://") {
                open_external_url(&resolved);
            }
        }
    }
    drain_timers_and_jobs(32);
}

pub fn dispatch_resize(width: f64, height: f64) {
    HOST.with(|h| {
        let mut st = h.borrow_mut();
        st.viewport_w = width;
        st.viewport_h = height;
    });
    let g = runtime::global_this();
    obj_set(&g, "innerWidth", Value::Number(width));
    obj_set(&g, "innerHeight", Value::Number(height));
    let ev = make_event("resize", false, false);
    dispatch_window_event("resize", ev);
    drain_timers_and_jobs(16);
}

pub fn fire_dom_loaded() {
    let doc_id = HOST.with(|h| h.borrow().tree.root);
    let dcl = make_event("DOMContentLoaded", true, false);
    dispatch_node_event(doc_id, "DOMContentLoaded", dcl);
    let dcl_w = make_event("DOMContentLoaded", true, false);
    dispatch_window_event("DOMContentLoaded", dcl_w);
    let load_ev = make_event("load", false, false);
    dispatch_window_event("load", load_ev);
    drain_timers_and_jobs(128);
}

fn dispatch_window_event(ev_type: &str, ev: Value) {
    let cbs: Vec<Value> = HOST.with(|h| {
        h.borrow()
            .window_listeners
            .get(ev_type)
            .cloned()
            .unwrap_or_default()
    });
    for cb in cbs {
        if let Err(e) = cb.call(std::slice::from_ref(&ev)) {
            record_error(&format!("window.on{ev_type}"), &e.to_string());
        }
    }
}

fn dispatch_node_event(node_id: NodeId, ev_type: &str, ev: Value) -> bool {
    let target_wrapper = wrap_node(node_id);
    if matches!(obj_get(&ev, "target"), Value::Null | Value::Undefined) {
        obj_set(&ev, "target", target_wrapper.clone());
    }
    if matches!(obj_get(&ev, "srcElement"), Value::Null | Value::Undefined) {
        obj_set(&ev, "srcElement", obj_get(&ev, "target"));
    }
    // Build full propagation path once for composedPath() and bubbling.
    let mut path: Vec<NodeId> = Vec::new();
    HOST.with(|h| {
        let st = h.borrow();
        let mut cur = Some(node_id);
        while let Some(id) = cur {
            path.push(id);
            cur = st.tree.nodes.get(&id).and_then(|n| n.parent);
        }
    });
    let path_wrappers: Vec<Value> = path.iter().copied().map(wrap_node).collect();
    let path_for_fn = path_wrappers.clone();
    obj_set(&ev, "composedPath", fn_val(move |_, _, _| Ok(Value::array(path_for_fn.clone()))));
    let bubbles = matches!(obj_get(&ev, "bubbles"), Value::Bool(true));
    for (idx, id) in path.iter().copied().enumerate() {
        if idx > 0 && !bubbles {
            break;
        }
        if matches!(obj_get(&ev, "_stopped"), Value::Bool(true)) {
            break;
        }
        let cbs: Vec<Value> = HOST.with(|h| {
            h.borrow()
                .listeners
                .get(&(id, ev_type.to_string()))
                .cloned()
                .unwrap_or_default()
        });
        let wrapper = path_wrappers[idx].clone();
        obj_set(&ev, "currentTarget", wrapper.clone());
        obj_set(&ev, "eventPhase", Value::Number(if idx == 0 { 2.0 } else { 3.0 }));
        let on_prop = obj_get(&wrapper, &format!("on{ev_type}"));
        if on_prop.is_callable()
            && let Err(e) = on_prop.call_with_receiver(wrapper.clone(), std::slice::from_ref(&ev))
        {
            record_error(&format!("on{ev_type}"), &e.to_string());
        }
        for cb in cbs {
            if matches!(obj_get(&ev, "_immediateStopped"), Value::Bool(true)) {
                break;
            }
            if let Err(e) = cb.call_with_receiver(wrapper.clone(), std::slice::from_ref(&ev)) {
                record_error(&format!("listener:{ev_type}(id={id})"), &e.to_string());
            }
        }
    }
    if bubbles && !matches!(obj_get(&ev, "_stopped"), Value::Bool(true)) {
        let g = runtime::global_this();
        obj_set(&ev, "currentTarget", g.clone());
        obj_set(&ev, "eventPhase", Value::Number(3.0));
        dispatch_window_event(ev_type, ev.clone());
    }
    obj_set(&ev, "currentTarget", Value::Null);
    obj_set(&ev, "eventPhase", Value::Number(0.0));
    !matches!(obj_get(&ev, "defaultPrevented"), Value::Bool(true))
}

fn make_event(ev_type: &str, bubbles: bool, cancelable: bool) -> Value {
    let ev = Value::object();
    obj_set(&ev, "type", js_str(ev_type));
    obj_set(&ev, "bubbles", Value::Bool(bubbles));
    obj_set(&ev, "cancelable", Value::Bool(cancelable));
    obj_set(&ev, "composed", Value::Bool(bubbles));
    obj_set(&ev, "defaultPrevented", Value::Bool(false));
    obj_set(&ev, "cancelBubble", Value::Bool(false));
    obj_set(&ev, "returnValue", Value::Bool(true));
    obj_set(&ev, "isTrusted", Value::Bool(true));
    obj_set(&ev, "eventPhase", Value::Number(0.0));
    obj_set(&ev, "timeStamp", Value::Number(HOST.with(|h| h.borrow().start_instant.elapsed().as_secs_f64() * 1000.0)));
    obj_set(&ev, "detail", Value::Number(if ev_type == "click" { 1.0 } else { 0.0 }));
    obj_set(&ev, "button", Value::Number(0.0));
    obj_set(&ev, "buttons", Value::Number(0.0));
    obj_set(&ev, "which", Value::Number(if ev_type == "click" { 1.0 } else { 0.0 }));
    obj_set(&ev, "altKey", Value::Bool(false));
    obj_set(&ev, "ctrlKey", Value::Bool(false));
    obj_set(&ev, "metaKey", Value::Bool(false));
    obj_set(&ev, "shiftKey", Value::Bool(false));
    obj_set(&ev, "relatedTarget", Value::Null);
    obj_set(&ev, "target", Value::Null);
    obj_set(&ev, "srcElement", Value::Null);
    obj_set(&ev, "currentTarget", Value::Null);
    obj_set(&ev, "view", runtime::global_this());
    obj_set(&ev, "_stopped", Value::Bool(false));
    obj_set(&ev, "_immediateStopped", Value::Bool(false));
    obj_set(&ev, "getModifierState", fn_val(|_, _, _| Ok(Value::Bool(false))));
    obj_set(&ev, "composedPath", fn_val(|_, _, _| Ok(Value::array(Vec::new()))));
    obj_set(&ev, "preventDefault", fn_val(|this, _, _| {
        obj_set(&this, "defaultPrevented", Value::Bool(true));
        obj_set(&this, "returnValue", Value::Bool(false));
        Ok(Value::Undefined)
    }));
    obj_set(&ev, "stopPropagation", fn_val(|this, _, _| {
        obj_set(&this, "_stopped", Value::Bool(true));
        obj_set(&this, "cancelBubble", Value::Bool(true));
        Ok(Value::Undefined)
    }));
    obj_set(&ev, "stopImmediatePropagation", fn_val(|this, _, _| {
        obj_set(&this, "_stopped", Value::Bool(true));
        obj_set(&this, "_immediateStopped", Value::Bool(true));
        obj_set(&this, "cancelBubble", Value::Bool(true));
        Ok(Value::Undefined)
    }));
    ev
}

fn script_cache_dir() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("Ferrous").join("script_cache");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

fn script_cache_path(url: &str) -> Option<std::path::PathBuf> {
    use sha2::{Digest, Sha256};
    let dir = script_cache_dir()?;
    let digest = Sha256::digest(url.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Some(dir.join(format!("{hex}.js")))
}

thread_local! {
    static SCRIPT_HTTP_CLIENT: RefCell<Option<reqwest::blocking::Client>> = const { RefCell::new(None) };
}

fn fetch_script_cached(full: &str) -> Result<Vec<u8>, String> {
    if let Some(path) = script_cache_path(full)
        && let Ok(bytes) = std::fs::read(&path)
        && !bytes.is_empty()
    {
        HOST.with(|h| h.borrow().trace_msg("script-cache-hit", &format!("{} bytes {full}", bytes.len())));
        return Ok(bytes);
    }
    HOST.with(|h| h.borrow().trace_msg("script-fetch", full));
    let client = SCRIPT_HTTP_CLIENT.with(|cell| {
        if cell.borrow().is_none() {
            let c = reqwest::blocking::Client::builder()
                .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
                .pool_max_idle_per_host(8)
                .build()
                .map_err(|e| e.to_string())?;
            *cell.borrow_mut() = Some(c);
        }
        Ok::<reqwest::blocking::Client, String>(cell.borrow().as_ref().unwrap().clone())
    })?;
    let bytes = client
        .get(full)
        .send()
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?
        .bytes()
        .map(|b| b.to_vec())
        .map_err(|e| e.to_string())?;
    if let Some(path) = script_cache_path(full) {
        let tmp = path.with_extension("js.tmp");
        if std::fs::write(&tmp, &bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
    Ok(bytes)
}

fn vm_cache_path(origin: &str) -> Option<std::path::PathBuf> {
    use sha2::{Digest, Sha256};
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("Ferrous").join("vm_cache");
    std::fs::create_dir_all(&dir).ok()?;
    let digest = Sha256::digest(origin.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Some(dir.join(format!("{hex}.fvm")))
}

/// Compile and execute a dynamic `<script>` source strictly inside **FerricVM** (no Boa, no V8).
pub fn execute_dynamic_script_in_ferric_vm(src: &str, origin: &str) {
    let t0 = Instant::now();
    let (res, hit) = if src.len() >= 4096
        && let Some(path) = vm_cache_path(origin)
    {
        ferric_rt::ferric_vm::indirect_eval_cached(src, &path)
    } else {
        (ferric_rt::ferric_vm::indirect_eval(&[js_str(src)]), false)
    };
    let elapsed_ms = t0.elapsed().as_millis();
    let mode = if hit { "vm-cache-hit" } else { "vm-compiled" };
    HOST.with(|h| {
        h.borrow()
            .trace_msg("script-vm", &format!("{mode} {} bytes from {origin} took {elapsed_ms}ms", src.len()));
    });
    if let Err(err) = res {
        record_error(&format!("FerricVM({origin})"), &err.to_string());
    }
}

fn resolve_script_url(src: &str) -> String {
    if src.starts_with("http://") || src.starts_with("https://") {
        src.to_string()
    } else if src.starts_with("//") {
        format!("https:{src}")
    } else {
        let base = HOST.with(|h| h.borrow().base_origin.clone());
        if let Ok(u) = url::Url::parse(&base).and_then(|b| b.join(src)) {
            u.to_string()
        } else {
            src.to_string()
        }
    }
}

fn maybe_run_injected_script(child_id: NodeId) {
    let info = HOST.with(|h| {
        let mut st = h.borrow_mut();
        let n = st.tree.nodes.get(&child_id)?;
        if n.tag != "script" {
            return None;
        }
        let type_attr = n.attrs.get("type").map(|s| s.to_ascii_lowercase());
        if let Some(t) = &type_attr
            && !t.is_empty()
            && t != "text/javascript"
            && t != "application/javascript"
            && t != "application/x-javascript"
            && t != "module"
        {
            return None;
        }
        let src = n.attrs.get("src").cloned();
        let inline = st.tree.text_content(child_id);
        let key = src.clone().unwrap_or_else(|| format!("inline:{child_id}"));
        if st.executed_scripts.contains(&key) {
            return None;
        }
        st.executed_scripts.push(key);
        Some((src, inline))
    });
    let Some((src_opt, inline)) = info else {
        return;
    };
    if let Some(src) = src_opt {
        let full = resolve_script_url(&src);
        let cached = HOST.with(|h| h.borrow().vfs.get(&src).cloned());
        let bytes = if let Some(b) = cached {
            Ok(b)
        } else {
            fetch_script_cached(&full)
        };
        match bytes {
            Ok(b) => {
                if let Ok(code) = String::from_utf8(b) {
                    execute_dynamic_script_in_ferric_vm(&code, &full);
                    let ev = make_event("load", false, false);
                    dispatch_node_event(child_id, "load", ev);
                }
            }
            Err(e) => {
                record_error("script-fetch", &format!("{full}: {e}"));
                let ev = make_event("error", false, false);
                dispatch_node_event(child_id, "error", ev);
            }
        }
    } else if !inline.trim().is_empty() {
        execute_dynamic_script_in_ferric_vm(&inline, &format!("inline:{child_id}"));
    }
}

fn data_attr_to_camel(attr: &str) -> String {
    let rest = attr.strip_prefix("data-").unwrap_or(attr);
    let mut out = String::new();
    let mut upper = false;
    for ch in rest.chars() {
        if ch == '-' {
            upper = true;
        } else if upper {
            out.extend(ch.to_uppercase());
            upper = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn set_proto_from_global(obj: &Value, ctor_name: &str) {
    let ctor = obj_get(&runtime::global_this(), ctor_name);
    let mut proto = obj_get(&ctor, "prototype");
    if !matches!(proto, Value::Object(_)) {
        proto = Value::object();
        obj_set(&ctor, "prototype", proto.clone());
    }
    if let Value::Object(h) = obj {
        h.borrow_mut().prototype = Some(proto);
    }
}

fn wrap_node(id: NodeId) -> Value {
    if let Some(existing) = HOST.with(|h| h.borrow().node_wrappers.get(&id).cloned()) {
        return existing;
    }
    let (node_type, tag_name, data_attrs, nonce_val) = HOST.with(|h| {
        match h.borrow().tree.nodes.get(&id) {
            Some(n) => {
                let nt = match n.kind {
                    NodeKind::Document => 9,
                    NodeKind::Text => 3,
                    NodeKind::Comment => 8,
                    NodeKind::Element if n.tag == "fragment" => 11,
                    NodeKind::Element => 1,
                };
                let das: Vec<(String, String)> = n
                    .attrs
                    .iter()
                    .filter(|(k, _)| k.starts_with("data-"))
                    .map(|(k, v)| (data_attr_to_camel(k), v.clone()))
                    .collect();
                let nonce = n.attrs.get("nonce").cloned();
                (nt, n.tag.to_ascii_uppercase(), das, nonce)
            }
            None => (1, "DIV".to_string(), Vec::new(), None),
        }
    });
    let el = Value::object();
    let proto_name = match (node_type, tag_name.as_str()) {
        (9, _) => "Document",
        (1, "SCRIPT") => "HTMLScriptElement",
        (1, "LINK") => "HTMLLinkElement",
        (1, "STYLE") => "HTMLStyleElement",
        (1, "DIV") => "HTMLDivElement",
        (1, "INPUT") => "HTMLInputElement",
        (1, "IMG") => "HTMLImageElement",
        (1, "CANVAS") => "HTMLCanvasElement",
        (1, "A") => "HTMLAnchorElement",
        (1, "SVG") => "SVGElement",
        (1, _) => "HTMLElement",
        _ => "Node",
    };
    set_proto_from_global(&el, proto_name);
    obj_set(&el, "_id", Value::Number(id as f64));
    obj_set(&el, "nodeType", Value::Number(node_type as f64));
    obj_set(&el, "tagName", js_str(&tag_name));
    obj_set(&el, "nodeName", js_str(&tag_name));
    obj_set(&el, "localName", js_str(&tag_name.to_ascii_lowercase()));
    obj_set(&el, "namespaceURI", js_str("http://www.w3.org/1999/xhtml"));
    if node_type != 9 {
        obj_accessor(
            &el,
            "ownerDocument",
            move |_, _, _| Ok(obj_get(&runtime::global_this(), "document")),
            |_, _, _| Ok(Value::Undefined),
        );
    } else {
        obj_set(&el, "ownerDocument", Value::Null);
    }
    obj_accessor(
        &el,
        "nodeValue",
        move |_, _, _| {
            let v = HOST.with(|h| {
                let st = h.borrow();
                let n = st.tree.nodes.get(&id)?;
                matches!(n.kind, NodeKind::Text | NodeKind::Comment).then(|| n.text.clone())
            });
            Ok(v.map(|s| js_str(&s)).unwrap_or(Value::Null))
        },
        move |_, _, args| {
            let txt = args.first().map(val_to_string).unwrap_or_default();
            HOST.with(|h| {
                let mut st = h.borrow_mut();
                if let Some(n) = st.tree.nodes.get_mut(&id) {
                    n.text = txt.clone();
                }
                st.emit_patch(json!({ "op": "text", "id": id, "text": txt }));
            });
            Ok(Value::Undefined)
        },
    );
    if let Some(n) = nonce_val {
        obj_set(&el, "nonce", js_str(&n));
    } else if tag_name == "SCRIPT" {
        obj_set(&el, "nonce", js_str(""));
    }
    obj_set(&el, "style", make_style_object(id));
    obj_set(&el, "classList", make_class_list(id));
    let dataset = Value::object();
    set_proto_from_global(&dataset, "DOMStringMap");
    for (k, v) in data_attrs {
        obj_set(&dataset, &k, js_str(&v));
    }
    obj_set(&el, "dataset", dataset);
    obj_set(&el, "parentNode", Value::Null);
    obj_set(&el, "firstChild", Value::Null);
    obj_set(&el, "lastChild", Value::Null);
    obj_set(&el, "children", Value::array(vec![]));
    obj_set(&el, "childNodes", Value::array(vec![]));
    obj_accessor(
        &el,
        "parentNode",
        move |_, _, _| {
            let p = HOST.with(|h| h.borrow().tree.nodes.get(&id).and_then(|n| n.parent));
            Ok(p.map(wrap_node).unwrap_or(Value::Null))
        },
        |_, _, _| Ok(Value::Undefined),
    );
    obj_accessor(
        &el,
        "parentElement",
        move |_, _, _| {
            let p = HOST.with(|h| {
                let st = h.borrow();
                let pid = st.tree.nodes.get(&id).and_then(|n| n.parent)?;
                matches!(st.tree.nodes.get(&pid)?.kind, NodeKind::Element).then_some(pid)
            });
            Ok(p.map(wrap_node).unwrap_or(Value::Null))
        },
        |_, _, _| Ok(Value::Undefined),
    );
    obj_accessor(
        &el,
        "firstChild",
        move |_, _, _| {
            let c = HOST.with(|h| h.borrow().tree.nodes.get(&id).and_then(|n| n.children.first().copied()));
            Ok(c.map(wrap_node).unwrap_or(Value::Null))
        },
        |_, _, _| Ok(Value::Undefined),
    );
    obj_accessor(
        &el,
        "lastChild",
        move |_, _, _| {
            let c = HOST.with(|h| h.borrow().tree.nodes.get(&id).and_then(|n| n.children.last().copied()));
            Ok(c.map(wrap_node).unwrap_or(Value::Null))
        },
        |_, _, _| Ok(Value::Undefined),
    );
    obj_accessor(
        &el,
        "nextSibling",
        move |_, _, _| {
            let s = HOST.with(|h| {
                let st = h.borrow();
                let pid = st.tree.nodes.get(&id)?.parent?;
                let sibs = &st.tree.nodes.get(&pid)?.children;
                let pos = sibs.iter().position(|&c| c == id)?;
                sibs.get(pos + 1).copied()
            });
            Ok(s.map(wrap_node).unwrap_or(Value::Null))
        },
        |_, _, _| Ok(Value::Undefined),
    );
    obj_accessor(
        &el,
        "previousSibling",
        move |_, _, _| {
            let s = HOST.with(|h| {
                let st = h.borrow();
                let pid = st.tree.nodes.get(&id)?.parent?;
                let sibs = &st.tree.nodes.get(&pid)?.children;
                let pos = sibs.iter().position(|&c| c == id)?;
                if pos == 0 { None } else { sibs.get(pos - 1).copied() }
            });
            Ok(s.map(wrap_node).unwrap_or(Value::Null))
        },
        |_, _, _| Ok(Value::Undefined),
    );
    obj_accessor(
        &el,
        "childNodes",
        move |_, _, _| {
            let cs = HOST.with(|h| {
                h.borrow()
                    .tree
                    .nodes
                    .get(&id)
                    .map(|n| n.children.clone())
                    .unwrap_or_default()
            });
            Ok(Value::array(cs.into_iter().map(wrap_node).collect()))
        },
        |_, _, _| Ok(Value::Undefined),
    );
    obj_accessor(
        &el,
        "children",
        move |_, _, _| {
            let cs = HOST.with(|h| {
                let st = h.borrow();
                st.tree
                    .nodes
                    .get(&id)
                    .map(|n| {
                        n.children
                            .iter()
                            .copied()
                            .filter(|cid| {
                                st.tree
                                    .nodes
                                    .get(cid)
                                    .is_some_and(|cn| matches!(cn.kind, NodeKind::Element))
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            });
            Ok(Value::array(cs.into_iter().map(wrap_node).collect()))
        },
        |_, _, _| Ok(Value::Undefined),
    );

    obj_set(&el, "appendChild", fn_val(move |_, _, args| {
        let child = args.first().cloned().unwrap_or(Value::Undefined);
        let cid = val_to_f64(&obj_get(&child, "_id")) as NodeId;
        if cid > 0 {
            let moved: Vec<NodeId> = HOST.with(|h| {
                let mut st = h.borrow_mut();
                let is_frag = st.tree.nodes.get(&cid).is_some_and(|n| n.tag == "fragment");
                if is_frag {
                    let kids = st.tree.nodes.get_mut(&cid).map(|n| std::mem::take(&mut n.children)).unwrap_or_default();
                    for &k in &kids {
                        st.tree.append_child(id, k);
                        st.emit_patch(json!({ "op": "append", "parent": id, "child": k }));
                    }
                    kids
                } else {
                    st.tree.append_child(id, cid);
                    st.emit_patch(json!({ "op": "append", "parent": id, "child": cid }));
                    vec![cid]
                }
            });
            for k in moved {
                maybe_run_injected_script(k);
            }
        }
        Ok(child)
    }));
    obj_set(&el, "insertBefore", fn_val(move |_, _, args| {
        let child = args.first().cloned().unwrap_or(Value::Undefined);
        let ref_v = args.get(1).cloned().unwrap_or(Value::Null);
        let cid = val_to_f64(&obj_get(&child, "_id")) as NodeId;
        let rid = val_to_f64(&obj_get(&ref_v, "_id")) as NodeId;
        if cid > 0 {
            let ref_opt = (rid > 0).then_some(rid);
            let moved: Vec<NodeId> = HOST.with(|h| {
                let mut st = h.borrow_mut();
                let is_frag = st.tree.nodes.get(&cid).is_some_and(|n| n.tag == "fragment");
                if is_frag {
                    let kids = st.tree.nodes.get_mut(&cid).map(|n| std::mem::take(&mut n.children)).unwrap_or_default();
                    for &k in &kids {
                        st.tree.insert_before(id, k, ref_opt);
                        st.emit_patch(json!({ "op": "insertBefore", "parent": id, "child": k, "ref": ref_opt }));
                    }
                    kids
                } else {
                    st.tree.insert_before(id, cid, ref_opt);
                    st.emit_patch(json!({ "op": "insertBefore", "parent": id, "child": cid, "ref": ref_opt }));
                    vec![cid]
                }
            });
            for k in moved {
                maybe_run_injected_script(k);
            }
        }
        Ok(child)
    }));
    obj_set(&el, "removeChild", fn_val(move |_, _, args| {
        let child = args.first().cloned().unwrap_or(Value::Undefined);
        let cid = val_to_f64(&obj_get(&child, "_id")) as NodeId;
        if cid > 0 {
            HOST.with(|h| {
                let mut st = h.borrow_mut();
                st.tree.remove_child(id, cid);
                st.emit_patch(json!({ "op": "remove", "child": cid }));
            });
        }
        Ok(child)
    }));
    obj_set(&el, "replaceChild", fn_val(move |_, _, args| {
        let new_c = args.first().cloned().unwrap_or(Value::Undefined);
        let old_c = args.get(1).cloned().unwrap_or(Value::Undefined);
        let nid = val_to_f64(&obj_get(&new_c, "_id")) as NodeId;
        let oid = val_to_f64(&obj_get(&old_c, "_id")) as NodeId;
        if nid > 0 && oid > 0 {
            HOST.with(|h| {
                let mut st = h.borrow_mut();
                st.tree.insert_before(id, nid, Some(oid));
                st.tree.remove_child(id, oid);
                st.emit_patch(json!({ "op": "insertBefore", "parent": id, "child": nid, "ref": oid }));
                st.emit_patch(json!({ "op": "remove", "child": oid }));
            });
        }
        Ok(old_c)
    }));
    obj_set(&el, "remove", fn_val(move |_, _, _| {
        HOST.with(|h| {
            let mut st = h.borrow_mut();
            if let Some(p) = st.tree.nodes.get(&id).and_then(|n| n.parent) {
                st.tree.remove_child(p, id);
                st.emit_patch(json!({ "op": "remove", "child": id }));
            }
        });
        Ok(Value::Undefined)
    }));
    obj_set(&el, "setAttribute", fn_val(move |this, _, args| {
        let k = args.first().map(val_to_string).unwrap_or_default();
        let v = args.get(1).map(val_to_string).unwrap_or_default();
        if k.starts_with("data-") {
            let ds = obj_get(&this, "dataset");
            obj_set(&ds, &data_attr_to_camel(&k), js_str(&v));
        }
        HOST.with(|h| {
            let mut st = h.borrow_mut();
            st.tree.set_attribute(id, &k, &v);
            st.emit_patch(json!({ "op": "attr", "id": id, "name": k, "value": v }));
        });
        Ok(Value::Undefined)
    }));
    obj_set(&el, "getAttribute", fn_val(move |_, _, args| {
        let k = args.first().map(val_to_string).unwrap_or_default();
        let v = HOST.with(|h| h.borrow().tree.get_attribute(id, &k));
        Ok(v.map(|s| js_str(&s)).unwrap_or(Value::Null))
    }));
    obj_set(&el, "removeAttribute", fn_val(move |_, _, args| {
        let k = args.first().map(val_to_string).unwrap_or_default();
        HOST.with(|h| {
            let mut st = h.borrow_mut();
            st.tree.remove_attribute(id, &k);
            st.emit_patch(json!({ "op": "rmAttr", "id": id, "name": k }));
        });
        Ok(Value::Undefined)
    }));
    obj_set(&el, "hasAttribute", fn_val(move |_, _, args| {
        let k = args.first().map(val_to_string).unwrap_or_default();
        Ok(Value::Bool(HOST.with(|h| h.borrow().tree.get_attribute(id, &k).is_some())))
    }));
    obj_set(&el, "querySelector", fn_val(move |_, _, args| {
        let sel = args.first().map(val_to_string).unwrap_or_default();
        let hit = HOST.with(|h| h.borrow().tree.query_selector(id, &sel));
        Ok(hit.map(wrap_node).unwrap_or(Value::Null))
    }));
    obj_set(&el, "querySelectorAll", fn_val(move |_, _, args| {
        let sel = args.first().map(val_to_string).unwrap_or_default();
        let hits = HOST.with(|h| h.borrow().tree.query_selector_all(id, &sel));
        Ok(Value::array(hits.into_iter().map(wrap_node).collect()))
    }));
    obj_set(&el, "getElementsByTagName", fn_val(move |_, _, args| {
        let sel = args.first().map(val_to_string).unwrap_or_default();
        let hits = HOST.with(|h| h.borrow().tree.query_selector_all(id, &sel));
        Ok(Value::array(hits.into_iter().map(wrap_node).collect()))
    }));
    obj_set(&el, "getElementsByClassName", fn_val(move |_, _, args| {
        let cls = args.first().map(val_to_string).unwrap_or_default();
        let sel = format!(".{}", cls.trim().split_whitespace().collect::<Vec<_>>().join("."));
        let hits = HOST.with(|h| h.borrow().tree.query_selector_all(id, &sel));
        Ok(Value::array(hits.into_iter().map(wrap_node).collect()))
    }));
    obj_set(&el, "addEventListener", fn_val(move |_, _, args| {
        let ev = args.first().map(val_to_string).unwrap_or_default();
        if let Some(cb) = args.get(1)
            && cb.is_callable()
        {
            HOST.with(|h| {
                h.borrow_mut().listeners.entry((id, ev)).or_default().push(cb.clone());
            });
        }
        Ok(Value::Undefined)
    }));
    obj_set(&el, "removeEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
    obj_set(&el, "dispatchEvent", fn_val(move |_, _, args| {
        let ev = args.first().cloned().unwrap_or_else(|| make_event("event", false, false));
        let ev_type = val_to_string(&obj_get(&ev, "type"));
        Ok(Value::Bool(dispatch_node_event(id, &ev_type, ev)))
    }));
    obj_set(&el, "contains", fn_val(move |_, _, args| {
        let other = args.first().cloned().unwrap_or(Value::Null);
        let oid = val_to_f64(&obj_get(&other, "_id")) as NodeId;
        let found = HOST.with(|h| {
            let st = h.borrow();
            let mut cur = Some(oid);
            while let Some(c) = cur {
                if c == id { return true; }
                cur = st.tree.nodes.get(&c).and_then(|n| n.parent);
            }
            false
        });
        Ok(Value::Bool(found))
    }));
    obj_set(&el, "matches", fn_val(move |_, _, args| {
        let sel = args.first().map(val_to_string).unwrap_or_default();
        Ok(Value::Bool(HOST.with(|h| h.borrow().tree.matches_selector(id, &sel))))
    }));
    obj_set(&el, "closest", fn_val(move |_, _, args| {
        let sel = args.first().map(val_to_string).unwrap_or_default();
        let hit = HOST.with(|h| {
            let st = h.borrow();
            let mut cur = Some(id);
            while let Some(c) = cur {
                if st.tree.matches_selector(c, &sel) { return Some(c); }
                cur = st.tree.nodes.get(&c).and_then(|n| n.parent);
            }
            None
        });
        Ok(hit.map(wrap_node).unwrap_or(Value::Null))
    }));
    obj_set(&el, "cloneNode", fn_val(move |_, _, _| {
        let new_id = HOST.with(|h| {
            let mut st = h.borrow_mut();
            let tag = st.tree.nodes.get(&id).map(|n| n.tag.clone()).unwrap_or_else(|| "div".into());
            let nid = st.tree.create_element(&tag);
            st.emit_patch(json!({ "op": "create", "id": nid, "tag": tag }));
            nid
        });
        Ok(wrap_node(new_id))
    }));
    obj_set(&el, "getBoundingClientRect", fn_val(|_, _, _| {
        let r = Value::object();
        for k in ["x", "y", "width", "height", "top", "left", "right", "bottom"] {
            obj_set(&r, k, Value::Number(0.0));
        }
        Ok(r)
    }));
    obj_set(&el, "focus", fn_val(|_, _, _| Ok(Value::Undefined)));
    obj_set(&el, "blur", fn_val(|_, _, _| Ok(Value::Undefined)));
    obj_set(&el, "click", fn_val(move |_, _, _| {
        let ev = make_event("click", true, true);
        dispatch_node_event(id, "click", ev.clone());
        if !matches!(obj_get(&ev, "defaultPrevented"), Value::Bool(true))
            && let Some(href) = find_anchor_href(id)
        {
            let resolved = resolve_script_url(&href);
            if resolved.starts_with("http://") || resolved.starts_with("https://") {
                open_external_url(&resolved);
            }
        }
        Ok(Value::Undefined)
    }));
    obj_set(&el, "scrollIntoView", fn_val(|_, _, _| Ok(Value::Undefined)));
    obj_set(&el, "getContext", fn_val(move |this, _, args| {
        let kind = args.first().map(val_to_string).unwrap_or_default();
        if kind != "2d" {
            return Ok(Value::Null);
        }
        let ctx = Value::object();
        obj_set(&ctx, "canvas", this);
        for (prop, default) in [
            ("fillStyle", "#000000"),
            ("strokeStyle", "#000000"),
            ("font", "10px sans-serif"),
            ("textAlign", "start"),
            ("textBaseline", "alphabetic"),
            ("lineCap", "butt"),
            ("lineJoin", "miter"),
        ] {
            let p_name = prop.to_string();
            let p_val = Rc::new(RefCell::new(default.to_string()));
            let g_val = p_val.clone();
            obj_accessor(
                &ctx,
                prop,
                move |_, _, _| Ok(js_str(&g_val.borrow())),
                move |_, _, a| {
                    let s = a.first().map(val_to_string).unwrap_or_default();
                    *p_val.borrow_mut() = s.clone();
                    HOST.with(|h| h.borrow_mut().emit_patch(json!({ "op": "canvas2d", "id": id, "cmd": "prop", "prop": p_name, "value": s })));
                    Ok(Value::Undefined)
                },
            );
        }
        for (prop, default) in [("lineWidth", 1.0), ("globalAlpha", 1.0)] {
            let p_name = prop.to_string();
            let p_val = Rc::new(RefCell::new(default));
            let g_val = p_val.clone();
            obj_accessor(
                &ctx,
                prop,
                move |_, _, _| Ok(Value::Number(*g_val.borrow())),
                move |_, _, a| {
                    let n = a.first().map(val_to_f64).unwrap_or(default);
                    *p_val.borrow_mut() = n;
                    HOST.with(|h| h.borrow_mut().emit_patch(json!({ "op": "canvas2d", "id": id, "cmd": "prop", "prop": p_name, "value": n })));
                    Ok(Value::Undefined)
                },
            );
        }
        for method in [
            "fillRect", "strokeRect", "clearRect", "beginPath", "closePath",
            "moveTo", "lineTo", "rect", "arc", "stroke", "fill", "save",
            "restore", "scale", "translate", "rotate", "setTransform",
        ] {
            let m_name = method.to_string();
            obj_set(&ctx, method, fn_val(move |_, _, a| {
                let nums: Vec<f64> = a.iter().map(val_to_f64).collect();
                HOST.with(|h| h.borrow_mut().emit_patch(json!({ "op": "canvas2d", "id": id, "cmd": m_name, "args": nums })));
                Ok(Value::Undefined)
            }));
        }
        obj_set(&ctx, "measureText", fn_val(|_, _, a| {
            let s = a.first().map(val_to_string).unwrap_or_default();
            let m = Value::object();
            obj_set(&m, "width", Value::Number((s.len() as f64) * 7.0));
            Ok(m)
        }));
        Ok(ctx)
    }));

    // Live DOM-patch accessors so `el.textContent = "..."`, `el.innerHTML = "..."`,
    // `el.className = "..."`, `el.id = "..."`, `el.value = "..."`, `el.src = "..."`
    // immediately update both the Rust DOM tree AND the zero-app-JS painter!
    obj_accessor(
        &el,
        "textContent",
        move |_, _, _| Ok(js_str(&HOST.with(|h| h.borrow().tree.text_content(id)))),
        move |_, _, args| {
            let txt = args.first().map(val_to_string).unwrap_or_default();
            HOST.with(|h| {
                let mut st = h.borrow_mut();
                st.tree.set_text_content(id, &txt);
                st.emit_patch(json!({ "op": "text", "id": id, "text": txt }));
            });
            Ok(Value::Undefined)
        },
    );
    obj_accessor(
        &el,
        "innerHTML",
        move |_, _, _| Ok(js_str(&HOST.with(|h| h.borrow().tree.text_content(id)))),
        move |_, _, args| {
            let html = args.first().map(val_to_string).unwrap_or_default();
            HOST.with(|h| {
                let mut st = h.borrow_mut();
                let old_children: Vec<NodeId> = st
                    .tree
                    .nodes
                    .get(&id)
                    .map(|n| n.children.clone())
                    .unwrap_or_default();
                for ch in old_children {
                    st.tree.remove_child(id, ch);
                }
                parse_html_into(&mut st.tree, id, &html);
                st.emit_patch(json!({ "op": "innerHTML", "id": id, "html": html }));
            });
            Ok(Value::Undefined)
        },
    );
    for (prop, attr) in [
        ("id", "id"),
        ("className", "class"),
        ("value", "value"),
        ("src", "src"),
        ("href", "href"),
        ("width", "width"),
        ("height", "height"),
    ] {
        let attr_g = attr.to_string();
        let attr_s = attr.to_string();
        obj_accessor(
            &el,
            prop,
            move |_, _, _| {
                Ok(js_str(
                    &HOST
                        .with(|h| h.borrow().tree.get_attribute(id, &attr_g))
                        .unwrap_or_default(),
                ))
            },
            move |_, _, args| {
                let v = args.first().map(val_to_string).unwrap_or_default();
                HOST.with(|h| {
                    let mut st = h.borrow_mut();
                    st.tree.set_attribute(id, &attr_s, &v);
                    st.emit_patch(json!({ "op": "attr", "id": id, "name": attr_s, "value": v }));
                });
                Ok(Value::Undefined)
            },
        );
    }

    HOST.with(|h| {
        h.borrow_mut().node_wrappers.insert(id, el.clone());
    });
    el
}

fn make_style_object(id: NodeId) -> Value {
    let st = Value::object();
    obj_set(&st, "setProperty", fn_val(move |_, _, args| {
        let k = args.first().map(val_to_string).unwrap_or_default();
        let v = args.get(1).map(val_to_string).unwrap_or_default();
        HOST.with(|h| {
            let mut s = h.borrow_mut();
            let cur = s.tree.get_attribute(id, "style").unwrap_or_default();
            let next = if cur.is_empty() { format!("{k}: {v}") } else { format!("{cur}; {k}: {v}") };
            s.tree.set_attribute(id, "style", &next);
            s.emit_patch(json!({ "op": "attr", "id": id, "name": "style", "value": next }));
        });
        Ok(Value::Undefined)
    }));
    obj_set(&st, "getPropertyValue", fn_val(|_, _, _| Ok(js_str(""))));
    obj_set(&st, "removeProperty", fn_val(|_, _, _| Ok(js_str(""))));
    obj_accessor(
        &st,
        "cssText",
        move |_, _, _| Ok(js_str(&HOST.with(|h| h.borrow().tree.get_attribute(id, "style")).unwrap_or_default())),
        move |_, _, args| {
            let v = args.first().map(val_to_string).unwrap_or_default();
            HOST.with(|h| {
                let mut s = h.borrow_mut();
                s.tree.set_attribute(id, "style", &v);
                s.emit_patch(json!({ "op": "attr", "id": id, "name": "style", "value": v }));
            });
            Ok(Value::Undefined)
        },
    );
    for (js_prop, css_prop) in [
        ("display", "display"),
        ("opacity", "opacity"),
        ("visibility", "visibility"),
        ("transform", "transform"),
        ("width", "width"),
        ("height", "height"),
        ("color", "color"),
        ("backgroundColor", "background-color"),
        ("background", "background"),
        ("position", "position"),
        ("top", "top"),
        ("left", "left"),
        ("right", "right"),
        ("bottom", "bottom"),
        ("zIndex", "z-index"),
        ("pointerEvents", "pointer-events"),
    ] {
        let cp = css_prop.to_string();
        let cp_g = css_prop.to_string();
        obj_accessor(
            &st,
            js_prop,
            move |_, _, _| {
                let val = HOST.with(|h| {
                    let s = h.borrow();
                    let raw = s.tree.get_attribute(id, "style").unwrap_or_default();
                    raw.split(';')
                        .filter_map(|p| p.split_once(':'))
                        .find(|(k, _)| k.trim().eq_ignore_ascii_case(&cp_g))
                        .map(|(_, v)| v.trim().to_string())
                        .unwrap_or_default()
                });
                Ok(js_str(&val))
            },
            move |_, _, args| {
                let v = args.first().map(val_to_string).unwrap_or_default();
                HOST.with(|h| {
                    let mut s = h.borrow_mut();
                    let cur = s.tree.get_attribute(id, "style").unwrap_or_default();
                    let mut parts: Vec<String> = cur
                        .split(';')
                        .filter_map(|p| p.split_once(':'))
                        .filter(|(k, _)| !k.trim().eq_ignore_ascii_case(&cp))
                        .map(|(k, val)| format!("{}: {}", k.trim(), val.trim()))
                        .collect();
                    if !v.is_empty() {
                        parts.push(format!("{cp}: {v}"));
                    }
                    let next = parts.join("; ");
                    s.tree.set_attribute(id, "style", &next);
                    s.emit_patch(json!({ "op": "attr", "id": id, "name": "style", "value": next }));
                });
                Ok(Value::Undefined)
            },
        );
    }
    st
}

fn make_class_list(id: NodeId) -> Value {
    let cl = Value::object();
    obj_set(&cl, "add", fn_val(move |_, _, args| {
        HOST.with(|h| {
            let mut s = h.borrow_mut();
            let mut cur: Vec<String> = s
                .tree
                .get_attribute(id, "class")
                .unwrap_or_default()
                .split_whitespace()
                .map(str::to_string)
                .collect();
            for a in args {
                let tok = val_to_string(a);
                if !tok.is_empty() && !cur.contains(&tok) {
                    cur.push(tok);
                }
            }
            let joined = cur.join(" ");
            s.tree.set_attribute(id, "class", &joined);
            s.emit_patch(json!({ "op": "attr", "id": id, "name": "class", "value": joined }));
        });
        Ok(Value::Undefined)
    }));
    obj_set(&cl, "remove", fn_val(move |_, _, args| {
        HOST.with(|h| {
            let mut s = h.borrow_mut();
            let rm: Vec<String> = args.iter().map(val_to_string).collect();
            let next: Vec<String> = s
                .tree
                .get_attribute(id, "class")
                .unwrap_or_default()
                .split_whitespace()
                .filter(|c| !rm.iter().any(|r| r == c))
                .map(str::to_string)
                .collect();
            let joined = next.join(" ");
            s.tree.set_attribute(id, "class", &joined);
            s.emit_patch(json!({ "op": "attr", "id": id, "name": "class", "value": joined }));
        });
        Ok(Value::Undefined)
    }));
    obj_set(&cl, "contains", fn_val(move |_, _, args| {
        let tok = args.first().map(val_to_string).unwrap_or_default();
        let has = HOST.with(|h| {
            h.borrow()
                .tree
                .get_attribute(id, "class")
                .unwrap_or_default()
                .split_whitespace()
                .any(|c| c == tok)
        });
        Ok(Value::Bool(has))
    }));
    obj_set(&cl, "toggle", fn_val(move |_, _, args| {
        let tok = args.first().map(val_to_string).unwrap_or_default();
        let added = HOST.with(|h| {
            let mut s = h.borrow_mut();
            let mut list: Vec<String> = s
                .tree
                .get_attribute(id, "class")
                .unwrap_or_default()
                .split_whitespace()
                .map(str::to_string)
                .collect();
            let added = if let Some(pos) = list.iter().position(|c| c == &tok) {
                list.remove(pos);
                false
            } else {
                list.push(tok);
                true
            };
            let joined = list.join(" ");
            s.tree.set_attribute(id, "class", &joined);
            s.emit_patch(json!({ "op": "attr", "id": id, "name": "class", "value": joined }));
            added
        });
        Ok(Value::Bool(added))
    }));
    cl
}

fn build_document() -> Value {
    let (root_id, html_id, head_id, body_id, title_str) = HOST.with(|h| {
        let st = h.borrow();
        (st.tree.root, st.html_id, st.head_id, st.body_id, st.title.clone())
    });
    let doc = wrap_node(root_id);
    obj_accessor(
        &doc,
        "documentElement",
        |_, _, _| Ok(wrap_node(HOST.with(|h| h.borrow().html_id))),
        |_, _, _| Ok(Value::Undefined),
    );
    obj_accessor(
        &doc,
        "head",
        |_, _, _| Ok(wrap_node(HOST.with(|h| h.borrow().head_id))),
        |_, _, _| Ok(Value::Undefined),
    );
    obj_accessor(
        &doc,
        "body",
        |_, _, _| Ok(wrap_node(HOST.with(|h| h.borrow().body_id))),
        |_, _, _| Ok(Value::Undefined),
    );
    obj_accessor(
        &doc,
        "title",
        |_, _, _| Ok(js_str(&HOST.with(|h| h.borrow().title.clone()))),
        |_, _, args| {
            let t = args.first().map(val_to_string).unwrap_or_default();
            HOST.with(|h| {
                let mut st = h.borrow_mut();
                st.title = t.clone();
                st.emit_patch(json!({ "op": "title", "value": t }));
            });
            Ok(Value::Undefined)
        },
    );
    obj_set(&doc, "readyState", js_str("complete"));
    obj_set(&doc, "visibilityState", js_str("visible"));
    obj_set(&doc, "hidden", Value::Bool(false));
    obj_set(&doc, "hasFocus", fn_val(|_, _, _| Ok(Value::Bool(true))));
    obj_set(&doc, "compatMode", js_str("CSS1Compat"));
    obj_set(&doc, "adoptNode", fn_val(|_, _, a| Ok(a.first().cloned().unwrap_or(Value::Undefined))));
    obj_set(&doc, "importNode", fn_val(|_, _, a| Ok(a.first().cloned().unwrap_or(Value::Undefined))));
    obj_set(&doc, "compatMode", js_str("CSS1Compat"));
    obj_set(&doc, "characterSet", js_str("UTF-8"));
    obj_set(&doc, "contentType", js_str("text/html"));
    obj_accessor(
        &doc,
        "cookie",
        |_, _, _| {
            let s = HOST.with(|h| {
                h.borrow()
                    .cookies
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            });
            Ok(js_str(&s))
        },
        |_, _, args| {
            let raw = args.first().map(val_to_string).unwrap_or_default();
            if let Some(pair) = raw.split(';').next()
                && let Some((k, v)) = pair.split_once('=')
            {
                let key = k.trim().to_string();
                let val = v.trim().to_string();
                if !key.is_empty() {
                    HOST.with(|h| {
                        h.borrow_mut().cookies.insert(key, val);
                    });
                }
            }
            Ok(Value::Undefined)
        },
    );
    obj_set(&doc, "referrer", js_str(""));
    obj_set(&doc, "currentScript", Value::Null);
    obj_set(&doc, "scripts", Value::array(vec![]));
    obj_set(&doc, "styleSheets", Value::array(vec![]));
    obj_set(&doc, "links", Value::array(vec![]));
    obj_set(&doc, "images", Value::array(vec![]));
    obj_set(&doc, "defaultView", runtime::global_this());
    let impl_obj = Value::object();
    obj_set(&impl_obj, "createHTMLDocument", fn_val(|_, _, _| Ok(Value::object())));
    obj_set(&doc, "implementation", impl_obj);
    obj_set(&doc, "createElement", fn_val(|_, _, args| {
        let tag = args.first().map(val_to_string).unwrap_or_else(|| "div".into());
        let id = HOST.with(|h| {
            let mut st = h.borrow_mut();
            let id = st.tree.create_element(&tag);
            st.emit_patch(json!({ "op": "create", "id": id, "tag": tag }));
            id
        });
        Ok(wrap_node(id))
    }));
    obj_set(&doc, "createElementNS", fn_val(|_, _, args| {
        let ns = args.first().map(val_to_string).unwrap_or_default();
        let tag = args.get(1).map(val_to_string).unwrap_or_else(|| "div".into());
        let id = HOST.with(|h| {
            let mut st = h.borrow_mut();
            let id = st.tree.create_element(&tag);
            st.emit_patch(json!({ "op": "create", "id": id, "tag": tag, "ns": ns }));
            id
        });
        Ok(wrap_node(id))
    }));
    obj_set(&doc, "createTextNode", fn_val(|_, _, args| {
        let text = args.first().map(val_to_string).unwrap_or_default();
        let id = HOST.with(|h| {
            let mut st = h.borrow_mut();
            let id = st.tree.create_text(&text);
            st.emit_patch(json!({ "op": "createText", "id": id, "text": text }));
            id
        });
        Ok(wrap_node(id))
    }));
    obj_set(&doc, "createComment", fn_val(|_, _, args| {
        let text = args.first().map(val_to_string).unwrap_or_default();
        let id = HOST.with(|h| {
            let mut st = h.borrow_mut();
            let id = st.tree.create_text("");
            st.emit_patch(json!({ "op": "createComment", "id": id, "text": text }));
            id
        });
        Ok(wrap_node(id))
    }));
    obj_set(&doc, "createDocumentFragment", fn_val(|_, _, _| {
        let id = HOST.with(|h| h.borrow_mut().tree.create_element("fragment"));
        Ok(wrap_node(id))
    }));
    obj_set(&doc, "createEvent", fn_val(|_, _, args| {
        let kind = args.first().map(val_to_string).unwrap_or_else(|| "Event".into());
        let ev = make_event(&kind, false, false);
        obj_set(&ev, "initEvent", fn_val(|this, _, args| {
            if let Some(t) = args.first() { obj_set(&this, "type", t.clone()); }
            if let Some(b) = args.get(1) { obj_set(&this, "bubbles", b.clone()); }
            if let Some(c) = args.get(2) { obj_set(&this, "cancelable", c.clone()); }
            Ok(Value::Undefined)
        }));
        Ok(ev)
    }));
    obj_set(&doc, "getElementById", fn_val(|_, _, args| {
        let target = args.first().map(val_to_string).unwrap_or_default();
        let sel = format!("#{target}");
        let hit = HOST.with(|h| {
            let st = h.borrow();
            st.tree.query_selector(st.tree.root, &sel)
        });
        Ok(hit.map(wrap_node).unwrap_or(Value::Null))
    }));
    obj_set(&doc, "querySelector", fn_val(|_, _, args| {
        let sel = args.first().map(val_to_string).unwrap_or_default();
        let hit = HOST.with(|h| {
            let st = h.borrow();
            st.tree.query_selector(st.tree.root, &sel)
        });
        Ok(hit.map(wrap_node).unwrap_or(Value::Null))
    }));
    obj_set(&doc, "querySelectorAll", fn_val(|_, _, args| {
        let sel = args.first().map(val_to_string).unwrap_or_default();
        let hits = HOST.with(|h| {
            let st = h.borrow();
            st.tree.query_selector_all(st.tree.root, &sel)
        });
        Ok(Value::array(hits.into_iter().map(wrap_node).collect()))
    }));
    doc
}

fn format_console_arg(v: &Value) -> String {
    match v {
        Value::Object(_) => {
            let msg = obj_get(v, "message");
            let stack = obj_get(v, "stack");
            let name = obj_get(v, "name");
            if !matches!(msg, Value::Undefined) || !matches!(stack, Value::Undefined) {
                format!(
                    "{}: {}\n{}",
                    val_to_string(&name),
                    val_to_string(&msg),
                    val_to_string(&stack)
                )
            } else {
                let json_obj = obj_get(&runtime::global_this(), "JSON");
                let stringify = obj_get(&json_obj, "stringify");
                if stringify.is_callable()
                    && let Ok(s) = stringify.call(std::slice::from_ref(v))
                {
                    return val_to_string(&s);
                }
                val_to_string(v)
            }
        }
        other => val_to_string(other),
    }
}

fn build_console() -> Value {
    let c = Value::object();
    for level in ["log", "info", "warn", "error", "debug", "dir", "trace", "assert"] {
        let lvl = level.to_string();
        obj_set(&c, level, fn_val(move |_, _, args| {
            let joined = args.iter().map(format_console_arg).collect::<Vec<_>>().join(" ");
            HOST.with(|h| {
                let st = h.borrow();
                if st.trace || lvl == "error" || lvl == "warn" || lvl == "log" {
                    eprintln!("[console.{lvl}] {joined}");
                }
            });
            Ok(Value::Undefined)
        }));
    }
    for noop in ["group", "groupCollapsed", "groupEnd", "time", "timeEnd", "clear", "count", "table"] {
        obj_set(&c, noop, fn_val(|_, _, _| Ok(Value::Undefined)));
    }
    c
}

fn build_performance() -> Value {
    let p = Value::object();
    let origin = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    obj_set(&p, "timeOrigin", Value::Number(origin));
    obj_set(&p, "now", fn_val(|_, _, _| {
        Ok(Value::Number(HOST.with(|h| h.borrow().now_ms())))
    }));
    obj_set(&p, "mark", fn_val(|_, _, args| {
        let name = args.first().map(val_to_string).unwrap_or_default();
        let now = HOST.with(|h| {
            let mut st = h.borrow_mut();
            let t = st.now_ms();
            st.perf_marks.push((name.clone(), t));
            t
        });
        let e = Value::object();
        obj_set(&e, "name", js_str(&name));
        obj_set(&e, "entryType", js_str("mark"));
        obj_set(&e, "startTime", Value::Number(now));
        obj_set(&e, "duration", Value::Number(0.0));
        Ok(e)
    }));
    obj_set(&p, "measure", fn_val(|_, _, args| {
        let name = args.first().map(val_to_string).unwrap_or_default();
        let e = Value::object();
        obj_set(&e, "name", js_str(&name));
        obj_set(&e, "entryType", js_str("measure"));
        obj_set(&e, "startTime", Value::Number(0.0));
        obj_set(&e, "duration", Value::Number(0.0));
        Ok(e)
    }));
    obj_set(&p, "getEntries", fn_val(|_, _, _| Ok(Value::array(vec![]))));
    obj_set(&p, "getEntriesByType", fn_val(|_, _, _| Ok(Value::array(vec![]))));
    obj_set(&p, "getEntriesByName", fn_val(|_, _, _| Ok(Value::array(vec![]))));
    obj_set(&p, "clearMarks", fn_val(|_, _, _| Ok(Value::Undefined)));
    obj_set(&p, "clearMeasures", fn_val(|_, _, _| Ok(Value::Undefined)));
    let timing = Value::object();
    for k in ["navigationStart", "fetchStart", "domContentLoadedEventStart", "loadEventEnd", "responseEnd"] {
        obj_set(&timing, k, Value::Number(origin));
    }
    obj_set(&p, "timing", timing);
    p
}

fn build_intl() -> Value {
    let intl = Value::object();
    let dtf = ctor_val(|_, _, _| {
        let inst = Value::object();
        obj_set(&inst, "resolvedOptions", fn_val(|_, _, _| {
            let o = Value::object();
            obj_set(&o, "locale", js_str("en-US"));
            obj_set(&o, "timeZone", js_str("UTC"));
            obj_set(&o, "calendar", js_str("gregory"));
            obj_set(&o, "numberingSystem", js_str("latn"));
            Ok(o)
        }));
        obj_set(&inst, "format", fn_val(|_, _, args| {
            Ok(args.first().map(|v| js_str(&val_to_string(v))).unwrap_or_else(|| js_str("")))
        }));
        obj_set(&inst, "formatToParts", fn_val(|_, _, _| Ok(Value::array(vec![]))));
        Ok(inst)
    });
    obj_set(&intl, "DateTimeFormat", dtf);
    let nf = ctor_val(|_, _, _| {
        let inst = Value::object();
        obj_set(&inst, "format", fn_val(|_, _, args| {
            Ok(args.first().map(|v| js_str(&val_to_string(v))).unwrap_or_else(|| js_str("0")))
        }));
        obj_set(&inst, "resolvedOptions", fn_val(|_, _, _| {
            let o = Value::object();
            obj_set(&o, "locale", js_str("en-US"));
            Ok(o)
        }));
        Ok(inst)
    });
    obj_set(&intl, "NumberFormat", nf);
    obj_set(&intl, "Collator", ctor_val(|_, _, _| {
        let inst = Value::object();
        obj_set(&inst, "compare", fn_val(|_, _, args| {
            let a = args.first().map(val_to_string).unwrap_or_default();
            let b = args.get(1).map(val_to_string).unwrap_or_default();
            Ok(Value::Number(match a.cmp(&b) {
                std::cmp::Ordering::Less => -1.0,
                std::cmp::Ordering::Equal => 0.0,
                std::cmp::Ordering::Greater => 1.0,
            }))
        }));
        Ok(inst)
    }));
    obj_set(&intl, "PluralRules", ctor_val(|_, _, _| {
        let inst = Value::object();
        obj_set(&inst, "select", fn_val(|_, _, args| {
            let n = args.first().map(val_to_f64).unwrap_or(0.0);
            Ok(js_str(if (n - 1.0).abs() < f64::EPSILON { "one" } else { "other" }))
        }));
        Ok(inst)
    }));
    obj_set(&intl, "RelativeTimeFormat", ctor_val(|_, _, _| {
        let inst = Value::object();
        obj_set(&inst, "format", fn_val(|_, _, args| {
            let n = args.first().map(val_to_string).unwrap_or_default();
            let u = args.get(1).map(val_to_string).unwrap_or_default();
            Ok(js_str(&format!("{n} {u}")))
        }));
        Ok(inst)
    }));
    intl
}

fn build_storage(is_local: bool) -> Value {
    let s = Value::object();
    obj_set(&s, "getItem", fn_val(move |_, _, args| {
        let k = args.first().map(val_to_string).unwrap_or_default();
        let v = HOST.with(|h| {
            let st = h.borrow();
            let m = if is_local { &st.local_storage } else { &st.session_storage };
            m.get(&k).cloned()
        });
        Ok(v.map(|x| js_str(&x)).unwrap_or(Value::Null))
    }));
    obj_set(&s, "setItem", fn_val(move |_, _, args| {
        let k = args.first().map(val_to_string).unwrap_or_default();
        let v = args.get(1).map(val_to_string).unwrap_or_default();
        HOST.with(|h| {
            let mut st = h.borrow_mut();
            let m = if is_local { &mut st.local_storage } else { &mut st.session_storage };
            m.insert(k, v);
        });
        Ok(Value::Undefined)
    }));
    obj_set(&s, "removeItem", fn_val(move |_, _, args| {
        let k = args.first().map(val_to_string).unwrap_or_default();
        HOST.with(|h| {
            let mut st = h.borrow_mut();
            let m = if is_local { &mut st.local_storage } else { &mut st.session_storage };
            m.remove(&k);
        });
        Ok(Value::Undefined)
    }));
    obj_set(&s, "clear", fn_val(move |_, _, _| {
        HOST.with(|h| {
            let mut st = h.borrow_mut();
            if is_local { st.local_storage.clear(); } else { st.session_storage.clear(); }
        });
        Ok(Value::Undefined)
    }));
    obj_set(&s, "key", fn_val(move |_, _, args| {
        let i = args.first().map(val_to_f64).unwrap_or(0.0) as usize;
        let k = HOST.with(|h| {
            let st = h.borrow();
            let m = if is_local { &st.local_storage } else { &st.session_storage };
            m.keys().nth(i).cloned()
        });
        Ok(k.map(|x| js_str(&x)).unwrap_or(Value::Null))
    }));
    s
}

/// Install all native Ferrous Web APIs directly onto `crate::runtime::global_this()`.
pub fn install_web_globals(base_origin: &str) {
    let g = runtime::global_this();
    runtime::set_global("globalThis", g.clone());
    runtime::set_global("window", g.clone());
    runtime::set_global("self", g.clone());
    runtime::set_global("parent", g.clone());
    runtime::set_global("top", g.clone());
    runtime::set_global("frames", g.clone());
    runtime::set_global("name", js_str(""));
    runtime::set_global("origin", js_str(base_origin));
    runtime::set_global("devicePixelRatio", Value::Number(1.0));
    runtime::set_global("innerWidth", Value::Number(1100.0));
    runtime::set_global("innerHeight", Value::Number(760.0));
    runtime::set_global("outerWidth", Value::Number(1100.0));
    runtime::set_global("outerHeight", Value::Number(760.0));

    runtime::set_global("console", build_console());
    runtime::set_global("performance", build_performance());
    runtime::set_global("Intl", build_intl());
    runtime::set_global("document", build_document());
    runtime::set_global("localStorage", build_storage(true));
    runtime::set_global("sessionStorage", build_storage(false));

    // location
    let loc = Value::object();
    let parsed = url::Url::parse(base_origin).ok();
    obj_set(&loc, "href", js_str(base_origin));
    obj_set(&loc, "origin", js_str(base_origin));
    obj_set(&loc, "protocol", js_str(parsed.as_ref().map(|u| format!("{}:", u.scheme())).as_deref().unwrap_or("https:")));
    obj_set(&loc, "host", js_str(parsed.as_ref().and_then(|u| u.host_str()).unwrap_or("ferrous.local")));
    obj_set(&loc, "hostname", js_str(parsed.as_ref().and_then(|u| u.host_str()).unwrap_or("ferrous.local")));
    obj_set(&loc, "pathname", js_str("/"));
    obj_set(&loc, "search", js_str(""));
    obj_set(&loc, "hash", js_str(""));
    obj_set(&loc, "assign", fn_val(|_, _, _| Ok(Value::Undefined)));
    obj_set(&loc, "replace", fn_val(|_, _, _| Ok(Value::Undefined)));
    obj_set(&loc, "reload", fn_val(|_, _, _| Ok(Value::Undefined)));
    runtime::set_global("location", loc);

    // history
    let hist = Value::object();
    obj_set(&hist, "length", Value::Number(1.0));
    obj_set(&hist, "state", Value::Null);
    for m in ["pushState", "replaceState", "back", "forward", "go"] {
        obj_set(&hist, m, fn_val(|_, _, _| Ok(Value::Undefined)));
    }
    runtime::set_global("history", hist);

    // screen
    let scr = Value::object();
    for (k, v) in [("width", 1920.0), ("height", 1080.0), ("availWidth", 1920.0), ("availHeight", 1040.0), ("colorDepth", 24.0), ("pixelDepth", 24.0)] {
        obj_set(&scr, k, Value::Number(v));
    }
    runtime::set_global("screen", scr);

    // navigator
    let nav = Value::object();
    obj_set(&nav, "userAgent", js_str("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"));
    obj_set(&nav, "appVersion", js_str("5.0 (Windows NT 10.0; Win64; x64)"));
    obj_set(&nav, "platform", js_str("Win32"));
    obj_set(&nav, "language", js_str("en-US"));
    obj_set(&nav, "languages", Value::array(vec![js_str("en-US"), js_str("en")]));
    obj_set(&nav, "onLine", Value::Bool(true));
    obj_set(&nav, "cookieEnabled", Value::Bool(true));
    obj_set(&nav, "hardwareConcurrency", Value::Number(8.0));
    obj_set(&nav, "sendBeacon", fn_val(|_, _, _| Ok(Value::Bool(true))));
    let conn = Value::object();
    obj_set(&conn, "effectiveType", js_str("4g"));
    obj_set(&conn, "downlink", Value::Number(10.0));
    obj_set(&conn, "rtt", Value::Number(50.0));
    obj_set(&conn, "saveData", Value::Bool(false));
    obj_set(&conn, "addEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
    obj_set(&nav, "connection", conn);
    runtime::set_global("navigator", nav);

    // timers + rAF + queueMicrotask
    runtime::set_global("setTimeout", fn_val(|_, _, args| {
        let cb = args.first().cloned().unwrap_or(Value::Undefined);
        let ms = args.get(1).map(val_to_f64).unwrap_or(0.0).max(0.0);
        let extra = args.get(2..).unwrap_or_default().to_vec();
        let id = NEXT_TIMER_ID.fetch_add(1, Ordering::Relaxed);
        if cb.is_callable() {
            HOST.with(|h| {
                h.borrow_mut().timers.push(TimerEntry {
                    id,
                    due: Instant::now() + Duration::from_millis(ms as u64),
                    interval: None,
                    callback: cb,
                    args: extra,
                });
            });
        }
        Ok(Value::Number(id as f64))
    }));
    runtime::set_global("setInterval", fn_val(|_, _, args| {
        let cb = args.first().cloned().unwrap_or(Value::Undefined);
        let ms = args.get(1).map(val_to_f64).unwrap_or(16.0).max(4.0);
        let extra = args.get(2..).unwrap_or_default().to_vec();
        let id = NEXT_TIMER_ID.fetch_add(1, Ordering::Relaxed);
        if cb.is_callable() {
            let iv = Duration::from_millis(ms as u64);
            HOST.with(|h| {
                h.borrow_mut().timers.push(TimerEntry {
                    id,
                    due: Instant::now() + iv,
                    interval: Some(iv),
                    callback: cb,
                    args: extra,
                });
            });
        }
        Ok(Value::Number(id as f64))
    }));
    let clear_timer = fn_val(|_, _, args| {
        let id = args.first().map(val_to_f64).unwrap_or(0.0) as u64;
        HOST.with(|h| h.borrow_mut().timers.retain(|t| t.id != id));
        Ok(Value::Undefined)
    });
    runtime::set_global("clearTimeout", clear_timer.clone());
    runtime::set_global("clearInterval", clear_timer);
    runtime::set_global("requestAnimationFrame", fn_val(|_, _, args| {
        let cb = args.first().cloned().unwrap_or(Value::Undefined);
        let id = NEXT_TIMER_ID.fetch_add(1, Ordering::Relaxed);
        if cb.is_callable() {
            let now = HOST.with(|h| h.borrow().now_ms());
            HOST.with(|h| {
                h.borrow_mut().timers.push(TimerEntry {
                    id,
                    due: Instant::now() + Duration::from_millis(16),
                    interval: None,
                    callback: cb,
                    args: vec![Value::Number(now + 16.0)],
                });
            });
        }
        Ok(Value::Number(id as f64))
    }));
    runtime::set_global("cancelAnimationFrame", fn_val(|_, _, args| {
        let id = args.first().map(val_to_f64).unwrap_or(0.0) as u64;
        HOST.with(|h| h.borrow_mut().timers.retain(|t| t.id != id));
        Ok(Value::Undefined)
    }));
    runtime::set_global("queueMicrotask", fn_val(|_, _, args| {
        if let Some(cb) = args.first()
            && cb.is_callable()
        {
            let cb = cb.clone();
            let _ = runtime::promise::spawn(async move {
                let _ = cb.call(&[]);
                Ok(Value::Undefined)
            });
        }
        Ok(Value::Undefined)
    }));

    // window event listeners
    runtime::set_global("addEventListener", fn_val(|_, _, args| {
        let ev = args.first().map(val_to_string).unwrap_or_default();
        if let Some(cb) = args.get(1)
            && cb.is_callable()
        {
            HOST.with(|h| h.borrow_mut().window_listeners.entry(ev).or_default().push(cb.clone()));
        }
        Ok(Value::Undefined)
    }));
    runtime::set_global("removeEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
    runtime::set_global("dispatchEvent", fn_val(|_, _, args| {
        let ev = args.first().cloned().unwrap_or_else(|| make_event("event", false, false));
        let ev_type = val_to_string(&obj_get(&ev, "type"));
        dispatch_window_event(&ev_type, ev);
        Ok(Value::Bool(true))
    }));

    // atob / btoa
    runtime::set_global("btoa", fn_val(|_, _, args| {
        let s = args.first().map(val_to_string).unwrap_or_default();
        Ok(js_str(&base64::engine::general_purpose::STANDARD.encode(s.as_bytes())))
    }));
    runtime::set_global("atob", fn_val(|_, _, args| {
        let s = args.first().map(val_to_string).unwrap_or_default();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(s.trim())
            .unwrap_or_default();
        Ok(js_str(&String::from_utf8_lossy(&bytes)))
    }));

    // matchMedia / getComputedStyle
    runtime::set_global("matchMedia", fn_val(|_, _, args| {
        let q = args.first().map(val_to_string).unwrap_or_default();
        let m = Value::object();
        obj_set(&m, "media", js_str(&q));
        obj_set(&m, "matches", Value::Bool(false));
        obj_set(&m, "addEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&m, "removeEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&m, "addListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&m, "removeListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        Ok(m)
    }));
    runtime::set_global("getComputedStyle", fn_val(|_, _, _| Ok(make_style_object(0))));

    // URL
    runtime::set_global("URL", ctor_val(|_, _, args| {
        let raw = args.first().map(val_to_string).unwrap_or_default();
        let base = args.get(1).map(val_to_string);
        let parsed = if let Some(b) = base {
            url::Url::parse(&b).and_then(|u| u.join(&raw))
        } else {
            url::Url::parse(&raw)
        }
        .map_err(|e| runtime::JsError::Thrown(Value::error("TypeError", e.to_string())))?;
        let o = Value::object();
        obj_set(&o, "href", js_str(parsed.as_str()));
        obj_set(&o, "origin", js_str(&parsed.origin().ascii_serialization()));
        obj_set(&o, "protocol", js_str(&format!("{}:", parsed.scheme())));
        obj_set(&o, "host", js_str(parsed.host_str().unwrap_or("")));
        obj_set(&o, "hostname", js_str(parsed.host_str().unwrap_or("")));
        obj_set(&o, "pathname", js_str(parsed.path()));
        let init_search = parsed.query().map(|q| format!("?{q}")).unwrap_or_default();
        obj_set(&o, "search", js_str(&init_search));
        obj_set(&o, "hash", js_str(&parsed.fragment().map(|f| format!("#{f}")).unwrap_or_default()));
        // Live URLSearchParams backed by the shared parsed Url so searchParams.set() updates search & href.
        let url_cell = Rc::new(RefCell::new(parsed));
        let sp = Value::object();
        let u_get = url_cell.clone();
        obj_set(&sp, "get", fn_val(move |_, _, a| {
            let k = a.first().map(val_to_string).unwrap_or_default();
            let v = u_get.borrow().query_pairs().find(|(pk, _)| pk.as_ref() == k).map(|(_, pv)| pv.into_owned());
            Ok(v.map(|s| js_str(&s)).unwrap_or(Value::Null))
        }));
        let u_has = url_cell.clone();
        obj_set(&sp, "has", fn_val(move |_, _, a| {
            let k = a.first().map(val_to_string).unwrap_or_default();
            Ok(Value::Bool(u_has.borrow().query_pairs().any(|(pk, _)| pk == k)))
        }));
        let u_set = url_cell.clone();
        let o_set = o.clone();
        obj_set(&sp, "set", fn_val(move |_, _, a| {
            let k = a.first().map(val_to_string).unwrap_or_default();
            let v = a.get(1).map(val_to_string).unwrap_or_default();
            let mut u = u_set.borrow_mut();
            let mut pairs: Vec<(String, String)> = u.query_pairs().filter(|(pk, _)| pk.as_ref() != k).map(|(pk, pv)| (pk.into_owned(), pv.into_owned())).collect();
            pairs.push((k, v));
            {
                let mut qp = u.query_pairs_mut();
                qp.clear();
                for (pk, pv) in pairs {
                    qp.append_pair(&pk, &pv);
                }
            }
            obj_set(&o_set, "search", js_str(&u.query().map(|q| format!("?{q}")).unwrap_or_default()));
            obj_set(&o_set, "href", js_str(u.as_str()));
            Ok(Value::Undefined)
        }));
        let u_del = url_cell.clone();
        let o_del = o.clone();
        obj_set(&sp, "delete", fn_val(move |_, _, a| {
            let k = a.first().map(val_to_string).unwrap_or_default();
            let mut u = u_del.borrow_mut();
            let pairs: Vec<(String, String)> = u.query_pairs().filter(|(pk, _)| pk.as_ref() != k).map(|(pk, pv)| (pk.into_owned(), pv.into_owned())).collect();
            if pairs.is_empty() {
                u.set_query(None);
            } else {
                let mut qp = u.query_pairs_mut();
                qp.clear();
                for (pk, pv) in pairs {
                    qp.append_pair(&pk, &pv);
                }
            }
            obj_set(&o_del, "search", js_str(&u.query().map(|q| format!("?{q}")).unwrap_or_default()));
            obj_set(&o_del, "href", js_str(u.as_str()));
            Ok(Value::Undefined)
        }));
        let u_app = url_cell.clone();
        let o_app = o.clone();
        obj_set(&sp, "append", fn_val(move |_, _, a| {
            let k = a.first().map(val_to_string).unwrap_or_default();
            let v = a.get(1).map(val_to_string).unwrap_or_default();
            let mut u = u_app.borrow_mut();
            u.query_pairs_mut().append_pair(&k, &v);
            obj_set(&o_app, "search", js_str(&u.query().map(|q| format!("?{q}")).unwrap_or_default()));
            obj_set(&o_app, "href", js_str(u.as_str()));
            Ok(Value::Undefined)
        }));
        let u_str = url_cell.clone();
        obj_set(&sp, "toString", fn_val(move |_, _, _| {
            Ok(js_str(u_str.borrow().query().unwrap_or("")))
        }));
        obj_set(&o, "searchParams", sp);
        obj_set(&o, "toString", fn_val(|this, _, _| Ok(obj_get(&this, "href"))));
        Ok(o)
    }));

    // TextEncoder / TextDecoder
    runtime::set_global("TextEncoder", ctor_val(|_, _, _| {
        let o = Value::object();
        obj_set(&o, "encoding", js_str("utf-8"));
        obj_set(&o, "encode", fn_val(|_, _, args| {
            let s = args.first().map(val_to_string).unwrap_or_default();
            let vals = s.as_bytes().iter().map(|&b| Value::Number(f64::from(b))).collect();
            Ok(Value::array(vals))
        }));
        Ok(o)
    }));
    runtime::set_global("TextDecoder", ctor_val(|_, _, _| {
        let o = Value::object();
        obj_set(&o, "encoding", js_str("utf-8"));
        obj_set(&o, "decode", fn_val(|_, _, _| Ok(js_str(""))));
        Ok(o)
    }));

    // Events & Observers
    for ev_name in ["Event", "CustomEvent", "MouseEvent", "KeyboardEvent", "InputEvent", "ErrorEvent", "MessageEvent"] {
        let name = ev_name.to_string();
        runtime::set_global(ev_name, ctor_val(move |_, _, args| {
            let t = args.first().map(val_to_string).unwrap_or_else(|| name.clone());
            Ok(make_event(&t, false, false))
        }));
    }
    for obs in ["MutationObserver", "ResizeObserver", "IntersectionObserver"] {
        runtime::set_global(obs, ctor_val(|_, _, _| {
            let o = Value::object();
            for m in ["observe", "unobserve", "disconnect"] {
                obj_set(&o, m, fn_val(|_, _, _| Ok(Value::Undefined)));
            }
            obj_set(&o, "takeRecords", fn_val(|_, _, _| Ok(Value::array(vec![]))));
            Ok(o)
        }));
    }

    // AbortController / MessageChannel / BroadcastChannel
    runtime::set_global("AbortController", ctor_val(|_, _, _| {
        let sig = Value::object();
        obj_set(&sig, "aborted", Value::Bool(false));
        obj_set(&sig, "addEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&sig, "removeEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        let c = Value::object();
        obj_set(&c, "signal", sig.clone());
        obj_set(&c, "abort", fn_val(move |_, _, _| {
            obj_set(&sig, "aborted", Value::Bool(true));
            Ok(Value::Undefined)
        }));
        Ok(c)
    }));
    runtime::set_global("MessageChannel", ctor_val(|_, _, _| {
        let p1 = Value::object();
        let p2 = Value::object();
        let p1_listeners = Rc::new(RefCell::new(Vec::<Value>::new()));
        let p2_listeners = Rc::new(RefCell::new(Vec::<Value>::new()));
        let wire_port = |src: &Value, dst: Value, dst_listeners: Rc<RefCell<Vec<Value>>>, src_listeners: Rc<RefCell<Vec<Value>>>| {
            obj_set(src, "onmessage", Value::Null);
            obj_set(src, "start", fn_val(|_, _, _| Ok(Value::Undefined)));
            obj_set(src, "close", fn_val(|_, _, _| Ok(Value::Undefined)));
            let sl = src_listeners.clone();
            obj_set(src, "addEventListener", fn_val(move |_, _, args| {
                let t = args.first().map(val_to_string).unwrap_or_default();
                if t == "message"
                    && let Some(cb) = args.get(1)
                    && cb.is_callable()
                {
                    sl.borrow_mut().push(cb.clone());
                }
                Ok(Value::Undefined)
            }));
            obj_set(src, "removeEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
            let dst_c = dst.clone();
            let dl_c = dst_listeners.clone();
            obj_set(src, "postMessage", fn_val(move |_, _, args| {
                let data = args.first().cloned().unwrap_or(Value::Undefined);
                let dst_t = dst_c.clone();
                let dl_t = dl_c.clone();
                let cb = fn_val(move |_, _, _| {
                    let ev = make_event("message", false, false);
                    obj_set(&ev, "data", data.clone());
                    obj_set(&ev, "target", dst_t.clone());
                    let onm = obj_get(&dst_t, "onmessage");
                    if onm.is_callable() {
                        if let Err(e) = onm.call_with_receiver(dst_t.clone(), std::slice::from_ref(&ev)) {
                            let j = obj_get(&runtime::global_this(), "JSON");
                            let st = obj_get(&j, "stringify").call_with_receiver(j, std::slice::from_ref(&data)).ok().map(|v| val_to_string(&v)).unwrap_or_default();
                            eprintln!("[MC-ERR] onmessage: {e} data={}", st.chars().take(200).collect::<String>());
                        }
                    }
                    let cbs: Vec<Value> = dl_t.borrow().clone();
                    for l in cbs {
                        if let Err(e) = l.call_with_receiver(dst_t.clone(), std::slice::from_ref(&ev)) {
                            eprintln!("[MC-ERR] listener: {e}");
                        }
                    }
                    Ok(Value::Undefined)
                });
                let id = NEXT_TIMER_ID.fetch_add(1, Ordering::Relaxed);
                HOST.with(|h| {
                    h.borrow_mut().timers.push(TimerEntry {
                        id,
                        due: Instant::now(),
                        interval: None,
                        callback: cb,
                        args: vec![],
                    });
                });
                Ok(Value::Undefined)
            }));
        };
        wire_port(&p1, p2.clone(), p2_listeners.clone(), p1_listeners.clone());
        wire_port(&p2, p1.clone(), p1_listeners, p2_listeners);
        let mc = Value::object();
        obj_set(&mc, "port1", p1);
        obj_set(&mc, "port2", p2);
        Ok(mc)
    }));

    // DOM constructors / constants required by Meta/WhatsApp bootstrapper
    let node_ctor = ctor_val(|_, _, _| Ok(Value::object()));
    obj_set(&node_ctor, "ELEMENT_NODE", Value::Number(1.0));
    obj_set(&node_ctor, "ATTRIBUTE_NODE", Value::Number(2.0));
    obj_set(&node_ctor, "TEXT_NODE", Value::Number(3.0));
    obj_set(&node_ctor, "COMMENT_NODE", Value::Number(8.0));
    obj_set(&node_ctor, "DOCUMENT_NODE", Value::Number(9.0));
    obj_set(&node_ctor, "DOCUMENT_FRAGMENT_NODE", Value::Number(11.0));
    runtime::set_global("Node", node_ctor);
    for ctor_name in [
        "DOMStringMap", "EventTarget", "Element", "HTMLElement", "HTMLScriptElement", "HTMLLinkElement",
        "HTMLStyleElement", "HTMLDivElement", "HTMLSpanElement", "HTMLInputElement", "HTMLTextAreaElement",
        "HTMLSelectElement", "HTMLOptionElement", "HTMLFormElement", "HTMLButtonElement", "HTMLLabelElement",
        "HTMLImageElement", "HTMLCanvasElement", "HTMLAnchorElement", "HTMLIFrameElement", "HTMLMetaElement",
        "HTMLHeadElement", "HTMLBodyElement", "HTMLHtmlElement", "HTMLHeadingElement", "HTMLParagraphElement",
        "HTMLUListElement", "HTMLOListElement", "HTMLLIElement", "HTMLTableElement", "HTMLMediaElement",
        "HTMLVideoElement", "HTMLAudioElement", "HTMLSourceElement", "HTMLTemplateElement", "HTMLDialogElement",
        "HTMLProgressElement", "HTMLPreElement", "HTMLBRElement", "HTMLHRElement", "HTMLUnknownElement",
        "Document", "HTMLDocument", "XMLDocument", "DocumentFragment", "ShadowRoot", "CharacterData",
        "Text", "Comment", "Attr", "Range", "Selection", "NodeList", "HTMLCollection", "NamedNodeMap",
        "DOMTokenList", "CSSStyleDeclaration", "CSSStyleSheet", "StyleSheet", "Window",
        "SVGElement", "SVGSVGElement", "SVGGElement", "SVGPathElement", "SVGImageElement",
        "DOMParser", "XMLSerializer", "FormData", "Blob", "File", "FileReader", "DOMException",
        "Headers", "Request", "Response", "BroadcastChannel", "DOMRect", "DOMRectReadOnly", "DOMMatrix",
        "UIEvent", "FocusEvent", "PointerEvent", "TouchEvent", "CompositionEvent", "WheelEvent",
        "AnimationEvent", "TransitionEvent", "DragEvent", "ClipboardEvent", "SubmitEvent",
        "HashChangeEvent", "PopStateEvent", "PageTransitionEvent", "BeforeUnloadEvent",
        "StorageEvent", "PromiseRejectionEvent", "ProgressEvent", "CloseEvent",
        "PerformanceObserver", "PerformanceEntry", "PerformanceMark", "PerformanceMeasure",
        "History", "Location", "Navigator", "Screen", "Storage", "MediaQueryList", "AbortSignal",
        "XMLHttpRequest", "IDBDatabase", "IDBTransaction", "IDBObjectStore", "IDBRequest",
        "IDBOpenDBRequest", "IDBIndex", "IDBCursor", "IDBKeyRange", "WebAssembly", "CSS",
        "Option", "ReadableStream", "WritableStream", "TransformStream",
        "CompressionStream", "DecompressionStream", "Notification", "AudioContext",
    ] {
        let c = ctor_val(|_, _, _| Ok(Value::object()));
        obj_set(&c, "prototype", Value::object());
        if ctor_name == "CSS" {
            obj_set(&c, "supports", fn_val(|_, _, _| Ok(Value::Bool(true))));
            obj_set(&c, "escape", fn_val(|_, _, a| Ok(a.first().cloned().unwrap_or_else(|| js_str("")))));
        }
        runtime::set_global(ctor_name, c);
    }
    let audio_ctor = ctor_val(|_, _, _| {
        let o = Value::object();
        obj_set(&o, "canPlayType", fn_val(|_, _, _| Ok(js_str(""))));
        obj_set(&o, "play", fn_val(|_, _, _| Ok(runtime::promise::resolved(Value::Undefined))));
        obj_set(&o, "pause", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&o, "load", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&o, "setAttribute", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&o, "addEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&o, "removeEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        Ok(o)
    });
    let audio_proto = Value::object();
    obj_set(&audio_proto, "canPlayType", fn_val(|_, _, _| Ok(js_str(""))));
    obj_set(&audio_ctor, "prototype", audio_proto);
    runtime::set_global("Audio", audio_ctor);
    let img_ctor = ctor_val(|_, _, _| {
        let o = Value::object();
        obj_set(&o, "setAttribute", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&o, "addEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&o, "removeEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&o, "decode", fn_val(|_, _, _| Ok(runtime::promise::resolved(Value::Undefined))));
        Ok(o)
    });
    obj_set(&img_ctor, "prototype", Value::object());
    runtime::set_global("Image", img_ctor);
    runtime::set_global("URLSearchParams", ctor_val(|_, _, args| {
        let init = args.first().map(val_to_string).unwrap_or_default();
        let map = Rc::new(RefCell::new(BTreeMap::<String, String>::new()));
        for part in init.trim_start_matches('?').split('&') {
            if let Some((k, v)) = part.split_once('=') {
                map.borrow_mut().insert(k.to_string(), v.to_string());
            }
        }
        let o = Value::object();
        let m1 = map.clone();
        obj_set(&o, "get", fn_val(move |_, _, a| {
            let k = a.first().map(val_to_string).unwrap_or_default();
            Ok(m1.borrow().get(&k).map(|v| js_str(v)).unwrap_or(Value::Null))
        }));
        let m2 = map.clone();
        obj_set(&o, "has", fn_val(move |_, _, a| {
            let k = a.first().map(val_to_string).unwrap_or_default();
            Ok(Value::Bool(m2.borrow().contains_key(&k)))
        }));
        let m3 = map.clone();
        obj_set(&o, "set", fn_val(move |_, _, a| {
            let k = a.first().map(val_to_string).unwrap_or_default();
            let v = a.get(1).map(val_to_string).unwrap_or_default();
            m3.borrow_mut().insert(k, v);
            Ok(Value::Undefined)
        }));
        let m4 = map.clone();
        obj_set(&o, "toString", fn_val(move |_, _, _| {
            let s = m4.borrow().iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");
            Ok(js_str(&s))
        }));
        Ok(o)
    }));
    runtime::set_global("requestIdleCallback", fn_val(|_, _, args| {
        let cb = args.first().cloned().unwrap_or(Value::Undefined);
        let id = NEXT_TIMER_ID.fetch_add(1, Ordering::Relaxed);
        if cb.is_callable() {
            let deadline = Value::object();
            obj_set(&deadline, "didTimeout", Value::Bool(false));
            obj_set(&deadline, "timeRemaining", fn_val(|_, _, _| Ok(Value::Number(50.0))));
            HOST.with(|h| {
                h.borrow_mut().timers.push(TimerEntry {
                    id,
                    due: Instant::now() + Duration::from_millis(1),
                    interval: None,
                    callback: cb,
                    args: vec![deadline],
                });
            });
        }
        Ok(Value::Number(id as f64))
    }));
    runtime::set_global("cancelIdleCallback", fn_val(|_, _, args| {
        let id = args.first().map(val_to_f64).unwrap_or(0.0) as u64;
        HOST.with(|h| h.borrow_mut().timers.retain(|t| t.id != id));
        Ok(Value::Undefined)
    }));
    runtime::set_global("scrollTo", fn_val(|_, _, _| Ok(Value::Undefined)));
    runtime::set_global("scrollBy", fn_val(|_, _, _| Ok(Value::Undefined)));
    runtime::set_global("open", fn_val(|_, _, args| {
        if let Some(u) = args.first().map(val_to_string) {
            let resolved = resolve_script_url(&u);
            if resolved.starts_with("http://") || resolved.starts_with("https://") {
                open_external_url(&resolved);
            }
        }
        Ok(Value::Null)
    }));
    runtime::set_global("WebSocket", ctor_val(|_, _, args| {
        let url = args.first().map(val_to_string).unwrap_or_default();
        HOST.with(|h| h.borrow().trace_msg("websocket", &format!("new WebSocket({url})")));
        let ws = Value::object();
        obj_set(&ws, "url", js_str(&url));
        obj_set(&ws, "readyState", Value::Number(0.0));
        obj_set(&ws, "send", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&ws, "close", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&ws, "addEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&ws, "removeEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        Ok(ws)
    }));
    runtime::set_global("Worker", ctor_val(|_, _, args| {
        let url = args.first().map(val_to_string).unwrap_or_default();
        HOST.with(|h| h.borrow().trace_msg("worker", &format!("new Worker({url})")));
        let w = Value::object();
        obj_set(&w, "postMessage", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&w, "terminate", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&w, "addEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&w, "removeEventListener", fn_val(|_, _, _| Ok(Value::Undefined)));
        Ok(w)
    }));

    // crypto (real CSPRNG getRandomValues + randomUUID)
    let crypto_obj = Value::object();
    obj_set(&crypto_obj, "getRandomValues", fn_val(|_, _, args| {
        let arr = args.first().cloned().unwrap_or(Value::Undefined);
        let len = val_to_f64(&obj_get(&arr, "length")) as usize;
        if len > 0 && len <= 65536 {
            let mut buf = vec![0u8; len];
            let _ = getrandom::getrandom(&mut buf);
            for (i, &b) in buf.iter().enumerate() {
                let _ = set_property(&arr, &js_str(&i.to_string()), Value::Number(f64::from(b)), false);
            }
        }
        Ok(arr)
    }));
    obj_set(&crypto_obj, "randomUUID", fn_val(|_, _, _| {
        let mut b = [0u8; 16];
        let _ = getrandom::getrandom(&mut b);
        b[6] = (b[6] & 0x0f) | 0x40;
        b[8] = (b[8] & 0x3f) | 0x80;
        Ok(js_str(&format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
        )))
    }));
    runtime::set_global("crypto", crypto_obj);

    // indexedDB stub (logs via --trace when touched)
    let idb = Value::object();
    obj_set(&idb, "open", fn_val(|_, _, args| {
        let name = args.first().map(val_to_string).unwrap_or_default();
        HOST.with(|h| h.borrow().trace_msg("indexedDB", &format!("open({name})")));
        let req = Value::object();
        obj_set(&req, "result", Value::Null);
        Ok(req)
    }));
    runtime::set_global("indexedDB", idb);

    web_apis::install_extended_web_apis();
}
