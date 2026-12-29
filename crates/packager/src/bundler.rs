//! Web bundle ingest (`index.html` + assets) and standalone binary compiler.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, Clone)]
pub enum EntryScript {
    External { path: String, is_module: bool },
    Inline { code: String, is_module: bool },
}

#[derive(Debug)]
pub struct DiscoveredBundle {
    pub assets: Vec<(String, PathBuf)>,
    pub entries: Vec<EntryScript>,
    pub base_origin: Option<String>,
}

/// Collect all files in `dist_dir` (or fetch a live `http(s)://` URL) and discover entry scripts.
pub fn discover_bundle(target: &Path, scratch_dir: &Path) -> Result<DiscoveredBundle, String> {
    let target_str = target.to_string_lossy();
    if target_str.starts_with("http://") || target_str.starts_with("https://") {
        return ingest_live_site(&target_str, scratch_dir);
    }

    let root = fs::canonicalize(target)
        .map_err(|e| format!("failed to resolve {}: {e}", target.display()))?;
    if !root.is_dir() {
        return Err(format!("{} is not a directory", root.display()));
    }

    let mut assets = Vec::new();
    collect_files(&root, &root, &mut assets)?;
    assets.sort_by(|a, b| a.0.cmp(&b.0));

    let index_path = root.join("index.html");
    let entries = if index_path.is_file() {
        let html = fs::read_to_string(&index_path)
            .map_err(|e| format!("failed to read {}: {e}", index_path.display()))?;
        parse_html_scripts(&html)
    } else {
        let mut found = Vec::new();
        for (cand, is_mod) in [
            ("/main.mjs", true),
            ("/index.mjs", true),
            ("/main.js", false),
            ("/index.js", false),
        ] {
            if assets.iter().any(|(vp, _)| vp == cand) {
                found.push(EntryScript::External {
                    path: cand.to_string(),
                    is_module: is_mod,
                });
                break;
            }
        }
        found
    };

    if entries.is_empty() {
        return Err(format!(
            "no <script> entries found in {} (or fallback main.js/index.js)",
            root.display()
        ));
    }

    Ok(DiscoveredBundle {
        assets,
        entries,
        base_origin: None,
    })
}

