use std::path::Path;

use ferrous_web_runtime::{WebRuntime, virtual_fs::VirtualFs};

// Valid WASM module importing `env.mul_host(i32, i32) -> i32` and exporting `run(i32, i32) -> i32`
// which calls `mul_host(a, b) + 1`.
const WASM_WITH_IMPORT: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    // Type section (1): 1 type: (i32, i32) -> i32
    0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f,
    // Import section (2): env.mul_host : func 0
    0x02, 0x10, 0x01, 0x03, b'e', b'n', b'v', 0x08, b'm', b'u', b'l', b'_', b'h', b'o', b's', b't', 0x00, 0x00,
    // Function section (3): 1 func (index 1) of type 0
    0x03, 0x02, 0x01, 0x00,
    // Export section (7): "run" -> func 1
    0x07, 0x07, 0x01, 0x03, b'r', b'u', b'n', 0x00, 0x01,
    // Code section (10): body calling func 0 then adding 1
    0x0a, 0x0d, 0x01, 0x0b, 0x00, 0x20, 0x00, 0x20, 0x01, 0x10, 0x00, 0x41, 0x01, 0x6a, 0x0b,
];

#[test]
fn wasm_calls_imported_js_callbacks() {
    let vfs = VirtualFs::new();
    vfs.insert("/cb.wasm", WASM_WITH_IMPORT.to_vec());
    let mut rt = WebRuntime::with_options(Some(vfs), None).unwrap();

    rt.eval_script(
        r#"
        var wasmCbOut = null;
        (async () => {
            const { instance } = await WebAssembly.instantiateStreaming(fetch("/cb.wasm"), {
                env: {
                    mul_host(a, b) {
                        return a * b;
                    }
                }
            });
            wasmCbOut = instance.exports.run(6, 7);
        })();
        "#,
        Path::new("/wasm_cb.js"),
    )
    .unwrap();

    let res = rt
        .eval_script("wasmCbOut", Path::new("/wasm_cb.js"))
        .unwrap()
        .as_number();
    assert_eq!(res, Some(43.0));
}

#[test]
fn reusable_ecdh_aes_cbc_and_jwk_spki_pkcs8_round_trip() {
    let mut rt = WebRuntime::with_options(None, None).unwrap();
    rt.eval_script(
        r#"
        var m7CryptoOk = false;
        (async () => {
            // Reusable ECDH private key across two peers
            const alice = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits", "deriveKey"]);
            const bob = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]);
            const carol = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, true, ["deriveBits"]);

            const ab1 = await crypto.subtle.deriveBits({ name: "ECDH", public: bob.publicKey }, alice.privateKey, 256);
            const ab2 = await crypto.subtle.deriveBits({ name: "ECDH", public: carol.publicKey }, alice.privateKey, 256);
            const ba = await crypto.subtle.deriveBits({ name: "ECDH", public: alice.publicKey }, bob.privateKey, 256);
            if (Array.from(new Uint8Array(ab1)).join(",") !== Array.from(new Uint8Array(ba)).join(",")) {
                throw new Error("ECDH mismatch");
            }
            if (Array.from(new Uint8Array(ab1)).join(",") === Array.from(new Uint8Array(ab2)).join(",")) {
                throw new Error("expected distinct secrets for different peers");
            }

            // JWK / SPKI / PKCS#8 export & re-import
            const jwkPriv = await crypto.subtle.exportKey("jwk", alice.privateKey);
            const spkiPub = await crypto.subtle.exportKey("spki", bob.publicKey);
            const pkcs8Priv = await crypto.subtle.exportKey("pkcs8", alice.privateKey);

            const impPriv = await crypto.subtle.importKey("jwk", jwkPriv, { name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]);
            const impPub = await crypto.subtle.importKey("spki", spkiPub, { name: "ECDH", namedCurve: "P-256" }, false, []);
            const impPriv2 = await crypto.subtle.importKey("pkcs8", pkcs8Priv, { name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]);

            const check1 = await crypto.subtle.deriveBits({ name: "ECDH", public: impPub }, impPriv, 256);
            const check2 = await crypto.subtle.deriveBits({ name: "ECDH", public: impPub }, impPriv2, 256);
            if (Array.from(new Uint8Array(check1)).join(",") !== Array.from(new Uint8Array(check2)).join(",")) {
                throw new Error("JWK/SPKI/PKCS8 re-import mismatch");
            }

            // AES-CBC encrypt/decrypt + JWK
            const cbcKey = await crypto.subtle.generateKey({ name: "AES-CBC", length: 256 }, true, ["encrypt", "decrypt"]);
            const cbcJwk = await crypto.subtle.exportKey("jwk", cbcKey);
            const cbcImp = await crypto.subtle.importKey("jwk", cbcJwk, "AES-CBC", false, ["encrypt", "decrypt"]);
            const iv = new Uint8Array(16);
            crypto.getRandomValues(iv);
            const ct = await crypto.subtle.encrypt({ name: "AES-CBC", iv }, cbcImp, new TextEncoder().encode("cbc-payload"));
            const pt = await crypto.subtle.decrypt({ name: "AES-CBC", iv }, cbcKey, ct);
            if (new TextDecoder().decode(pt) !== "cbc-payload") {
                throw new Error("AES-CBC mismatch");
            }

            m7CryptoOk = true;
        })();
        "#,
        Path::new("/m7_crypto.js"),
    )
    .unwrap();

    assert_eq!(
        rt.eval_script("m7CryptoOk", Path::new("/m7_crypto.js")).unwrap().as_boolean(),
        Some(true)
    );
}

