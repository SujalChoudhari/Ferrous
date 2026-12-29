use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn packager_builds_webview_and_electron_binaries() {
    let temp = tempfile::Builder::new()
        .prefix("ferrous-packager-m9-m11-")
        .tempdir()
        .unwrap();

    // 1. Minimal WebView app with main-process IPC + preload
    let web_dir = temp.path().join("web-app");
    fs::create_dir_all(&web_dir).unwrap();
    fs::write(
        web_dir.join("index.html"),
        "<!doctype html><html><body><h1>WebView App</h1></body></html>",
    )
    .unwrap();
    let main_js = temp.path().join("main.js");
    fs::write(
        &main_js,
        r#"ferrous.handle("ping", function () { return { pong: true }; });"#,
    )
    .unwrap();
    let preload_js = temp.path().join("preload.js");
    fs::write(&preload_js, "window.__PRELOADED = true;").unwrap();

    let web_bin = temp
        .path()
        .join(format!("webview-app{}", std::env::consts::EXE_SUFFIX));

    let ferrous_bin = env!("CARGO_BIN_EXE_ferrous");
    let status = Command::new(ferrous_bin)
        .args(["build", "--debug", "--webview", "--devtools", "--main"])
        .arg(&main_js)
        .arg("--preload")
        .arg(&preload_js)
        .arg(&web_dir)
        .arg("-o")
        .arg(&web_bin)
        .status()
        .expect("invoke ferrous build --webview");
    assert!(status.success(), "ferrous build --webview failed: {status}");
    assert!(web_bin.is_file(), "expected webview binary at {}", web_bin.display());

    // 2. Minimal Electron app
    let elec_dir = temp.path().join("electron-app");
    fs::create_dir_all(&elec_dir).unwrap();
    fs::write(
        elec_dir.join("package.json"),
        r#"{"name":"sample-electron","productName":"Sample Electron","main":"main.js"}"#,
    )
    .unwrap();
    fs::write(
        elec_dir.join("main.js"),
        r#"
        const { app, BrowserWindow, ipcMain } = require("electron");
        app.whenReady().then(() => {
            const win = new BrowserWindow({ title: "Sample Electron" });
            win.loadFile("index.html");
        });
        ipcMain.handle("version", () => "1.0.0");
        "#,
    )
    .unwrap();
    fs::write(
        elec_dir.join("index.html"),
        "<!doctype html><html><body><h1>Electron App</h1></body></html>",
    )
    .unwrap();

    let elec_bin = temp
        .path()
        .join(format!("electron-app-bin{}", std::env::consts::EXE_SUFFIX));
    let status2 = Command::new(ferrous_bin)
        .args(["build", "--debug", "--electron"])
        .arg(&elec_dir)
        .arg("-o")
        .arg(&elec_bin)
        .status()
        .expect("invoke ferrous build --electron");
    assert!(status2.success(), "ferrous build --electron failed: {status2}");
    assert!(
        elec_bin.is_file(),
        "expected electron binary at {}",
        elec_bin.display()
    );
    let _ = Path::new(&elec_bin);
}
