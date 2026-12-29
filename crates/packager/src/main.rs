mod aot_bundler;
mod bundler;

use std::{fs, path::PathBuf, process::ExitCode};

use boa_engine::{JsError, builtins::promise::PromiseState};
use clap::{Parser, Subcommand};
use ferrous_dom_engine::Document;
use ferrous_web_runtime::{WebRuntime, format_js_error};

#[derive(Parser)]
#[command(
    name = "ferrous",
    version,
    about = "Web runtime & site-to-binary compiler powered by FerricJS"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run a local JavaScript file or inline expression in the Ferrous web host
    Run {
        /// Path to a JavaScript file (.js or .mjs)
        file: Option<PathBuf>,
        /// Evaluate an inline script expression
        #[arg(short = 'e', long = "eval")]
        eval: Option<String>,
        /// Force ES module evaluation
        #[arg(long)]
        module: bool,
    },
    /// Bundle a web app directory (dist/), URL, or Electron app into a standalone native executable
    Build {
        /// Path to the web bundle directory, http(s):// URL, or Electron app directory
        dir: PathBuf,
        /// Output executable path
        #[arg(short = 'o', long = "output", default_value = "ferrous-app")]
        output: PathBuf,
        /// Build in debug mode (faster compile) instead of release
        #[arg(long)]
        debug: bool,
        /// Use OS native WebView (Edge WebView2 / WebKit) instead of custom DOM renderer
        #[arg(long)]
        webview: bool,
        /// Enable WebView developer tools (implies --webview)
        #[arg(long)]
        devtools: bool,
        /// Optional FerricJS main-process script for WebView IPC
        #[arg(long)]
        main: Option<PathBuf>,
        /// Optional preload script injected into WebView before page scripts
        #[arg(long)]
        preload: Option<PathBuf>,
        /// Package an Electron application directory (implies --webview and Electron compat)
        #[arg(long)]
        electron: bool,
        /// AOT-compile static JS via FerricJS into native Rust machine code + FerricVM (zero Boa / zero V8 app JS)
        #[arg(long)]
        aot: bool,
        /// Use dumb zero-app-JS WebView2 DOM-patch painter (with --aot)
        #[arg(long)]
        webview_paint: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Run { file, eval, module } => {
            let is_eval = eval.is_some();
            let (source, origin) = if let Some(expr) = eval {
                (expr, PathBuf::from("/eval.js"))
            } else if let Some(path) = file {
                match fs::read_to_string(&path) {
                    Ok(src) => (src, path),
                    Err(err) => {
                        eprintln!("ferrous: failed to read {}: {err}", path.display());
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                eprintln!("ferrous: provide a <file> or -e <expr>");
                return ExitCode::FAILURE;
            };

            let is_module = module
                || origin
                    .extension()
                    .is_some_and(|ext| ext == "mjs");

            let _doc = Document::new("Ferrous");
            let mut runtime = match WebRuntime::new() {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!(
                        "ferrous: failed to initialize runtime: {}",
                        format_js_error(&err)
                    );
                    return ExitCode::FAILURE;
                }
            };

            if is_module {
                match runtime.eval_module(&source, &origin) {
                    Ok(PromiseState::Fulfilled(_)) => ExitCode::SUCCESS,
                    Ok(PromiseState::Rejected(reason)) => {
                        let err = JsError::from_opaque(reason);
                        eprintln!(
                            "ferrous: unhandled module rejection: {}",
                            format_js_error(&err)
                        );
                        ExitCode::FAILURE
                    }
                    Ok(PromiseState::Pending) => {
                        eprintln!(
                            "ferrous: module evaluation remained pending after event loop drained"
                        );
                        ExitCode::FAILURE
                    }
                    Err(err) => {
                        eprintln!("ferrous: runtime error: {}", format_js_error(&err));
                        ExitCode::FAILURE
                    }
                }
            } else {
                match runtime.eval_script(&source, &origin) {
                    Ok(val) => {
                        if is_eval && !val.is_undefined() {
                            println!("{}", val.display());
                        }
                        ExitCode::SUCCESS
                    }
                    Err(err) => {
                        eprintln!("ferrous: runtime error: {}", format_js_error(&err));
                        ExitCode::FAILURE
                    }
                }
            }
        }
        Command::Build {
            dir,
            output,
            debug,
            webview,
            devtools,
            main,
            preload,
            electron,
            aot,
            webview_paint,
        } => {
            if aot {
                let opts = aot_bundler::AotBuildOptions {
                    release: !debug,
                    webview_paint,
                    devtools,
                };
                if let Err(err) = aot_bundler::build_aot_bundle(&dir, &output, &opts) {
                    eprintln!("ferrous build --aot: {err}");
                    return ExitCode::FAILURE;
                }
                println!("Built FerricJS AOT+FerricVM binary: {}", output.display());
                return ExitCode::SUCCESS;
            }
            let opts = bundler::BuildOptions {
                release: !debug,
                webview: webview || devtools || electron,
                devtools,
                main_script: main,
                preload_script: preload,
                electron,
            };
            if let Err(err) = bundler::build_bundle_with_options(&dir, &output, &opts) {
                eprintln!("ferrous build: {err}");
                return ExitCode::FAILURE;
            }
            println!("Built standalone binary: {}", output.display());
            ExitCode::SUCCESS
        }
    }
}
