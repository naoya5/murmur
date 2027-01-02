#![cfg(target_os = "macos")]
#![allow(
    clippy::unwrap_used,
    reason = "fixture setup and assertions for the integration-test binary only"
)]
//! A private ad-hoc-signed test app, not the installed app. Exercises the real
//! bundle locator + PID authentication + FD transfer + codec + parent supervisor.
use std::{
    ffi::OsStr,
    fs,
    io::Write,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};
const FLAG: &str = "MURMUR_CODEC_PACKAGE_TEST_FIXTURE";
fn command(cmd: &mut Command) {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{cmd:?} failed: {} {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
}
fn probe(root: &Path) {
    let reject = std::env::var_os("MURMUR_CODEC_PACKAGE_EXPECT_REJECT").is_some();
    for name in ["selected.wav", "alac.m4a", "aac.m4a"] {
        let path = root.join(name);
        let original = fs::read(&path).unwrap();
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        let selection = murmur_import_codec::inspect(&path).unwrap();
        let mut data = vec![];
        let result =
            murmur_import_codec::decode_isolated(&selection, &AtomicBool::new(false), |s| {
                data.extend_from_slice(s);
                Ok(())
            });
        if reject {
            assert!(result.is_err());
            assert!(data.is_empty());
            return;
        }
        assert_eq!(result, Ok(1600), "{name}");
        if name != "aac.m4a" {
            assert_eq!(data, (0..1600).map(|i| i - 800).collect::<Vec<i16>>());
        } else {
            assert!(data.iter().map(|v| v.unsigned_abs() as u64).sum::<u64>() > 100_000);
        }
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), mtime);
    }
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn sealed_bundle_round_trip_and_mismatched_helper_is_refused() {
    if let Some(root) = std::env::var_os(FLAG) {
        probe(Path::new(&root));
        return;
    }
    let root = std::env::temp_dir().join(format!("murmur-codec-seal-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let temp = Temp(fs::canonicalize(root).unwrap());
    let root = &temp.0;
    let app = root.join("CodecTest.app");
    let mac = app.join("Contents/MacOS");
    fs::create_dir_all(&mac).unwrap();
    let codec = mac.join("murmur-audio-decode");
    let host = mac.join("murmur-app");
    fs::copy(std::env::current_exe().unwrap(), &host).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_murmur-audio-decode"), &codec).unwrap();
    command(
        Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&codec),
    );
    let output = Command::new("/usr/bin/codesign")
        .args(["-dvvv"])
        .arg(&codec)
        .output()
        .unwrap();
    let info = String::from_utf8(output.stderr).unwrap();
    let hash = info
        .lines()
        .find_map(|l| l.strip_prefix("CDHash="))
        .unwrap();
    assert_eq!(hash.len(), 40);
    let cli = mac.join("murmur");
    fs::copy(std::env::current_exe().unwrap(), &cli).unwrap();
    command(
        Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-", "--identifier"])
            .arg(format!("io.github.naoya5.murmur.cli.{hash}"))
            .arg(&cli),
    );
    fs::write(app.join("Contents/Info.plist"),format!(r#"<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd"><plist version="1.0"><dict><key>CFBundleExecutable</key><string>murmur-app</string><key>CFBundlePackageType</key><string>APPL</string><key>CFBundleIdentifier</key><string>example.test.MurmurCodec</string><key>MurmurImportCodecCDHash</key><string>{hash}</string></dict></plist>"#)).unwrap();
    command(
        Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&app),
    );
    let mut wav = fs::File::create(root.join("selected.wav")).unwrap();
    let pcm: Vec<u8> = (0..1600i16).flat_map(|i| (i - 800).to_le_bytes()).collect();
    wav.write_all(b"RIFF").unwrap();
    wav.write_all(&(36 + pcm.len() as u32).to_le_bytes())
        .unwrap();
    wav.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\x00\x7d\0\0\x02\0\x10\0data")
        .unwrap();
    wav.write_all(&(pcm.len() as u32).to_le_bytes()).unwrap();
    wav.write_all(&pcm).unwrap();
    drop(wav);
    for c in ["aac", "alac"] {
        command(
            Command::new("/usr/bin/afconvert")
                .args(["-f", "m4af", "-d", c])
                .arg(root.join("selected.wav"))
                .arg(root.join(format!("{c}.m4a"))),
        );
    }
    let run = |parent: &Path, reject: bool| {
        let mut c = Command::new(parent);
        c.env_clear()
            .env(FLAG, root)
            .arg("--exact")
            .arg("sealed_bundle_round_trip_and_mismatched_helper_is_refused")
            .arg("--nocapture");
        if reject {
            c.env("MURMUR_CODEC_PACKAGE_EXPECT_REJECT", OsStr::new("1"));
        }
        command(&mut c);
    };
    run(&host, false);
    run(&cli, false);
    fs::remove_file(&codec).unwrap();
    fs::copy("/usr/bin/false", &codec).unwrap();
    // A replacement signed helper still cannot receive the selected FD. Re-seal the
    // throwaway bundle to test the pinned requirement independently of deep verify.
    command(
        Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&app),
    );
    run(&host, true);
    run(&cli, true);
}
