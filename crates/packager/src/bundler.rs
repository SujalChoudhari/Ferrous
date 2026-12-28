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
}

/// Collect all files in `dist_dir` and discover entry scripts from `index.html`.
pub fn discover_bundle(dist_dir: &Path) -> Result<DiscoveredBundle, String> {
    let root = fs::canonicalize(dist_dir)
        .map_err(|e| format!("failed to resolve {}: {e}", dist_dir.display()))?;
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
        // Fallback: single entry file if no index.html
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

    Ok(DiscoveredBundle { assets, entries })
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
        let is_module = extract_attr(open_tag, "type")
            .is_some_and(|v| v.eq_ignore_ascii_case("module"));
        let src = extract_attr(open_tag, "src");

        if let Some(rel_close) = lower[tag_end + 1..].find("</script>") {
            let close_start = tag_end + 1 + rel_close;
            let inner = html[tag_end + 1..close_start].trim();
            if let Some(src_val) = src {
                let norm = normalize_html_src(&src_val);
                entries.push(EntryScript::External {
                    path: norm,
                    is_module,
                });
            } else if !inner.is_empty() {
                entries.push(EntryScript::Inline {
                    code: inner.to_string(),
                    is_module,
                });
            }
            pos = close_start + "</script>".len();
        } else {
            if let Some(src_val) = src {
                entries.push(EntryScript::External {
                    path: normalize_html_src(&src_val),
                    is_module,
                });
            }
            pos = tag_end + 1;
        }
    }

    entries
}

fn normalize_html_src(src: &str) -> String {
    let clean = src.split(['?', '#']).next().unwrap_or(src).trim();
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

/// Build a standalone native binary from `dist_dir` and write it to `output`.
pub fn build_bundle(
    dist_dir: &Path,
    output: &Path,
    release: bool,
) -> Result<(), String> {
    let bundle = discover_bundle(dist_dir)?;
    let temp = tempfile::Builder::new()
        .prefix("ferrous-build-")
        .tempdir()
        .map_err(|e| format!("failed to create temp dir: {e}"))?;

    let web_runtime_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.join("crates/web-runtime"))
        .ok_or_else(|| "failed to locate crates/web-runtime".to_string())?;
    let web_runtime_dir = fs::canonicalize(&web_runtime_dir)
        .map_err(|e| format!("failed to canonicalize {}: {e}", web_runtime_dir.display()))?;

    let cargo_toml = format!(
        r#"[package]
name = "ferrous-app"
version = "0.1.0"
edition = "2024"

[dependencies]
boa_engine = "=0.22.0"
ferrous-web-runtime = {{ path = {:?} }}
"#,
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

    let main_rs = format!(
        r#"use std::{{path::Path, process::ExitCode}};
use boa_engine::{{JsError, builtins::promise::PromiseState}};
use ferrous_web_runtime::{{
    WebRuntime,
    format_js_error,
    storage::default_storage_dir,
    virtual_fs::VirtualFs,
}};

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
    let vfs = VirtualFs::from_static(&[
{assets_code}    ]);
    let storage_dir = default_storage_dir();
    let mut runtime = match WebRuntime::with_options(Some(vfs.clone()), storage_dir.as_deref()) {{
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

{entries_code}    ExitCode::SUCCESS
}}
"#
    );

    fs::create_dir_all(temp.path().join("src"))
        .map_err(|e| format!("mkdir src: {e}"))?;
    fs::write(temp.path().join("src/main.rs"), main_rs)
        .map_err(|e| format!("write main.rs: {e}"))?;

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
    let built_bin = target_dir.join(profile).join("ferrous-app");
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
