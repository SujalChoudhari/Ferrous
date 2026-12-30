<p align="center">
  <img src="assets/ferrous-logo.png" alt="Ferrous" width="480" />
</p>

# Ferrous

**Ferrous** is a Rust web runtime, DOM/layout/raster engine, and site-to-binary packager built on top of [FerricJS](https://github.com/SujalChoudhari/FerricJS). It compiles local web bundles (`dist/` folders) or live `http(s)://` sites into standalone native executables.

[Usage](docs/USAGE.md) · [Architecture](docs/ARCHITECTURE.md) · [Web APIs](docs/WEB-APIS.md)

## Execution Model (`--aot`)

- **Static JS bundles** → AOT-compiled via **FerricJS** (`shipment emit-module`) into native Rust crates and x86-64 machine code inside the executable (**zero Boa, zero V8 running app JS**).
- **Dynamic JS** (`eval`, `new Function`, runtime-fetched `<script src>` chunks) → compiled to bytecode and executed strictly inside **FerricVM** (`ferric_rt::ferric_vm`).
- **UI layer** → `--webview-paint` pushes typed `{op, ...}` DOM patches over IPC to a zero-app-JS `painter.html` host (or uses pure-Rust `ferrous-dom-engine` with `taffy` + `tiny-skia` + `winit`).

## Workspace Architecture

```text
Ferrous/
├── vendor/ferricjs/                    # FerricJS AOT compiler, runtime & FerricVM
└── crates/
    ├── web-runtime/                    # Legacy Tokio/Boa event loop & Web APIs
    ├── dom-engine/                     # Live DOM, CSS selectors, taffy layout, tiny-skia raster, winit windowing
    └── packager/                       # `ferrous` CLI (`run`, `build`, `--aot`, `--webview-paint`)
        └── templates/aot_web_host/     # Native AOT+FerricVM web host (web_host.rs, web_apis.rs, painter.html)
```

## Quick Start

```sh
# 1. Build the FerricJS AOT emitter (`shipment`)
cargo build --manifest-path vendor/ferricjs/Cargo.toml --release --bin shipment

# 2. Compile a live site with FerricJS AOT + FerricVM (native Windows MSVC — no WSL required)
cargo run -p ferrous-packager -- build https://web.whatsapp.com -o WhatsAppWebQr.exe --aot --webview-paint --debug

# 3. Inspect runtime trace without opening a window
./WhatsAppWebQr.exe --headless --trace
```

## AOT + FerricVM Web Platform Surface

| Area | Implemented APIs & Backing |
| --- | --- |
| **JS Execution** | FerricJS static AOT Rust crates (`wa_bundle_0..N`) + FerricVM bytecode VM (closures with live mutation, `async`/`await`, generators, `class`/`super`, destructuring, spread, `?.`, `??=`/`&&=`/`||=`, `arguments`, regex, templates, `BigInt`, `try`/`catch`/`finally`, `switch`, labelled `break`/`continue`) |
| **Networking** | `XMLHttpRequest` & `fetch` (`reqwest` `rustls-tls`, Chrome 131 + `Sec-CH-UA` headers), TLS `WebSocket` (`tungstenite`, binary `ArrayBuffer`/`Uint8Array` + text frames, `WsIn::Open` microtask barrier) |
| **Web Crypto** | `crypto.getRandomValues`, `crypto.randomUUID` (`getrandom`), `crypto.subtle` (`SHA-256`/`384`/`512`, `HMAC`, `HKDF`, `X25519`, `AES-GCM`, `AES-CBC`, `AES-CTR`, `importKey`/`exportKey`/`generateKey`) |
| **Storage & Encoding** | Dexie-compatible in-memory `indexedDB` (request-tracked tx completion, `IDBKeyRange`, `cmp`, `deleteIndex`, `index()`), `caches` (`CacheStorage`), Latin-1 `atob`/`btoa`, real `Uint8Array`-backed `TextEncoder`/`TextDecoder` |
| **DOM & IPC Painter** | Live DOM tree (`DocumentFragment` flattening, camelCase `dataset`, `style`, `MessageChannel`, `CanvasRenderingContext2D` -> batched `{op: "canvas2d"}` patches, `document.hasFocus()`, ~100 DOM/Event/Web constructors), zero-app-JS `painter.html` IPC receiver |

## Testing & Verification

```sh
# Run workspace crate tests
cargo test -p ferrous-web-runtime -p ferrous-dom-engine -p ferrous-packager

# Lint workspace crates
cargo clippy -p ferrous-web-runtime -p ferrous-dom-engine -p ferrous-packager --all-targets --no-deps -- -D warnings
```

> **Note:** Native Windows MSVC builds (PowerShell 5.1, no WSL) and Linux x86-64 builds are supported. Set `CARGO_TARGET_DIR` to reuse compiled bundle caches across rebuilds.
