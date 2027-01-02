//! Offline tests for the updater: the manifest, the version comparison, the signature check and
//! the state the About row shows. Nothing here opens a socket: `check` and `install` need the
//! network, so their parts are tested separately (the body is parsed by `parse_manifest`, the
//! artifact by `verify_signature`) and the wiring is covered by the main window's tests.
//!
//! The signature vectors are minisign-verify's own published ones: a real key, a real signature
//! over `b"test"`. They prove both the success path and that a changed byte is refused.

use super::*;

/// The minisign public key file (comments included), base64-encoded as the release keeps it.
const TEST_PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXkgRTc2MjBGMTg0MkI0RTgxRgpSV1FmNkxSQ0dBOWk1M21sWWVjTzRJelQ1MVRHUHB2V3VjTlNDaDFDQk0wUVRhTG43M1k3R0ZPMw==";
/// A minisign signature over `b"test"` by that key, base64-encoded as `latest.json` keeps it.
const TEST_SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIG1pbmlzaWduIHNlY3JldCBrZXkKUlVRZjZMUkNHQTlpNTU5cjNnN1YxcU55SkRBcEdpcDhNZnFjYWRJZ1Q5Q3VoVjNFTWhIb04xbUdUa1VpZEYvejdTcmxRZ1hkeThvZmpiN2JOSkp5bERPb2NyQ284S0x6WndvPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNTU2MTkzMzM1CWZpbGU6dGVzdAp5L3JVdzJ5OC9oT1VZalpVNzFlSHAvV28xS1o0MGZHeTJWSkVEbDM0WE1KTStUWDQ4U3MvMTd1M0l2SWZiVlIxRmtaWlNOQ2lzUWJ1UVkrYkh3aEVCZz09";
/// What that signature covers.
const TEST_ARTIFACT: &[u8] = b"test";

/// A `latest.json` body for `version`, with an artifact for this platform.
fn manifest(version: &str) -> String {
    format!(
        r#"{{
  "version": "{version}",
  "notes": "Faster paste on long dictations.",
  "pub_date": "2025-02-01T09:00:00Z",
  "platforms": {{
    "darwin-aarch64": {{
      "signature": "unused-in-these-tests",
      "url": "https://github.com/naoya5/murmur/releases/download/v{version}/Murmur.app.tar.gz"
    }}
  }}
}}"#
    )
}

#[test]
fn a_newer_release_is_offered_with_its_notes_and_artifact() {
    let release = parse_manifest(&manifest("9.9.9"), current_version())
        .expect("the manifest parses")
        .expect("9.9.9 is newer");
    assert_eq!(release.info.version, "9.9.9");
    assert_eq!(
        release.info.notes.as_deref(),
        Some("Faster paste on long dictations.")
    );
    assert_eq!(release.info.date.as_deref(), Some("2025-02-01T09:00:00Z"));
    assert!(
        release.url.ends_with("/v9.9.9/Murmur.app.tar.gz"),
        "the artifact for this platform: {}",
        release.url
    );
    assert_eq!(release.signature, "unused-in-these-tests");
}

#[test]
fn the_current_or_an_older_version_is_not_an_update() {
    let current = current_version();
    assert!(
        parse_manifest(&manifest(current), current)
            .expect("the manifest parses")
            .is_none(),
        "the same version is not an update"
    );
    assert!(
        parse_manifest(&manifest("0.0.1"), current)
            .expect("the manifest parses")
            .is_none(),
        "a rollback is not offered"
    );
}

#[test]
fn a_pre_release_does_not_replace_its_release() {
    assert!(is_newer("0.1.4", "0.1.5").expect("both are versions"));
    assert!(!is_newer("0.1.4", "0.1.4-beta.1").expect("both are versions"));
    assert!(is_newer("0.1.4-beta.1", "0.1.4").expect("both are versions"));
    assert_eq!(
        is_newer("0.1.4", "not-a-version").unwrap_err().kind(),
        "check",
        "a version that does not parse fails the check, it does not panic"
    );
}

#[test]
fn a_manifest_without_this_platform_is_a_check_error() {
    let body = r#"{
      "version": "9.9.9",
      "platforms": { "windows-x86_64": { "signature": "s", "url": "https://example.com/a.zip" } }
    }"#;
    let error = parse_manifest(body, "0.1.4").expect_err("no darwin-aarch64 artifact");
    assert_eq!(error.kind(), "check");
    assert!(
        error.message().contains(TARGET),
        "the message names what is missing: {error}"
    );
}

