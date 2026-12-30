# Implemented Web APIs

Ferrous has two native web host surfaces:
1. **AOT + FerricVM host** (`crates/packager/templates/aot_web_host/`) — used by `ferrous build --aot`. Runs directly over `ferric_rt::runtime` & `ferric_rt::ferric_vm` (**zero Boa, zero V8 executing app JS**).
2. **Legacy WebRuntime host** (`crates/web-runtime/src/`) — used by `ferrous run` and non-`--aot` builds.

---

## AOT + FerricVM Host (`--aot`)

### Core DOM & Event Loop (`web_host.rs`)
- Live DOM tree backed by `ferrous-dom-engine` with 1:1 `resetTree` node IDs and incremental `{op, ...}` JSON DOM-patch IPC.
- Live accessors: `document.body`, `document.head`, `document.documentElement`, `document.cookie`, `nodeValue`, `localName`, `namespaceURI`, `ownerDocument`, `parentNode`, `parentElement`, `firstChild`, `lastChild`, `nextSibling`, `previousSibling`, `children`, `childNodes`, `style`.
- `DocumentFragment` (`nodeType: 11`) flattening and cleanup in `appendChild`/`insertBefore`.
- CamelCase `dataset` hydration + `setAttribute` sync.
- Real `MessageChannel` (`port1`/`port2`) dispatching `onmessage` & `addEventListener("message")` via 0 ms timers (used by React 19 `JSScheduler` and Meta `ImmediateImplementation`).
- ~100 standard DOM/CSS/Event/Web constructors with `.prototype` (including `HTMLIFrameElement`, `HTMLTextAreaElement`, `ShadowRoot`, `CSS.supports`, `CSS.escape`).
- `URL`, `URLSearchParams`, `matchMedia`, `getComputedStyle`, `requestAnimationFrame`, `requestIdleCallback`, `MutationObserver`, `ResizeObserver`, `IntersectionObserver`, `AbortController`, `document.hasFocus()`.
- `CanvasRenderingContext2D`: emits batched `{op: "canvas2d"}` patches (`fillStyle`, `strokeStyle`, `lineWidth`, `fillRect`, `strokeRect`, `clearRect`, paths, transforms) plus `canvas.width`/`height` accessors.
- `obj_set` writes properties onto `Value::Function` and `Value::Array` as well as `Value::Object` (e.g., `WebSocket.OPEN`, `XMLHttpRequest.DONE`, `DOMStringList.contains`, constructor `.prototype`s).
- Dynamic `<script>` loading: fetches with Chrome 131 headers and compiles/executes strictly inside **`ferric_rt::ferric_vm::indirect_eval`**.

### Extended Web APIs (`web_apis.rs`)
- **Binary & Encoding:** Latin-1 `atob` / `btoa` (preserves raw `0x00..0xFF` bytes), real `Uint8Array`-backed `TextEncoder` / `TextDecoder`.
- **`XMLHttpRequest`:** Real `reqwest` blocking client with Chrome 131 + `Sec-CH-UA` headers, `open`, `setRequestHeader`, `send`, `getResponseHeader`, `getAllResponseHeaders`, `responseType` (`""`, `"text"`, `"json"`, `"arraybuffer"`), and async `readystatechange`/`load`/`loadend`/`error` events.
- **`fetch`:** Real `reqwest` client with Chrome 131 + `Sec-CH-UA` headers, `method`, `body`, `status`, `ok`, `headers.get`, `text()`, `json()`, `arrayBuffer()`.
- **`WebSocket`:** Real TLS binary (`ArrayBuffer`/`Uint8Array`) + text WebSocket (`tungstenite` over `rustls`) on a background thread pumped into `drain_timers_and_jobs`. Sends `Origin` and Chrome 131 `User-Agent`.
- **`crypto`:** CSPRNG `getRandomValues` & `randomUUID` (`getrandom`), plus `crypto.subtle`:
  - `digest`: `SHA-256`, `SHA-384`, `SHA-512` (`sha2`)
  - `sign` / `verify`: `HMAC` (`hmac`)
  - `deriveBits` / `deriveKey`: `HKDF` (`hkdf`) & **`X25519`** (`x25519-dalek`, RFC 7748 `pkcs8`/`raw` keys)
  - `encrypt` / `decrypt`: `AES-GCM` (`aes-gcm`), `AES-CBC` (`aes` + `cbc` PKCS7), & **`AES-CTR`** (`ctr` `Ctr128BE`)
  - `importKey`, `exportKey`, `generateKey`, and DOM-compatible `NotSupportedError` / `OperationError` rejections
- **`indexedDB` & `caches`:** Dexie-compatible in-memory store with `open`, `deleteDatabase`, `databases`, `cmp`, `IDBKeyRange` (`only`/`lowerBound`/`upperBound`/`bound`), async `onupgradeneeded`/`onsuccess`, request-tracked transaction completion (`complete` fires after pending requests drain + idle grace period), `createObjectStore` (`keyPath`/`autoIncrement`), `deleteObjectStore`, `createIndex`/`deleteIndex`/`index()` query methods, `put`, `add`, `get`, `delete`, `getAll`, `getAllKeys`, `clear`, `count`, `openCursor`, `openKeyCursor`, plus `globalThis.caches` (`CacheStorage`).

---

## Legacy WebRuntime Host (`crates/web-runtime/src/`)

- **`event_loop.rs`**: `TokioJobExecutor` + `WebHostHooks` (microtask draining, timer scheduling, unhandled rejection tracking).
- **`fetch.rs`**: Async `fetch` (`reqwest`, `VirtualFs`, shared `CookieJar`, `AbortSignal`, `ReadableStream`).
- **`websocket.rs`**: `WebSocket` (`tokio-tungstenite`).
- **`crypto.rs`**: `ring` + `aes` + `cbc` + `p256` (`digest`, `encrypt`/`decrypt`, `sign`/`verify`, `ECDH`, `HKDF`, `PBKDF2`).
- **`storage.rs`**: `redb`-backed `localStorage`, `sessionStorage`, and `indexedDB`.
- **`wasm.rs`**: `wasmi` `WebAssembly` support (`Module`, `Instance`, `Memory`, `compile`, `instantiate`, `instantiateStreaming`).
- **`workers_and_blobs.rs`**: Background OS-thread `Worker`s, `MessageChannel`, `Blob`, `File`, `FileReader`.
