use std::path::Path;

use ferrous_web_runtime::{WebRuntime, virtual_fs::VirtualFs};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;

fn spawn_gateway_server() -> (u16, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();

    let handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = TcpListener::from_std(listener).unwrap();
            if let Ok((sock, _)) = listener.accept().await
                && let Ok(ws) = tokio_tungstenite::accept_async(sock).await
            {
                let (mut write, mut read) = ws.split();
                // Send Discord-style HELLO / READY gateway event
                let _ = write
                    .send(tokio_tungstenite::tungstenite::Message::Text(
                        r#"{"op":0,"t":"READY","d":{"user":"sujal","session":"s1"}}"#.into(),
                    ))
                    .await;
                while let Some(Ok(msg)) = read.next().await {
                    if msg.is_close() {
                        let _ = write.send(msg).await;
                        break;
                    }
                    if msg.is_text() {
                        let _ = write.send(msg).await;
                    }
                }
            }
        });
    });
    (port, handle)
}

#[test]
fn service_worker_cache_cookies_and_idb_cursors_indexes_work() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = WebRuntime::with_options(None, Some(dir.path())).unwrap();

    rt.eval_script(
        r#"
        var m6Ok = false;
        (async () => {
            // document.cookie
            document.cookie = "session=xyz; Path=/";
            document.cookie = "theme=dark";
            if (!document.cookie.includes("session=xyz") || !document.cookie.includes("theme=dark")) {
                throw new Error("cookie mismatch: " + document.cookie);
            }

            // ServiceWorker & CacheStorage
            const reg = await navigator.serviceWorker.register("/sw.js", { scope: "/" });
            if (reg.active.state !== "activated") throw new Error("SW not activated");
            const cache = await caches.open("app-v1");
            await cache.put("/api/me", { ok: true, status: 200, text: async () => '{"id":1}' });
            const cached = await caches.match("/api/me");
            const me = await cached.json();
            if (me.id !== 1) throw new Error("CacheStorage mismatch");

            // IndexedDB indexes + IDBKeyRange + openCursor
            await new Promise((resolve) => {
                const req = indexedDB.open("wa-store", 1);
                req.onupgradeneeded = (ev) => {
                    const store = ev.target.result.createObjectStore("msgs", { keyPath: "id" });
                    store.createIndex("by_room", "room");
                };
                req.onsuccess = (ev) => {
                    const db = ev.target.result;
                    const tx = db.transaction(["msgs"], "readwrite");
                    const s = tx.objectStore("msgs");
                    s.put({ id: 1, room: "general", text: "first" });
                    s.put({ id: 2, room: "general", text: "second" });
                    s.put({ id: 3, room: "random", text: "third" });
                    tx.oncomplete = () => {
                        const tx2 = db.transaction(["msgs"], "readonly");
                        const idxReq = tx2.objectStore("msgs").index("by_room").getAll("general");
                        idxReq.onsuccess = () => {
                            if (idxReq.result.length !== 2) throw new Error("index getAll mismatch");
                            const range = IDBKeyRange.bound(2, 3);
                            const cursorTexts = [];
                            const curReq = tx2.objectStore("msgs").openCursor(range);
                            curReq.onsuccess = () => {
                                const c = curReq.result;
                                if (c) {
                                    cursorTexts.push(c.value.text);
                                    c.continue();
                                } else {
                                    if (cursorTexts.join(",") !== "second,third") {
                                        throw new Error("cursor mismatch: " + cursorTexts.join(","));
                                    }
                                    m6Ok = true;
                                    resolve();
                                }
                            };
                        };
                    };
                };
            });
        })();
        "#,
        Path::new("/m6.js"),
    )
    .unwrap();

    assert_eq!(
        rt.eval_script("m6Ok", Path::new("/m6.js")).unwrap().as_boolean(),
        Some(true)
    );
}

#[test]
fn chat_app_bringup_hydrates_dom_from_ws_gateway_and_persists_across_restart() {
    let (ws_port, _srv) = spawn_gateway_server();
    let dir = tempfile::tempdir().unwrap();

    // Boot 1: hydrate UI from WebSocket gateway + persist session in IndexedDB
    {
        let vfs = VirtualFs::new();
        vfs.insert(
            "/chunk.mjs",
            b"export function formatMsg(u, txt) { return `${u}: ${txt}`; }".to_vec(),
        );
        let mut rt = WebRuntime::with_options(Some(vfs), Some(dir.path())).unwrap();
        rt.load_html(r#"<html><body><div id="feed"></div></body></html>"#);

        let app_js = format!(
            r#"
            import {{ formatMsg }} from "./chunk.mjs";
            const feed = document.getElementById("feed");
            const ws = new WebSocket("ws://127.0.0.1:{ws_port}");
            await new Promise((resolve) => {{
                ws.onmessage = (ev) => {{
                    const pkt = JSON.parse(ev.data);
                    if (pkt.t === "READY") {{
                        ws.send(JSON.stringify({{ op: 1, msg: "hello-discord" }}));
                    }} else if (pkt.op === 1) {{
                        const line = document.createElement("div");
                        line.textContent = formatMsg("sujal", pkt.msg);
                        feed.appendChild(line);

                        const req = indexedDB.open("discord-cache", 1);
                        req.onupgradeneeded = (e) => e.target.result.createObjectStore("sessions");
                        req.onsuccess = (e) => {{
                            const tx = e.target.result.transaction(["sessions"], "readwrite");
                            tx.objectStore("sessions").put({{ user: "sujal", last: line.textContent }}, "active");
                            tx.oncomplete = () => {{
                                ws.close(1000, "done");
                                resolve();
                            }};
                        }};
                    }}
                }};
            }});
            "#
        );

        rt.eval_module(&app_js, Path::new("/app.mjs")).unwrap();
        let rendered = rt
            .eval_script("document.getElementById('feed').textContent", Path::new("/app.mjs"))
            .unwrap()
            .as_string()
            .unwrap()
            .to_std_string_escaped();
        assert_eq!(rendered, "sujal: hello-discord");
    }

    // Boot 2: cold restart restores session from IndexedDB without hitting network
    {
        let mut rt = WebRuntime::with_options(None, Some(dir.path())).unwrap();
        rt.load_html(r#"<html><body><div id="feed"></div></body></html>"#);
        rt.eval_script(
            r#"
            var restored = null;
            const req = indexedDB.open("discord-cache", 1);
            req.onsuccess = (e) => {
                const tx = e.target.result.transaction(["sessions"], "readonly");
                const g = tx.objectStore("sessions").get("active");
                g.onsuccess = () => {
                    restored = g.result.last;
                    document.getElementById("feed").textContent = restored;
                };
            };
            "#,
            Path::new("/restore.js"),
        )
        .unwrap();

        let text = rt
            .eval_script("document.getElementById('feed').textContent", Path::new("/restore.js"))
            .unwrap()
            .as_string()
            .unwrap()
            .to_std_string_escaped();
        assert_eq!(text, "sujal: hello-discord");
    }
}