#[test]
fn a_body_that_is_not_json_is_a_check_error() {
    let error = parse_manifest("<html>not a manifest</html>", "0.1.4").expect_err("not JSON");
    assert_eq!(error.kind(), "check");
    assert!(error.message().contains("latest.json"), "{error}");
}

#[test]
fn an_artifact_that_is_not_https_is_refused() {
    let body = r#"{
      "version": "9.9.9",
      "platforms": {
        "darwin-aarch64": { "signature": "s", "url": "http://example.com/Murmur.app.tar.gz" }
      }
    }"#;
    let error = parse_manifest(body, "0.1.4").expect_err("plain http is refused");
    assert_eq!(error.kind(), "check");
    assert!(error.message().contains("https"), "{error}");
}

#[test]
fn an_unsigned_artifact_is_refused() {
    let body = r#"{
      "version": "9.9.9",
      "platforms": {
        "darwin-aarch64": { "signature": "  ", "url": "https://example.com/Murmur.app.tar.gz" }
      }
    }"#;
    let error = parse_manifest(body, "0.1.4").expect_err("nothing to verify against");
    assert_eq!(error.kind(), "check");
    assert!(error.message().contains("signature"), "{error}");
}

#[test]
fn a_signed_artifact_verifies() {
    verify_signature(TEST_PUBLIC_KEY, TEST_SIGNATURE, TEST_ARTIFACT)
        .expect("minisign-verify's own vector");
}

#[test]
fn a_changed_byte_does_not_verify() {
    let error = verify_signature(TEST_PUBLIC_KEY, TEST_SIGNATURE, b"Test")
        .expect_err("the signature covers b\"test\", not b\"Test\"");
    assert_eq!(error.kind(), "install", "a bad artifact fails the install");
    assert_eq!(
        error,
        UpdateError::Signature(format!(
            "the artifact does not match: {}",
            minisign_verify::Error::InvalidSignature
        ))
    );
}

#[test]
fn a_key_or_signature_that_is_not_base64_is_a_signature_error() {
    let error = verify_signature("not base64!", TEST_SIGNATURE, TEST_ARTIFACT)
        .expect_err("the key is unreadable");
    assert_eq!(error.kind(), "install");
    assert!(error.message().contains("public key"), "{error}");
    let error = verify_signature(TEST_PUBLIC_KEY, "***", TEST_ARTIFACT)
        .expect_err("the signature is unreadable");
    assert!(error.message().contains("signature"), "{error}");
    // Text that decodes but is not a minisign file fails the same way, not with a panic.
    let error = verify_signature("aGVsbG8=", TEST_SIGNATURE, TEST_ARTIFACT)
        .expect_err("hello is not a public key");
    assert!(error.message().contains("public key"), "{error}");
}

#[test]
fn the_pinned_key_reads_as_a_minisign_public_key() {
    let text = decode_text(PUBLIC_KEY, "the public key").expect("the pinned key is base64");
    assert!(
        text.contains("minisign public key"),
        "the pinned key keeps its comment line: {text}"
    );
    PublicKey::decode(&text).expect("the pinned key is a minisign key");
    assert!(
        ENDPOINT.starts_with("https://github.com/naoya5/murmur/releases/"),
        "the endpoint is the release asset: {ENDPOINT}"
    );
    assert!(
        ENDPOINT.ends_with("/latest.json"),
        "the updater reads the manifest's file name: {ENDPOINT}"
    );
}

#[test]
fn a_bundle_is_found_from_its_executable() {
    let bundle = bundle_of(Path::new(
        "/Applications/Murmur.app/Contents/MacOS/murmur-app",
    ));
    assert_eq!(
        bundle.as_deref(),
        Some(Path::new("/Applications/Murmur.app"))
    );
    // An unbundled run (`cargo run`, a test) has no bundle to replace.
    assert_eq!(bundle_of(Path::new("/tmp/murmur-app")), None);
    assert_eq!(
        bundle_of(Path::new("/Applications/Murmur.app/Contents/Resources/bin")),
        None,
        "only Contents/MacOS is the executable folder"
    );
    assert_eq!(
        bundle_of(Path::new("/Applications/Murmur/Contents/MacOS/murmur-app")),
        None,
        "without the .app extension it is not a bundle"
    );
}

