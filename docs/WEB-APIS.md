# Implemented Web APIs

Each module in `crates/web-runtime/src/` implements a slice of the browser platform on top of `ferricjs` (`boa_engine`).

## Event Loop & Core Globals
- **`event_loop.rs`**: `TokioJobExecutor` + `WebHostHooks` (microtask draining, timer scheduling, unhandled promise rejection tracking).
- **`boa_wintertc` + `boa_runtime`** (wired in `lib.rs`): `setTimeout`, `clearTimeout`, `setInterval`, `clearInterval`, `queueMicrotask`, `console`, `TextEncoder`, `TextDecoder`, `URL`, `atob`, `btoa`, `structuredClone`.
- **`performance.rs`**: Monotonic `performance.now()` in milliseconds.
- **`url_search_params.rs`**: `URLSearchParams` and live `URL.prototype.searchParams`.
- **`abort.rs`**: `AbortController`, `AbortSignal` (`abort()`, `timeout()`, `any()`, `throwIfAborted()`).

## Networking & Cookies
- **`fetch.rs`**: Async `fetch(input, init?)` using `reqwest` (`rustls-tls`).
  - Checks `VirtualFs` first for `/...`, `blob:...`, and `ferrous.local` URLs.
  - Falls back to `base_origin` when built from a live URL (`ferrous build https://...`).
  - Attaches and stores cookies via a shared `CookieJar` (`Set-Cookie` -> `Cookie`).
  - Supports `AbortSignal` cancellation and `response.body` (`ReadableStream`).
- **`websocket.rs`**: `WebSocket(url)` (`ws://` and `wss://`) using `tokio-tungstenite`.
  - Runs network I/O on `tokio::task::spawn_local` and pumps `open`, `message` (UTF-8 text & binary `ArrayBuffer`), `error`, and `close` events into JS so microtasks drain between frames.

## Web Crypto
- **`crypto.rs`**:
  - `crypto.getRandomValues` & `crypto.randomUUID` (`ring::rand::SystemRandom`).
  - `crypto.subtle`:
    - `digest`: `SHA-1`, `SHA-256`, `SHA-384`, `SHA-512` (`ring`).
    - `encrypt` / `decrypt`: `AES-GCM` (`ring`) and `AES-CBC` (`aes` + `cbc`).
    - `sign` / `verify`: `HMAC`, `ECDSA` (P-256), `Ed25519` (`ring`).
    - `deriveBits` / `deriveKey`: reusable `ECDH` P-256 (`p256`), `HKDF`, `PBKDF2`.
    - `importKey` / `exportKey`: `raw`, `spki`, `pkcs8`, `jwk`.

## Storage & Offline
- **`storage.rs`**: Backed by `redb` (`ferrous_storage.redb`, lazily opened on first storage access):
  - `localStorage` (persistent) & `sessionStorage` (in-memory per runtime).
  - `indexedDB`: `open`, `onupgradeneeded`, `IDBDatabase`, `IDBTransaction`, `IDBObjectStore` (`put`, `add`, `get`, `delete`, `clear`, `getAll`, `count`, `openCursor`, `createIndex`, `index`).
- **`service_worker_and_cookies.rs`**: `caches` (`CacheStorage`/`Cache`), `navigator.serviceWorker` registration surface, and `IDBKeyRange`.

## WebAssembly
- **`wasm.rs`**: Powered by `wasmi`:
  - `WebAssembly.Module`, `Instance`, `Memory`, `compile`, `instantiate`, `instantiateStreaming`.
  - Supports JS callback imports (`importObject.env.*`) and bidirectional `WebAssembly.Memory` sync with JS `ArrayBuffer` / `DataView` / `TypedArray`.

## DOM, Workers, Observers & Media
- **`dom_bridge.rs`**: `window`, `document`, `Element`, `Node`, `Event`/`CustomEvent`/`MouseEvent`/`KeyboardEvent`/`InputEvent`, `querySelector`/`All`, `classList`, `style`, `innerHTML`, `requestAnimationFrame`, `navigator` (including `clipboard`), `location`, `history`, `MutationObserver`, `ResizeObserver`, `IntersectionObserver`, `<canvas>` 2D, and `<img>` auto-decoding.
- **`workers_and_blobs.rs`**: `Worker(url)` (real background OS threads with isolated `WebRuntime`s), `MessageChannel`/`MessagePort`, `Blob`, `File`, `FileReader`, `URL.createObjectURL`.
- **`m7_apis.rs`**: `getComputedStyle`, `CSSStyleSheet`, `Range`/`Selection`, `ShadowRoot` (`attachShadow`), `contenteditable`, `BroadcastChannel`, `SharedWorker`, `Notification`, `ReadableStream`, and `<audio>`/`<video>` stubs.
