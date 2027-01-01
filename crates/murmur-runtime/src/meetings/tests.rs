//! Coordinator tests: the states, the scan, retention, the Markdown and the deletes. No device is
//! opened and no model is loaded by the tests that run by default: the capture adapters and the
//! inference thread are covered by their own tests. The one opt-in run that does load models is
//! `a_synthetic_two_source_meeting_becomes_a_labeled_transcript`, which drives the real engine over
//! synthetic tracks (`#[ignore]`, see its doc comment).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Instant;

use murmur_core::Language;
use murmur_core::meetings::{
    self, ErrorCode, Generation, MeetingId, RecordState, Source, State, Warning,
};

use super::*;
use crate::adapters::store::{Store, TranscriptRow, TranscriptStatus};
use crate::meeting_scratch::{Manifest, Scratch, TrackInfo};

pub(super) fn temp_root(name: &str) -> PathBuf {
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let root = std::env::temp_dir().join(format!("murmur-meetings-{name}-{unique}"));
    std::fs::create_dir_all(&root).expect("the scratch root is created");
    root
}

/// A coordinator with no `App` (so no host, no settings and no devices) and an in-memory store.
pub(super) fn coordinator(root: &Path, supported: bool) -> (Arc<Meetings>, Arc<Store>) {
    let store = Arc::new(Store::open_in_memory().expect("the store opens"));
    let meetings = Meetings::with_support(
        Weak::new(),
        root.join("meetings"),
        Arc::clone(&store),
        supported,
    );
    (meetings, store)
}

/// A manifest whose two tracks hold `frames` of sound, as a sealed capture would.
fn manifest(id: &str, started_at_ms: i64, frames: u64) -> Manifest {
    let mut manifest = Manifest::new(
        id.to_owned(),
        started_at_ms,
        Language::En,
        "test-model".into(),
    );
    let tracks: Vec<TrackInfo> = Source::ALL
        .iter()
        .map(|source| TrackInfo {
            source: *source,
            frames,
            trim_frames: 0,
            first_host_ns: 1_000,
            last_host_ns: 1_000 + frames * 62_500,
            drift_ms: 0,
            gaps: Vec::new(),
        })
        .collect();
    manifest.tracks = tracks;
    manifest.ended_at_ms = started_at_ms + 60_000;
    manifest.state = DraftState::Interrupted;
    manifest
}

pub(super) fn draft(scratch: &Scratch, id: &str, started_at_ms: i64, frames: u64) -> Manifest {
    let manifest = manifest(id, started_at_ms, frames);
    scratch
        .create(&manifest)
        .expect("the draft folder is created");
    manifest
}

fn finished_row_for(manifest: &Manifest) -> MeetingRow {
    finished_row(manifest, RecordState::Ready, &[], None)
}

fn turn(source: Source, start_frame: u64, end_frame: u64, text: &str) -> TurnRow {
    TurnRow {
        ordinal: meetings::TurnId(0),
        source,
        start_frame,
        end_frame,
        text: text.to_owned(),
    }
}

