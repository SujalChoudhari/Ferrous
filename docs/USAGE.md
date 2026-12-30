# Ferrous Usage Guide

## Prerequisites

- **Rust toolchain** (MSVC on Windows — **no WSL required**)
- **`shipment` compiler binary** (FerricJS AOT emitter):
  ```sh
  cargo build --manifest-path vendor/ferricjs/Cargo.toml --release --bin shipment
  ```

On Windows PowerShell, ensure Cargo is on `PATH`:
```powershell
$env:PATH = "C:\Users\sujal\.cargo\bin;" + $env:PATH
```

## 1. Compiling a Site with FerricJS AOT + FerricVM (`--aot`)

Compile a local `dist/` folder or live `http(s)://` site so static JS is lowered directly to native Rust machine code and dynamic JS runs inside **FerricVM**:

```sh
# Standalone native binary using zero-app-JS DOM-patch painter (--webview-paint)
cargo run -p ferrous-packager -- build https://web.whatsapp.com -o WhatsAppWebQr.exe --aot --webview-paint --debug

# Local dist/ bundle
cargo run -p ferrous-packager -- build ./my-app/dist -o my-app.exe --aot --webview-paint

# Release build (LTO + stripped symbols)
cargo run -p ferrous-packager -- build https://example.com -o my-site.exe --aot --webview-paint
```

### Runtime Flags on Compiled Executables

| Flag | Purpose |
| --- | --- |
| `--headless` | Run without opening a GUI window; prints summary (`static_aot_bundles`, `errors`, `patches`) and exits. |
| `--trace` | Log runtime host activity (`script-fetch`, `script-vm`, `xhr`, `fetch`, `websocket`, `subtle`, `indexedDB`, `error`). |

Example:
```sh
./WhatsAppWebQr.exe --headless --trace
```

## 2. Legacy Web Runtime (`ferrous run` / non-`--aot` `ferrous build`)

```sh
# Run an inline JS snippet or ES module
cargo run -p ferrous-packager -- run -e "new URL('https://ferrous.dev/?a=1').searchParams.get('a')"
cargo run -p ferrous-packager -- run ./app.mjs

# Build using the legacy WebRuntime + dom-engine host
cargo run -p ferrous-packager -- build ./my-app/dist -o my-app
```

## 3. Environment Variables

| Variable | Purpose |
| --- | --- |
| `CARGO_TARGET_DIR` | Reuse a shared Cargo target directory across builds (e.g. `D:\Software\FerrousTests\_aot_target`). |
| `FERROUS_TRACE=1` | Same as `--trace` on AOT executables. |
| `FERROUS_STORAGE_DIR` | Directory for `ferrous_storage.redb` (legacy `web-runtime` storage). |
| `FERROUS_TLS_INSECURE=1` | Accept self-signed TLS certificates in legacy `fetch()` (local dev only). |

## 4. Debugging Sites in `--aot` Mode

1. Run the executable with `--headless --trace` to inspect `script-fetch`, `script-vm`, `xhr`, `fetch`, `websocket`, `subtle`, and `indexedDB` calls plus any runtime errors.
2. Add or fix missing Web APIs in `crates/packager/templates/aot_web_host/web_apis.rs` (or DOM behaviors in `web_host.rs`).
3. Add or fix missing dynamic JS syntax/runtime features in `vendor/ferricjs/templates/aot/ferric_vm/`.
4. Keep `crates/packager/templates/aot_web_host/painter.html` strictly free of app JS — it must only apply `{op, ...}` DOM patches and forward UI events back over IPC.
