//! Electron compatibility layer for Ferrous (Milestone 11 / Issue #11).
//!
//! Provides:
//! - `parse_electron_package_json` to read Electron app manifests (`package.json`).
//! - `ELECTRON_PRELOAD_JS` exposing `contextBridge` and `ipcRenderer` backed by
//!   `window.ferrous` native IPC.
//! - `install_electron_main` registering CommonJS `require()`, `electron`
//!   (`app`, `BrowserWindow`, `ipcMain`, `dialog`, `shell`), and Node.js shims
//!   (`fs`, `path`, `os`, `process`, `events`, `Buffer`) on a `WebRuntime`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use boa_engine::gc::{Finalize, Trace};
use boa_engine::native_function::NativeFunction;
use boa_engine::{Context, JsArgs, JsResult, JsValue, js_string};
use ferrous_web_runtime::WebRuntime;
use ferrous_webview_host::ipc::{HostEvent, format_ipc_event_js};
use serde::{Deserialize, Serialize};
use tao::event_loop::EventLoopProxy;

/// Parsed configuration from an Electron application's `package.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElectronAppConfig {
    pub name: String,
    pub main: PathBuf,
    pub product_name: String,
}

#[derive(Debug, Deserialize)]
struct RawPackageJson {
    name: Option<String>,
    main: Option<String>,
    #[serde(rename = "productName")]
    product_name: Option<String>,
}

/// Parses `<app_dir>/package.json` into an [`ElectronAppConfig`].
pub fn parse_electron_package_json(app_dir: &Path) -> Result<ElectronAppConfig, String> {
    let pkg_path = app_dir.join("package.json");
    let raw = std::fs::read_to_string(&pkg_path)
        .map_err(|e| format!("failed to read {}: {e}", pkg_path.display()))?;
    let parsed: RawPackageJson = serde_json::from_str(&raw)
        .map_err(|e| format!("failed to parse {}: {e}", pkg_path.display()))?;

    let name = parsed
        .name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "ferrous-electron-app".to_string());
    let product_name = parsed
        .product_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| name.clone());
    let main_rel = parsed
        .main
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "main.js".to_string());

    Ok(ElectronAppConfig {
        name,
        main: app_dir.join(main_rel),
        product_name,
    })
}

/// Preload script injected into the OS WebView for Electron apps.
///
/// Maps `require('electron')` (`contextBridge`, `ipcRenderer`) and
/// `window.__electronPreload` onto `window.ferrous` IPC.
pub const ELECTRON_PRELOAD_JS: &str = r#"(function () {
    if (globalThis.__ferrousElectronPreloadInstalled) return;
    globalThis.__ferrousElectronPreloadInstalled = true;

    const listeners = new Map();

    function channelKey(channel) {
        return "__electron_ipc:" + String(channel);
    }

    const ipcRenderer = {
        invoke: function (channel, ...args) {
            const payload = args.length <= 1 ? args[0] : args;
            return globalThis.ferrous.invoke(channelKey(channel), payload);
        },
        send: function (channel, ...args) {
            const payload = args.length <= 1 ? args[0] : args;
            globalThis.ferrous.invoke(channelKey(channel), payload).catch(function () {});
        },
        on: function (channel, listener) {
            if (typeof listener !== "function") return ipcRenderer;
            const key = String(channel);
            let set = listeners.get(key);
            if (!set) {
                set = new Set();
                listeners.set(key, set);
                globalThis.ferrous.on(channelKey(key), function (payload) {
                    const eventObj = { sender: ipcRenderer };
                    for (const fn of set) {
                        try {
                            if (Array.isArray(payload)) {
                                fn(eventObj, ...payload);
                            } else if (payload === undefined) {
                                fn(eventObj);
                            } else {
                                fn(eventObj, payload);
                            }
                        } catch (e) {
                            console.error("[electron-compat] ipcRenderer listener error:", e);
                        }
                    }
                });
            }
            set.add(listener);
            return ipcRenderer;
        },
        once: function (channel, listener) {
            if (typeof listener !== "function") return ipcRenderer;
            const wrapper = function (event, ...args) {
                ipcRenderer.removeListener(channel, wrapper);
                listener(event, ...args);
            };
            return ipcRenderer.on(channel, wrapper);
        },
        removeListener: function (channel, listener) {
            const set = listeners.get(String(channel));
            if (set) set.delete(listener);
            return ipcRenderer;
        },
        removeAllListeners: function (channel) {
            if (channel === undefined) {
                listeners.clear();
            } else {
                listeners.delete(String(channel));
            }
            return ipcRenderer;
        },
    };

    const contextBridge = {
        exposeInMainWorld: function (apiKey, api) {
            globalThis[String(apiKey)] = api;
        },
    };

    const electronRenderer = {
        contextBridge: contextBridge,
        ipcRenderer: ipcRenderer,
    };

    globalThis.__electronModules = globalThis.__electronModules || {};
    globalThis.__electronModules.electron = electronRenderer;

    if (typeof globalThis.require !== "function") {
        globalThis.require = function (id) {
            if (id === "electron") return electronRenderer;
            throw new Error("Renderer require() only supports 'electron' in Ferrous: " + id);
        };
    }
})();
"#;