fn ingest_live_site(site_url: &str, scratch_dir: &Path) -> Result<DiscoveredBundle, String> {
    let parsed = url::Url::parse(site_url).map_err(|e| format!("invalid URL {site_url}: {e}"))?;
    let origin = parsed.origin().ascii_serialization();
    let client = reqwest::blocking::Client::builder()
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .build()
        .map_err(|e| format!("reqwest client init failed: {e}"))?;

    let html = client
        .get(site_url)
        .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8")
        .header("Accept-Language", "en-US,en;q=0.9")
        .header("Sec-CH-UA", "\"Google Chrome\";v=\"131\", \"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\"")
        .header("Sec-CH-UA-Mobile", "?0")
        .header("Sec-CH-UA-Platform", "\"Windows\"")
        .header("Sec-Fetch-Dest", "document")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Site", "none")
        .header("Sec-Fetch-User", "?1")
        .header("Upgrade-Insecure-Requests", "1")
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.text())
        .map_err(|e| format!("failed to fetch {site_url}: {e}"))?;

    let ingest_dir = scratch_dir.join("ingested");
    fs::create_dir_all(&ingest_dir).map_err(|e| format!("mkdir ingested: {e}"))?;
    let index_disk = ingest_dir.join("index.html");
    fs::write(&index_disk, html.as_bytes()).map_err(|e| format!("write index.html: {e}"))?;

    let mut html_rewritten = html.clone();
    let mut assets = Vec::new();
    // Ingest external <link rel="stylesheet" href="..."> assets
    for (s_idx, css_href) in parse_html_stylesheets(&html).into_iter().enumerate() {
        let full_css_url = if css_href.starts_with("//") {
            parsed.join(&css_href)
        } else if css_href.starts_with("http://") || css_href.starts_with("https://") {
            url::Url::parse(&css_href)
        } else {
            parsed.join(css_href.trim_start_matches('/'))
        };
        if let Ok(css_url) = full_css_url
            && let Ok(resp) = client.get(css_url).send().and_then(|r| r.error_for_status())
            && let Ok(css_bytes) = resp.bytes()
        {
            let local_vpath = format!("/__ext/style_{s_idx}.css");
            let disk_path = ingest_dir.join(local_vpath.trim_start_matches('/'));
            if let Some(parent) = disk_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if fs::write(&disk_path, &css_bytes).is_ok() {
                html_rewritten = html_rewritten.replace(&css_href, &local_vpath);
                assets.push((local_vpath, disk_path));
            }
        }
    }
    fs::write(&index_disk, html_rewritten.as_bytes())
        .map_err(|e| format!("write index.html: {e}"))?;
    assets.insert(0, ("/index.html".to_string(), index_disk));
    let mut entries = parse_html_scripts(&html);

    for (idx, entry) in entries.iter_mut().enumerate() {
        if let EntryScript::External { path, .. } = entry {
            let is_remote = path.starts_with("http://")
                || path.starts_with("https://")
                || path.starts_with("//");
            let full_url = if path.starts_with("//") {
                parsed
                    .join(path)
                    .map_err(|e| format!("bad script url {path}: {e}"))?
            } else if is_remote {
                url::Url::parse(path).map_err(|e| format!("bad script url {path}: {e}"))?
            } else {
                parsed
                    .join(path.trim_start_matches('/'))
                    .map_err(|e| format!("bad script url {path}: {e}"))?
            };
            let bytes = client
                .get(full_url.clone())
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.bytes())
                .map_err(|e| format!("failed to fetch {full_url}: {e}"))?;
            let local_vpath = if is_remote {
                format!("/__ext/script_{idx}.js")
            } else {
                let clean = path.split(['?', '#']).next().unwrap_or(path);
                if clean.starts_with('/') {
                    clean.to_string()
                } else {
                    format!("/{clean}")
                }
            };
            let disk_path = ingest_dir.join(local_vpath.trim_start_matches('/'));
            if let Some(parent) = disk_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            fs::write(&disk_path, &bytes).map_err(|e| format!("write {local_vpath}: {e}"))?;
            assets.push((local_vpath.clone(), disk_path));
            *path = local_vpath;
        }
    }

    Ok(DiscoveredBundle {
        assets,
        entries,
        base_origin: Some(origin),
    })
}

fn collect_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let rd = fs::read_dir(dir)
        .map_err(|e| format!("failed to read directory {}: {e}", dir.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("dir entry error: {e}"))?;
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| format!("strip_prefix error: {e}"))?;
            let vpath = format!(
                "/{}",
                rel.components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/")
            );
            out.push((vpath, path));
        }
    }
    Ok(())
}

fn parse_html_stylesheets(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(rel_start) = lower[pos..].find("<link") {
        let tag_start = pos + rel_start;
        let Some(rel_gt) = lower[tag_start..].find('>') else {
            break;
        };
        let tag_end = tag_start + rel_gt;
        let open_tag = &html[tag_start..=tag_end];
        if extract_attr(open_tag, "rel")
            .is_some_and(|r| r.to_ascii_lowercase().contains("stylesheet"))
            && let Some(href) = extract_attr(open_tag, "href")
            && !href.trim().starts_with("data:")
        {
            out.push(href.trim().to_string());
        }
        pos = tag_end + 1;
    }
    out
}

