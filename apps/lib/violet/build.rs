use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(violet_mac_host)");
    println!("cargo:rerun-if-env-changed=VIOLET_MAC_HOST");
    println!("cargo:rerun-if-changed=src/mac_shim.rs");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let mac_host = env::var("VIOLET_MAC_HOST").ok().as_deref() == Some("1");
    if target_os != "macos" || !mac_host {
        return;
    }

    println!("cargo:rustc-cfg=violet_mac_host");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let dylib_out = out_dir.join("libviolet_host_shim.dylib");

    let status = Command::new(env::var_os("RUSTC").expect("RUSTC"))
        .args([
            "--edition=2021",
            "--crate-type=cdylib",
            "--crate-name=violet_host_shim",
            "-O",
            "-Cpanic=abort",
            "-Clink-arg=-Wl,-install_name,@rpath/libviolet_host_shim.dylib",
            "src/mac_shim.rs",
            "-o",
        ])
        .arg(&dylib_out)
        .status()
        .expect("failed to run rustc for mac_shim.rs");
    assert!(status.success(), "mac_shim.rs build failed");

    // Copy beside target profile directory (target/<profile>/libviolet_host_shim.dylib)
    // so `@executable_path` resolves automatically for binaries built in this target dir.
    for anc in out_dir.ancestors() {
        if anc.file_name().and_then(|n| n.to_str()) == Some("build") {
            if let Some(profile_dir) = anc.parent() {
                let _ = std::fs::copy(&dylib_out, profile_dir.join("libviolet_host_shim.dylib"));
            }
            break;
        }
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=dylib=violet_host_shim");
}
