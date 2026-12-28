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
