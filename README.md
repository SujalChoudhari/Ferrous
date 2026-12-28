<p align="center">
  <img src="assets/ferrous-logo.png" alt="Ferrous" width="480" />
</p>

# Ferrous

**Ferrous** is the browser and web-runtime layer built on top of [FerricJS](https://github.com/SujalChoudhari/FerricJS), aimed at compiling real-world web applications into standalone native binaries.

## Workspace Architecture

```text
Ferrous/
├── vendor/ferricjs/      # FerricJS ECMAScript runtime & compiler (git submodule)
└── crates/
    ├── web-runtime/      # Host event loop & Web APIs (timers, fetch, WebSocket, WebCrypto, IndexedDB, WASM)
    ├── dom-engine/       # HTML/CSS/DOM, layout, and native windowing/rendering bridge
    └── packager/         # `ferrous` CLI for running and bundling web apps into native binaries
```

## Quick Start

```sh
# Clone with submodule
git clone --recursive <repo-url>
cd Ferrous

# Run tests
cargo test

# Run a JS file inside the Ferrous web host
cargo run -p ferrous-packager -- run -e "21 * 2"
```

## Roadmap

1. **Phase 1 — Web Runtime Foundation (`web-runtime`):** Async event loop, timers (`setTimeout`/`setInterval`), `URL`, `TextEncoder`/`TextDecoder`, `fetch`, `WebSocket`, `WebCrypto`, and `IndexedDB`.
2. **Phase 2 — Bundling & WASM (`packager` + `web-runtime`):** HTML/CSS/asset ingest, dynamic `import()` over embedded chunks, and `WebAssembly` host integration.
3. **Phase 3 — DOM, CSS & Windowing (`dom-engine`):** Live DOM, CSS layout/paint, and native OS windowing/input events.
4. **Phase 4 — Real-World App Bring-Up:** Local React/Vite SPAs -> open-source chat clients -> complex web apps (Discord / WhatsApp Web).
