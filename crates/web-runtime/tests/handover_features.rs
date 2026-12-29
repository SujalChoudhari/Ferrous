use std::path::Path;

use ferrous_web_runtime::{WebRuntime, virtual_fs::VirtualFs};

#[test]
fn dynamic_script_execution_and_json_skip_work() {
    let vfs = VirtualFs::new();
    vfs.insert(
        "/lazy.js",
        b"globalThis.__lazyLoaded = 99;".to_vec(),
    );

    let mut rt = WebRuntime::with_options(Some(vfs), None).unwrap();
    rt.eval_script(
        r#"
        var loadFired = false;
        const jsonTag = document.createElement("script");
        jsonTag.setAttribute("type", "application/json");
        jsonTag.textContent = '{"not": "js"}';
        document.head.appendChild(jsonTag);

        const s = document.createElement("script");
        s.src = "/lazy.js";
        s.addEventListener("load", () => { loadFired = true; });
        document.head.appendChild(s);

        const inline = document.createElement("script");
        inline.textContent = "globalThis.__inlineLoaded = 1;";
        document.body.appendChild(inline);
        "#,
        Path::new("/dyn.js"),
    )
    .unwrap();

    let summary = rt
        .eval_script(
            "JSON.stringify({ lazy: globalThis.__lazyLoaded, inline: globalThis.__inlineLoaded, loadFired })",
            Path::new("/dyn.js"),
        )
        .unwrap()
        .as_string()
        .unwrap()
        .to_std_string_escaped();

    assert_eq!(summary, r#"{"lazy":99,"inline":1,"loadFired":true}"#);
}

#[test]
fn dom_dirty_flag_inline_svg_and_css_vars_work() {
    let mut rt = WebRuntime::with_options(None, None).unwrap();
    rt.load_html(
        r##"<html>
        <head>
            <style>
                /* comment */
                :root { --card-bg: #2563eb; }
                .card { background-color: var(--card-bg); width: 120px; height: 60px; }
            </style>
        </head>
        <body>
            <div id="c" class="card">
                <svg width="20" height="20" xmlns="http://www.w3.org/2000/svg">
                    <rect width="20" height="20" fill="#16a34a" />
                </svg>
                <span>Hello wrapped text inside card</span>
            </div>
        </body></html>"##,
    );

    assert!(rt.is_dirty());
    let rgba = rt.render_rgba();
    assert!(!rt.is_dirty());
    assert_eq!(rgba.len(), 1024 * 768 * 4);

    // Mutating DOM marks dirty again
    rt.eval_script(
        "document.getElementById('c').setAttribute('data-ok', '1');",
        Path::new("/dirty.js"),
    )
    .unwrap();
    assert!(rt.is_dirty());
}

#[test]
fn x25519_and_handover_dom_bom_apis_work() {
    let mut rt = WebRuntime::with_options(None, None).unwrap();
    rt.eval_script(
        r#"
        var handoverOk = false;

        // DOM / BOM additions
        const frag = document.createDocumentFragment();
        const outer = document.createElement("div");
        outer.className = "wrapper";
        const inner = document.createElement("span");
        inner.dataset.userId = "u42";
        inner.textContent = "hi";
        outer.appendChild(inner);
        frag.appendChild(outer);
        document.body.appendChild(frag);

        if (inner.dataset.userId !== "u42") throw new Error("dataset failed");
        if (inner.closest(".wrapper") !== outer) throw new Error("closest failed");
        if (!outer.contains(inner)) throw new Error("contains failed");

        const cloned = outer.cloneNode(true);
        if (cloned.textContent !== "hi") throw new Error("cloneNode failed");

        const ev = document.createEvent("Event");
        ev.initEvent("custom", true, true);
        if (ev.type !== "custom" || !ev.bubbles) throw new Error("createEvent failed");

        if (typeof matchMedia("(prefers-color-scheme: dark)").matches !== "boolean") {
            throw new Error("matchMedia failed");
        }
        if (navigator.hardwareConcurrency < 1 || !navigator.connection) {
            throw new Error("navigator props failed");
        }

        performance.mark("m1");
        performance.measure("meas", "m1");
        if (performance.getEntriesByName("meas").length !== 1) {
            throw new Error("performance.measure failed");
        }

        // X25519 key agreement
        (async () => {
            const a = await crypto.subtle.generateKey({ name: "X25519" }, true, ["deriveBits"]);
            const b = await crypto.subtle.generateKey({ name: "X25519" }, true, ["deriveBits"]);
            const s1 = await crypto.subtle.deriveBits({ name: "X25519", public: b.publicKey }, a.privateKey, 256);
            const s2 = await crypto.subtle.deriveBits({ name: "X25519", public: a.publicKey }, b.privateKey, 256);
            if (Array.from(new Uint8Array(s1)).join(",") !== Array.from(new Uint8Array(s2)).join(",")) {
                throw new Error("X25519 shared secret mismatch");
            }
            handoverOk = true;
        })();
        "#,
        Path::new("/handover.js"),
    )
    .unwrap();

    assert_eq!(
        rt.eval_script("handoverOk", Path::new("/handover.js"))
            .unwrap()
            .as_boolean(),
        Some(true)
    );
}
