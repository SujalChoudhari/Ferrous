<p align="center">
  <img src="assets/ferrous-logo.png" alt="Ferrous" width="480" />
</p>

# Ferrous

**Ferrous** is a Rust web runtime, DOM/layout/raster engine, and site-to-binary packager built on top of [FerricJS](https://github.com/SujalChoudhari/FerricJS). It compiles local web bundles (`dist/` folders) or live `http(s)://` sites into standalone native executables.

[Usage](docs/USAGE.md) · [Architecture](docs/ARCHITECTURE.md) · [Web APIs](docs/WEB-APIS.md)

## Workspace Architecture

```text
Ferrous/
├── vendor/ferricjs/      # FerricJS ECMAScript runtime & module parser (git submodule)
└── crates/
    ├── web-runtime/      # Tokio event loop & Web APIs (fetch, WebSocket, WebCrypto, IndexedDB, WASM, Workers)
    ├── dom-engine/       # Live DOM, CSS styling, taffy layout, tiny-skia rasterizer, image/SVG, winit windowing
    └── packager/         # `ferrous` CLI (`run` and `build`)
```

## Quick Start

```sh
# Clone with submodule
git clone --recursive https://github.com/SujalChoudhari/Ferrous.git
cd Ferrous

# Run a JS file or inline script in the Ferrous web host
cargo run -p ferrous-packager -- run -e "21 * 2"
cargo run -p ferrous-packager -- run path/to/app.mjs

# Compile a local dist/ bundle (index.html + JS chunks + .wasm) into a standalone binary
cargo run -p ferrous-packager -- build ./my-app/dist -o my-app
./my-app            # opens a winit window when a display is present, or runs headless
./my-app --headless # force headless execution

# Compile directly from a live URL (snapshots index.html + scripts, with remote fetch fallback)
cargo run -p ferrous-packager -- build https://example.com -o my-site
./my-site
```

Use `--debug` with `ferrous build` for faster incremental development builds.

## Implemented Web Platform Surface

| Area | Implemented APIs & Backing |
| --- | --- |
| **Event Loop & Globals** | Tokio `current_thread` + `LocalSet` (`TokioJobExecutor`), `setTimeout`/`clearTimeout`, `setInterval`/`clearInterval`, `queueMicrotask`, `requestAnimationFrame`, `performance.now()`, `console`, `TextEncoder`/`TextDecoder`, `URL`/`URLSearchParams`, `atob`/`btoa`, `AbortController`/`AbortSignal`, `structuredClone`, unhandled rejection tracking |
| **Networking & Cookies** | `fetch()` (`reqwest` with `rustls-tls`), `Headers`, `Response` (`text`, `json`, `arrayBuffer`, `body` `ReadableStream`), `VirtualFs` + remote origin fallback, shared `CookieJar` (`Set-Cookie` / `Cookie` / `document.cookie`), `WebSocket` (`ws://` & `wss://` text and binary `ArrayBuffer` frames via `tokio-tungstenite`) |
| **Web Crypto** | `crypto.getRandomValues`, `crypto.randomUUID`, `crypto.subtle` (`digest`, `generateKey`, `importKey`/`exportKey` in `raw`/`spki`/`pkcs8`/`jwk`, `encrypt`/`decrypt` AES-GCM & AES-CBC, `sign`/`verify` HMAC/ECDSA/Ed25519, reusable P-256 `ECDH`, `HKDF`, `PBKDF2`) |
| **Storage & Offline** | Persistent `localStorage`, `sessionStorage`, `indexedDB` (`redb`-backed stores, `createIndex`, `index()`, `IDBKeyRange`, `openCursor`), `caches` (`CacheStorage`/`Cache`), `navigator.serviceWorker` registration surface |
| **WebAssembly** | `WebAssembly.Module`, `Instance`, `Memory`, `compile`, `instantiate`, `instantiateStreaming` (`wasmi`) with JS function imports (`importObject`) and bidirectional `WebAssembly.Memory` |
| **DOM, CSS & Windowing** | `document`, `Element`, `Node`, `Event`/`CustomEvent`/`MouseEvent`/`KeyboardEvent`/`InputEvent`, `querySelector`/`querySelectorAll`, `classList`, `style`, `innerHTML`, `getComputedStyle`, `CSSStyleSheet`, `Range`/`Selection`, `ShadowRoot`, `contenteditable`, `taffy` flexbox/grid/block layout + `hit_test`, `tiny-skia` 2D rasterizer, `winit` + `softbuffer` native window |
| **Workers, Observers & Media** | `Worker` (background OS threads), `SharedWorker`, `MessageChannel`/`MessagePort`, `BroadcastChannel`, `MutationObserver`, `ResizeObserver`, `IntersectionObserver`, `Blob`, `File`, `FileReader`, `URL.createObjectURL`, PNG/JPEG/WebP (`image`) & SVG (`resvg`) `<img>` decoding, `<canvas>` 2D, `navigator.clipboard` |

## Environment Variables

- `FERROUS_STORAGE_DIR`: Override the directory where `ferrous_storage.redb` (`localStorage` and `indexedDB`) is stored (defaults to `~/.local/share/ferrous/default`).
- `FERROUS_TLS_INSECURE=1`: Allow self-signed TLS certificates in `fetch()` (for local development/testing).

## Testing & Verification

```sh
# Run all crate unit and integration tests
cargo test -p ferrous-web-runtime -p ferrous-dom-engine -p ferrous-packager

# Lint workspace crates
cargo clippy -p ferrous-web-runtime -p ferrous-dom-engine -p ferrous-packager --all-targets --no-deps -- -D warnings
```

> **Note:** Ferrous uses cross-platform Rust crates (`winit`, `softbuffer`, `reqwest`, `tokio-tungstenite`, `redb`, `wasmi`, `ring`), while the current CI/test baseline was verified on Linux x86-64.