#[test]
fn a_command_that_runs_too_long_is_killed() {
    let started = Instant::now();
    let mut command = std::process::Command::new("sleep");
    command.arg("30");
    let error = run_with_timeout(&mut command, Duration::from_millis(120))
        .expect_err("sleep 30 does not finish in 120 ms");
    assert!(error.contains("did not finish"), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the wait ended with its bound"
    );
}

#[test]
fn a_command_that_fails_reports_its_status() {
    let mut command = std::process::Command::new("false");
    let error = run_with_timeout(&mut command, Duration::from_secs(5)).expect_err("false exits 1");
    assert!(error.contains("exited with"), "{error}");
}

#[test]
fn the_state_offers_a_release_and_the_banner_can_be_dismissed() {
    let mut state = State::default();
    assert!(!state.busy());
    assert!(state.banner().is_none(), "nothing found yet");
    state.begin_check();
    assert!(state.busy(), "a check disables the buttons");
    assert!(state.info().is_none());
    let info = parse_manifest(&manifest("9.9.9"), "0.1.0")
        .unwrap()
        .unwrap();
    state.checked(Some(info.clone()));
    assert_eq!(state.status, Status::Available(info.clone()));
    assert!(!state.busy());
    assert!(state.banner().is_some(), "the banner shows the release");
    state.dismissed = true;
    assert!(state.banner().is_none(), "and goes away when dismissed");
    assert!(state.info().is_some(), "the About row still has it");
}

#[test]
fn an_up_to_date_check_and_a_failed_install_read_differently() {
    let mut state = State::default();
    state.begin_check();
    state.checked(None);
    assert_eq!(state.status, Status::UpToDate);
    assert!(state.banner().is_none());

    let info = parse_manifest(&manifest("9.9.9"), "0.2.0")
        .unwrap()
        .unwrap();
    state.offer(info.clone());
    assert_eq!(state.status, Status::Available(info.clone()));
    let (attempt, job) = state.begin_install(state.revision()).unwrap();
    assert_eq!(job, info);
    assert!(state.busy());
    assert!(state.begin_install(state.revision()).is_none());
    // A manual check in progress or active download takes precedence over a stale notification.
    state.offer(
        parse_manifest(&manifest("10.0.0"), "0.2.0")
            .unwrap()
            .unwrap(),
    );
    assert_eq!(
        state.status,
        Status::Installing(info.clone(), Progress::Downloading(None))
    );
    let error = UpdateError::Install("the disk is full".to_owned());
    state.install_failed(attempt, error.clone());
    assert_eq!(
        state.status,
        Status::Failed {
            error,
            release: Some(info)
        }
    );
    assert!(
        state.banner().is_some(),
        "a failed install still names the release it tried"
    );
}

#[test]
fn a_failed_check_has_no_release_to_show() {
    let mut state = State::default();
    state.begin_check();
    state.check_failed(UpdateError::Check("offline".to_owned()));
    assert!(state.info().is_none());
    assert!(state.banner().is_none());
    assert!(!state.busy(), "the buttons come back");
}

#[test]
fn stale_offers_and_progress_cannot_retarget_a_retry_or_undo_dismissal() {
    let release = |v| parse_manifest(&manifest(v), "0.2.0").unwrap().unwrap();
    let mut state = State::default();
    state.offer(release("2.0.0"));
    state.dismissed = true;
    state.offer(release("1.9.9"));
    state.offer(release("2.0.0"));
    assert!(state.banner().is_none());
    assert_eq!(state.release(), Some(&release("2.0.0")));
    let stale_button = state.revision();
    state.offer(release("2.0.1"));
    assert!(state.begin_install(stale_button).is_none());
    state.dismiss(stale_button);
    assert!(state.banner().is_some());
    let (first, signed) = state.begin_install(state.revision()).unwrap();
    state.install_failed(first, UpdateError::Install("network unavailable".into()));
    state.offer(release("2.0.1"));
    assert!(matches!(state.status, Status::Failed { .. }));
    let (retry, retried) = state.begin_install(state.revision()).unwrap();
    assert_eq!(signed, retried);
    state.advance(first, Progress::Installing);
    state.install_failed(first, UpdateError::Install("stale".into()));
    assert_eq!(state.progress(), Some(Progress::Downloading(None)));
    state.advance(retry, Progress::Verifying);
    state.advance(retry, Progress::Downloading(Some(15)));
    assert_eq!(state.progress(), Some(Progress::Verifying));
    let mut checking = State::default();
    checking.begin_check();
    checking.offer(release("2.0.1"));
    assert!(matches!(checking.status, Status::Checking));
    checking.checked(Some(release("2.0.2")));
    assert_eq!(
        checking.begin_install(checking.revision()).unwrap().1,
        release("2.0.2")
    );
}

