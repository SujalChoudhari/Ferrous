use std::path::Path;

use ferrous_web_runtime::WebRuntime;
use futures_util::{SinkExt, StreamExt};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

fn spawn_test_http_server() -> (u16, std::thread::JoinHandle<()>) {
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
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    if req.starts_with("GET /slow") {
                        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    }
                    let resp = if req.starts_with("POST /echo") {
                        let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                        format!(
                            "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else {
                        let body = r#"{"hello":"ferrous"}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Ferrous: 1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
    });

    (port, handle)
}

fn spawn_test_ws_server() -> (u16, std::thread::JoinHandle<()>) {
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
                while let Some(Ok(msg)) = read.next().await {
                    if msg.is_close() {
                        let _ = write.send(msg).await;
                        break;
                    }
                    if msg.is_text() || msg.is_binary() {
                        let _ = write.send(msg).await;
                    }
                }
            }
        });
    });

    (port, handle)
}

#[test]
fn fetch_supports_get_post_headers_and_abort() {
    let (port, _srv) = spawn_test_http_server();
    let mut rt = WebRuntime::with_options(None, None).unwrap();

    let script = format!(
        r#"
        var result = null;
        var abortCaught = false;
        (async () => {{
            const r1 = await fetch("http://127.0.0.1:{port}/hello");
            const j1 = await r1.json();

            const r2 = await fetch("http://127.0.0.1:{port}/echo", {{
                method: "POST",
                headers: {{ "Content-Type": "application/json", "X-Test": "abc" }},
                body: JSON.stringify({{ msg: "ping" }})
            }});
            const j2 = await r2.json();

            const ac = new AbortController();
            setTimeout(() => ac.abort(), 20);
            try {{
                await fetch("http://127.0.0.1:{port}/slow", {{ signal: ac.signal }});
            }} catch (e) {{
                abortCaught = String(e).includes("AbortError");
            }}

            result = {{
                s1: r1.status,
                ok1: r1.ok,
                hdr: r1.headers.get("x-ferrous"),
                hello: j1.hello,
                s2: r2.status,
                msg: j2.msg,
            }};
        }})();
        "#
    );

    rt.eval_script(&script, Path::new("/fetch.js"))
        .unwrap_or_else(|e| panic!("fetch script failed: {e}"));
    let summary = rt
        .eval_script(
            "JSON.stringify({ result, abortCaught })",
            Path::new("/fetch.js"),
        )
        .unwrap()
        .as_string()
        .unwrap()
        .to_std_string_escaped();

    assert!(summary.contains(r#""hello":"ferrous""#), "{summary}");
    assert!(summary.contains(r#""s2":201"#), "{summary}");
    assert!(summary.contains(r#""msg":"ping""#), "{summary}");
    assert!(summary.contains(r#""hdr":"1""#), "{summary}");
    assert!(summary.contains(r#""abortCaught":true"#), "{summary}");
}

#[test]
fn websocket_exchanges_text_and_binary_frames() {
    let (port, _srv) = spawn_test_ws_server();
    let mut rt = WebRuntime::with_options(None, None).unwrap();

    let script = format!(
        r#"
        var wsLog = [];
        const ws = new WebSocket("ws://127.0.0.1:{port}");
        ws.onopen = () => {{
            wsLog.push("open");
            ws.send("hello-ws");
            ws.send(new Uint8Array([10, 20, 30]));
        }};
        ws.onmessage = (ev) => {{
            if (typeof ev.data === "string") {{
                wsLog.push("txt:" + ev.data);
            }} else {{
                const arr = new Uint8Array(ev.data);
                wsLog.push("bin:" + Array.from(arr).join(","));
                ws.close(1000, "done");
            }}
        }};
        ws.onclose = (ev) => {{
            wsLog.push("close:" + ev.code);
        }};
        "#
    );

    rt.eval_script(&script, Path::new("/ws.js")).unwrap();
    let out = rt
        .eval_script("wsLog.join('|')", Path::new("/ws.js"))
        .unwrap()
        .as_string()
        .unwrap()
        .to_std_string_escaped();

    assert_eq!(out, "open|txt:hello-ws|bin:10,20,30|close:1000");
}

#[test]
fn web_crypto_round_trips_all_primitives() {
    let mut rt = WebRuntime::with_options(None, None).unwrap();
    let script = r#"
        var cryptoOk = false;
        (async () => {
            // getRandomValues + randomUUID
            const randBuf = new Uint8Array(16);
            crypto.getRandomValues(randBuf);
            if (randBuf.every(b => b === 0)) throw new Error("RNG zero");
            const uuid = crypto.randomUUID();
            if (!/^[0-9a-f-]{36}$/.test(uuid)) throw new Error("bad uuid: " + uuid);

            // SHA-256 digest
            const hash = await crypto.subtle.digest("SHA-256", new TextEncoder().encode("abc"));
            const hex = Array.from(new Uint8Array(hash)).map(b => b.toString(16).padStart(2, "0")).join("");
            if (hex !== "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad") {
                throw new Error("SHA-256 mismatch: " + hex);
            }

            // AES-GCM generateKey + exportKey + importKey + encrypt + decrypt
            const aesKey = await crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, true, ["encrypt", "decrypt"]);
            const rawAes = await crypto.subtle.exportKey("raw", aesKey);
            const importedAes = await crypto.subtle.importKey("raw", rawAes, "AES-GCM", false, ["encrypt", "decrypt"]);
            const iv = new Uint8Array(12);
            crypto.getRandomValues(iv);
            const ct = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, importedAes, new TextEncoder().encode("secret payload"));
            const pt = await crypto.subtle.decrypt({ name: "AES-GCM", iv }, aesKey, ct);
            if (new TextDecoder().decode(pt) !== "secret payload") throw new Error("AES-GCM mismatch");

            // HMAC sign + verify
            const hmacKey = await crypto.subtle.generateKey({ name: "HMAC", hash: "SHA-256" }, false, ["sign", "verify"]);
            const sig = await crypto.subtle.sign("HMAC", hmacKey, new TextEncoder().encode("msg"));
            const valid = await crypto.subtle.verify("HMAC", hmacKey, sig, new TextEncoder().encode("msg"));
            if (!valid) throw new Error("HMAC verify failed");

            // ECDH + HKDF -> AES-GCM
            const alice = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]);
            const bob = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]);
            const s1 = await crypto.subtle.deriveBits({ name: "ECDH", public: bob.publicKey }, alice.privateKey, 256);
            const s2 = await crypto.subtle.deriveBits({ name: "ECDH", public: alice.publicKey }, bob.privateKey, 256);
            const b1 = Array.from(new Uint8Array(s1)).join(",");
            const b2 = Array.from(new Uint8Array(s2)).join(",");
            if (b1 !== b2) throw new Error("ECDH shared secret mismatch");

            const hkdfBase = await crypto.subtle.importKey("raw", s1, "HKDF", false, ["deriveKey"]);
            const derivedAes = await crypto.subtle.deriveKey(
                { name: "HKDF", hash: "SHA-256", salt: new Uint8Array([1,2,3]), info: new TextEncoder().encode("chat") },
                hkdfBase,
                { name: "AES-GCM", length: 256 },
                false,
                ["encrypt", "decrypt"]
            );
            const ct2 = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, derivedAes, new TextEncoder().encode("e2ee"));
            const pt2 = await crypto.subtle.decrypt({ name: "AES-GCM", iv }, derivedAes, ct2);
            if (new TextDecoder().decode(pt2) !== "e2ee") throw new Error("HKDF derived AES mismatch");

            cryptoOk = true;
        })();
    "#;

    rt.eval_script(script, Path::new("/crypto.js")).unwrap();
    let ok = rt
        .eval_script("cryptoOk", Path::new("/crypto.js"))
        .unwrap()
        .as_boolean();
    assert_eq!(ok, Some(true));
}

#[test]
fn local_storage_and_indexed_db_persist_across_runtimes() {
    let dir = tempfile::tempdir().unwrap();

    // Runtime 1: write to localStorage & indexedDB
    {
        let mut rt = WebRuntime::with_options(None, Some(dir.path())).unwrap();
        rt.eval_script(
            r#"
            localStorage.setItem("token", "abc123");
            sessionStorage.setItem("ephemeral", "temp");

            var saved = false;
            const req = indexedDB.open("ferrous-chat", 1);
            req.onupgradeneeded = (ev) => {
                const db = ev.target.result;
                db.createObjectStore("messages", { keyPath: "id" });
            };
            req.onsuccess = (ev) => {
                const db = ev.target.result;
                const tx = db.transaction(["messages"], "readwrite");
                const store = tx.objectStore("messages");
                store.put({ id: "m1", text: "persisted hello" });
                tx.oncomplete = () => { saved = true; };
            };
            "#,
            Path::new("/s1.js"),
        )
        .unwrap();
        assert_eq!(
            rt.eval_script("saved", Path::new("/s1.js")).unwrap().as_boolean(),
            Some(true)
        );
    }

    // Runtime 2: read from fresh WebRuntime pointing at same storage_dir
    {
        let mut rt = WebRuntime::with_options(None, Some(dir.path())).unwrap();
        rt.eval_script(
            r#"
            var loaded = null;
            var lsToken = localStorage.getItem("token");
            var ssVal = sessionStorage.getItem("ephemeral");

            const req = indexedDB.open("ferrous-chat", 1);
            req.onsuccess = (ev) => {
                const db = ev.target.result;
                const tx = db.transaction(["messages"], "readonly");
                const getReq = tx.objectStore("messages").get("m1");
                getReq.onsuccess = () => { loaded = getReq.result.text; };
            };
            "#,
            Path::new("/s2.js"),
        )
        .unwrap();

        let summary = rt
            .eval_script(
                "JSON.stringify({ lsToken, ssVal, loaded })",
                Path::new("/s2.js"),
            )
            .unwrap()
            .as_string()
            .unwrap()
            .to_std_string_escaped();

        assert_eq!(
            summary,
            r#"{"lsToken":"abc123","ssVal":null,"loaded":"persisted hello"}"#
        );
    }
}

#[test]
fn end_to_end_encrypted_ws_client_with_fetch_and_storage() {
    let (http_port, _hs) = spawn_test_http_server();
    let (ws_port, _ws) = spawn_test_ws_server();
    let dir = tempfile::tempdir().unwrap();
    let mut rt = WebRuntime::with_options(None, Some(dir.path())).unwrap();

    let script = format!(
        r#"
        var e2eResult = null;
        (async () => {{
            const cfg = await (await fetch("http://127.0.0.1:{http_port}/cfg")).json();
            const key = await crypto.subtle.generateKey({{ name: "AES-GCM", length: 256 }}, false, ["encrypt", "decrypt"]);
            const iv = new Uint8Array(12);
            crypto.getRandomValues(iv);

            const ws = new WebSocket("ws://127.0.0.1:{ws_port}");
            await new Promise((resolve, reject) => {{
                ws.onopen = async () => {{
                    const ct = await crypto.subtle.encrypt(
                        {{ name: "AES-GCM", iv }},
                        key,
                        new TextEncoder().encode("hi-" + cfg.hello)
                    );
                    ws.send(ct);
                }};
                ws.onmessage = async (ev) => {{
                    const pt = await crypto.subtle.decrypt({{ name: "AES-GCM", iv }}, key, ev.data);
                    const text = new TextDecoder().decode(pt);
                    localStorage.setItem("lastMsg", text);
                    ws.close(1000, "ok");
                    resolve();
                }};
                ws.onerror = reject;
            }});
            e2eResult = localStorage.getItem("lastMsg");
        }})();
        "#
    );

    rt.eval_script(&script, Path::new("/e2e.js"))
        .unwrap_or_else(|e| panic!("e2e script failed: {e}"));
    let res = rt
        .eval_script("e2eResult", Path::new("/e2e.js"))
        .unwrap()
        .as_string()
        .unwrap()
        .to_std_string_escaped();
    assert_eq!(res, "hi-ferrous");
}
