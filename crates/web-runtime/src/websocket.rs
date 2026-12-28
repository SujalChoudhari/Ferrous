//! `WebSocket` Web API backed by `tokio-tungstenite` (`ws://` and `wss://`).

use std::{cell::RefCell, rc::Rc};

use boa_engine::{
    Context, JsArgs, JsData, JsNativeError, JsResult, JsValue, NativeFunction,
    gc::{Finalize, Trace},
    job::NativeAsyncJob,
    js_string,
    object::{
        JsObject, ObjectInitializer,
        builtins::{JsArrayBuffer, JsTypedArray},
    },
    property::Attribute,
};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

#[derive(Clone)]
enum OutgoingCmd {
    Text(String),
    Binary(Vec<u8>),
    Close(Option<(u16, String)>),
}

enum IncomingEvent {
    Open,
    Text(String),
    Binary(Vec<u8>),
    Error(String),
    Close {
        code: u16,
        reason: String,
        was_clean: bool,
    },
}

#[derive(Clone, JsData, Trace, Finalize)]
struct WsHandle {
    #[unsafe_ignore_trace]
    tx: mpsc::UnboundedSender<OutgoingCmd>,
    #[unsafe_ignore_trace]
    ready_state: Rc<RefCell<u16>>,
}

fn dispatch_ws_event(
    ws_obj: &JsObject,
    event_name: &str,
    event_obj: JsValue,
    context: &mut Context,
) {
    let handler_prop = format!("on{event_name}");
    if let Ok(handler) = ws_obj.get(js_string!(handler_prop), context)
        && let Some(fn_obj) = handler.as_object().filter(|o| o.is_callable())
    {
        let _ = fn_obj.call(&JsValue::from(ws_obj.clone()), std::slice::from_ref(&event_obj), context);
    }

    if let Ok(listeners_val) = ws_obj.get(js_string!("__ferrous_listeners"), context)
        && let Some(listeners_obj) = listeners_val.as_object()
        && let Ok(arr_val) = listeners_obj.get(js_string!(event_name), context)
        && let Some(arr_obj) = arr_val.as_object()
        && let Ok(len) = arr_obj
            .get(js_string!("length"), context)
            .and_then(|v| v.to_u32(context))
    {
        for i in 0..len {
            if let Ok(cb) = arr_obj.get(i, context)
                && let Some(cb_obj) = cb.as_object().filter(|o| o.is_callable())
            {
                let _ = cb_obj.call(&JsValue::from(ws_obj.clone()), std::slice::from_ref(&event_obj), context);
            }
        }
    }
}

fn extract_send_payload(val: &JsValue, context: &mut Context) -> JsResult<OutgoingCmd> {
    if val.is_string() {
        return Ok(OutgoingCmd::Text(
            val.to_string(context)?.to_std_string_escaped(),
        ));
    }
    if let Some(obj) = val.as_object() {
        if let Ok(ab) = JsArrayBuffer::from_object(obj.clone()) {
            let data = ab
                .data()
                .ok_or_else(|| JsNativeError::typ().with_message("detached ArrayBuffer"))?;
            return Ok(OutgoingCmd::Binary(data.to_vec()));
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
            return Ok(OutgoingCmd::Binary(
                data[byte_offset..byte_offset + byte_length].to_vec(),
            ));
        }
    }
    Ok(OutgoingCmd::Text(
        val.to_string(context)?.to_std_string_escaped(),
    ))
}

