//! Embed a matching client in gateway builds. Never require a WebAssembly
//! toolchain for workers, offline development, or native protocol tests.
use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var_os("CARGO_FEATURE_GATEWAY").is_none()
        || env::var("TARGET").unwrap() == "wasm32-unknown-unknown"
    {
        return;
    }
    println!("cargo:rustc-check-cfg=cfg(chat_ui)");
    println!("cargo:rerun-if-changed=../web/dist/app.js");
    if std::path::Path::new("../web/dist/app.js").is_file() {
        println!("cargo:rustc-cfg=chat_ui");
    } else {
        println!("cargo:warning=Using the review-only browser. Build web/ before Cargo for chat.");
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let client = out.join("client.wasm");
    let target = "wasm32-unknown-unknown";
    println!("cargo:rerun-if-env-changed=SYMBIOTE_WEB_WASM");
    if let Some(file) = env::var_os("SYMBIOTE_WEB_WASM") {
        let file = PathBuf::from(file);
        println!("cargo:rerun-if-changed={}", file.display());
        fs::copy(file, client).unwrap();
        return;
    }
    let libs = Command::new(env::var_os("RUSTC").unwrap())
        .args(["--target", target, "--print", "target-libdir"])
        .output()
        .unwrap();
    let path = PathBuf::from(String::from_utf8(libs.stdout).unwrap().trim());
    println!("cargo:rerun-if-changed={}", path.display());
    if !path.is_dir() {
        println!(
            "cargo:warning=Browser pairing only. Run rustup target add {target} and rebuild to enable the web client."
        );
        fs::write(client, []).unwrap();
        return;
    }
    for path in [
        "../Cargo.toml",
        "../Cargo.lock",
        "../symbiote-web",
        "Cargo.toml",
        "src/protocol.rs",
        "src/protocol",
        "src/metadata.rs",
        "src/client.rs",
        "src/lib.rs",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    // A separate target directory avoids locking the outer Cargo build.
    // The client's protocol-only dependency has no gateway feature.
    // Keep source path redaction for the embedded client. Native target
    // options (CPU, linker and static runtime) do not apply to WebAssembly.
    let flags = env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default();
    let remaps = flags
        .split('\x1f')
        .filter(|flag| flag.starts_with("--remap-path-prefix="))
        .collect::<Vec<_>>();
    let mut cargo = Command::new(env::var_os("CARGO").unwrap());
    cargo.env_remove("CARGO_ENCODED_RUSTFLAGS");
    if !remaps.is_empty() {
        cargo.env("CARGO_ENCODED_RUSTFLAGS", remaps.join("\x1f"));
    }
    let status = cargo
        .args([
            "build",
            "--locked",
            "-p",
            "symbiote-web",
            "--profile",
            "web",
            "--target",
            target,
            "--target-dir",
        ])
        .arg(&out)
        .env_remove("CARGO_FEATURE_GATEWAY")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .status()
        .unwrap();
    assert!(status.success(), "web client build failed");
    fs::copy(out.join(target).join("web/symbiote_web.wasm"), client).unwrap();
}
