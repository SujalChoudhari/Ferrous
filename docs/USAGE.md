# Ferrous Usage Guide

## 1. Running Scripts (`ferrous run`)

Run a local `.js` or `.mjs` file, or pass an inline expression with `-e`:

```sh
# Inline expression
cargo run -p ferrous-packager -- run -e "new URL('https://ferrous.dev/?a=1').searchParams.get('a')"

# Local script or ES module (.mjs auto-enables module mode, or pass --module)
cargo run -p ferrous-packager -- run ./app.mjs
cargo run -p ferrous-packager -- run --module -e "await Promise.resolve(); console.log('ok')"
```

`ferrous run` automatically drains all timers (`setTimeout`/`setInterval`), `fetch()` requests, `WebSocket` connections, and microtasks before exiting `0`. Uncaught exceptions and unhandled promise rejections exit with status `1`.

## 2. Compiling a Web App (`ferrous build`)

### From a local `dist/` directory (Vite, Webpack, Parcel, static HTML)
```sh
cargo run -p ferrous-packager -- build ./my-app/dist -o my-app
./my-app
```

- Pass `--debug` to `ferrous build` for faster development compiles.
- When a graphical display is present, `./my-app` opens a native `winit` window.
- Pass `--headless` to `./my-app --headless` to run without opening a window (useful in CI/servers).

### From a live `http(s)://` URL
```sh
cargo run -p ferrous-packager -- build https://example.com -o my-site
./my-site
```

Ferrous fetches `index.html` and statically linked `<script>` assets into the binary, and configures `base_origin` so runtime `fetch("/api/...")` calls automatically fall back to the origin server with cookie persistence.

## 3. Environment Variables

| Variable | Purpose |
| --- | --- |
| `FERROUS_STORAGE_DIR` | Directory for `ferrous_storage.redb` (`localStorage` & `indexedDB`). Defaults to `~/.local/share/ferrous/default`. |
| `FERROUS_TLS_INSECURE=1` | Accept self-signed TLS certificates in `fetch()` (local dev only). |

## 4. Current Scope & Extending Missing APIs

Ferrous is a modular Rust web host, not a full Chromium/Gecko replacement. Large production SPAs (like live `discord.com` or `web.whatsapp.com`) may use browser APIs not yet implemented (for example `WebRTC`, full CSS pseudo-selectors, or `ServiceWorker` background fetch interception).

When bringing up a new site:
1. Run the compiled binary from a terminal to see the first `ReferenceError` / `TypeError` on `stderr`.
2. Add the missing API in `crates/web-runtime/src/` (or `crates/dom-engine/src/` for layout/paint features).
3. Add a regression test under `crates/web-runtime/tests/` and run `cargo test`.