#[test]
fn m7_dom_bom_and_readable_stream_fetch_work() {
    let vfs = VirtualFs::new();
    vfs.insert("/hello.txt", b"streamed-ferrous".to_vec());
    let mut rt = WebRuntime::with_options(Some(vfs), None).unwrap();

    rt.eval_script(
        r##"
        var m7DomOk = false;
        const el = document.createElement("div");
        el.style.color = "#2563eb";
        el.textContent = "Hello Ferrous";
        el.setAttribute("contenteditable", "true");
        document.body.appendChild(el);

        const cs = getComputedStyle(el);
        if (cs.getPropertyValue("color") !== "#2563eb") throw new Error("getComputedStyle failed");
        if (!el.isContentEditable) throw new Error("isContentEditable failed");

        const shadow = el.attachShadow({ mode: "open" });
        if (!el.shadowRoot || shadow.mode !== "open") throw new Error("attachShadow failed");

        const range = document.createRange();
        range.setStart(el, 0);
        range.setEnd(el, 5);
        const sel = getSelection();
        sel.removeAllRanges();
        sel.addRange(range);
        if (sel.toString() !== "Hello") throw new Error("Selection mismatch: " + sel.toString());

        let bcMsg = null;
        const bc1 = new BroadcastChannel("room1");
        const bc2 = new BroadcastChannel("room1");
        bc2.onmessage = (e) => { bcMsg = e.data.txt; };
        bc1.postMessage({ txt: "bc-ok" });

        (async () => {
            const resp = await fetch("/hello.txt");
            const reader = resp.body.getReader();
            const chunk = await reader.read();
            const txt = new TextDecoder().decode(chunk.value);
            const end = await reader.read();
            if (txt !== "streamed-ferrous" || !end.done || bcMsg !== "bc-ok") {
                throw new Error("stream or bc failed: " + txt + " / " + bcMsg);
            }
            m7DomOk = true;
        })();
        "##,
        Path::new("/m7_dom.js"),
    )
    .unwrap();

    assert_eq!(
        rt.eval_script("m7DomOk", Path::new("/m7_dom.js")).unwrap().as_boolean(),
        Some(true)
    );
}
