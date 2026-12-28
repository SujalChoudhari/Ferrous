use std::process::Command;

fn ferrous_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ferrous")
}

#[test]
fn cli_runs_async_timers_and_web_globals_to_completion() {
    let script = r#"
        const u = new URL("https://ferrous.dev/?mode=m1");
        const bytes = new TextEncoder().encode(u.searchParams.get("mode"));
        const decoded = new TextDecoder().decode(bytes);
        setTimeout(() => {
            Promise.resolve().then(() => {
                console.log("ok:" + decoded);
            });
        }, 5);
    "#;

    let out = Command::new(ferrous_bin())
        .args(["run", "-e", script])
        .output()
        .expect("spawn ferrous");

    assert!(
        out.status.success(),
        "expected success, stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("ok:m1"), "unexpected stdout: {stdout}");
}

#[test]
fn cli_exits_nonzero_on_uncaught_exception() {
    let out = Command::new(ferrous_bin())
        .args(["run", "-e", r#"throw new Error("uncaught-boom");"#])
        .output()
        .expect("spawn ferrous");

    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("uncaught-boom"), "stderr: {stderr}");
}

#[test]
fn cli_exits_nonzero_on_unhandled_promise_rejection() {
    let out = Command::new(ferrous_bin())
        .args(["run", "-e", r#"Promise.reject(new Error("unhandled-boom"));"#])
        .output()
        .expect("spawn ferrous");

    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("unhandled-boom"), "stderr: {stderr}");
}

#[test]
fn cli_runs_module_flag() {
    let out = Command::new(ferrous_bin())
        .args(["run", "--module", "-e", r#"await Promise.resolve(); console.log("mjs-ok");"#])
        .output()
        .expect("spawn ferrous");

    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("mjs-ok"));
}

#[test]
fn cli_persists_local_storage_and_indexed_db_across_processes() {
    let dir = tempfile::tempdir().unwrap();

    let write_out = Command::new(ferrous_bin())
        .env("FERROUS_STORAGE_DIR", dir.path())
        .args([
            "run",
            "-e",
            r#"
            localStorage.setItem("user", "sujal");
            const req = indexedDB.open("appdb", 1);
            req.onupgradeneeded = (e) => e.target.result.createObjectStore("kv");
            req.onsuccess = (e) => {
                const tx = e.target.result.transaction(["kv"], "readwrite");
                tx.objectStore("kv").put({ ok: true }, "k1");
            };
            "#,
        ])
        .output()
        .expect("run write process");
    assert!(
        write_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&write_out.stderr)
    );

    let read_out = Command::new(ferrous_bin())
        .env("FERROUS_STORAGE_DIR", dir.path())
        .args([
            "run",
            "-e",
            r#"
            const u = localStorage.getItem("user");
            const req = indexedDB.open("appdb", 1);
            req.onsuccess = (e) => {
                const tx = e.target.result.transaction(["kv"], "readonly");
                const g = tx.objectStore("kv").get("k1");
                g.onsuccess = () => console.log(u + ":" + g.result.ok);
            };
            "#,
        ])
        .output()
        .expect("run read process");
    assert!(
        read_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&read_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&read_out.stdout).contains("sujal:true"),
        "stdout: {}",
        String::from_utf8_lossy(&read_out.stdout)
    );
}
