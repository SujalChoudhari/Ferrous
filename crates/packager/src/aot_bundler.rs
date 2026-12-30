//! FerricJS Direct AOT + Hybrid FerricVM packager (`--aot`).
//!
//! ZERO Boa engine. ZERO V8 executing app JS.
//! - Static build-time scripts are lowered via `shipment emit-module` into pure Rust modules
//!   (`src/bundle_0.rs` .. `src/bundle_N.rs`) compiled directly into native machine code.
//! - Runtime-generated JS (`eval`, `new Function`, dynamic `<script src>`) compiles & runs
//!   inside `src/ferric_vm/`.
//! - UI is driven over typed DOM patches pushed to either the zero-app-JS WebView2 painter
//!   (`painter.html`) or pure-Rust `ferrous-dom-engine`.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::bundler::{EntryScript, discover_bundle};

const WEB_HOST_RS: &str = include_str!("../templates/aot_web_host/web_host.rs");
const WEB_APIS_RS: &str = include_str!("../templates/aot_web_host/web_apis.rs");
const PAINTER_HTML: &str = include_str!("../templates/aot_web_host/painter.html");

#[derive(Debug, Clone)]
pub struct AotBuildOptions {
    pub release: bool,
    pub webview_paint: bool,
    pub devtools: bool,
}

fn find_shipment_bin() -> Result<PathBuf, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let manifest_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent());
    let bin_name = format!("shipment{}", std::env::consts::EXE_SUFFIX);
    let mut candidates = Vec::new();
    if let Some(d) = exe_dir {
        candidates.push(d.join(&bin_name));
    }
    if let Some(root) = manifest_root {
        candidates.push(root.join("target/release").join(&bin_name));
        candidates.push(root.join("target/debug").join(&bin_name));
    }
    for c in candidates {
        if c.is_file() {
            return Ok(c);
        }
    }
    Err(format!(
        "shipment binary not found; build it with `cargo build --manifest-path vendor/ferricjs/Cargo.toml --release --bin shipment`"
    ))
}

