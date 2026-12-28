//! M7 DOM/BOM/Stream compatibility APIs:
//! `getComputedStyle`, `document.styleSheets`, `Range`, `Selection`, `ShadowRoot`,
//! `BroadcastChannel`, `SharedWorker`, `Notification`, `ReadableStream`, and `<audio>`/`<video>` stubs.

use boa_engine::{Context, JsResult, Source};

const M7_APIS_JS: &str = r##"
(function (global) {
  // window.getComputedStyle
  global.getComputedStyle = function (el) {
    if (!el) return {};
    const inline = el.getAttribute && el.getAttribute("style") ? el.getAttribute("style") : "";
    const map = {
      display: el.tagName === "SPAN" ? "inline" : "block",
      visibility: "visible",
      opacity: "1",
      position: "static",
      width: "auto",
      height: "auto",
      color: "rgb(24, 24, 27)",
      backgroundColor: "rgba(0, 0, 0, 0)",
      fontSize: "14px",
      padding: "0px",
      margin: "0px",
    };
    for (const part of inline.split(";")) {
      const idx = part.indexOf(":");
      if (idx === -1) continue;
      const k = part.slice(0, idx).trim();
      const v = part.slice(idx + 1).trim();
      const camel = k.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
      map[camel] = v;
      map[k] = v;
    }
    map.getPropertyValue = (prop) => map[prop] || "";
    return map;
  };

  // document.styleSheets & CSSStyleSheet
  class CSSStyleSheet {
    cssRules = [];
    insertRule(rule, index = this.cssRules.length) {
      this.cssRules.splice(index, 0, { cssText: String(rule) });
      return index;
    }
    deleteRule(index) {
      this.cssRules.splice(index, 1);
    }
  }
  global.CSSStyleSheet = CSSStyleSheet;
  if (global.document && !global.document.styleSheets) {
    global.document.styleSheets = [];
    global.document.activeElement = global.document.body;
  }

  // Element extensions: attachShadow, scroll*, focus/blur, contentEditable, media
  if (typeof global.Element === "function") {
    Object.defineProperties(global.Element.prototype, {
      scrollTop: { value: 0, writable: true, configurable: true },
      scrollLeft: { value: 0, writable: true, configurable: true },
      scrollWidth: { get() { return this.getBoundingClientRect().width; } },
      scrollHeight: { get() { return this.getBoundingClientRect().height; } },
      clientWidth: { get() { return this.getBoundingClientRect().width; } },
      clientHeight: { get() { return this.getBoundingClientRect().height; } },
      isContentEditable: {
        get() {
          const ce = this.getAttribute("contenteditable");
          return ce === "" || ce === "true";
        },
      },
    });
    global.Element.prototype.scrollIntoView = function () {};
    global.Element.prototype.attachShadow = function (init = {}) {
      const root = global.document.createElement("shadow-root");
      root.mode = init.mode || "open";
      this.shadowRoot = root;
      this.appendChild(root);
      return root;
    };
    global.Element.prototype.focus = function () {
      if (global.document) global.document.activeElement = this;
    };
    global.Element.prototype.blur = function () {
      if (global.document && global.document.activeElement === this) {
        global.document.activeElement = global.document.body;
      }
    };
    global.Element.prototype.play = async function () { this.paused = false; };
    global.Element.prototype.pause = function () { this.paused = true; };
  }

  // Range & Selection
  class Range {
    startContainer = null;
    startOffset = 0;
    endContainer = null;
    endOffset = 0;
    collapsed = true;

    setStart(node, offset) {
      this.startContainer = node;
      this.startOffset = Number(offset);
      this.collapsed = this.startContainer === this.endContainer && this.startOffset === this.endOffset;
    }
    setEnd(node, offset) {
      this.endContainer = node;
      this.endOffset = Number(offset);
      this.collapsed = this.startContainer === this.endContainer && this.startOffset === this.endOffset;
    }
    collapse(toStart = false) {
      if (toStart) {
        this.endContainer = this.startContainer;
        this.endOffset = this.startOffset;
      } else {
        this.startContainer = this.endContainer;
        this.startOffset = this.endOffset;
      }
      this.collapsed = true;
    }
    selectNode(node) {
      this.startContainer = node.parentNode || node;
      this.endContainer = node.parentNode || node;
      this.startOffset = 0;
      this.endOffset = 1;
      this.collapsed = false;
    }
    selectNodeContents(node) {
      this.startContainer = node;
      this.endContainer = node;
      this.startOffset = 0;
      this.endOffset = node.textContent ? node.textContent.length : 0;
      this.collapsed = this.endOffset === 0;
    }
    cloneRange() {
      const r = new Range();
      r.startContainer = this.startContainer;
      r.startOffset = this.startOffset;
      r.endContainer = this.endContainer;
      r.endOffset = this.endOffset;
      r.collapsed = this.collapsed;
      return r;
    }
    getBoundingClientRect() {
      if (this.startContainer && this.startContainer.getBoundingClientRect) {
        return this.startContainer.getBoundingClientRect();
      }
      return { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
    }
    toString() {
      if (!this.startContainer) return "";
      const txt = this.startContainer.textContent || "";
      return txt.slice(this.startOffset, this.endOffset);
    }
  }
  global.Range = Range;
  if (global.document) {
    global.document.createRange = () => new Range();
  }

  const selection = {
    _ranges: [],
    get rangeCount() { return this._ranges.length; },
    addRange(r) { this._ranges.push(r); },
    removeAllRanges() { this._ranges = []; },
    getRangeAt(i) { return this._ranges[i]; },
    toString() { return this._ranges.map((r) => r.toString()).join(""); },
  };
  global.getSelection = () => selection;

  // BroadcastChannel
  const bcRegistry = new Map();
  class BroadcastChannel {
    name;
    onmessage = null;
    #closed = false;

    constructor(name) {
      this.name = String(name);
      if (!bcRegistry.has(this.name)) bcRegistry.set(this.name, new Set());
      bcRegistry.get(this.name).add(this);
    }

    postMessage(data) {
      if (this.#closed) return;
      const peers = bcRegistry.get(this.name);
      if (!peers) return;
      const cloned = global.structuredClone(data);
      for (const peer of peers) {
        if (peer !== this && !peer.#closed) {
          global.queueMicrotask(() => {
            if (typeof peer.onmessage === "function") peer.onmessage({ data: cloned });
          });
        }
      }
    }

    close() {
      this.#closed = true;
      const peers = bcRegistry.get(this.name);
      if (peers) peers.delete(this);
    }
  }
  global.BroadcastChannel = BroadcastChannel;

  // SharedWorker & Notification
  global.SharedWorker = class SharedWorker {
    port;
    constructor(url) {
      const w = new global.Worker(url);
      this.port = w;
    }
  };

  global.Notification = class Notification {
    static permission = "granted";
    static async requestPermission() { return "granted"; }
    title;
    body;
    constructor(title, options = {}) {
      this.title = String(title);
      this.body = String((options && options.body) || "");
    }
    close() {}
  };

  // ReadableStream
  class ReadableStream {
    #chunks = [];
    #closed = false;

    constructor(underlyingSource = {}) {
      const controller = {
        enqueue: (chunk) => { this.#chunks.push(chunk); },
        close: () => { this.#closed = true; },
      };
      if (underlyingSource && typeof underlyingSource.start === "function") {
        underlyingSource.start(controller);
      } else {
        this.#closed = true;
      }
    }

    getReader() {
      const chunks = this.#chunks;
      return {
        async read() {
          if (chunks.length > 0) {
            return { value: chunks.shift(), done: false };
          }
          return { value: undefined, done: true };
        },
        releaseLock() {},
      };
    }
  }
  global.ReadableStream = ReadableStream;
})(globalThis);
"##;

pub fn register(context: &mut Context) -> JsResult<()> {
    context.eval(Source::from_bytes(M7_APIS_JS))?;
    Ok(())
}