const ELECTRON_MAIN_SHIM_JS: &str = r#"(function () {
    if (globalThis.__ferrousElectronMainInstalled) return;
    globalThis.__ferrousElectronMainInstalled = true;

    const moduleCache = new Map();

    // --- Buffer shim ---
    class BufferShim extends Uint8Array {
        static from(input, encoding) {
            if (typeof input === "string") {
                if (encoding === "base64") {
                    const bin = atob(input);
                    const out = new BufferShim(bin.length);
                    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
                    return out;
                }
                const enc = new TextEncoder();
                const bytes = enc.encode(input);
                const out = new BufferShim(bytes.length);
                out.set(bytes);
                return out;
            }
            if (input instanceof ArrayBuffer || ArrayBuffer.isView(input)) {
                const view = input instanceof ArrayBuffer ? new Uint8Array(input) : new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
                const out = new BufferShim(view.length);
                out.set(view);
                return out;
            }
            if (Array.isArray(input)) {
                const out = new BufferShim(input.length);
                for (let i = 0; i < input.length; i++) out[i] = input[i] & 0xff;
                return out;
            }
            return new BufferShim(0);
        }
        static alloc(size, fill) {
            const out = new BufferShim(size >>> 0);
            if (fill !== undefined) out.fill(typeof fill === "number" ? fill : 0);
            return out;
        }
        static isBuffer(obj) {
            return obj instanceof BufferShim || obj instanceof Uint8Array;
        }
        static concat(list) {
            let total = 0;
            for (const item of list) total += item.length;
            const out = new BufferShim(total);
            let offset = 0;
            for (const item of list) {
                out.set(item, offset);
                offset += item.length;
            }
            return out;
        }
        toString(encoding) {
            if (encoding === "base64") {
                let bin = "";
                for (let i = 0; i < this.length; i++) bin += String.fromCharCode(this[i]);
                return btoa(bin);
            }
            if (encoding === "hex") {
                let hex = "";
                for (let i = 0; i < this.length; i++) {
                    hex += this[i].toString(16).padStart(2, "0");
                }
                return hex;
            }
            return new TextDecoder().decode(this);
        }
    }
    globalThis.Buffer = BufferShim;

    // --- EventEmitter shim ---
    class EventEmitter {
        constructor() {
            this._events = new Map();
        }
        on(event, fn) {
            const key = String(event);
            let arr = this._events.get(key);
            if (!arr) {
                arr = [];
                this._events.set(key, arr);
            }
            arr.push(fn);
            return this;
        }
        addListener(event, fn) { return this.on(event, fn); }
        once(event, fn) {
            const self = this;
            function wrapper(...args) {
                self.removeListener(event, wrapper);
                fn.apply(self, args);
            }
            return this.on(event, wrapper);
        }
        removeListener(event, fn) {
            const arr = this._events.get(String(event));
            if (arr) {
                this._events.set(String(event), arr.filter(function (f) { return f !== fn; }));
            }
            return this;
        }
        off(event, fn) { return this.removeListener(event, fn); }
        removeAllListeners(event) {
            if (event === undefined) this._events.clear();
            else this._events.delete(String(event));
            return this;
        }
        emit(event, ...args) {
            const arr = this._events.get(String(event));
            if (!arr || arr.length === 0) return false;
            for (const fn of arr.slice()) {
                fn.apply(this, args);
            }
            return true;
        }
    }

    // --- path shim ---
    const isWin = globalThis.__ferrousPlatform === "win32";
    const sep = isWin ? "\\" : "/";
    function normalizeParts(parts) {
        const out = [];
        for (const raw of parts) {
            if (!raw) continue;
            const segs = String(raw).split(/[\\/]+/);
            for (const s of segs) {
                if (!s || s === ".") continue;
                if (s === "..") {
                    if (out.length > 0 && out[out.length - 1] !== "..") out.pop();
                } else {
                    out.push(s);
                }
            }
        }
        return out;
    }
    const pathMod = {
        sep: sep,
        delimiter: isWin ? ";" : ":",
        join: function (...args) {
            const first = args.length > 0 ? String(args[0]) : "";
            const leadingSlash = first.startsWith("/") || first.startsWith("\\");
            const joined = normalizeParts(args).join("/");
            return leadingSlash ? "/" + joined : (joined || ".");
        },
        resolve: function (...args) {
            let acc = "";
            for (const arg of args) {
                const s = String(arg);
                if (s.startsWith("/") || /^[A-Za-z]:[\\/]/.test(s)) {
                    acc = s;
                } else {
                    acc = acc ? acc + "/" + s : s;
                }
            }
            if (!acc.startsWith("/") && !/^[A-Za-z]:/.test(acc)) {
                acc = (globalThis.__ferrousCwd || "/") + "/" + acc;
            }
            return pathMod.normalize(acc);
        },
        normalize: function (p) {
            const s = String(p);
            const leading = s.startsWith("/");
            const norm = normalizeParts([s]).join("/");
            return leading ? "/" + norm : (norm || ".");
        },
        basename: function (p, ext) {
            const s = String(p).replace(/[\\/]+$/, "");
            const idx = Math.max(s.lastIndexOf("/"), s.lastIndexOf("\\"));
            let base = idx >= 0 ? s.slice(idx + 1) : s;
            if (ext && base.endsWith(ext)) base = base.slice(0, base.length - ext.length);
            return base;
        },
        dirname: function (p) {
            const s = String(p).replace(/[\\/]+$/, "");
            const idx = Math.max(s.lastIndexOf("/"), s.lastIndexOf("\\"));
            if (idx < 0) return ".";
            if (idx === 0) return "/";
            return s.slice(0, idx);
        },
        extname: function (p) {
            const base = pathMod.basename(p);
            const idx = base.lastIndexOf(".");
            return idx > 0 ? base.slice(idx) : "";
        },
        isAbsolute: function (p) {
            const s = String(p);
            return s.startsWith("/") || /^[A-Za-z]:[\\/]/.test(s);
        },
    };

    // --- fs shim (backed by native Rust helpers) ---
    const fsMod = {
        existsSync: function (p) {
            return Boolean(globalThis.__ferrousFsExists(String(p)));
        },
        readFileSync: function (p, opts) {
            const encoding = typeof opts === "string" ? opts : (opts && opts.encoding) || null;
            const text = globalThis.__ferrousFsReadText(String(p));
            if (encoding) return text;
            return BufferShim.from(text, "utf8");
        },
        writeFileSync: function (p, data) {
            const text = typeof data === "string" ? data : BufferShim.from(data).toString("utf8");
            globalThis.__ferrousFsWriteText(String(p), text);
        },
        mkdirSync: function (p) {
            globalThis.__ferrousFsMkdirAll(String(p));
        },
        readdirSync: function (p) {
            return JSON.parse(globalThis.__ferrousFsReaddir(String(p)));
        },
        unlinkSync: function (p) {
            globalThis.__ferrousFsRemove(String(p));
        },
        promises: {
            readFile: async function (p, opts) { return fsMod.readFileSync(p, opts); },
            writeFile: async function (p, data) { return fsMod.writeFileSync(p, data); },
            mkdir: async function (p) { return fsMod.mkdirSync(p); },
            readdir: async function (p) { return fsMod.readdirSync(p); },
            unlink: async function (p) { return fsMod.unlinkSync(p); },
        },
    };

    // --- os shim ---
    const osMod = {
        platform: function () { return globalThis.__ferrousPlatform || "linux"; },
        arch: function () { return globalThis.__ferrousArch || "x64"; },
        homedir: function () { return globalThis.__ferrousHomeDir || "/"; },
        tmpdir: function () { return globalThis.__ferrousTmpDir || "/tmp"; },
        EOL: isWin ? "\r\n" : "\n",
    };

    // --- process shim ---
    const processShim = new EventEmitter();
    processShim.platform = osMod.platform();
    processShim.arch = osMod.arch();
    processShim.env = {};
    processShim.argv = ["ferrous"];
    processShim.versions = { node: "20.0.0-ferrous", electron: "30.0.0-ferrous", chrome: "124.0.0-ferrous" };
    processShim.cwd = function () { return globalThis.__ferrousCwd || "/"; };
    processShim.exit = function () {
        if (typeof globalThis.__ferrousElectronQuit === "function") {
            globalThis.__ferrousElectronQuit();
        }
    };
    processShim.nextTick = function (fn, ...args) {
        Promise.resolve().then(function () { fn(...args); });
    };
    globalThis.process = processShim;

    // --- electron module ---
    const openWindows = [];

    class WebContents extends EventEmitter {
        constructor(win) {
            super();
            this._win = win;
        }
        send(channel, ...args) {
            const payload = args.length === 0 ? undefined : (args.length === 1 ? args[0] : args);
            globalThis.ferrous.emit("__electron_ipc:" + String(channel), payload);
        }
        openDevTools() {}
    }

    class BrowserWindow extends EventEmitter {
        constructor(options) {
            super();
            this._options = options || {};
            this._title = this._options.title || "Ferrous";
            this.webContents = new WebContents(this);
            openWindows.push(this);
            if (typeof globalThis.__ferrousElectronSetTitle === "function" && this._options.title) {
                globalThis.__ferrousElectronSetTitle(String(this._options.title));
            }
        }
        static getAllWindows() {
            return openWindows.slice();
        }
        static getFocusedWindow() {
            return openWindows.length > 0 ? openWindows[0] : null;
        }
        setTitle(title) {
            this._title = String(title);
            if (typeof globalThis.__ferrousElectronSetTitle === "function") {
                globalThis.__ferrousElectronSetTitle(this._title);
            }
        }
        getTitle() {
            return this._title;
        }
        loadURL(url) {
            if (typeof globalThis.__ferrousElectronLoadUrl === "function") {
                globalThis.__ferrousElectronLoadUrl(String(url));
            }
            const self = this;
            Promise.resolve().then(function () {
                self.webContents.emit("did-finish-load");
            });
            return Promise.resolve();
        }
        loadFile(filePath) {
            const clean = String(filePath).replace(/^[\\/]+/, "");
            const defaultUrl = globalThis.__ferrousElectronRendererUrl || ("ferrous://localhost/" + clean);
            return this.loadURL(defaultUrl);
        }
        show() {}
        hide() {}
        close() {
            const idx = openWindows.indexOf(this);
            if (idx >= 0) openWindows.splice(idx, 1);
            this.emit("closed");
            if (openWindows.length === 0) {
                app.emit("window-all-closed");
            }
        }
    }

    const app = new EventEmitter();
    app.isReady = function () { return true; };
    app.whenReady = function () { return Promise.resolve(); };
    app.getName = function () { return globalThis.__ferrousElectronAppName || "Ferrous"; };
    app.getVersion = function () { return "0.1.0"; };
    app.getPath = function (name) {
        const key = String(name);
        if (key === "userData" || key === "appData") return globalThis.__ferrousUserDataDir || osMod.tmpdir();
        if (key === "home") return osMod.homedir();
        if (key === "temp") return osMod.tmpdir();
        return globalThis.__ferrousCwd || "/";
    };
    app.quit = function () {
        app.emit("will-quit");
        if (typeof globalThis.__ferrousElectronQuit === "function") {
            globalThis.__ferrousElectronQuit();
        }
    };
    app.exit = app.quit;

    // Emit 'ready' on next microtask so listeners registered synchronously run.
    Promise.resolve().then(function () {
        app.emit("ready");
    });

    const ipcMain = new EventEmitter();
    ipcMain.handle = function (channel, handler) {
        globalThis.ferrous.handle("__electron_ipc:" + String(channel), function (payload) {
            const event = { sender: openWindows[0] ? openWindows[0].webContents : new WebContents(null) };
            return handler(event, payload);
        });
    };
    ipcMain.handleOnce = function (channel, handler) {
        const key = "__electron_ipc:" + String(channel);
        globalThis.ferrous.handle(key, function (payload) {
            globalThis.ferrous.removeHandler(key);
            const event = { sender: openWindows[0] ? openWindows[0].webContents : new WebContents(null) };
            return handler(event, payload);
        });
    };
    ipcMain.removeHandler = function (channel) {
        globalThis.ferrous.removeHandler("__electron_ipc:" + String(channel));
    };
    const origIpcMainOn = ipcMain.on.bind(ipcMain);
    ipcMain.on = function (channel, listener) {
        origIpcMainOn(channel, listener);
        globalThis.ferrous.handle("__electron_ipc:" + String(channel), function (payload) {
            const event = { sender: openWindows[0] ? openWindows[0].webContents : new WebContents(null) };
            listener(event, payload);
            return null;
        });
        return ipcMain;
    };

    const dialog = {
        showMessageBox: async function () { return { response: 0, checkboxChecked: false }; },
        showOpenDialog: async function () { return { canceled: true, filePaths: [] }; },
        showSaveDialog: async function () { return { canceled: true, filePath: undefined }; },
    };

    const shell = {
        openExternal: async function (url) {
            if (typeof globalThis.__ferrousShellOpenExternal === "function") {
                return Boolean(globalThis.__ferrousShellOpenExternal(String(url)));
            }
            return false;
        },
    };

    const electronMain = {
        app: app,
        BrowserWindow: BrowserWindow,
        ipcMain: ipcMain,
        dialog: dialog,
        shell: shell,
    };

    const builtinModules = {
        electron: electronMain,
        fs: fsMod,
        "node:fs": fsMod,
        path: pathMod,
        "node:path": pathMod,
        os: osMod,
        "node:os": osMod,
        process: processShim,
        "node:process": processShim,
        events: { EventEmitter: EventEmitter },
        "node:events": { EventEmitter: EventEmitter },
        buffer: { Buffer: BufferShim },
        "node:buffer": { Buffer: BufferShim },
    };

    function resolveRelative(fromDir, request) {
        const base = pathMod.resolve(fromDir, request);
        const candidates = [base, base + ".js", pathMod.join(base, "index.js")];
        for (const c of candidates) {
            if (fsMod.existsSync(c)) return c;
        }
        return null;
    }

    function createRequire(baseDir) {
        return function require(id) {
            const req = String(id);
            if (Object.prototype.hasOwnProperty.call(builtinModules, req)) {
                return builtinModules[req];
            }
            if (req.startsWith("./") || req.startsWith("../") || req.startsWith("/")) {
                const resolved = resolveRelative(baseDir, req);
                if (!resolved) {
                    throw new Error("Cannot find module '" + req + "' from '" + baseDir + "'");
                }
                if (moduleCache.has(resolved)) {
                    return moduleCache.get(resolved).exports;
                }
                const mod = { exports: {} };
                moduleCache.set(resolved, mod);
                const code = globalThis.__ferrousFsReadText(resolved);
                if (resolved.endsWith(".json")) {
                    mod.exports = JSON.parse(code);
                    return mod.exports;
                }
                const dir = pathMod.dirname(resolved);
                const fn = new Function("require", "module", "exports", "__filename", "__dirname", code);
                fn(createRequire(dir), mod, mod.exports, resolved, dir);
                return mod.exports;
            }
            throw new Error("Cannot find module '" + req + "' in Ferrous electron-compat");
        };
    }

    globalThis.require = createRequire(globalThis.__ferrousCwd || "/");
})();
"#;