pub fn build_aot_bundle(
    target: &Path,
    output: &Path,
    opts: &AotBuildOptions,
) -> Result<(), String> {
    let shipment = find_shipment_bin()?;
    let ws_root = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!(
            "_aot_ws_{}",
            output
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("app")
        ));
    fs::create_dir_all(&ws_root).map_err(|e| format!("mkdir ws_root: {e}"))?;
    let discover_dir = ws_root.join("assets");
    if discover_dir.exists() {
        let _ = fs::remove_dir_all(&discover_dir);
    }
    fs::create_dir_all(&discover_dir).map_err(|e| format!("mkdir assets: {e}"))?;
    let bundle = discover_bundle(target, &discover_dir)?;

    // 1. Write shared `ferric_rt` library crate (runtime + ferric_vm), compiled ONCE and cached.
    let rt_dir = ws_root.join("ferric_rt");
    let rt_src = rt_dir.join("src");
    fs::create_dir_all(&rt_src).map_err(|e| format!("mkdir ferric_rt/src: {e}"))?;
    let status = Command::new(&shipment)
        .args(["emit-runtime", "-o"])
        .arg(&rt_src)
        .status()
        .map_err(|e| format!("failed to run shipment emit-runtime: {e}"))?;
    if !status.success() {
        return Err(format!("shipment emit-runtime failed with {status}"));
    }
    fs::write(
        rt_src.join("lib.rs"),
        "#![allow(unused_imports, unused_variables, unused_mut, dead_code, private_interfaces)]\npub mod runtime;\npub mod ferric_vm;\n",
    )
    .map_err(|e| format!("write ferric_rt/src/lib.rs: {e}"))?;
    fs::write(
        rt_dir.join("Cargo.toml"),
        r#"[package]
name = "ferric_rt"
version = "0.1.0"
edition = "2024"

[features]
default = ["parser"]
parser = ["dep:boa_ast", "dep:boa_interner", "dep:boa_parser"]

[dependencies]
icu_normalizer = "=2.3.0"
num-bigint = "=0.4.8"
regress = { version = "=0.12.0", features = ["utf16"] }
ryu-js = "=1.0.4"
temporal_rs = { version = "=0.2.6", default-features = false, features = ["std", "float64_representable_durations"] }
timezone_provider = { version = "=0.2.6", default-features = false }
boa_ast = { version = "=0.22.0", optional = true }
boa_interner = { version = "=0.22.0", optional = true }
boa_parser = { version = "=0.22.0", optional = true }
"#,
    )
    .map_err(|e| format!("write ferric_rt/Cargo.toml: {e}"))?;

    // 2. Write Ferrous native Web host app crate
    let app_dir = ws_root.join("app");
    let src_dir = app_dir.join("src");
    fs::create_dir_all(&src_dir).map_err(|e| format!("mkdir app/src: {e}"))?;
    fs::write(src_dir.join("web_host.rs"), WEB_HOST_RS)
        .map_err(|e| format!("write web_host.rs: {e}"))?;
    fs::write(src_dir.join("web_apis.rs"), WEB_APIS_RS)
        .map_err(|e| format!("write web_apis.rs: {e}"))?;
    fs::write(src_dir.join("painter.html"), PAINTER_HTML)
        .map_err(|e| format!("write painter.html: {e}"))?;

    // 3. Lower EVERY static JS entry into its own parallel Cargo crate `bundle_{idx}`
    let js_scratch = ws_root.join("js_inputs");
    fs::create_dir_all(&js_scratch).map_err(|e| format!("mkdir js_inputs: {e}"))?;
    let bundles_root = ws_root.join("bundles");
    fs::create_dir_all(&bundles_root).map_err(|e| format!("mkdir bundles: {e}"))?;
    let mut ws_members = vec!["\"ferric_rt\"".to_string(), "\"app\"".to_string()];
    let mut bundle_deps = String::new();
    let mut run_calls = String::new();
    let mut lowered_count = 0usize;

    for (idx, entry) in bundle.entries.iter().enumerate() {
        let (code, label) = match entry {
            EntryScript::External { path, .. } => {
                let disk = bundle
                    .assets
                    .iter()
                    .find(|(vp, _)| vp == path)
                    .map(|(_, p)| p)
                    .ok_or_else(|| format!("missing script asset {path}"))?;
                let txt = fs::read_to_string(disk)
                    .map_err(|e| format!("read script {path}: {e}"))?;
                (txt, path.clone())
            }
            EntryScript::Inline { code, .. } => (code.clone(), format!("/__inline_{idx}.js")),
        };
        if code.trim().is_empty() {
            continue;
        }
        let js_file = js_scratch.join(format!("bundle_{idx}.js"));
        fs::write(&js_file, code.as_bytes()).map_err(|e| format!("write {label}: {e}"))?;
        let crate_name = format!("wa_bundle_{idx}");
        let bdir = bundles_root.join(&crate_name);
        let bsrc = bdir.join("src");
        fs::create_dir_all(&bsrc).map_err(|e| format!("mkdir {crate_name}/src: {e}"))?;
        let rs_file = bsrc.join("lib.rs");
        let emit_out = Command::new(&shipment)
            .args(["emit-module"])
            .arg(&js_file)
            .args(["-o"])
            .arg(&rs_file)
            .output()
            .map_err(|e| format!("failed to run shipment emit-module for {label}: {e}"))?;
        if !emit_out.status.success() {
            return Err(format!(
                "AOT lowering failed for {label}:\n{}",
                String::from_utf8_lossy(&emit_out.stderr)
            ));
        }
        fs::write(
            bdir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nferric_rt = {{ path = \"../../ferric_rt\" }}\n"
            ),
        )
        .map_err(|e| format!("write {crate_name}/Cargo.toml: {e}"))?;
        eprintln!(
            "[ferrous-aot] lowered {label} -> {crate_name} ({})",
            String::from_utf8_lossy(&emit_out.stdout).trim()
        );
        ws_members.push(format!("\"bundles/{crate_name}\""));
        bundle_deps.push_str(&format!(
            "{crate_name} = {{ path = \"../bundles/{crate_name}\" }}\n"
        ));
        run_calls.push_str(&format!(
            "    if let Err(err) = {crate_name}::run() {{ web_host::record_error({label:?}, &err.to_string()); }}\n"
        ));
        lowered_count += 1;
    }

    // 4. Register ONLY non-JS assets (HTML, CSS, images, SVG, WASM) — NO raw static JS shipped!
    let mut assets_code = String::new();
    for (vpath, disk_path) in &bundle.assets {
        let lower = vpath.to_ascii_lowercase();
        if lower.ends_with(".js") || lower.ends_with(".mjs") {
            continue;
        }
        assets_code.push_str(&format!(
            "    web_host::register_asset({vpath:?}, include_bytes!({:?}));\n",
            disk_path.display().to_string()
        ));
    }

    let base_origin = bundle
        .base_origin
        .as_deref()
        .unwrap_or("https://ferrous.local");

    let dom_engine_dir = fs::canonicalize(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("dom-engine"),
    )
    .map_err(|e| format!("canonicalize dom-engine: {e}"))?;

    let webview_deps = if opts.webview_paint {
        "tao = \"0.34\"\nwry = \"0.53\"\n"
    } else {
        ""
    };

    let root_cargo = format!(
        "[workspace]\nresolver = \"2\"\nmembers = [{}]\n\n[profile.dev]\ndebug = 0\n\n[profile.dev.package.ferric_rt]\nopt-level = 3\n\n[profile.dev.package.ferrous-aot-app]\nopt-level = 2\n\n[profile.release]\nlto = \"thin\"\nstrip = \"symbols\"\n",
        ws_members.join(", ")
    );
    fs::write(ws_root.join("Cargo.toml"), root_cargo)
        .map_err(|e| format!("write workspace Cargo.toml: {e}"))?;

    let cargo_toml = format!(
        r#"[package]
name = "ferrous-aot-app"
version = "0.1.0"
edition = "2024"

[dependencies]
aes = "0.8"
aes-gcm = "0.10"
base64 = "0.23"
cbc = {{ version = "0.1", features = ["alloc"] }}
ctr = "0.9"
ferric_rt = {{ path = "../ferric_rt" }}
ferrous-dom-engine = {{ path = {:?} }}
getrandom = "0.2"
hkdf = "0.12"
hmac = "0.12"
reqwest = {{ version = "0.12", default-features = false, features = ["rustls-tls", "blocking"] }}
ryu-js = "=1.0.4"
serde = {{ version = "1", features = ["derive"] }}
serde_json = "1"
sha2 = "0.10"
tungstenite = {{ version = "0.24", features = ["rustls-tls-webpki-roots"] }}
url = "2"
x25519-dalek = {{ version = "2", features = ["static_secrets"] }}
{bundle_deps}{webview_deps}
"#,
        dom_engine_dir.display().to_string()
    );
    fs::write(app_dir.join("Cargo.toml"), cargo_toml)
        .map_err(|e| format!("write app/Cargo.toml: {e}"))?;

    let build_rs = r#"fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" {
        if target_env == "msvc" {
            println!("cargo:rustc-link-arg-bins=/STACK:67108864");
        } else {
            println!("cargo:rustc-link-arg-bins=-Wl,--stack,67108864");
        }
    }
}
"#;
    fs::write(app_dir.join("build.rs"), build_rs)
        .map_err(|e| format!("write build.rs: {e}"))?;

    let gui_fn = if opts.webview_paint {
        format!(
            r#"
fn run_gui() -> Result<(), String> {{
    use tao::{{
        event::{{Event, WindowEvent}},
        event_loop::{{ControlFlow, EventLoopBuilder}},
        window::WindowBuilder,
    }};
    use wry::WebViewBuilder;
    let event_loop = EventLoopBuilder::<String>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let window = WindowBuilder::new()
        .with_title(web_host::title())
        .with_inner_size(tao::dpi::LogicalSize::new(1100u32, 760u32))
        .build(&event_loop)
        .map_err(|e| e.to_string())?;
    let painter_html = include_str!("painter.html");
    let webview = WebViewBuilder::new()
        .with_html(painter_html)
        .with_devtools({})
        .with_navigation_handler(|url| {{
            // Keep the painter shell pinned; route external http(s) navigations to the OS browser.
            if url.starts_with("http://") || url.starts_with("https://") {{
                web_host::open_external_url(&url);
                false
            }} else {{
                url == "about:blank" || url.starts_with("data:")
            }}
        }})
        .with_new_window_req_handler(|url, _| {{
            if url.starts_with("http://") || url.starts_with("https://") {{
                web_host::open_external_url(&url);
            }}
            wry::NewWindowResponse::Deny
        }})
        .with_ipc_handler(move |req| {{
            let _ = proxy.send_event(req.body().to_string());
        }})
        .build(&window)
        .map_err(|e| e.to_string())?;
    let mut painter_ready = false;
    let flush_patches = |wv: &wry::WebView| -> bool {{
        let patches = web_host::take_patches();
        if patches.is_empty() {{
            return false;
        }}
        for chunk in patches.chunks(256) {{
            if let Ok(batch) = serde_json::to_string(chunk) {{
                let _ = wv.evaluate_script(&format!("window.__ferrousApplyPatches && window.__ferrousApplyPatches({{batch}});"));
            }}
        }}
        true
    }};
    event_loop.run(move |event, _, control_flow| {{
        match event {{
            Event::WindowEvent {{ event: WindowEvent::CloseRequested, .. }} => {{
                *control_flow = ControlFlow::Exit;
                return;
            }}
            Event::UserEvent(raw) => {{
                if let Ok(msg) = serde_json::from_str::<serde_json::Value>(&raw) {{
                    match msg.get("kind").and_then(|v| v.as_str()) {{
                        Some("ready") => {{
                            painter_ready = true;
                        }}
                        Some("painter_err") => {{
                            eprintln!("[painter-err] {{}}", msg.get("msg").and_then(|v| v.as_str()).unwrap_or("?"));
                        }}
                        Some("open_external") => {{
                            if let Some(url) = msg.get("url").and_then(|v| v.as_str()) {{
                                web_host::open_external_url(url);
                            }}
                        }}
                        Some("ui_event") => {{
                            let ev_type = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
                            let tid = msg.get("targetId").and_then(|v| v.as_u64()).unwrap_or(0);
                            let href = msg.get("href").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                            let key = msg.get("key").and_then(|v| v.as_str()).unwrap_or("");
                            let val = msg.get("value").and_then(|v| v.as_str()).unwrap_or("");
                            let x = msg.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                            let y = msg.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                            web_host::dispatch_ui_event_with_href(tid, ev_type, key, val, x, y, href);
                        }}
                        Some("resize") => {{
                            let w = msg.get("width").and_then(|v| v.as_f64()).unwrap_or(1100.0);
                            let h = msg.get("height").and_then(|v| v.as_f64()).unwrap_or(760.0);
                            web_host::dispatch_resize(w, h);
                        }}
                        _ => {{}}
                    }}
                }}
            }}
            Event::MainEventsCleared => {{
                if !painter_ready {{
                    *control_flow = ControlFlow::WaitUntil(std::time::Instant::now() + std::time::Duration::from_millis(8));
                    return;
                }}
                let fired = web_host::drain_timers_and_jobs(64);
                let patched = flush_patches(&webview);
                let now = std::time::Instant::now();
                if fired || patched {{
                    *control_flow = ControlFlow::WaitUntil(now + std::time::Duration::from_millis(1));
                }} else if let Some(due) = web_host::next_timer_due() {{
                    let cap = now + std::time::Duration::from_millis(8);
                    *control_flow = ControlFlow::WaitUntil(due.max(now + std::time::Duration::from_millis(1)).min(cap));
                }} else {{
                    *control_flow = ControlFlow::WaitUntil(now + std::time::Duration::from_millis(12));
                }}
                return;
            }}
            _ => {{}}
        }}
        let now = std::time::Instant::now();
        *control_flow = ControlFlow::WaitUntil(now + std::time::Duration::from_millis(8));
    }});
}}
"#,
            opts.devtools
        )
    } else {
        r#"
fn run_gui() -> Result<(), String> {
    Ok(())
}
"#
        .to_string()
    };

    let main_rs = format!(
        r#"#![allow(unused_imports, dead_code, unused_variables)]
mod web_host;
{gui_fn}
fn main() -> std::process::ExitCode {{
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--trace") {{
        // SAFETY: called at startup before any threads spawn.
        unsafe {{ std::env::set_var("FERROUS_TRACE", "1"); }}
    }}
    let headless = args.iter().any(|a| a == "--headless");

    web_host::HOST.with(|h| {{
        let mut st = h.borrow_mut();
        st.trace = std::env::var_os("FERROUS_TRACE").is_some_and(|v| v != "0" && !v.is_empty());
    }});
    web_host::install_web_globals({base_origin:?});
{assets_code}
    if let Some(html_bytes) = web_host::HOST.with(|h| h.borrow().vfs.get("/index.html").cloned())
        && let Ok(html) = String::from_utf8(html_bytes)
    {{
        web_host::load_html(&html, Some({base_origin:?}));
    }}
    let _ = ferric_rt::ferric_vm::install_globals();
    {{
        let g = ferric_rt::runtime::global_this();
        let pk = ferric_rt::runtime::Value::static_utf8("prototype");
        let fk = ferric_rt::runtime::Value::static_utf8("Function");
        if let (Ok(raw_proto), Ok(vm_fn)) = (
            ferric_rt::runtime::get(&ferric_rt::runtime::function_constructor(), &pk),
            ferric_rt::runtime::get(&g, &fk),
        ) {{
            let _ = ferric_rt::runtime::set_property(&vm_fn, &pk, raw_proto, false);
        }}
    }}

{run_calls}
    // Execute any Meta/ServerJS <script type="application/json" data-sjs> payloads if present.
    {{
        let g = ferric_rt::runtime::global_this();
        let u = ferric_rt::runtime::Value::Undefined;
        let req = ferric_rt::runtime::get(&g, &ferric_rt::runtime::Value::static_utf8("require")).unwrap_or(u.clone());
        if req.is_callable() {{
            let err_g = ferric_rt::runtime::get(&g, &ferric_rt::runtime::Value::static_utf8("ErrorGuard")).unwrap_or(u.clone());
            let sgg = ferric_rt::runtime::get(&err_g, &ferric_rt::runtime::Value::static_utf8("skipGuardGlobal")).unwrap_or(u.clone());
            if sgg.is_callable() {{
                let _ = sgg.call_with_receiver(err_g, &[ferric_rt::runtime::Value::Bool(true)]);
            }}
            let json_obj = ferric_rt::runtime::get(&g, &ferric_rt::runtime::Value::static_utf8("JSON")).unwrap_or(u.clone());
            let json_parse = ferric_rt::runtime::get(&json_obj, &ferric_rt::runtime::Value::static_utf8("parse")).unwrap_or(u.clone());
            if let Ok(sjs_ctor) = req.call(&[ferric_rt::runtime::Value::static_utf8("ServerJS")])
                && let Ok(sjs_inst) = sjs_ctor.construct(&[])
            {{
                let handle_fn = ferric_rt::runtime::get(&sjs_inst, &ferric_rt::runtime::Value::static_utf8("handle")).unwrap_or(u.clone());
                let payloads: Vec<String> = web_host::HOST.with(|h| {{
                    let st = h.borrow();
                    st.tree
                        .query_selector_all(st.tree.root, "script[data-sjs]")
                        .into_iter()
                        .map(|id| st.tree.text_content(id))
                        .collect()
                }});
                for txt in &payloads {{
                    if let Ok(parsed) = json_parse.clone().call(&[ferric_rt::runtime::Value::text_vec(txt.encode_utf16().collect())]) {{
                        let _ = handle_fn.clone().call_with_receiver(sjs_inst.clone(), &[parsed]);
                    }}
                }}
            }}
        }}
    }}
    web_host::fire_dom_loaded();
    web_host::drain_timers_and_jobs(2000);

    let (errs, patches_len) = web_host::HOST.with(|h| {{
        let st = h.borrow();
        (st.error_log.len(), st.patches.len())
    }});
    eprintln!("[ferrous-aot] static_aot_bundles={lowered_count} errors={{errs}} patches={{patches_len}}");
    if headless {{
        web_host::HOST.with(|h| {{
            for e in h.borrow().error_log.iter().take(25) {{
                eprintln!("  [err] {{e}}");
            }}
        }});
        return std::process::ExitCode::SUCCESS;
    }}
    if let Err(e) = run_gui() {{
        eprintln!("ferrous-aot-app: gui error: {{e}}");
        return std::process::ExitCode::FAILURE;
    }}
    std::process::ExitCode::SUCCESS
}}
"#
    );
    fs::write(src_dir.join("main.rs"), main_rs).map_err(|e| format!("write main.rs: {e}"))?;

    // Notice: if `ws_root` already has compiled `bundle_i`, Cargo only recompiles changed crates!
    // Skip re-emitting `bundles` and `ferric_rt`? We check inside `write_if_changed` so mtimes stay fresh.
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| "failed to locate workspace root".to_string())?;
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("target"));

    let mut cmd = Command::new("cargo");
    cmd.arg("build")
        .arg("--manifest-path")
        .arg(ws_root.join("Cargo.toml"))
        .arg("-p")
        .arg("ferrous-aot-app")
        .env("CARGO_TARGET_DIR", &target_dir);
    if opts.release {
        cmd.arg("--release");
    }
    let status = cmd
        .status()
        .map_err(|e| format!("failed to invoke cargo build: {e}"))?;
    if !status.success() {
        return Err(format!("cargo build failed with status {status}"));
    }
    let profile = if opts.release { "release" } else { "debug" };
    let built_bin = target_dir
        .join(profile)
        .join(format!("ferrous-aot-app{}", std::env::consts::EXE_SUFFIX));
    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir output dir: {e}"))?;
    }
    fs::copy(&built_bin, output).map_err(|e| {
        format!(
            "failed to copy {} to {}: {e}",
            built_bin.display(),
            output.display()
        )
    })?;
    Ok(())
}
