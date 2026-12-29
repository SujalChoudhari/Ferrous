//! Ferrous Web Runtime
//!
//! Hosts the FerricJS ECMAScript engine on a Tokio async event loop and registers
//! Web Platform APIs across M1–M6 (`setTimeout`, `fetch`, `WebSocket`, `crypto`,
//! `localStorage`, `indexedDB`, `WebAssembly`, `document`/DOM, `MutationObserver`,
//! `ResizeObserver`, `Worker`, `Blob`, `MessageChannel`, `caches`, `navigator.serviceWorker`).

pub mod abort;
pub mod crypto;
pub mod dom_bridge;
pub mod event_loop;
pub mod ferrous_ipc;
pub mod fetch;
pub mod m7_apis;
pub mod performance;
pub mod service_worker_and_cookies;
pub mod storage;
pub mod url_search_params;
pub mod virtual_fs;
pub mod wasm;
pub mod websocket;
pub mod workers_and_blobs;

use std::{cell::RefCell, collections::BTreeMap, path::Path, rc::Rc};

use boa_engine::{JsError, JsResult, JsValue, builtins::promise::PromiseState, js_string};
use dom_bridge::SharedDocument;
use event_loop::{TokioJobExecutor, WebHostHooks};
use ferricjs::{Context, evaluate_module, evaluate_script, host::HostModuleLoader, run_jobs};
use ferrous_dom_engine::Document;
use ferrous_ipc::{EmitCallback, SharedIpcEmitter};
use fetch::SharedCookieJar;
use virtual_fs::VirtualModuleLoader;
pub use virtual_fs::VirtualFs;

/// Isolated web-host JavaScript runtime backed by FerricJS, Tokio, and `ferrous-dom-engine`.
pub struct WebRuntime {
    context: Context,
    hooks: Rc<WebHostHooks>,
    #[allow(dead_code)]
    executor: Rc<TokioJobExecutor>,
    vfs: Option<VirtualFs>,
    doc: SharedDocument,
    ipc_emitter: SharedIpcEmitter,
}

impl WebRuntime {
    /// Create a new web runtime with default persistent storage and no virtual filesystem.
    pub fn new() -> JsResult<Self> {
        let storage_dir = storage::default_storage_dir();
        Self::with_options(None, storage_dir.as_deref())
    }

    /// Create a new web runtime with an optional `VirtualFs` (for bundled web apps)
    /// and an optional persistent `storage_dir` (for `localStorage` and `indexedDB`).
    pub fn with_options(vfs: Option<VirtualFs>, storage_dir: Option<&Path>) -> JsResult<Self> {
        Self::with_bundle_options(vfs, storage_dir, None)
    }

    /// Create a new web runtime with `VirtualFs`, persistent `storage_dir`, and optional remote `base_origin`.
    pub fn with_bundle_options(
        vfs: Option<VirtualFs>,
        storage_dir: Option<&Path>,
        base_origin: Option<String>,
    ) -> JsResult<Self> {
        let executor = Rc::new(TokioJobExecutor::new());
        let hooks = Rc::new(WebHostHooks::default());
        let doc = SharedDocument(Rc::new(RefCell::new(Document::new("Ferrous"))));
        let cookies = SharedCookieJar(Rc::new(RefCell::new(BTreeMap::new())));
        let ipc_emitter = SharedIpcEmitter::default();

        let mut builder = Context::builder()
            .job_executor(executor.clone())
            .host_hooks(hooks.clone());

        builder = if let Some(ref v) = vfs {
            builder.module_loader(Rc::new(VirtualModuleLoader::new(v.clone())))
        } else {
            builder.module_loader(Rc::new(HostModuleLoader::default()))
        };

        let mut context = builder.build()?;

        boa_wintertc::register(None, &mut context)?;
        boa_runtime::register_extensions(
            (
                boa_runtime::extensions::EncodingExtension,
                boa_runtime::extensions::UrlExtension,
            ),
            None,
            &mut context,
        )?;
        performance::register(&mut context)?;
        url_search_params::register(&mut context)?;
        abort::register(&mut context)?;
        crypto::register(&mut context)?;
        storage::register(&mut context, storage_dir)?;
        dom_bridge::register(&mut context, doc.clone(), vfs.clone())?;
        workers_and_blobs::register(&mut context, vfs.clone())?;
        m7_apis::register(&mut context)?;
        fetch::register(&mut context, vfs.clone(), base_origin, cookies)?;
        websocket::register(&mut context)?;
        wasm::register(&mut context)?;
        ferrous_ipc::register(&mut context, ipc_emitter.clone())?;
        service_worker_and_cookies::register(&mut context)?;

        Ok(Self {
            context,
            hooks,
            executor,
            vfs,
            doc,
            ipc_emitter,
        })
    }

