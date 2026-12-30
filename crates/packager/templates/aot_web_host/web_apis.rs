//! Extended native Web APIs for Ferrous AOT + FerricVM web hosts:
//! - Latin-1 `atob` / `btoa`
//! - Real `TextEncoder` / `TextDecoder` using `Uint8Array`
//! - Real `XMLHttpRequest` (Chrome 131 headers, cookies, async callbacks)
//! - Real `crypto.subtle` (SHA-256/384/512, HMAC, HKDF, AES-GCM, AES-CBC)
//! - Real `WebSocket` (TLS binary + text via `tungstenite`)
//! - Dexie-compatible in-memory `indexedDB` + `IDBKeyRange`
//! - Upgraded `fetch` (method, headers, body, status, ok, arrayBuffer)

use super::*;
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc::{self, Receiver, Sender},
};

fn is_truthy_js(v: &Value) -> bool {
    match v {
        Value::Undefined | Value::Hole | Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0 && !n.is_nan(),
        Value::Text(t) => !t.is_empty(),
        _ => true,
    }
}

const CHROME_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

// --- Binary helpers (real Uint8Array / ArrayBuffer via ferric_rt globals) ---

pub fn bytes_to_uint8_array(bytes: &[u8]) -> Value {
    let g = runtime::global_this();
    let ctor = obj_get(&g, "Uint8Array");
    if ctor.is_callable()
        && let Ok(u8a) = ctor.construct(&[Value::Number(bytes.len() as f64)])
    {
        for (i, &b) in bytes.iter().enumerate() {
            let _ = set_property(&u8a, &Value::Number(i as f64), Value::Number(f64::from(b)), false);
        }
        return u8a;
    }
    Value::array(bytes.iter().map(|&b| Value::Number(f64::from(b))).collect())
}

pub fn bytes_to_array_buffer(bytes: &[u8]) -> Value {
    let u8a = bytes_to_uint8_array(bytes);
    let buf = obj_get(&u8a, "buffer");
    if !matches!(buf, Value::Undefined | Value::Null) {
        buf
    } else {
        u8a
    }
}

pub fn value_to_bytes(v: &Value) -> Vec<u8> {
    if matches!(v, Value::Undefined | Value::Null) {
        return Vec::new();
    }
    if let Value::Text(t) = v {
        return String::from_utf16_lossy(t).into_bytes();
    }
    let byte_len = obj_get(v, "byteLength");
    let length = obj_get(v, "length");
    if !matches!(length, Value::Undefined) {
        let len = val_to_f64(&length) as usize;
        let mut out = Vec::with_capacity(len.min(16 * 1024 * 1024));
        for i in 0..len {
            let elem = obj_get(v, &i.to_string());
            out.push((val_to_f64(&elem) as i64 & 0xff) as u8);
        }
        return out;
    }
    if !matches!(byte_len, Value::Undefined) {
        let g = runtime::global_this();
        let ctor = obj_get(&g, "Uint8Array");
        if let Ok(view) = ctor.construct(&[v.clone()]) {
            let len = val_to_f64(&obj_get(&view, "length")) as usize;
            let mut out = Vec::with_capacity(len.min(16 * 1024 * 1024));
            for i in 0..len {
                out.push((val_to_f64(&obj_get(&view, &i.to_string())) as i64 & 0xff) as u8);
            }
            return out;
        }
    }
    Vec::new()
}

fn schedule_soon(cb: Value, args: Vec<Value>) {
    if !cb.is_callable() {
        return;
    }
    let id = NEXT_TIMER_ID.fetch_add(1, Ordering::Relaxed);
    HOST.with(|h| {
        h.borrow_mut().timers.push(TimerEntry {
            id,
            due: Instant::now(),
            interval: None,
            callback: cb,
            args,
        });
    });
}

fn dispatch_obj_event(obj: &Value, listeners: &Rc<RefCell<HashMap<String, Vec<Value>>>>, ev_name: &str, ev: Value) {
    let prop_name = format!("on{ev_name}");
    let handler = obj_get(obj, &prop_name);
    if handler.is_callable() {
        if let Err(e) = handler.call_with_receiver(obj.clone(), std::slice::from_ref(&ev)) {
            record_error(&format!("event:{ev_name}"), &e.to_string());
        }
    }
    let list = listeners.borrow().get(ev_name).cloned().unwrap_or_default();
    for cb in list {
        if cb.is_callable() {
            if let Err(e) = cb.call_with_receiver(obj.clone(), std::slice::from_ref(&ev)) {
                record_error(&format!("listener:{ev_name}"), &e.to_string());
            }
        }
    }
}

fn wire_event_target(obj: &Value) -> Rc<RefCell<HashMap<String, Vec<Value>>>> {
    let listeners = Rc::new(RefCell::new(HashMap::<String, Vec<Value>>::new()));
    let l1 = listeners.clone();
    obj_set(obj, "addEventListener", fn_val(move |_, _, args| {
        let t = args.first().map(val_to_string).unwrap_or_default();
        if let Some(cb) = args.get(1)
            && cb.is_callable()
        {
            l1.borrow_mut().entry(t).or_default().push(cb.clone());
        }
        Ok(Value::Undefined)
    }));
    let l2 = listeners.clone();
    obj_set(obj, "removeEventListener", fn_val(move |_, _, args| {
        let t = args.first().map(val_to_string).unwrap_or_default();
        if let Some(cb) = args.get(1)
            && let Some(list) = l2.borrow_mut().get_mut(&t)
        {
            list.retain(|x| !same_js_value(x, cb));
        }
        Ok(Value::Undefined)
    }));
    let l3 = listeners.clone();
    obj_set(obj, "dispatchEvent", fn_val(move |this, _, args| {
        let ev = args.first().cloned().unwrap_or_else(|| make_event("", false, false));
        let t = val_to_string(&obj_get(&ev, "type"));
        dispatch_obj_event(&this, &l3, &t, ev);
        Ok(Value::Bool(true))
    }));
    listeners
}

fn same_js_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Function(x), Value::Function(y)) => Rc::ptr_eq(x, y),
        (Value::Object(x), Value::Object(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

fn build_http_client() -> Result<reqwest::blocking::Client, String> {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("Accept-Language", "en-US,en;q=0.9".parse().unwrap());
    headers.insert("Sec-CH-UA", "\"Google Chrome\";v=\"131\", \"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\"".parse().unwrap());
    headers.insert("Sec-CH-UA-Mobile", "?0".parse().unwrap());
    headers.insert("Sec-CH-UA-Platform", "\"Windows\"".parse().unwrap());
    reqwest::blocking::Client::builder()
        .user_agent(CHROME_UA)
        .default_headers(headers)
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())
}

// --- WebSocket registry drained on the JS thread ---

enum WsOut {
    Text(String),
    Binary(Vec<u8>),
    Close,
}

enum WsIn {
    Open,
    Text(String),
    Binary(Vec<u8>),
    Error(String),
    Closed(u16, String),
}

struct WsHandle {
    obj: Value,
    listeners: Rc<RefCell<HashMap<String, Vec<Value>>>>,
    rx: Receiver<WsIn>,
    tx: Sender<WsOut>,
    closed: bool,
}

static NEXT_WS_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static WS_HANDLES: RefCell<Vec<(u64, WsHandle)>> = const { RefCell::new(Vec::new()) };
}

pub fn drain_websockets() {
    let events: Vec<(Value, Rc<RefCell<HashMap<String, Vec<Value>>>>, Vec<WsIn>)> = WS_HANDLES.with(|list| {
        let mut out = Vec::new();
        let mut guard = list.borrow_mut();
        for (_, h) in guard.iter_mut() {
            let mut batch = Vec::new();
            while let Ok(ev) = h.rx.try_recv() {
                let stop_after = matches!(ev, WsIn::Open);
                if matches!(ev, WsIn::Closed(_, _)) {
                    h.closed = true;
                }
                batch.push(ev);
                if stop_after {
                    break;
                }
            }
            if !batch.is_empty() {
                out.push((h.obj.clone(), h.listeners.clone(), batch));
            }
        }
        guard.retain(|(_, h)| !h.closed);
        out
    });
    for (ws, listeners, batch) in events {
        for ev in batch {
            match ev {
                WsIn::Open => {
                    obj_set(&ws, "readyState", Value::Number(1.0));
                    HOST.with(|h| h.borrow().trace_msg("websocket", "open"));
                    let e = make_event("open", false, false);
                    obj_set(&e, "target", ws.clone());
                    dispatch_obj_event(&ws, &listeners, "open", e);
                    let _ = runtime::promise::drain_jobs();
                }
                WsIn::Text(txt) => {
                    let e = make_event("message", false, false);
                    obj_set(&e, "data", js_str(&txt));
                    obj_set(&e, "target", ws.clone());
                    dispatch_obj_event(&ws, &listeners, "message", e);
                }
                WsIn::Binary(bytes) => {
                    let btype = val_to_string(&obj_get(&ws, "binaryType"));
                    let data = if btype == "uint8array" {
                        bytes_to_uint8_array(&bytes)
                    } else {
                        bytes_to_array_buffer(&bytes)
                    };
                    let hex: String = bytes.iter().take(16).map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
                    HOST.with(|h| h.borrow().trace_msg("websocket", &format!("recv binary {} bytes [{hex}]", bytes.len())));
                    let e = make_event("message", false, false);
                    obj_set(&e, "data", data);
                    obj_set(&e, "target", ws.clone());
                    dispatch_obj_event(&ws, &listeners, "message", e);
                }
                WsIn::Error(msg) => {
                    HOST.with(|h| h.borrow().trace_msg("websocket", &format!("error: {msg}")));
                    let e = make_event("error", false, false);
                    obj_set(&e, "message", js_str(&msg));
                    obj_set(&e, "target", ws.clone());
                    dispatch_obj_event(&ws, &listeners, "error", e);
                }
                WsIn::Closed(code, reason) => {
                    obj_set(&ws, "readyState", Value::Number(3.0));
                    HOST.with(|h| h.borrow().trace_msg("websocket", &format!("close code={code} reason={reason}")));
                    let e = make_event("close", false, false);
                    obj_set(&e, "code", Value::Number(f64::from(code)));
                    obj_set(&e, "reason", js_str(&reason));
                    obj_set(&e, "wasClean", Value::Bool(code == 1000));
                    obj_set(&e, "target", ws.clone());
                    dispatch_obj_event(&ws, &listeners, "close", e);
                }
            }
        }
    }
}

