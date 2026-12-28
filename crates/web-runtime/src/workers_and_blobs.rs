//! `Blob`, `File`, `FileReader`, `URL.createObjectURL`, `MessageChannel`, and `Worker` (M5).

use std::{
    cell::RefCell,
    collections::HashMap,
    path::Path,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use boa_engine::{
    Context, JsArgs, JsData, JsNativeError, JsResult, JsValue, NativeFunction, Source,
    gc::{Finalize, Trace},
    job::NativeAsyncJob,
    js_string,
    object::{
        FunctionObjectBuilder, JsObject, ObjectInitializer,
        builtins::{JsArrayBuffer, JsTypedArray},
    },
    property::Attribute,
};
use tokio::sync::mpsc;

use crate::{WebRuntime, virtual_fs::VirtualFs};

#[derive(Clone)]
struct BlobRegistry {
    blobs: Rc<RefCell<HashMap<String, Vec<u8>>>>,
    next_id: Rc<RefCell<u64>>,
    vfs: Option<VirtualFs>,
}

impl Finalize for BlobRegistry {}
unsafe impl Trace for BlobRegistry {
    boa_engine::gc::empty_trace!();
}

#[derive(Clone, JsData, Trace, Finalize)]
struct WorkerHandle {
    #[unsafe_ignore_trace]
    to_worker: mpsc::UnboundedSender<String>,
    #[unsafe_ignore_trace]
    terminated: Arc<AtomicBool>,
}

fn schedule_worker_pump(
    worker_obj: JsObject,
    terminated: Arc<AtomicBool>,
    mut from_worker: mpsc::UnboundedReceiver<String>,
    context: &mut Context,
) {
    let job = NativeAsyncJob::new(async move |ctx_cell| {
        let Some(msg_json) = from_worker.recv().await else {
            return Ok(JsValue::undefined());
        };
        if terminated.load(Ordering::Relaxed) {
            return Ok(JsValue::undefined());
        }
        let mut ctx = ctx_cell.borrow_mut();
        let json_ctor = ctx.global_object().get(js_string!("JSON"), &mut ctx)?;
        let parse_fn = json_ctor
            .as_object()
            .and_then(|o| o.get(js_string!("parse"), &mut ctx).ok())
            .and_then(|v| v.as_object())
            .ok_or_else(|| JsNativeError::error().with_message("JSON.parse missing"))?;
        let data = parse_fn.call(&json_ctor, &[JsValue::from(js_string!(msg_json))], &mut ctx)?;
        let ev = ObjectInitializer::new(&mut ctx)
            .property(js_string!("type"), js_string!("message"), Attribute::READONLY)
            .property(js_string!("data"), data, Attribute::READONLY)
            .build();
        if let Ok(handler) = worker_obj.get(js_string!("onmessage"), &mut ctx)
            && let Some(fn_obj) = handler.as_object().filter(|o| o.is_callable())
        {
            let _ = fn_obj.call(&JsValue::from(worker_obj.clone()), &[ev.into()], &mut ctx);
        }
        if !terminated.load(Ordering::Relaxed) {
            schedule_worker_pump(worker_obj, terminated, from_worker, &mut ctx);
        }
        Ok(JsValue::undefined())
    });
    context.enqueue_job(job.into());
}

fn extract_raw_bytes(val: &JsValue, ctx: &mut Context) -> JsResult<Vec<u8>> {
    if val.is_string() {
        return Ok(val.to_string(ctx)?.to_std_string_escaped().into_bytes());
    }
    if let Some(obj) = val.as_object() {
        if let Ok(ab) = JsArrayBuffer::from_object(obj.clone()) {
            let data = ab
                .data()
                .ok_or_else(|| JsNativeError::typ().with_message("detached ArrayBuffer"))?;
            return Ok(data.to_vec());
        }
        if let Ok(ta) = JsTypedArray::from_object(obj) {
            let offset = ta.byte_offset(ctx)?;
            let len = ta.byte_length(ctx)?;
            let buf = ta.buffer(ctx)?;
            let ab = JsArrayBuffer::from_object(buf.as_object().unwrap())?;
            let data = ab.data().unwrap();
            return Ok(data[offset..offset + len].to_vec());
        }
    }
    Ok(Vec::new())
}

/// Register `Blob`, `File`, `FileReader`, `URL.createObjectURL`, `MessageChannel`, and `Worker`.
pub fn register(context: &mut Context, vfs: Option<VirtualFs>) -> JsResult<()> {
    let registry = BlobRegistry {
        blobs: Rc::new(RefCell::new(HashMap::new())),
        next_id: Rc::new(RefCell::new(1)),
        vfs: vfs.clone(),
    };

    let reg_create = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let bytes_val = args.get_or_undefined(0);
            let bytes = extract_raw_bytes(bytes_val, ctx)?;
            let mut id = st.next_id.borrow_mut();
            let url = format!("blob:https://ferrous.local/{}", *id);
            *id += 1;
            st.blobs.borrow_mut().insert(url.clone(), bytes.clone());
            if let Some(vfs) = &st.vfs {
                vfs.insert(&format!("/__blob_{}", *id - 1), bytes.clone());
                vfs.insert(&url, bytes);
            }
            Ok(JsValue::from(js_string!(url)))
        },
        registry.clone(),
    );

    let reg_revoke = NativeFunction::from_copy_closure_with_captures(
        |_, args, st, ctx| {
            let url = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            st.blobs.borrow_mut().remove(&url);
            Ok(JsValue::undefined())
        },
        registry,
    );

    context.register_global_callable(js_string!("__ferrous_create_object_url"), 1, reg_create)?;
    context.register_global_callable(js_string!("__ferrous_revoke_object_url"), 1, reg_revoke)?;
    context.eval(Source::from_bytes(BLOB_AND_CHANNEL_JS))?;

    // Worker(url)
    #[derive(Clone)]
    struct WorkerVfs(Option<VirtualFs>);
    impl Finalize for WorkerVfs {}
    unsafe impl Trace for WorkerVfs {
        boa_engine::gc::empty_trace!();
    }

    let worker_ctor_fn = NativeFunction::from_copy_closure_with_captures(
        |_, args, wvfs, ctx| {
            let spec = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            let code_bytes = wvfs
                .0
                .as_ref()
                .and_then(|v| v.get(&spec))
                .ok_or_else(|| {
                    JsNativeError::error().with_message(format!("Worker script not found: {spec}"))
                })?;
            let code = String::from_utf8(code_bytes)
                .map_err(|e| JsNativeError::error().with_message(format!("Worker UTF-8 error: {e}")))?;

            let (to_worker_tx, mut to_worker_rx) = mpsc::unbounded_channel::<String>();
            let (from_worker_tx, from_worker_rx) = mpsc::unbounded_channel::<String>();
            let terminated = Arc::new(AtomicBool::new(false));
            let term_bg = terminated.clone();
            let vfs_bg = wvfs.0.clone();

            std::thread::spawn(move || {
                let Ok(mut rt) = WebRuntime::with_options(vfs_bg, None) else {
                    return;
                };
                let tx_bridge = from_worker_tx.clone();
                let _ = rt.context_mut().eval(Source::from_bytes(
                    r#"
                    globalThis.self = globalThis;
                    globalThis.onmessage = null;
                    "#,
                ));
                let post_fn = NativeFunction::from_fn_ptr(|_, args, c| {
                    let json_ctor = c.global_object().get(js_string!("JSON"), c)?;
                    let stringify = json_ctor
                        .as_object()
                        .and_then(|o| o.get(js_string!("stringify"), c).ok())
                        .and_then(|v| v.as_object())
                        .unwrap();
                    let s = stringify
                        .call(&json_ctor, &[args.get_or_undefined(0).clone()], c)?
                        .to_string(c)?
                        .to_std_string_escaped();
                    let _ = c
                        .global_object()
                        .get(js_string!("__ferrous_worker_out"), c)
                        .and_then(|f| {
                            f.as_object()
                                .unwrap()
                                .call(&JsValue::undefined(), &[JsValue::from(js_string!(s))], c)
                        });
                    Ok(JsValue::undefined())
                });

                #[derive(Clone)]
                struct OutTx(mpsc::UnboundedSender<String>);
                impl Finalize for OutTx {}
                unsafe impl Trace for OutTx {
                    boa_engine::gc::empty_trace!();
                }

                let out_fn = NativeFunction::from_copy_closure_with_captures(
                    |_, args, tx, c| {
                        let s = args.get_or_undefined(0).to_string(c)?.to_std_string_escaped();
                        let _ = tx.0.send(s);
                        Ok(JsValue::undefined())
                    },
                    OutTx(tx_bridge),
                );
                let _ = rt
                    .context_mut()
                    .register_global_callable(js_string!("__ferrous_worker_out"), 1, out_fn);
                let _ = rt
                    .context_mut()
                    .register_global_callable(js_string!("postMessage"), 1, post_fn);

                let _ = rt.eval_script(&code, Path::new(&spec));

                // Pump incoming messages from main thread until terminated or closed
                let tokio_rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                tokio_rt.block_on(async {
                    while !term_bg.load(Ordering::Relaxed) {
                        let Some(msg_json) = to_worker_rx.recv().await else {
                            break;
                        };
                        if term_bg.load(Ordering::Relaxed) {
                            break;
                        }
                        let dispatch = format!(
                            "if (typeof self.onmessage === 'function') self.onmessage({{ data: JSON.parse({msg_json:?}) }});"
                        );
                        let _ = rt.eval_script(&dispatch, Path::new(&spec));
                    }
                });
            });

            let post_to_worker = NativeFunction::from_fn_ptr(|this, args, c| {
                let obj = this.as_object().unwrap();
                let handle = obj.downcast_ref::<WorkerHandle>().unwrap();
                if handle.terminated.load(Ordering::Relaxed) {
                    return Ok(JsValue::undefined());
                }
                let json_ctor = c.global_object().get(js_string!("JSON"), c)?;
                let stringify = json_ctor
                    .as_object()
                    .and_then(|o| o.get(js_string!("stringify"), c).ok())
                    .and_then(|v| v.as_object())
                    .unwrap();
                let s = stringify
                    .call(&json_ctor, &[args.get_or_undefined(0).clone()], c)?
                    .to_string(c)?
                    .to_std_string_escaped();
                let _ = handle.to_worker.send(s);
                Ok(JsValue::undefined())
            });

            let terminate_fn = NativeFunction::from_fn_ptr(|this, _, _| {
                let obj = this.as_object().unwrap();
                let handle = obj.downcast_ref::<WorkerHandle>().unwrap();
                handle.terminated.store(true, Ordering::Relaxed);
                Ok(JsValue::undefined())
            });

            let worker_obj = ObjectInitializer::with_native_data(
                WorkerHandle {
                    to_worker: to_worker_tx,
                    terminated: terminated.clone(),
                },
                ctx,
            )
            .property(
                js_string!("onmessage"),
                JsValue::null(),
                Attribute::WRITABLE | Attribute::CONFIGURABLE,
            )
            .function(post_to_worker, js_string!("postMessage"), 1)
            .function(terminate_fn, js_string!("terminate"), 0)
            .build();

            schedule_worker_pump(worker_obj.clone(), terminated, from_worker_rx, ctx);
            Ok(worker_obj.into())
        },
        WorkerVfs(vfs),
    );

    let worker_ctor = FunctionObjectBuilder::new(context.realm(), worker_ctor_fn)
        .name(js_string!("Worker"))
        .length(1)
        .constructor(true)
        .build();

    context.register_global_property(
        js_string!("Worker"),
        worker_ctor,
        Attribute::WRITABLE | Attribute::CONFIGURABLE,
    )?;

    Ok(())
}

