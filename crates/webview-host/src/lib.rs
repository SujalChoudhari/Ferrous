//! Ferrous OS WebView Host (`wry` + `tao`) paired with FerricJS main-process execution.

pub mod ipc;
pub mod protocol;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

use boa_engine::{JsError, builtins::promise::PromiseState};
use ferrous_web_runtime::{WebRuntime, format_js_error, virtual_fs::VirtualFs};
use ipc::{
    FERROUS_INIT_JS, HostEvent, IpcInvokeRequest, format_ipc_event_js, format_ipc_response_js,
};
use protocol::serve_ferrous_request;
use tao::{
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    window::WindowBuilder,
};
use wry::{WebContext, WebViewBuilder};

/// Target loaded into the OS WebView.
#[derive(Debug, Clone)]
pub enum WebViewTarget {
    /// Serve embedded `VirtualFs` from `ferrous://localhost/index.html`.
    VirtualApp,
    /// Load a live `http(s)://` URL directly in the OS WebView.
    Url(String),
}

pub type RuntimeHook = Box<dyn FnOnce(&mut WebRuntime, EventLoopProxy<HostEvent>) + Send>;

/// Configuration for launching a Ferrous WebView application.
pub struct WebViewConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub target: WebViewTarget,
    pub vfs: Option<VirtualFs>,
    pub main_script: Option<(String, String, bool)>,
    pub preload_js: Option<String>,
    pub storage_dir: Option<PathBuf>,
    pub devtools: bool,
    pub runtime_hook: Option<RuntimeHook>,
}

impl Default for WebViewConfig {
    fn default() -> Self {
        Self {
            title: "Ferrous".to_string(),
            width: 1100,
            height: 760,
            target: WebViewTarget::VirtualApp,
            vfs: None,
            main_script: None,
            preload_js: None,
            storage_dir: None,
            devtools: false,
            runtime_hook: None,
        }
    }
}

/// Spawn the FerricJS main-process thread and return an `mpsc::Sender<IpcInvokeRequest>`.
pub fn spawn_main_process(
    vfs: Option<VirtualFs>,
    storage_dir: Option<PathBuf>,
    main_script: Option<(String, String, bool)>,
    proxy: EventLoopProxy<HostEvent>,
    runtime_hook: Option<RuntimeHook>,
) -> mpsc::Sender<IpcInvokeRequest> {
    let (tx, rx) = mpsc::channel::<IpcInvokeRequest>();

    std::thread::spawn(move || {
        let mut runtime = match WebRuntime::with_options(vfs, storage_dir.as_deref()) {
            Ok(rt) => rt,
            Err(err) => {
                eprintln!(
                    "ferrous-main: failed to initialize WebRuntime: {}",
                    format_js_error(&err)
                );
                return;
            }
        };

        let proxy_emit = proxy.clone();
        runtime.set_ipc_emitter(Arc::new(move |event, payload_json| {
            let js = format_ipc_event_js(event, payload_json);
            let _ = proxy_emit.send_event(HostEvent::EvalInWebView(js));
        }));

        if let Some(hook) = runtime_hook {
            hook(&mut runtime, proxy.clone());
        }

        if let Some((path_str, source, is_module)) = main_script {
            let p = Path::new(&path_str);
            if is_module {
                match runtime.eval_module(&source, p) {
                    Ok(PromiseState::Rejected(reason)) => {
                        let err = JsError::from_opaque(reason);
                        eprintln!(
                            "ferrous-main: unhandled rejection in {path_str}: {}",
                            format_js_error(&err)
                        );
                    }
                    Err(err) => {
                        eprintln!(
                            "ferrous-main: error in {path_str}: {}",
                            format_js_error(&err)
                        );
                    }
                    _ => {}
                }
            } else if let Err(err) = runtime.eval_script(&source, p) {
                eprintln!(
                    "ferrous-main: error in {path_str}: {}",
                    format_js_error(&err)
                );
            }
        }

        while let Ok(req) = rx.recv() {
            let payload_str = req.payload.to_string();
            let res = runtime.invoke_ipc_handler(&req.method, &payload_str);
            let js = format_ipc_response_js(
                req.id,
                res.as_deref().map_err(String::as_str),
            );
            let _ = proxy.send_event(HostEvent::EvalInWebView(js));
        }
    });

    tx
}

/// Open the native OS WebView window and run the `tao` event loop until closed.
pub fn run_webview(config: WebViewConfig) -> Result<(), String> {
    let event_loop = EventLoopBuilder::<HostEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let ipc_tx = spawn_main_process(
        config.vfs.clone(),
        config.storage_dir.clone(),
        config.main_script,
        proxy,
        config.runtime_hook,
    );

    let window = WindowBuilder::new()
        .with_title(&config.title)
        .with_inner_size(tao::dpi::LogicalSize::new(config.width, config.height))
        .build(&event_loop)
        .map_err(|e| format!("failed to build window: {e}"))?;

    let mut web_context = WebContext::new(config.storage_dir);
    let mut init_script = FERROUS_INIT_JS.to_string();
    if let Some(preload) = config.preload_js {
        init_script.push('\n');
        init_script.push_str(&preload);
    }

    let vfs_for_proto = config.vfs.unwrap_or_default();
    let mut builder = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_initialization_script(&init_script)
        .with_devtools(config.devtools)
        .with_custom_protocol("ferrous".to_string(), move |_id, request| {
            serve_ferrous_request(&vfs_for_proto, &request)
        })
        .with_ipc_handler(move |req| {
            if let Ok(parsed) = serde_json::from_str::<IpcInvokeRequest>(req.body()) {
                let _ = ipc_tx.send(parsed);
            }
        });

    builder = match config.target {
        WebViewTarget::VirtualApp => builder.with_url("ferrous://localhost/index.html"),
        WebViewTarget::Url(url) => builder.with_url(url),
    };

    #[cfg(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android"
    ))]
    let webview = builder
        .build(&window)
        .map_err(|e| format!("failed to build webview: {e}"))?;

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android"
    )))]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window.default_vbox().ok_or("missing GTK default_vbox")?;
        builder
            .build_gtk(vbox)
            .map_err(|e| format!("failed to build GTK webview: {e}"))?
    };

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(host_ev) => match host_ev {
                HostEvent::EvalInWebView(js) => {
                    let _ = webview.evaluate_script(&js);
                }
                HostEvent::SetTitle(title) => {
                    window.set_title(&title);
                }
                HostEvent::LoadUrl(url) => {
                    let _ = webview.load_url(&url);
                }
                HostEvent::Quit => {
                    *control_flow = ControlFlow::Exit;
                }
            },
            _ => {}
        }
    });
}