/// A real, loopback-only HTTP response. No release endpoint, real app or signing key is used.
fn fetch_fixture(response: &'static [u8]) -> (Result<Vec<u8>, UpdateError>, Vec<Progress>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let worker = std::thread::spawn(move || {
        let started = Instant::now();
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // On macOS accept inherits the listener's O_NONBLOCK flag:
                    // a read timeout alone does not wait for an HTTP request.
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    stream
                        .set_write_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut request = [0; 2048];
                    let _ = stream.read(&mut request).unwrap();
                    stream.write_all(response).unwrap();
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(started.elapsed() < Duration::from_secs(4));
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("local HTTP fixture: {error}"),
            }
        }
    });
    let samples = std::cell::RefCell::new(Vec::new());
    let result = blocking_runtime().unwrap().block_on(async {
        // Explicitly bypass system proxies for this private test socket.
        let client = local_fixture_client();
        tokio::time::timeout(
            Duration::from_secs(4),
            download(&client, &format!("http://{address}/test"), &|p| {
                samples.borrow_mut().push(p)
            }),
        )
        .await
        .unwrap()
    });
    worker.join().unwrap();
    (result, samples.into_inner())
}

#[test]
fn local_download_reports_real_progress_and_keeps_unknown_length_indeterminate() {
    let (sized, samples) =
        fetch_fixture(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntest");
    assert_eq!(sized.unwrap(), b"test");
    assert_eq!(samples.last(), Some(&Progress::Downloading(Some(100))));
    let (unknown, samples) = fetch_fixture(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\ntest");
    assert_eq!(unknown.unwrap(), b"test");
    assert!(samples.is_empty());
    let (truncated, _) =
        fetch_fixture(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\ntest");
    assert!(matches!(truncated, Err(UpdateError::Install(_))));
    let (oversize, _) =
        fetch_fixture(b"HTTP/1.1 200 OK\r\nContent-Length: 536870913\r\nConnection: close\r\n\r\n");
    assert!(oversize.unwrap_err().message().contains("larger"));
}

#[cfg(target_os = "macos")]
fn fixture_bundles(root: &Path) -> (PathBuf, PathBuf) {
    let installed = root.join("Installed.app");
    let staged = root.join("Staged.app");
    std::fs::create_dir(&installed).unwrap();
    std::fs::create_dir(&staged).unwrap();
    std::fs::write(installed.join("sentinel"), "old").unwrap();
    std::fs::write(staged.join("sentinel"), "new").unwrap();
    (installed, staged)
}

#[cfg(target_os = "macos")]
#[test]
fn atomic_swap_keeps_the_old_bundle_until_restart() {
    let root = PrivateDir::create(&std::env::temp_dir(), "murmur-swap-test.XXXXXX").unwrap();
    let (installed, staged) = fixture_bundles(root.path());
    let identity = bundle_identity(&installed).unwrap();
    let backup = prepare_swap(&staged, &installed, identity)
        .unwrap()
        .commit()
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(installed.join("sentinel")).unwrap(),
        "new"
    );
    let previous = backup.path().join("Murmur.app");
    assert_eq!(bundle_identity(&previous).unwrap(), identity);
    assert_eq!(
        std::fs::read_to_string(previous.join("sentinel")).unwrap(),
        "old"
    );
    let path = backup.path().to_path_buf();
    drop(backup);
    assert!(!path.exists());
    assert_eq!(
        std::fs::read_to_string(installed.join("sentinel")).unwrap(),
        "new"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn failed_copy_or_changed_destination_leaves_previous_bundle_in_place() {
    let root = PrivateDir::create(&std::env::temp_dir(), "murmur-swap-failure.XXXXXX").unwrap();
    let (installed, staged) = fixture_bundles(root.path());
    let identity = bundle_identity(&installed).unwrap();
    // A failed ditto must not remove the installed bundle.
    assert!(prepare_swap(&root.path().join("missing.app"), &installed, identity).is_err());
    assert_eq!(bundle_identity(&installed).unwrap(), identity);
    let moved = root.path().join("Retained.app");
    std::fs::rename(&installed, &moved).unwrap();
    std::fs::create_dir(&installed).unwrap();
    std::fs::write(installed.join("sentinel"), "changed").unwrap();
    assert!(
        prepare_swap(&staged, &installed, identity)
            .unwrap()
            .commit()
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(installed.join("sentinel")).unwrap(),
        "changed"
    );
    assert_eq!(
        std::fs::read_to_string(moved.join("sentinel")).unwrap(),
        "old"
    );
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 3);
}

#[cfg(target_os = "macos")]
#[test]
fn restart_dispatches_after_releasing_the_flock_and_retains_backup_on_failure() {
    use crate::single_instance::{Error, Instance};
    let root = PrivateDir::create(&std::env::temp_dir(), "murmur-restart-test.XXXXXX").unwrap();
    let (installed, staged) = fixture_bundles(root.path());
    let backup = prepare_swap(&staged, &installed, bundle_identity(&installed).unwrap())
        .unwrap()
        .commit()
        .unwrap();
    let previous = backup.path().join("Murmur.app");
    let lock = root.path().join("lock");
    let instance = Instance::acquire_at(&lock).unwrap();
    assert!(matches!(
        Instance::acquire_at(&lock),
        Err(Error::AlreadyRunning)
    ));
    assert!(!finish_restart_with(
        Some(instance),
        Some(Restart {
            bundle: installed.clone(),
            backup,
        }),
        |bundle| {
            assert_eq!(bundle, installed);
            let new = Instance::acquire_at(&lock).expect("new app can acquire an exclusive lock");
            assert_eq!(
                std::fs::read_to_string(bundle.join("sentinel")).unwrap(),
                "new"
            );
            drop(new);
            Err(UpdateError::Install(
                "synthetic LaunchServices failure".into(),
            ))
        },
    ));
    assert_eq!(
        std::fs::read_to_string(previous.join("sentinel")).unwrap(),
        "old"
    );

    let backup = prepare_swap(&staged, &installed, bundle_identity(&installed).unwrap())
        .unwrap()
        .commit()
        .unwrap();
    let previous = backup.path().to_path_buf();
    let instance = Instance::acquire_at(&lock).unwrap();
    assert!(finish_restart_with(
        Some(instance),
        Some(Restart {
            bundle: installed.clone(),
            backup,
        }),
        |_| {
            let _new = Instance::acquire_at(&lock).unwrap();
            Ok(())
        },
    ));
    assert!(!previous.exists());
}

/// Explicit local test against the public release, downloaded and verified again here using
/// the production pinned key. Never installs into an Applications folder or launches Murmur.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs publicly downloaded latest.json and artifact.tar.gz (MURMUR_UPDATER_TEST_RELEASE_DIR)"]
fn public_signed_release_installs_only_in_disposable_bundle() {
    let fixture = PathBuf::from(std::env::var_os("MURMUR_UPDATER_TEST_RELEASE_DIR").unwrap());
    let manifest = std::fs::read_to_string(fixture.join("latest.json")).unwrap();
    let release = parse_manifest(&manifest, "0.2.0").unwrap().unwrap();
    let bytes = std::fs::read(fixture.join("artifact.tar.gz")).unwrap();
    verify_signature(PUBLIC_KEY, &release.signature, &bytes).unwrap();

    let root = PrivateDir::create(&std::env::temp_dir(), "murmur-release-fixture.XXXXXX").unwrap();
    let scratch = PrivateDir::create(root.path(), "work.XXXXXX").unwrap();
    let bundle = root.path().join("Disposable.app");
    std::fs::create_dir(&bundle).unwrap();
    std::fs::write(bundle.join("old-version"), "disposable").unwrap();
    let archive = scratch.path().join("Murmur.app.tar.gz");
    std::fs::write(&archive, &bytes).unwrap();
    let backup = prepare(
        &archive,
        scratch.path(),
        &bundle,
        bundle_identity(&bundle).unwrap(),
        &release.info.version,
    )
    .unwrap()
    .commit()
    .unwrap();
    let version = std::process::Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", "Print CFBundleShortVersionString"])
        .arg(bundle.join("Contents/Info.plist"))
        .output()
        .unwrap();
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        release.info.version
    );
    assert!(
        std::process::Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&bundle)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(
        std::fs::read_to_string(backup.path().join("Murmur.app/old-version")).unwrap(),
        "disposable"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn exchange_race_preserves_an_unexpected_destination() {
    let root = PrivateDir::create(&std::env::temp_dir(), "murmur-exchange-race.XXXXXX").unwrap();
    let (installed, staged) = fixture_bundles(root.path());
    let prepared = prepare_swap(&staged, &installed, bundle_identity(&installed).unwrap()).unwrap();
    let retained = prepared.backup.path().join("Murmur.app");
    let previous = root.path().join("Moved.app");
    let result = prepared.commit_with(|from, to| {
        std::fs::rename(to, &previous).unwrap();
        std::fs::create_dir(to).unwrap();
        std::fs::write(to.join("sentinel"), "other installer").unwrap();
        exchange(from, to)
    });
    assert!(matches!(result, Err(error) if error.message().contains("both directories were left")));
    assert_eq!(
        std::fs::read_to_string(retained.join("sentinel")).unwrap(),
        "other installer"
    );
    assert_eq!(
        std::fs::read_to_string(previous.join("sentinel")).unwrap(),
        "old"
    );
    assert_eq!(
        std::fs::read_to_string(installed.join("sentinel")).unwrap(),
        "new"
    );
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs publicly downloaded latest.json and artifact.tar.gz (MURMUR_UPDATER_TEST_RELEASE_DIR)"]
fn validly_signed_older_artifact_cannot_install_as_newer_manifest() {
    let fixture = PathBuf::from(std::env::var_os("MURMUR_UPDATER_TEST_RELEASE_DIR").unwrap());
    let manifest = std::fs::read_to_string(fixture.join("latest.json")).unwrap();
    let release = parse_manifest(&manifest, "0.2.0").unwrap().unwrap();
    let bytes = std::fs::read(fixture.join("artifact.tar.gz")).unwrap();
    verify_signature(PUBLIC_KEY, &release.signature, &bytes).unwrap();
    let root = PrivateDir::create(&std::env::temp_dir(), "murmur-stale-release.XXXXXX").unwrap();
    let scratch = PrivateDir::create(root.path(), "work.XXXXXX").unwrap();
    let bundle = root.path().join("Disposable.app");
    std::fs::create_dir(&bundle).unwrap();
    let identity = bundle_identity(&bundle).unwrap();
    let archive = scratch.path().join("Murmur.app.tar.gz");
    std::fs::write(&archive, &bytes).unwrap();
    // An authentic older archive with its valid signature, listed under a newer version.
    let error = prepare(&archive, scratch.path(), &bundle, identity, "999.0.0");
    assert!(matches!(error, Err(error) if error.message().contains("CFBundleShortVersionString")));
    assert_eq!(bundle_identity(&bundle).unwrap(), identity);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
}

#[test]
fn preparation_can_be_cancelled_only_for_the_visible_uncommitted_offer() {
    let mut state = State::default();
    let release = parse_manifest(&manifest("2.0.0"), "1.0.0")
        .unwrap()
        .unwrap();
    state.offer(release.clone());
    let seen = state.revision();
    let (attempt, _) = state.begin_install(seen).unwrap();
    state.prepared(attempt);
    let ready = state.revision();
    state.cancel_preparation(seen, |_| panic!("stale click must not reach discard"));
    state.cancel_preparation(ready, |_| false);
    assert!(matches!(state.status, Status::Ready(_)));
    state.cancel_preparation(ready, |version| version == release.info.version);
    assert_eq!(state.status, Status::Available(release));
}

#[cfg(target_os = "macos")]
#[test]
fn ready_gate_commits_only_on_explicit_quit_and_can_cancel_before_quit() {
    fn staged() -> PendingUpdate {
        PendingUpdate {
            archive: std::fs::File::open("/dev/null").unwrap(),
            signature: String::new(),
            version: "9.9.9".to_owned(),
            bundle: PathBuf::new(),
            original: (0, 0),
        }
    }
    let gate = || RestartGate {
        closed: false,
        explicit_consent: false,
        restart: None,
    };
    let mut normal = gate();
    normal.stage(staged()).unwrap();
    let (item, consent) = normal.finish();
    assert!(item.is_some() && !consent);
    assert!(normal.stage(staged()).is_err());

    let mut explicit = gate();
    explicit.stage(staged()).unwrap();
    assert!(explicit.cancel("wrong-version").is_none());
    assert!(explicit.cancel("9.9.9").is_some());
    explicit.stage(staged()).unwrap();
    explicit.explicit_quit();
    assert!(explicit.cancel("9.9.9").is_none());
    assert!(explicit.stage(staged()).is_err());
    let (item, consent) = explicit.finish();
    assert!(item.is_some() && consent);

    let mut too_early = gate();
    too_early.explicit_quit();
    assert!(too_early.stage(staged()).is_err());
    assert!(!too_early.finish().1);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs publicly downloaded latest.json and artifact.tar.gz (MURMUR_UPDATER_TEST_RELEASE_DIR)"]
fn ready_archive_remains_anonymous_and_applies_only_after_ready_period() {
    use crate::single_instance::{Error, Instance};
    use std::io::{Seek, SeekFrom, Write};
    use std::os::unix::fs::MetadataExt;
    let fixture = PathBuf::from(std::env::var_os("MURMUR_UPDATER_TEST_RELEASE_DIR").unwrap());
    let manifest = std::fs::read_to_string(fixture.join("latest.json")).unwrap();
    let release = parse_manifest(&manifest, "0.2.0").unwrap().unwrap();
    let bytes = std::fs::read(fixture.join("artifact.tar.gz")).unwrap();
    let root =
        PrivateDir::create(&std::env::temp_dir(), "murmur-anonymous-release.XXXXXX").unwrap();
    let (installed, staged) = fixture_bundles(root.path());
    let identity = bundle_identity(&installed).unwrap();
    let lock = root.path().join("instance");
    let owner = Instance::acquire_at(&lock).unwrap();
    let mut ready = PendingUpdate::stage(&release, &bytes, installed.clone(), identity).unwrap();
    assert_eq!(ready.archive.metadata().unwrap().nlink(), 0);
    assert_eq!(bundle_identity(&installed).unwrap(), identity);
    assert_eq!(
        std::fs::read_to_string(installed.join("sentinel")).unwrap(),
        "old"
    );
    // During Ready there is no copied bundle beside the running app. Opening an old helper
    // by its original pathname still observes the old version.
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 3);
    assert_eq!(
        std::fs::read_to_string(installed.join("sentinel")).unwrap(),
        "old"
    );

    // Even direct mutation of the anonymous FD in this test must fail at apply; a different
    // candidate with the same claimed version has no path or persisted stage to substitute.
    ready.archive.seek(SeekFrom::Start(0)).unwrap();
    ready.archive.write_all(b"altered!").unwrap();
    assert!(matches!(ready.apply(), Err(UpdateError::Signature(_))));
    assert_eq!(bundle_identity(&installed).unwrap(), identity);
    let ready = PendingUpdate::stage(&release, &bytes, installed.clone(), identity).unwrap();
    let moved = root.path().join("Replacement.app");
    std::fs::rename(&installed, &moved).unwrap();
    std::fs::rename(&staged, &installed).unwrap();
    assert!(ready.apply().is_err());
    assert_eq!(
        std::fs::read_to_string(installed.join("sentinel")).unwrap(),
        "new"
    );

    std::fs::rename(&installed, &staged).unwrap();
    std::fs::rename(&moved, &installed).unwrap();
    let ready = PendingUpdate::stage(&release, &bytes, installed.clone(), identity).unwrap();
    assert!(matches!(
        Instance::acquire_at(&lock),
        Err(Error::AlreadyRunning)
    ));
    let applied = ready.apply().unwrap();
    // Exchange completed while ownership was still held. Launch only after it releases.
    assert!(matches!(
        Instance::acquire_at(&lock),
        Err(Error::AlreadyRunning)
    ));
    assert!(finish_restart_with(Some(owner), Some(applied), |bundle| {
        let _new = Instance::acquire_at(&lock).unwrap();
        verify_candidate(bundle, &release.info.version)
    }));
}
