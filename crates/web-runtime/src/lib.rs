//! Ferrous Web Runtime
//!
//! Hosts the FerricJS ECMAScript engine and provides browser/web-platform APIs
//! (event loop, timers, networking, storage, crypto, and WASM bridges).

use std::{path::Path, rc::Rc};

use boa_engine::{JsResult, JsValue, builtins::promise::PromiseState};
use ferricjs::{Context, evaluate_module, evaluate_script, host::HostModuleLoader, run_jobs};

/// Isolated web-host JavaScript runtime backed by FerricJS.
pub struct WebRuntime {
    context: Context,
}

impl WebRuntime {
    /// Create a new web runtime with an empty host module loader
    /// (standalone OS/CLI modules such as `ferric:fs` are excluded).
    pub fn new() -> JsResult<Self> {
        let loader = Rc::new(HostModuleLoader::default());
        let context = Context::builder().module_loader(loader).build()?;
        Ok(Self { context })
    }

    /// Evaluate a classic script inside the web host context and drain pending jobs.
    pub fn eval_script(&mut self, source: &str, origin_path: &Path) -> JsResult<JsValue> {
        let value = evaluate_script(&mut self.context, source, origin_path)?;
        run_jobs(&mut self.context)?;
        Ok(value)
    }

    /// Evaluate an ES module inside the web host context and drain pending jobs.
    pub fn eval_module(&mut self, source: &str, origin_path: &Path) -> JsResult<PromiseState> {
        let promise = evaluate_module(&mut self.context, source, origin_path)?;
        run_jobs(&mut self.context)?;
        Ok(promise.state())
    }

    /// Access the underlying FerricJS/Boa context for registering Web APIs.
    pub fn context_mut(&mut self) -> &mut Context {
        &mut self.context
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_basic_script_and_rejects_standalone_host_modules() {
        let mut rt = WebRuntime::new().expect("web runtime initializes");
        let val = rt
            .eval_script("21 * 2", Path::new("/index.js"))
            .expect("script evaluates");
        assert_eq!(val.as_number(), Some(42.0));

        let state = rt
            .eval_module(r#"import "ferric:fs";"#, Path::new("/app.mjs"))
            .expect("module parses");
        assert!(matches!(state, PromiseState::Rejected(_)));
    }
}
