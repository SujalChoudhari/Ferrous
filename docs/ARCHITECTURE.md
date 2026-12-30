# Ferrous Architecture

Ferrous compiles web bundles (`index.html`, JS modules, CSS, images, `.wasm`) and live `http(s)://` sites into standalone native executables powered by [FerricJS](https://github.com/SujalChoudhari/FerricJS).

## Dual Execution Architecture (`--aot`)

Ferrous supports an **AOT + FerricVM** pipeline (`ferrous build --aot`) with **zero Boa** and **zero V8 executing application JavaScript**:

```mermaid
flowchart TD
    App["Web App (index.html + static JS + CSS)"] --> Packager["crates/packager (ferrous --aot)"]
    Packager -->|"shipment emit-module"| StaticRs["wa_bundle_0..N (Native Rust crates)"]
    Packager -->|"shipment emit-runtime"| FerricRt["ferric_rt (runtime + FerricVM)"]
    StaticRs --> Binary["Standalone Native Executable"]
    FerricRt --> Binary
    Binary -->|"eval / new Function / dynamic script chunks"| FerricVM["FerricVM (pure-Rust bytecode VM)"]
    Binary -->|"DOM-patch diffs ({op, ...}) over IPC"| Painter["Zero-app-JS painter (--webview-paint) or dom-engine"]
```

- **Static JS bundles** → lowered at build time via `shipment emit-module` into independent Rust crates (`wa_bundle_0` .. `wa_bundle_N`) compiled in parallel into native x86-64 machine code.
- **Dynamic JS** (`eval`, `new Function`, runtime-fetched `<script src>` chunks) → parsed and compiled to bytecode and executed strictly inside **FerricVM** (`ferric_rt::ferric_vm`).
- **UI layer**:
  - `--aot --webview-paint`: pushes typed `{op, ...}` DOM patches over IPC to `painter.html` (zero app JS runs inside WebView2) and sends click/input/keydown/resize events back to the native binary.
  - Default `dom-engine`: pure-Rust `taffy` layout + `tiny-skia` rasterizer + `winit`/`softbuffer` window.

## Workspace Layout

```text
Ferrous/
├── vendor/ferricjs/                    # FerricJS AOT compiler, runtime & FerricVM
└── crates/
    ├── web-runtime/                    # Legacy Boa/Tokio web runtime & integration tests
    ├── dom-engine/                     # Live DOM, CSS selector engine, taffy layout, tiny-skia raster, winit
    └── packager/
        ├── src/aot_bundler.rs          # Parallel Cargo workspace AOT+FerricVM bundler
        ├── src/bundler.rs              # Live site ingester (Chrome 131 + Sec-CH-UA headers) & legacy packager
        └── templates/aot_web_host/     # Native web host (web_host.rs, web_apis.rs, painter.html)
```

## Key Components

### 1. `crates/packager/src/aot_bundler.rs`
- Generates a parallel Cargo workspace (`ferric_rt` shared crate + independent `wa_bundle_*` crates + `ferrous-aot-app` binary) with `opt-level = 3` on `ferric_rt` and `opt-level = 2` on `ferrous-aot-app` so incremental app rebuilds take ~15–20 s while FerricVM stays fast.
- Sets `debug = 0` and a 64 MB MSVC stack (`/STACK:67108864`) for large production bundles and React 19 trees.
- Preserves `globalThis.Function.prototype` (`apply`/`call`/`bind`/`toString`/`[Symbol.hasInstance]`) when installing `ferric_vm` globals, and fixes `vendor/ferricjs/src/dynamic_aot/expressions.rs` so `Function` references resolve to `globalThis.Function` rather than an anonymous empty-prototype function.
- Batches IPC DOM + `canvas2d` patches in chunks of 256 in `run_gui()`.
- Runs `<script type="application/json" data-sjs>` payloads through `ServerJS.handle` for Meta/Comet sites.

### 2. `crates/packager/templates/aot_web_host/`
- **`web_host.rs`**: Native Rust DOM/BOM host directly over `ferric_rt::runtime` & `ferric_rt::ferric_vm`: live `DocumentFragment` flattening, camelCase `dataset`, `nodeValue`, `style`, `document.cookie`, `document.hasFocus()`, `CanvasRenderingContext2D` -> `{op: "canvas2d"}` patches, non-`Object` `obj_set` fallback (`Function`/`Array`), real `MessageChannel` (0 ms timer dispatch), ~100 DOM/CSS/Event/Web constructors with `.prototype`, `URLSearchParams`, `requestIdleCallback`, and dynamic `<script>` fetch → `ferric_vm::indirect_eval`.
- **`web_apis.rs`**: Extended native Web APIs:
  - Latin-1 `atob` / `btoa` & Annex B `String.prototype.substr` polyfill
  - Real `Uint8Array`-backed `TextEncoder` / `TextDecoder`
  - Real `XMLHttpRequest` (`reqwest` blocking with Chrome 131 + `Sec-CH-UA` headers)
  - Real `crypto.subtle` (SHA-256/384/512, HMAC, HKDF, `X25519` via `x25519-dalek`, AES-GCM, AES-CBC, `AES-CTR` via `ctr`) + CSPRNG `getRandomValues`/`randomUUID`
  - Real TLS `WebSocket` (`tungstenite` over `rustls`, binary `ArrayBuffer`/`Uint8Array` + text frames pumped into `drain_timers_and_jobs` with `WsIn::Open` microtask barrier)
  - Dexie-compatible in-memory `indexedDB` (request-tracked tx `complete`, `IDBKeyRange`, `cmp`, `onupgradeneeded`/`onsuccess`, object stores, indexes, `put`/`add`/`get`/`delete`/`getAll`/`getAllKeys`/`count`/`clear`/`openCursor`/`openKeyCursor`) + `caches` (`CacheStorage`)
  - Upgraded `fetch` (`method`, `body`, `status`, `ok`, `headers.get`, `text()`, `json()`, `arrayBuffer()`)
- **`painter.html`**: Dumb zero-app-JS DOM + `canvas2d` patch receiver with 1:1 `resetTree` node IDs, `ready` IPC handshake, `window.onerror` + per-patch `try/catch` reporting, and `<script>` / `on*` attribute stripping.

### 3. `vendor/ferricjs/templates/aot/ferric_vm/`
Compact pure-Rust bytecode VM over `runtime::Value` & `runtime::Binding` supporting:
- Lexical closure capture (`own_bindings` + `parent_map` for arbitrary nesting and live mutation)
- `async`/`await`, generators (`function*`), `async function*`
- `class` / `extends` / `super()` / `super.prop`
- Destructuring (`let`/`const`/`var`/assignment/`for-in`/`for-of`), `spread` (`...`), `arguments`
- Optional chaining (`?.`, `?.()`), nullish/logical assignment (`??=`, `&&=`, `||=`)
- Template literals, regex literals, `BigInt` literals, `switch` (with fallthrough), `do..while`, `for..in`, `for..of`, labelled `break`/`continue`, `try`/`catch`/`finally`

### 4. `crates/dom-engine`
- `DomTree` & selector engine supporting comma-separated selector lists, attribute selectors (`[data-sjs]`, `[data-async-css="1"]`), and `:not(...)`.
- `taffy` flexbox/grid/block layout, `tiny-skia` 2D rasterizer, PNG/JPEG/WebP (`image`) & SVG (`resvg`) decoding, and `winit` + `softbuffer` native windowing.
