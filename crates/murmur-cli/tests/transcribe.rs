//! Exercise the shipped argument/POSIX boundary without reading the user's data.
#![cfg(target_os = "macos")]
use std::{
    fs,
    os::unix::fs::symlink,
    path::Path,
    process::{Command, Output},
};
use tempfile::TempDir;

fn invoke(bin: &Path, home: &Path, args: &[&str]) -> std::io::Result<Output> {
    Command::new(bin)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .args(args)
        .output()
}

#[test]
fn file_arguments_are_explicit_and_errors_reveal_neither_path_nor_audio() {
    let t = TempDir::new().unwrap();
    let home = t.path().canonicalize().unwrap();
    let bin = Path::new(env!("CARGO_BIN_EXE_murmur"));
    let help = invoke(bin, &home, &["transcribe", "--help"]).unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8(help.stdout).unwrap().contains("stdout"));
    let source = include_bytes!("../../../tests/fixtures/ja.wav");
    fs::write(home.join("private-name.wav"), source).unwrap();
    symlink(home.join("private-name.wav"), home.join("private-link.wav")).unwrap();
    for (args, exit) in [
        (vec!["transcribe"], 2),
        (vec!["transcribe", "private-name.wav", "other.wav"], 2),
        (vec!["transcribe", "private-name.mp4"], 2),
        (
            vec![
                "transcribe",
                "--language",
                "en",
                "--model",
                "haas-ja-v1.0-q8_0",
                "private-name.wav",
            ],
            2,
        ),
        (
            vec![
                "transcribe",
                "--language",
                "ja",
                "--language",
                "en",
                "private-name.wav",
            ],
            2,
        ),
        (vec!["transcribe", "private-missing.wav"], 1),
        (vec!["transcribe", "private-link.wav"], 1),
        (
            vec!["transcribe", "--language", "en", "--", "private-name.wav"],
            3,
        ),
    ] {
        let r = invoke(bin, &home, &args).unwrap();
        assert_eq!(r.status.code(), Some(exit), "{args:?}");
        assert!(r.stdout.is_empty());
        let msg = String::from_utf8(r.stderr).unwrap();
        assert!(
            !msg.is_empty() && !msg.contains("private-") && !msg.contains(home.to_str().unwrap())
        );
    }
    assert_eq!(fs::read(home.join("private-name.wav")).unwrap(), source);
    assert_eq!(
        fs::read_dir(home).unwrap().count(),
        2,
        "no DB, settings, audio scratch or models"
    );
}

// Explicitly opt in with a newly built signed CLI and a fixture model directory.
// Never search the installed app or the real home. Verify copied model bytes
// against the catalog before creating ModelStore's usual installed markers.
#[test]
#[ignore = "requires explicit signed bundled CLI and local test weights; no downloads"]
fn signed_cli_recognizes_synthetic_wav_and_m4a_without_saving() {
    use murmur_core::{BUNDLE_ID, catalog};
    use std::time::UNIX_EPOCH;
    let home = TempDir::new().unwrap();
    let home = home.path().canonicalize().unwrap();
    let bin = std::path::PathBuf::from(std::env::var_os("MURMUR_TEST_CLI").unwrap())
        .canonicalize()
        .unwrap();
    let fixture_models = std::path::PathBuf::from(std::env::var_os("MURMUR_TEST_MODELS").unwrap());
    let data = home.join("Library/Application Support").join(BUNDLE_ID);
    let models = data.join("models");
    fs::create_dir_all(&models).unwrap();
    for id in [catalog::DEFAULT_JA_MODEL, catalog::VAD_MODEL] {
        let entry = catalog::find(id).unwrap();
        let dest = models.join(entry.file);
        fs::copy(fixture_models.join(entry.file), &dest).unwrap();
        let info = fs::metadata(&dest).unwrap();
        assert_eq!(info.len(), entry.bytes);
        let digest = Command::new("/usr/bin/shasum")
            .args(["-a", "256"])
            .arg(&dest)
            .output()
            .unwrap();
        assert!(digest.status.success());
        assert_eq!(
            String::from_utf8(digest.stdout)
                .unwrap()
                .split_ascii_whitespace()
                .next(),
            Some(entry.sha256)
        );
        fs::write(models.join(format!("{}.verified", entry.file)), serde_json::to_vec(&serde_json::json!({
            "size": entry.bytes, "sha256": entry.sha256, "mtime_ms": info.modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64,
        })).unwrap()).unwrap();
    }
    fs::write(
        home.join("fixture.wav"),
        include_bytes!("../../../tests/fixtures/ja.wav"),
    )
    .unwrap();
    assert!(
        Command::new("/usr/bin/afconvert")
            .current_dir(&home)
            .args(["-f", "m4af", "-d", "aac", "fixture.wav", "fixture.m4a"])
            .status()
            .unwrap()
            .success()
    );
    let a = invoke(&bin, &home, &["transcribe", "fixture.wav"]).unwrap();
    let b = invoke(&bin, &home, &["transcribe", "fixture.m4a"]).unwrap();
    assert!(a.status.success() && b.status.success());
    assert_eq!(a.stdout, b.stdout);
    assert!(String::from_utf8(a.stdout).unwrap().contains("公園"));
    assert_eq!(fs::read_dir(data).unwrap().count(), 1);
}
