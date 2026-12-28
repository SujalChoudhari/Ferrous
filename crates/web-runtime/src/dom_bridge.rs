//! DOM, Event, Observer, Canvas2D, Media, and Window bridge connecting `ferrous-dom-engine` to JS.

use std::{cell::RefCell, rc::Rc};

use boa_engine::{
    Context, JsArgs, JsResult, JsValue, NativeFunction, Source,
    gc::{Finalize, Trace},
    js_string,
    object::builtins::JsArray,
    property::Attribute,
};
use ferrous_dom_engine::{
    Document,
    dom::{NodeId, NodeKind},
    media::Canvas2d,
};

use crate::virtual_fs::VirtualFs;

#[derive(Clone)]
pub struct SharedDocument(pub Rc<RefCell<Document>>);

impl Finalize for SharedDocument {}
unsafe impl Trace for SharedDocument {
    boa_engine::gc::empty_trace!();
}

#[derive(Clone)]
struct DomBridgeState {
    doc: SharedDocument,
    vfs: Option<VirtualFs>,
}

impl Finalize for DomBridgeState {}
unsafe impl Trace for DomBridgeState {
    boa_engine::gc::empty_trace!();
}

fn node_to_js_info(doc: &Document, id: NodeId, ctx: &mut Context) -> JsResult<JsValue> {
    let Some(node) = doc.tree.nodes.get(&id) else {
        return Ok(JsValue::null());
    };
    let obj = boa_engine::object::ObjectInitializer::new(ctx)
        .property(js_string!("id"), id as f64, Attribute::READONLY)
        .property(
            js_string!("nodeType"),
            match node.kind {
                NodeKind::Document => 9.0,
                NodeKind::Element => 1.0,
                NodeKind::Text => 3.0,
                NodeKind::Comment => 8.0,
            },
            Attribute::READONLY,
        )
        .property(
            js_string!("tagName"),
            js_string!(node.tag.to_ascii_uppercase()),
            Attribute::READONLY,
        )
        .property(
            js_string!("text"),
            js_string!(node.text.clone()),
            Attribute::READONLY,
        )
        .build();
    Ok(obj.into())
}