/// Parse `<script ...>` tags from HTML in document order.
pub fn parse_html_scripts(html: &str) -> Vec<EntryScript> {
    let mut entries = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut pos = 0;

    while let Some(rel_start) = lower[pos..].find("<script") {
        let tag_start = pos + rel_start;
        let Some(rel_gt) = lower[tag_start..].find('>') else {
            break;
        };
        let tag_end = tag_start + rel_gt;
        let open_tag = &html[tag_start..=tag_end];
        let type_attr = extract_attr(open_tag, "type")
            .map(|v| v.split(';').next().unwrap_or(&v).trim().to_ascii_lowercase());
        let is_module = type_attr.as_deref() == Some("module");
        let is_js = match type_attr.as_deref() {
            None | Some("") | Some("module") | Some("text/javascript")
            | Some("application/javascript") | Some("application/x-javascript") => true,
            Some(_) => false,
        };
        let src = extract_attr(open_tag, "src");

        if let Some(rel_close) = lower[tag_end + 1..].find("</script>") {
            let close_start = tag_end + 1 + rel_close;
            let inner = html[tag_end + 1..close_start].trim();
            if is_js {
                if let Some(src_val) = src {
                    if let Some(inline_code) = decode_data_script_url(&src_val) {
                        entries.push(EntryScript::Inline {
                            code: inline_code,
                            is_module,
                        });
                    } else {
                        let norm = normalize_html_src(&src_val);
                        entries.push(EntryScript::External {
                            path: norm,
                            is_module,
                        });
                    }
                } else if !inner.is_empty() {
                    entries.push(EntryScript::Inline {
                        code: inner.to_string(),
                        is_module,
                    });
                }
            }
            pos = close_start + "</script>".len();
        } else {
            if is_js
                && let Some(src_val) = src
            {
                if let Some(inline_code) = decode_data_script_url(&src_val) {
                    entries.push(EntryScript::Inline {
                        code: inline_code,
                        is_module,
                    });
                } else {
                    entries.push(EntryScript::External {
                        path: normalize_html_src(&src_val),
                        is_module,
                    });
                }
            }
            pos = tag_end + 1;
        }
    }

    entries
}

fn decode_data_script_url(src: &str) -> Option<String> {
    let trimmed = src.trim();
    let rest = trimmed.strip_prefix("data:")?;
    let (meta, body) = rest.split_once(',')?;
    if meta.to_ascii_lowercase().contains(";base64") {
        use base64::Engine as _;
        let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(compact)
            .ok()?;
        String::from_utf8(bytes).ok()
    } else {
        Some(body.to_string())
    }
}

fn normalize_html_src(src: &str) -> String {
    let trimmed = src.trim();
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("//")
    {
        return trimmed.to_string();
    }
    let clean = trimmed.split(['?', '#']).next().unwrap_or(trimmed).trim();
    if let Some(rest) = clean.strip_prefix("./") {
        format!("/{rest}")
    } else if clean.starts_with('/') {
        clean.to_string()
    } else {
        format!("/{clean}")
    }
}

fn extract_attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{name}=");
    let idx = lower.find(&needle)?;
    let rest = tag[idx + needle.len()..].trim_start();
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"')?;
        Some(stripped[..end].to_string())
    } else if let Some(stripped) = rest.strip_prefix('\'') {
        let end = stripped.find('\'')?;
        Some(stripped[..end].to_string())
    } else {
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '>')
            .unwrap_or(rest.len());
        Some(rest[..end].to_string())
    }
}

/// Options for building a standalone Ferrous executable.
#[derive(Debug, Clone, Default)]
pub struct BuildOptions {
    pub release: bool,
    pub webview: bool,
    pub devtools: bool,
    pub main_script: Option<PathBuf>,
    pub preload_script: Option<PathBuf>,
    pub electron: bool,
}

/// Build a standalone native binary from `dist_dir` and write it to `output`.
#[allow(dead_code)]
pub fn build_bundle(
    dist_dir: &Path,
    output: &Path,
    release: bool,
) -> Result<(), String> {
    build_bundle_with_options(
        dist_dir,
        output,
        &BuildOptions {
            release,
            ..Default::default()
        },
    )
}

