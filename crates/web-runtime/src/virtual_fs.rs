//! Virtual filesystem and `ModuleLoader` for bundled web assets and code-split chunks.

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Component, Path, PathBuf},
    rc::Rc,
    sync::{Arc, RwLock},
};

use boa_engine::{
    Context, JsNativeError, JsResult,
    module::{Module, ModuleLoader, ModuleRequest, Referrer},
};

/// In-memory virtual filesystem mapping normalized `/path` keys to asset bytes.
#[derive(Clone, Default)]
pub struct VirtualFs {
    files: Arc<RwLock<HashMap<String, Vec<u8>>>>,
}

impl VirtualFs {
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a `VirtualFs` from static embedded `(path, bytes)` entries.
    pub fn from_static(entries: &[(&str, &[u8])]) -> Self {
        let vfs = Self::new();
        for &(path, bytes) in entries {
            vfs.insert(path, bytes.to_vec());
        }
        vfs
    }

    pub fn insert(&self, path: &str, bytes: Vec<u8>) {
        let norm = normalize_virtual_path(None, path);
        self.files.write().unwrap().insert(norm, bytes);
    }

    pub fn get(&self, path: &str) -> Option<Vec<u8>> {
        let norm = normalize_virtual_path(None, path);
        self.files.read().unwrap().get(&norm).cloned()
    }

    pub fn contains(&self, path: &str) -> bool {
        let norm = normalize_virtual_path(None, path);
        self.files.read().unwrap().contains_key(&norm)
    }
}

/// Normalize a virtual path or relative specifier against an optional referrer path.
pub fn normalize_virtual_path(referrer: Option<&Path>, specifier: &str) -> String {
    let stripped = specifier
        .split(['?', '#'])
        .next()
        .unwrap_or(specifier);

    let stripped = if let Some(rest) = stripped.strip_prefix("http://ferrous.local") {
        rest
    } else if let Some(rest) = stripped.strip_prefix("https://ferrous.local") {
        rest
    } else {
        stripped
    };

    let joined = if stripped.starts_with('/') {
        PathBuf::from(stripped)
    } else if let Some(base) = referrer {
        let parent = base.parent().unwrap_or_else(|| Path::new("/"));
        parent.join(stripped)
    } else {
        PathBuf::from("/").join(stripped)
    };

    let mut parts: Vec<String> = Vec::new();
    for comp in joined.components() {
        match comp {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(s) => {
                parts.push(s.to_string_lossy().into_owned());
            }
            Component::Prefix(_) => {}
        }
    }

    format!("/{}", parts.join("/"))
}

/// `ModuleLoader` that resolves ES module imports (`import` and dynamic `import()`)
/// from a `VirtualFs` without touching the host filesystem.
pub struct VirtualModuleLoader {
    vfs: VirtualFs,
    cache: RefCell<HashMap<String, Module>>,
}

impl VirtualModuleLoader {
    pub fn new(vfs: VirtualFs) -> Self {
        Self {
            vfs,
            cache: RefCell::new(HashMap::new()),
        }
    }
}

impl ModuleLoader for VirtualModuleLoader {
    async fn load_imported_module(
        self: Rc<Self>,
        referrer: Referrer,
        request: ModuleRequest,
        context: &RefCell<&mut Context>,
    ) -> JsResult<Module> {
        let spec = request.specifier().to_std_string_escaped();

        if spec.starts_with("ferric:") || spec.starts_with("rust:") {
            return Err(JsNativeError::error()
                .with_message(format!(
                    "module `{spec}` is not available in the Ferrous web host"
                ))
                .into());
        }

        let resolved = normalize_virtual_path(referrer.path(), &spec);
        if let Some(cached) = self.cache.borrow().get(&resolved) {
            return Ok(cached.clone());
        }

        let bytes = self.vfs.get(&resolved).ok_or_else(|| {
            JsNativeError::error().with_message(format!(
                "failed to resolve module `{spec}` (resolved to `{resolved}`)"
            ))
        })?;

        let source = String::from_utf8(bytes).map_err(|err| {
            JsNativeError::syntax().with_message(format!("module `{resolved}` is not valid UTF-8: {err}"))
        })?;

        let module = ferricjs::parse_module(
            &mut context.borrow_mut(),
            &source,
            Path::new(&resolved),
        )?;
        self.cache.borrow_mut().insert(resolved, module.clone());
        Ok(module)
    }
}
