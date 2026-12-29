use std::path::Path;

use ferrous_web_runtime::{VirtualFs, WebRuntime};
use ferrous_webview_host::ipc::{
    format_ipc_event_js, format_ipc_response_js,
};
use ferrous_webview_host::protocol::{mime_type_for_path, serve_ferrous_request};
use http::Request;

#[test]
fn protocol_serves_virtual_fs_assets_with_mime_types() {
    assert_eq!(mime_type_for_path("/index.html"), "text/html; charset=utf-8");
    assert_eq!(mime_type_for_path("/app.js"), "application/javascript; charset=utf-8");
    assert_eq!(mime_type_for_path("/styles.css"), "text/css; charset=utf-8");
    assert_eq!(mime_type_for_path("/logo.svg"), "image/svg+xml");

    let vfs = VirtualFs::new();
    vfs.insert("/index.html", b"<h1>Hello Ferrous</h1>".to_vec());
    vfs.insert("/assets/app.js", b"console.log(1);".to_vec());

    let req_root = Request::builder()
        .uri("ferrous://localhost/")
        .body(Vec::new())
        .unwrap();
    let resp_root = serve_ferrous_request(&vfs, &req_root);
    assert_eq!(resp_root.status(), 200);
    assert_eq!(resp_root.body().as_ref(), b"<h1>Hello Ferrous</h1>");
    assert_eq!(
        resp_root.headers().get("content-type").unwrap(),
        "text/html; charset=utf-8"
    );

    let req_js = Request::builder()
        .uri("ferrous://localhost/assets/app.js?v=1")
        .body(Vec::new())
        .unwrap();
    let resp_js = serve_ferrous_request(&vfs, &req_js);
    assert_eq!(resp_js.status(), 200);
    assert_eq!(resp_js.body().as_ref(), b"console.log(1);");

    let req_404 = Request::builder()
        .uri("ferrous://localhost/missing.txt")
        .body(Vec::new())
        .unwrap();
    let resp_404 = serve_ferrous_request(&vfs, &req_404);
    assert_eq!(resp_404.status(), 404);
}

#[test]
fn ipc_handler_and_emitter_round_trip() {
    let mut rt = WebRuntime::new().expect("WebRuntime::new");
    let emitted = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let emitted_clone = emitted.clone();

    rt.set_ipc_emitter(std::sync::Arc::new(move |event, payload| {
        emitted_clone
            .lock()
            .unwrap()
            .push((event.to_string(), payload.to_string()));
    }));

    rt.eval_script(
        r#"
        ferrous.handle("math:add", function (args) {
            return { sum: args.a + args.b };
        });
        ferrous.handle("fail:boom", function () {
            throw new Error("kaboom");
        });
        ferrous.emit("status", { online: true });
        "#,
        Path::new("main.js"),
    )
    .expect("eval main.js");

    let ok_json = rt
        .invoke_ipc_handler("math:add", r#"{"a":20,"b":22}"#)
        .expect("math:add");
    assert_eq!(ok_json, r#"{"sum":42}"#);

    let err_msg = rt
        .invoke_ipc_handler("fail:boom", "null")
        .expect_err("fail:boom should fail");
    assert!(err_msg.contains("kaboom"), "unexpected error: {err_msg}");

    let missing_err = rt
        .invoke_ipc_handler("no:such:method", "null")
        .expect_err("missing handler should fail");
    assert!(
        missing_err.contains("No ferrous IPC handler"),
        "unexpected error: {missing_err}"
    );

    let captured = emitted.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].0, "status");
    assert_eq!(captured[0].1, r#"{"online":true}"#);

    let resp_js = format_ipc_response_js(7, Ok(&ok_json));
    assert!(resp_js.contains("__recvResponse(7, true"));
    let evt_js = format_ipc_event_js("status", &captured[0].1);
    assert!(evt_js.contains("__recvEvent("));
}
