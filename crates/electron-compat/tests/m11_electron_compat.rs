use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use ferrous_electron_compat::{
    ELECTRON_PRELOAD_JS, finish_electron_main_init, install_electron_main,
    parse_electron_package_json,
};
use ferrous_web_runtime::WebRuntime;

#[test]
fn parses_electron_package_json_and_runs_main_shims() {
    let dir = tempfile::Builder::new()
        .prefix("ferrous-electron-test-")
        .tempdir()
        .unwrap();

    fs::write(
        dir.path().join("package.json"),
        r#"{
  "name": "my-electron-app",
  "productName": "My Electron App",
  "main": "src/main.js"
}"#,
    )
    .unwrap();

    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src/helper.js"),
        r#"module.exports = { greet: function(name) { return "hi " + name; } };"#,
    )
    .unwrap();

    let cfg = parse_electron_package_json(dir.path()).expect("parse package.json");
    assert_eq!(cfg.name, "my-electron-app");
    assert_eq!(cfg.product_name, "My Electron App");
    assert_eq!(cfg.main, dir.path().join("src/main.js"));

    let mut rt = WebRuntime::new().expect("WebRuntime::new");
    install_electron_main(
        &mut rt,
        None,
        Some(dir.path()),
        &cfg.product_name,
        "ferrous://localhost/index.html",
    )
    .expect("install_electron_main");

    let emitted = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let emitted_clone = emitted.clone();
    rt.set_ipc_emitter(Arc::new(move |ev, payload| {
        emitted_clone
            .lock()
            .unwrap()
            .push((ev.to_string(), payload.to_string()));
    }));

    let data_file = dir.path().join("hello.txt");
    let helper_path = dir.path().join("src/helper.js");
    let script = format!(
        r#"
        const {{ app, BrowserWindow, ipcMain }} = require("electron");
        const fs = require("fs");
        const path = require("path");
        const helper = require({:?});

        let readyFired = false;
        let win = null;

        app.whenReady().then(function () {{
            readyFired = true;
            win = new BrowserWindow({{ width: 800, height: 600, title: "TestWin" }});
            win.loadFile("index.html");
            win.webContents.send("ping", {{ ok: true }});
        }});

        ipcMain.handle("echo", function (_event, payload) {{
            fs.writeFileSync({:?}, helper.greet(payload.who));
            return {{
                greeting: fs.readFileSync({:?}, "utf8"),
                joined: path.join("/a", "b", "../c.txt"),
                b64: Buffer.from("abc").toString("base64"),
                title: win ? win.getTitle() : "",
                ready: readyFired,
            }};
        }});
        "#,
        helper_path.to_string_lossy(),
        data_file.to_string_lossy(),
        data_file.to_string_lossy(),
    );

    rt.eval_script(&script, Path::new("main.js"))
        .expect("eval electron main");
    finish_electron_main_init(&mut rt).expect("drain event loop");

    let res_json = rt
        .invoke_ipc_handler("__electron_ipc:echo", r#"{"who":"Ferrous"}"#)
        .expect("ipcMain.handle echo");
    let val: serde_json::Value = serde_json::from_str(&res_json).unwrap();
    assert_eq!(val["greeting"], "hi Ferrous");
    assert_eq!(val["joined"], "/a/c.txt");
    assert_eq!(val["b64"], "YWJj");
    assert_eq!(val["title"], "TestWin");
    assert_eq!(val["ready"], true);

    let captured = emitted.lock().unwrap();
    assert!(
        captured
            .iter()
            .any(|(ev, p)| ev == "__electron_ipc:ping" && p == r#"{"ok":true}"#),
        "expected win.webContents.send('ping') emission, got: {captured:?}"
    );

    assert!(ELECTRON_PRELOAD_JS.contains("exposeInMainWorld"));
    assert!(ELECTRON_PRELOAD_JS.contains("ipcRenderer"));
}
