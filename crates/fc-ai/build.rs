use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=swift/fm_bridge.swift");
    println!("cargo:rustc-check-cfg=cfg(has_macos_fm)");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "macos" {
        return;
    }

    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let swift_target = match target_arch.as_str() {
        "aarch64" => "arm64-apple-macosx26.0",
        "x86_64" => "x86_64-apple-macosx26.0",
        _ => return,
    };

    let out_dir = match env::var("OUT_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(_) => return,
    };
    let lib_path = out_dir.join("libfc_fm_bridge.a");
    let status = Command::new("swiftc")
        .args([
            "-target",
            swift_target,
            "-O",
            "-parse-as-library",
            "-emit-library",
            "-static",
            "swift/fm_bridge.swift",
            "-o",
        ])
        .arg(&lib_path)
        .status();

    if let Ok(s) = status
        && s.success()
        && lib_path.exists()
    {
        println!("cargo:rustc-cfg=has_macos_fm");
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=fc_fm_bridge");
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-lib=framework=FoundationModels");

        if let Ok(output) = Command::new("xcrun")
            .args(["--toolchain", "default", "--find", "swiftc"])
            .output()
            && output.status.success()
        {
            let swiftc_path = String::from_utf8_lossy(&output.stdout);
            if let Some(bin_dir) = PathBuf::from(swiftc_path.trim()).parent()
                && let Some(usr_dir) = bin_dir.parent()
            {
                let swift_lib = usr_dir.join("lib/swift/macosx");
                if swift_lib.exists() {
                    println!("cargo:rustc-link-search=native={}", swift_lib.display());
                }
            }
        }
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
}
