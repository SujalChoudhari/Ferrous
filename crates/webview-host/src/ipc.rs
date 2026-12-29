//! Ferrous Native IPC envelope, WebView initialization script, and main-process bridge.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcInvokeRequest {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone)]
pub enum HostEvent {
    EvalInWebView(String),
    SetTitle(String),
    LoadUrl(String),
    Quit,
}

/// Format JS snippet delivered to the WebView to resolve or reject a pending `window.ferrous.invoke` call.
pub fn format_ipc_response_js(id: u64, result: Result<&str, &str>) -> String {
    match result {
        Ok(json_payload) => {
            let safe_json = serde_json::to_string(json_payload).unwrap_or_else(|_| "\"null\"".to_string());
            format!(
                "window.ferrous && window.ferrous.__recvResponse({id}, true, JSON.parse({safe_json}));"
            )
        }
        Err(err_msg) => {
            let safe_err = serde_json::to_string(err_msg).unwrap_or_else(|_| "\"IPC error\"".to_string());
            format!(
                "window.ferrous && window.ferrous.__recvResponse({id}, false, {safe_err});"
            )
        }
    }
}

/// Format JS snippet delivered to the WebView to dispatch a main-to-UI event.
pub fn format_ipc_event_js(event: &str, json_payload: &str) -> String {
    let ev_lit = serde_json::to_string(event).unwrap_or_else(|_| "\"\"".to_string());
    let payload_lit = serde_json::to_string(json_payload).unwrap_or_else(|_| "\"null\"".to_string());
    format!(
        "window.ferrous && window.ferrous.__recvEvent({ev_lit}, JSON.parse({payload_lit}));"
    )
}

/// Initialization script injected into every WebView before page scripts execute.
pub const FERROUS_INIT_JS: &str = r#"
(function (global) {
  if (global.ferrous) return;
  let nextId = 1;
  const pending = new Map();
  const listeners = new Map();

  global.ferrous = {
    invoke(method, payload = null) {
      const id = nextId++;
      return new Promise((resolve, reject) => {
        pending.set(id, { resolve, reject });
        const msg = JSON.stringify({ id, method: String(method), payload });
        if (global.ipc && typeof global.ipc.postMessage === "function") {
          global.ipc.postMessage(msg);
        } else {
          pending.delete(id);
          reject(new Error("Ferrous WebView IPC transport unavailable"));
        }
      });
    },
    on(event, fn) {
      if (typeof fn !== "function") return;
      const key = String(event);
      if (!listeners.has(key)) listeners.set(key, new Set());
      listeners.get(key).add(fn);
    },
    off(event, fn) {
      const key = String(event);
      const set = listeners.get(key);
      if (set) set.delete(fn);
    },
    __recvResponse(id, ok, valueOrErr) {
      const entry = pending.get(id);
      if (!entry) return;
      pending.delete(id);
      if (ok) {
        entry.resolve(valueOrErr);
      } else {
        entry.reject(new Error(String(valueOrErr)));
      }
    },
    __recvEvent(event, payload) {
      const set = listeners.get(String(event));
      if (!set) return;
      for (const fn of [...set]) {
        try {
          fn(payload);
        } catch (err) {
          console.error("ferrous event listener error:", err);
        }
      }
    },
  };
})(window);
"#;
