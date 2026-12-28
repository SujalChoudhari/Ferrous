//! `URLSearchParams` and `URL.prototype.searchParams` implementation.

use boa_engine::{Context, JsResult, Source};

const URL_SEARCH_PARAMS_JS: &str = r#"
(function (global) {
  function encodeComponent(str) {
    return encodeURIComponent(String(str))
      .replace(/[!'()*~]/g, (c) => "%" + c.charCodeAt(0).toString(16).toUpperCase())
      .replace(/%20/g, "+");
  }

  function decodeComponent(str) {
    return decodeURIComponent(String(str).replace(/\+/g, " "));
  }

  function parseQuery(input) {
    const list = [];
    if (!input) return list;
    const raw = input.startsWith("?") ? input.slice(1) : input;
    if (!raw) return list;
    for (const part of raw.split("&")) {
      if (part === "") continue;
      const idx = part.indexOf("=");
      if (idx === -1) {
        list.push([decodeComponent(part), ""]);
      } else {
        list.push([decodeComponent(part.slice(0, idx)), decodeComponent(part.slice(idx + 1))]);
      }
    }
    return list;
  }

  class URLSearchParams {
    #entries = [];
    #onUpdate = null;

    constructor(init = "") {
      if (typeof init === "string") {
        this.#entries = parseQuery(init);
      } else if (init instanceof URLSearchParams) {
        for (const [k, v] of init.#entries) {
          this.#entries.push([k, v]);
        }
      } else if (Array.isArray(init)) {
        for (const pair of init) {
          if (!Array.isArray(pair) || pair.length !== 2) {
            throw new TypeError("URLSearchParams sequence initializer must have pairs");
          }
          this.#entries.push([String(pair[0]), String(pair[1])]);
        }
      } else if (init && typeof init === "object") {
        for (const key of Object.keys(init)) {
          this.#entries.push([String(key), String(init[key])]);
        }
      }
    }

    static _bindToUrl(urlObj) {
      const sp = new URLSearchParams(urlObj.search);
      sp.#onUpdate = (serialized) => {
        urlObj.search = serialized ? "?" + serialized : "";
      };
      return sp;
    }

    #notify() {
      if (this.#onUpdate) {
        this.#onUpdate(this.toString());
      }
    }

    append(name, value) {
      this.#entries.push([String(name), String(value)]);
      this.#notify();
    }

    delete(name, value) {
      const key = String(name);
      if (value === undefined) {
        this.#entries = this.#entries.filter(([k]) => k !== key);
      } else {
        const val = String(value);
        this.#entries = this.#entries.filter(([k, v]) => !(k === key && v === val));
      }
      this.#notify();
    }

    get(name) {
      const key = String(name);
      for (const [k, v] of this.#entries) {
        if (k === key) return v;
      }
      return null;
    }

    getAll(name) {
      const key = String(name);
      const out = [];
      for (const [k, v] of this.#entries) {
        if (k === key) out.push(v);
      }
      return out;
    }

    has(name, value) {
      const key = String(name);
      if (value === undefined) {
        return this.#entries.some(([k]) => k === key);
      }
      const val = String(value);
      return this.#entries.some(([k, v]) => k === key && v === val);
    }

    set(name, value) {
      const key = String(name);
      const val = String(value);
      let found = false;
      const next = [];
      for (const [k, v] of this.#entries) {
        if (k === key) {
          if (!found) {
            next.push([key, val]);
            found = true;
          }
        } else {
          next.push([k, v]);
        }
      }
      if (!found) next.push([key, val]);
      this.#entries = next;
      this.#notify();
    }

    sort() {
      this.#entries.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
      this.#notify();
    }

    keys() {
      return this.#entries.map(([k]) => k).values();
    }

    values() {
      return this.#entries.map(([, v]) => v).values();
    }

    entries() {
      return this.#entries.map(([k, v]) => [k, v]).values();
    }

    [Symbol.iterator]() {
      return this.entries();
    }

    forEach(callback, thisArg) {
      for (const [k, v] of this.#entries) {
        callback.call(thisArg, v, k, this);
      }
    }

    get size() {
      return this.#entries.length;
    }

    toString() {
      return this.#entries
        .map(([k, v]) => `${encodeComponent(k)}=${encodeComponent(v)}`)
        .join("&");
    }
  }

  global.URLSearchParams = URLSearchParams;

  if (typeof global.URL === "function") {
    const cache = new WeakMap();
    Object.defineProperty(global.URL.prototype, "searchParams", {
      configurable: true,
      enumerable: true,
      get() {
        let sp = cache.get(this);
        if (!sp) {
          sp = URLSearchParams._bindToUrl(this);
          cache.set(this, sp);
        }
        return sp;
      },
    });
  }
})(globalThis);
"#;

/// Register `URLSearchParams` and wire `URL.prototype.searchParams`.
pub fn register(context: &mut Context) -> JsResult<()> {
    context.eval(Source::from_bytes(URL_SEARCH_PARAMS_JS))?;
    Ok(())
}