/// Registers native Electron host functions, Node.js shims (`fs`, `path`, `os`,
/// `process`, `events`, `Buffer`), and CommonJS `require()` on `runtime`.
///
/// When `proxy` is `Some(...)`, `BrowserWindow.setTitle`, `BrowserWindow.loadURL`,
/// `app.quit`, and `ferrous.emit` dispatch live events to the WebView window.
pub fn install_electron_main(
    runtime: &mut WebRuntime,
    proxy: Option<EventLoopProxy<HostEvent>>,
    storage_dir: Option<&Path>,
    app_name: &str,
    renderer_url: &str,
) -> Result<(), String> {
    if let Some(p) = proxy.clone() {
        runtime.set_ipc_emitter(Arc::new(move |event, json_payload| {
            let script = format_ipc_event_js(event, json_payload);
            let _ = p.send_event(HostEvent::EvalInWebView(script));
        }));
    }

    let user_data_dir = storage_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::env::temp_dir().join("ferrous-electron"));
    let _ = std::fs::create_dir_all(&user_data_dir);

    let cwd = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("/"))
        .to_string_lossy()
        .into_owned();
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| "/".to_string());
    let tmp = std::env::temp_dir().to_string_lossy().into_owned();
    let platform = if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };

    let ctx = runtime.context_mut();
    set_global_str(ctx, "__ferrousPlatform", platform)?;
    set_global_str(ctx, "__ferrousArch", arch)?;
    set_global_str(ctx, "__ferrousCwd", &cwd)?;
    set_global_str(ctx, "__ferrousHomeDir", &home)?;
    set_global_str(ctx, "__ferrousTmpDir", &tmp)?;
    set_global_str(
        ctx,
        "__ferrousUserDataDir",
        &user_data_dir.to_string_lossy(),
    )?;
    set_global_str(ctx, "__ferrousElectronAppName", app_name)?;
    set_global_str(ctx, "__ferrousElectronRendererUrl", renderer_url)?;

    register_fs_natives(ctx)?;
    register_host_natives(ctx, proxy)?;

    runtime
        .eval_script(
            ELECTRON_MAIN_SHIM_JS,
            Path::new("ferrous://electron-main-shim.js"),
        )
        .map_err(|e| format!("failed to install electron-compat main shim: {e}"))?;
    runtime
        .drain_event_loop()
        .map_err(|e| format!("failed to drain electron-compat init microtasks: {e}"))?;

    Ok(())
}

