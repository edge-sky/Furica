use std::{env, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
        let target = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
            "aarch64" => "arm64-apple-macosx13.0",
            "x86_64" => "x86_64-apple-macosx13.0",
            other => panic!("unsupported macOS architecture: {other}"),
        };
        let status = Command::new("xcrun")
            .args([
                "swiftc",
                "-parse-as-library",
                "-emit-library",
                "-static",
                "-O",
                "-target",
                target,
                "-module-name",
                "FuricaMacAudio",
                "src/platform/macos/MacAudio.swift",
                "src/platform/macos/FilePicker.swift",
                "-o",
            ])
            .arg(out.join("libFuricaMacAudio.a"))
            .args(["-module-cache-path"])
            .arg(out.join("swift-module-cache"))
            .status()
            .expect("Xcode Swift compiler is required");
        assert!(status.success(), "macOS platform compilation failed");
        println!("cargo:rustc-link-search=native={}", out.display());
        println!("cargo:rustc-link-lib=static=FuricaMacAudio");
        let output = Command::new("xcrun")
            .args(["--show-sdk-path"])
            .output()
            .unwrap();
        let sdk = String::from_utf8(output.stdout).unwrap();
        println!(
            "cargo:rustc-link-search=native={}/usr/lib/swift",
            sdk.trim()
        );
        println!("cargo:rustc-link-search=native=/usr/lib/swift");
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
        for framework in [
            "AVFoundation",
            "AudioToolbox",
            "Foundation",
            "AppKit",
            "CoreAudio",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
        println!("cargo:rerun-if-changed=src/platform/macos/MacAudio.swift");
        println!("cargo:rerun-if-changed=src/platform/macos/FilePicker.swift");
    }
    tauri_build::build();
}
