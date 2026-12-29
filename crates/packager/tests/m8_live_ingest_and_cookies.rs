use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::Command,
};

use ferrous_web_runtime::WebRuntime;

fn ferrous_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ferrous")
}

fn spawn_live_site_server() -> (u16, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let handle = std::thread::spawn(move || {
        for stream in listener.incoming().take(8) {
            let Ok(mut sock) = stream else {
                break;
            };
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = if req.starts_with("GET /assets/app.mjs") {
                    let js = r#"
                        await fetch("/api/login");
                        const res = await (await fetch("/api/me")).json();
                        document.getElementById("status").textContent = res.user + ":" + res.cookie;
                        console.log("LIVE_OK:" + document.getElementById("status").textContent);
                    "#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        js.len(),
                        js
                    )
                } else if req.starts_with("GET /api/login") {
                    let body = r#"{"ok":true}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nSet-Cookie: sid=ferr99; Path=/\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else if req.starts_with("GET /api/me") {
                    let has_cookie = req.contains("sid=ferr99");
                    let body = format!(r#"{{"user":"sujal","cookie":{has_cookie}}}"#);
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    let html = r#"<!doctype html><html><head><title>LiveSite</title></head><body><div id="status">loading</div><script type="module" src="/assets/app.mjs"></script></body></html>"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        html.len(),
                        html
                    )
                };
                let _ = sock.write_all(resp.as_bytes());
            });
        }
    });

    (port, handle)
}

#[test]
fn ferrous_build_ingests_live_url_with_cookie_jar_and_remote_fetch_fallback() {
    let (port, _srv) = spawn_live_site_server();
    let out_dir = tempfile::tempdir().unwrap();
    let bin_path = out_dir
        .path()
        .join(format!("live-app{}", std::env::consts::EXE_SUFFIX));
    let url = format!("http://127.0.0.1:{port}/");

    let build_out = Command::new(ferrous_bin())
        .args(["build", "--debug", &url, "-o", bin_path.to_str().unwrap()])
        .output()
        .expect("run ferrous build <url>");

    assert!(
        build_out.status.success(),
        "ferrous build <url> failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build_out.stdout),
        String::from_utf8_lossy(&build_out.stderr)
    );

    let run_out = Command::new(&bin_path)
        .arg("--headless")
        .current_dir(std::env::temp_dir())
        .output()
        .expect("run compiled live binary");

    assert!(
        run_out.status.success(),
        "compiled live binary failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    assert!(stdout.contains("LIVE_OK:sujal:true"), "stdout: {stdout}");
}

#[test]
fn large_multi_megabyte_minified_bundle_executes_cleanly() {
    // Generate ~4 MB of realistic minified-style JS chunks + dispatcher to stress-test memory & parse speed
    let mut big_js = String::with_capacity(4 * 1024 * 1024);
    big_js.push_str("var __acc = 0;\n");
    for i in 0..40_000 {
        big_js.push_str(&format!(
            "function __fn_{i}(x){{return (x+{i})&1023;}}__acc+=__fn_{i}({i});\n"
        ));
    }
    big_js.push_str("__acc;");

    let mut rt = WebRuntime::with_options(None, None).unwrap();
    let val = rt.eval_script(&big_js, Path::new("/bundle.min.js")).unwrap();
    assert!(val.as_number().is_some());
}

#[test]
fn ferrous_build_supports_stylesheets_data_scripts_and_screenshot() {
    let dist = tempfile::tempdir().unwrap();
    std::fs::write(
        dist.path().join("app.css"),
        "body { background-color: #ffffff; } #banner { width: 200px; height: 60px; background-color: #2563eb; }",
    )
    .unwrap();
    std::fs::write(
        dist.path().join("index.html"),
        r#"<!doctype html>
        <html>
          <head>
            <link rel="stylesheet" href="/app.css">
            <script type="application/json">{"ignored": true}</script>
            <script src="data:text/javascript;base64,Z2xvYmFsVGhpc19fZGF0YV9vaz0xOw=="></script>
            <script>console.log("BOOT_OK");</script>
          </head>
          <body><div id="banner">Ferrous</div></body>
        </html>"#,
    )
    .unwrap();

    let out_dir = tempfile::tempdir().unwrap();
    let bin_path = out_dir
        .path()
        .join(format!("shot-app{}", std::env::consts::EXE_SUFFIX));
    let png_path = out_dir.path().join("out.png");

    let build_out = Command::new(ferrous_bin())
        .args([
            "build",
            "--debug",
            dist.path().to_str().unwrap(),
            "-o",
            bin_path.to_str().unwrap(),
        ])
        .output()
        .expect("run ferrous build");
    assert!(
        build_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&build_out.stderr)
    );

    let run_out = Command::new(&bin_path)
        .args(["--screenshot", png_path.to_str().unwrap(), "--trace"])
        .output()
        .expect("run shot-app");
    assert!(
        run_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    assert!(png_path.is_file(), "expected screenshot PNG to be created");
    assert!(std::fs::metadata(&png_path).unwrap().len() > 100);
}