fn schedule_next_ws_pump(
    ws_obj: JsObject,
    ready_state: Rc<RefCell<u16>>,
    mut ev_rx: mpsc::UnboundedReceiver<IncomingEvent>,
    context: &mut Context,
) {
    let job = NativeAsyncJob::new(async move |ctx_cell| {
        let Some(event) = ev_rx.recv().await else {
            return Ok(JsValue::undefined());
        };

        let mut ctx = ctx_cell.borrow_mut();
        let mut is_closed = false;

        match event {
            IncomingEvent::Open => {
                *ready_state.borrow_mut() = 1; // OPEN
                let ev = ObjectInitializer::new(&mut ctx)
                    .property(js_string!("type"), js_string!("open"), Attribute::READONLY)
                    .build();
                dispatch_ws_event(&ws_obj, "open", ev.into(), &mut ctx);
            }
            IncomingEvent::Text(txt) => {
                let ev = ObjectInitializer::new(&mut ctx)
                    .property(js_string!("type"), js_string!("message"), Attribute::READONLY)
                    .property(js_string!("data"), js_string!(txt), Attribute::READONLY)
                    .build();
                dispatch_ws_event(&ws_obj, "message", ev.into(), &mut ctx);
            }
            IncomingEvent::Binary(bin) => {
                let ab = JsArrayBuffer::new(bin.len(), &mut ctx)?;
                if let Some(mut data) = ab.data_mut() {
                    data.copy_from_slice(&bin);
                }
                let ev = ObjectInitializer::new(&mut ctx)
                    .property(js_string!("type"), js_string!("message"), Attribute::READONLY)
                    .property(js_string!("data"), JsValue::from(ab), Attribute::READONLY)
                    .build();
                dispatch_ws_event(&ws_obj, "message", ev.into(), &mut ctx);
            }
            IncomingEvent::Error(msg) => {
                let ev = ObjectInitializer::new(&mut ctx)
                    .property(js_string!("type"), js_string!("error"), Attribute::READONLY)
                    .property(js_string!("message"), js_string!(msg), Attribute::READONLY)
                    .build();
                dispatch_ws_event(&ws_obj, "error", ev.into(), &mut ctx);
            }
            IncomingEvent::Close {
                code,
                reason,
                was_clean,
            } => {
                is_closed = true;
                *ready_state.borrow_mut() = 3; // CLOSED
                let ev = ObjectInitializer::new(&mut ctx)
                    .property(js_string!("type"), js_string!("close"), Attribute::READONLY)
                    .property(js_string!("code"), f64::from(code), Attribute::READONLY)
                    .property(js_string!("reason"), js_string!(reason), Attribute::READONLY)
                    .property(js_string!("wasClean"), was_clean, Attribute::READONLY)
                    .build();
                dispatch_ws_event(&ws_obj, "close", ev.into(), &mut ctx);
            }
        }

        if !is_closed {
            schedule_next_ws_pump(ws_obj, ready_state, ev_rx, &mut ctx);
        }

        Ok(JsValue::undefined())
    });

    context.enqueue_job(job.into());
}

