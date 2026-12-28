use std::path::Path;

use boa_engine::builtins::promise::PromiseState;
use ferrous_web_runtime::{WebRuntime, virtual_fs::VirtualFs};

// Minimal valid WASM binary exporting:
// - memory (1 page)
// - add(i32, i32) -> i32
// - inc_mem(ptr: i32) -> i32  (loads i32 at ptr, adds 1, stores back, returns new value)
const TEST_WASM: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, // magic
    0x01, 0x00, 0x00, 0x00, // version
    // Type section (1): 2 types
    0x01, 0x0c, 0x02,
    0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f, // (i32, i32) -> i32
    0x60, 0x01, 0x7f, 0x01, 0x7f,       // (i32) -> i32
    // Function section (3): 2 funcs
    0x03, 0x03, 0x02, 0x00, 0x01,
    // Memory section (5): 1 memory min=1
    0x05, 0x03, 0x01, 0x00, 0x01,
    // Export section (7): memory, add, inc_mem
    0x07, 0x1a, 0x03,
    0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00,
    0x03, b'a', b'd', b'd', 0x00, 0x00,
    0x07, b'i', b'n', b'c', b'_', b'm', b'e', b'm', 0x00, 0x01,
    // Code section (10): 2 bodies
    0x0a, 0x1e, 0x02,
    // add body: local.get 0, local.get 1, i32.add, end
    0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b,
    // inc_mem body: local.get 0, local.get 0, i32.load, i32.const 1, i32.add, i32.store, local.get 0, i32.load, end
    0x14, 0x00, 0x20, 0x00, 0x20, 0x00, 0x28, 0x02, 0x00, 0x41, 0x01, 0x6a, 0x36, 0x02, 0x00, 0x20, 0x00, 0x28, 0x02, 0x00, 0x0b,
];

#[test]
fn virtual_module_loader_resolves_static_and_dynamic_imports() {
    let vfs = VirtualFs::new();
    vfs.insert(
        "/assets/math.mjs",
        b"export function mul(a, b) { return a * b; }".to_vec(),
    );
    vfs.insert(
        "/assets/lazy.mjs",
        b"export const greeting = 'hello from dynamic chunk';".to_vec(),
    );
    let main_src = r#"
        import { mul } from "./math.mjs";
        const lazy = await import("./lazy.mjs");
        globalThis.__out = `${mul(6, 7)}:${lazy.greeting}`;
    "#;
    vfs.insert("/assets/main.mjs", main_src.as_bytes().to_vec());

    let mut rt = WebRuntime::with_options(Some(vfs), None).unwrap();
    let state = rt
        .eval_module(main_src, Path::new("/assets/main.mjs"))
        .unwrap();
    assert!(matches!(state, PromiseState::Fulfilled(_)));

    let out = rt
        .eval_script("globalThis.__out", Path::new("/assets/main.mjs"))
        .unwrap()
        .as_string()
        .unwrap()
        .to_std_string_escaped();
    assert_eq!(out, "42:hello from dynamic chunk");
}

#[test]
fn webassembly_instantiate_and_bidirectional_memory() {
    let vfs = VirtualFs::new();
    vfs.insert("/calc.wasm", TEST_WASM.to_vec());

    let mut rt = WebRuntime::with_options(Some(vfs), None).unwrap();
    let script = r#"
        var wasmRes = null;
        (async () => {
            const { instance } = await WebAssembly.instantiateStreaming(fetch("/calc.wasm"));
            const sum = instance.exports.add(19, 23);

            // Write 41 into WASM linear memory at offset 0 from JS
            const view = new DataView(instance.exports.memory.buffer);
            view.setInt32(0, 41, true);

            // Mutate in WASM, verify return value and updated JS view
            const nextVal = instance.exports.inc_mem(0);
            const readBack = new DataView(instance.exports.memory.buffer).getInt32(0, true);

            wasmRes = { sum, nextVal, readBack };
        })();
    "#;

    rt.eval_script(script, Path::new("/wasm.js"))
        .unwrap_or_else(|e| panic!("wasm script failed: {e}"));
    let summary = rt
        .eval_script("JSON.stringify(wasmRes)", Path::new("/wasm.js"))
        .unwrap()
        .as_string()
        .unwrap()
        .to_std_string_escaped();
    assert_eq!(summary, r#"{"sum":42,"nextVal":42,"readBack":42}"#);
}