/// Register DOM globals (`window`, `document`, `Element`, `Event`, `MutationObserver`,
/// `ResizeObserver`, `IntersectionObserver`, `requestAnimationFrame`, `navigator`, `location`, `history`).
pub fn register(
    context: &mut Context,
    doc: SharedDocument,
    vfs: Option<VirtualFs>,
) -> JsResult<()> {
    let state = DomBridgeState { doc, vfs };

    let create_el = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let tag = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let id = st.doc.0.borrow_mut().tree.create_element(&tag);
            Ok(JsValue::from(id as f64))
        },
        state.clone(),
    );

    let create_text = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let txt = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let id = st.doc.0.borrow_mut().tree.create_text(&txt);
            Ok(JsValue::from(id as f64))
        },
        state.clone(),
    );

    let append_child = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let p = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let c = args.get_or_undefined(1).to_u32(ctx)? as NodeId;
            st.doc.0.borrow_mut().tree.append_child(p, c);
            Ok(JsValue::undefined())
        },
        state.clone(),
    );

    let insert_before = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let p = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let c = args.get_or_undefined(1).to_u32(ctx)? as NodeId;
            let r = if args.get_or_undefined(2).is_null() || args.get_or_undefined(2).is_undefined() {
                None
            } else {
                Some(args.get_or_undefined(2).to_u32(ctx)? as NodeId)
            };
            st.doc.0.borrow_mut().tree.insert_before(p, c, r);
            Ok(JsValue::undefined())
        },
        state.clone(),
    );

    let remove_child = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let p = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let c = args.get_or_undefined(1).to_u32(ctx)? as NodeId;
            st.doc.0.borrow_mut().tree.remove_child(p, c);
            Ok(JsValue::undefined())
        },
        state.clone(),
    );

    let set_attr = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let id = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let k = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let v = args.get_or_undefined(2).to_string(ctx)?.to_std_string_escaped();
            {
                let mut doc = st.doc.0.borrow_mut();
                doc.tree.set_attribute(id, &k, &v);
                if k.eq_ignore_ascii_case("src")
                    && doc.tree.nodes.get(&id).is_some_and(|n| n.tag == "img")
                    && let Some(vfs) = &st.vfs
                    && let Some(bytes) = vfs.get(&v)
                {
                    let _ = doc.register_image(&v, &bytes);
                }
            }
            Ok(JsValue::undefined())
        },
        state.clone(),
    );

    let get_attr = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let id = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let k = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            Ok(match st.doc.0.borrow().tree.get_attribute(id, &k) {
                Some(v) => JsValue::from(js_string!(v)),
                None => JsValue::null(),
            })
        },
        state.clone(),
    );

    let remove_attr = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let id = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let k = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            st.doc.0.borrow_mut().tree.remove_attribute(id, &k);
            Ok(JsValue::undefined())
        },
        state.clone(),
    );

    let get_text = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let id = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let txt = st.doc.0.borrow().tree.text_content(id);
            Ok(JsValue::from(js_string!(txt)))
        },
        state.clone(),
    );

    let set_text = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let id = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let txt = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            st.doc.0.borrow_mut().tree.set_text_content(id, &txt);
            Ok(JsValue::undefined())
        },
        state.clone(),
    );

    let set_inner_html = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let id = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let html = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            st.doc.0.borrow_mut().tree.set_inner_html(id, &html);
            Ok(JsValue::undefined())
        },
        state.clone(),
    );

    let query_all = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let scope = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let sel = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let ids = st.doc.0.borrow().tree.query_selector_all(scope, &sel);
            let arr = JsArray::from_iter(ids.into_iter().map(|id| JsValue::from(id as f64)), ctx);
            Ok(arr.into())
        },
        state.clone(),
    );

    let node_info = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let id = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let doc = st.doc.0.borrow();
            node_to_js_info(&doc, id, ctx)
        },
        state.clone(),
    );

    let get_children = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let id = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let doc = st.doc.0.borrow();
            let children = doc
                .tree
                .nodes
                .get(&id)
                .map(|n| n.children.clone())
                .unwrap_or_default();
            let arr = JsArray::from_iter(children.into_iter().map(|c| JsValue::from(c as f64)), ctx);
            Ok(arr.into())
        },
        state.clone(),
    );

    let get_parent = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let id = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let doc = st.doc.0.borrow();
            Ok(match doc.tree.nodes.get(&id).and_then(|n| n.parent) {
                Some(p) => JsValue::from(p as f64),
                None => JsValue::null(),
            })
        },
        state.clone(),
    );

    let get_rect = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let id = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let mut doc = st.doc.0.borrow_mut();
            let layout = doc.layout();
            let b = layout.boxes.get(&id).copied().unwrap_or(
                ferrous_dom_engine::layout::LayoutBox {
                    x: 0.0,
                    y: 0.0,
                    width: 0.0,
                    height: 0.0,
                },
            );
            let obj = boa_engine::object::ObjectInitializer::new(ctx)
                .property(js_string!("x"), f64::from(b.x), Attribute::READONLY)
                .property(js_string!("y"), f64::from(b.y), Attribute::READONLY)
                .property(js_string!("width"), f64::from(b.width), Attribute::READONLY)
                .property(js_string!("height"), f64::from(b.height), Attribute::READONLY)
                .property(js_string!("top"), f64::from(b.y), Attribute::READONLY)
                .property(js_string!("left"), f64::from(b.x), Attribute::READONLY)
                .property(js_string!("right"), f64::from(b.x + b.width), Attribute::READONLY)
                .property(js_string!("bottom"), f64::from(b.y + b.height), Attribute::READONLY)
                .build();
            Ok(obj.into())
        },
        state.clone(),
    );

    let get_roots = NativeFunction::from_copy_closure_with_captures(
        |_, _, st, ctx| {
            let doc = st.doc.0.borrow();
            let obj = boa_engine::object::ObjectInitializer::new(ctx)
                .property(js_string!("root"), doc.tree.root as f64, Attribute::READONLY)
                .property(js_string!("body"), doc.body_id as f64, Attribute::READONLY)
                .property(js_string!("head"), doc.head_id as f64, Attribute::READONLY)
                .property(
                    js_string!("title"),
                    js_string!(doc.title.clone()),
                    Attribute::READONLY,
                )
                .build();
            Ok(obj.into())
        },
        state.clone(),
    );

    let set_title = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let t = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            st.doc.0.borrow_mut().title = t;
            Ok(JsValue::undefined())
        },
        state.clone(),
    );

    let canvas_op = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let id = args.get_or_undefined(0).to_u32(ctx)? as NodeId;
            let op = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            let mut doc = st.doc.0.borrow_mut();
            let w = doc
                .tree
                .get_attribute(id, "width")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(300);
            let h = doc
                .tree
                .get_attribute(id, "height")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(150);
            let canvas = doc.canvases.entry(id).or_insert_with(|| Canvas2d::new(w, h));
            match op.as_str() {
                "fillStyle" => {
                    let c = args.get_or_undefined(2).to_string(ctx)?.to_std_string_escaped();
                    canvas.set_fill_style(&c);
                }
                "strokeStyle" => {
                    let c = args.get_or_undefined(2).to_string(ctx)?.to_std_string_escaped();
                    canvas.set_stroke_style(&c);
                }
                "lineWidth" => {
                    canvas.line_width = args.get_or_undefined(2).to_number(ctx)? as f32;
                }
                "fillRect" => {
                    let x = args.get_or_undefined(2).to_number(ctx)? as f32;
                    let y = args.get_or_undefined(3).to_number(ctx)? as f32;
                    let rw = args.get_or_undefined(4).to_number(ctx)? as f32;
                    let rh = args.get_or_undefined(5).to_number(ctx)? as f32;
                    canvas.fill_rect(x, y, rw, rh);
                }
                "strokeRect" => {
                    let x = args.get_or_undefined(2).to_number(ctx)? as f32;
                    let y = args.get_or_undefined(3).to_number(ctx)? as f32;
                    let rw = args.get_or_undefined(4).to_number(ctx)? as f32;
                    let rh = args.get_or_undefined(5).to_number(ctx)? as f32;
                    canvas.stroke_rect(x, y, rw, rh);
                }
                "clearRect" => {
                    let x = args.get_or_undefined(2).to_number(ctx)? as f32;
                    let y = args.get_or_undefined(3).to_number(ctx)? as f32;
                    let rw = args.get_or_undefined(4).to_number(ctx)? as f32;
                    let rh = args.get_or_undefined(5).to_number(ctx)? as f32;
                    canvas.clear_rect(x, y, rw, rh);
                }
                "beginPath" => canvas.begin_path(),
                "moveTo" => {
                    let x = args.get_or_undefined(2).to_number(ctx)? as f32;
                    let y = args.get_or_undefined(3).to_number(ctx)? as f32;
                    canvas.move_to(x, y);
                }
                "lineTo" => {
                    let x = args.get_or_undefined(2).to_number(ctx)? as f32;
                    let y = args.get_or_undefined(3).to_number(ctx)? as f32;
                    canvas.line_to(x, y);
                }
                "fill" => canvas.fill(),
                "stroke" => canvas.stroke(),
                _ => {}
            }
            Ok(JsValue::undefined())
        },
        state,
    );

    context.register_global_callable(js_string!("__ferrous_dom_create_el"), 1, create_el)?;
    context.register_global_callable(js_string!("__ferrous_dom_create_text"), 1, create_text)?;
    context.register_global_callable(js_string!("__ferrous_dom_append"), 2, append_child)?;
    context.register_global_callable(js_string!("__ferrous_dom_insert_before"), 3, insert_before)?;
    context.register_global_callable(js_string!("__ferrous_dom_remove"), 2, remove_child)?;
    context.register_global_callable(js_string!("__ferrous_dom_set_attr"), 3, set_attr)?;
    context.register_global_callable(js_string!("__ferrous_dom_get_attr"), 2, get_attr)?;
    context.register_global_callable(js_string!("__ferrous_dom_remove_attr"), 2, remove_attr)?;
    context.register_global_callable(js_string!("__ferrous_dom_get_text"), 1, get_text)?;
    context.register_global_callable(js_string!("__ferrous_dom_set_text"), 2, set_text)?;
    context.register_global_callable(js_string!("__ferrous_dom_set_inner_html"), 2, set_inner_html)?;
    context.register_global_callable(js_string!("__ferrous_dom_query_all"), 2, query_all)?;
    context.register_global_callable(js_string!("__ferrous_dom_info"), 1, node_info)?;
    context.register_global_callable(js_string!("__ferrous_dom_children"), 1, get_children)?;
    context.register_global_callable(js_string!("__ferrous_dom_parent"), 1, get_parent)?;
    context.register_global_callable(js_string!("__ferrous_dom_rect"), 1, get_rect)?;
    context.register_global_callable(js_string!("__ferrous_dom_roots"), 0, get_roots)?;
    context.register_global_callable(js_string!("__ferrous_dom_set_title"), 1, set_title)?;
    context.register_global_callable(js_string!("__ferrous_canvas_op"), 6, canvas_op)?;

    context.eval(Source::from_bytes(DOM_JS))?;
    Ok(())
}

