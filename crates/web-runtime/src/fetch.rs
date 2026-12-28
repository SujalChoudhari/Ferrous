//! `fetch()`, `Headers`, `Request`, `Response` backed by `reqwest` and `VirtualFs`.

use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use boa_engine::{
    Context, JsArgs, JsNativeError, JsResult, JsValue, NativeFunction,
    gc::{Finalize, Trace},
    job::NativeAsyncJob,
    js_string,
    object::{
        ObjectInitializer,
        builtins::{JsArrayBuffer, JsPromise, JsTypedArray},
    },
    property::Attribute,
};

use crate::virtual_fs::{VirtualFs, normalize_virtual_path};

#[derive(Clone)]
struct FetchState {
    client: reqwest::Client,
    vfs: Option<VirtualFs>,
}

impl Finalize for FetchState {}
unsafe impl Trace for FetchState {
    boa_engine::gc::empty_trace!();
}

#[derive(Clone)]
struct ResponseBody(Rc<RefCell<Option<Vec<u8>>>>);

impl Finalize for ResponseBody {}
unsafe impl Trace for ResponseBody {
    boa_engine::gc::empty_trace!();
}

fn extract_body_bytes(val: &JsValue, context: &mut Context) -> JsResult<Option<Vec<u8>>> {
    if val.is_undefined() || val.is_null() {
        return Ok(None);
    }
    if val.is_string() {
        return Ok(Some(
            val.to_string(context)?
                .to_std_string_escaped()
                .into_bytes(),
        ));
    }
    if let Some(obj) = val.as_object() {
        if let Ok(ab) = JsArrayBuffer::from_object(obj.clone()) {
            let data = ab
                .data()
                .ok_or_else(|| JsNativeError::typ().with_message("detached ArrayBuffer"))?;
            return Ok(Some(data.to_vec()));
        }
        if let Ok(ta) = JsTypedArray::from_object(obj) {
            let byte_offset = ta.byte_offset(context)?;
            let byte_length = ta.byte_length(context)?;
            let buf_val = ta.buffer(context)?;
            let buf_obj = buf_val.as_object().ok_or_else(|| {
                JsNativeError::typ().with_message("TypedArray has no backing buffer")
            })?;
            let ab = JsArrayBuffer::from_object(buf_obj)?;
            let data = ab
                .data()
                .ok_or_else(|| JsNativeError::typ().with_message("detached ArrayBuffer"))?;
            return Ok(Some(data[byte_offset..byte_offset + byte_length].to_vec()));
        }
    }
    Ok(Some(
        val.to_string(context)?
            .to_std_string_escaped()
            .into_bytes(),
    ))
}

fn build_response_object(
    status: u16,
    status_text: &str,
    url: &str,
    headers_map: BTreeMap<String, String>,
    body: Vec<u8>,
    context: &mut Context,
) -> JsResult<JsValue> {
    let body_holder = ResponseBody(Rc::new(RefCell::new(Some(body))));

    let text_fn = NativeFunction::from_copy_closure_with_captures(
        |_, _, holder, ctx| {
            let bytes = holder.0.borrow_mut().take().unwrap_or_default();
            match String::from_utf8(bytes) {
                Ok(s) => Ok(JsPromise::resolve(JsValue::from(js_string!(s)), ctx)?.into()),
                Err(err) => Ok(JsPromise::reject(
                    JsNativeError::error().with_message(format!("invalid UTF-8 body: {err}")),
                    ctx,
                )?
                .into()),
            }
        },
        body_holder.clone(),
    );

    let json_fn = NativeFunction::from_copy_closure_with_captures(
        |_, _, holder, ctx| {
            let bytes = holder.0.borrow_mut().take().unwrap_or_default();
            let text = match String::from_utf8(bytes) {
                Ok(s) => s,
                Err(err) => {
                    return Ok(JsPromise::reject(
                        JsNativeError::syntax().with_message(format!("invalid UTF-8 JSON: {err}")),
                        ctx,
                    )?
                    .into());
                }
            };
            let json_ctor = ctx
                .global_object()
                .get(js_string!("JSON"), ctx)?;
            let parse_fn = json_ctor
                .as_object()
                .and_then(|o| o.get(js_string!("parse"), ctx).ok())
                .and_then(|v| v.as_object())
                .ok_or_else(|| JsNativeError::error().with_message("JSON.parse unavailable"))?;
            match parse_fn.call(&json_ctor, &[JsValue::from(js_string!(text))], ctx) {
                Ok(parsed) => Ok(JsPromise::resolve(parsed, ctx)?.into()),
                Err(err) => Ok(JsPromise::reject(err, ctx)?.into()),
            }
        },
        body_holder.clone(),
    );

    let ab_fn = NativeFunction::from_copy_closure_with_captures(
        |_, _, holder, ctx| {
            let bytes = holder.0.borrow_mut().take().unwrap_or_default();
            let ab = JsArrayBuffer::new(bytes.len(), ctx)?;
            if let Some(mut data) = ab.data_mut() {
                data.copy_from_slice(&bytes);
            }
            Ok(JsPromise::resolve(JsValue::from(ab), ctx)?.into())
        },
        body_holder,
    );

    let headers_obj = {
        let mut init = ObjectInitializer::new(context);
        for (k, v) in &headers_map {
            init.property(
                js_string!(k.clone()),
                js_string!(v.clone()),
                Attribute::READONLY | Attribute::ENUMERABLE,
            );
        }
        let map_clone = headers_map.clone();
        let get_hdr = NativeFunction::from_fn_ptr(|this, args, ctx| {
            let name = args
                .get_or_undefined(0)
                .to_string(ctx)?
                .to_std_string_escaped()
                .to_ascii_lowercase();
            let obj = this.as_object().ok_or_else(|| {
                JsNativeError::typ().with_message("Headers.get requires Headers object")
            })?;
            let val = obj.get(js_string!(name), ctx)?;
            if val.is_undefined() {
                Ok(JsValue::null())
            } else {
                Ok(val)
            }
        });
        let _ = map_clone;
        init.function(get_hdr, js_string!("get"), 1);
        init.build()
    };

    let ok = (200..300).contains(&status);
    let resp = ObjectInitializer::new(context)
        .property(js_string!("ok"), ok, Attribute::READONLY)
        .property(js_string!("status"), f64::from(status), Attribute::READONLY)
        .property(
            js_string!("statusText"),
            js_string!(status_text),
            Attribute::READONLY,
        )
        .property(js_string!("url"), js_string!(url), Attribute::READONLY)
        .property(js_string!("headers"), headers_obj, Attribute::READONLY)
        .function(text_fn, js_string!("text"), 0)
        .function(json_fn, js_string!("json"), 0)
        .function(ab_fn, js_string!("arrayBuffer"), 0)
        .build();

    Ok(resp.into())
}

