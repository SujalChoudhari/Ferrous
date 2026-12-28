use std::{fs, path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};
use ferrous_dom_engine::Document;
use ferrous_web_runtime::WebRuntime;

#[derive(Parser)]
#[command(name = "ferrous", version, about = "Web runtime & site-to-binary compiler powered by FerricJS")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run a local JavaScript file or inline expression in the Ferrous web host
    Run {
        /// Path to a JavaScript file
        file: Option<PathBuf>,
        /// Evaluate an inline script expression
        #[arg(short = 'e', long = "eval")]
        eval: Option<String>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Run { file, eval } => {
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

            let _doc = Document::new("Ferrous");
            let mut runtime = match WebRuntime::new() {
                Ok(rt) => rt,
                Err(err) => {
                    eprintln!("ferrous: failed to initialize runtime: {err}");
                    return ExitCode::FAILURE;
                }
            };

            match runtime.eval_script(&source, &origin) {
                Ok(val) => {
                    println!("{}", val.display());
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("ferrous: runtime error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}