fn set_global_str(ctx: &mut Context, key: &str, value: &str) -> Result<(), String> {
    ctx.global_object()
        .set(
            js_string!(key),
            JsValue::from(js_string!(value)),
            false,
            ctx,
        )
        .map(|_| ())
        .map_err(|e| format!("failed to set {key}: {e}"))
}

fn register_fs_natives(ctx: &mut Context) -> Result<(), String> {
    let exists_fn = NativeFunction::from_copy_closure(|_this, args, ctx| {
        let p = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        Ok(JsValue::from(Path::new(&p).exists()))
    });
    let read_fn = NativeFunction::from_copy_closure(|_this, args, ctx| {
        let p = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        let content = std::fs::read_to_string(&p).map_err(|e| {
            boa_engine::JsNativeError::error()
                .with_message(format!("fs.readFileSync('{p}'): {e}"))
        })?;
        Ok(JsValue::from(js_string!(content)))
    });
    let write_fn = NativeFunction::from_copy_closure(|_this, args, ctx| {
        let p = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        let content = args.get_or_undefined(1).to_string(ctx)?.to_std_string_escaped();
        if let Some(parent) = Path::new(&p).parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&p, content).map_err(|e| {
            boa_engine::JsNativeError::error()
                .with_message(format!("fs.writeFileSync('{p}'): {e}"))
        })?;
        Ok(JsValue::undefined())
    });
    let mkdir_fn = NativeFunction::from_copy_closure(|_this, args, ctx| {
        let p = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        std::fs::create_dir_all(&p).map_err(|e| {
            boa_engine::JsNativeError::error()
                .with_message(format!("fs.mkdirSync('{p}'): {e}"))
        })?;
        Ok(JsValue::undefined())
    });
    let readdir_fn = NativeFunction::from_copy_closure(|_this, args, ctx| {
        let p = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        let entries = std::fs::read_dir(&p).map_err(|e| {
            boa_engine::JsNativeError::error()
                .with_message(format!("fs.readdirSync('{p}'): {e}"))
        })?;
        let mut names = Vec::new();
        for entry in entries.flatten() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        let json = serde_json::to_string(&names).unwrap_or_else(|_| "[]".to_string());
        Ok(JsValue::from(js_string!(json)))
    });
    let remove_fn = NativeFunction::from_copy_closure(|_this, args, ctx| {
        let p = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        std::fs::remove_file(&p).map_err(|e| {
            boa_engine::JsNativeError::error()
                .with_message(format!("fs.unlinkSync('{p}'): {e}"))
        })?;
        Ok(JsValue::undefined())
    });

    let global = ctx.global_object();
    global
        .set(js_string!("__ferrousFsExists"), exists_fn.to_js_function(ctx.realm()), false, ctx)
        .map_err(|e| e.to_string())?;
    global
        .set(js_string!("__ferrousFsReadText"), read_fn.to_js_function(ctx.realm()), false, ctx)
        .map_err(|e| e.to_string())?;
    global
        .set(js_string!("__ferrousFsWriteText"), write_fn.to_js_function(ctx.realm()), false, ctx)
        .map_err(|e| e.to_string())?;
    global
        .set(js_string!("__ferrousFsMkdirAll"), mkdir_fn.to_js_function(ctx.realm()), false, ctx)
        .map_err(|e| e.to_string())?;
    global
        .set(js_string!("__ferrousFsReaddir"), readdir_fn.to_js_function(ctx.realm()), false, ctx)
        .map_err(|e| e.to_string())?;
    global
        .set(js_string!("__ferrousFsRemove"), remove_fn.to_js_function(ctx.realm()), false, ctx)
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Clone)]
struct ProxyCapture(Option<EventLoopProxy<HostEvent>>);