fn install_websocket() {
    let ws_ctor = ctor_val(|_, _, args| {
        let url_str = args.first().map(val_to_string).unwrap_or_default();
        HOST.with(|h| h.borrow().trace_msg("websocket", &format!("new WebSocket({url_str})")));
        let ws = Value::object();
        obj_set(&ws, "url", js_str(&url_str));
        obj_set(&ws, "readyState", Value::Number(0.0));
        obj_set(&ws, "binaryType", js_str("arraybuffer"));
        obj_set(&ws, "bufferedAmount", Value::Number(0.0));
        obj_set(&ws, "extensions", js_str(""));
        obj_set(&ws, "protocol", js_str(""));
        obj_set(&ws, "onopen", Value::Null);
        obj_set(&ws, "onmessage", Value::Null);
        obj_set(&ws, "onerror", Value::Null);
        obj_set(&ws, "onclose", Value::Null);
        let listeners = wire_event_target(&ws);
        let (in_tx, in_rx) = mpsc::channel::<WsIn>();
        let (out_tx, out_rx) = mpsc::channel::<WsOut>();
        let tx_send = out_tx.clone();
        obj_set(&ws, "send", fn_val(move |_, _, args| {
            if let Some(v) = args.first() {
                if let Value::Text(t) = v {
                    let s = String::from_utf16_lossy(t);
                    HOST.with(|h| h.borrow().trace_msg("websocket", &format!("send text {} bytes", s.len())));
                    let _ = tx_send.send(WsOut::Text(s));
                } else {
                    let b = value_to_bytes(v);
                    let hex: String = b.iter().take(16).map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ");
                    HOST.with(|h| h.borrow().trace_msg("websocket", &format!("send binary {} bytes [{hex}]", b.len())));
                    let _ = tx_send.send(WsOut::Binary(b));
                }
            }
            Ok(Value::Undefined)
        }));
        let tx_close = out_tx.clone();
        obj_set(&ws, "close", fn_val(move |this, _, _| {
            obj_set(&this, "readyState", Value::Number(2.0));
            let _ = tx_close.send(WsOut::Close);
            Ok(Value::Undefined)
        }));
        let ws_id = NEXT_WS_ID.fetch_add(1, Ordering::Relaxed);
        WS_HANDLES.with(|list| {
            list.borrow_mut().push((ws_id, WsHandle {
                obj: ws.clone(),
                listeners,
                rx: in_rx,
                tx: out_tx,
                closed: false,
            }));
        });
        let origin = HOST.with(|h| h.borrow().base_origin.clone());
        std::thread::spawn(move || {
            use tungstenite::client::IntoClientRequest;
            let mut req = match url_str.into_client_request() {
                Ok(r) => r,
                Err(e) => {
                    let _ = in_tx.send(WsIn::Error(e.to_string()));
                    let _ = in_tx.send(WsIn::Closed(1006, e.to_string()));
                    return;
                }
            };
            let hdrs = req.headers_mut();
            if let Ok(v) = origin.parse() {
                hdrs.insert("Origin", v);
            }
            if let Ok(v) = CHROME_UA.parse() {
                hdrs.insert("User-Agent", v);
            }
            let (mut socket, _resp) = match tungstenite::connect(req) {
                Ok(pair) => pair,
                Err(e) => {
                    let _ = in_tx.send(WsIn::Error(e.to_string()));
                    let _ = in_tx.send(WsIn::Closed(1006, e.to_string()));
                    return;
                }
            };
            let _ = match socket.get_mut() {
                tungstenite::stream::MaybeTlsStream::Plain(s) => s.set_nonblocking(true),
                tungstenite::stream::MaybeTlsStream::Rustls(s) => s.get_mut().set_nonblocking(true),
                _ => Ok(()),
            };
            let _ = in_tx.send(WsIn::Open);
            loop {
                while let Ok(cmd) = out_rx.try_recv() {
                    let res = match cmd {
                        WsOut::Text(t) => socket.send(tungstenite::Message::Text(t.into())),
                        WsOut::Binary(b) => socket.send(tungstenite::Message::Binary(b.into())),
                        WsOut::Close => {
                            let _ = socket.close(None);
                            let _ = in_tx.send(WsIn::Closed(1000, "closed".into()));
                            return;
                        }
                    };
                    if let Err(e) = res {
                        let _ = in_tx.send(WsIn::Error(e.to_string()));
                        let _ = in_tx.send(WsIn::Closed(1006, e.to_string()));
                        return;
                    }
                }
                match socket.read() {
                    Ok(tungstenite::Message::Text(t)) => {
                        let _ = in_tx.send(WsIn::Text(t.to_string()));
                    }
                    Ok(tungstenite::Message::Binary(b)) => {
                        let _ = in_tx.send(WsIn::Binary(b.to_vec()));
                    }
                    Ok(tungstenite::Message::Ping(p)) => {
                        let _ = socket.send(tungstenite::Message::Pong(p));
                    }
                    Ok(tungstenite::Message::Close(frame)) => {
                        let (code, reason) = frame
                            .map(|f| (u16::from(f.code), f.reason.to_string()))
                            .unwrap_or((1000, String::new()));
                        let _ = in_tx.send(WsIn::Closed(code, reason));
                        return;
                    }
                    Ok(_) => {}
                    Err(tungstenite::Error::Io(ref e))
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => {
                        let _ = in_tx.send(WsIn::Error(e.to_string()));
                        let _ = in_tx.send(WsIn::Closed(1006, e.to_string()));
                        return;
                    }
                }
            }
        });
        Ok(ws)
    });
    obj_set(&ws_ctor, "CONNECTING", Value::Number(0.0));
    obj_set(&ws_ctor, "OPEN", Value::Number(1.0));
    obj_set(&ws_ctor, "CLOSING", Value::Number(2.0));
    obj_set(&ws_ctor, "CLOSED", Value::Number(3.0));
    obj_set(&ws_ctor, "prototype", Value::object());
    runtime::set_global("WebSocket", ws_ctor);
}

// --- Real XMLHttpRequest ---

fn install_xhr() {
    let xhr_ctor = ctor_val(|_, _, _| {
        let xhr = Value::object();
        let method = Rc::new(RefCell::new("GET".to_string()));
        let url_r = Rc::new(RefCell::new(String::new()));
        let req_headers = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
        let resp_headers = Rc::new(RefCell::new(HashMap::<String, String>::new()));
        obj_set(&xhr, "readyState", Value::Number(0.0));
        obj_set(&xhr, "status", Value::Number(0.0));
        obj_set(&xhr, "statusText", js_str(""));
        obj_set(&xhr, "responseText", js_str(""));
        obj_set(&xhr, "response", js_str(""));
        obj_set(&xhr, "responseType", js_str(""));
        obj_set(&xhr, "responseURL", js_str(""));
        obj_set(&xhr, "withCredentials", Value::Bool(false));
        obj_set(&xhr, "timeout", Value::Number(0.0));
        obj_set(&xhr, "onreadystatechange", Value::Null);
        obj_set(&xhr, "onload", Value::Null);
        obj_set(&xhr, "onloadend", Value::Null);
        obj_set(&xhr, "onerror", Value::Null);
        obj_set(&xhr, "onabort", Value::Null);
        let listeners = wire_event_target(&xhr);
        let m_c = method.clone();
        let u_c = url_r.clone();
        let l_open = listeners.clone();
        obj_set(&xhr, "open", fn_val(move |this, _, args| {
            *m_c.borrow_mut() = args.first().map(val_to_string).unwrap_or_else(|| "GET".into()).to_ascii_uppercase();
            let raw = args.get(1).map(val_to_string).unwrap_or_default();
            *u_c.borrow_mut() = resolve_script_url(&raw);
            obj_set(&this, "readyState", Value::Number(1.0));
            dispatch_obj_event(&this, &l_open, "readystatechange", make_event("readystatechange", false, false));
            Ok(Value::Undefined)
        }));
        let h_c = req_headers.clone();
        obj_set(&xhr, "setRequestHeader", fn_val(move |_, _, args| {
            let k = args.first().map(val_to_string).unwrap_or_default();
            let v = args.get(1).map(val_to_string).unwrap_or_default();
            h_c.borrow_mut().push((k, v));
            Ok(Value::Undefined)
        }));
        obj_set(&xhr, "overrideMimeType", fn_val(|_, _, _| Ok(Value::Undefined)));
        obj_set(&xhr, "abort", fn_val(|_, _, _| Ok(Value::Undefined)));
        let rh_get = resp_headers.clone();
        obj_set(&xhr, "getResponseHeader", fn_val(move |_, _, args| {
            let k = args.first().map(val_to_string).unwrap_or_default().to_ascii_lowercase();
            Ok(rh_get.borrow().get(&k).map(|v| js_str(v)).unwrap_or(Value::Null))
        }));
        let rh_all = resp_headers.clone();
        obj_set(&xhr, "getAllResponseHeaders", fn_val(move |_, _, _| {
            let s = rh_all.borrow().iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect::<String>();
            Ok(js_str(&s))
        }));
        let m_s = method;
        let u_s = url_r;
        let h_s = req_headers;
        let rh_s = resp_headers;
        let l_s = listeners;
        obj_set(&xhr, "send", fn_val(move |this, _, args| {
            let m = m_s.borrow().clone();
            let u = u_s.borrow().clone();
            let hdrs = h_s.borrow().clone();
            let body = args.first().and_then(|v| {
                if matches!(v, Value::Undefined | Value::Null) { None } else { Some(val_to_string(v)) }
            });
            HOST.with(|h| h.borrow().trace_msg("xhr", &format!("{m} {u}")));
            let res = build_http_client().and_then(|client| {
                let mut req = match m.as_str() {
                    "POST" => client.post(&u),
                    "PUT" => client.put(&u),
                    "DELETE" => client.delete(&u),
                    "HEAD" => client.head(&u),
                    _ => client.get(&u),
                };
                for (k, v) in hdrs {
                    req = req.header(&k, &v);
                }
                if let Some(b) = body {
                    req = req.body(b);
                }
                let r = req.send().map_err(|e| e.to_string())?;
                let status = r.status().as_u16();
                let status_text = r.status().canonical_reason().unwrap_or("").to_string();
                let final_url = r.url().to_string();
                let mut map = HashMap::new();
                for (k, v) in r.headers() {
                    if let Ok(vs) = v.to_str() {
                        map.insert(k.as_str().to_ascii_lowercase(), vs.to_string());
                    }
                }
                let bytes = r.bytes().map_err(|e| e.to_string())?.to_vec();
                Ok((status, status_text, final_url, map, bytes))
            });
            let rh_c = rh_s.clone();
            let l_c = l_s.clone();
            let this_c = this.clone();
            schedule_soon(fn_val(move |_, _, _| {
                match &res {
                    Ok((status, status_text, final_url, map, bytes)) => {
                        *rh_c.borrow_mut() = map.clone();
                        obj_set(&this_c, "status", Value::Number(f64::from(*status)));
                        obj_set(&this_c, "statusText", js_str(status_text));
                        obj_set(&this_c, "responseURL", js_str(final_url));
                        let rtype = val_to_string(&obj_get(&this_c, "responseType"));
                        if rtype == "arraybuffer" {
                            let ab = bytes_to_array_buffer(bytes);
                            obj_set(&this_c, "response", ab);
                        } else {
                            let txt = String::from_utf8_lossy(bytes).to_string();
                            obj_set(&this_c, "responseText", js_str(&txt));
                            if rtype == "json" {
                                let json_obj = obj_get(&runtime::global_this(), "JSON");
                                let parsed = obj_get(&json_obj, "parse").call(&[js_str(&txt)]).unwrap_or(Value::Null);
                                obj_set(&this_c, "response", parsed);
                            } else {
                                obj_set(&this_c, "response", js_str(&txt));
                            }
                        }
                        obj_set(&this_c, "readyState", Value::Number(4.0));
                        dispatch_obj_event(&this_c, &l_c, "readystatechange", make_event("readystatechange", false, false));
                        dispatch_obj_event(&this_c, &l_c, "load", make_event("load", false, false));
                        dispatch_obj_event(&this_c, &l_c, "loadend", make_event("loadend", false, false));
                    }
                    Err(err) => {
                        HOST.with(|h| h.borrow().trace_msg("xhr-err", err));
                        obj_set(&this_c, "readyState", Value::Number(4.0));
                        dispatch_obj_event(&this_c, &l_c, "readystatechange", make_event("readystatechange", false, false));
                        dispatch_obj_event(&this_c, &l_c, "error", make_event("error", false, false));
                        dispatch_obj_event(&this_c, &l_c, "loadend", make_event("loadend", false, false));
                    }
                }
                Ok(Value::Undefined)
            }), Vec::new());
            Ok(Value::Undefined)
        }));
        Ok(xhr)
    });
    obj_set(&xhr_ctor, "UNSENT", Value::Number(0.0));
    obj_set(&xhr_ctor, "OPENED", Value::Number(1.0));
    obj_set(&xhr_ctor, "HEADERS_RECEIVED", Value::Number(2.0));
    obj_set(&xhr_ctor, "LOADING", Value::Number(3.0));
    obj_set(&xhr_ctor, "DONE", Value::Number(4.0));
    obj_set(&xhr_ctor, "prototype", Value::object());
    runtime::set_global("XMLHttpRequest", xhr_ctor);
}

