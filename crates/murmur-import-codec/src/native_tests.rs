use super::*;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, symlink};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicU64;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        // The decoder refuses all path-component symlinks; macOS's own /var
        // alias can appear in temp_dir(). Resolve only our synthetic test root.
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "murmur-decoder-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(&dir).unwrap();
        Self(dir)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn wav(&self, rate: u32, channels: u16) -> PathBuf {
        let path = self.path("source.wav");
        let frames = rate * 2;
        let bytes = frames * u32::from(channels) * 2;
        let mut file = File::create(&path).unwrap();
        file.write_all(b"RIFF").unwrap();
        file.write_all(&(36 + bytes).to_le_bytes()).unwrap();
        file.write_all(b"WAVEfmt ").unwrap();
        file.write_all(&16_u32.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&channels.to_le_bytes()).unwrap();
        file.write_all(&rate.to_le_bytes()).unwrap();
        file.write_all(&(rate * u32::from(channels) * 2).to_le_bytes())
            .unwrap();
        file.write_all(&(channels * 2).to_le_bytes()).unwrap();
        file.write_all(&16_u16.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&bytes.to_le_bytes()).unwrap();
        // Silence, then tone at source timestamps 0.25...1.75 s. For stereo
        // the right channel is half as loud; both contain the same signal.
        let mut pcm = Vec::with_capacity(bytes as usize);
        for frame in 0..frames {
            let tone = if frame < rate / 4 || frame >= rate * 7 / 4 {
                0
            } else {
                (12_000.0 * (frame as f64 * 440.0 * std::f64::consts::TAU / rate as f64).sin())
                    as i16
            };
            pcm.extend_from_slice(&tone.to_le_bytes());
            if channels == 2 {
                pcm.extend_from_slice(&(tone / 2).to_le_bytes());
            }
        }
        file.write_all(&pcm).unwrap();
        file.sync_all().unwrap();
        path
    }
    fn m4a(&self, source: &Path, codec: &str) -> PathBuf {
        // Apple's preinstalled fixture encoder, no network or audio device.
        // Only these test paths are passed to it.
        let path = self.path(&format!("{codec}.m4a"));
        let output = Command::new("/usr/bin/afconvert")
            .args(["-f", "m4af", "-d", codec])
            .arg(source)
            .arg(&path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{codec} fixture encode failed");
        path
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        // Only this test-created, uniquely named directory.
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn collect(path: &Path) -> Result<Vec<i16>, DecodeError> {
    let mut all = Vec::new();
    let count = decode(path, Limits::default(), &AtomicBool::new(false), |pcm| {
        assert!(pcm.len() <= CHUNK_FRAMES);
        all.extend_from_slice(pcm);
        Ok(())
    })?;
    assert_eq!(count, all.len() as u64);
    Ok(all)
}

fn unchanged(path: &Path, run: impl FnOnce()) {
    let before = fs::read(path).unwrap();
    let stamp_before = stamp(&File::open(path).unwrap()).unwrap();
    run();
    assert_eq!(before, fs::read(path).unwrap());
    assert_eq!(stamp_before, stamp(&File::open(path).unwrap()).unwrap());
}

fn signal_at_expected_time(pcm: &[i16]) {
    assert!(
        pcm.len().abs_diff(32_000) <= 2,
        "wrong frame count: {}",
        pcm.len()
    );
    let peak = |a: usize, b: usize| pcm[a..b].iter().map(|s| s.unsigned_abs()).max().unwrap();
    assert!(peak(500, 3000) < 100, "source leading silence shifted");
    assert!(peak(7000, 26_000) > 2000, "source speech/tone missing");
    assert!(
        peak(29_000, 31_500) < 100,
        "source trailing silence shifted"
    );
    // Measure both audible boundaries (10 ms tolerance, 160 frames).
    // This detects AAC priming shifts of 20--50 ms.
    let onset = pcm.iter().position(|s| s.unsigned_abs() > 1000).unwrap();
    let end = pcm.iter().rposition(|s| s.unsigned_abs() > 1000).unwrap() + 1;
    assert!(onset.abs_diff(4000) <= 160, "onset {onset}");
    assert!(end.abs_diff(28_000) <= 160, "end {end}");
    eprintln!(
        "tone boundaries: onset={onset}, end={end}, frames={}",
        pcm.len()
    );
}

#[test]
fn wav_mono_preserves_samples_and_stereo_resamples_on_the_same_clock() {
    let f = Fixture::new();
    let mono = f.wav(16_000, 1);
    unchanged(&mono, || {
        let pcm = collect(&mono).unwrap();
        signal_at_expected_time(&pcm);
        let data = fs::read(&mono).unwrap();
        let original: Vec<_> = data[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|s| i16::from_le_bytes(*s))
            .collect();
        assert_eq!(pcm, original);
    });
    let stereo = f.wav(48_000, 2);
    unchanged(&stereo, || {
        let pcm = collect(&stereo).unwrap();
        signal_at_expected_time(&pcm);
        // Both channels mixed, not just an arbitrary channel. A separate
        // test below verifies asymmetric channel-only input.
        let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!((7000..=13000).contains(&peak));
    });
}

#[test]
fn actual_aac_and_alac_m4a_keep_the_source_clock_and_source_bytes() {
    let f = Fixture::new();
    let source = f.wav(44_100, 2);
    let aac = f.m4a(&source, "aac");
    let alac = f.m4a(&source, "alac");
    for (kind, path) in [("AAC", aac), ("ALAC", alac)] {
        unchanged(&path, || {
            let pcm = collect(&path).unwrap_or_else(|e| panic!("{kind}: {e:?}"));
            eprintln!("{kind}:");
            signal_at_expected_time(&pcm);
        });
    }
}

#[test]
fn stereo_with_signal_on_only_the_right_channel_is_not_silenced() {
    let f = Fixture::new();
    let path = f.wav(48_000, 2);
    let mut raw = fs::read(&path).unwrap();
    for stereo in raw[44..].as_chunks_mut::<4>().0 {
        stereo[..2].fill(0);
    }
    fs::write(&path, raw).unwrap();
    signal_at_expected_time(&collect(&path).unwrap());
}

#[test]
fn malformed_or_truncated_containers_are_never_reported_as_success() {
    let f = Fixture::new();
    let path = f.path("bad.wav");
    fs::write(&path, b"not audio data at all").unwrap();
    assert!(collect(&path).is_err());
    let wav = f.wav(16_000, 1);
    let mut raw = fs::read(&wav).unwrap();
    raw.truncate(raw.len() - 2);
    fs::write(&path, &raw).unwrap();
    assert_eq!(collect(&path), Err(DecodeError::InvalidLength));

    // Even if someone adjusts RIFF's outer length after truncating, the data
    // chunk still cannot claim samples beyond the actual file.
    let size = (raw.len() as u32 - 8).to_le_bytes();
    raw[4..8].copy_from_slice(&size);
    fs::write(&path, &raw).unwrap();
    assert_eq!(collect(&path), Err(DecodeError::InvalidLength));

    // RIFF is still structurally valid, including the padding byte, but
    // the data length claims half a 16-bit sample at the end.
    let mut partial = fs::read(&wav).unwrap();
    let bytes = (partial.len() as u32 - 44 - 1).to_le_bytes();
    partial[40..44].copy_from_slice(&bytes);
    fs::write(&path, partial).unwrap();
    assert_eq!(collect(&path), Err(DecodeError::InvalidLength));

    let clean = f.wav(44_100, 1);
    let m4a = f.m4a(&clean, "aac");
    let mut raw = fs::read(&m4a).unwrap();
    raw.truncate(raw.len() - 37);
    let path = f.path("bad.m4a");
    fs::write(&path, raw).unwrap();
    assert!(collect(&path).is_err());
}

#[test]
fn non_regular_paths_and_symlinks_are_refused_even_in_parent_components() {
    let f = Fixture::new();
    let wav = f.wav(16_000, 1);
    let alias = f.path("alias.wav");
    symlink(&wav, &alias).unwrap();
    assert_eq!(collect(&alias), Err(DecodeError::NotLocalFile));
    let dir = f.path("child");
    fs::create_dir(&dir).unwrap();
    let child = dir.join("copied.wav");
    fs::copy(&wav, &child).unwrap();
    let link = f.path("link");
    symlink(&dir, &link).unwrap();
    assert_eq!(
        collect(&link.join("copied.wav")),
        Err(DecodeError::NotLocalFile)
    );
    assert_eq!(collect(&dir), Err(DecodeError::NotLocalFile));
    let fifo = f.path("fifo.wav");
    let cpath = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: NUL-terminated path to a fresh fixture, private permissions.
    assert_eq!(unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) }, 0);
    assert_eq!(collect(&fifo), Err(DecodeError::NotLocalFile));
    assert_eq!(
        collect(Path::new("relative.wav")),
        Err(DecodeError::NotLocalFile)
    );
}

