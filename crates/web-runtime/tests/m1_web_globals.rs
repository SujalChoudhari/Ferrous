use std::path::Path;

use boa_engine::builtins::promise::PromiseState;
use ferrous_web_runtime::WebRuntime;

#[test]
fn microtasks_drain_before_next_timer_macrotask() {
    let mut rt = WebRuntime::new().expect("web runtime initializes");
    rt.eval_script(
        r#"
        const log = [];
        setTimeout(() => {
            log.push("t1");
            Promise.resolve().then(() => log.push("t1-promise"));
            queueMicrotask(() => log.push("t1-micro"));
        }, 0);
        setTimeout(() => {
            log.push("t2");
        }, 0);
        Promise.resolve().then(() => log.push("sync-promise"));
        queueMicrotask(() => log.push("sync-micro"));
        log.push("sync");
        "#,
        Path::new("/microtask-order.js"),
    )
    .expect("script runs");

    let order = rt
        .eval_script("log.join(',')", Path::new("/microtask-order.js"))
        .expect("reads log")
        .as_string()
        .unwrap()
        .to_std_string_escaped();

    assert_eq!(order, "sync,sync-promise,sync-micro,t1,t1-promise,t1-micro,t2");
}

#[test]
fn timers_support_ordering_cancellation_and_arguments() {
    let mut rt = WebRuntime::new().expect("web runtime initializes");
    rt.eval_script(
        r#"
        const events = [];
        const cancelled = setTimeout(() => events.push("bad"), 0);
        clearTimeout(cancelled);

        setTimeout((a, b) => events.push(`t:${a}+${b}`), 5, "x", 2);

        let ticks = 0;
        const iv = setInterval((tag) => {
            ticks++;
            events.push(`iv:${tag}:${ticks}`);
            if (ticks >= 3) {
                clearInterval(iv);
            }
        }, 2, "go");
        "#,
        Path::new("/timers.js"),
    )
    .expect("timers run");

    let result = rt
        .eval_script("events.join('|')", Path::new("/timers.js"))
        .expect("reads events")
        .as_string()
        .unwrap()
        .to_std_string_escaped();

    assert!(!result.contains("bad"));
    assert!(result.contains("t:x+2"));
    assert!(result.contains("iv:go:1"));
    assert!(result.contains("iv:go:2"));
    assert!(result.contains("iv:go:3"));
    assert!(!result.contains("iv:go:4"));
}

#[test]
fn performance_now_is_monotonic() {
    let mut rt = WebRuntime::new().expect("web runtime initializes");
    rt.eval_script(
        r#"
        const t0 = performance.now();
        let t1 = t0;
        setTimeout(() => { t1 = performance.now(); }, 5);
        "#,
        Path::new("/perf.js"),
    )
    .expect("perf script runs");

    let diff = rt
        .eval_script("t1 - t0", Path::new("/perf.js"))
        .expect("reads diff")
        .as_number()
        .unwrap();
    assert!(diff >= 0.0, "expected monotonic performance.now(), got {diff}");
}

#[test]
fn core_web_globals_work_together() {
    let mut rt = WebRuntime::new().expect("web runtime initializes");
    let ok = rt
        .eval_script(
            r#"
            // console
            console.log("ferrous-log");
            console.warn("ferrous-warn");

            // TextEncoder / TextDecoder
            const enc = new TextEncoder();
            const dec = new TextDecoder();
            const bytes = enc.encode("Ferrous 🦀");
            const decoded = dec.decode(bytes);
            if (decoded !== "Ferrous 🦀") throw new Error("TextEncoder/Decoder mismatch");

            // URL / URLSearchParams
            const u = new URL("https://example.com/chat?room=general&v=1");
            if (u.hostname !== "example.com" || u.pathname !== "/chat") {
                throw new Error("URL parse mismatch");
            }
            if (u.searchParams.get("room") !== "general") {
                throw new Error("URLSearchParams mismatch");
            }
            u.searchParams.set("v", "2");
            if (!u.toString().includes("v=2")) throw new Error("URLSearchParams set mismatch");

            // atob / btoa
            const b64 = btoa("hello ferrous");
            if (atob(b64) !== "hello ferrous") throw new Error("atob/btoa mismatch");

            // AbortController / AbortSignal
            const ac = new AbortController();
            let aborted = false;
            ac.signal.addEventListener("abort", () => { aborted = true; });
            ac.abort("done");
            if (!ac.signal.aborted || !aborted || ac.signal.reason !== "done") {
                throw new Error("AbortController mismatch");
            }

            // structuredClone
            const orig = { a: 1, nested: [2, 3], buf: new Uint8Array([9, 8]) };
            const copy = structuredClone(orig);
            copy.nested.push(4);
            if (orig.nested.length !== 2 || copy.nested.length !== 3 || copy.buf[0] !== 9) {
                throw new Error("structuredClone mismatch");
            }

            true;
            "#,
            Path::new("/globals.js"),
        )
        .expect("globals script passes");

    assert_eq!(ok.as_boolean(), Some(true));
}

#[test]
fn detects_unhandled_promise_rejections_but_allows_handled_ones() {
    let mut rt = WebRuntime::new().expect("web runtime initializes");
    let err = rt
        .eval_script(
            r#"Promise.reject(new Error("boom"));"#,
            Path::new("/unhandled.js"),
        )
        .expect_err("unhandled rejection must fail");
    assert!(err.to_string().contains("boom"));

    let mut rt2 = WebRuntime::new().expect("web runtime initializes");
    let state = rt2
        .eval_module(
            r#"
            const p = Promise.reject(new Error("handled"));
            p.catch(() => {});
            "#,
            Path::new("/handled.mjs"),
        )
        .expect("handled rejection succeeds");
    assert!(matches!(state, PromiseState::Fulfilled(_)));
}
