//! `AbortController` and `AbortSignal` Web APIs.

use boa_engine::{Context, JsResult, Source};

const ABORT_JS: &str = r#"
(function (global) {
  class AbortError extends Error {
    constructor(message = "The operation was aborted.") {
      super(message);
      this.name = "AbortError";
    }
  }

  class AbortSignal {
    #aborted = false;
    #reason = undefined;
    #listeners = new Set();
    onabort = null;

    static abort(reason) {
      const signal = new AbortSignal();
      signal._triggerAbort(reason);
      return signal;
    }

    static timeout(ms) {
      const signal = new AbortSignal();
      global.setTimeout(() => {
        const err = new Error("The operation timed out.");
        err.name = "TimeoutError";
        signal._triggerAbort(err);
      }, ms);
      return signal;
    }

    static any(signals) {
      const out = new AbortSignal();
      for (const s of signals) {
        if (s.aborted) {
          out._triggerAbort(s.reason);
          return out;
        }
      }
      for (const s of signals) {
        s.addEventListener("abort", () => {
          if (!out.aborted) out._triggerAbort(s.reason);
        }, { once: true });
      }
      return out;
    }

    get aborted() {
      return this.#aborted;
    }

    get reason() {
      return this.#reason;
    }

    throwIfAborted() {
      if (this.#aborted) {
        throw this.#reason;
      }
    }

    addEventListener(type, listener, options) {
      if (type !== "abort" || typeof listener !== "function") return;
      if (options && options.once) {
        const wrapper = (ev) => {
          this.removeEventListener("abort", wrapper);
          listener.call(this, ev);
        };
        this.#listeners.add(wrapper);
      } else {
        this.#listeners.add(listener);
      }
    }

    removeEventListener(type, listener) {
      if (type !== "abort") return;
      this.#listeners.delete(listener);
    }

    _triggerAbort(reason) {
      if (this.#aborted) return;
      this.#aborted = true;
      this.#reason = reason === undefined ? new AbortError() : reason;
      const event = { type: "abort", target: this, currentTarget: this };
      if (typeof this.onabort === "function") {
        this.onabort.call(this, event);
      }
      for (const fn of Array.from(this.#listeners)) {
        fn.call(this, event);
      }
    }
  }

  class AbortController {
    #signal = new AbortSignal();

    get signal() {
      return this.#signal;
    }

    abort(reason) {
      this.#signal._triggerAbort(reason);
    }
  }

  global.AbortSignal = AbortSignal;
  global.AbortController = AbortController;
})(globalThis);
"#;

/// Register `AbortController` and `AbortSignal` on `context`.
pub fn register(context: &mut Context) -> JsResult<()> {
    context.eval(Source::from_bytes(ABORT_JS))?;
    Ok(())
}