/// Build a standalone native binary from `dist_dir` (or URL / Electron app) with full options.
pub fn build_bundle_with_options(
    dist_dir: &Path,
    output: &Path,
    opts: &BuildOptions,
) -> Result<(), String> {
    let use_webview = opts.webview || opts.devtools || opts.electron;
    if use_webview {
        return build_webview_bundle(dist_dir, output, opts);
    }

    let release = opts.release;
    let temp = tempfile::Builder::new()
        .prefix("ferrous-build-")
        .tempdir()
        .map_err(|e| format!("failed to create temp dir: {e}"))?;
    let bundle = discover_bundle(dist_dir, temp.path())?;

    let web_runtime_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.join("crates/web-runtime"))
        .ok_or_else(|| "failed to locate crates/web-runtime".to_string())?;
    let web_runtime_dir = fs::canonicalize(&web_runtime_dir)
        .map_err(|e| format!("failed to canonicalize {}: {e}", web_runtime_dir.display()))?;
    let dom_engine_dir = fs::canonicalize(web_runtime_dir.parent().unwrap().join("dom-engine"))
        .map_err(|e| format!("failed to canonicalize dom-engine: {e}"))?;

    let cargo_toml = format!(
        r#"[package]
name = "ferrous-app"
version = "0.1.0"
edition = "2024"

[dependencies]
boa_engine = "=0.22.0"
ferrous-dom-engine = {{ path = {:?} }}
ferrous-web-runtime = {{ path = {:?} }}
"#,
        dom_engine_dir.display().to_string(),
        web_runtime_dir.display().to_string()
    );
    fs::write(temp.path().join("Cargo.toml"), cargo_toml)
        .map_err(|e| format!("write Cargo.toml: {e}"))?;

    let mut assets_code = String::new();
    for (vpath, disk_path) in &bundle.assets {
        assets_code.push_str(&format!(
            "        ({:?}, include_bytes!({:?}) as &[u8]),\n",
            vpath,
            disk_path.display().to_string()
        ));
    }

    let mut entries_code = String::new();
    for (idx, entry) in bundle.entries.iter().enumerate() {
        match entry {
            EntryScript::External { path, is_module } => {
                entries_code.push_str(&format!(
                    r#"    {{
        let bytes = vfs.get({path:?}).expect("embedded entry missing");
        let src = String::from_utf8(bytes).expect("entry must be UTF-8");
        run_entry(&mut runtime, &src, Path::new({path:?}), {is_module});
    }}
"#
                ));
            }
            EntryScript::Inline { code, is_module } => {
                let virtual_name = if *is_module {
                    format!("/__inline_{idx}.mjs")
                } else {
                    format!("/__inline_{idx}.js")
                };
                entries_code.push_str(&format!(
                    r#"    run_entry(&mut runtime, {code:?}, Path::new({virtual_name:?}), {is_module});
"#
                ));
            }
        }
    }

    let base_origin_expr = match &bundle.base_origin {
        Some(o) => format!("Some({o:?}.to_string())"),
        None => "None".to_string(),
    };

    let main_rs = format!(
        r#"use std::{{path::Path, process::ExitCode}};
use boa_engine::{{JsError, builtins::promise::PromiseState}};
use ferrous_dom_engine::window::{{WindowHost, has_display, run_window_loop}};
use ferrous_web_runtime::{{
    WebRuntime,
    format_js_error,
    storage::default_storage_dir,
    virtual_fs::VirtualFs,
}};

struct FerrousWindowHost {{
    runtime: WebRuntime,
}}

impl WindowHost for FerrousWindowHost {{
    fn render_rgba(&mut self, width: u32, height: u32) -> Vec<u8> {{
        {{
            let doc_rc = self.runtime.document();
            let mut doc = doc_rc.0.borrow_mut();
            doc.viewport_width = width;
            doc.viewport_height = height;
        }}
        self.runtime.render_rgba()
    }}
    fn on_click(&mut self, x: f32, y: f32) {{
        let _ = self.runtime.dispatch_click_at(x, y);
    }}
    fn on_resize(&mut self, width: u32, height: u32) {{
        let _ = self.runtime.dispatch_resize(width, height);
    }}
    fn on_tick(&mut self) {{
        let _ = self.runtime.drain_event_loop();
    }}
    fn is_dirty(&self) -> bool {{
        self.runtime.is_dirty()
    }}
    fn on_key(&mut self, text: &str) {{
        let _ = self.runtime.dispatch_key(text);
    }}
}}

fn run_entry(runtime: &mut WebRuntime, source: &str, path: &Path, is_module: bool) {{
    if is_module {{
        match runtime.eval_module(source, path) {{
            Ok(PromiseState::Fulfilled(_)) => {{}}
            Ok(PromiseState::Rejected(reason)) => {{
                let err = JsError::from_opaque(reason);
                eprintln!("ferrous-app: unhandled module rejection in {{}}: {{}}", path.display(), format_js_error(&err));
                std::process::exit(1);
            }}
            Ok(PromiseState::Pending) => {{
                eprintln!("ferrous-app: module {{}} remained pending", path.display());
                std::process::exit(1);
            }}
            Err(err) => {{
                eprintln!("ferrous-app: runtime error in {{}}: {{}}", path.display(), format_js_error(&err));
                std::process::exit(1);
            }}
        }}
    }} else if let Err(err) = runtime.eval_script(source, path) {{
        eprintln!("ferrous-app: runtime error in {{}}: {{}}", path.display(), format_js_error(&err));
        std::process::exit(1);
    }}
}}

fn main() -> ExitCode {{
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--trace") {{
        // SAFETY: called at startup before spawning any worker threads.
        unsafe {{ std::env::set_var("FERROUS_TRACE", "1"); }}
    }}
    let screenshot_path = args
        .windows(2)
        .find(|w| w[0] == "--screenshot")
        .map(|w| w[1].clone());
    let headless = args.iter().any(|a| a == "--headless") || screenshot_path.is_some() || !has_display();
    let vfs = VirtualFs::from_static(&[
{assets_code}    ]);
    let storage_dir = default_storage_dir();
    let mut runtime = match WebRuntime::with_bundle_options(Some(vfs.clone()), storage_dir.as_deref(), {base_origin_expr}) {{
        Ok(rt) => rt,
        Err(err) => {{
            eprintln!("ferrous-app: init failed: {{}}", format_js_error(&err));
            return ExitCode::FAILURE;
        }}
    }};

    if let Some(html_bytes) = vfs.get("/index.html")
        && let Ok(html) = String::from_utf8(html_bytes)
    {{
        runtime.load_html(&html);
    }}

{entries_code}
    if let Some(ref png_path) = screenshot_path {{
        if let Err(err) = runtime.document().0.borrow_mut().save_png(Path::new(png_path)) {{
            eprintln!("ferrous-app: screenshot error: {{err}}");
            return ExitCode::FAILURE;
        }}
        return ExitCode::SUCCESS;
    }}
    if !headless {{
        let title = runtime.document().0.borrow().title.clone();
        if let Err(err) = run_window_loop(title, 1024, 768, FerrousWindowHost {{ runtime }}) {{
            eprintln!("ferrous-app: window error: {{err}}");
            return ExitCode::FAILURE;
        }}
    }}
    ExitCode::SUCCESS
}}
"#
    );

    fs::create_dir_all(temp.path().join("src"))
        .map_err(|e| format!("mkdir src: {e}"))?;
    fs::write(temp.path().join("src/main.rs"), main_rs)
        .map_err(|e| format!("write main.rs: {e}"))?;

    // Windows defaults to a 1 MB main-thread stack; Boa/FerricJS needs >= 8 MB (especially in debug builds).
    let build_rs = r#"fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" {
        if target_env == "msvc" {
            println!("cargo:rustc-link-arg-bins=/STACK:16777216");
        } else {
            println!("cargo:rustc-link-arg-bins=-Wl,--stack,16777216");
        }
    }
}
"#;
    fs::write(temp.path().join("build.rs"), build_rs)
        .map_err(|e| format!("write build.rs: {e}"))?;

    // Reuse workspace target directory and lockfile if available so builds are fast & offline-friendly
    let workspace_root = web_runtime_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| "failed to locate workspace root".to_string())?;
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("target"));
    let lock_src = workspace_root.join("Cargo.lock");
    if lock_src.is_file() {
        let _ = fs::copy(&lock_src, temp.path().join("Cargo.lock"));
    }

    let mut cmd = Command::new("cargo");
    cmd.arg("build")
        .arg("--manifest-path")
        .arg(temp.path().join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", &target_dir);
    if release {
        cmd.arg("--release");
    }

    let status = cmd
        .status()
        .map_err(|e| format!("failed to invoke cargo build: {e}"))?;
    if !status.success() {
        return Err(format!("cargo build failed with status {status}"));
    }

    let profile = if release { "release" } else { "debug" };
    let built_bin = target_dir
        .join(profile)
        .join(format!("ferrous-app{}", std::env::consts::EXE_SUFFIX));
    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create output dir: {e}"))?;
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

fn build_webview_bundle(
    target: &Path,
    output: &Path,
    opts: &BuildOptions,
) -> Result<(), String> {
    let temp = tempfile::Builder::new()
        .prefix("ferrous-webview-build-")
        .tempdir()
        .map_err(|e| format!("failed to create temp dir: {e}"))?;

    let target_str = target.to_string_lossy();
    let is_url = target_str.starts_with("http://") || target_str.starts_with("https://");

    let mut app_title = "Ferrous App".to_string();
    let mut app_name = "ferrous-app".to_string();
    let mut resolved_main = opts.main_script.clone();
    let mut assets = Vec::new();

    if !is_url {
        let root = fs::canonicalize(target)
            .map_err(|e| format!("failed to resolve {}: {e}", target.display()))?;
        if !root.is_dir() {
            return Err(format!("{} is not a directory", root.display()));
        }

        if opts.electron {
            let pkg_path = root.join("package.json");
            if pkg_path.is_file() {
                let raw = fs::read_to_string(&pkg_path)
                    .map_err(|e| format!("failed to read {}: {e}", pkg_path.display()))?;
                let val: serde_json::Value = serde_json::from_str(&raw)
                    .map_err(|e| format!("failed to parse {}: {e}", pkg_path.display()))?;
                if let Some(n) = val.get("name").and_then(|v| v.as_str())
                    && !n.trim().is_empty()
                {
                    app_name = n.to_string();
                }
                app_title = val
                    .get("productName")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&app_name)
                    .to_string();
                if resolved_main.is_none() {
                    let main_rel = val
                        .get("main")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("main.js");
                    let cand = root.join(main_rel);
                    if cand.is_file() {
                        resolved_main = Some(cand);
                    }
                }
            }
        }

        collect_files(&root, &root, &mut assets)?;
        assets.sort_by(|a, b| a.0.cmp(&b.0));
    } else if let Ok(parsed) = url::Url::parse(&target_str)
        && let Some(host) = parsed.host_str()
    {
        app_title = host.to_string();
    }

    let crates_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.join("crates"))
        .ok_or_else(|| "failed to locate crates directory".to_string())?;
    let web_runtime_dir = fs::canonicalize(crates_dir.join("web-runtime"))
        .map_err(|e| format!("failed to canonicalize web-runtime: {e}"))?;
    let webview_host_dir = fs::canonicalize(crates_dir.join("webview-host"))
        .map_err(|e| format!("failed to canonicalize webview-host: {e}"))?;
    let electron_compat_dir = fs::canonicalize(crates_dir.join("electron-compat"))
        .map_err(|e| format!("failed to canonicalize electron-compat: {e}"))?;

    let extra_dep = if opts.electron {
        format!(
            "ferrous-electron-compat = {{ path = {:?} }}\n",
            electron_compat_dir.display().to_string()
        )
    } else {
        String::new()
    };

    let cargo_toml = format!(
        r#"[package]
name = "ferrous-app"
version = "0.1.0"
edition = "2024"

[dependencies]
ferrous-web-runtime = {{ path = {:?} }}
ferrous-webview-host = {{ path = {:?} }}
{extra_dep}"#,
        web_runtime_dir.display().to_string(),
        webview_host_dir.display().to_string(),
    );
    fs::write(temp.path().join("Cargo.toml"), cargo_toml)
        .map_err(|e| format!("write Cargo.toml: {e}"))?;

    let mut assets_code = String::new();
    for (vpath, disk_path) in &assets {
        assets_code.push_str(&format!(
            "        ({:?}, include_bytes!({:?}) as &[u8]),\n",
            vpath,
            disk_path.display().to_string()
        ));
    }

    let main_script_expr = match resolved_main {
        Some(ref p) => {
            let abs = fs::canonicalize(p)
                .map_err(|e| format!("failed to resolve main script {}: {e}", p.display()))?;
            let is_mod = abs.extension().is_some_and(|e| e == "mjs");
            let origin = abs
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "main.js".to_string());
            format!(
                "Some((include_str!({:?}).to_string(), {:?}.to_string(), {}))",
                abs.display().to_string(),
                origin,
                is_mod
            )
        }
        None => "None".to_string(),
    };

    let preload_expr = match (opts.electron, &opts.preload_script) {
        (true, Some(p)) => {
            let abs = fs::canonicalize(p)
                .map_err(|e| format!("failed to resolve preload script {}: {e}", p.display()))?;
            format!(
                "Some(format!(\"{{}}\\n{{}}\", ferrous_electron_compat::ELECTRON_PRELOAD_JS, include_str!({:?})))",
                abs.display().to_string()
            )
        }
        (true, None) => {
            "Some(ferrous_electron_compat::ELECTRON_PRELOAD_JS.to_string())".to_string()
        }
        (false, Some(p)) => {
            let abs = fs::canonicalize(p)
                .map_err(|e| format!("failed to resolve preload script {}: {e}", p.display()))?;
            format!("Some(include_str!({:?}).to_string())", abs.display().to_string())
        }
        (false, None) => "None".to_string(),
    };

    let target_expr = if is_url {
        format!("WebViewTarget::Url({:?}.to_string())", target_str.as_ref())
    } else {
        "WebViewTarget::VirtualApp".to_string()
    };

    let runtime_hook_expr = if opts.electron {
        let renderer_url = if is_url {
            target_str.to_string()
        } else {
            "ferrous://localhost/index.html".to_string()
        };
        format!(
            r#"Some(Box::new(move |runtime, proxy| {{
        let data_dir = std::env::temp_dir().join("ferrous-electron-data");
        if let Err(err) = ferrous_electron_compat::install_electron_main(
            runtime,
            Some(proxy),
            Some(&data_dir),
            {:?},
            {:?},
        ) {{
            eprintln!("ferrous-app: electron-compat init error: {{err}}");
        }}
    }}))"#,
            app_name, renderer_url
        )
    } else {
        "None".to_string()
    };

    let main_rs = format!(
        r#"use std::process::ExitCode;
use ferrous_web_runtime::VirtualFs;
use ferrous_webview_host::{{WebViewConfig, WebViewTarget, run_webview}};

static ASSETS: &[(&str, &[u8])] = &[
{assets_code}];

fn main() -> ExitCode {{
    let vfs = VirtualFs::new();
    for (path, bytes) in ASSETS {{
        vfs.insert(path, bytes.to_vec());
    }}

    let storage_dir = std::env::temp_dir().join("ferrous-webview-profile");
    let config = WebViewConfig {{
        title: {:?}.to_string(),
        width: 1200,
        height: 800,
        target: {target_expr},
        vfs: Some(vfs),
        main_script: {main_script_expr},
        preload_js: {preload_expr},
        storage_dir: Some(storage_dir),
        devtools: {},
        runtime_hook: {runtime_hook_expr},
    }};

    if let Err(err) = run_webview(config) {{
        eprintln!("ferrous-app: webview error: {{err}}");
        return ExitCode::FAILURE;
    }}
    ExitCode::SUCCESS
}}
"#,
        app_title, opts.devtools
    );

    fs::create_dir_all(temp.path().join("src"))
        .map_err(|e| format!("mkdir src: {e}"))?;
    fs::write(temp.path().join("src/main.rs"), main_rs)
        .map_err(|e| format!("write main.rs: {e}"))?;

    let workspace_root = web_runtime_dir
        .parent()
        .and_then(|p| p.parent())
        .ok_or_else(|| "failed to locate workspace root".to_string())?;
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace_root.join("target"));
    let lock_src = workspace_root.join("Cargo.lock");
    if lock_src.is_file() {
        let _ = fs::copy(&lock_src, temp.path().join("Cargo.lock"));
    }

    let mut cmd = Command::new("cargo");
    cmd.arg("build")
        .arg("--manifest-path")
        .arg(temp.path().join("Cargo.toml"))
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
        .join(format!("ferrous-app{}", std::env::consts::EXE_SUFFIX));
    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create output dir: {e}"))?;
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