#[test]
fn limits_cancel_timeout_and_sink_failure_do_not_publish_success() {
    let f = Fixture::new();
    let path = f.wav(16_000, 1);
    let mut calls = 0;
    let cancelled = AtomicBool::new(false);
    let mut sink = |_: &[i16]| {
        calls += 1;
        Ok(())
    };
    for limits in [
        Limits {
            bytes: 16,
            ..Limits::default()
        },
        Limits {
            frames: 31_000,
            ..Limits::default()
        },
    ] {
        assert_eq!(
            decode(&path, limits, &cancelled, &mut sink),
            Err(DecodeError::Limit)
        );
    }
    assert_eq!(
        decode(
            &path,
            Limits {
                time: Duration::ZERO,
                ..Limits::default()
            },
            &cancelled,
            &mut sink
        ),
        Err(DecodeError::Timeout)
    );
    cancelled.store(true, Ordering::Release);
    assert_eq!(
        decode(&path, Limits::default(), &cancelled, &mut sink),
        Err(DecodeError::Cancelled)
    );
    assert_eq!(calls, 0);
    cancelled.store(false, Ordering::Release);
    assert_eq!(
        decode(&path, Limits::default(), &cancelled, |_| {
            cancelled.store(true, Ordering::Release);
            Ok(())
        }),
        Err(DecodeError::Cancelled)
    );
    assert_eq!(
        decode(&path, Limits::default(), &AtomicBool::new(false), |_| Err(
            DecodeError::Sink
        )),
        Err(DecodeError::Sink)
    );
    assert_eq!(
        decode(
            &path,
            Limits {
                frames: 32_000,
                ..Limits::default()
            },
            &AtomicBool::new(false),
            |_| Ok(())
        ),
        Ok(32_000)
    );
}