#[test]
fn the_experiment_off_touches_nothing() {
    let root = temp_root("off");
    let (meetings, store) = coordinator(&root, true);
    let snapshot = meetings.snapshot();
    assert!(!snapshot.enabled, "meetings start off");
    assert_eq!(snapshot.state, State::Off);
    assert!(snapshot.records.is_empty());
    assert!(store.list_meetings(50).expect("the list reads").is_empty());
    // Nothing of the feature ran: no start, no scan, no record.
    meetings.start();
    meetings.scan();
    meetings.stop();
    assert_eq!(meetings.snapshot().state, State::Off);
    assert!(
        !root.join("meetings").exists(),
        "no folder appears while the feature is off"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn enabling_on_a_machine_without_a_tap_says_why_and_stays_off() {
    let root = temp_root("unsupported");
    let (meetings, _store) = coordinator(&root, false);
    meetings.set_enabled(true);
    let snapshot = meetings.snapshot();
    assert!(snapshot.enabled);
    assert!(!snapshot.supported);
    assert_eq!(snapshot.state, State::Off, "no state the user cannot reach");
    assert_eq!(snapshot.notice, Some(Notice::SystemAudioUnavailable));
    meetings.start();
    assert_eq!(
        meetings.snapshot().state,
        State::Off,
        "a start on an unsupported machine changes nothing"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn enabling_starts_idle_and_disabling_clears_the_screen() {
    let root = temp_root("enable");
    let (meetings, _store) = coordinator(&root, true);
    meetings.set_enabled(true);
    let snapshot = meetings.snapshot();
    assert!(snapshot.enabled);
    assert_eq!(snapshot.state, State::Idle);
    assert!(snapshot.notice.is_none());
    meetings.set_enabled(false);
    let snapshot = meetings.snapshot();
    assert_eq!(snapshot.state, State::Off);
    assert!(snapshot.records.is_empty());
    assert_eq!(snapshot.notice, None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_draft_left_by_a_crash_becomes_one_interrupted_record() {
    let root = temp_root("recovery");
    let (_meetings, store) = coordinator(&root, true);
    let scratch = Scratch::new(root.join("meetings"));
    let manifest = draft(&scratch, &uuid::Uuid::new_v4().to_string(), 1_000, 32_000);
    let now = 2_000;
    scan_drafts(&store, &scratch, now);
    let rows = store.list_meetings(50).expect("the list reads");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, RecordState::Interrupted);
    assert_eq!(rows[0].turns, 0, "a draft holds no transcript");
    assert_eq!(rows[0].error, Some(ErrorCode::Shutdown));
    assert_eq!(rows[0].id, manifest.id);
    // Idempotent: a second scan does not duplicate the record.
    scan_drafts(&store, &scratch, now);
    assert_eq!(store.list_meetings(50).expect("the list reads").len(), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn audio_past_its_retention_loses_the_record_and_the_folder() {
    let root = temp_root("audio-retention");
    let (_meetings, store) = coordinator(&root, true);
    let scratch = Scratch::new(root.join("meetings"));
    let started = 1_000;
    let manifest = draft(&scratch, &uuid::Uuid::new_v4().to_string(), started, 32_000);
    let retention = i64::try_from(meetings::AUDIO_RETENTION_MS).expect("fits");
    // One millisecond past the audio retention.
    scan_drafts(&store, &scratch, manifest.ended_at_ms + retention + 1);
    assert!(
        store.list_meetings(50).expect("the list reads").is_empty(),
        "an expired draft cannot be retried, so it is not offered"
    );
    assert!(
        !root.join("meetings").join(&manifest.id).exists(),
        "its audio went with it"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn transcript_retention_never_touches_dictation_history() {
    let root = temp_root("transcript-retention");
    let (_meetings, store) = coordinator(&root, true);
    let scratch = Scratch::new(root.join("meetings"));
    let old = 1_000;
    let manifest = draft(&scratch, &uuid::Uuid::new_v4().to_string(), old, 32_000);
    store
        .insert_meeting(
            &finished_row_for(&manifest),
            &[turn(Source::Microphone, 0, 1_600, "hello")],
        )
        .expect("the meeting is stored");
    store
        .insert(&TranscriptRow {
            id: uuid::Uuid::new_v4().to_string(),
            created_at_ms: old,
            status: TranscriptStatus::Ok,
            text: Some("a dictation".to_owned()),
            raw_text: None,
            language: Some(Language::En),
            duration_ms: 1_000,
            latin_words: 2,
            cjk_chars: 0,
            model_id: None,
            latency_ms: None,
            asr_ms: None,
            audio_path: None,
            error: None,
            refine_kind: None,
            refine_status: None,
            pre_refine_text: None,
            refine_model_id: None,
            refine_ms: None,
        })
        .expect("the dictation is stored");
    let retention = i64::try_from(meetings::TRANSCRIPT_RETENTION_MS).expect("fits");
    scan_drafts(&store, &scratch, old + retention + 1);
    assert!(
        store.list_meetings(50).expect("the list reads").is_empty(),
        "the meeting transcript expired"
    );
    assert!(
        !store.list("", 10, 0).expect("the history reads").is_empty(),
        "dictation history keeps its own retention"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_committed_record_needs_no_audio_left_on_disk() {
    let root = temp_root("debris");
    let (_meetings, store) = coordinator(&root, true);
    let scratch = Scratch::new(root.join("meetings"));
    let manifest = draft(&scratch, &uuid::Uuid::new_v4().to_string(), 1_000, 32_000);
    store
        .insert_meeting(&finished_row_for(&manifest), &[])
        .expect("the meeting is stored");
    scan_drafts(&store, &scratch, 2_000);
    assert!(
        !root.join("meetings").join(&manifest.id).exists(),
        "a folder next to a committed record is debris"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_retry_check_names_the_part_that_fails() {
    let root = temp_root("retry");
    let (meetings, store) = coordinator(&root, true);
    let scratch = Scratch::new(root.join("meetings"));
    let mut manifest = manifest(
        &uuid::Uuid::new_v4().to_string(),
        wall_now_ms() - 60_000,
        32_000,
    );
    manifest.ended_at_ms = wall_now_ms();
    scratch
        .create(&manifest)
        .expect("the draft folder is created");
    // A track file with sound: the audio is still on disk for a retry.
    std::fs::write(
        scratch.track_path(&manifest.id, Source::Microphone),
        vec![0_u8; 64],
    )
    .expect("the track file writes");
    let row = draft_row(&manifest, Some(ErrorCode::AsrTimeout));
    store
        .insert_meeting(&row, &[])
        .expect("the draft is stored");
    let check = meetings.retry_check(&manifest.id);
    assert!(check.audio_present, "the audio is still there");
    assert!(!check.audio_expired);
    // No `App` in this test, so no installed model.
    assert!(check.model_missing);
    assert!(!check.retryable, "a retry without a model would fail");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_markdown_orders_the_turns_and_labels_their_source() {
    let root = temp_root("markdown");
    let (meetings, store) = coordinator(&root, true);
    let manifest = manifest(&uuid::Uuid::new_v4().to_string(), wall_now_ms(), 160_000);
    let turns = vec![
        turn(Source::MacAudio, 80_000, 112_000, "the remote side"),
        TurnRow {
            ordinal: meetings::TurnId(1),
            ..turn(Source::Microphone, 0, 32_000, "the local side")
        },
    ];
    store
        .insert_meeting(&finished_row_for(&manifest), &turns)
        .expect("the meeting is stored");
    let english = meetings
        .markdown(&manifest.id, false)
        .expect("the markdown builds");
    let local = english
        .find("the local side")
        .expect("the local turn is there");
    let remote = english
        .find("the remote side")
        .expect("the remote turn is there");
    assert!(local < remote, "the turns follow the clock, not the source");
    assert!(
        english.contains("[0:00]"),
        "each turn carries its timestamp"
    );
    assert!(english.contains("[0:05]"));
    assert!(
        english.contains("You / Microphone"),
        "the source is labelled"
    );
    assert!(english.contains("Other side / Mac audio"));
    let japanese = meetings
        .markdown(&manifest.id, true)
        .expect("the markdown builds");
    assert!(japanese.contains("自分 / マイク"));
    assert!(japanese.contains("相手側 / Mac の出力音"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn deleting_a_record_removes_its_transcript_and_its_audio() {
    let root = temp_root("delete");
    let (meetings, store) = coordinator(&root, true);
    let scratch = Scratch::new(root.join("meetings"));
    let manifest = draft(&scratch, &uuid::Uuid::new_v4().to_string(), 1_000, 32_000);
    store
        .insert_meeting(
            &finished_row_for(&manifest),
            &[turn(Source::Microphone, 0, 1_600, "delete me")],
        )
        .expect("the meeting is stored");
    meetings.select(Some(manifest.id.clone()));
    meetings.reload_records();
    assert_eq!(
        meetings.snapshot().selected.as_deref(),
        Some(manifest.id.as_str())
    );
    meetings.delete(&manifest.id);
    assert!(
        store
            .meeting(&manifest.id)
            .expect("the read works")
            .is_none()
    );
    assert!(
        store
            .meeting_turns(&manifest.id)
            .expect("the read works")
            .is_empty()
    );
    assert!(!root.join("meetings").join(&manifest.id).exists());
    let snapshot = meetings.snapshot();
    assert_eq!(snapshot.notice, Some(Notice::Deleted));
    assert_eq!(snapshot.selected, None, "the screen falls back to the list");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_failed_start_returns_to_idle_and_discards_the_folder() {
    let root = temp_root("failed-start");
    let (meetings, _store) = coordinator(&root, true);
    // Enabled, so the machine is in Idle and a start is allowed.
    meetings.set_enabled(true);
    let scratch = Scratch::new(root.join("meetings"));
    let id = uuid::Uuid::new_v4().to_string();
    let manifest = draft(&scratch, &id, 1_000, 0);
    {
        let mut inner = meetings.lock();
        let generation = inner.machine.generation();
        inner
            .machine
            .step(
                generation,
                meetings::Event::Start {
                    id: MeetingId(1),
                    now_ms: 1_000,
                },
            )
            .expect("a start from idle is allowed");
        assert_eq!(inner.machine.state(), State::Starting);
        inner.started_at_epoch_ms = manifest.started_at_ms;
    }
    let generation = meetings.lock().machine.generation();
    meetings.fail_start(&id, generation, ErrorCode::MicrophoneDenied);
    let snapshot = meetings.snapshot();
    assert_eq!(snapshot.state, State::Idle);
    assert_eq!(snapshot.notice, Some(Notice::MicrophoneDenied));
    assert!(
        !root.join("meetings").join(&id).exists(),
        "a start that never captured both sources keeps nothing"
    );
    assert!(snapshot.records.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_seal_without_sound_keeps_no_record() {
    let root = temp_root("empty-seal");
    let (_meetings, store) = coordinator(&root, true);
    let scratch = Scratch::new(root.join("meetings"));
    let id = uuid::Uuid::new_v4().to_string();
    let manifest = draft(&scratch, &id, 1_000, 0);
    // Both streams gone before either opened: the seal has nothing to add up.
    let session = Session {
        id: id.clone(),
        mic: None,
        mic_control: MicControl::default(),
        pause: Default::default(),
        mac: None,
        manifest,
        lease: None,
        started_at: Instant::now(),
        ticking: Arc::new(AtomicBool::new(false)),
        ticker: None,
        preview: None,
    };
    let outcome = seal_session(&scratch, session, None);
    assert!(matches!(outcome, FinishOutcome::Empty));
    assert!(
        store.list_meetings(50).expect("the list reads").is_empty(),
        "an empty capture is not a record"
    );
    let written = scratch
        .read(&id)
        .expect("the manifest stays for the reason");
    assert_eq!(written.state, DraftState::Interrupted);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn live_status_is_private_and_a_stale_menu_cannot_stop_a_new_recording() {
    let root = temp_root("tray-clock");
    let (owner, _) = coordinator(&root, true);
    assert_eq!(owner.activity(), None);
    owner.set_enabled(true);
    let id = uuid::Uuid::new_v4().to_string();
    let manifest = draft(&owner.scratch, &id, 1_000, 0);
    let old = owner.lock().machine.generation();
    owner
        .lock()
        .machine
        .step(
            old,
            meetings::Event::Start {
                id: MeetingId(1),
                now_ms: 1_000,
            },
        )
        .unwrap();
    let current = owner.lock().machine.generation();
    assert_eq!(owner.activity(), Some(Activity::Opening));
    assert!(owner.audio_work_active());
    owner.stop_recording(current);
    assert_eq!(owner.activity(), Some(Activity::Opening));
    {
        let mut inner = owner.lock();
        for source in Source::ALL {
            inner
                .machine
                .step(current, meetings::Event::SourceReady { source })
                .unwrap();
        }
        inner.session = Some(Session {
            id,
            mic: None,
            mic_control: MicControl::default(),
            pause: Default::default(),
            mac: None,
            manifest,
            lease: None,
            started_at: Instant::now() - Duration::from_secs(12),
            ticking: Arc::default(),
            ticker: None,
            preview: None,
        });
    }
    owner.stop_recording(old);
    assert!(matches!(owner.activity(), Some(Activity::Recording {
        generation, elapsed_secs: 12.., lost: None, ..
    }) if generation == current));
    owner
        .lock()
        .machine
        .step(
            current,
            meetings::Event::SourceLost {
                source: Source::MacAudio,
                at_ms: 12_000,
            },
        )
        .unwrap();
    assert!(matches!(
        owner.activity(),
        Some(Activity::Recording {
            lost: Some(Source::MacAudio),
            ..
        })
    ));
    // Seal inline for a deterministic test: no device, no model and no work left running.
    owner.stop_if(None, true, Some(current));
    assert_eq!(owner.activity(), None);
    owner.set_enabled(false);
    assert_eq!(owner.activity(), None);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn stop_fences_pending_mic_owner_without_waiting_for_device_open() {
    let root = temp_root("open-fence");
    let (owner, _) = coordinator(&root, true);
    owner.set_enabled(true);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_mac = Arc::new(AtomicBool::new(false));
    let generation = {
        let mut inner = owner.lock();
        let old = inner.machine.generation();
        inner
            .machine
            .step(
                old,
                meetings::Event::Start {
                    id: MeetingId(1),
                    now_ms: 1_000,
                },
            )
            .unwrap();
        let generation = inner.machine.generation();
        inner.opening_mic = Some((generation, Arc::clone(&stop)));
        inner.opening_mac = Some((generation, Arc::clone(&stop_mac)));
        generation
    };
    // An old startup error must not fence the newer pending owner.
    owner.fail_start(
        &uuid::Uuid::new_v4().to_string(),
        Generation(generation.0.wrapping_sub(1)),
        ErrorCode::Shutdown,
    );
    assert!(!stop.load(Ordering::Acquire));
    assert!(!stop_mac.load(Ordering::Acquire));
    owner.stop();
    assert!(stop.load(Ordering::Acquire));
    assert!(stop_mac.load(Ordering::Acquire));
    assert!(owner.lock().opening_mic.is_none());
    assert!(owner.lock().opening_mac.is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn unacknowledged_mic_closure_persists_usable_capture_as_interrupted_draft() {
    use crate::adapters::audio::MeetingMicStop;
    let root = temp_root("unacknowledged-close");
    let scratch = Scratch::new(root.join("meetings"));
    let id = uuid::Uuid::new_v4().to_string();
    let manifest = draft(&scratch, &id, wall_now_ms(), 0);
    write_track(&scratch, &id, Source::Microphone, &[123; 160]);
    let mic = MeetingMicStop {
        closed: false,
        stats: TrackStats {
            frames: 160,
            first_host_ns: 1_000_000_000,
            last_host_ns: 1_010_000_000,
            error: Some("owner did not acknowledge".into()),
            ..TrackStats::empty()
        },
    };
    let outcome = finish_sealed_tracks(&scratch, manifest, Some(mic), TrackStats::empty(), None);
    assert!(matches!(
        outcome,
        FinishOutcome::Draft {
            code: ErrorCode::SourceLost,
            ..
        }
    ));
    let saved = scratch.read(&id).unwrap();
    assert_eq!(saved.state, DraftState::Interrupted);
    assert_eq!(
        saved.stop_reason.as_deref(),
        Some(ErrorCode::SourceLost.code())
    );
    assert!(saved.usable());
    assert_eq!(saved.track(Source::Microphone).frames, 160);
    assert!(saved.warnings.iter().any(|warning| matches!(
        warning,
        Warning::SourceLost {
            source: Source::Microphone,
            ..
        }
    )));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn unacknowledged_mac_closure_persists_usable_prefix_as_interrupted_draft() {
    let root = temp_root("unacknowledged-mac-close");
    let scratch = Scratch::new(root.join("meetings"));
    let id = uuid::Uuid::new_v4().to_string();
    let manifest = draft(&scratch, &id, wall_now_ms(), 0);
    write_track(&scratch, &id, Source::MacAudio, &[123; 160]);
    let mut reason = None;
    let stats = mac_seal_stats(
        SystemAudioStop {
            closed: false,
            stats: TrackStats {
                frames: 160,
                first_host_ns: 1_000_000_000,
                last_host_ns: 1_010_000_000,
                ..TrackStats::empty()
            },
        },
        &mut reason,
    );
    let outcome = finish_sealed_tracks(&scratch, manifest, None, stats, reason);
    assert!(matches!(
        outcome,
        FinishOutcome::Draft {
            code: ErrorCode::SourceLost,
            ..
        }
    ));
    let saved = scratch.read(&id).unwrap();
    assert_eq!(saved.state, DraftState::Interrupted);
    assert_eq!(
        saved.stop_reason.as_deref(),
        Some(ErrorCode::SourceLost.code())
    );
    assert!(saved.usable());
    assert_eq!(saved.track(Source::MacAudio).frames, 160);
    assert!(saved.warnings.iter().any(|warning| matches!(
        warning,
        Warning::SourceLost {
            source: Source::MacAudio,
            ..
        }
    )));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn stopping_when_nothing_runs_changes_nothing() {
    let root = temp_root("stop-idle");
    let (meetings, _store) = coordinator(&root, true);
    meetings.stop();
    assert_eq!(meetings.snapshot().state, State::Off);
    meetings.set_enabled(true);
    meetings.stop();
    let snapshot = meetings.snapshot();
    assert_eq!(snapshot.state, State::Idle);
    assert_eq!(snapshot.notice, None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_warnings_name_the_source_that_captured_nothing() {
    let mut manifest = manifest(&uuid::Uuid::new_v4().to_string(), 1_000, 32_000);
    for track in &mut manifest.tracks {
        if track.source == Source::MacAudio {
            track.frames = 0;
            track.trim_frames = 0;
        }
    }
    let warnings = manifest_warnings(&manifest);
    assert_eq!(
        warnings,
        vec![Warning::SourceMissing {
            source: Source::MacAudio
        }]
    );
    let row = draft_row(&manifest, Some(ErrorCode::Shutdown));
    assert_eq!(row.state, RecordState::Interrupted);
    assert_eq!(row.duration_ms, meetings::ms_at_frame(32_000));
    let summary = summary(&row);
    assert_eq!(summary.id, manifest.id);
    assert_eq!(summary.turns, 0);
}

#[test]
fn one_stale_capture_never_moves_a_newer_state() {
    let root = temp_root("fence");
    let (meetings, _store) = coordinator(&root, true);
    meetings.set_enabled(true);
    // A completion from a generation the machine never reached changes nothing.
    meetings.committed(
        "00000000-0000-0000-0000-000000000000",
        RecordState::Ready,
        Generation(9),
    );
    let snapshot = meetings.snapshot();
    assert_eq!(snapshot.state, State::Idle);
    assert!(snapshot.records.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

/// The models the end-to-end run loads: `MURMUR_TEST_MODELS`, else the dev cache.
pub(super) fn models_dir() -> PathBuf {
    std::env::var("MURMUR_TEST_MODELS")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").expect("HOME is set")).join(".murmur-dev-models")
        })
}

/// A 16 kHz mono s16 fixture, as the samples a track holds.
pub(super) fn fixture(name: &str) -> Vec<i16> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name);
    let mut reader = hound::WavReader::open(&path).expect("the fixture opens");
    assert_eq!(reader.spec().sample_rate, 16_000);
    assert_eq!(reader.spec().channels, 1);
    reader
        .samples::<i16>()
        .map(|sample| sample.expect("the fixture reads"))
        .collect()
}

/// Writes raw frames the way the capture does: 16 kHz mono s16le, no header.
pub(super) fn write_track(scratch: &Scratch, id: &str, source: Source, samples: &[i16]) {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(scratch.track_path(id, source), bytes).expect("the track is written");
}

#[test]
fn segmented_processing_admits_only_each_durable_file_and_preserves_export_clock() {
    use crate::meeting_scratch::{SCRATCH_SEGMENT_SCHEMA_VERSION, SegmentInfo};
    use murmur_core::meetings::SubtitleFormat;
    use murmur_core::{
        catalog,
        ports::{ModelSpec, RawTranscript},
    };

    let root = temp_root("segments-processing");
    let (owner, store) = coordinator(&root, true);
    let scratch = Scratch::new(root.join("meetings"));
    let id = uuid::Uuid::new_v4().to_string();
    let mut manifest = Manifest::new(
        id.clone(),
        wall_now_ms(),
        Language::En,
        catalog::DEFAULT_EN_MODEL.into(),
    );
    manifest.set_track(TrackInfo {
        source: Source::Microphone,
        frames: 32_000,
        trim_frames: 0,
        first_host_ns: 1_000_000_000,
        last_host_ns: 3_000_000_000,
        drift_ms: 0,
        gaps: Vec::new(),
    });
    manifest.set_track(TrackInfo {
        source: Source::MacAudio,
        frames: 64_000,
        trim_frames: 0,
        first_host_ns: 2_000_000_000,
        last_host_ns: 6_000_000_000,
        drift_ms: 0,
        gaps: Vec::new(),
    });
    assert!(manifest.checkpoint_origin());
    manifest.align();
    for source in Source::ALL {
        manifest.finalize_initial_count(source);
    }
    // Local microphone is excluded between 1s and 5s, while system output continues.
    // The resumed mic uses absolute session frame 80,000, not concatenated frame 16,000.
    manifest.schema_version = SCRATCH_SEGMENT_SCHEMA_VERSION;
    manifest.later_segments.push(SegmentInfo {
        index: 1,
        offset_frames: 80_000,
        track: TrackInfo {
            source: Source::Microphone,
            frames: 16_000,
            trim_frames: 0,
            first_host_ns: 7_000_000_000,
            last_host_ns: 8_000_000_000,
            drift_ms: 0,
            gaps: vec![(160, 320)],
        },
    });
    assert!(manifest.mark(7_500_000_000));
    manifest.state = DraftState::Sealed;
    scratch.create(&manifest).unwrap();

    // Negative sentinel stands for excluded/pre-roll/undurable audio. It must not
    // reach the recognizer. Distinct admitted values identify separate source files.
    let mut initial_mic = vec![-5_000_i16; 16_000];
    initial_mic.extend(vec![1_000; 16_000]);
    initial_mic.extend(vec![-5_000; 160]);
    write_track(&scratch, &id, Source::Microphone, &initial_mic);
    write_track(&scratch, &id, Source::MacAudio, &vec![2_000; 64_000]);
    let mut later_mic = vec![3_000_i16; 16_000];
    later_mic[160..320].fill(0);
    later_mic.extend(vec![-5_000; 160]);
    let later_bytes: Vec<u8> = later_mic
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect();
    std::fs::write(
        scratch.segment_path(&id, Source::Microphone, 1).unwrap(),
        later_bytes,
    )
    .unwrap();
    std::fs::write(
        scratch.segment_path(&id, Source::Microphone, 2).unwrap(),
        [(-5_000_i16).to_le_bytes(); 2].concat(),
    )
    .unwrap();

    let spec = |id| ModelSpec {
        entry: catalog::find(id).unwrap(),
        path: root.join(id), // No model is opened by this deterministic recognizer.
    };
    let pipeline = Pipeline {
        language: Language::En,
        model: spec(catalog::DEFAULT_EN_MODEL),
        vad: spec(catalog::VAD_MODEL),
        vocabulary: Arc::from(Vec::new()),
        dictionary: Vec::new(),
        apply_dictionary: false,
        remove_fillers: false,
        final_punctuation: false,
    };
    let saved = scratch.read(&id).unwrap();
    assert_eq!(saved.marker_offsets_ms(), [5_500]);
    assert_eq!(saved.duration_frames(), 96_000);
    let expected = [
        vec![1_000_i16; 16_000],
        later_mic[..16_000].to_vec(),
        vec![2_000; 64_000],
    ];
    let mut seen = 0;
    let outcome = process_windows(
        &scratch,
        &saved,
        &pipeline,
        &CancelToken::new(),
        None,
        |request| {
            let expected_pcm = expected[seen]
                .iter()
                .map(|sample| f32::from(*sample) / 32768.0)
                .collect::<Vec<_>>();
            assert_eq!(
                request.pcm, expected_pcm,
                "exact admitted audio, one bounded file per request"
            );
            seen += 1;
            Ok(Some(MeetingWindowText {
                raw: RawTranscript {
                    text: "synthetic".into(),
                    languages: vec![],
                },
                span: 0..request.pcm.len(),
            }))
        },
    );
    assert_eq!(seen, 3);
    let ProcessOutcome::Turned(rows) = outcome else {
        panic!("segmented pass did not return turns")
    };
    // The same original files as a genuine v1 manifest with the new fields
    // absent: its exact requests and initial turn offsets must be unchanged.
    let mut legacy_json = serde_json::to_value(&saved).unwrap();
    let fields = legacy_json.as_object_mut().unwrap();
    fields.remove("audio_origin_ns");
    fields.remove("initial_counts_final");
    fields.remove("later_segments");
    fields.insert("schema_version".into(), 1.into());
    let legacy: Manifest = serde_json::from_value(legacy_json).unwrap();
    let mut legacy_seen = 0;
    let old_outcome = process_windows(
        &scratch,
        &legacy,
        &pipeline,
        &CancelToken::new(),
        None,
        |request| {
            let expected_pcm = expected[[0, 2][legacy_seen]]
                .iter()
                .map(|sample| f32::from(*sample) / 32768.0)
                .collect::<Vec<_>>();
            assert_eq!(request.pcm, expected_pcm);
            legacy_seen += 1;
            Ok(Some(MeetingWindowText {
                raw: RawTranscript {
                    text: "synthetic".into(),
                    languages: vec![],
                },
                span: 0..request.pcm.len(),
            }))
        },
    );
    assert_eq!(legacy_seen, 2);
    let ProcessOutcome::Turned(legacy_rows) = old_outcome else {
        panic!("legacy pass did not return turns")
    };
    assert_eq!(legacy_rows, rows[..2]);

    let positions: Vec<_> = rows
        .iter()
        .map(|turn| (turn.source, turn.start_frame, turn.end_frame))
        .collect();
    assert_eq!(
        positions,
        [
            (Source::Microphone, 0, 16_000),
            (Source::MacAudio, 0, 64_000),
            (Source::Microphone, 80_000, 96_000)
        ]
    );
    let warnings = manifest_warnings(&saved);
    assert_eq!(
        warnings,
        [Warning::Gap {
            source: Source::Microphone,
            from_ms: 5_010,
            to_ms: 5_020
        }]
    );
    let finished = finished_row(&saved, record_state(&warnings), &warnings, None);
    assert_eq!(finished.duration_ms, 6_000);
    owner.set_enabled(true);
    store
        .insert_meeting_with_markers(&finished, &rows, &saved.marker_offsets_ms())
        .unwrap();
    let path = root.join("segmented.srt");
    owner
        .export_transcript(
            &id,
            false,
            ExportFormat::Subtitles(SubtitleFormat::Srt),
            &path,
        )
        .unwrap();
    let subtitle = std::fs::read_to_string(path).unwrap();
    assert!(subtitle.contains("00:00:05,000 --> 00:00:06,000"));
    assert_eq!(
        store
            .meeting_markers(&id)
            .unwrap()
            .iter()
            .map(|marker| marker.at_ms)
            .collect::<Vec<_>>(),
        [5_500]
    );
    owner.set_enabled(false);
    let _ = std::fs::remove_dir_all(root);
}

/// A private synthetic capture with the production microphone owner/track gates,
/// but an injected PCM source and no Core Audio/TCC API calls.
fn mic_control_fixture(
    root: &Path,
) -> (
    Arc<Meetings>,
    String,
    Arc<crate::mic_lease::MicArbiter>,
    crate::adapters::audio::SyntheticMeetingInput,
    u64,
) {
    use crate::adapters::audio::synthetic_meeting_mic;
    use crate::mic_lease::MicArbiter;
    let (owner, _) = coordinator(root, true);
    owner.set_enabled(true);
    let id = uuid::Uuid::new_v4().to_string();
    let origin = host_now_ns().max(1);
    let arbiter = Arc::new(MicArbiter::new());
    let lease = Arc::new(arbiter.try_acquire(Holder::Meeting).unwrap());
    let mut manifest = Manifest::new(id.clone(), wall_now_ms(), Language::En, "synthetic".into());
    for source in Source::ALL {
        let mut track = TrackInfo::empty(source);
        track.first_host_ns = origin;
        manifest.set_track(track);
    }
    assert!(manifest.checkpoint_origin());
    owner.scratch.create(&manifest).unwrap();
    let (mic, input) = synthetic_meeting_mic(
        owner.scratch.track_path(&id, Source::Microphone),
        Arc::clone(&lease),
        Arc::default(),
        true,
    );
    {
        let mut inner = owner.lock();
        let before = inner.machine.generation();
        inner
            .machine
            .step(
                before,
                meetings::Event::Start {
                    id: MeetingId(1),
                    now_ms: 1_000,
                },
            )
            .unwrap();
        let generation = inner.machine.generation();
        for source in Source::ALL {
            inner
                .machine
                .step(generation, meetings::Event::SourceReady { source })
                .unwrap();
        }
        inner.session = Some(Session {
            id: id.clone(),
            mic: Some(mic),
            mic_control: MicControl::default(),
            pause: Default::default(),
            mac: None,
            manifest,
            lease: Some(lease),
            started_at: Instant::now(),
            ticking: Arc::default(),
            ticker: None,
            preview: None,
        });
    }
    (owner, id, arbiter, input, origin)
}

fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(7);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "synthetic control did not settle"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn poll_without_open(owner: &Meetings, id: &str) -> Result<(), ErrorCode> {
    owner.poll_mic_control_with(id, |_, _, _| panic!("no microphone should open here"))
}

#[test]
fn explicit_mic_mute_resume_acks_closure_and_excludes_pcm_with_absolute_clock() {
    use crate::adapters::audio::synthetic_meeting_mic;
    use crate::adapters::track::Track;
    let root = temp_root("mic-mute-cycle");
    let (owner, id, arbiter, mut input, origin) = mic_control_fixture(&root);
    let path = owner.scratch.track_path(&id, Source::MacAudio);
    let (mut system, system_track) = Track::open(path, 16_000, 1, Box::new(|_| {})).unwrap();
    input.push(&vec![0.25; 16_000], origin);
    system.push(&vec![0.5; 16_000], origin);
    assert!(!owner.set_mic_muted("old-uuid", true));
    assert!(arbiter.try_acquire(Holder::Dictation).is_none());
    assert!(owner.set_mic_muted(&id, true));
    assert_eq!(owner.snapshot().mic_mode, Some(MicMode::Muting));
    assert!(!owner.snapshot().mic_control_ready);
    assert!(owner.snapshot().preview_blocked);
    assert!(!owner.set_mic_muted(&id, false));
    assert!(arbiter.try_acquire(Holder::Dictation).is_none());
    input.push(&[-0.75; 160], origin + 1_000_000_000);
    wait_until(|| {
        poll_without_open(&owner, &id).unwrap();
        owner.snapshot().mic_mode == Some(MicMode::Muted)
    });
    assert_eq!(
        owner
            .scratch
            .read(&id)
            .unwrap()
            .track(Source::Microphone)
            .frames,
        16_000
    );
    // A loan is possible only after the acknowledged and persisted close.
    let dictation = Arc::new(arbiter.try_acquire(Holder::Dictation).unwrap());
    assert!(owner.snapshot().mic_dictation_active);
    assert!(!owner.snapshot().mic_control_ready);
    assert!(!owner.set_mic_muted(&id, false));
    assert!(owner.lock().session.as_ref().unwrap().mic.is_none());
    for holder in [
        Holder::Meeting,
        Holder::Translation,
        Holder::Annotation,
        Holder::HaasEnrollment,
    ] {
        assert!(arbiter.try_acquire(holder).is_none());
    }
    // Mac playback is independent and keeps accepting samples through local mute.
    system.push(&vec![0.5; 16_000], origin + 1_000_000_000);
    system.push(&vec![0.5; 16_000], origin + 2_000_000_000);
    // The real dictation recorder path accepts a private WAV fixture (no device/TCC).
    #[cfg(debug_assertions)]
    {
        use crate::adapters::audio::{AudioConfig, Recorder};
        let wav = root.join("dictation-fixture.wav");
        let mut writer = hound::WavWriter::create(
            &wav,
            hound::WavSpec {
                channels: 1,
                sample_rate: 16_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for _ in 0..16_000 {
            writer.write_sample(-24_576_i16).unwrap();
        }
        writer.finalize().unwrap();
        let recorder = Recorder::start_with_lease(
            AudioConfig {
                device: Some(format!("wav:{}", wav.display())),
                spool_path: root.join("dictation.pcm"),
                tap: None,
            },
            Box::new(|_| {}),
            Arc::clone(&dictation),
            CancelToken::new(),
            None,
            None,
        )
        .unwrap();
        wait_until(|| recorder.first_callback_micros().is_some());
        std::thread::sleep(Duration::from_millis(200));
        let pcm = recorder.stop().unwrap().pcm;
        assert!(
            pcm.iter().any(|v| *v < -0.7),
            "private dictation fixture was not recorded"
        );
    }
    // Finishing the device is not auto-unmute; while the dictation reservation is live,
    // even an explicit resume is refused.
    assert!(!owner.set_mic_muted(&id, false));
    drop(dictation);
    assert_eq!(owner.snapshot().mic_mode, Some(MicMode::Muted));
    assert!(!owner.snapshot().mic_dictation_active);
    assert!(owner.set_mic_muted(&id, false));
    assert!(arbiter.try_acquire(Holder::Dictation).is_none());
    assert_eq!(owner.snapshot().mic_mode, Some(MicMode::Resuming));
    let (input_tx, input_rx) = std::sync::mpsc::channel();
    let scratch = owner.scratch.clone();
    let reserved_id = id.clone();
    owner
        .poll_mic_control_with(&id, move |config, lease, fence| {
            // The reservation exists durably before the open job can create the file.
            let before = scratch.read(&reserved_id).unwrap();
            assert_eq!(before.schema_version, 2);
            assert!(before.later_segments.is_empty());
            let (mic, input) = synthetic_meeting_mic(config.path, lease, fence, false);
            input_tx.send(input).unwrap();
            Ok(mic)
        })
        .unwrap();
    let mut input2 = input_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    // Callback arrives while hardware is open but before generation admission.
    input2.push(&[-0.75; 160], origin + 4_000_000_000);
    wait_until(|| {
        poll_without_open(&owner, &id).unwrap();
        owner.lock().session.as_ref().unwrap().mic.is_some()
    });
    assert_eq!(owner.snapshot().mic_mode, Some(MicMode::Resuming));
    input2.push(&vec![0.125; 16_000], origin + 5_000_000_000);
    let mut marks = 0;
    wait_until(|| {
        owner.check_sources(&id, &mut marks).unwrap();
        owner.snapshot().mic_mode == Some(MicMode::Recording)
    });
    assert_eq!(
        owner.scratch.read(&id).unwrap().later_segments[0].offset_frames,
        80_000
    );
    assert!(owner.set_mic_muted(&id, true));
    input2.push(&[-0.75; 160], origin + 6_000_000_000);
    wait_until(|| {
        poll_without_open(&owner, &id).unwrap();
        owner.snapshot().mic_mode == Some(MicMode::Muted)
    });
    system.push(&vec![0.5; 16_000], origin + 3_000_000_000);
    let mac_stats = system_track.stop(SEAL_TIMEOUT);
    assert_eq!(mac_stats.frames, 64_000);
    let session = owner.lock().session.take().unwrap();
    let manifest = session.manifest.clone();
    drop(session);
    assert!(arbiter.try_acquire(Holder::Dictation).is_some());
    let FinishOutcome::Sealed { manifest } =
        finish_session_tracks(&owner.scratch, manifest, None, Some(mac_stats), None)
    else {
        panic!("muted stop lost admitted audio")
    };
    let segments: Vec<_> = manifest.segments(Source::Microphone).collect();
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0].track.frames, 16_000);
    assert_eq!(segments[1].track.frames, 16_000);
    assert_eq!(segments[1].offset_frames, 80_000);
    assert_eq!(manifest.track(Source::MacAudio).frames, 64_000);
    let system_segment = manifest.segments(Source::MacAudio).next().unwrap();
    let system_pcm = owner
        .scratch
        .read_segment_frames(&id, &system_segment, 0, system_segment.track.frames)
        .unwrap();
    assert_eq!(system_pcm.len(), 64_000);
    assert!(system_pcm.iter().all(|v| (*v - 0.5).abs() < 0.0001));
    for (segment, sample) in segments.iter().zip([0.25, 0.125]) {
        let pcm = owner
            .scratch
            .read_segment_frames(&id, segment, 0, segment.track.frames)
            .unwrap();
        assert_eq!(pcm.len(), 16_000);
        assert!(
            pcm.iter().all(|value| (*value - sample).abs() < 0.0001),
            "excluded sentinel reached disk"
        );
    }
    assert_eq!(manifest.duration_frames(), 96_000);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn stop_or_disable_while_muted_borrowed_never_releases_dictation() {
    for disable in [false, true] {
        let root = temp_root("coexist-stop");
        let (owner, id, arbiter, mut input, origin) = mic_control_fixture(&root);
        input.push(&[0.25; 160], origin);
        assert!(owner.set_mic_muted(&id, true));
        wait_until(|| {
            poll_without_open(&owner, &id).unwrap();
            owner.snapshot().mic_mode == Some(MicMode::Muted)
        });
        let dictation = Arc::new(arbiter.try_acquire(Holder::Dictation).unwrap());
        let device = Arc::clone(&dictation);
        if disable {
            owner.set_enabled(false);
        } else {
            owner.stop_if(None, true, owner.recording_generation_for(&id));
        }
        assert!(owner.lock().session.is_none());
        assert_eq!(arbiter.current(), Some(Holder::Dictation));
        assert!(arbiter.try_acquire(Holder::Meeting).is_none());
        assert!(!owner.set_mic_muted(&id, false));
        drop(dictation);
        assert!(arbiter.try_acquire(Holder::Meeting).is_none());
        drop(device);
        assert!(arbiter.try_acquire(Holder::Meeting).is_some());
        owner.set_enabled(false);
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn stop_while_pending_reopen_fences_job_and_keeps_previous_capture() {
    let root = temp_root("mic-stop-opening");
    let (owner, id, _, mut input, origin) = mic_control_fixture(&root);
    input.push(&[0.25; 160], origin);
    assert!(owner.set_mic_muted(&id, true));
    wait_until(|| {
        poll_without_open(&owner, &id).unwrap();
        owner.snapshot().mic_mode == Some(MicMode::Muted)
    });
    assert!(owner.set_mic_muted(&id, false));
    let (started_tx, started) = std::sync::mpsc::channel();
    owner
        .poll_mic_control_with(&id, move |_, _, fence| {
            started_tx.send(()).unwrap();
            wait_until(|| fence.load(Ordering::Acquire));
            Err(ErrorCode::Shutdown)
        })
        .unwrap();
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    let generation = owner.recording_generation_for(&id).unwrap();
    owner.stop_if(None, true, Some(generation));
    assert!(!owner.set_mic_muted(&id, false));
    let manifest = owner.scratch.read(&id).unwrap();
    assert_eq!(manifest.state, DraftState::Interrupted);
    assert_eq!(manifest.track(Source::Microphone).frames, 160);
    assert!(manifest.later_segments.is_empty());
    assert!(
        !owner
            .scratch
            .segment_path(&id, Source::Microphone, 1)
            .unwrap()
            .exists()
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn failed_mute_ack_never_publishes_muted_and_keeps_prefix() {
    let root = temp_root("mic-missing-ack");
    let (owner, id, arbiter, mut input, origin) = mic_control_fixture(&root);
    input.push(&[0.25; 160], origin);
    let mic = owner.lock().session.as_mut().unwrap().mic.take().unwrap();
    let mut sealed = mic.stop(SEAL_TIMEOUT);
    // Feed the same job result type the coordinator receives for a missing ACK.
    sealed.closed = false;
    let (tx, result) = std::sync::mpsc::channel();
    tx.send(sealed).ok().unwrap();
    {
        let mut inner = owner.lock();
        let session = inner.session.as_mut().unwrap();
        session.mic_control.mode = MicMode::Muting;
        session.mic_control.job = Some(MicJob::Closing {
            started: Instant::now(),
            result,
        });
    }
    assert_eq!(poll_without_open(&owner, &id), Err(ErrorCode::SourceLost));
    assert_eq!(owner.snapshot().mic_mode, Some(MicMode::Muting));
    assert!(!owner.snapshot().mic_dictation_active);
    assert!(arbiter.try_acquire(Holder::Dictation).is_none());
    let generation = owner.recording_generation_for(&id).unwrap();
    owner.stop_if(Some(ErrorCode::SourceLost), true, Some(generation));
    let manifest = owner.scratch.read(&id).unwrap();
    assert_eq!(manifest.state, DraftState::Interrupted);
    assert_eq!(manifest.track(Source::Microphone).frames, 160);
    let _ = std::fs::remove_dir_all(root);
}

/// The whole post-stop pass with the real models: the English fixture on both tracks, the Mac's
/// playback starting six seconds later, through `process` into ordered, source-labelled turns and
/// the Markdown the screen copies. Opt-in, because it loads Parakeet and Silero (Metal) from
/// `MURMUR_TEST_MODELS` (default `~/.murmur-dev-models`):
/// `cargo test -p murmur-runtime --lib a_synthetic_two_source -- --ignored --nocapture`.
#[test]
#[ignore = "loads the ASR and VAD models from ~/.murmur-dev-models"]
fn a_synthetic_two_source_meeting_becomes_a_labeled_transcript() {
    use murmur_core::catalog;
    use murmur_core::ports::ModelSpec;

    let models = models_dir();
    let spec = |id: &str| -> ModelSpec {
        let entry = catalog::find(id).expect("the catalog knows the model");
        let path = models.join(entry.file);
        assert!(path.is_file(), "model missing: {}", path.display());
        ModelSpec { entry, path }
    };
    let root = temp_root("synthetic");
    let scratch = Scratch::new(root.join("meetings"));
    let id = uuid::Uuid::new_v4().to_string();
    let mic = fixture("en.wav");
    // The other side starts talking six seconds in, so the two sources interleave in time.
    // The playback stream delivered five seconds before the shared capture origin.
    let trim_frames = 5 * 16_000;
    let mut mac = vec![0_i16; trim_frames + 6 * 16_000];
    mac.extend_from_slice(&mic);
    let mut manifest = Manifest::new(
        id.clone(),
        wall_now_ms(),
        Language::En,
        catalog::DEFAULT_EN_MODEL.to_owned(),
    );
    // Simulate a process exit after the clock checkpoint and before the frame counters
    // were sealed. The recovered draft, not handcrafted metadata, must reach the engine.
    manifest.tracks[0].first_host_ns = 5_000_001_000;
    manifest.tracks[1].first_host_ns = 1_000;
    assert!(manifest.mark(11_500_001_000));
    scratch
        .create(&manifest)
        .expect("the draft folder is created");
    write_track(&scratch, &id, Source::Microphone, &mic);
    write_track(&scratch, &id, Source::MacAudio, &mac);
    let store = Store::open_in_memory().expect("the store opens");
    scan_drafts(&store, &scratch, wall_now_ms());
    let manifest = scratch
        .read(&id)
        .expect("the interrupted draft is recovered");
    assert_eq!(manifest.state, DraftState::Interrupted);
    assert_eq!(
        store
            .meeting_markers(&id)
            .unwrap()
            .iter()
            .map(|marker| marker.at_ms)
            .collect::<Vec<_>>(),
        [6_500]
    );
    assert_eq!(
        manifest.track(Source::MacAudio).trim_frames,
        trim_frames as u64
    );
    let pipeline = Pipeline {
        language: Language::En,
        model: spec(catalog::DEFAULT_EN_MODEL),
        vad: spec(catalog::VAD_MODEL),
        vocabulary: Arc::from(Vec::new()),
        dictionary: Vec::new(),
        apply_dictionary: false,
        remove_fillers: true,
        final_punctuation: true,
    };
    let inference = Inference::spawn(
        crate::adapters::engine::create_engine,
        crate::adapters::engine::create_vad,
    );
    let started = Instant::now();
    let outcome = process(
        &inference,
        &scratch,
        &manifest,
        &pipeline,
        &CancelToken::new(),
        None,
    );
    let elapsed = started.elapsed();
    inference.shutdown(Duration::from_secs(30));
    let rows = match outcome {
        ProcessOutcome::Turned(rows) => rows,
        ProcessOutcome::Unusable(code) => panic!("the pass produced no turns: {code:?}"),
    };
    eprintln!(
        "synthetic meeting: {} turns over {} frames in {:?}",
        rows.len(),
        manifest.duration_frames(),
        elapsed
    );
    for row in &rows {
        eprintln!(
            "  {} {}..{}",
            match row.source {
                Source::Microphone => "mic",
                Source::MacAudio => "mac",
            },
            meetings::ms_at_frame(row.start_frame),
            meetings::ms_at_frame(row.end_frame)
        );
    }
    assert!(
        rows.iter()
            .any(|row| row.source == Source::Microphone && row.text.contains("settings page")),
        "the microphone's turn carries the fixture's words"
    );
    assert!(
        rows.iter().any(|row| row.source == Source::MacAudio),
        "the Mac's playback is transcribed as its own source"
    );
    let starts: Vec<u64> = rows.iter().map(|row| row.start_frame).collect();
    let mut sorted = starts.clone();
    sorted.sort_unstable();
    assert_eq!(starts, sorted, "the turns are in one clock's order");
    let mac_start = rows
        .iter()
        .find(|row| row.source == Source::MacAudio)
        .map(|row| row.start_frame)
        .unwrap_or(0);
    // Its speech begins at six seconds; the detector keeps a short lead-in before it, so the turn
    // starts a little earlier, not at the window's own start.
    assert!(
        (5 * 16_000..=6 * 16_000).contains(&mac_start),
        "the Mac's turn starts where its speech does ({mac_start})"
    );
    let at = meetings::frame_at(store.meeting_markers(&id).unwrap()[0].at_ms);
    assert!(
        rows.iter()
            .any(|row| row.source == Source::MacAudio
                && (row.start_frame..row.end_frame).contains(&at)),
        "the recovered bookmark shares the Mac turn's actual alignment"
    );
    let warnings = manifest_warnings(&manifest);
    let finished = finished_row(&manifest, record_state(&warnings), &warnings, None);
    store
        .write_meeting(&finished, &rows, &manifest.marker_offsets_ms(), true)
        .unwrap();
    assert_eq!(
        store
            .meeting_markers(&id)
            .unwrap()
            .iter()
            .map(|marker| marker.at_ms)
            .collect::<Vec<_>>(),
        [6_500]
    );
    assert!(
        rows.iter().all(|row| row.end_frame > row.start_frame),
        "no turn covers an empty interval"
    );
    let turns: Vec<Turn> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| Turn {
            source: row.source,
            start_frame: row.start_frame,
            end_frame: row.end_frame,
            sequence: u32::try_from(index).expect("turns fit"),
            text: row.text.clone(),
        })
        .collect();
    let markdown = meetings::markdown(
        MarkdownLabels::english(),
        "Synthetic meeting",
        "2026-01-01 09:00",
        meetings::ms_at_frame(manifest.duration_frames()),
        &manifest_warnings(&manifest),
        &turns,
    );
    assert!(markdown.contains("settings page"), "the words are copied");
    assert!(
        markdown.contains(MarkdownLabels::english().microphone)
            && markdown.contains(MarkdownLabels::english().mac_audio),
        "each turn is labelled with its source"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_turn_covers_the_span_the_engine_read() {
    // The whole window: no detector, or a span that fills it.
    assert_eq!(turn_interval(0, &(0..1_600), 1_600), (0, 1_600));
    // A later window keeps the track's origin.
    assert_eq!(
        turn_interval(96_000, &(1_000..2_000), 4_000),
        (97_000, 98_000)
    );
    // A span past the window is clamped to it, and one that starts past it never inverts.
    assert_eq!(turn_interval(1_000, &(500..9_000), 800), (1_500, 1_800));
    assert_eq!(turn_interval(1_000, &(4_000..4_100), 800), (1_800, 1_800));
    // A silent lead-in is not credited as speech.
    assert_eq!(turn_interval(0, &(6_000..9_000), 12_000), (6_000, 9_000));
}

#[test]
fn a_process_exit_recovers_flushed_frames_once_but_not_an_unconfirmed_capture() {
    let root = temp_root("forced-quit");
    let (_meetings, store) = coordinator(&root, true);
    let scratch = Scratch::new(root.join("meetings"));
    let mut active = Manifest::new(
        uuid::Uuid::new_v4().to_string(),
        1_000,
        Language::En,
        "fixture".into(),
    );
    active.tracks[0].first_host_ns = 100_000_000;
    active.tracks[1].first_host_ns = 200_000_000;
    let loss = Warning::SourceLost {
        source: Source::MacAudio,
        at_ms: 500,
    };
    active.warnings.push(loss);
    scratch.create(&active).unwrap();
    write_track(&scratch, &active.id, Source::Microphone, &vec![1; 17_600]);
    // A final partial s16 frame must be ignored.
    std::fs::write(
        scratch.track_path(&active.id, Source::MacAudio),
        vec![0_u8; 16_001],
    )
    .unwrap();

    let mut pending = Manifest::new(
        uuid::Uuid::new_v4().to_string(),
        1_000,
        Language::En,
        "fixture".into(),
    );
    pending.state = DraftState::Preparing;
    scratch.create(&pending).unwrap();
    write_track(&scratch, &pending.id, Source::Microphone, &[1, 2]);
    let empty = Manifest::new(
        uuid::Uuid::new_v4().to_string(),
        1_000,
        Language::En,
        "fixture".into(),
    );
    scratch.create(&empty).unwrap();
    for _ in 0..2 {
        scan_drafts(&store, &scratch, 3_000);
    }
    let row = store.meeting(&active.id).unwrap().unwrap();
    assert_eq!(row.state, RecordState::Interrupted);
    assert_eq!(row.duration_ms, 1_000);
    assert_eq!(row.ended_at_ms, 2_000);
    assert_eq!(row.warnings, vec![loss]);
    let recovered = scratch.read(&active.id).unwrap();
    assert_eq!(recovered.state, DraftState::Interrupted);
    assert_eq!(recovered.track(Source::Microphone).trim_frames, 1_600);
    assert_eq!(recovered.track(Source::MacAudio).frames, 8_000);
    assert!(
        RetryCheck::evaluate(
            row.state,
            row.ended_at_ms,
            3_000,
            scratch.audio_present(&row.id),
            true
        )
        .retryable
    );
    assert_eq!(store.list_meetings(50).unwrap().len(), 1);
    assert!(!scratch.root().join(&pending.id).exists());
    assert!(!scratch.root().join(&empty.id).exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn toggling_the_experiment_fences_delayed_permission_and_notice_delivery() {
    let root = temp_root("old-grant");
    let (meetings, _store) = coordinator(&root, true);
    let start = || {
        meetings.set_enabled(true);
        let mut inner = meetings.lock();
        let generation = inner.machine.generation();
        inner
            .machine
            .step(
                generation,
                meetings::Event::Start {
                    id: MeetingId(1),
                    now_ms: 100,
                },
            )
            .unwrap();
        inner.machine.generation()
    };
    let first = start();
    meetings.set_enabled(false);
    let second = start();
    assert_ne!(first, second);
    assert!(!meetings.is_starting(first));
    assert!(meetings.is_starting(second));
    meetings.fail_start(
        &uuid::Uuid::new_v4().to_string(),
        first,
        ErrorCode::MicrophoneDenied,
    );
    assert!(meetings.is_starting(second));
    meetings.fail_start(
        &uuid::Uuid::new_v4().to_string(),
        second,
        ErrorCode::SystemAudioUnavailable,
    );
    assert!(!meetings.take_notice_if(Notice::MicrophoneDenied));
    assert!(meetings.take_notice_if(Notice::SystemAudioUnavailable));
    assert!(!meetings.take_notice_if(Notice::SystemAudioUnavailable));
    assert_eq!(meetings.snapshot().state, State::Idle);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn japanese_search_ranks_originals_and_anchors_only_visible_retained_turns() {
    use murmur_core::meetings::{MeetingTag, TurnId};
    let root = temp_root("ja-search");
    let (meetings, store) = coordinator(&root, true);
    meetings.set_enabled(true);
    let now = wall_now_ms();
    let tag = MeetingTag::parse("demo").unwrap();
    let cutoff = library::cutoff(now);
    let rows = [
        (
            "literal",
            now - 3000,
            RecordState::Partial,
            vec!["ｶﾞｲﾄﾞをapiに", "API ガイドです。"],
        ),
        (
            "folded",
            now - 2000,
            RecordState::Ready,
            vec!["ＡＰＩ　がいど"],
        ),
        ("words", now, RecordState::Ready, vec!["ｶﾞｲﾄﾞのAPI。"]),
        ("split", now, RecordState::Ready, vec!["ガイド", "API"]),
        (
            "expired",
            cutoff - 1,
            RecordState::Ready,
            vec!["API ガイド"],
        ),
        (
            "unfinished",
            now,
            RecordState::Interrupted,
            vec!["API ガイド"],
        ),
    ];
    for (id, at, state, words) in rows {
        let mut row = finished_row_for(&manifest(&uuid::Uuid::new_v4().to_string(), at, 160_000));
        row.id = id.to_owned();
        row.state = state;
        let turns: Vec<_> = words
            .into_iter()
            .enumerate()
            .map(|(i, text)| TurnRow {
                ordinal: TurnId(i as u32),
                ..turn(
                    Source::MacAudio,
                    i as u64 * 16000,
                    (i as u64 + 1) * 16000,
                    text,
                )
            })
            .collect();
        store.insert_meeting(&row, &turns).unwrap();
    }
    let query = "API ガイド";
    let hits = meetings.search(query).unwrap();
    let ids: Vec<_> = hits.iter().map(|h| h.record.id.as_str()).collect();
    assert_eq!(ids, ["literal", "folded", "words"]);
    let best = &hits[0];
    assert_eq!(best.location.first(), Some((TurnId(1), 16000)));
    assert!(best.location.includes(TurnId(0)) && best.location.includes(TurnId(1)));
    let original = meetings.detail("literal").unwrap().unwrap().turns;
    assert_eq!(original[0].text, "ｶﾞｲﾄﾞをapiに");
    assert_eq!(original[1].source, Source::MacAudio);
    assert!(
        store
            .change_recording_tag("words", 0, &[], &tag, true, cutoff)
            .unwrap()
    );
    let tagged = meetings.search_in_tag(query, Some(&tag)).unwrap();
    assert_eq!(tagged.len(), 1);
    assert_eq!(tagged[0].record.id, "words");
    assert!(
        store
            .remove_meeting_turns_under_gate("literal", 0, &[TurnId(1)], cutoff)
            .unwrap()
    );
    let next = meetings.search(query).unwrap();
    let changed = next.iter().find(|h| h.record.id == "literal").unwrap();
    assert!(changed.record.content_revision > best.record.content_revision);
    assert!(!changed.location.includes(TurnId(1)));
    assert_eq!(changed.location.first(), Some((TurnId(0), 0)));
    assert!(store.delete_meeting("words").unwrap());
    assert!(
        meetings
            .search_in_tag(query, Some(&tag))
            .unwrap()
            .is_empty()
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn normalized_search_and_tags_follow_the_confirmed_capture_retention() {
    use murmur_core::meetings::{CompletedRetention, MeetingTag, TurnId};
    let root = temp_root("search-retention-integration");
    let (m, store) = coordinator(&root, true);
    m.set_enabled(true);
    let change = m
        .preview_completed_retention(CompletedRetention::Thirty)
        .unwrap();
    assert!(m.apply_completed_retention(&change).unwrap());
    let now = wall_now_ms();
    let id = uuid::Uuid::new_v4().to_string();
    let capture = manifest(&id, now - 9 * 86_400_000, 160_000);
    let row = finished_row_for(&capture);
    let original = "ＡＰＩ　ﾊﾟﾈﾙを追加";
    let turn = turn(Source::Microphone, 0, 16_000, original);
    store.insert_meeting(&row, &[turn]).unwrap();
    m.reload();
    let tag = MeetingTag::parse("integration").unwrap();
    assert!(
        store
            .change_recording_tag(
                &id,
                0,
                &[],
                &tag,
                true,
                CompletedRetention::Thirty.cutoff(now)
            )
            .unwrap()
    );
    let hits = m.search_in_tag("API パネル", Some(&tag)).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].record.id, id);
    assert_eq!(hits[0].location.first(), Some((TurnId(0), 0)));
    assert_eq!(m.detail(&id).unwrap().unwrap().turns[0].text, original);
    assert_eq!(m.filter_recording_tag(&tag).unwrap().len(), 1);
    let epoch = m.content_epoch();
    let shorten = m
        .preview_completed_retention(CompletedRetention::One)
        .unwrap();
    assert_eq!(shorten.count(), 1);
    assert!(m.apply_completed_retention(&shorten).unwrap());
    assert_ne!(m.content_epoch(), epoch);
    assert!(m.search("API パネル").unwrap().is_empty());
    assert!(
        m.search_in_tag("API パネル", Some(&tag))
            .unwrap()
            .is_empty()
    );
    assert!(m.filter_recording_tag(&tag).unwrap().is_empty());
    assert!(m.detail(&id).unwrap().is_none());
    assert!(!m.snapshot().records.iter().any(|r| r.id == id));
    assert!(store.meeting(&id).unwrap().is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn meetings_search_is_literal_and_finds_matches_older_than_the_recent_list() {
    let root = temp_root("library");
    let (meetings, store) = coordinator(&root, true);
    meetings.set_enabled(true);
    let now = wall_now_ms();
    let oldest = manifest(&uuid::Uuid::new_v4().to_string(), now - 60_000, 160_000);
    let mut row = finished_row_for(&oldest);
    row.title = Some("Sprint Review".into());
    store
        .insert_meeting(
            &row,
            &[
                turn(Source::MacAudio, 64_000, 96_000, "公開日 80%_"),
                TurnRow {
                    ordinal: meetings::TurnId(1),
                    ..turn(Source::Microphone, 16_000, 32_000, "公開日の確認")
                },
            ],
        )
        .unwrap();
    for n in 0..LIST_LIMIT {
        let newer = manifest(
            &uuid::Uuid::new_v4().to_string(),
            now - i64::from(n),
            160_000,
        );
        store
            .insert_meeting(&finished_row_for(&newer), &[])
            .unwrap();
    }
    meetings.reload();
    assert!(meetings.snapshot().records.iter().all(|r| r.id != row.id));
    let hits = meetings.search(" 公開日 ").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(
        hits[0].location.first().map(|(_, frame)| frame),
        Some(16_000)
    );
    assert_eq!(
        meetings.search("%_").unwrap()[0]
            .location
            .first()
            .map(|(_, frame)| frame),
        Some(64_000)
    );
    assert_eq!(
        meetings.search("REVIEW").unwrap()[0]
            .location
            .first()
            .map(|(_, frame)| frame),
        None
    );
    let date = local_datetime(oldest.started_at_ms);
    assert!(
        meetings
            .search(&date)
            .unwrap()
            .iter()
            .any(|hit| hit.record.id == row.id)
    );
    assert!(meetings.search("  ").unwrap().is_empty());
    assert!(meetings.search("' OR true").unwrap().is_empty());
    meetings.set_enabled(false);
    assert!(meetings.search("公開").unwrap().is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn meetings_export_never_overwrites_or_resurrects_a_deleted_record() {
    let root = temp_root("export");
    let (meetings, store) = coordinator(&root, true);
    let id = uuid::Uuid::new_v4().to_string();
    let record = manifest(&id, wall_now_ms(), 160_000);
    store
        .insert_meeting(
            &finished_row_for(&record),
            &[turn(Source::Microphone, 0, 16_000, "開発")],
        )
        .unwrap();
    let path = root.join("meeting.md");
    assert_eq!(
        meetings.export_markdown(&id, true, &path),
        Err(ExportError::Unavailable)
    );
    meetings.set_enabled(true);
    assert_eq!(
        meetings.export_markdown(&id, true, &root.join("meeting.sh")),
        Err(ExportError::InvalidName)
    );
    assert!(!path.exists());
    meetings.export_markdown(&id, true, &path).unwrap();
    assert!(std::fs::read_to_string(&path).unwrap() == meetings.markdown(&id, true).unwrap());
    assert_eq!(
        meetings.export_markdown(&id, false, &path),
        Err(ExportError::NameTaken)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
            0
        );
        let link = root.join("link.md");
        symlink(&path, &link).unwrap();
        assert_eq!(
            meetings.export_markdown(&id, false, &link),
            Err(ExportError::NameTaken)
        );
    }
    store.delete_meeting(&id).unwrap();
    let gone = root.join("gone.md");
    assert_eq!(
        meetings.export_markdown(&id, true, &gone),
        Err(ExportError::Unavailable)
    );
    assert!(!gone.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn subtitle_exports_reuse_the_private_save_gate_and_order_the_final_turns() {
    use murmur_core::meetings::SubtitleFormat;
    let root = temp_root("subtitles");
    let (meetings, store) = coordinator(&root, true);
    let record = manifest("ready", wall_now_ms(), 160_000);
    let turns = [
        turn(Source::MacAudio, 32_000, 48_000, "相手側"),
        TurnRow {
            ordinal: meetings::TurnId(1),
            ..turn(Source::Microphone, 0, 16_000, "最初")
        },
    ];
    store
        .insert_meeting(&finished_row_for(&record), &turns)
        .unwrap();
    let expired = manifest("expired", library::cutoff(wall_now_ms()) - 1, 160_000);
    store
        .insert_meeting(&finished_row_for(&expired), &turns)
        .unwrap();
    for kind in [SubtitleFormat::Srt, SubtitleFormat::WebVtt] {
        let format = ExportFormat::Subtitles(kind);
        let path = root.join("meeting").with_extension(format.extension());
        let save =
            |id: &str, path: &std::path::Path| meetings.export_transcript(id, true, format, path);
        meetings.set_enabled(false);
        assert_eq!(save("ready", &path), Err(ExportError::Unavailable));
        meetings.set_enabled(true);
        assert_eq!(save("expired", &path), Err(ExportError::Unavailable));
        assert_eq!(
            save("ready", &root.join("wrong.md")),
            Err(ExportError::InvalidName)
        );
        assert!(!path.exists());
        save("ready", &path).unwrap();
        assert_eq!(save("ready", &path), Err(ExportError::NameTaken));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.find("最初").unwrap() < text.find("相手側").unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
                0
            );
            let link = root.join("link").with_extension(format.extension());
            symlink(&path, &link).unwrap();
            assert_eq!(save("ready", &link), Err(ExportError::NameTaken));
        }
    }
    store.delete_meeting("ready").unwrap();
    let gone = root.join("gone.vtt");
    assert_eq!(
        meetings.export_transcript(
            "ready",
            false,
            ExportFormat::Subtitles(SubtitleFormat::WebVtt),
            &gone
        ),
        Err(ExportError::Unavailable)
    );
    assert!(!gone.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn meetings_expired_since_startup_cannot_be_found_read_or_exported() {
    let root = temp_root("expired");
    let (meetings, store) = coordinator(&root, true);
    meetings.set_enabled(true);
    let id = uuid::Uuid::new_v4().to_string();
    let record = manifest(&id, library::cutoff(wall_now_ms()) - 1, 160_000);
    store
        .insert_meeting(
            &finished_row_for(&record),
            &[turn(Source::Microphone, 0, 16_000, "開発")],
        )
        .unwrap();
    meetings.reload();
    assert!(meetings.snapshot().records.is_empty());
    assert!(meetings.search("開発").unwrap().is_empty());
    assert!(meetings.detail(&id).unwrap().is_none());
    assert!(meetings.markdown(&id, false).is_err());
    let path = root.join("expired.md");
    assert_eq!(
        meetings.export_markdown(&id, true, &path),
        Err(ExportError::Unavailable)
    );
    assert!(!path.exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn meeting_notes_are_bound_to_a_transcript_and_follow_retention() {
    use murmur_core::meeting_notes::{Citation, Kind};
    let root = temp_root("note-links");
    let (meetings, store) = coordinator(&root, true);
    let started_at = wall_now_ms();
    let row = finished_row_for(&manifest("linked", started_at, 32_000));
    let turns = [turn(Source::Microphone, 16_000, 32_000, "予算は未定です。")];
    let citation = Citation {
        kind: Kind::Question,
        turn: meetings::TurnId(0),
        bytes: 0..turns[0].text.len(),
    };
    let token = CancelToken::new();
    store.insert_meeting(&row, &turns).unwrap();
    let mut invalid = citation.clone();
    invalid.turn = meetings::TurnId(1);
    assert!(
        store
            .save_notes(&row.id, 0, &turns, &[invalid], &token)
            .is_err()
    );
    let mut edited = turns.clone();
    edited[0].source = Source::MacAudio;
    assert!(store.save_notes(&row.id, 0, &edited, &[], &token).is_err());
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert!(
        store
            .save_notes(&row.id, 0, &turns, &[], &cancelled)
            .is_err()
    );
    store
        .save_notes(&row.id, 0, &turns, std::slice::from_ref(&citation), &token)
        .unwrap();
    assert!(store.save_notes(&row.id, 0, &turns, &[], &token).is_err());
    assert!(store.meeting_notes(&row.id, &edited).is_err());
    let detail = meetings.detail(&row.id).unwrap().unwrap();
    assert_eq!(detail.notes, notes::Status::Ready(vec![citation]));
    assert_eq!(detail.turns, turns);
    assert!(!format!("{detail:?}").contains("予算"));
    store.purge_meetings_before(started_at + 1).unwrap();
    assert!(store.meeting_notes(&row.id, &turns).unwrap().is_none());
    assert!(store.save_notes(&row.id, 0, &turns, &[], &token).is_err());
    store.insert_meeting(&row, &turns).unwrap();
    store.save_notes(&row.id, 0, &turns, &[], &token).unwrap();
    store.delete_meeting(&row.id).unwrap();
    assert!(store.meeting_notes(&row.id, &turns).unwrap().is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn meeting_notes_are_explicit_cancellable_and_retryable() {
    let root = temp_root("note-requests");
    let (meetings, store) = coordinator(&root, true);
    let row = finished_row_for(&manifest("selected", wall_now_ms(), 32_000));
    let turns = [turn(Source::Microphone, 16_000, 32_000, "予算は未定です。")];
    store.insert_meeting(&row, &turns).unwrap();
    meetings.select(Some(row.id.clone()));
    assert!(meetings.begin_notes(&row.id).is_none());
    meetings.set_enabled(true);
    meetings.select(Some(row.id.clone()));
    let job = meetings.begin_notes(&row.id).unwrap();
    assert_eq!(
        meetings.notes_status(&row.id, &turns),
        notes::Status::Running
    );
    assert!(meetings.begin_notes(&row.id).is_none());
    meetings.select(None);
    job.run();
    assert_eq!(meetings.notes_status(&row.id, &turns), notes::Status::Idle);
    meetings.select(Some(row.id.clone()));
    meetings.begin_notes(&row.id).unwrap().run();
    assert_eq!(
        meetings.notes_status(&row.id, &turns),
        notes::Status::Failed(notes::Failure::Unavailable)
    );
    let job = meetings.begin_notes(&row.id).unwrap();
    meetings.set_enabled(false);
    job.run();
    assert_eq!(meetings.notes_status(&row.id, &turns), notes::Status::Idle);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn markers_only_accept_the_active_capture_and_never_start_a_device() {
    let root = temp_root("marker-capture");
    let (meetings, store) = coordinator(&root, true);
    assert!(!meetings.mark_moment("here"));
    meetings.set_enabled(true);
    assert!(!meetings.mark_moment("here"));
    {
        let mut inner = meetings.lock();
        let generation = inner.machine.generation();
        inner
            .machine
            .step(
                generation,
                meetings::Event::Start {
                    id: MeetingId(1),
                    now_ms: 1_000,
                },
            )
            .unwrap();
        let generation = inner.machine.generation();
        for source in Source::ALL {
            inner
                .machine
                .step(generation, meetings::Event::SourceReady { source })
                .unwrap();
        }
        inner.session = Some(Session {
            id: "here".to_owned(),
            mic: None,
            mic_control: MicControl::default(),
            pause: Default::default(),
            mac: None,
            manifest: manifest("here", wall_now_ms(), 0),
            lease: None,
            started_at: Instant::now(),
            ticking: Arc::new(AtomicBool::new(false)),
            ticker: None,
            preview: None,
        });
    }
    assert_eq!(meetings.snapshot().capture_id.as_deref(), Some("here"));
    assert_eq!(meetings.snapshot().marker_count, 0);
    assert!(!meetings.mark_moment("previous-capture"));
    assert!(meetings.mark_moment("here"));
    assert_eq!(meetings.snapshot().marker_count, 1);
    {
        let mut inner = meetings.lock();
        let generation = inner.machine.generation();
        inner
            .machine
            .step(generation, meetings::Event::Stop)
            .unwrap();
    }
    assert!(!meetings.mark_moment("here"));
    assert_eq!(meetings.snapshot().marker_count, 0);
    assert!(store.list_meetings(10).unwrap().is_empty());
    assert!(!root.join("meetings").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn markers_use_shared_audio_clock_survive_retry_and_follow_meeting_retention() {
    let root = temp_root("marker-retention");
    let (_, store) = coordinator(&root, true);
    let id = uuid::Uuid::new_v4().to_string();
    let now = wall_now_ms();
    let scratch = Scratch::new(root.join("meetings"));
    let mut manifest = manifest(&id, now, 80_000);
    manifest.tracks[0].first_host_ns = 60_000_000;
    manifest.tracks[1].first_host_ns = 200_000_000;
    manifest.align();
    assert!(manifest.mark(210_000_000));
    assert!(!manifest.mark(220_000_000));
    assert!(manifest.mark(1_440_000_000));
    scratch.create(&manifest).unwrap();
    let after_restart = scratch.read(&id).unwrap();
    let markers = after_restart.marker_offsets_ms();
    assert_eq!(markers, [10, 1240]);
    let interrupted = draft_row(&manifest, Some(ErrorCode::Shutdown));
    store
        .write_meeting(&interrupted, &[], &markers, false)
        .unwrap();
    assert_eq!(
        store
            .meeting_markers(&id)
            .unwrap()
            .iter()
            .map(|marker| marker.at_ms)
            .collect::<Vec<_>>(),
        markers
    );
    let final_row = finished_row_for(&manifest);
    let final_turns = [turn(
        Source::MacAudio,
        0,
        80_000,
        "Synthetic final utterance",
    )];
    store
        .write_meeting(&final_row, &final_turns, &markers, true)
        .unwrap();
    assert_eq!(store.meeting_turns(&id).unwrap(), final_turns);
    assert_eq!(
        store
            .meeting_markers(&id)
            .unwrap()
            .iter()
            .map(|marker| marker.at_ms)
            .collect::<Vec<_>>(),
        markers
    );
    assert!(store.delete_meeting(&id).unwrap());
    assert!(store.meeting_markers(&id).unwrap().is_empty());
    store
        .write_meeting(&final_row, &final_turns, &markers, false)
        .unwrap();
    store.purge_meetings_before(now + 1).unwrap();
    assert!(store.meeting_markers(&id).unwrap().is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn marker_metadata_is_bounded() {
    let mut manifest = manifest("bounded", wall_now_ms(), 80_000);
    for n in 1..=MAX_MARKERS {
        assert!(manifest.mark(n as u64 * 1_100_000_000));
    }
    assert!(!manifest.mark((MAX_MARKERS as u64 + 1) * 1_100_000_000));
    assert_eq!(manifest.marker_count(), MAX_MARKERS);
}

#[test]
fn whole_pause_resume_excludes_both_tracks_and_keeps_absolute_pair_offsets() {
    use crate::adapters::audio::synthetic_meeting_mic;
    use crate::adapters::system_audio::synthetic_system_audio;
    let root = temp_root("pair-pause-cycle");
    let (owner, id, arbiter, mut mic_input, origin) = mic_control_fixture(&root);
    let (mac, mut mac_input) = synthetic_system_audio(
        owner.scratch.track_path(&id, Source::MacAudio),
        Arc::default(),
        true,
        true,
    );
    owner.lock().session.as_mut().unwrap().mac = Some(mac);
    mic_input.push(&vec![0.25; 16_000], origin);
    mac_input.push(&vec![0.5; 16_000], origin);
    assert!(owner.set_paused(&id, 0, true));
    assert_eq!(owner.snapshot().pause_mode, PauseMode::Pausing);
    mic_input.push(&[-0.75; 160], origin + 1_000_000_000);
    mac_input.push(&[-0.75; 160], origin + 1_000_000_000);
    let poll = || {
        owner.poll_pause_control_with(&id, |_, _, _, _, _, _| panic!("unexpected physical reopen"))
    };
    wait_until(|| {
        poll().unwrap();
        owner.snapshot().pause_mode == PauseMode::Paused
    });
    let before = owner.scratch.read(&id).unwrap();
    assert_eq!(before.track(Source::Microphone).frames, 16_000);
    assert_eq!(before.track(Source::MacAudio).frames, 16_000);
    assert!(!owner.set_paused(&id, 0, false));
    assert!(arbiter.try_acquire(Holder::Dictation).is_none());
    assert!(owner.set_paused(&id, 1, false));
    let (tx, rx) = std::sync::mpsc::channel();
    let scratch = owner.scratch.clone();
    let reserved_id = id.clone();
    owner
        .poll_pause_control_with(&id, move |config, path, _, lease, mic_fence, mac_fence| {
            let persisted = scratch.read(&reserved_id).unwrap();
            assert_eq!(persisted.schema_version, 2);
            assert!(persisted.later_segments.is_empty());
            let (mic, input) = synthetic_meeting_mic(config.path, lease, mic_fence, false);
            let (mac, system) = synthetic_system_audio(path, mac_fence, false, true);
            tx.send((input, system)).unwrap();
            Ok((mic, mac))
        })
        .unwrap();
    let (mut mic, mut mac) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    mic.push(&[-0.75; 160], origin + 3_000_000_000);
    mac.push(&[-0.75; 160], origin + 3_000_000_000);
    wait_until(|| {
        poll().unwrap();
        owner.lock().session.as_ref().unwrap().mac.is_some()
    });
    assert_eq!(owner.snapshot().pause_mode, PauseMode::Resuming);
    mic.push(&vec![0.125; 16_000], origin + 5_000_000_000);
    mac.push(&vec![0.375; 16_000], origin + 5_000_000_000);
    wait_until(|| {
        poll().unwrap();
        owner.snapshot().pause_mode == PauseMode::Live
    });
    let manifest = owner.scratch.read(&id).unwrap();
    for source in Source::ALL {
        let segments: Vec<_> = manifest.segments(source).collect();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[1].offset_frames, 80_000);
        assert_eq!(segments[1].track.frames, 16_000);
        let pcm = owner
            .scratch
            .read_segment_frames(&id, &segments[1], 0, 16_000)
            .unwrap();
        assert!(pcm.iter().all(|sample| *sample >= 0.0));
    }
    assert!(owner.set_paused(&id, 1, true));
    wait_until(|| {
        poll().unwrap();
        owner.snapshot().pause_mode == PauseMode::Paused
    });
    let session = owner.lock().session.take().unwrap();
    let FinishOutcome::Sealed { manifest } = seal_session(&owner.scratch, session, None) else {
        panic!("paused stop should seal")
    };
    assert_eq!(manifest.duration_frames(), 96_000);
    assert!(arbiter.try_acquire(Holder::Dictation).is_some());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn whole_pause_and_muted_dictation_are_mutually_exclusive_in_one_session() {
    use crate::adapters::audio::synthetic_meeting_mic;
    use crate::adapters::system_audio::synthetic_system_audio;
    let root = temp_root("combined-pause-dictation");
    let (owner, id, arbiter, mut mic_input, origin) = mic_control_fixture(&root);
    let (mac, mut mac_input) = synthetic_system_audio(
        owner.scratch.track_path(&id, Source::MacAudio),
        Arc::default(),
        true,
        true,
    );
    owner.lock().session.as_mut().unwrap().mac = Some(mac);
    mic_input.push(&vec![0.25; 16_000], origin);
    mac_input.push(&vec![0.5; 16_000], origin);
    let original = owner.recording_controls().unwrap();
    assert!(original.pause_ready && original.mic_ready);
    let stale = ControlStamp {
        generation: Generation(original.stamp.generation.0.wrapping_add(1)),
        ..original.stamp
    };
    assert!(!owner.set_edge_mic_muted(stale, true));
    assert!(!owner.set_edge_paused(stale, true));
    assert!(owner.set_edge_paused(original.stamp, true));
    assert!(!owner.set_edge_paused(original.stamp, true));
    assert_eq!(owner.snapshot().pause_mode, PauseMode::Pausing);
    mic_input.push(&[-0.75; 160], origin + 1_000_000_000);
    mac_input.push(&[-0.75; 160], origin + 1_000_000_000);
    let poll = || {
        owner.poll_pause_control_with(&id, |_, _, _, _, _, _| panic!("unexpected physical reopen"))
    };
    wait_until(|| {
        poll().unwrap();
        owner.snapshot().pause_mode == PauseMode::Paused
    });
    let before = owner.scratch.read(&id).unwrap();
    assert_eq!(before.track(Source::Microphone).frames, 16_000);
    assert_eq!(before.track(Source::MacAudio).frames, 16_000);
    assert!(!owner.set_paused(&id, 0, false));
    assert!(!owner.snapshot().mic_control_ready);
    assert!(!owner.set_mic_muted(&id, true));
    assert!(!owner.set_mic_muted(&id, false));
    assert!(arbiter.try_acquire(Holder::Dictation).is_none());
    let paused = owner.recording_controls().unwrap();
    assert_eq!(paused.pause, PauseMode::Paused);
    assert!(paused.pause_ready && !paused.mic_ready);
    assert!(!owner.set_edge_paused(original.stamp, false));
    assert!(owner.set_edge_paused(paused.stamp, false));
    assert!(!owner.set_edge_paused(paused.stamp, false));
    let (tx, rx) = std::sync::mpsc::channel();
    let scratch = owner.scratch.clone();
    let reserved_id = id.clone();
    owner
        .poll_pause_control_with(&id, move |config, path, _, lease, mic_fence, mac_fence| {
            let persisted = scratch.read(&reserved_id).unwrap();
            assert_eq!(persisted.schema_version, 2);
            assert!(persisted.later_segments.is_empty());
            let (mic, input) = synthetic_meeting_mic(config.path, lease, mic_fence, false);
            let (mac, system) = synthetic_system_audio(path, mac_fence, false, true);
            tx.send((input, system)).unwrap();
            Ok((mic, mac))
        })
        .unwrap();
    let (mut mic, mut mac) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    mic.push(&[-0.75; 160], origin + 3_000_000_000);
    mac.push(&[-0.75; 160], origin + 3_000_000_000);
    wait_until(|| {
        poll().unwrap();
        owner.lock().session.as_ref().unwrap().mac.is_some()
    });
    assert_eq!(owner.snapshot().pause_mode, PauseMode::Resuming);
    mic.push(&vec![0.125; 16_000], origin + 5_000_000_000);
    mac.push(&vec![0.375; 16_000], origin + 5_000_000_000);
    wait_until(|| {
        poll().unwrap();
        owner.snapshot().pause_mode == PauseMode::Live
    });
    let manifest = owner.scratch.read(&id).unwrap();
    for source in Source::ALL {
        let segments: Vec<_> = manifest.segments(source).collect();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[1].offset_frames, 80_000);
        assert_eq!(segments[1].track.frames, 16_000);
        let pcm = owner
            .scratch
            .read_segment_frames(&id, &segments[1], 0, 16_000)
            .unwrap();
        assert!(pcm.iter().all(|sample| *sample >= 0.0));
    }
    // A whole-source resume has closed lending. Only a later, explicit mic-only
    // mute may lend; the system source keeps running.
    assert!(arbiter.try_acquire(Holder::Dictation).is_none());
    let resumed = owner.recording_controls().unwrap();
    assert_eq!(
        (resumed.mic, resumed.pause),
        (MicMode::Recording, PauseMode::Live)
    );
    assert!(!owner.set_edge_mic_muted(original.stamp, true));
    assert!(owner.set_edge_mic_muted(resumed.stamp, true));
    assert!(!owner.set_edge_mic_muted(resumed.stamp, true));
    assert!(!owner.set_paused(&id, 1, true));
    wait_until(|| {
        poll_without_open(&owner, &id).unwrap();
        owner.snapshot().mic_mode == Some(MicMode::Muted)
    });
    assert!(!owner.snapshot().pause_ready);
    let dictation = arbiter.try_acquire(Holder::Dictation).unwrap();
    assert!(!owner.set_paused(&id, 1, true));
    assert!(!owner.set_mic_muted(&id, false));
    let muted = owner.recording_controls().unwrap();
    assert_eq!(muted.mic, MicMode::Muted);
    assert!(!muted.mic_ready && !muted.pause_ready);
    assert!(!owner.set_edge_mic_muted(muted.stamp, false));
    assert!(owner.snapshot().mic_dictation_active);
    mac.push(&vec![0.375; 16_000], origin + 6_000_000_000);
    drop(dictation);
    assert_eq!(owner.snapshot().mic_mode, Some(MicMode::Muted));
    assert!(owner.recording_controls().unwrap().mic_ready);
    assert!(owner.set_edge_mic_muted(muted.stamp, false));
    assert!(arbiter.try_acquire(Holder::Dictation).is_none());
    let (tx, rx) = std::sync::mpsc::channel();
    owner
        .poll_mic_control_with(&id, move |config, lease, fence| {
            let (mic, input) = synthetic_meeting_mic(config.path, lease, fence, false);
            tx.send(input).unwrap();
            Ok(mic)
        })
        .unwrap();
    let mut resumed_mic = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    wait_until(|| {
        poll_without_open(&owner, &id).unwrap();
        owner.lock().session.as_ref().unwrap().mic.is_some()
    });
    resumed_mic.push(&vec![0.25; 16_000], origin + 7_000_000_000);
    let mut markers = 0;
    wait_until(|| {
        owner.check_sources(&id, &mut markers).unwrap();
        owner.snapshot().mic_mode == Some(MicMode::Recording)
    });
    assert!(owner.snapshot().pause_ready);
    // Same pause epoch and same live recording again, but a different mic
    // segment: a click from before the mic mute/resume is not current consent.
    assert!(!owner.set_edge_mic_muted(resumed.stamp, true));
    assert!(!owner.set_edge_paused(resumed.stamp, true));
    assert!(owner.set_paused(&id, 1, true));
    wait_until(|| {
        poll().unwrap();
        owner.snapshot().pause_mode == PauseMode::Paused
    });
    assert!(arbiter.try_acquire(Holder::Dictation).is_none());
    let session = owner.lock().session.take().unwrap();
    let FinishOutcome::Sealed { manifest } = seal_session(&owner.scratch, session, None) else {
        panic!("paused stop should seal")
    };
    assert_eq!(manifest.duration_frames(), 128_000);
    let mic_segments: Vec<_> = manifest.segments(Source::Microphone).collect();
    let mac_segments: Vec<_> = manifest.segments(Source::MacAudio).collect();
    assert_eq!(mic_segments.len(), 3);
    assert_eq!(mic_segments[2].offset_frames, 112_000);
    assert_eq!(mac_segments.len(), 2);
    assert_eq!(mac_segments[1].track.frames, 32_000);
    assert!(arbiter.try_acquire(Holder::Dictation).is_some());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn whole_pause_close_failure_never_publishes_paused_or_loses_prefix() {
    use crate::adapters::system_audio::synthetic_system_audio;
    let root = temp_root("pair-pause-failure");
    let (owner, id, _, mut mic, origin) = mic_control_fixture(&root);
    let (system, mut mac) = synthetic_system_audio(
        owner.scratch.track_path(&id, Source::MacAudio),
        Arc::default(),
        true,
        false,
    );
    owner.lock().session.as_mut().unwrap().mac = Some(system);
    mic.push(&vec![0.25; 160], origin);
    mac.push(&vec![0.5; 160], origin);
    assert!(owner.set_paused(&id, 0, true));
    let mut error = None;
    wait_until(|| {
        error = owner
            .poll_pause_control_with(&id, |_, _, _, _, _, _| panic!("unexpected reopen"))
            .err();
        error.is_some()
    });
    assert_eq!(error, Some(ErrorCode::SourceLost));
    assert_eq!(owner.snapshot().pause_mode, PauseMode::Pausing);
    let session = owner.lock().session.take().unwrap();
    let FinishOutcome::Draft { manifest, code } = seal_session(&owner.scratch, session, error)
    else {
        panic!("failed closure must interrupt")
    };
    assert_eq!(code, ErrorCode::SourceLost);
    assert_eq!(manifest.track(Source::Microphone).frames, 160);
    assert_eq!(manifest.track(Source::MacAudio).frames, 160);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn stop_during_pair_reopen_cancels_both_and_never_admits_reserved_files() {
    use crate::adapters::audio::synthetic_meeting_mic;
    use crate::adapters::system_audio::synthetic_system_audio;
    let root = temp_root("pair-stop-reopen");
    let (owner, id, _, mut mic, origin) = mic_control_fixture(&root);
    let (system, mut mac) = synthetic_system_audio(
        owner.scratch.track_path(&id, Source::MacAudio),
        Arc::default(),
        true,
        true,
    );
    owner.lock().session.as_mut().unwrap().mac = Some(system);
    mic.push(&vec![0.25; 160], origin);
    mac.push(&vec![0.5; 160], origin);
    assert!(owner.set_paused(&id, 0, true));
    wait_until(|| {
        owner
            .poll_pause_control_with(&id, |_, _, _, _, _, _| panic!("unexpected reopen"))
            .unwrap();
        owner.snapshot().pause_mode == PauseMode::Paused
    });
    assert!(owner.set_paused(&id, 1, false));
    let (tx, rx) = std::sync::mpsc::channel();
    owner
        .poll_pause_control_with(&id, move |config, path, _, lease, mic_fence, mac_fence| {
            let (mic, mut input) =
                synthetic_meeting_mic(config.path, lease, Arc::clone(&mic_fence), false);
            let (mac, mut system) =
                synthetic_system_audio(path, Arc::clone(&mac_fence), false, true);
            tx.send((Arc::clone(&mic_fence), Arc::clone(&mac_fence)))
                .unwrap();
            while !mic_fence.load(Ordering::Acquire) || !mac_fence.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            input.push(&[-0.75; 160], origin + 2_000_000_000);
            system.push(&[-0.75; 160], origin + 2_000_000_000);
            Ok((mic, mac))
        })
        .unwrap();
    let (mic_fence, mac_fence) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let session = owner.lock().session.take().unwrap();
    let FinishOutcome::Sealed { manifest } = seal_session(&owner.scratch, session, None) else {
        panic!("explicit stop should retain prior capture")
    };
    assert!(mic_fence.load(Ordering::Acquire) && mac_fence.load(Ordering::Acquire));
    assert!(manifest.later_segments.is_empty());
    assert_eq!(manifest.track(Source::Microphone).frames, 160);
    assert_eq!(manifest.track(Source::MacAudio).frames, 160);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn missing_pair_close_results_recover_both_initial_prefixes() {
    let root = temp_root("pair-timeout-recovery");
    let scratch = Scratch::new(root.join("meetings"));
    let id = uuid::Uuid::new_v4().to_string();
    let mut manifest = draft(&scratch, &id, wall_now_ms(), 0);
    manifest.state = DraftState::Recording;
    scratch.write_manifest(&manifest).unwrap();
    write_track(&scratch, &id, Source::Microphone, &[123; 160]);
    write_track(&scratch, &id, Source::MacAudio, &[456; 320]);
    let FinishOutcome::Draft { manifest, code } =
        finish_session_tracks(&scratch, manifest, None, None, Some(ErrorCode::SourceLost))
    else {
        panic!("both prefixes must survive timeout")
    };
    assert_eq!(code, ErrorCode::SourceLost);
    assert_eq!(manifest.track(Source::Microphone).frames, 160);
    assert_eq!(manifest.track(Source::MacAudio).frames, 320);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn failed_pair_resume_never_arms_a_partial_source() {
    use crate::adapters::system_audio::synthetic_system_audio;
    let root = temp_root("pair-resume-refused");
    let (owner, id, _, mut mic, origin) = mic_control_fixture(&root);
    let (system, mut mac) = synthetic_system_audio(
        owner.scratch.track_path(&id, Source::MacAudio),
        Arc::default(),
        true,
        true,
    );
    owner.lock().session.as_mut().unwrap().mac = Some(system);
    mic.push(&vec![0.25; 160], origin);
    mac.push(&vec![0.5; 160], origin);
    assert!(owner.set_paused(&id, 0, true));
    wait_until(|| {
        owner
            .poll_pause_control_with(&id, |_, _, _, _, _, _| panic!("unexpected reopen"))
            .unwrap();
        owner.snapshot().pause_mode == PauseMode::Paused
    });
    assert!(owner.set_paused(&id, 1, false));
    owner
        .poll_pause_control_with(&id, move |_, path, _, _, _, mac_fence| {
            // Playback opened disarmed, but the second source is refused.
            let (mac, mut input) = synthetic_system_audio(path, mac_fence, false, true);
            input.push(&[-0.75; 160], origin + 2_000_000_000);
            drop(mac);
            Err(ErrorCode::MicrophoneDenied)
        })
        .unwrap();
    let mut error = None;
    wait_until(|| {
        error = owner
            .poll_pause_control_with(&id, |_, _, _, _, _, _| panic!("unexpected retry"))
            .err();
        error.is_some()
    });
    assert_eq!(error, Some(ErrorCode::MicrophoneDenied));
    assert_eq!(owner.snapshot().pause_mode, PauseMode::Resuming);
    let session = owner.lock().session.take().unwrap();
    assert!(session.mic.is_none() && session.mac.is_none());
    let FinishOutcome::Draft { manifest, .. } = seal_session(&owner.scratch, session, error) else {
        panic!("partial refusal must interrupt")
    };
    assert!(manifest.later_segments.is_empty());
    assert_eq!(manifest.track(Source::Microphone).frames, 160);
    assert_eq!(manifest.track(Source::MacAudio).frames, 160);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn remove_final_utterances_invalidates_notes_and_all_future_outputs() {
    use murmur_core::meeting_notes::{Citation, Kind};
    use murmur_core::meetings::{SubtitleFormat, TurnId};
    let root = temp_root("remove-turns");
    let (meetings, store) = coordinator(&root, true);
    meetings.set_enabled(true);
    let row = finished_row_for(&manifest("redaction", wall_now_ms(), 160_000));
    let turns = [
        TurnRow {
            ordinal: TurnId(2),
            ..turn(Source::Microphone, 0, 16_000, "public first")
        },
        TurnRow {
            ordinal: TurnId(7),
            ..turn(Source::MacAudio, 32_000, 48_000, "秘密の合意しました。")
        },
        TurnRow {
            ordinal: TurnId(19),
            ..turn(Source::Microphone, 64_000, 80_000, "public last")
        },
    ];
    store
        .insert_meeting_with_markers(&row, &turns, &[2000])
        .unwrap();
    store
        .save_notes(
            &row.id,
            0,
            &turns,
            &[Citation {
                kind: Kind::Decision,
                turn: TurnId(7),
                bytes: 0..turns[1].text.len(),
            }],
            &CancelToken::new(),
        )
        .unwrap();
    meetings.reload();
    assert!(!meetings.remove_turns(&row.id, 0, &[TurnId(7)]).unwrap());
    meetings.select(Some(row.id.clone()));
    let epoch = meetings.content_epoch();
    assert!(
        !meetings
            .remove_turns(&row.id, 0, &[TurnId(7), TurnId(999)])
            .unwrap()
    );
    assert!(
        !meetings
            .remove_turns(&row.id, 0, &[TurnId(7), TurnId(7)])
            .unwrap()
    );
    assert_eq!(meetings.content_epoch(), epoch);
    assert_eq!(store.meeting_turns(&row.id).unwrap(), turns);
    assert!(meetings.remove_turns(&row.id, 0, &[TurnId(7)]).unwrap());
    assert_eq!(meetings.content_epoch(), epoch + 1);
    let detail = meetings.detail(&row.id).unwrap().unwrap();
    assert_eq!(detail.summary.content_revision, 1);
    assert_eq!(detail.summary.turns, 2);
    assert_eq!(detail.turns, [turns[0].clone(), turns[2].clone()]);
    assert_eq!(detail.markers[0].at_ms, 2000);
    assert_eq!(detail.notes, notes::Status::Idle);
    assert!(
        store
            .save_notes(&row.id, 0, &turns, &[], &CancelToken::new())
            .is_err()
    );
    assert!(!meetings.remove_turns(&row.id, 0, &[TurnId(19)]).unwrap());
    assert!(meetings.search("秘密").unwrap().is_empty());
    assert!(!meetings.markdown(&row.id, true).unwrap().contains("秘密"));
    assert!(
        meetings
            .publish(&row.id, 0, true, || panic!("stale publication ran"))
            .unwrap()
            .is_none()
    );
    assert_eq!(meetings.publish(&row.id, 1, true, || 42).unwrap(), Some(42));
    for (format, ext) in [
        (ExportFormat::Markdown, "md"),
        (ExportFormat::Subtitles(SubtitleFormat::Srt), "srt"),
        (ExportFormat::Subtitles(SubtitleFormat::WebVtt), "vtt"),
    ] {
        let stale = root.join(format!("stale.{ext}"));
        assert_eq!(
            meetings.export_selected_revision(&row.id, 0, true, format, &stale),
            Err(ExportError::Unavailable)
        );
        assert!(!stale.exists());
        let new = root.join(format!("new.{ext}"));
        meetings
            .export_selected_revision(&row.id, 1, true, format, &new)
            .unwrap();
        let text = std::fs::read_to_string(new).unwrap();
        assert!(
            text.contains("public first") && text.contains("public last") && !text.contains("秘密")
        );
    }
    assert!(
        store.complete_meeting(&row, &turns).is_err(),
        "stale retry must not restore removed turns"
    );
    assert!(
        meetings
            .remove_turns(&row.id, 1, &[TurnId(2), TurnId(19)])
            .unwrap()
    );
    let detail = meetings.detail(&row.id).unwrap().unwrap();
    assert_eq!(detail.summary.content_revision, 2);
    assert!(detail.turns.is_empty());
    assert_eq!(detail.summary.turns, 0);
    assert_eq!(detail.markers[0].at_ms, 2000);
    assert!(meetings.search("public").unwrap().is_empty());
    assert_eq!(
        meetings.export_selected_revision(
            &row.id,
            2,
            true,
            ExportFormat::Markdown,
            &root.join("empty.md")
        ),
        Err(ExportError::Unavailable)
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn slow_selected_publication_does_not_block_other_meeting_controls() {
    use murmur_core::meetings::TurnId;
    use std::sync::mpsc;
    use std::time::Duration;
    let root = temp_root("removal-gate-runtime");
    let (meetings, store) = coordinator(&root, true);
    meetings.set_enabled(true);
    for id in ["publishing", "unrelated"] {
        let row = finished_row_for(&manifest(id, wall_now_ms(), 80_000));
        store
            .insert_meeting(&row, &[turn(Source::Microphone, 0, 16_000, "fixture")])
            .unwrap();
    }
    meetings.reload();
    meetings.select(Some("publishing".into()));
    let (entered, wait_entered) = mpsc::channel();
    let (release, wait_release) = mpsc::channel();
    let running = meetings.clone();
    let output = std::thread::spawn(move || {
        running
            .publish("publishing", 0, true, || {
                entered.send(()).unwrap();
                wait_release.recv_timeout(Duration::from_secs(3)).unwrap();
            })
            .unwrap()
    });
    wait_entered.recv_timeout(Duration::from_secs(3)).unwrap();
    let (done, wait_done) = mpsc::channel();
    let other = meetings.clone();
    let controls = std::thread::spawn(move || {
        assert!(!other.remove_turns("publishing", 0, &[TurnId(0)]).unwrap());
        assert!(
            !other.delete("publishing"),
            "an admitted output keeps the existing meeting"
        );
        assert_eq!(other.snapshot().state, State::Idle);
        other.select(Some("unrelated".into()));
        assert!(other.remove_turns("unrelated", 0, &[TurnId(0)]).unwrap());
        other.set_enabled(false);
        assert!(!other.snapshot().enabled);
        done.send(()).unwrap();
    });
    wait_done.recv_timeout(Duration::from_secs(1)).unwrap();
    release.send(()).unwrap();
    controls.join().unwrap();
    assert_eq!(output.join().unwrap(), Some(()));
    assert_eq!(store.meeting_turns("publishing").unwrap().len(), 1);
    assert!(store.meeting_turns("unrelated").unwrap().is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn retry_admission_rejects_a_draft_deleted_during_scratch_read() {
    let root = temp_root("retry-admission-redaction");
    let (meetings, store) = coordinator(&root, true);
    meetings.set_enabled(true);
    let now = wall_now_ms();
    let draft = manifest("draft-race", now, 80_000);
    let row = draft_row(&draft, Some(ErrorCode::Shutdown));
    store.insert_meeting(&row, &[]).unwrap();
    assert!(meetings.retry_target_current(&row.id, now));
    assert!(!meetings.retry_target_current(
        &row.id,
        row.ended_at_ms + meetings::AUDIO_RETENTION_MS as i64 + 1
    ));
    // Simulate the explicit delete between an earlier retry check and locked admission.
    meetings.delete(&row.id);
    assert!(!meetings.retry_target_current(&row.id, now));
    assert!(store.meeting(&row.id).unwrap().is_none());
    let finalized = finished_row_for(&draft);
    assert!(store.write_meeting(&finalized, &[], &[], true).is_err());
    assert!(store.meeting(&row.id).unwrap().is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn changing_completed_policy_revokes_pending_outputs_but_never_an_existing_file() {
    use meetings::CompletedRetention;
    let root = temp_root("retention-publication");
    let (m, store) = coordinator(&root, true);
    m.set_enabled(true);
    let id = uuid::Uuid::new_v4().to_string();
    let capture = manifest(&id, wall_now_ms() - 2 * 86_400_000, 160_000);
    let turn = turn(Source::Microphone, 0, 16000, "retention fixture");
    store
        .insert_meeting_with_markers(&finished_row_for(&capture), &[turn], &[10])
        .unwrap();
    m.reload();
    m.select(Some(id.clone()));
    let p = m
        .preview_completed_retention(CompletedRetention::One)
        .unwrap();
    assert_eq!(p.count(), 1);
    let earlier = root.join("already-exported.md");
    m.export_markdown(&id, true, &earlier).unwrap();
    let earlier_bytes = std::fs::read(&earlier).unwrap();
    let epoch = m.content_epoch();
    assert!(m.apply_completed_retention(&p).unwrap());
    assert_ne!(m.content_epoch(), epoch);
    assert!(m.detail(&id).unwrap().is_none());
    assert!(m.search("fixture").unwrap().is_empty());
    let mut published = false;
    assert!(
        m.publish(&id, 0, false, || published = true)
            .unwrap()
            .is_none()
    );
    assert!(!published);
    assert_eq!(
        m.export_selected_revision(&id, 0, true, ExportFormat::Markdown, &root.join("stale.md")),
        Err(ExportError::Unavailable)
    );
    assert!(!root.join("stale.md").exists());
    assert_eq!(std::fs::read(&earlier).unwrap(), earlier_bytes);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn crash_after_retention_commit_does_not_resurrect_completed_scratch_as_interrupted() {
    use meetings::CompletedRetention;
    let root = temp_root("retention-scratch-fence");
    let (_, store) = coordinator(&root, true);
    let scratch = Scratch::new(root.join("meetings"));
    let now = wall_now_ms();
    let id = uuid::Uuid::new_v4().to_string();
    // The capture started >1 day ago but ended <24h ago, so its orphan draft would be retryable.
    let capture = draft(&scratch, &id, now - 86_400_001, 160_000);
    store
        .insert_meeting(
            &finished_row_for(&capture),
            &[turn(Source::Microphone, 0, 16000, "fixture")],
        )
        .unwrap();
    let p = store
        .preview_retention(CompletedRetention::One, now)
        .unwrap();
    assert!(store.apply_retention(&p, now).unwrap());
    assert!(
        scratch.read(&id).is_ok(),
        "simulate death between SQLite commit and filesystem cleanup"
    );
    scan_drafts(&store, &scratch, now);
    assert!(store.meeting(&id).unwrap().is_none());
    assert!(scratch.read(&id).is_err());
    assert!(!store.meeting_ids().unwrap().contains(&id));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn explicit_outline_is_revision_bound_and_never_releases_a_replacement_job() {
    use chapters::Error;
    use murmur_core::ports::Generated;
    let root = temp_root("chapter-scope");
    let (meetings, store) = coordinator(&root, true);
    let row = finished_row_for(&manifest(
        &uuid::Uuid::new_v4().to_string(),
        wall_now_ms(),
        64_000,
    ));
    let a = turn(Source::Microphone, 0, 12_000, "議題を確認。");
    let mut b = turn(Source::MacAudio, 16_000, 48_000, "次は予算。");
    b.ordinal = meetings::TurnId(1);
    let turns = [a, b];
    store.insert_meeting(&row, &turns).unwrap();
    meetings.set_enabled(true);
    meetings.select(Some(row.id.clone()));
    let epoch = meetings.content_epoch();
    let start = || meetings.begin_chapters(&row.id, 0, epoch);
    let reply = || Generated {
        text: "1:1\n2:1".into(),
        truncated: false,
    };
    let stale = start().unwrap();
    assert!(start().is_none());
    assert!(meetings.begin_notes(&row.id).is_none());
    meetings.select(None);
    meetings.select(Some(row.id.clone()));
    let fresh = start().unwrap();
    assert_eq!(
        stale.run_using(|_, _| panic!("cancelled before inference")),
        Err(Error::Changed)
    );
    assert!(start().is_none());
    let chapters = fresh.run_using(|_, _| Ok(reply())).unwrap();
    assert_eq!(
        (chapters.len(), chapters[1].turn, chapters[1].start_ms),
        (2, turns[1].ordinal, 1000)
    );
    assert!(store.meeting_notes(&row.id, &turns).unwrap().is_none());
    assert_eq!(store.meeting_turns(&row.id).unwrap(), turns);

    // A removal while the model responds must reject all of its output.
    let job = start().unwrap();
    assert_eq!(
        job.run_using(|_, _| {
            assert!(
                meetings
                    .remove_turns(&row.id, 0, &[turns[0].ordinal])
                    .unwrap()
            );
            Ok(reply())
        }),
        Err(Error::Changed)
    );
    assert!(start().is_none());
    assert_eq!(
        meetings
            .begin_chapters(&row.id, 0, meetings.content_epoch())
            .unwrap()
            .run_using(|_, _| panic!("stale revision")),
        Err(Error::Changed)
    );
    let removed = meetings
        .begin_chapters(&row.id, 1, meetings.content_epoch())
        .unwrap();
    assert!(meetings.delete(&row.id));
    assert_eq!(
        removed.run_using(|_, _| panic!("deleted")),
        Err(Error::Changed)
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn expired_outline_never_sends_even_a_single_turn_to_the_model() {
    let root = temp_root("chapter-expiry");
    let (m, store) = coordinator(&root, true);
    m.set_enabled(true);
    let row = finished_row_for(&manifest(
        "expired",
        library::cutoff(wall_now_ms()) - 1000,
        32_000,
    ));
    store
        .insert_meeting(&row, &[turn(Source::Microphone, 0, 16_000, "private")])
        .unwrap();
    m.select(Some(row.id.clone()));
    let job = m.begin_chapters(&row.id, 0, m.content_epoch()).unwrap();
    assert_eq!(
        job.run_using(|_, _| panic!("expired")),
        Err(chapters::Error::Changed)
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn chapters_honor_thirty_days_and_reject_model_response_after_shortening() {
    use chapters::Error;
    use murmur_core::{meetings::CompletedRetention, ports::Generated};
    let root = temp_root("chapter-retention-integration");
    let (m, store) = coordinator(&root, true);
    m.set_enabled(true);
    let p = m
        .preview_completed_retention(CompletedRetention::Thirty)
        .unwrap();
    assert!(m.apply_completed_retention(&p).unwrap());
    let row = finished_row_for(&manifest(
        &uuid::Uuid::new_v4().to_string(),
        wall_now_ms() - 9 * 86_400_000,
        64_000,
    ));
    store
        .insert_meeting(&row, &[turn(Source::Microphone, 0, 16_000, "ＡＰＩ　ﾊﾟﾈﾙ")])
        .unwrap();
    m.reload();
    m.select(Some(row.id.clone()));
    assert_eq!(m.search("API パネル").unwrap().len(), 1);
    let p = m.begin_chapters(&row.id, 0, m.content_epoch()).unwrap();
    let response = || Generated {
        text: "1:1".into(),
        truncated: false,
    };
    let outline = p.run_using(|_, _| Ok(response())).unwrap();
    assert_eq!(outline[0].turn, meetings::TurnId(0));
    let job = m.begin_chapters(&row.id, 0, m.content_epoch()).unwrap();
    assert_eq!(
        job.run_using(|_, _| {
            let shorten = m
                .preview_completed_retention(CompletedRetention::One)
                .unwrap();
            assert_eq!(shorten.count(), 1);
            assert!(m.apply_completed_retention(&shorten).unwrap());
            Ok(response())
        }),
        Err(Error::Changed)
    );
    assert!(m.search("API パネル").unwrap().is_empty());
    assert!(m.detail(&row.id).unwrap().is_none());
    std::fs::remove_dir_all(root).unwrap();
}

mod auto_handoff {
    use super::*;
    use crate::adapters::audio::{SyntheticMeetingInput, synthetic_meeting_mic};
    use crate::adapters::system_audio::{SyntheticSystemInput, synthetic_system_audio};
    use crate::mic_lease::MicArbiter;

    struct Fixture {
        owner: Arc<Meetings>,
        id: String,
        arbiter: Arc<MicArbiter>,
        mic: SyntheticMeetingInput,
        mac: SyntheticSystemInput,
        origin: u64,
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = temp_root("auto-handoff");
            let (owner, id, arbiter, mut mic, origin) = mic_control_fixture(&root);
            let (tap, mut mac) = synthetic_system_audio(
                owner.scratch.track_path(&id, Source::MacAudio),
                Arc::default(),
                true,
                true,
            );
            owner.lock().session.as_mut().unwrap().mac = Some(tap);
            mic.push(&[0.25; 320], origin);
            mac.push(&[0.5; 320], origin);
            assert!(owner.begin_dictation_handoff(CancelToken::new()).is_none());
            assert!(owner.set_dictation_handoff(&id, 0, true));
            Self {
                owner,
                id,
                arbiter,
                mic,
                mac,
                origin,
                root,
            }
        }

        fn close_and_grant(&self) -> (Arc<MicLease>, handoff::ReturnGuard) {
            let (grant, guard) = self
                .owner
                .begin_dictation_handoff(CancelToken::new())
                .unwrap();
            assert!(self.arbiter.try_acquire(Holder::Dictation).is_none());
            wait_until(|| {
                poll_without_open(&self.owner, &self.id).unwrap();
                self.owner.snapshot().mic_mode == Some(MicMode::Muted)
            });
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            assert_eq!(grant.device_id, "synthetic-input");
            let lease = runtime.block_on(grant.wait()).unwrap();
            assert!(self.arbiter.try_acquire(Holder::Dictation).is_none());
            assert!(self.owner.snapshot().mic_dictation_active);
            (lease, guard)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Some(s) = self.owner.lock().session.take() {
                drop(s);
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn clean_close_returns_only_to_the_original_mic_and_mac_playback_never_stops() {
        let mut f = Fixture::new();
        let (lease, guard) = f.close_and_grant();
        assert!(guard.opened());
        assert!(
            f.owner
                .begin_dictation_handoff(CancelToken::new())
                .is_none()
        );
        let during = f.origin + 1_000_000_000;
        f.mic.push(&[-0.75; 320], during);
        f.mac.push(&[0.5; 320], during);
        assert_eq!(
            f.owner
                .scratch
                .read(&f.id)
                .unwrap()
                .track(Source::Microphone)
                .frames,
            320
        );
        drop(lease);
        // No public lending between a normal dictation stop and the ticketed return.
        assert!(f.arbiter.try_acquire(Holder::Dictation).is_none());
        guard.finished(true);
        let (tx, rx) = std::sync::mpsc::channel();
        f.owner
            .poll_mic_control_with(&f.id, move |cfg, lease, fence| {
                assert_eq!(cfg.required_device_id.as_deref(), Some("synthetic-input"));
                let (mic, input) = synthetic_meeting_mic(cfg.path, lease, fence, false);
                tx.send(input).unwrap();
                Ok(mic)
            })
            .unwrap();
        let mut next = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        next.push(&[-0.75; 320], during);
        wait_until(|| {
            poll_without_open(&f.owner, &f.id).unwrap();
            f.owner.lock().session.as_ref().unwrap().mic.is_some()
        });
        next.push(&[0.25; 320], during + 1_000_000_000);
        f.mac.push(&[0.5; 320], during + 1_000_000_000);
        let mut n = 0;
        wait_until(|| {
            f.owner.check_sources(&f.id, &mut n).unwrap();
            f.owner.snapshot().mic_mode == Some(MicMode::Recording)
        });
        let session = f.owner.lock().session.take().unwrap();
        let FinishOutcome::Sealed { manifest } = seal_session(&f.owner.scratch, session, None)
        else {
            panic!("not sealed")
        };
        let segments: Vec<_> = manifest.segments(Source::Microphone).collect();
        assert_eq!(segments.len(), 2);
        for segment in segments {
            let pcm = f
                .owner
                .scratch
                .read_segment_frames(&f.id, &segment, 0, 320)
                .unwrap();
            assert_eq!(pcm.len(), 320);
            assert!(pcm.iter().all(|s| *s >= 0.0));
        }
        assert_eq!(manifest.track(Source::MacAudio).frames, 960);
    }

    #[test]
    fn cancellation_permission_loss_and_changed_consent_do_not_reopen() {
        for reason in [
            "cancel",
            "failed-close",
            "permission",
            "mute",
            "pause",
            "revoke",
        ] {
            let f = Fixture::new();
            let (lease, guard) = f.close_and_grant();
            assert!(guard.opened());
            match reason {
                "revoke" => {
                    assert!(!f.owner.set_dictation_handoff("other", 1, false));
                    assert!(f.owner.set_dictation_handoff(&f.id, 1, false));
                    assert!(!f.owner.set_dictation_handoff(&f.id, 0, true));
                }
                "mute" => assert!(f.owner.set_mic_muted(&f.id, true)),
                "pause" => assert!(!f.owner.set_paused(&f.id, 0, true)),
                "cancel" => guard.abort(),
                _ => {}
            }
            drop(lease);
            guard.finished(reason != "failed-close");
            f.owner
                .poll_mic_checked(
                    &f.id,
                    || reason != "permission",
                    |_, _, _| panic!("unexpected reopen"),
                )
                .unwrap();
            assert_eq!(f.owner.snapshot().mic_mode, Some(MicMode::Muted));
            assert!(!f.owner.snapshot().auto_mic_return_pending);
            assert!(f.owner.lock().session.as_ref().unwrap().mac.is_some());
        }
    }

    #[test]
    fn opt_out_while_reservation_is_persisted_prevents_queueing_a_hardware_open() {
        let f = Fixture::new();
        let (lease, guard) = f.close_and_grant();
        assert!(guard.opened());
        drop(lease);
        guard.finished(true);
        let (index, gate, manifest) = {
            let mut inner = f.owner.lock();
            let s = inner.session.as_mut().unwrap();
            assert!(s.lease.as_ref().unwrap().try_block_dictation());
            let index = s.manifest.reserve_mic_segment().unwrap();
            s.mic_control.index = index;
            s.mic_control.mode = MicMode::Resuming;
            (
                index,
                s.mic_control.handoff.as_ref().unwrap().fence(),
                s.manifest.clone(),
            )
        };
        // The lock drops to write the reservation; revoke in that exact window.
        f.owner.scratch.write_manifest(&manifest).unwrap();
        assert!(f.owner.set_dictation_handoff(&f.id, 1, false));
        assert!(gate.load(Ordering::Acquire));
        f.owner
            .enqueue_reserved_mic(
                &f.id,
                index,
                Some(gate),
                || true,
                |_, _, _| panic!("revoked open"),
            )
            .unwrap();
        assert_eq!(f.owner.snapshot().mic_mode, Some(MicMode::Muted));
        assert!(f.owner.scratch.read(&f.id).unwrap().can_reserve_mic());
        assert!(
            !f.owner
                .scratch
                .segment_path(&f.id, Source::Microphone, index)
                .unwrap()
                .exists()
        );
    }

    #[test]
    fn a_revoked_inflight_or_newly_lost_input_never_arms_or_leaks_a_sample() {
        for lose in [false, true] {
            let f = Fixture::new();
            let (lease, guard) = f.close_and_grant();
            assert!(guard.opened());
            drop(lease);
            guard.finished(true);
            let (send, recv) = std::sync::mpsc::channel();
            let (resume, wait) = std::sync::mpsc::channel();
            f.owner
                .poll_mic_control_with(&f.id, move |cfg, lease, fence| {
                    let (mic, input) = synthetic_meeting_mic(cfg.path, lease, fence.clone(), false);
                    send.send((input, fence)).unwrap();
                    wait.recv_timeout(Duration::from_secs(5)).unwrap();
                    Ok(mic)
                })
                .unwrap();
            let (mut input, fence) = recv.recv_timeout(Duration::from_secs(5)).unwrap();
            if lose {
                input.lost.store(true, Ordering::Release);
            } else {
                assert!(f.owner.set_mic_muted(&f.id, true));
                assert!(fence.load(Ordering::Acquire)); // immediately; the ticker hasn't run again.
            }
            input.push(&[-0.75; 320], f.origin + 1_000_000_000);
            resume.send(()).unwrap();
            wait_until(|| {
                poll_without_open(&f.owner, &f.id).unwrap();
                f.owner.snapshot().mic_mode == Some(MicMode::Muted)
            });
            let manifest = f.owner.scratch.read(&f.id).unwrap();
            assert_eq!(manifest.segments(Source::Microphone).count(), 1);
            assert_eq!(manifest.track(Source::Microphone).frames, 320);
            let s = f.owner.lock();
            assert!(s.session.as_ref().unwrap().mic.is_none());
            assert!(s.session.as_ref().unwrap().mac.is_some());
        }
    }

    #[test]
    fn loss_after_arm_before_the_first_prefix_keeps_the_mac_tap_recording() {
        let mut f = Fixture::new();
        let (lease, guard) = f.close_and_grant();
        assert!(guard.opened());
        drop(lease);
        guard.finished(true);
        let (tx, rx) = std::sync::mpsc::channel();
        f.owner
            .poll_mic_control_with(&f.id, move |cfg, lease, fence| {
                let (mic, input) = synthetic_meeting_mic(cfg.path, lease, fence, false);
                tx.send(input).unwrap();
                Ok(mic)
            })
            .unwrap();
        let input = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        wait_until(|| {
            poll_without_open(&f.owner, &f.id).unwrap();
            f.owner.lock().session.as_ref().unwrap().mic.is_some()
        });
        input.lost.store(true, Ordering::Release);
        assert!(!f.owner.check_sources(&f.id, &mut 0).unwrap());
        assert_eq!(f.owner.snapshot().state, State::Recording);
        assert_eq!(f.owner.snapshot().mic_mode, Some(MicMode::Muted));
        assert!(!f.owner.snapshot().mic_control_ready);
        assert!(!f.owner.snapshot().dictation_handoff_enabled);
        f.mac.push(&[0.5; 320], f.origin + 1_000_000_000);
        let s = f.owner.lock().session.take().unwrap();
        let FinishOutcome::Sealed { manifest } = seal_session(&f.owner.scratch, s, None) else {
            panic!("playback interrupted")
        };
        assert_eq!(manifest.track(Source::MacAudio).frames, 640);
    }

    #[test]
    fn key_released_while_waiting_never_receives_a_loan() {
        let f = Fixture::new();
        let token = CancelToken::new();
        let (grant, guard) = f.owner.begin_dictation_handoff(token.clone()).unwrap();
        drop(guard);
        assert!(token.is_cancelled());
        wait_until(|| {
            poll_without_open(&f.owner, &f.id).unwrap();
            f.owner.snapshot().mic_mode == Some(MicMode::Muted)
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        assert!(runtime.block_on(grant.wait()).is_none());
        assert!(!f.owner.snapshot().mic_dictation_active);
    }

    #[test]
    fn lost_route_during_automatic_return_keeps_playback_without_retrying() {
        let f = Fixture::new();
        let (lease, guard) = f.close_and_grant();
        assert!(guard.opened());
        drop(lease);
        guard.finished(true);
        f.owner
            .poll_mic_control_with(&f.id, |_, _, _| Err(ErrorCode::MicrophoneUnavailable))
            .unwrap();
        wait_until(|| {
            poll_without_open(&f.owner, &f.id).unwrap();
            !f.owner.snapshot().auto_mic_return_pending
        });
        let s = f.owner.snapshot();
        assert_eq!(s.state, State::Recording);
        assert!(!s.mic_control_ready);
        assert!(f.owner.lock().session.as_ref().unwrap().mac.is_some());
        assert!(f.arbiter.try_acquire(Holder::Dictation).is_none());
    }
}