// --- Real crypto.subtle ---

fn alg_name(v: &Value) -> String {
    if let Value::Text(t) = v {
        String::from_utf16_lossy(t).to_ascii_uppercase()
    } else {
        val_to_string(&obj_get(v, "name")).to_ascii_uppercase()
    }
}

fn hash_name(alg: &Value) -> String {
    let h = obj_get(alg, "hash");
    if matches!(h, Value::Undefined | Value::Null) {
        alg_name(alg)
    } else {
        alg_name(&h)
    }
}

fn make_crypto_key(raw: Vec<u8>, alg_obj: Value, extractable: bool, usages: Value, key_type: &str) -> Value {
    let k = Value::object();
    obj_set(&k, "type", js_str(key_type));
    obj_set(&k, "extractable", Value::Bool(extractable));
    obj_set(&k, "algorithm", alg_obj);
    obj_set(&k, "usages", usages);
    obj_set(&k, "_raw", bytes_to_uint8_array(&raw));
    k
}

fn sha_digest(hash: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    use sha2::{Digest, Sha256, Sha384, Sha512};
    match hash {
        "SHA-256" => Ok(Sha256::digest(data).to_vec()),
        "SHA-384" => Ok(Sha384::digest(data).to_vec()),
        "SHA-512" => Ok(Sha512::digest(data).to_vec()),
        other => Err(format!("unsupported digest hash: {other}")),
    }
}

fn hmac_sign(hash: &str, key: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    use hmac::{Hmac, Mac};
    use sha2::{Sha256, Sha384, Sha512};
    match hash {
        "SHA-256" => {
            let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).map_err(|e| e.to_string())?;
            mac.update(data);
            Ok(mac.finalize().into_bytes().to_vec())
        }
        "SHA-384" => {
            let mut mac = <Hmac<Sha384> as Mac>::new_from_slice(key).map_err(|e| e.to_string())?;
            mac.update(data);
            Ok(mac.finalize().into_bytes().to_vec())
        }
        "SHA-512" => {
            let mut mac = <Hmac<Sha512> as Mac>::new_from_slice(key).map_err(|e| e.to_string())?;
            mac.update(data);
            Ok(mac.finalize().into_bytes().to_vec())
        }
        other => Err(format!("unsupported HMAC hash: {other}")),
    }
}

fn hkdf_derive(hash: &str, ikm: &[u8], salt: &[u8], info: &[u8], len: usize) -> Result<Vec<u8>, String> {
    use hkdf::Hkdf;
    use sha2::{Sha256, Sha384, Sha512};
    let mut okm = vec![0u8; len];
    match hash {
        "SHA-256" => Hkdf::<Sha256>::new(Some(salt), ikm).expand(info, &mut okm).map_err(|e| e.to_string())?,
        "SHA-384" => Hkdf::<Sha384>::new(Some(salt), ikm).expand(info, &mut okm).map_err(|e| e.to_string())?,
        "SHA-512" => Hkdf::<Sha512>::new(Some(salt), ikm).expand(info, &mut okm).map_err(|e| e.to_string())?,
        other => return Err(format!("unsupported HKDF hash: {other}")),
    }
    Ok(okm)
}

fn aes_gcm_crypt(encrypt: bool, key: &[u8], iv: &[u8], aad: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    use aes_gcm::{Aes128Gcm, Aes256Gcm, KeyInit, aead::{Aead, Payload}};
    use aes_gcm::aead::generic_array::GenericArray;
    if iv.len() != 12 {
        return Err(format!("AES-GCM expects 12-byte IV, got {}", iv.len()));
    }
    let nonce = GenericArray::from_slice(iv);
    let payload = Payload { msg: data, aad };
    match key.len() {
        16 => {
            let c = Aes128Gcm::new(GenericArray::from_slice(key));
            if encrypt { c.encrypt(nonce, payload) } else { c.decrypt(nonce, payload) }
                .map_err(|_| "AES-GCM failed".into())
        }
        32 => {
            let c = Aes256Gcm::new(GenericArray::from_slice(key));
            if encrypt { c.encrypt(nonce, payload) } else { c.decrypt(nonce, payload) }
                .map_err(|_| "AES-GCM failed".into())
        }
        n => Err(format!("unsupported AES-GCM key len: {n}")),
    }
}

fn aes_cbc_crypt(encrypt: bool, key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
    type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;
    type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;
    type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;
    type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;
    if iv.len() != 16 {
        return Err(format!("AES-CBC expects 16-byte IV, got {}", iv.len()));
    }
    match (encrypt, key.len()) {
        (true, 16) => Ok(Aes128CbcEnc::new(key.into(), iv.into()).encrypt_padded_vec_mut::<Pkcs7>(data)),
        (false, 16) => Aes128CbcDec::new(key.into(), iv.into()).decrypt_padded_vec_mut::<Pkcs7>(data).map_err(|e| e.to_string()),
        (true, 32) => Ok(Aes256CbcEnc::new(key.into(), iv.into()).encrypt_padded_vec_mut::<Pkcs7>(data)),
        (false, 32) => Aes256CbcDec::new(key.into(), iv.into()).decrypt_padded_vec_mut::<Pkcs7>(data).map_err(|e| e.to_string()),
        (_, n) => Err(format!("unsupported AES-CBC key len: {n}")),
    }
}

fn aes_ctr_crypt(key: &[u8], counter: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    use ctr::cipher::{KeyIvInit, StreamCipher};
    type Aes128Ctr = ctr::Ctr128BE<aes::Aes128>;
    type Aes256Ctr = ctr::Ctr128BE<aes::Aes256>;
    if counter.len() != 16 {
        return Err(format!("AES-CTR expects 16-byte counter, got {}", counter.len()));
    }
    let mut buf = data.to_vec();
    match key.len() {
        16 => {
            Aes128Ctr::new(key.into(), counter.into()).apply_keystream(&mut buf);
            Ok(buf)
        }
        32 => {
            Aes256Ctr::new(key.into(), counter.into()).apply_keystream(&mut buf);
            Ok(buf)
        }
        n => Err(format!("unsupported AES-CTR key len: {n}")),
    }
}

fn dom_crypto_err(name: &str, msg: String) -> runtime::JsError {
    let e = Value::error("Error", msg);
    obj_set(&e, "name", js_str(name));
    runtime::JsError::Thrown(e)
}