const BLOB_AND_CHANNEL_JS: &str = r#"
(function (global) {
  class Blob {
    #bytes;
    type;
    constructor(parts = [], options = {}) {
      this.type = String((options && options.type) || "");
      const enc = new global.TextEncoder();
      const chunks = [];
      let total = 0;
      for (const p of parts) {
        let u8;
        if (p instanceof ArrayBuffer) {
          u8 = new Uint8Array(p);
        } else if (ArrayBuffer.isView(p)) {
          u8 = new Uint8Array(p.buffer, p.byteOffset, p.byteLength);
        } else if (p instanceof Blob) {
          u8 = p._bytes;
        } else {
          u8 = enc.encode(String(p));
        }
        chunks.push(u8);
        total += u8.byteLength;
      }
      this.#bytes = new Uint8Array(total);
      let off = 0;
      for (const c of chunks) {
        this.#bytes.set(c, off);
        off += c.byteLength;
      }
    }
    get _bytes() { return this.#bytes; }
    get size() { return this.#bytes.byteLength; }
    async text() { return new global.TextDecoder().decode(this.#bytes); }
    async arrayBuffer() { return this.#bytes.slice().buffer; }
  }

  class File extends Blob {
    name;
    lastModified;
    constructor(parts, name, options = {}) {
      super(parts, options);
      this.name = String(name);
      this.lastModified = Number((options && options.lastModified) || Date.now());
    }
  }

  class FileReader {
    result = null;
    onload = null;
    readAsText(blob) {
      blob.text().then((txt) => {
        this.result = txt;
        if (typeof this.onload === "function") this.onload({ target: this });
      });
    }
    readAsArrayBuffer(blob) {
      blob.arrayBuffer().then((buf) => {
        this.result = buf;
        if (typeof this.onload === "function") this.onload({ target: this });
      });
    }
  }

  if (typeof global.URL === "function") {
    global.URL.createObjectURL = function (blob) {
      return global.__ferrous_create_object_url(blob._bytes);
    };
    global.URL.revokeObjectURL = function (url) {
      global.__ferrous_revoke_object_url(String(url));
    };
  }

  class MessagePort {
    #peer = null;
    onmessage = null;
    _bind(peer) { this.#peer = peer; }
    postMessage(data) {
      const peer = this.#peer;
      if (!peer) return;
      const cloned = global.structuredClone(data);
      global.queueMicrotask(() => {
        if (typeof peer.onmessage === "function") peer.onmessage({ data: cloned });
      });
    }
    start() {}
    close() { this.#peer = null; }
  }

  class MessageChannel {
    port1 = new MessagePort();
    port2 = new MessagePort();
    constructor() {
      this.port1._bind(this.port2);
      this.port2._bind(this.port1);
    }
  }

  global.Blob = Blob;
  global.File = File;
  global.FileReader = FileReader;
  global.MessagePort = MessagePort;
  global.MessageChannel = MessageChannel;
})(globalThis);
"#;
