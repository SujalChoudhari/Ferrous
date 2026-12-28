use std::{fs, process::Command};

fn ferrous_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ferrous")
}

// Same minimal valid WASM binary (exports memory, add(i32, i32) -> i32)
const TEST_WASM: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f,
    0x03, 0x02, 0x01, 0x00,
    0x05, 0x03, 0x01, 0x00, 0x01,
    0x07, 0x10, 0x02,
    0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00,
    0x03, b'a', b'd', b'd', 0x00, 0x00,
    0x0a, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b,
];

#[test]
fn ferrous_build_packages_multi_chunk_bundle_with_wasm_into_standalone_binary() {
    let dist = tempfile::tempdir().unwrap();
    let assets_dir = dist.path().join("assets");
    fs::create_dir_all(&assets_dir).unwrap();

    fs::write(
        dist.path().join("index.html"),
        r#"<!doctype html>
<html>
  <head><title>Bundle</title></head>
  <body>
    <script type="module" src="/assets/main.mjs"></script>
  </body>
</html>"#,
    )
    .unwrap();

    fs::write(
        assets_dir.join("chunk.mjs"),
        r#"export const label = "standalone-chunk-ok";"#,
    )
    .unwrap();

    fs::write(assets_dir.join("calc.wasm"), TEST_WASM).unwrap();

    fs::write(
        assets_dir.join("main.mjs"),
        r#"
        const chunk = await import("./chunk.mjs");
        const { instance } = await WebAssembly.instantiateStreaming(fetch("/assets/calc.wasm"));
        const sum = instance.exports.add(20, 22);
        console.log(`${chunk.label}:${sum}`);
        "#,
    )
    .unwrap();

    let out_dir = tempfile::tempdir().unwrap();
    let bin_path = out_dir
        .path()
        .join(format!("my-web-app{}", std::env::consts::EXE_SUFFIX));

    let build_out = Command::new(ferrous_bin())
        .args([
            "build",
            "--debug",
            dist.path().to_str().unwrap(),
            "-o",
            bin_path.to_str().unwrap(),
        ])
        .output()
        .expect("run ferrous build");

    assert!(
        build_out.status.success(),
        "ferrous build failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build_out.stdout),
        String::from_utf8_lossy(&build_out.stderr)
    );

    // Delete the source dist/ folder completely before running the compiled binary
    drop(dist);

    let run_out = Command::new(&bin_path)
        .current_dir(std::env::temp_dir())
        .output()
        .expect("run compiled web binary");

    assert!(
        run_out.status.success(),
        "compiled binary failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    assert!(
        stdout.contains("standalone-chunk-ok:42"),
        "unexpected stdout: {stdout}"
    );
}