fn install_crypto() {
    let crypto_obj = Value::object();
    obj_set(&crypto_obj, "getRandomValues", fn_val(|_, _, args| {
        let arr = args.first().cloned().unwrap_or(Value::Undefined);
        let len = val_to_f64(&obj_get(&arr, "length")) as usize;
        if len > 0 && len <= 65536 {
            let mut buf = vec![0u8; len];
            let _ = getrandom::getrandom(&mut buf);
            for (i, &b) in buf.iter().enumerate() {
                let _ = set_property(&arr, &Value::Number(i as f64), Value::Number(f64::from(b)), false);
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

    let subtle = Value::object();
    obj_set(&subtle, "digest", fn_val(|_, _, args| {
        let alg = args.first().cloned().unwrap_or(Value::Undefined);
        let data = args.get(1).map(value_to_bytes).unwrap_or_default();
        let h = alg_name(&alg);
        Ok(runtime::promise::spawn(async move {
            let out = sha_digest(&h, &data).map_err(|e| dom_crypto_err("NotSupportedError", e))?;
            Ok(bytes_to_array_buffer(&out))
        }))
    }));
    obj_set(&subtle, "importKey", fn_val(|_, _, args| {
        let fmt = args.first().map(val_to_string).unwrap_or_default();
        let raw = args.get(1).map(value_to_bytes).unwrap_or_default();
        let alg = args.get(2).cloned().unwrap_or_else(Value::object);
        let extractable = args.get(3).is_some_and(is_truthy_js);
        let usages = args.get(4).cloned().unwrap_or_else(|| Value::array(vec![]));
        let alg_obj = if matches!(alg, Value::Text(_)) {
            let o = Value::object();
            obj_set(&o, "name", alg.clone());
            o
        } else {
            alg
        };
        let an = alg_name(&alg_obj);
        let key_bytes = if an == "X25519" && fmt.eq_ignore_ascii_case("pkcs8") && raw.len() >= 32 {
            raw[raw.len() - 32..].to_vec()
        } else {
            raw
        };
        let key_type = if an == "X25519" {
            if fmt.eq_ignore_ascii_case("pkcs8") { "private" } else { "public" }
        } else {
            "secret"
        };
        HOST.with(|h| h.borrow().trace_msg("subtle", &format!("importKey fmt={fmt} alg={an} len={}", key_bytes.len())));
        Ok(runtime::promise::spawn(async move {
            Ok(make_crypto_key(key_bytes, alg_obj, extractable, usages, key_type))
        }))
    }));
    obj_set(&subtle, "exportKey", fn_val(|_, _, args| {
        let key = args.get(1).cloned().unwrap_or(Value::Undefined);
        let raw = value_to_bytes(&obj_get(&key, "_raw"));
        Ok(runtime::promise::spawn(async move {
            Ok(bytes_to_array_buffer(&raw))
        }))
    }));
    obj_set(&subtle, "generateKey", fn_val(|_, _, args| {
        let alg = args.first().cloned().unwrap_or_else(Value::object);
        let extractable = args.get(1).is_some_and(is_truthy_js);
        let usages = args.get(2).cloned().unwrap_or_else(|| Value::array(vec![]));
        let name = alg_name(&alg);
        let len_bits = val_to_f64(&obj_get(&alg, "length")) as usize;
        let byte_len = if len_bits > 0 { len_bits / 8 } else { 32 };
        HOST.with(|h| h.borrow().trace_msg("subtle", &format!("generateKey alg={name} bits={}", byte_len * 8)));
        Ok(runtime::promise::spawn(async move {
            let mut raw = vec![0u8; byte_len];
            let _ = getrandom::getrandom(&mut raw);
            Ok(make_crypto_key(raw, alg, extractable, usages, "secret"))
        }))
    }));
    obj_set(&subtle, "sign", fn_val(|_, _, args| {
        let alg = args.first().cloned().unwrap_or(Value::Undefined);
        let key = args.get(1).cloned().unwrap_or(Value::Undefined);
        let data = args.get(2).map(value_to_bytes).unwrap_or_default();
        let key_alg = obj_get(&key, "algorithm");
        let h = hash_name(&key_alg);
        let h = if h.is_empty() || h == "HMAC" { hash_name(&alg) } else { h };
        let raw_key = value_to_bytes(&obj_get(&key, "_raw"));
        Ok(runtime::promise::spawn(async move {
            let out = hmac_sign(&h, &raw_key, &data).map_err(|e| dom_crypto_err("OperationError", e))?;
            Ok(bytes_to_array_buffer(&out))
        }))
    }));
    obj_set(&subtle, "verify", fn_val(|_, _, args| {
        let alg = args.first().cloned().unwrap_or(Value::Undefined);
        let key = args.get(1).cloned().unwrap_or(Value::Undefined);
        let sig = args.get(2).map(value_to_bytes).unwrap_or_default();
        let data = args.get(3).map(value_to_bytes).unwrap_or_default();
        let key_alg = obj_get(&key, "algorithm");
        let h = hash_name(&key_alg);
        let h = if h.is_empty() || h == "HMAC" { hash_name(&alg) } else { h };
        let raw_key = value_to_bytes(&obj_get(&key, "_raw"));
        Ok(runtime::promise::spawn(async move {
            let expected = hmac_sign(&h, &raw_key, &data).map_err(|e| dom_crypto_err("OperationError", e))?;
            Ok(Value::Bool(expected == sig))
        }))
    }));
    obj_set(&subtle, "encrypt", fn_val(|_, _, args| {
        let alg = args.first().cloned().unwrap_or(Value::Undefined);
        let key = args.get(1).cloned().unwrap_or(Value::Undefined);
        let data = args.get(2).map(value_to_bytes).unwrap_or_default();
        let name = alg_name(&alg);
        let iv = value_to_bytes(&obj_get(&alg, "iv"));
        let counter = value_to_bytes(&obj_get(&alg, "counter"));
        let aad = value_to_bytes(&obj_get(&alg, "additionalData"));
        let raw_key = value_to_bytes(&obj_get(&key, "_raw"));
        Ok(runtime::promise::spawn(async move {
            let out = match name.as_str() {
                "AES-GCM" => aes_gcm_crypt(true, &raw_key, &iv, &aad, &data),
                "AES-CBC" => aes_cbc_crypt(true, &raw_key, &iv, &data),
                "AES-CTR" => aes_ctr_crypt(&raw_key, &counter, &data),
                other => Err(format!("unsupported encrypt alg: {other}")),
            }
            .map_err(|e| dom_crypto_err("OperationError", e))?;
            Ok(bytes_to_array_buffer(&out))
        }))
    }));
    obj_set(&subtle, "decrypt", fn_val(|_, _, args| {
        let alg = args.first().cloned().unwrap_or(Value::Undefined);
        let key = args.get(1).cloned().unwrap_or(Value::Undefined);
        let data = args.get(2).map(value_to_bytes).unwrap_or_default();
        let name = alg_name(&alg);
        let iv = value_to_bytes(&obj_get(&alg, "iv"));
        let counter = value_to_bytes(&obj_get(&alg, "counter"));
        let aad = value_to_bytes(&obj_get(&alg, "additionalData"));
        let raw_key = value_to_bytes(&obj_get(&key, "_raw"));
        Ok(runtime::promise::spawn(async move {
            let out = match name.as_str() {
                "AES-GCM" => aes_gcm_crypt(false, &raw_key, &iv, &aad, &data),
                "AES-CBC" => aes_cbc_crypt(false, &raw_key, &iv, &data),
                "AES-CTR" => aes_ctr_crypt(&raw_key, &counter, &data),
                other => Err(format!("unsupported decrypt alg: {other}")),
            }
            .map_err(|e| dom_crypto_err("OperationError", e))?;
            Ok(bytes_to_array_buffer(&out))
        }))
    }));
    obj_set(&subtle, "deriveBits", fn_val(|_, _, args| {
        let alg = args.first().cloned().unwrap_or(Value::Undefined);
        let base_key = args.get(1).cloned().unwrap_or(Value::Undefined);
        let bits = args.get(2).map(val_to_f64).unwrap_or(256.0) as usize;
        let name = alg_name(&alg);
        let h = hash_name(&alg);
        let salt = value_to_bytes(&obj_get(&alg, "salt"));
        let info = value_to_bytes(&obj_get(&alg, "info"));
        let pub_bytes = value_to_bytes(&obj_get(&obj_get(&alg, "public"), "_raw"));
        let ikm = value_to_bytes(&obj_get(&base_key, "_raw"));
        Ok(runtime::promise::spawn(async move {
            let out = match name.as_str() {
                "HKDF" => hkdf_derive(&h, &ikm, &salt, &info, bits / 8),
                "X25519" => {
                    if ikm.len() != 32 || pub_bytes.len() != 32 {
                        Err(format!("X25519 expects 32-byte keys, got {} and {}", ikm.len(), pub_bytes.len()))
                    } else {
                        let mut sk = [0u8; 32];
                        let mut pk = [0u8; 32];
                        sk.copy_from_slice(&ikm);
                        pk.copy_from_slice(&pub_bytes);
                        let secret = x25519_dalek::StaticSecret::from(sk);
                        let public = x25519_dalek::PublicKey::from(pk);
                        let shared = secret.diffie_hellman(&public);
                        let len = (bits / 8).min(32);
                        Ok(shared.as_bytes()[..len].to_vec())
                    }
                }
                other => Err(format!("unsupported deriveBits alg: {other}")),
            }
            .map_err(|e| dom_crypto_err("OperationError", e))?;
            Ok(bytes_to_array_buffer(&out))
        }))
    }));
    obj_set(&subtle, "deriveKey", fn_val(|_, _, args| {
        let alg = args.first().cloned().unwrap_or(Value::Undefined);
        let base_key = args.get(1).cloned().unwrap_or(Value::Undefined);
        let derived_alg = args.get(2).cloned().unwrap_or_else(Value::object);
        let extractable = args.get(3).is_some_and(is_truthy_js);
        let usages = args.get(4).cloned().unwrap_or_else(|| Value::array(vec![]));
        let name = alg_name(&alg);
        let h = hash_name(&alg);
        let salt = value_to_bytes(&obj_get(&alg, "salt"));
        let info = value_to_bytes(&obj_get(&alg, "info"));
        let ikm = value_to_bytes(&obj_get(&base_key, "_raw"));
        let len_bits = val_to_f64(&obj_get(&derived_alg, "length")) as usize;
        let byte_len = if len_bits > 0 { len_bits / 8 } else { 32 };
        Ok(runtime::promise::spawn(async move {
            let out = match name.as_str() {
                "HKDF" => hkdf_derive(&h, &ikm, &salt, &info, byte_len),
                other => Err(format!("unsupported deriveKey alg: {other}")),
            }
            .map_err(|e| dom_crypto_err("OperationError", e))?;
            Ok(make_crypto_key(out, derived_alg, extractable, usages, "secret"))
        }))
    }));
    obj_set(&crypto_obj, "subtle", subtle);
    runtime::set_global("crypto", crypto_obj);
}

// --- Dexie-compatible in-memory indexedDB ---

#[derive(Clone)]
struct IdbIndexMeta {
    name: String,
    key_path: String,
    unique: bool,
    multi_entry: bool,
}

#[derive(Clone)]
struct IdbStoreState {
    key_path: Option<String>,
    auto_inc: bool,
    next_key: u64,
    records: Vec<(String, Value, Value)>, // (sort_key, raw_key, val)
    indexes: Vec<IdbIndexMeta>,
}

struct IdbDbState {
    version: u64,
    stores: HashMap<String, IdbStoreState>,
}

thread_local! {
    static IDB_DBS: RefCell<HashMap<String, IdbDbState>> = RefCell::new(HashMap::new());
}

fn idb_key_str(v: &Value) -> String {
    match v {
        Value::Number(n) => format!("n:{:020.4}", n + 1_000_000_000_000.0),
        Value::Text(t) => format!("s:{}", String::from_utf16_lossy(t)),
        _ => format!("x:{}", val_to_string(v)),
    }
}

fn make_idb_request(result: Value) -> (Value, Rc<RefCell<HashMap<String, Vec<Value>>>>) {
    let req = Value::object();
    obj_set(&req, "result", result);
    obj_set(&req, "error", Value::Null);
    obj_set(&req, "readyState", js_str("pending"));
    obj_set(&req, "onsuccess", Value::Null);
    obj_set(&req, "onerror", Value::Null);
    let l = wire_event_target(&req);
    (req, l)
}

struct IdbTxState {
    pending: usize,
    closed: bool,
    generation: u64,
    tx: Value,
    listeners: Rc<RefCell<HashMap<String, Vec<Value>>>>,
}

fn schedule_tx_complete_check(state: Rc<RefCell<IdbTxState>>, delay_ms: u64) {
    let generation = {
        let s = state.borrow();
        if s.closed {
            return;
        }
        s.generation
    };
    let id = NEXT_TIMER_ID.fetch_add(1, Ordering::Relaxed);
    HOST.with(|h| {
        h.borrow_mut().timers.push(TimerEntry {
            id,
            due: Instant::now() + Duration::from_millis(delay_ms),
            interval: None,
            callback: fn_val(move |_, _, _| {
                let fire = {
                    let mut s = state.borrow_mut();
                    if !s.closed && s.pending == 0 && s.generation == generation {
                        s.closed = true;
                        Some((s.tx.clone(), s.listeners.clone()))
                    } else {
                        None
                    }
                };
                if let Some((tx, l)) = fire {
                    dispatch_obj_event(&tx, &l, "complete", make_event("complete", false, false));
                }
                Ok(Value::Undefined)
            }),
            args: Vec::new(),
        });
    });
}

fn finish_idb_request(req: Value, l: Rc<RefCell<HashMap<String, Vec<Value>>>>, result: Value) {
    finish_idb_request_tx(req, l, result, None);
}

fn finish_idb_request_tx(
    req: Value,
    l: Rc<RefCell<HashMap<String, Vec<Value>>>>,
    result: Value,
    tx_state: Option<Rc<RefCell<IdbTxState>>>,
) {
    if let Some(ref ts) = tx_state {
        let mut s = ts.borrow_mut();
        s.pending += 1;
        s.generation += 1;
    }
    schedule_soon(fn_val(move |_, _, _| {
        obj_set(&req, "result", result.clone());
        obj_set(&req, "readyState", js_str("done"));
        let ev = make_event("success", false, false);
        obj_set(&ev, "target", req.clone());
        dispatch_obj_event(&req, &l, "success", ev);
        let _ = runtime::promise::drain_jobs();
        if let Some(ref ts) = tx_state {
            let should_check = {
                let mut s = ts.borrow_mut();
                s.pending = s.pending.saturating_sub(1);
                s.generation += 1;
                s.pending == 0 && !s.closed
            };
            if should_check {
                schedule_tx_complete_check(ts.clone(), 80);
            }
        }
        Ok(Value::Undefined)
    }), Vec::new());
}

fn make_store_names_list(names: Vec<String>) -> Value {
    let arr = Value::array(names.iter().map(|n| js_str(n)).collect());
    let ns = names.clone();
    obj_set(&arr, "contains", fn_val(move |_, _, args| {
        let q = args.first().map(val_to_string).unwrap_or_default();
        Ok(Value::Bool(ns.contains(&q)))
    }));
    let ns2 = names;
    obj_set(&arr, "item", fn_val(move |_, _, args| {
        let i = args.first().map(val_to_f64).unwrap_or(0.0) as usize;
        Ok(ns2.get(i).map(|s| js_str(s)).unwrap_or(Value::Null))
    }));
    arr
}

fn make_idb_store(db_name: String, store_name: String) -> Value {
    make_idb_store_tx(db_name, store_name, None)
}

fn make_idb_store_tx(db_name: String, store_name: String, tx_state: Option<Rc<RefCell<IdbTxState>>>) -> Value {
    let os = Value::object();
    obj_set(&os, "name", js_str(&store_name));
    let (kp, ai, idx_names) = IDB_DBS.with(|dbs| {
        dbs.borrow()
            .get(&db_name)
            .and_then(|d| d.stores.get(&store_name))
            .map(|s| (s.key_path.clone(), s.auto_inc, s.indexes.iter().map(|i| i.name.clone()).collect()))
            .unwrap_or((None, false, Vec::new()))
    });
    obj_set(&os, "keyPath", kp.map(|s| js_str(&s)).unwrap_or(Value::Null));
    obj_set(&os, "autoIncrement", Value::Bool(ai));
    obj_set(&os, "indexNames", make_store_names_list(idx_names));
    let db1 = db_name.clone();
    let st1 = store_name.clone();
    obj_set(&os, "createIndex", fn_val(move |this, _, args| {
        let iname = args.first().map(val_to_string).unwrap_or_default();
        let kp_s = args.get(1).map(val_to_string).unwrap_or_default();
        let opts = args.get(2).cloned().unwrap_or(Value::Undefined);
        let uniq = is_truthy_js(&obj_get(&opts, "unique"));
        let me = is_truthy_js(&obj_get(&opts, "multiEntry"));
        let names = IDB_DBS.with(|dbs| {
            let mut g = dbs.borrow_mut();
            if let Some(s) = g.get_mut(&db1).and_then(|d| d.stores.get_mut(&st1)) {
                if !s.indexes.iter().any(|x| x.name == iname) {
                    s.indexes.push(IdbIndexMeta { name: iname.clone(), key_path: kp_s.clone(), unique: uniq, multi_entry: me });
                }
                s.indexes.iter().map(|x| x.name.clone()).collect::<Vec<_>>()
            } else {
                Vec::new()
            }
        });
        obj_set(&this, "indexNames", make_store_names_list(names));
        let idx = Value::object();
        obj_set(&idx, "name", js_str(&iname));
        obj_set(&idx, "keyPath", js_str(&kp_s));
        obj_set(&idx, "unique", Value::Bool(uniq));
        obj_set(&idx, "multiEntry", Value::Bool(me));
        obj_set(&idx, "objectStore", this);
        Ok(idx)
    }));
    let db_di = db_name.clone();
    let st_di = store_name.clone();
    obj_set(&os, "deleteIndex", fn_val(move |this, _, args| {
        let iname = args.first().map(val_to_string).unwrap_or_default();
        let names = IDB_DBS.with(|dbs| {
            let mut g = dbs.borrow_mut();
            if let Some(s) = g.get_mut(&db_di).and_then(|d| d.stores.get_mut(&st_di)) {
                s.indexes.retain(|x| x.name != iname);
                s.indexes.iter().map(|x| x.name.clone()).collect::<Vec<_>>()
            } else {
                Vec::new()
            }
        });
        obj_set(&this, "indexNames", make_store_names_list(names));
        Ok(Value::Undefined)
    }));
    let db2 = db_name.clone();
    let st2 = store_name.clone();
    let ts_idx = tx_state.clone();
    obj_set(&os, "index", fn_val(move |this, _, args| {
        let iname = args.first().map(val_to_string).unwrap_or_default();
        let meta = IDB_DBS.with(|dbs| {
            dbs.borrow().get(&db2).and_then(|d| d.stores.get(&st2))
                .and_then(|s| s.indexes.iter().find(|x| x.name == iname).cloned())
        }).unwrap_or(IdbIndexMeta { name: iname.clone(), key_path: String::new(), unique: false, multi_entry: false });
        let idx = Value::object();
        obj_set(&idx, "name", js_str(&meta.name));
        obj_set(&idx, "keyPath", js_str(&meta.key_path));
        obj_set(&idx, "unique", Value::Bool(meta.unique));
        obj_set(&idx, "multiEntry", Value::Bool(meta.multi_entry));
        obj_set(&idx, "objectStore", this);
        let dbi = db2.clone();
        let sti = st2.clone();
        let tsi = ts_idx.clone();
        obj_set(&idx, "getAll", fn_val(move |_, _, _| {
            let vals: Vec<Value> = IDB_DBS.with(|dbs| {
                dbs.borrow().get(&dbi).and_then(|d| d.stores.get(&sti))
                    .map(|s| s.records.iter().map(|(_, _, v)| v.clone()).collect())
                    .unwrap_or_default()
            });
            let (req, l) = make_idb_request(Value::Undefined);
            finish_idb_request_tx(req.clone(), l, Value::array(vals), tsi.clone());
            Ok(req)
        }));
        let dbi_k = db2.clone();
        let sti_k = st2.clone();
        let tsik = ts_idx.clone();
        obj_set(&idx, "getAllKeys", fn_val(move |_, _, _| {
            let ks: Vec<Value> = IDB_DBS.with(|dbs| {
                dbs.borrow().get(&dbi_k).and_then(|d| d.stores.get(&sti_k))
                    .map(|s| s.records.iter().map(|(_, k, _)| k.clone()).collect())
                    .unwrap_or_default()
            });
            let (req, l) = make_idb_request(Value::Undefined);
            finish_idb_request_tx(req.clone(), l, Value::array(ks), tsik.clone());
            Ok(req)
        }));
        let tsig = ts_idx.clone();
        obj_set(&idx, "get", fn_val(move |_, _, _| {
            let (req, l) = make_idb_request(Value::Undefined);
            finish_idb_request_tx(req.clone(), l, Value::Undefined, tsig.clone());
            Ok(req)
        }));
        let tsigk = ts_idx.clone();
        obj_set(&idx, "getKey", fn_val(move |_, _, _| {
            let (req, l) = make_idb_request(Value::Undefined);
            finish_idb_request_tx(req.clone(), l, Value::Undefined, tsigk.clone());
            Ok(req)
        }));
        let dbi_c = db2.clone();
        let sti_c = st2.clone();
        let tsic = ts_idx.clone();
        obj_set(&idx, "count", fn_val(move |_, _, _| {
            let n = IDB_DBS.with(|dbs| {
                dbs.borrow().get(&dbi_c).and_then(|d| d.stores.get(&sti_c)).map(|s| s.records.len()).unwrap_or(0)
            });
            let (req, l) = make_idb_request(Value::Undefined);
            finish_idb_request_tx(req.clone(), l, Value::Number(n as f64), tsic.clone());
            Ok(req)
        }));
        let tsioc = ts_idx.clone();
        obj_set(&idx, "openCursor", fn_val(move |_, _, _| {
            let (req, l) = make_idb_request(Value::Null);
            finish_idb_request_tx(req.clone(), l, Value::Null, tsioc.clone());
            Ok(req)
        }));
        let tsiokc = ts_idx.clone();
        obj_set(&idx, "openKeyCursor", fn_val(move |_, _, _| {
            let (req, l) = make_idb_request(Value::Null);
            finish_idb_request_tx(req.clone(), l, Value::Null, tsiokc.clone());
            Ok(req)
        }));
        Ok(idx)
    }));
    let db_put = db_name.clone();
    let st_put = store_name.clone();
    let ts_put = tx_state.clone();
    obj_set(&os, "put", fn_val(move |_, _, args| {
        let val = args.first().cloned().unwrap_or(Value::Undefined);
        let explicit_key = args.get(1).cloned();
        let out_key = IDB_DBS.with(|dbs| {
            let mut g = dbs.borrow_mut();
            let Some(s) = g.get_mut(&db_put).and_then(|d| d.stores.get_mut(&st_put)) else {
                return Value::Undefined;
            };
            let k_val = if let Some(ek) = explicit_key {
                ek
            } else if let Some(kp) = &s.key_path {
                let existing = obj_get(&val, kp);
                if !matches!(existing, Value::Undefined | Value::Null) {
                    existing
                } else {
                    let nk = s.next_key;
                    s.next_key += 1;
                    obj_set(&val, kp, Value::Number(nk as f64));
                    Value::Number(nk as f64)
                }
            } else {
                let nk = s.next_key;
                s.next_key += 1;
                Value::Number(nk as f64)
            };
            let ks = idb_key_str(&k_val);
            if let Some(pos) = s.records.iter().position(|(k, _, _)| *k == ks) {
                s.records[pos].1 = k_val.clone();
                s.records[pos].2 = val;
            } else {
                s.records.push((ks, k_val.clone(), val));
                s.records.sort_by(|a, b| a.0.cmp(&b.0));
            }
            k_val
        });
        let (req, l) = make_idb_request(Value::Undefined);
        finish_idb_request_tx(req.clone(), l, out_key, ts_put.clone());
        Ok(req)
    }));
    let db_add = db_name.clone();
    let st_add = store_name.clone();
    let ts_add = tx_state.clone();
    obj_set(&os, "add", fn_val(move |_, _, args| {
        let val = args.first().cloned().unwrap_or(Value::Undefined);
        let explicit_key = args.get(1).cloned();
        let out_key = IDB_DBS.with(|dbs| {
            let mut g = dbs.borrow_mut();
            let Some(s) = g.get_mut(&db_add).and_then(|d| d.stores.get_mut(&st_add)) else {
                return Value::Undefined;
            };
            let k_val = if let Some(ek) = explicit_key {
                ek
            } else if let Some(kp) = &s.key_path {
                let existing = obj_get(&val, kp);
                if !matches!(existing, Value::Undefined | Value::Null) {
                    existing
                } else {
                    let nk = s.next_key;
                    s.next_key += 1;
                    obj_set(&val, kp, Value::Number(nk as f64));
                    Value::Number(nk as f64)
                }
            } else {
                let nk = s.next_key;
                s.next_key += 1;
                Value::Number(nk as f64)
            };
            let ks = idb_key_str(&k_val);
            s.records.push((ks, k_val.clone(), val));
            s.records.sort_by(|a, b| a.0.cmp(&b.0));
            k_val
        });
        let (req, l) = make_idb_request(Value::Undefined);
        finish_idb_request_tx(req.clone(), l, out_key, ts_add.clone());
        Ok(req)
    }));
    let db_get = db_name.clone();
    let st_get = store_name.clone();
    let ts_get = tx_state.clone();
    obj_set(&os, "get", fn_val(move |_, _, args| {
        let kv = args.first().cloned().unwrap_or(Value::Undefined);
        let ks = idb_key_str(&kv);
        let found = IDB_DBS.with(|dbs| {
            dbs.borrow().get(&db_get).and_then(|d| d.stores.get(&st_get))
                .and_then(|s| s.records.iter().find(|(k, _, _)| *k == ks).map(|(_, _, v)| v.clone()))
                .unwrap_or(Value::Undefined)
        });
        let (req, l) = make_idb_request(Value::Undefined);
        finish_idb_request_tx(req.clone(), l, found, ts_get.clone());
        Ok(req)
    }));
    let db_del = db_name.clone();
    let st_del = store_name.clone();
    let ts_del = tx_state.clone();
    obj_set(&os, "delete", fn_val(move |_, _, args| {
        let kv = args.first().cloned().unwrap_or(Value::Undefined);
        let ks = idb_key_str(&kv);
        IDB_DBS.with(|dbs| {
            if let Some(s) = dbs.borrow_mut().get_mut(&db_del).and_then(|d| d.stores.get_mut(&st_del)) {
                s.records.retain(|(k, _, _)| *k != ks);
            }
        });
        let (req, l) = make_idb_request(Value::Undefined);
        finish_idb_request_tx(req.clone(), l, Value::Undefined, ts_del.clone());
        Ok(req)
    }));
    let db_all = db_name.clone();
    let st_all = store_name.clone();
    let ts_all = tx_state.clone();
    obj_set(&os, "getAll", fn_val(move |_, _, _| {
        let vals: Vec<Value> = IDB_DBS.with(|dbs| {
            dbs.borrow().get(&db_all).and_then(|d| d.stores.get(&st_all))
                .map(|s| s.records.iter().map(|(_, _, v)| v.clone()).collect())
                .unwrap_or_default()
        });
        let (req, l) = make_idb_request(Value::Undefined);
        finish_idb_request_tx(req.clone(), l, Value::array(vals), ts_all.clone());
        Ok(req)
    }));
    let db_clr = db_name.clone();
    let st_clr = store_name.clone();
    let ts_clr = tx_state.clone();
    obj_set(&os, "clear", fn_val(move |_, _, _| {
        IDB_DBS.with(|dbs| {
            if let Some(s) = dbs.borrow_mut().get_mut(&db_clr).and_then(|d| d.stores.get_mut(&st_clr)) {
                s.records.clear();
            }
        });
        let (req, l) = make_idb_request(Value::Undefined);
        finish_idb_request_tx(req.clone(), l, Value::Undefined, ts_clr.clone());
        Ok(req)
    }));
    let db_cnt = db_name.clone();
    let st_cnt = store_name.clone();
    let ts_cnt = tx_state.clone();
    obj_set(&os, "count", fn_val(move |_, _, _| {
        let n = IDB_DBS.with(|dbs| {
            dbs.borrow().get(&db_cnt).and_then(|d| d.stores.get(&st_cnt))
                .map(|s| s.records.len())
                .unwrap_or(0)
        });
        let (req, l) = make_idb_request(Value::Undefined);
        finish_idb_request_tx(req.clone(), l, Value::Number(n as f64), ts_cnt.clone());
        Ok(req)
    }));
    let ts_oc = tx_state.clone();
    obj_set(&os, "openCursor", fn_val(move |_, _, _| {
        let (req, l) = make_idb_request(Value::Null);
        finish_idb_request_tx(req.clone(), l, Value::Null, ts_oc.clone());
        Ok(req)
    }));
    let ts_okc = tx_state.clone();
    obj_set(&os, "openKeyCursor", fn_val(move |_, _, _| {
        let (req, l) = make_idb_request(Value::Null);
        finish_idb_request_tx(req.clone(), l, Value::Null, ts_okc.clone());
        Ok(req)
    }));
    let db_ak = db_name.clone();
    let st_ak = store_name.clone();
    let ts_ak = tx_state.clone();
    obj_set(&os, "getAllKeys", fn_val(move |_, _, _| {
        let ks: Vec<Value> = IDB_DBS.with(|dbs| {
            dbs.borrow().get(&db_ak).and_then(|d| d.stores.get(&st_ak))
                .map(|s| s.records.iter().map(|(_, k, _)| k.clone()).collect())
                .unwrap_or_default()
        });
        let (req, l) = make_idb_request(Value::Undefined);
        finish_idb_request_tx(req.clone(), l, Value::array(ks), ts_ak.clone());
        Ok(req)
    }));
    let ts_gk = tx_state;
    obj_set(&os, "getKey", fn_val(move |_, _, _| {
        let (req, l) = make_idb_request(Value::Undefined);
        finish_idb_request_tx(req.clone(), l, Value::Undefined, ts_gk.clone());
        Ok(req)
    }));
    os
}

fn make_idb_db(name: String) -> Value {
    let db = Value::object();
    obj_set(&db, "name", js_str(&name));
    let (ver, store_names) = IDB_DBS.with(|dbs| {
        let g = dbs.borrow();
        let d = g.get(&name);
        (
            d.map(|x| x.version).unwrap_or(1),
            d.map(|x| x.stores.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
        )
    });
    obj_set(&db, "version", Value::Number(ver as f64));
    obj_set(&db, "objectStoreNames", make_store_names_list(store_names));
    let _ = wire_event_target(&db);
    let n1 = name.clone();
    obj_set(&db, "createObjectStore", fn_val(move |this, _, args| {
        let sname = args.first().map(val_to_string).unwrap_or_default();
        let opts = args.get(1).cloned().unwrap_or(Value::Undefined);
        let kp_v = obj_get(&opts, "keyPath");
        let kp = if matches!(kp_v, Value::Text(_)) { Some(val_to_string(&kp_v)) } else { None };
        let ai = is_truthy_js(&obj_get(&opts, "autoIncrement"));
        let names = IDB_DBS.with(|dbs| {
            let mut g = dbs.borrow_mut();
            let d = g.entry(n1.clone()).or_insert_with(|| IdbDbState { version: 1, stores: HashMap::new() });
            d.stores.entry(sname.clone()).or_insert_with(|| IdbStoreState {
                key_path: kp,
                auto_inc: ai,
                next_key: 1,
                records: Vec::new(),
                indexes: Vec::new(),
            });
            d.stores.keys().cloned().collect::<Vec<_>>()
        });
        obj_set(&this, "objectStoreNames", make_store_names_list(names));
        Ok(make_idb_store(n1.clone(), sname))
    }));
    let n2 = name.clone();
    obj_set(&db, "deleteObjectStore", fn_val(move |this, _, args| {
        let sname = args.first().map(val_to_string).unwrap_or_default();
        let names = IDB_DBS.with(|dbs| {
            let mut g = dbs.borrow_mut();
            if let Some(d) = g.get_mut(&n2) {
                d.stores.remove(&sname);
                d.stores.keys().cloned().collect::<Vec<_>>()
            } else {
                Vec::new()
            }
        });
        obj_set(&this, "objectStoreNames", make_store_names_list(names));
        Ok(Value::Undefined)
    }));
    let n3 = name;
    obj_set(&db, "transaction", fn_val(move |this, _, args| {
        let tx = Value::object();
        obj_set(&tx, "db", this.clone());
        obj_set(&tx, "mode", js_str(&args.get(1).map(val_to_string).unwrap_or_else(|| "readonly".into())));
        obj_set(&tx, "durability", js_str("default"));
        obj_set(&tx, "error", Value::Null);
        let req_stores = match args.first() {
            Some(Value::Text(t)) => vec![String::from_utf16_lossy(t)],
            Some(v) => {
                let len = val_to_f64(&obj_get(v, "length")) as usize;
                (0..len).map(|i| val_to_string(&obj_get(v, &i.to_string()))).collect()
            }
            None => Vec::new(),
        };
        obj_set(&tx, "objectStoreNames", make_store_names_list(req_stores));
        obj_set(&tx, "oncomplete", Value::Null);
        obj_set(&tx, "onerror", Value::Null);
        obj_set(&tx, "onabort", Value::Null);
        let l = wire_event_target(&tx);
        let tx_state = Rc::new(RefCell::new(IdbTxState {
            pending: 0,
            closed: false,
            generation: 0,
            tx: tx.clone(),
            listeners: l,
        }));
        let dbn = n3.clone();
        let tx_ref = tx.clone();
        let ts_os = tx_state.clone();
        obj_set(&tx, "objectStore", fn_val(move |_, _, a| {
            let sn = a.first().map(val_to_string).unwrap_or_default();
            let os = make_idb_store_tx(dbn.clone(), sn, Some(ts_os.clone()));
            obj_set(&os, "transaction", tx_ref.clone());
            Ok(os)
        }));
        let ts_ab = tx_state.clone();
        obj_set(&tx, "abort", fn_val(move |_, _, _| {
            ts_ab.borrow_mut().closed = true;
            Ok(Value::Undefined)
        }));
        let ts_cm = tx_state.clone();
        obj_set(&tx, "commit", fn_val(move |_, _, _| {
            schedule_tx_complete_check(ts_cm.clone(), 0);
            Ok(Value::Undefined)
        }));
        schedule_tx_complete_check(tx_state, 150);
        Ok(tx)
    }));
    obj_set(&db, "onversionchange", Value::Null);
    obj_set(&db, "onclose", Value::Null);
    obj_set(&db, "onerror", Value::Null);
    obj_set(&db, "onabort", Value::Null);
    obj_set(&db, "close", fn_val(|_, _, _| Ok(Value::Undefined)));
    db
}

fn install_indexed_db() {
    let idb = Value::object();
    obj_set(&idb, "open", fn_val(|_, _, args| {
        let name = args.first().map(val_to_string).unwrap_or_default();
        let requested_ver = args.get(1).map(|v| val_to_f64(v).max(1.0) as u64).unwrap_or(1);
        HOST.with(|h| h.borrow().trace_msg("indexedDB", &format!("open({name}, v{requested_ver})")));
        let (old_ver, needs_upgrade) = IDB_DBS.with(|dbs| {
            let mut g = dbs.borrow_mut();
            if let Some(d) = g.get_mut(&name) {
                let ov = d.version;
                if requested_ver > ov {
                    d.version = requested_ver;
                    (ov, true)
                } else {
                    (ov, false)
                }
            } else {
                g.insert(name.clone(), IdbDbState { version: requested_ver, stores: HashMap::new() });
                (0, true)
            }
        });
        let (req, l) = make_idb_request(Value::Null);
        let req_c = req.clone();
        let l_c = l;
        schedule_soon(fn_val(move |_, _, _| {
            let db = make_idb_db(name.clone());
            obj_set(&req_c, "result", db.clone());
            if needs_upgrade {
                let tx = Value::object();
                obj_set(&tx, "db", db.clone());
                obj_set(&tx, "mode", js_str("versionchange"));
                obj_set(&tx, "error", Value::Null);
                obj_set(&tx, "oncomplete", Value::Null);
                obj_set(&tx, "onerror", Value::Null);
                obj_set(&tx, "onabort", Value::Null);
                obj_set(&tx, "objectStoreNames", obj_get(&db, "objectStoreNames"));
                let tl = wire_event_target(&tx);
                let dbn = name.clone();
                let tx_ref = tx.clone();
                obj_set(&tx, "objectStore", fn_val(move |_, _, a| {
                    let os = make_idb_store(dbn.clone(), a.first().map(val_to_string).unwrap_or_default());
                    obj_set(&os, "transaction", tx_ref.clone());
                    Ok(os)
                }));
                obj_set(&tx, "abort", fn_val(|_, _, _| Ok(Value::Undefined)));
                obj_set(&tx, "commit", fn_val(|_, _, _| Ok(Value::Undefined)));
                obj_set(&req_c, "transaction", tx.clone());
                let ev = make_event("upgradeneeded", false, false);
                obj_set(&ev, "target", req_c.clone());
                obj_set(&ev, "oldVersion", Value::Number(old_ver as f64));
                obj_set(&ev, "newVersion", Value::Number(requested_ver as f64));
                dispatch_obj_event(&req_c, &l_c, "upgradeneeded", ev);
                obj_set(&tx, "objectStoreNames", obj_get(&db, "objectStoreNames"));
                dispatch_obj_event(&tx, &tl, "complete", make_event("complete", false, false));
            }
            obj_set(&req_c, "readyState", js_str("done"));
            let ev = make_event("success", false, false);
            obj_set(&ev, "target", req_c.clone());
            dispatch_obj_event(&req_c, &l_c, "success", ev);
            Ok(Value::Undefined)
        }), Vec::new());
        Ok(req)
    }));
    obj_set(&idb, "deleteDatabase", fn_val(|_, _, args| {
        let name = args.first().map(val_to_string).unwrap_or_default();
        IDB_DBS.with(|dbs| { dbs.borrow_mut().remove(&name); });
        let (req, l) = make_idb_request(Value::Undefined);
        finish_idb_request(req.clone(), l, Value::Undefined);
        Ok(req)
    }));
    obj_set(&idb, "databases", fn_val(|_, _, _| {
        let list: Vec<Value> = IDB_DBS.with(|dbs| {
            dbs.borrow().iter().map(|(k, v)| {
                let o = Value::object();
                obj_set(&o, "name", js_str(k));
                obj_set(&o, "version", Value::Number(v.version as f64));
                o
            }).collect()
        });
        Ok(runtime::promise::spawn(async move { Ok(Value::array(list)) }))
    }));
    obj_set(&idb, "cmp", fn_val(|_, _, a| {
        let k1 = idb_key_str(a.first().unwrap_or(&Value::Undefined));
        let k2 = idb_key_str(a.get(1).unwrap_or(&Value::Undefined));
        Ok(Value::Number(match k1.cmp(&k2) {
            std::cmp::Ordering::Less => -1.0,
            std::cmp::Ordering::Equal => 0.0,
            std::cmp::Ordering::Greater => 1.0,
        }))
    }));
    runtime::set_global("indexedDB", idb);
    let kr = Value::object();
    let make_kr = |lower: Value, upper: Value, lo_open: bool, hi_open: bool| {
        let o = Value::object();
        obj_set(&o, "lower", lower);
        obj_set(&o, "upper", upper);
        obj_set(&o, "lowerOpen", Value::Bool(lo_open));
        obj_set(&o, "upperOpen", Value::Bool(hi_open));
        o
    };
    obj_set(&kr, "only", fn_val(move |_, _, a| {
        let v = a.first().cloned().unwrap_or(Value::Undefined);
        Ok(make_kr(v.clone(), v, false, false))
    }));
    obj_set(&kr, "lowerBound", fn_val(move |_, _, a| {
        let v = a.first().cloned().unwrap_or(Value::Undefined);
        let lo = a.get(1).is_some_and(is_truthy_js);
        Ok(make_kr(v, Value::Undefined, lo, false))
    }));
    obj_set(&kr, "upperBound", fn_val(move |_, _, a| {
        let v = a.first().cloned().unwrap_or(Value::Undefined);
        let hi = a.get(1).is_some_and(is_truthy_js);
        Ok(make_kr(Value::Undefined, v, false, hi))
    }));
    obj_set(&kr, "bound", fn_val(move |_, _, a| {
        let l = a.first().cloned().unwrap_or(Value::Undefined);
        let u = a.get(1).cloned().unwrap_or(Value::Undefined);
        let lo = a.get(2).is_some_and(is_truthy_js);
        let hi = a.get(3).is_some_and(is_truthy_js);
        Ok(make_kr(l, u, lo, hi))
    }));
    runtime::set_global("IDBKeyRange", kr);
}

// --- Upgraded fetch + Latin-1 atob/btoa + real TextEncoder/TextDecoder ---

pub fn install_extended_web_apis() {
    // Polyfill Annex B String.prototype.substr (used by Meta's HasteResourceIndexUtil & Bootloader)
    {
        let g = runtime::global_this();
        let str_ctor = obj_get(&g, "String");
        let str_proto = obj_get(&str_ctor, "prototype");
        if matches!(obj_get(&str_proto, "substr"), Value::Undefined) {
            obj_set(&str_proto, "substr", fn_val(|this, _, args| {
                let s: Vec<u16> = val_to_string(&this).encode_utf16().collect();
                let len = s.len() as f64;
                let st_raw = args.first().map(val_to_f64).unwrap_or(0.0);
                let st = if st_raw.is_nan() { 0.0 } else if st_raw < 0.0 { (len + st_raw).max(0.0) } else { st_raw.min(len) } as usize;
                let take = match args.get(1) {
                    None | Some(Value::Undefined) => s.len().saturating_sub(st),
                    Some(v) => {
                        let n = val_to_f64(v);
                        if n.is_nan() || n <= 0.0 { 0 } else { n.trunc().min((s.len().saturating_sub(st)) as f64) as usize }
                    }
                };
                Ok(Value::text_vec(s[st..st.saturating_add(take).min(s.len())].to_vec()))
            }));
        }
    }

    // Latin-1 atob / btoa (preserves raw 0x00..0xFF bytes!)
    runtime::set_global("btoa", fn_val(|_, _, args| {
        let s = args.first().map(val_to_string).unwrap_or_default();
        let bytes: Vec<u8> = s.chars().map(|c| (c as u32 & 0xff) as u8).collect();
        Ok(js_str(&base64::engine::general_purpose::STANDARD.encode(&bytes)))
    }));
    runtime::set_global("atob", fn_val(|_, _, args| {
        let s = args.first().map(val_to_string).unwrap_or_default();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(s.trim())
            .unwrap_or_default();
        let latin1: String = bytes.iter().map(|&b| b as char).collect();
        Ok(js_str(&latin1))
    }));

    // Real TextEncoder / TextDecoder returning/decoding real Uint8Array
    runtime::set_global("TextEncoder", ctor_val(|_, _, _| {
        let o = Value::object();
        obj_set(&o, "encoding", js_str("utf-8"));
        obj_set(&o, "encode", fn_val(|_, _, args| {
            let s = args.first().map(val_to_string).unwrap_or_default();
            Ok(bytes_to_uint8_array(s.as_bytes()))
        }));
        Ok(o)
    }));
    runtime::set_global("TextDecoder", ctor_val(|_, _, _| {
        let o = Value::object();
        obj_set(&o, "encoding", js_str("utf-8"));
        obj_set(&o, "decode", fn_val(|_, _, args| {
            let bytes = args.first().map(value_to_bytes).unwrap_or_default();
            Ok(js_str(&String::from_utf8_lossy(&bytes)))
        }));
        Ok(o)
    }));

    install_xhr();
    install_crypto();
    install_websocket();
    install_indexed_db();

    // CacheStorage (globalThis.caches)
    {
        let caches = Value::object();
        let stores: Rc<RefCell<HashMap<String, Value>>> = Rc::new(RefCell::new(HashMap::new()));
        let s1 = stores.clone();
        obj_set(&caches, "keys", fn_val(move |_, _, _| {
            let ks: Vec<Value> = s1.borrow().keys().map(|k| js_str(k)).collect();
            Ok(runtime::promise::spawn(async move { Ok(Value::array(ks)) }))
        }));
        let s2 = stores.clone();
        obj_set(&caches, "has", fn_val(move |_, _, a| {
            let k = a.first().map(val_to_string).unwrap_or_default();
            let b = s2.borrow().contains_key(&k);
            Ok(runtime::promise::spawn(async move { Ok(Value::Bool(b)) }))
        }));
        let s3 = stores.clone();
        obj_set(&caches, "delete", fn_val(move |_, _, a| {
            let k = a.first().map(val_to_string).unwrap_or_default();
            let b = s3.borrow_mut().remove(&k).is_some();
            Ok(runtime::promise::spawn(async move { Ok(Value::Bool(b)) }))
        }));
        let s4 = stores;
        obj_set(&caches, "open", fn_val(move |_, _, a| {
            let k = a.first().map(val_to_string).unwrap_or_default();
            let cache = s4.borrow_mut().entry(k).or_insert_with(|| {
                let c = Value::object();
                obj_set(&c, "match", fn_val(|_, _, _| Ok(runtime::promise::spawn(async move { Ok(Value::Undefined) }))));
                obj_set(&c, "matchAll", fn_val(|_, _, _| Ok(runtime::promise::spawn(async move { Ok(Value::array(vec![])) }))));
                obj_set(&c, "put", fn_val(|_, _, _| Ok(runtime::promise::spawn(async move { Ok(Value::Undefined) }))));
                obj_set(&c, "add", fn_val(|_, _, _| Ok(runtime::promise::spawn(async move { Ok(Value::Undefined) }))));
                obj_set(&c, "addAll", fn_val(|_, _, _| Ok(runtime::promise::spawn(async move { Ok(Value::Undefined) }))));
                obj_set(&c, "delete", fn_val(|_, _, _| Ok(runtime::promise::spawn(async move { Ok(Value::Bool(false)) }))));
                obj_set(&c, "keys", fn_val(|_, _, _| Ok(runtime::promise::spawn(async move { Ok(Value::array(vec![])) }))));
                c
            }).clone();
            Ok(runtime::promise::spawn(async move { Ok(cache) }))
        }));
        obj_set(&caches, "match", fn_val(|_, _, _| Ok(runtime::promise::spawn(async move { Ok(Value::Undefined) }))));
        runtime::set_global("caches", caches);
    }

    // Upgraded fetch (method, headers, body, Chrome 131 UA, status, ok, headers.get, arrayBuffer)
    runtime::set_global("fetch", fn_val(|_, _, args| {
        let input = args.first().cloned().unwrap_or(Value::Undefined);
        let url_str = if matches!(input, Value::Object(_)) {
            let u = obj_get(&input, "url");
            if matches!(u, Value::Text(_)) { val_to_string(&u) } else { val_to_string(&input) }
        } else {
            val_to_string(&input)
        };
        let init = args.get(1).cloned().unwrap_or(Value::Undefined);
        let method = if matches!(init, Value::Object(_)) {
            let m = obj_get(&init, "method");
            if matches!(m, Value::Text(_)) { val_to_string(&m).to_ascii_uppercase() } else { "GET".into() }
        } else {
            "GET".into()
        };
        let body = if matches!(init, Value::Object(_)) {
            let b = obj_get(&init, "body");
            if matches!(b, Value::Undefined | Value::Null) { None } else { Some(val_to_string(&b)) }
        } else {
            None
        };
        let full = resolve_script_url(&url_str);
        HOST.with(|h| h.borrow().trace_msg("fetch", &format!("{method} {full}")));
        Ok(runtime::promise::spawn(async move {
            let (status, ok, hdrs_map, bytes) = build_http_client()
                .and_then(|c| {
                    let mut req = match method.as_str() {
                        "POST" => c.post(&full),
                        "PUT" => c.put(&full),
                        "DELETE" => c.delete(&full),
                        "HEAD" => c.head(&full),
                        _ => c.get(&full),
                    };
                    if let Some(b) = body {
                        req = req.body(b);
                    }
                    let r = req.send().map_err(|e| e.to_string())?;
                    let st = r.status().as_u16();
                    let ok = r.status().is_success();
                    let mut hm = HashMap::new();
                    for (k, v) in r.headers() {
                        if let Ok(vs) = v.to_str() {
                            hm.insert(k.as_str().to_ascii_lowercase(), vs.to_string());
                        }
                    }
                    let bs = r.bytes().map_err(|e| e.to_string())?.to_vec();
                    Ok((st, ok, hm, bs))
                })
                .unwrap_or((0, false, HashMap::new(), Vec::new()));
            let resp = Value::object();
            obj_set(&resp, "ok", Value::Bool(ok));
            obj_set(&resp, "status", Value::Number(f64::from(status)));
            obj_set(&resp, "url", js_str(&full));
            let hdr_obj = Value::object();
            let hm_c = hdrs_map;
            obj_set(&hdr_obj, "get", fn_val(move |_, _, a| {
                let k = a.first().map(val_to_string).unwrap_or_default().to_ascii_lowercase();
                Ok(hm_c.get(&k).map(|v| js_str(v)).unwrap_or(Value::Null))
            }));
            obj_set(&resp, "headers", hdr_obj);
            let b1 = bytes.clone();
            obj_set(&resp, "text", fn_val(move |_, _, _| {
                let s = String::from_utf8_lossy(&b1).to_string();
                Ok(runtime::promise::spawn(async move { Ok(js_str(&s)) }))
            }));
            let b2 = bytes.clone();
            obj_set(&resp, "json", fn_val(move |_, _, _| {
                let s = String::from_utf8_lossy(&b2).to_string();
                Ok(runtime::promise::spawn(async move {
                    let json_obj = obj_get(&runtime::global_this(), "JSON");
                    let parse_fn = obj_get(&json_obj, "parse");
                    parse_fn.call(&[js_str(&s)])
                }))
            }));
            let b3 = bytes;
            obj_set(&resp, "arrayBuffer", fn_val(move |_, _, _| {
                let b = b3.clone();
                Ok(runtime::promise::spawn(async move { Ok(bytes_to_array_buffer(&b)) }))
            }));
            Ok(resp)
        }))
    }));
}