/// Register `fetch(input, init?)` on `context`.
pub fn register(context: &mut Context, vfs: Option<VirtualFs>) -> JsResult<()> {
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(
            std::env::var("FERROUS_TLS_INSECURE").is_ok_and(|v| v == "1"),
        )
        .build()
        .map_err(|err| JsNativeError::error().with_message(format!("reqwest init failed: {err}")))?;

    let state = FetchState { client, vfs };

    let fetch_fn = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let input_val = args.get_or_undefined(0);
            let url_str = if let Some(obj) = input_val.as_object() {
                let u = obj.get(js_string!("url"), ctx)?;
                if !u.is_undefined() {
                    u.to_string(ctx)?.to_std_string_escaped()
                } else {
                    input_val.to_string(ctx)?.to_std_string_escaped()
                }
            } else {
                input_val.to_string(ctx)?.to_std_string_escaped()
            };

            let init_val = args.get_or_undefined(1);
            let mut method_str = "GET".to_string();
            let mut req_headers: Vec<(String, String)> = Vec::new();
            let mut req_body: Option<Vec<u8>> = None;
            let mut signal_obj: Option<boa_engine::object::JsObject> = None;

            if let Some(init) = init_val.as_object() {
                let m = init.get(js_string!("method"), ctx)?;
                if !m.is_undefined() {
                    method_str = m.to_string(ctx)?.to_std_string_escaped().to_ascii_uppercase();
                }
                let h = init.get(js_string!("headers"), ctx)?;
                if let Some(h_obj) = h.as_object() {
                    for key in h_obj.own_property_keys(ctx)? {
                        let k_str = key.to_string();
                        let v_str = h_obj.get(key, ctx)?.to_string(ctx)?.to_std_string_escaped();
                        req_headers.push((k_str, v_str));
                    }
                }
                let b = init.get(js_string!("body"), ctx)?;
                req_body = extract_body_bytes(&b, ctx)?;
                let sig = init.get(js_string!("signal"), ctx)?;
                if let Some(so) = sig.as_object() {
                    signal_obj = Some(so);
                }
            }

            // Check if already aborted
            if let Some(sig) = &signal_obj {
                let aborted = sig.get(js_string!("aborted"), ctx)?.to_boolean();
                if aborted {
                    let err = JsNativeError::error().with_message("AbortError: The operation was aborted.");
                    return Ok(JsPromise::reject(err, ctx)?.into());
                }
            }

            // Check virtual filesystem first for relative or ferrous.local URLs
            if let Some(vfs) = &st.vfs
                && (url_str.starts_with('/')
                    || url_str.starts_with("http://ferrous.local")
                    || url_str.starts_with("https://ferrous.local"))
            {
                let norm = normalize_virtual_path(None, &url_str);
                if let Some(bytes) = vfs.get(&norm) {
                    let mut hdrs = BTreeMap::new();
                    if norm.ends_with(".wasm") {
                        hdrs.insert("content-type".to_string(), "application/wasm".to_string());
                    } else if norm.ends_with(".json") {
                        hdrs.insert("content-type".to_string(), "application/json".to_string());
                    } else if norm.ends_with(".js") || norm.ends_with(".mjs") {
                        hdrs.insert(
                            "content-type".to_string(),
                            "application/javascript".to_string(),
                        );
                    }
                    let resp = build_response_object(200, "OK", &url_str, hdrs, bytes, ctx)?;
                    return Ok(JsPromise::resolve(resp, ctx)?.into());
                }
                let resp = build_response_object(404, "Not Found", &url_str, BTreeMap::new(), Vec::new(), ctx)?;
                return Ok(JsPromise::resolve(resp, ctx)?.into());
            }

            let (promise, resolvers) = JsPromise::new_pending(ctx);
            let client = st.client.clone();

            // Wire AbortSignal notification channel only when a signal is provided
            let abort_rx = if let Some(sig) = signal_obj {
                let (abort_tx, rx) = tokio::sync::oneshot::channel::<()>();
                #[derive(Clone)]
                struct AbortTx(Rc<RefCell<Option<tokio::sync::oneshot::Sender<()>>>>);
                impl Finalize for AbortTx {}
                unsafe impl Trace for AbortTx {
                    boa_engine::gc::empty_trace!();
                }
                let tx_wrap = AbortTx(Rc::new(RefCell::new(Some(abort_tx))));
                let listener = NativeFunction::from_copy_closure_with_captures(
                    |_, _, wrap, _| {
                        if let Some(tx) = wrap.0.borrow_mut().take() {
                            let _ = tx.send(());
                        }
                        Ok(JsValue::undefined())
                    },
                    tx_wrap,
                )
                .to_js_function(ctx.realm());
                let add_ev = sig.get(js_string!("addEventListener"), ctx)?;
                if let Some(add_fn) = add_ev.as_object() {
                    let _ = add_fn.call(
                        &JsValue::from(sig.clone()),
                        &[JsValue::from(js_string!("abort")), JsValue::from(listener)],
                        ctx,
                    );
                }
                Some(rx)
            } else {
                None
            };

            let job = NativeAsyncJob::new(async move |context| {
                let method = reqwest::Method::from_bytes(method_str.as_bytes())
                    .unwrap_or(reqwest::Method::GET);
                let mut builder = client.request(method, &url_str);
                for (k, v) in req_headers {
                    builder = builder.header(k, v);
                }
                if let Some(body) = req_body {
                    builder = builder.body(body);
                }

                let wait_abort = async {
                    match abort_rx {
                        Some(rx) => {
                            let _ = rx.await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                };

                let outcome = tokio::select! {
                    _ = wait_abort => Err("AbortError: The operation was aborted.".to_string()),
                    res = builder.send() => match res {
                        Ok(resp) => {
                            let status = resp.status().as_u16();
                            let status_text = resp.status().canonical_reason().unwrap_or("").to_string();
                            let final_url = resp.url().to_string();
                            let mut hdrs = BTreeMap::new();
                            for (k, v) in resp.headers() {
                                if let Ok(vs) = v.to_str() {
                                    hdrs.insert(k.as_str().to_ascii_lowercase(), vs.to_string());
                                }
                            }
                            match resp.bytes().await {
                                Ok(b) => Ok((status, status_text, final_url, hdrs, b.to_vec())),
                                Err(e) => Err(format!("fetch body read error: {e}")),
                            }
                        }
                        Err(e) => Err(format!("fetch failed: {e}")),
                    }
                };

                let mut ctx = context.borrow_mut();
                match outcome {
                    Ok((status, status_text, final_url, hdrs, bytes)) => {
                        let resp_obj = build_response_object(
                            status,
                            &status_text,
                            &final_url,
                            hdrs,
                            bytes,
                            &mut ctx,
                        )?;
                        resolvers
                            .resolve
                            .call(&JsValue::undefined(), &[resp_obj], &mut ctx)
                    }
                    Err(msg) => {
                        let err = JsNativeError::error().with_message(msg);
                        let err_val = err.into_opaque(&mut ctx);
                        resolvers
                            .reject
                            .call(&JsValue::undefined(), &[err_val.into()], &mut ctx)
                    }
                }
            });

            ctx.enqueue_job(job.into());
            Ok(promise.into())
        },
        state,
    );

    context.register_global_callable(js_string!("fetch"), 1, fetch_fn)?;
    Ok(())
}
