//! Embeds `assets/Info.plist` into the macOS `murmur-app` binary (`__TEXT,__info_plist`) so
//! unbundled dev runs (`cargo run -p murmur-app`) carry `NSMicrophoneUsageDescription` and
//! `NSScreenCaptureUsageDescription` for macOS TCC permission prompts, matching what `tauri_build`
//! used to embed.

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=assets/Info.plist");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") else {
        return;
    };
    let plist = PathBuf::from(manifest_dir).join("assets/Info.plist");
    if let Some(path) = plist.to_str() {
        println!("cargo:rustc-link-arg-bin=murmur-app=-Wl,-sectcreate,__TEXT,__info_plist,{path}");
    }
}