const DOM_JS: &str = r##"
(function (global) {
  global.window = global;
  global.self = global;

  class Event {
    type;
    bubbles;
    cancelable;
    defaultPrevented = false;
    propagationStopped = false;
    immediateStopped = false;
    target = null;
    currentTarget = null;

    constructor(type, init = {}) {
      this.type = String(type);
      this.bubbles = Boolean(init && init.bubbles);
      this.cancelable = Boolean(init && init.cancelable);
    }

    preventDefault() {
      if (this.cancelable) this.defaultPrevented = true;
    }

    stopPropagation() {
      this.propagationStopped = true;
    }

    stopImmediatePropagation() {
      this.immediateStopped = true;
      this.propagationStopped = true;
    }
  }

  class CustomEvent extends Event {
    detail;
    constructor(type, init = {}) {
      super(type, init);
      this.detail = init ? init.detail : undefined;
    }
  }

  class MouseEvent extends Event {
    clientX;
    clientY;
    button;
    constructor(type, init = {}) {
      super(type, { bubbles: true, cancelable: true, ...init });
      this.clientX = Number(init.clientX || 0);
      this.clientY = Number(init.clientY || 0);
      this.button = Number(init.button || 0);
    }
  }

  class KeyboardEvent extends Event {
    key;
    code;
    constructor(type, init = {}) {
      super(type, { bubbles: true, cancelable: true, ...init });
      this.key = String(init.key || "");
      this.code = String(init.code || "");
    }
  }

  class InputEvent extends Event {
    data;
    constructor(type, init = {}) {
      super(type, { bubbles: true, cancelable: true, ...init });
      this.data = init.data ?? null;
    }
  }

  const nodeCache = new Map();
  const mutationObservers = new Set();
  const resizeObservers = new Set();

  function notifyMutation(record) {
    for (const obs of mutationObservers) {
      obs._enqueue(record);
    }
  }

  function wrapNode(id) {
    if (id === null || id === undefined) return null;
    let cached = nodeCache.get(id);
    if (cached) return cached;
    const info = global.__ferrous_dom_info(id);
    if (!info) return null;
    const node = info.nodeType === 9 ? new DocumentNode(id) : info.nodeType === 3 ? new TextNode(id) : new Element(id, info.tagName);
    nodeCache.set(id, node);
    return node;
  }

  class EventTarget {
    #listeners = new Map();

    addEventListener(type, fn, options) {
      if (typeof fn !== "function") return;
      if (!this.#listeners.has(type)) this.#listeners.set(type, []);
      const list = this.#listeners.get(type);
      if (options && options.once) {
        const w = (ev) => {
          this.removeEventListener(type, w);
          fn.call(this, ev);
        };
        list.push(w);
      } else {
        list.push(fn);
      }
    }

    removeEventListener(type, fn) {
      const list = this.#listeners.get(type);
      if (!list) return;
      this.#listeners.set(type, list.filter((f) => f !== fn));
    }

    dispatchEvent(ev) {
      if (!ev.target) ev.target = this;
      ev.currentTarget = this;
      const onProp = "on" + ev.type;
      if (typeof this[onProp] === "function") {
        this[onProp].call(this, ev);
      }
      const list = this.#listeners.get(ev.type);
      if (list) {
        for (const fn of [...list]) {
          if (ev.immediateStopped) break;
          fn.call(this, ev);
        }
      }
      if (ev.bubbles && !ev.propagationStopped && this.parentNode) {
        this.parentNode.dispatchEvent(ev);
      }
      return !ev.defaultPrevented;
    }
  }

  class Node extends EventTarget {
    _id;
    nodeType;

    constructor(id, nodeType) {
      super();
      this._id = id;
      this.nodeType = nodeType;
    }

    get parentNode() {
      return wrapNode(global.__ferrous_dom_parent(this._id));
    }

    get parentElement() {
      const p = this.parentNode;
      return p && p.nodeType === 1 ? p : null;
    }

    get childNodes() {
      return global.__ferrous_dom_children(this._id).map(wrapNode);
    }

    get children() {
      return this.childNodes.filter((n) => n.nodeType === 1);
    }

    get firstChild() {
      const c = this.childNodes;
      return c.length ? c[0] : null;
    }

    get lastChild() {
      const c = this.childNodes;
      return c.length ? c[c.length - 1] : null;
    }

    get textContent() {
      return global.__ferrous_dom_get_text(this._id);
    }

    set textContent(v) {
      global.__ferrous_dom_set_text(this._id, String(v ?? ""));
      notifyMutation({ type: "characterData", target: this });
    }

    appendChild(child) {
      global.__ferrous_dom_append(this._id, child._id);
      notifyMutation({ type: "childList", target: this, addedNodes: [child], removedNodes: [] });
      return child;
    }

    insertBefore(newChild, refChild) {
      global.__ferrous_dom_insert_before(this._id, newChild._id, refChild ? refChild._id : null);
      notifyMutation({ type: "childList", target: this, addedNodes: [newChild], removedNodes: [] });
      return newChild;
    }

    removeChild(child) {
      global.__ferrous_dom_remove(this._id, child._id);
      notifyMutation({ type: "childList", target: this, addedNodes: [], removedNodes: [child] });
      return child;
    }

    remove() {
      if (this.parentNode) this.parentNode.removeChild(this);
    }
  }

  class TextNode extends Node {
    constructor(id) {
      super(id, 3);
    }
    get nodeName() { return "#text"; }
    get data() { return this.textContent; }
    set data(v) { this.textContent = v; }
  }

  class Element extends Node {
    tagName;
    #styleObj = null;

    constructor(id, tagName) {
      super(id, 1);
      this.tagName = tagName;
    }

    get nodeName() { return this.tagName; }

    get id() { return this.getAttribute("id") || ""; }
    set id(v) { this.setAttribute("id", String(v)); }

    get className() { return this.getAttribute("class") || ""; }
    set className(v) { this.setAttribute("class", String(v)); }

    get value() { return this.getAttribute("value") || ""; }
    set value(v) { this.setAttribute("value", String(v)); }

    get src() { return this.getAttribute("src") || ""; }
    set src(v) { this.setAttribute("src", String(v)); }

    get innerHTML() { return this.textContent; }
    set innerHTML(v) {
      global.__ferrous_dom_set_inner_html(this._id, String(v ?? ""));
      notifyMutation({ type: "childList", target: this, addedNodes: this.childNodes, removedNodes: [] });
    }

    get classList() {
      const el = this;
      const list = () => el.className.split(/\s+/).filter(Boolean);
      return {
        add(...tokens) {
          const cur = new Set(list());
          for (const t of tokens) cur.add(t);
          el.className = [...cur].join(" ");
        },
        remove(...tokens) {
          const rm = new Set(tokens);
          el.className = list().filter((c) => !rm.has(c)).join(" ");
        },
        toggle(t) {
          if (this.contains(t)) { this.remove(t); return false; }
          this.add(t); return true;
        },
        contains(t) {
          return list().includes(t);
        },
      };
    }

    get style() {
      if (!this.#styleObj) {
        const el = this;
        const map = {};
        this.#styleObj = new Proxy(map, {
          set(target, prop, val) {
            const cssKey = String(prop).replace(/[A-Z]/g, (m) => "-" + m.toLowerCase());
            target[cssKey] = String(val);
            const serialized = Object.entries(target).map(([k, v]) => `${k}: ${v}`).join("; ");
            el.setAttribute("style", serialized);
            return true;
          },
          get(target, prop) {
            const cssKey = String(prop).replace(/[A-Z]/g, (m) => "-" + m.toLowerCase());
            return target[cssKey] || "";
          },
        });
      }
      return this.#styleObj;
    }

    setAttribute(name, value) {
      global.__ferrous_dom_set_attr(this._id, String(name), String(value));
      notifyMutation({ type: "attributes", target: this, attributeName: String(name) });
    }

    getAttribute(name) {
      return global.__ferrous_dom_get_attr(this._id, String(name));
    }

    removeAttribute(name) {
      global.__ferrous_dom_remove_attr(this._id, String(name));
      notifyMutation({ type: "attributes", target: this, attributeName: String(name) });
    }

    hasAttribute(name) {
      return this.getAttribute(name) !== null;
    }

    querySelector(sel) {
      const ids = global.__ferrous_dom_query_all(this._id, String(sel));
      return ids.length ? wrapNode(ids[0]) : null;
    }

    querySelectorAll(sel) {
      return global.__ferrous_dom_query_all(this._id, String(sel)).map(wrapNode);
    }

    getBoundingClientRect() {
      return global.__ferrous_dom_rect(this._id);
    }

    click() {
      this.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    }

    focus() {}
    blur() {}

    getContext(kind) {
      if (this.tagName !== "CANVAS" || kind !== "2d") return null;
      const id = this._id;
      return {
        set fillStyle(v) { global.__ferrous_canvas_op(id, "fillStyle", String(v)); },
        set strokeStyle(v) { global.__ferrous_canvas_op(id, "strokeStyle", String(v)); },
        set lineWidth(v) { global.__ferrous_canvas_op(id, "lineWidth", Number(v)); },
        fillRect(x, y, w, h) { global.__ferrous_canvas_op(id, "fillRect", x, y, w, h); },
        strokeRect(x, y, w, h) { global.__ferrous_canvas_op(id, "strokeRect", x, y, w, h); },
        clearRect(x, y, w, h) { global.__ferrous_canvas_op(id, "clearRect", x, y, w, h); },
        beginPath() { global.__ferrous_canvas_op(id, "beginPath"); },
        moveTo(x, y) { global.__ferrous_canvas_op(id, "moveTo", x, y); },
        lineTo(x, y) { global.__ferrous_canvas_op(id, "lineTo", x, y); },
        fill() { global.__ferrous_canvas_op(id, "fill"); },
        stroke() { global.__ferrous_canvas_op(id, "stroke"); },
      };
    }
  }

  class DocumentNode extends Node {
    #cookieJar = new Map();

    constructor(id) {
      super(id, 9);
    }

    get body() {
      return wrapNode(global.__ferrous_dom_roots().body);
    }

    get head() {
      return wrapNode(global.__ferrous_dom_roots().head);
    }

    get documentElement() {
      return this.querySelector("html") || this.body;
    }

    get title() {
      return global.__ferrous_dom_roots().title;
    }

    set title(v) {
      global.__ferrous_dom_set_title(String(v));
    }

    get cookie() {
      return [...this.#cookieJar.entries()].map(([k, v]) => `${k}=${v}`).join("; ");
    }

    set cookie(v) {
      const first = String(v).split(";")[0];
      const eq = first.indexOf("=");
      if (eq !== -1) {
        const name = first.slice(0, eq).trim();
        const val = first.slice(eq + 1).trim();
        this.#cookieJar.set(name, val);
      }
    }

    createElement(tag) {
      return wrapNode(global.__ferrous_dom_create_el(String(tag)));
    }

    createElementNS(_ns, tag) {
      return this.createElement(tag);
    }

    createTextNode(txt) {
      return wrapNode(global.__ferrous_dom_create_text(String(txt)));
    }

    getElementById(id) {
      return this.querySelector("#" + id);
    }

    getElementsByTagName(tag) {
      return this.querySelectorAll(String(tag));
    }

    getElementsByClassName(cls) {
      return this.querySelectorAll("." + String(cls).trim().split(/\s+/).join("."));
    }

    querySelector(sel) {
      const ids = global.__ferrous_dom_query_all(this._id, String(sel));
      return ids.length ? wrapNode(ids[0]) : null;
    }

    querySelectorAll(sel) {
      return global.__ferrous_dom_query_all(this._id, String(sel)).map(wrapNode);
    }
  }

  class MutationObserver {
    #cb;
    #records = [];
    #targets = new Set();
    #scheduled = false;

    constructor(cb) {
      this.#cb = cb;
      mutationObservers.add(this);
    }

    observe(target, _opts = {}) {
      this.#targets.add(target._id);
    }

    disconnect() {
      this.#targets.clear();
      this.#records = [];
    }

    takeRecords() {
      const r = this.#records;
      this.#records = [];
      return r;
    }

    _enqueue(record) {
      if (!this.#targets.size) return;
      let cur = record.target;
      let matched = false;
      while (cur) {
        if (this.#targets.has(cur._id)) { matched = true; break; }
        cur = cur.parentNode;
      }
      if (!matched) return;
      this.#records.push(record);
      if (!this.#scheduled) {
        this.#scheduled = true;
        global.queueMicrotask(() => {
          this.#scheduled = false;
          const batch = this.takeRecords();
          if (batch.length) this.#cb(batch, this);
        });
      }
    }
  }

  class ResizeObserver {
    #cb;
    #targets = new Set();
    constructor(cb) {
      this.#cb = cb;
      resizeObservers.add(this);
    }
    observe(target) {
      this.#targets.add(target);
      global.queueMicrotask(() => {
        if (this.#targets.has(target)) {
          const rect = target.getBoundingClientRect();
          this.#cb([{ target, contentRect: rect }], this);
        }
      });
    }
    unobserve(target) { this.#targets.delete(target); }
    disconnect() { this.#targets.clear(); }
    _notifyAll() {
      if (!this.#targets.size) return;
      const entries = [...this.#targets].map((target) => ({
        target,
        contentRect: target.getBoundingClientRect(),
      }));
      this.#cb(entries, this);
    }
  }

  class IntersectionObserver {
    #cb;
    constructor(cb) { this.#cb = cb; }
    observe(target) {
      global.queueMicrotask(() => {
        const rect = target.getBoundingClientRect();
        this.#cb([{ target, isIntersecting: true, intersectionRatio: 1, boundingClientRect: rect }], this);
      });
    }
    unobserve() {}
    disconnect() {}
  }

  global.__ferrous_dispatch_resize = function () {
    for (const obs of resizeObservers) obs._notifyAll();
  };

  global.__ferrous_wrap_node = wrapNode;
  global.Event = Event;
  global.CustomEvent = CustomEvent;
  global.MouseEvent = MouseEvent;
  global.KeyboardEvent = KeyboardEvent;
  global.InputEvent = InputEvent;
  global.EventTarget = EventTarget;
  global.Node = Node;
  global.Element = Element;
  global.MutationObserver = MutationObserver;
  global.ResizeObserver = ResizeObserver;
  global.IntersectionObserver = IntersectionObserver;

  const roots = global.__ferrous_dom_roots();
  global.document = wrapNode(roots.root);

  let rafId = 1;
  global.requestAnimationFrame = function (cb) {
    const id = rafId++;
    global.setTimeout(() => cb(global.performance.now()), 16);
    return id;
  };
  global.cancelAnimationFrame = function () {};

  let clipboardText = "";
  global.navigator = {
    userAgent: "Mozilla/5.0 (X11; Linux x86_64) Ferrous/0.1",
    language: "en-US",
    languages: ["en-US", "en"],
    platform: "Linux x86_64",
    clipboard: {
      async writeText(t) { clipboardText = String(t); },
      async readText() { return clipboardText; },
    },
  };

  global.location = {
    href: "https://ferrous.local/",
    origin: "https://ferrous.local",
    protocol: "https:",
    host: "ferrous.local",
    hostname: "ferrous.local",
    pathname: "/",
    search: "",
    hash: "",
  };

  global.history = {
    length: 1,
    state: null,
    pushState(state, _title, url) {
      this.state = state;
      this.length++;
      if (url) global.location.pathname = String(url);
    },
    replaceState(state, _title, url) {
      this.state = state;
      if (url) global.location.pathname = String(url);
    },
    back() {},
    forward() {},
  };
})(globalThis);
"##;
