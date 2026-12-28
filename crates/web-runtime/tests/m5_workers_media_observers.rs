use std::path::Path;

use ferrous_web_runtime::{WebRuntime, virtual_fs::VirtualFs};

#[test]
fn web_worker_and_message_channel_exchange_messages() {
    let vfs = VirtualFs::new();
    vfs.insert(
        "/worker.js",
        br#"
        self.onmessage = (ev) => {
            postMessage({ doubled: ev.data.n * 2 });
        };
        "#.to_vec(),
    );

    let mut rt = WebRuntime::with_options(Some(vfs), None).unwrap();
    rt.eval_script(
        r#"
        var workerOut = null;
        var channelOut = null;

        const ch = new MessageChannel();
        ch.port2.onmessage = (ev) => { channelOut = ev.data.msg; };
        ch.port1.postMessage({ msg: "port-ok" });

        const w = new Worker("/worker.js");
        w.onmessage = (ev) => {
            workerOut = ev.data.doubled;
            w.terminate();
        };
        w.postMessage({ n: 21 });
        "#,
        Path::new("/main.js"),
    )
    .unwrap();

    let summary = rt
        .eval_script(
            "JSON.stringify({ workerOut, channelOut })",
            Path::new("/main.js"),
        )
        .unwrap()
        .as_string()
        .unwrap()
        .to_std_string_escaped();
    assert_eq!(summary, r#"{"workerOut":42,"channelOut":"port-ok"}"#);
}

#[test]
fn observers_blob_svg_image_and_canvas_2d_work() {
    let mut rt = WebRuntime::with_options(None, None).unwrap();
    rt.eval_script(
        r##"
        var mutCount = 0;
        var resizeCount = 0;
        var blobText = null;
        var clipText = null;

        const box = document.createElement("div");
        box.style.width = "100px";
        box.style.height = "100px";
        document.body.appendChild(box);

        const mo = new MutationObserver((records) => { mutCount += records.length; });
        mo.observe(box, { childList: true, attributes: true });

        const ro = new ResizeObserver((entries) => { resizeCount += entries.length; });
        ro.observe(box);

        box.setAttribute("data-x", "1");

        // SVG Blob -> URL.createObjectURL -> <img>
        const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><rect width="20" height="20" fill="#2563eb"/></svg>';
        const blob = new Blob([svg], { type: "image/svg+xml" });
        const url = URL.createObjectURL(blob);
        const img = document.createElement("img");
        img.setAttribute("width", "20");
        img.setAttribute("height", "20");
        img.src = url;
        box.appendChild(img);

        // <canvas> 2D fillRect
        const canvas = document.createElement("canvas");
        canvas.setAttribute("width", "20");
        canvas.setAttribute("height", "20");
        const ctx = canvas.getContext("2d");
        ctx.fillStyle = "#16a34a";
        ctx.fillRect(0, 0, 20, 20);
        box.appendChild(canvas);

        (async () => {
            blobText = await blob.text();
            await navigator.clipboard.writeText("copied-ok");
            clipText = await navigator.clipboard.readText();
        })();
        "##,
        Path::new("/m5.js"),
    )
    .unwrap();

    rt.dispatch_resize(800, 600).unwrap();
    let rgba = rt.render_rgba();
    assert_eq!(rgba.len(), 800 * 600 * 4);

    let summary = rt
        .eval_script(
            "JSON.stringify({ mutCount, resizeCount, hasSvg: blobText.includes('<svg'), clipText })",
            Path::new("/m5.js"),
        )
        .unwrap()
        .as_string()
        .unwrap()
        .to_std_string_escaped();

    assert!(summary.contains(r#""hasSvg":true"#), "{summary}");
    assert!(summary.contains(r#""clipText":"copied-ok""#), "{summary}");

    let mut_c: f64 = rt.eval_script("mutCount", Path::new("/m5.js")).unwrap().as_number().unwrap();
    let res_c: f64 = rt.eval_script("resizeCount", Path::new("/m5.js")).unwrap().as_number().unwrap();
    assert!(mut_c >= 1.0, "expected MutationObserver callbacks, got {mut_c}");
    assert!(res_c >= 2.0, "expected initial + resize callbacks, got {res_c}");
}
