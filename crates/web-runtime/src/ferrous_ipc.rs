//! Ferrous Main-Process IPC bridge (`ferrous.handle`, `ferrous.emit`, `ferrous.invoke`).

use std::{cell::RefCell, rc::Rc, sync::Arc};

use boa_engine::{Context, JsArgs, JsNativeError, JsResult, JsValue, NativeFunction, Source, js_string};

pub type EmitCallback = Arc<dyn Fn(&str, &str) + Send + Sync>;

#[derive(Clone, Default)]
pub struct SharedIpcEmitter(pub Rc<RefCell<Option<EmitCallback>>>);

impl boa_engine::gc::Finalize for SharedIpcEmitter {}
unsafe impl boa_engine::gc::Trace for SharedIpcEmitter {
    boa_engine::gc::empty_trace!();
}

const FERROUS_IPC_JS: &str = r#"
(function (global) {
  const handlers = new Map();

  global.ferrous = {
    handle(method, fn) {
      if (typeof fn !== "function") {
        throw new TypeError("ferrous.handle requires a function");
      }
      handlers.set(String(method), fn);
    },
    removeHandler(method) {
      handlers.delete(String(method));
    },
    emit(event, payload) {
      const json = payload === undefined ? "null" : JSON.stringify(payload);
      global.__ferrous_ipc_emit_raw(String(event), json);
    },
    async _dispatch(method, payloadJson) {
      const fn = handlers.get(String(method));
      if (!fn) {
        throw new Error("No ferrous IPC handler registered for: " + method);
      }
      const arg = payloadJson ? JSON.parse(payloadJson) : null;
      const res = await fn(arg);
      return res === undefined ? "null" : JSON.stringify(res);
    },
  };
})(globalThis);
"#;

/// Register `globalThis.ferrous` (`handle`, `removeHandler`, `emit`) on `context`.
pub fn register(context: &mut Context, emitter: SharedIpcEmitter) -> JsResult<()> {
    let emit_raw = NativeFunction::from_copy_closure_with_captures(
        |_, args, em, ctx| {
            let event = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let payload = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
            if let Some(cb) = em.0.borrow().as_ref() {
                cb(&event, &payload);
            }
            Ok(JsValue::undefined())
        },
        emitter,
    );
    context.register_global_callable(js_string!("__ferrous_ipc_emit_raw"), 2, emit_raw)?;
    context.eval(Source::from_bytes(FERROUS_IPC_JS))?;
    Ok(())
}

/// Invoke a registered `ferrous.handle(method, fn)` handler and return its JSON response.
pub fn dispatch_ipc_invoke(
    context: &mut Context,
    drain_fn: &mut dyn FnMut(&mut Context) -> JsResult<()>,
    method: &str,
    payload_json: &str,
) -> Result<String, String> {
    let method_lit = serde_json::to_string(method).map_err(|e| e.to_string())?;
    let payload_lit = serde_json::to_string(payload_json).map_err(|e| e.to_string())?;
    let script = format!(
        r#"(function() {{
            globalThis.__ferrous_last_res = undefined;
            globalThis.__ferrous_last_err = undefined;
            globalThis.ferrous._dispatch({method_lit}, {payload_lit})
                .then((r) => {{ globalThis.__ferrous_last_res = r; }})
                .catch((e) => {{ globalThis.__ferrous_last_err = e && e.message ? ((e.name || "Error") + ": " + e.message) : String(e); }});
        }})()"#
    );
    context
        .eval(Source::from_bytes(script.as_bytes()))
        .map_err(|e| e.to_string())?;
    drain_fn(context).map_err(|e| e.to_string())?;

    let err_val = context
        .global_object()
        .get(js_string!("__ferrous_last_err"), context)
        .map_err(|e| e.to_string())?;
    if !err_val.is_undefined() {
        return Err(err_val
            .to_string(context)
            .map(|s| s.to_std_string_escaped())
            .unwrap_or_else(|_| "unknown IPC error".to_string()));
    }

    let res_val = context
        .global_object()
        .get(js_string!("__ferrous_last_res"), context)
        .map_err(|e| e.to_string())?;
    if res_val.is_undefined() {
        return Err(JsNativeError::error()
            .with_message("IPC handler promise did not settle")
            .to_string());
    }
    Ok(res_val
        .to_string(context)
        .map(|s| s.to_std_string_escaped())
        .unwrap_or_else(|_| "null".to_string()))
}