#[test]
fn same_inode_modified_midstream_is_not_accepted() {
    let f = Fixture::new();
    let path = f.wav(16_000, 1);
    let result = decode(&path, Limits::default(), &AtomicBool::new(false), |_| {
        // A deliberate concurrent writer in the TEST, never the decoder.
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&[0, 0]).unwrap();
        file.sync_all().unwrap();
        Ok(())
    });
    assert_eq!(result, Err(DecodeError::Changed));

    let path = f.wav(16_000, 1);
    let result = decode(&path, Limits::default(), &AtomicBool::new(false), |_| {
        use std::os::unix::fs::FileExt;
        let file = OpenOptions::new().write(true).open(&path).unwrap();
        file.write_all_at(&[1, 2], 100).unwrap();
        file.sync_all().unwrap();
        Ok(())
    });
    assert_eq!(result, Err(DecodeError::Changed));
}

#[test]
fn io_policy_restored_on_success_and_failure_and_timeout_is_deterministic() {
    let f = Fixture::new();
    let path = f.wav(16_000, 1);
    // SAFETY: documented SDK I/O policy selectors, thread-local query.
    let before = unsafe { getiopolicy_np(MATERIALIZE_DATALESS, SCOPE_THREAD) };
    collect(&path).unwrap();
    // SAFETY: same query, native handles have been disposed.
    assert_eq!(
        unsafe { getiopolicy_np(MATERIALIZE_DATALESS, SCOPE_THREAD) },
        before
    );
    let result = decode(&path, Limits::default(), &AtomicBool::new(false), |_| {
        Err(DecodeError::Sink)
    });
    assert_eq!(result, Err(DecodeError::Sink));
    // SAFETY: policy on error is restored by the same guard.
    assert_eq!(
        unsafe { getiopolicy_np(MATERIALIZE_DATALESS, SCOPE_THREAD) },
        before
    );

    // Test the shared loop/callback deadline gate without relying on scheduler
    // sleep tolerances or starting a native operation after the deadline.
    let _policy = NoMaterialization::enter().unwrap();
    let (file, before) = open_local(&path, MAX_INPUT_BYTES).unwrap();
    let cancelled = AtomicBool::new(false);
    let input = Input {
        file,
        before,
        cancelled: &cancelled,
        started: Instant::now().checked_sub(Duration::from_secs(2)).unwrap(),
        time: Duration::from_secs(1),
        bytes_read: Mutex::new(0),
        failed: Mutex::new(None),
    };
    assert_eq!(input.check(), Err(DecodeError::Timeout));
    assert_eq!(input.probe::<12>(0), Err(DecodeError::Timeout));
}

#[test]
fn selected_inode_is_pinned_across_confirmation_without_reading_contents() {
    let f = Fixture::new();
    let path = f.wav(16_000, 1);
    let chosen = inspect(&path).unwrap();
    let moved = f.path("old.wav");
    fs::rename(&path, &moved).unwrap();
    let replacement = f.wav(16_000, 1);
    assert_eq!(replacement, path);
    let mut chunks = 0;
    assert_eq!(
        decode_selected(&chosen, Limits::default(), &AtomicBool::new(false), |_| {
            chunks += 1;
            Ok(())
        }),
        Err(DecodeError::Changed)
    );
    assert_eq!(chunks, 0);
}
