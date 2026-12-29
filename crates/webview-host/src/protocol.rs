//! `ferrous://` custom protocol handler serving `VirtualFs` assets from memory.

use std::borrow::Cow;

use ferrous_web_runtime::virtual_fs::VirtualFs;

/// Map a virtual asset path to its HTTP `Content-Type`.
pub fn mime_type_for_path(path: &str) -> &'static str {
    let lower = path.split(['?', '#']).next().unwrap_or(path).to_ascii_lowercase();
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") || lower.ends_with(".cjs") {
        "application/javascript; charset=utf-8"
    } else if lower.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if lower.ends_with(".wasm") {
        "application/wasm"
    } else if lower.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".woff2") {
        "font/woff2"
    } else if lower.ends_with(".ttf") {
        "font/ttf"
    } else {
        "application/octet-stream"
    }
}

/// Serve a `ferrous://localhost/...` request directly from `VirtualFs`.
pub fn serve_ferrous_request(
    vfs: &VirtualFs,
    request: &http::Request<Vec<u8>>,
) -> http::Response<Cow<'static, [u8]>> {
    let raw_path = request.uri().path();
    let path = if raw_path.is_empty() || raw_path == "/" {
        "/index.html"
    } else {
        raw_path
    };

    if let Some(bytes) = vfs.get(path) {
        let mime = mime_type_for_path(path);
        http::Response::builder()
            .status(200)
            .header("Content-Type", mime)
            .header("Access-Control-Allow-Origin", "*")
            .body(Cow::Owned(bytes))
            .unwrap()
    } else {
        let msg = format!("Not found in VirtualFs: {path}");
        http::Response::builder()
            .status(404)
            .header("Content-Type", "text/plain; charset=utf-8")
            .body(Cow::Owned(msg.into_bytes()))
            .unwrap()
    }
}