impl Finalize for ProxyCapture {}

// SAFETY: EventLoopProxy holds no Boa GC-managed pointers.
unsafe impl Trace for ProxyCapture {
    boa_engine::gc::empty_trace!();
}

fn register_host_natives(
    ctx: &mut Context,
    proxy: Option<EventLoopProxy<HostEvent>>,
) -> Result<(), String> {
    let proxy_title = ProxyCapture(proxy.clone());
    let set_title = NativeFunction::from_copy_closure_with_captures(
        |_this, args, proxy_cap, ctx| {
            let title = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            if let Some(p) = &proxy_cap.0 {
                let _ = p.send_event(HostEvent::SetTitle(title));
            }
            Ok(JsValue::undefined())
        },
        proxy_title,
    );

    let proxy_url = ProxyCapture(proxy.clone());
    let load_url = NativeFunction::from_copy_closure_with_captures(
        |_this, args, proxy_cap, ctx| {
            let url = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
            if let Some(p) = &proxy_cap.0 {
                let _ = p.send_event(HostEvent::LoadUrl(url));
            }
            Ok(JsValue::undefined())
        },
        proxy_url,
    );

    let quit_fn = NativeFunction::from_copy_closure_with_captures(
        |_this, _args, proxy_cap, _ctx| {
            if let Some(p) = &proxy_cap.0 {
                let _ = p.send_event(HostEvent::Quit);
            }
            Ok(JsValue::undefined())
        },
        ProxyCapture(proxy),
    );

    let open_external = NativeFunction::from_copy_closure(|_this, args, ctx| {
        let url = args.get_or_undefined(0).to_string(ctx)?.to_std_string_escaped();
        let ok = if cfg!(target_os = "windows") {
            Command::new("cmd").args(["/C", "start", "", &url]).spawn().is_ok()
        } else if cfg!(target_os = "macos") {
            Command::new("open").arg(&url).spawn().is_ok()
        } else {
            Command::new("xdg-open").arg(&url).spawn().is_ok()
        };
        Ok(JsValue::from(ok))
    });

    let global = ctx.global_object();
    global
        .set(
            js_string!("__ferrousElectronSetTitle"),
            set_title.to_js_function(ctx.realm()),
            false,
            ctx,
        )
        .map_err(|e| e.to_string())?;
    global
        .set(
            js_string!("__ferrousElectronLoadUrl"),
            load_url.to_js_function(ctx.realm()),
            false,
            ctx,
        )
        .map_err(|e| e.to_string())?;
    global
        .set(
            js_string!("__ferrousElectronQuit"),
            quit_fn.to_js_function(ctx.realm()),
            false,
            ctx,
        )
        .map_err(|e| e.to_string())?;
    global
        .set(
            js_string!("__ferrousShellOpenExternal"),
            open_external.to_js_function(ctx.realm()),
            false,
            ctx,
        )
        .map_err(|e| e.to_string())?;

    Ok(())
}

/// Helper to execute `runtime.drain_event_loop()` cleanly after user main-script eval.
pub fn finish_electron_main_init(runtime: &mut WebRuntime) -> JsResult<()> {
    runtime.drain_event_loop()
}