    /// Access the virtual filesystem, if configured.
    pub fn virtual_fs(&self) -> Option<&VirtualFs> {
        self.vfs.as_ref()
    }

    /// Access the shared `Document` for DOM inspection, layout, or rendering.
    pub fn document(&self) -> SharedDocument {
        self.doc.clone()
    }

    /// Load an HTML document string into the runtime's `Document`, and hydrate
    /// initial `<link rel="stylesheet">` and `<img src="...">` assets from `VirtualFs`.
    pub fn load_html(&mut self, html: &str) {
        let mut doc = self.doc.0.borrow_mut();
        doc.load_html(html);
        if let Some(vfs) = &self.vfs {
            // Load <link rel="stylesheet" href="..."> from VirtualFs
            let link_ids = doc.tree.query_selector_all(doc.tree.root, "link");
            let mut css_paths = Vec::new();
            for id in link_ids {
                if let Some(n) = doc.tree.nodes.get(&id)
                    && n.attrs
                        .get("rel")
                        .is_some_and(|r| r.to_ascii_lowercase().contains("stylesheet"))
                    && let Some(href) = n.attrs.get("href")
                {
                    css_paths.push(href.clone());
                }
            }
            for href in css_paths {
                let norm = href.split(['?', '#']).next().unwrap_or(&href).trim();
                let key = if norm.starts_with('/') {
                    norm.to_string()
                } else if let Some(rest) = norm.strip_prefix("./") {
                    format!("/{rest}")
                } else {
                    format!("/{norm}")
                };
                if let Some(bytes) = vfs.get(&key)
                    && let Ok(css) = String::from_utf8(bytes)
                {
                    doc.add_stylesheet(&css);
                }
            }
            // Decode initial <img src="..."> from VirtualFs
            let img_ids = doc.tree.query_selector_all(doc.tree.root, "img");
            let mut img_srcs = Vec::new();
            for id in img_ids {
                if let Some(src) = doc.tree.get_attribute(id, "src") {
                    img_srcs.push(src);
                }
            }
            for src in img_srcs {
                if let Some(bytes) = vfs.get(&src) {
                    let _ = doc.register_image(&src, &bytes);
                }
            }
        }
    }

    /// Render the current DOM + layout to an RGBA8 framebuffer (`width * height * 4`).
    pub fn render_rgba(&mut self) -> Vec<u8> {
        self.doc.0.borrow_mut().render_rgba()
    }

    /// Returns `true` if the DOM or styles have changed since the last render.
    pub fn is_dirty(&self) -> bool {
        self.doc.0.borrow().dirty
    }

    /// Inject a CSS stylesheet (e.g. from `<link rel="stylesheet">`) into `<head>`.
    pub fn inject_stylesheet(&mut self, css: &str) {
        self.doc.0.borrow_mut().add_stylesheet(css);
    }