/// Register `globalThis.WebSocket`.
pub fn register(context: &mut Context) -> JsResult<()> {
    let ctor_fn = NativeFunction::from_copy_closure(|_this, args, ctx| {
        let url_str = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        let (tx, mut rx) = mpsc::unbounded_channel::<OutgoingCmd>();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel::<IncomingEvent>();
        let ready_state = Rc::new(RefCell::new(0u16)); // CONNECTING

        let handle = WsHandle {
            tx,
            ready_state: ready_state.clone(),
        };

        let send_fn = NativeFunction::from_fn_ptr(|this, args, ctx| {
            let obj = this.as_object().ok_or_else(|| {
                JsNativeError::typ().with_message("WebSocket.send requires WebSocket")
            })?;
            let handle = obj.downcast_ref::<WsHandle>().ok_or_else(|| {
                JsNativeError::typ().with_message("WebSocket.send requires WebSocket")
            })?;
            if *handle.ready_state.borrow() != 1 {
                return Err(JsNativeError::error()
                    .with_message("InvalidStateError: WebSocket is not open")
                    .into());
            }
            let cmd = extract_send_payload(args.get_or_undefined(0), ctx)?;
            let _ = handle.tx.send(cmd);
            Ok(JsValue::undefined())
        });

        let close_fn = NativeFunction::from_fn_ptr(|this, args, ctx| {
            let obj = this.as_object().ok_or_else(|| {
                JsNativeError::typ().with_message("WebSocket.close requires WebSocket")
            })?;
            let handle = obj.downcast_ref::<WsHandle>().ok_or_else(|| {
                JsNativeError::typ().with_message("WebSocket.close requires WebSocket")
            })?;
            let state = *handle.ready_state.borrow();
            if state == 2 || state == 3 {
                return Ok(JsValue::undefined());
            }
            *handle.ready_state.borrow_mut() = 2; // CLOSING
            let code = if args.get_or_undefined(0).is_undefined() {
                None
            } else {
                let c = args.get_or_undefined(0).to_u32(ctx)? as u16;
                let reason = if args.get_or_undefined(1).is_undefined() {
                    String::new()
                } else {
                    args.get_or_undefined(1)
                        .to_string(ctx)?
                        .to_std_string_escaped()
                };
                Some((c, reason))
            };
            let _ = handle.tx.send(OutgoingCmd::Close(code));
            Ok(JsValue::undefined())
        });

        let add_listener = NativeFunction::from_fn_ptr(|this, args, ctx| {
            let obj = this.as_object().ok_or_else(|| {
                JsNativeError::typ().with_message("expected WebSocket")
            })?;
            let ev_type = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let cb = args.get_or_undefined(1);
            if !cb.is_callable() {
                return Ok(JsValue::undefined());
            }
            let listeners = obj.get(js_string!("__ferrous_listeners"), ctx)?;
            if let Some(l_obj) = listeners.as_object() {
                let existing = l_obj.get(js_string!(ev_type.clone()), ctx)?;
                let arr = if let Some(a) = existing.as_object() {
                    a
                } else {
                    let a = boa_engine::object::builtins::JsArray::new(ctx)?;
                    l_obj.set(js_string!(ev_type), a.clone(), false, ctx)?;
                    a.into()
                };
                let push = arr.get(js_string!("push"), ctx)?;
                if let Some(push_fn) = push.as_object() {
                    push_fn.call(&JsValue::from(arr), std::slice::from_ref(cb), ctx)?;
                }
            }
            Ok(JsValue::undefined())
        });

        let ready_state_getter = NativeFunction::from_fn_ptr(|this, _, _| {
            let obj = this.as_object().ok_or_else(|| {
                JsNativeError::typ().with_message("expected WebSocket")
            })?;
            let handle = obj.downcast_ref::<WsHandle>().ok_or_else(|| {
                JsNativeError::typ().with_message("expected WebSocket")
            })?;
            let s = *handle.ready_state.borrow();
            Ok(JsValue::from(f64::from(s)))
        })
        .to_js_function(ctx.realm());

        let listeners_obj = ObjectInitializer::new(ctx).build();
        let ws_obj = ObjectInitializer::with_native_data(handle, ctx)
            .property(js_string!("url"), js_string!(url_str.clone()), Attribute::READONLY)
            .property(
                js_string!("binaryType"),
                js_string!("arraybuffer"),
                Attribute::WRITABLE | Attribute::CONFIGURABLE,
            )
            .property(
                js_string!("onopen"),
                JsValue::null(),
                Attribute::WRITABLE | Attribute::CONFIGURABLE,
            )
            .property(
                js_string!("onmessage"),
                JsValue::null(),
                Attribute::WRITABLE | Attribute::CONFIGURABLE,
            )
            .property(
                js_string!("onerror"),
                JsValue::null(),
                Attribute::WRITABLE | Attribute::CONFIGURABLE,
            )
            .property(
                js_string!("onclose"),
                JsValue::null(),
                Attribute::WRITABLE | Attribute::CONFIGURABLE,
            )
            .property(
                js_string!("__ferrous_listeners"),
                listeners_obj,
                Attribute::CONFIGURABLE,
            )
            .accessor(
                js_string!("readyState"),
                Some(ready_state_getter),
                None,
                Attribute::CONFIGURABLE,
            )
            .function(send_fn, js_string!("send"), 1)
            .function(close_fn, js_string!("close"), 2)
            .function(add_listener, js_string!("addEventListener"), 2)
            .build();

        // Spawn the WebSocket I/O task on the Tokio LocalSet when the event loop starts
        let io_starter = NativeAsyncJob::new(async move |_ctx| {
            tokio::task::spawn_local(async move {
                let conn = tokio_tungstenite::connect_async(&url_str).await;
                let (ws_stream, _) = match conn {
                    Ok(pair) => pair,
                    Err(err) => {
                        let _ = ev_tx.send(IncomingEvent::Error(err.to_string()));
                        let _ = ev_tx.send(IncomingEvent::Close {
                            code: 1006,
                            reason: String::new(),
                            was_clean: false,
                        });
                        return;
                    }
                };

                let _ = ev_tx.send(IncomingEvent::Open);

                let (mut write, mut read) = ws_stream.split();
                let mut close_code: u16 = 1000;
                let mut close_reason = String::new();
                let mut was_clean = true;

                loop {
                    tokio::select! {
                        cmd = rx.recv() => {
                            match cmd {
                                Some(OutgoingCmd::Text(s)) => {
                                    if write.send(Message::Text(s.into())).await.is_err() {
                                        was_clean = false;
                                        break;
                                    }
                                }
                                Some(OutgoingCmd::Binary(b)) => {
                                    if write.send(Message::Binary(b.into())).await.is_err() {
                                        was_clean = false;
                                        break;
                                    }
                                }
                                Some(OutgoingCmd::Close(info)) => {
                                    let frame = info.map(|(code, reason)| {
                                        close_code = code;
                                        close_reason = reason.clone();
                                        tokio_tungstenite::tungstenite::protocol::CloseFrame {
                                            code: code.into(),
                                            reason: reason.into(),
                                        }
                                    });
                                    let _ = write.send(Message::Close(frame)).await;
                                    break;
                                }
                                None => break,
                            }
                        }
                        msg = read.next() => {
                            match msg {
                                Some(Ok(Message::Text(txt))) => {
                                    let _ = ev_tx.send(IncomingEvent::Text(txt.to_string()));
                                }
                                Some(Ok(Message::Binary(bin))) => {
                                    let _ = ev_tx.send(IncomingEvent::Binary(bin.to_vec()));
                                }
                                Some(Ok(Message::Close(frame))) => {
                                    if let Some(cf) = frame {
                                        close_code = cf.code.into();
                                        close_reason = cf.reason.to_string();
                                    }
                                    break;
                                }
                                Some(Ok(_)) => {}
                                Some(Err(_)) | None => {
                                    was_clean = false;
                                    close_code = 1006;
                                    break;
                                }
                            }
                        }
                    }
                }

                let _ = ev_tx.send(IncomingEvent::Close {
                    code: close_code,
                    reason: close_reason,
                    was_clean,
                });
            });

            Ok(JsValue::undefined())
        });

        ctx.enqueue_job(io_starter.into());
        schedule_next_ws_pump(ws_obj.clone(), ready_state, ev_rx, ctx);

        Ok(ws_obj.into())
    });

    let ws_ctor = boa_engine::object::FunctionObjectBuilder::new(context.realm(), ctor_fn)
        .name(js_string!("WebSocket"))
        .length(1)
        .constructor(true)
        .build();

    ws_ctor.set(js_string!("CONNECTING"), 0.0, false, context)?;
    ws_ctor.set(js_string!("OPEN"), 1.0, false, context)?;
    ws_ctor.set(js_string!("CLOSING"), 2.0, false, context)?;
    ws_ctor.set(js_string!("CLOSED"), 3.0, false, context)?;

    context.register_global_property(
        js_string!("WebSocket"),
        ws_ctor,
        Attribute::WRITABLE | Attribute::CONFIGURABLE,
    )?;
    Ok(())
}
