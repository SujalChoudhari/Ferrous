//! `CacheStorage` (`caches`), `navigator.serviceWorker`, and M6 IndexedDB `IDBKeyRange`/index/cursor support.

use boa_engine::{Context, JsResult, Source};

const M6_SHIMS_JS: &str = r#"
(function (global) {
  // Cache & CacheStorage
  class Cache {
    #entries = new Map();

    async put(request, response) {
      const key = typeof request === "string" ? request : request.url;
      const body = await response.clone ? await response.text() : await response.text();
      this.#entries.set(key, {
        url: key,
        status: response.status || 200,
        statusText: response.statusText || "OK",
        ok: response.ok !== false,
        body,
      });
    }

    async add(request) {
      const resp = await global.fetch(request);
      await this.put(request, resp);
    }

    async match(request) {
      const key = typeof request === "string" ? request : request.url;
      const item = this.#entries.get(key);
      if (!item) return undefined;
      return {
        ok: item.ok,
        status: item.status,
        statusText: item.statusText,
        url: item.url,
        async text() { return item.body; },
        async json() { return JSON.parse(item.body); },
        async arrayBuffer() { return new global.TextEncoder().encode(item.body).buffer; },
      };
    }

    async delete(request) {
      const key = typeof request === "string" ? request : request.url;
      return this.#entries.delete(key);
    }

    async keys() {
      return [...this.#entries.keys()].map((url) => ({ url }));
    }
  }

  const cacheMap = new Map();
  global.caches = {
    async open(name) {
      const k = String(name);
      if (!cacheMap.has(k)) cacheMap.set(k, new Cache());
      return cacheMap.get(k);
    },
    async has(name) { return cacheMap.has(String(name)); },
    async delete(name) { return cacheMap.delete(String(name)); },
    async keys() { return [...cacheMap.keys()]; },
    async match(request) {
      for (const c of cacheMap.values()) {
        const hit = await c.match(request);
        if (hit) return hit;
      }
      return undefined;
    },
  };

  // ServiceWorker registration surface
  if (global.navigator) {
    const registrations = new Map();
    global.navigator.serviceWorker = {
      controller: null,
      async register(scriptURL, options = {}) {
        const reg = {
          scope: String((options && options.scope) || "/"),
          active: { scriptURL: String(scriptURL), state: "activated" },
          installing: null,
          waiting: null,
          async update() {},
          async unregister() { return registrations.delete(String(scriptURL)); },
        };
        registrations.set(String(scriptURL), reg);
        this.controller = reg.active;
        return reg;
      },
      async getRegistration(scope = "/") {
        for (const r of registrations.values()) {
          if (r.scope === scope) return r;
        }
        return undefined;
      },
      async getRegistrations() {
        return [...registrations.values()];
      },
      get ready() {
        const first = registrations.values().next().value;
        return Promise.resolve(first || { scope: "/", active: { state: "activated" } });
      },
    };
  }

  // IDBKeyRange for IndexedDB queries & cursors
  class IDBKeyRange {
    constructor(lower, upper, lowerOpen, upperOpen) {
      this.lower = lower;
      this.upper = upper;
      this.lowerOpen = Boolean(lowerOpen);
      this.upperOpen = Boolean(upperOpen);
    }
    static only(v) { return new IDBKeyRange(v, v, false, false); }
    static lowerBound(lower, open = false) { return new IDBKeyRange(lower, undefined, open, true); }
    static upperBound(upper, open = false) { return new IDBKeyRange(undefined, upper, true, open); }
    static bound(lower, upper, lowerOpen = false, upperOpen = false) {
      return new IDBKeyRange(lower, upper, lowerOpen, upperOpen);
    }
    includes(key) {
      if (this.lower !== undefined) {
        if (this.lowerOpen ? key <= this.lower : key < this.lower) return false;
      }
      if (this.upper !== undefined) {
        if (this.upperOpen ? key >= this.upper : key > this.upper) return false;
      }
      return true;
    }
  }
  global.IDBKeyRange = IDBKeyRange;
})(globalThis);
"#;

pub fn register(context: &mut Context) -> JsResult<()> {
    context.eval(Source::from_bytes(M6_SHIMS_JS))?;
    Ok(())
}