    /// Handle keyboard text input on the currently focused `<input>` element.
    pub fn dispatch_key(&mut self, text: &str) -> JsResult<()> {
        let script = format!(
            r#"(function(){{
                var ae = document.activeElement;
                if (!ae) return;
                var k = {text:?};
                ae.dispatchEvent(new KeyboardEvent("keydown", {{ key: k }}));
                if (ae.tagName === "INPUT") {{
                    if (k === "\b" || k === "\u0008") {{
                        ae.value = ae.value.slice(0, -1);
                    }} else if (k !== "\r" && k !== "\n") {{
                        ae.value = ae.value + k;
                    }}
                    ae.dispatchEvent(new InputEvent("input", {{ data: k }}));
                }}
                ae.dispatchEvent(new KeyboardEvent("keyup", {{ key: k }}));
            }})()"#
        );
        evaluate_script(&mut self.context, &script, Path::new("/__host_key.js"))?;
        self.drain_event_loop()
    }

    /// Hit-test `(x, y)` in the current layout and dispatch a bubbling DOM `click` event.
    pub fn dispatch_click_at(&mut self, x: f32, y: f32) -> JsResult<()> {
        let hit = self.doc.0.borrow_mut().hit_test(x, y);
        if let Some(node_id) = hit {
            let script = format!(
                "(function(){{ var el = globalThis.__ferrous_wrap_node({node_id}); if (el && el.click) el.click(); }})()"
            );
            evaluate_script(&mut self.context, &script, Path::new("/__host_click.js"))?;
            self.drain_event_loop()?;
        }
        Ok(())
    }

    /// Resize the viewport and notify all registered `ResizeObserver`s.
    pub fn dispatch_resize(&mut self, width: u32, height: u32) -> JsResult<()> {
        {
            let mut doc = self.doc.0.borrow_mut();
            doc.viewport_width = width;
            doc.viewport_height = height;
            doc.layout();
        }
        let fn_val = self
            .context
            .global_object()
            .get(js_string!("__ferrous_dispatch_resize"), &mut self.context)?;
        if let Some(f) = fn_val.as_object() {
            f.call(&JsValue::undefined(), &[], &mut self.context)?;
        }
        self.drain_event_loop()
    }

    /// Evaluate a classic script inside the web host context and drive the event loop
    /// until all timers, microtasks, and async jobs complete.
    pub fn eval_script(&mut self, source: &str, origin_path: &Path) -> JsResult<JsValue> {
        let value = evaluate_script(&mut self.context, source, origin_path)?;
        self.drain_event_loop()?;
        Ok(value)
    }

    /// Evaluate an ES module inside the web host context and drive the event loop
    /// until all timers, microtasks, and async jobs complete.
    pub fn eval_module(&mut self, source: &str, origin_path: &Path) -> JsResult<PromiseState> {
        let promise = evaluate_module(&mut self.context, source, origin_path)?;
        self.drain_event_loop()?;
        Ok(promise.state())
    }

    /// Drive the event loop until idle and surface any unhandled promise rejection.
    pub fn drain_event_loop(&mut self) -> JsResult<()> {
        run_jobs(&mut self.context)?;
        if let Some(rejection) = self.hooks.take_unhandled_rejection(&mut self.context) {
            return Err(rejection);
        }
        Ok(())
    }

    /// Set the callback invoked when main-process JS calls `ferrous.emit(event, payload)`.
    pub fn set_ipc_emitter(&mut self, cb: EmitCallback) {
        *self.ipc_emitter.0.borrow_mut() = Some(cb);
    }

    /// Invoke a `ferrous.handle(method, fn)` handler and return the JSON result.
    pub fn invoke_ipc_handler(&mut self, method: &str, payload_json: &str) -> Result<String, String> {
        let hooks = self.hooks.clone();
        ferrous_ipc::dispatch_ipc_invoke(
            &mut self.context,
            &mut |ctx| {
                run_jobs(ctx)?;
                if let Some(rejection) = hooks.take_unhandled_rejection(ctx) {
                    return Err(rejection);
                }
                Ok(())
            },
            method,
            payload_json,
        )
    }

    /// Access the underlying FerricJS/Boa context for registering additional Web APIs.
    pub fn context_mut(&mut self) -> &mut Context {
        &mut self.context
    }
}

/// Format a `JsError` cleanly for CLI diagnostics.
pub fn format_js_error(err: &JsError) -> String {
    err.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_basic_script_and_rejects_standalone_host_modules() {
        let mut rt = WebRuntime::with_options(None, None).expect("web runtime initializes");
        let val = rt
            .eval_script("21 * 2", Path::new("/index.js"))
            .expect("script evaluates");
        assert_eq!(val.as_number(), Some(42.0));

        rt.eval_script(
            r#"
            var rejected = false;
            import("ferric:fs").catch(() => { rejected = true; });
            "#,
            Path::new("/app.js"),
        )
        .expect("script evaluates");
        let caught = rt
            .eval_script("rejected", Path::new("/app.js"))
            .expect("reads flag");
        assert_eq!(caught.as_boolean(), Some(true));
    }
}
