use std::path::Path;

use ferrous_web_runtime::WebRuntime;

#[test]
fn dom_manipulation_events_bubbling_and_hit_test_click_work() {
    let mut rt = WebRuntime::with_options(None, None).unwrap();
    rt.load_html(
        r#"<html><body>
            <div id="app" style="display: flex; flex-direction: column; width: 300px; padding: 10px;">
                <button id="btn" style="width: 120px; height: 40px; background-color: #ef4444;">Count: 0</button>
            </div>
        </body></html>"#,
    );

    rt.eval_script(
        r##"
        var clicks = 0;
        var bubbled = false;
        const app = document.getElementById("app");
        const btn = document.getElementById("btn");
        app.addEventListener("click", () => { bubbled = true; });
        btn.addEventListener("click", () => {
            clicks++;
            btn.textContent = "Count: " + clicks;
            btn.style.backgroundColor = "#16a34a";
        });
        "##,
        Path::new("/spa.js"),
    )
    .unwrap();

    // Render initial red button
    let rgba_before = rt.render_rgba();
    let idx = (25 * 1024 + 30) * 4;
    assert_eq!(rgba_before[idx], 239); // #ef4444 red

    // Dispatch click at (30, 25) via layout hit-test -> updates DOM & style to green
    rt.dispatch_click_at(30.0, 25.0).unwrap();

    let summary = rt
        .eval_script(
            "JSON.stringify({ clicks, bubbled, text: document.getElementById('btn').textContent })",
            Path::new("/spa.js"),
        )
        .unwrap()
        .as_string()
        .unwrap()
        .to_std_string_escaped();
    assert_eq!(summary, r#"{"clicks":1,"bubbled":true,"text":"Count: 1"}"#);

    let rgba_after = rt.render_rgba();
    assert_eq!(rgba_after[idx], 22); // #16a34a green
}

#[test]
fn class_list_inner_html_and_stop_propagation_work() {
    let mut rt = WebRuntime::with_options(None, None).unwrap();
    rt.eval_script(
        r##"
        const box = document.createElement("div");
        box.id = "list";
        box.innerHTML = '<span class="item active">A</span><span class="item">B</span>';
        document.body.appendChild(box);

        const items = document.querySelectorAll(".item");
        if (items.length !== 2) throw new Error("expected 2 items");
        items[0].classList.toggle("active");
        if (items[0].classList.contains("active")) throw new Error("toggle failed");

        let parentFired = false;
        box.addEventListener("custom-ev", () => { parentFired = true; });
        items[1].addEventListener("custom-ev", (e) => { e.stopPropagation(); });
        items[1].dispatchEvent(new CustomEvent("custom-ev", { bubbles: true, detail: 42 }));
        if (parentFired) throw new Error("stopPropagation failed");
        "##,
        Path::new("/dom.js"),
    )
    .unwrap();
}
