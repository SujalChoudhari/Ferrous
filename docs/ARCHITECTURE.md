# Ferrous Architecture

Ferrous turns web bundles (`index.html`, JS modules, CSS, images, `.wasm`) into standalone native binaries by pairing [FerricJS](https://github.com/SujalChoudhari/FerricJS) (the ECMAScript engine) with a Rust Web-Platform host and 2D rendering stack.

## How the Pieces Fit Together

```mermaid
flowchart TD
    App["Web App (index.html + JS + CSS + WASM)"] --> Packager["crates/packager (ferrous CLI)"]
    Packager -->|"embeds assets into generated Rust binary"| Binary["Standalone Executable"]
    Binary --> Runtime["crates/web-runtime (WebRuntime)"]
    Runtime -->|"ECMAScript execution"| FerricJS["vendor/ferricjs (Boa 0.22)"]
    Runtime -->|"Async timers, fetch, WebSocket"| Tokio["Tokio current_thread + LocalSet"]
    Runtime -->|"DOM mutations, layout, hit-test"| DomEngine["crates/dom-engine (Document)"]
    DomEngine -->|"Flexbox / Grid"| Taffy["taffy"]
    DomEngine -->|"2D pixels + images + SVG"| Skia["tiny-skia / image / resvg"]
    DomEngine -->|"OS Window & Input"| Winit["winit + softbuffer"]
```

## The Three Workspace Crates

### 1. `crates/web-runtime` (`ferrous-web-runtime`)
Owns the JavaScript `Context` (via `ferricjs`) and wires browser APIs onto `globalThis`:
- **`TokioJobExecutor`** (`src/event_loop.rs`): Single-threaded `tokio` `LocalSet` event loop. Runs one timer/macrotask at a time and drains all microtasks (`Promise` reactions, `queueMicrotask`) between macrotasks. Sleeps with `tokio::time::sleep_until` when idle.
- **`WebHostHooks`** (`src/event_loop.rs`): Tracks unhandled `Promise` rejections so `ferrous run` and compiled apps exit non-zero on uncaught async errors.
- **`VirtualFs` & `VirtualModuleLoader`** (`src/virtual_fs.rs`): Thread-safe (`Arc<RwLock<...>>`) in-memory filesystem so `import`, dynamic `import()`, `fetch("/...")`, and `Worker("/...")` resolve embedded assets offline without touching disk.

### 2. `crates/dom-engine` (`ferrous-dom-engine`)
Owns the visual page state without a browser process:
- **`DomTree` & HTML parser** (`src/dom.rs`): Elements, text nodes, attributes, classes, inline styles, `<style>` rules, and `querySelector` / `querySelectorAll`.
- **`style` & `layout`** (`src/style.rs`, `src/layout.rs`): Parses CSS properties and computes coordinates with `taffy` (Flexbox, Grid, Block), plus `hit_test(x, y)` for mouse clicks.
- **`raster` & `media`** (`src/raster.rs`, `src/media.rs`): Renders boxes, rounded borders, bitmap text, PNG/JPEG/WebP (`image`), SVG (`resvg`), and `<canvas>` 2D into an RGBA framebuffer with `tiny-skia`.
- **`window`** (`src/window.rs`): Opens a `winit` window + `softbuffer` surface when a graphical display (`DISPLAY` / `WAYLAND_DISPLAY` / Windows / macOS) is present, forwarding clicks and resizes back into `WebRuntime`.

### 3. `crates/packager` (`ferrous`)
The CLI (`src/main.rs`) and compiler (`src/bundler.rs`):
- `ferrous run`: Runs a `.js` / `.mjs` file or `-e` expression directly inside `WebRuntime`.
- `ferrous build <dir-or-url> -o <bin>`:
  1. Scans `<dir>` (or fetches `<url>` + discovered `<script>` tags).
  2. Generates a temporary Cargo project embedding all assets with `include_bytes!`.
  3. Compiles it into a single standalone executable that runs `WebRuntime` (opening a `winit` window if a display is available, or running headlessly with `--headless`).
