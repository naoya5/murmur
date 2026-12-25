use super::*;
#[cfg(target_os = "macos")]
use crate::meetings::tests::models_dir;
use crate::meetings::tests::{coordinator, temp_root};
use murmur_core::ports::RawTranscript;
use murmur_core::{Language, catalog};
#[cfg(target_os = "macos")]
use std::path::Path;

fn pipeline(language: Language, path: impl Fn(&str) -> PathBuf) -> Pipeline {
    let spec = |id| ModelSpec {
        entry: catalog::find(id).unwrap(),
        path: path(id),
    };
    Pipeline {
        language,
        model: spec(if language == Language::Ja {
            catalog::DEFAULT_JA_MODEL
        } else {
            catalog::DEFAULT_EN_MODEL
        }),
        vad: spec(catalog::VAD_MODEL),
        vocabulary: Arc::from([]),
        dictionary: Vec::new(),
        apply_dictionary: false,
        remove_fillers: true,
        final_punctuation: true,
    }
}
fn fixture_detail(id: ImportId) -> ImportDetail {
    ImportDetail {
        summary: ImportSummary {
            id,
            created_at_ms: wall_now_ms(),
            duration_frames: 16000,
            title: None,
            language: Language::Ja,
            turns: 1,
        },
        turns: vec![ImportTurn {
            ordinal: meetings::TurnId(0),
            start_frame: 0,
            end_frame: 16000,
            text: "合成音声".into(),
        }],
    }
}

#[test]
fn import_blocks_an_update_until_even_a_disabled_worker_exits() {
    let root = temp_root("import-update-admission");
    let (arc, _) = coordinator(&root, true);
    arc.set_enabled(true);
    assert!(!arc.audio_work_active());
    let job = Job::new();
    {
        let mut inner = arc.lock();
        inner.imports.job = Some(job.clone());
        inner.imports.status = ImportStatus::Converting;
    }
    assert_eq!(arc.activity(), None, "no live recording or menu activity");
    assert!(arc.audio_work_active());
    arc.set_enabled(false);
    assert!(job.cancelled());
    assert!(
        arc.audio_work_active(),
        "the actual worker still owns its slot"
    );
    arc.finish_import(&job, Err(ImportError::Cancelled));
    assert!(!arc.audio_work_active());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn only_current_enabled_uncancelled_job_can_publish_and_no_capture_is_created() {
    let root = temp_root("import-admission");
    let (arc, store) = coordinator(&root, true);
    arc.set_enabled(true);
    let old = Job::new();
    let new = Job::new();
    {
        let mut inner = arc.lock();
        inner.imports.job = Some(new.clone());
        inner.imports.status = ImportStatus::Converting;
    }
    assert!(!arc.can_suggest(), "no capture while import reserved");
    arc.finish_import(&old, Ok(fixture_detail(old.id.clone())));
    assert!(store.list_imports(0, 20).unwrap().is_empty());
    assert!(arc.snapshot().import_status.busy());
    arc.cancel_import(&old.id);
    assert!(!new.cancelled(), "stale stop cannot target a newer import");
    arc.cancel_import(&new.id);
    assert_eq!(arc.snapshot().import_status, ImportStatus::Cancelling);
    assert!(arc.lock().imports.busy());
    arc.finish_import(&new, Ok(fixture_detail(new.id.clone())));
    assert_eq!(
        arc.snapshot().import_status,
        ImportStatus::Failed(ImportError::Cancelled)
    );
    assert!(store.list_imports(0, 20).unwrap().is_empty());
    assert!(arc.can_suggest());

    let job = Job::new();
    arc.lock().imports.job = Some(job.clone());
    let consent_epoch = arc.import_epoch();
    arc.set_enabled(false);
    arc.set_enabled(true);
    assert!(
        !arc.lock().imports.accepts(consent_epoch),
        "old consent is invalidated on disable"
    );
    assert!(
        arc.lock().imports.busy(),
        "native completion has not arrived"
    );
    arc.finish_import(&job, Ok(fixture_detail(job.id.clone())));
    assert!(store.list_imports(0, 20).unwrap().is_empty());
    let panicked = Job::new();
    arc.lock().imports.job = Some(panicked.clone());
    arc.finish_import(
        &panicked,
        worker_result(|| panic!("synthetic worker unwind")),
    );
    assert!(!arc.lock().imports.busy());
    assert!(store.list_imports(0, 20).unwrap().is_empty());
    let job = Job::new();
    arc.lock().imports.job = Some(job.clone());
    arc.finish_import(&job, Ok(fixture_detail(job.id.clone())));
    assert_eq!(
        arc.snapshot().import_status,
        ImportStatus::Completed(job.id.clone())
    );
    assert!(arc.snapshot().records.is_empty());
    assert_eq!(store.list_meetings(50).unwrap(), []);
    let imported = arc.import_view(Some(&job.id)).unwrap().unwrap();
    assert_eq!(imported.detail.unwrap().turns[0].text, "合成音声");
    let epoch = arc.import_epoch();
    assert!(!arc.delete_import(&job.id, epoch.wrapping_sub(1)).unwrap());
    assert!(arc.delete_import(&job.id, epoch).unwrap());
    assert!(
        arc.import_view(Some(&job.id))
            .unwrap()
            .unwrap()
            .detail
            .is_none()
    );
    // A second, delayed completion cannot resurrect the row.
    arc.finish_import(&job, Ok(fixture_detail(job.id.clone())));
    assert!(store.list_imports(0, 20).unwrap().is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn mixed_windows_preserve_real_source_clock_and_fence_cancellation() {
    let p = pipeline(Language::Ja, |_| PathBuf::new());
    let job = Job::new();
    let total = meetings::frame_at(31_000);
    let mut requests = 0;
    let turns = transcribe_pcm(
        total,
        &p,
        &job,
        |from, to| Ok(vec![0.25; (to - from) as usize]),
        &mut |_| {},
        |request| {
            requests += 1;
            assert!(request.pcm.len() <= meetings::frame_at(meetings::WINDOW_MAX_MS) as usize);
            Ok(Some(MeetingWindowText {
                raw: RawTranscript {
                    text: "合成".into(),
                    languages: vec![],
                },
                span: 160..request.pcm.len(),
            }))
        },
    )
    .unwrap();
    assert!(requests > 2);
    assert_eq!(turns[0].start_frame, 160);
    assert_eq!(turns.last().unwrap().end_frame, total);
    assert!(turns.windows(2).all(|w| w[0].end_frame <= w[1].start_frame));
    assert!(import_text(&fixture_detail(job.id.clone()), true).contains("話者区別なし"));
    assert!(!import_text(&fixture_detail(job.id.clone()), false).contains("microphone"));
    let result = transcribe_pcm(
        total,
        &p,
        &job,
        |from, to| Ok(vec![0.0; (to - from) as usize]),
        &mut |_| {},
        |_| {
            job.cancel();
            Ok(None)
        },
    );
    assert_eq!(result, Err(ImportError::Cancelled));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "uses existing Japanese Haas and VAD model files, synthetic checked-in fixture only"]
fn real_japanese_wav_and_aac_import_through_local_asr() {
    let models = models_dir();
    let p = pipeline(Language::Ja, |id| {
        let path = models.join(catalog::find(id).unwrap().file);
        assert!(path.is_file(), "existing test model required");
        path
    });
    let root = temp_root("import-real").canonicalize().unwrap();
    let input = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/ja.wav")
        .canonicalize()
        .unwrap();
    let m4a = root.join("synthetic.m4a");
    let status = std::process::Command::new("/usr/bin/afconvert")
        .args(["-f", "m4af", "-d", "aac"])
        .arg(&input)
        .arg(&m4a)
        .status()
        .unwrap();
    assert!(status.success());
    let scratch = Scratch::new(root.join("meetings"));
    let inference = Inference::spawn(
        crate::adapters::engine::create_engine,
        crate::adapters::engine::create_vad,
    );
    let store = Store::open_in_memory().unwrap();
    let mut baseline = None;
    for source in [&input, &m4a] {
        let before = std::fs::read(source).unwrap();
        let modified = std::fs::metadata(source).unwrap().modified().unwrap();
        let job = Job::new();
        let selection = ImportSelection {
            selection: crate::adapters::import_audio::inspect(source).unwrap(),
        };
        let (frames, turns) = run_import(
            &scratch,
            &selection,
            &job,
            &p,
            |_| {},
            |request| inference.meeting_window(request),
        )
        .unwrap();
        assert!(!turns.is_empty());
        let text = turns
            .iter()
            .map(|t| t.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.contains("公園"), "expected fixture words");
        if let Some(expected) = &baseline {
            assert_eq!(expected, &text, "the AAC fixture transcribes identically");
        } else {
            baseline = Some(text);
        }
        let summary = ImportSummary {
            id: job.id.clone(),
            created_at_ms: wall_now_ms(),
            duration_frames: frames,
            title: None,
            language: Language::Ja,
            turns: turns.len() as u32,
        };
        store.insert_import(&summary, &turns).unwrap();
        let detail = store.import_detail(&job.id, 0).unwrap().unwrap();
        assert_eq!(detail.turns, turns);
        assert!(
            detail
                .turns
                .iter()
                .all(|t| t.start_frame < t.end_frame && t.end_frame <= frames)
        );
        eprintln!("synthetic import: frames={frames}, turns={}", turns.len());
        assert!(
            std::fs::read_dir(scratch.root()).unwrap().next().is_none(),
            "no named PCM survives"
        );
        assert_eq!(std::fs::read(source).unwrap(), before);
        assert_eq!(
            std::fs::metadata(source).unwrap().modified().unwrap(),
            modified
        );
    }
    inference.shutdown(Duration::from_secs(30));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn older_imports_remain_readable_and_deletable_beyond_first_page() {
    let root = temp_root("import-paging");
    let (arc, store) = coordinator(&root, true);
    arc.set_enabled(true);
    for _ in 0..51 {
        let id = ImportId::new();
        let detail = fixture_detail(id);
        store.insert_import(&detail.summary, &detail.turns).unwrap();
    }
    let mut expired = fixture_detail(ImportId::new());
    expired.summary.created_at_ms = library::cutoff(wall_now_ms()) - 1;
    store
        .insert_import(&expired.summary, &expired.turns)
        .unwrap();
    assert!(
        arc.import_view(Some(&expired.summary.id))
            .unwrap()
            .unwrap()
            .detail
            .is_none()
    );
    store
        .purge_imports_before(library::cutoff(wall_now_ms()))
        .unwrap();
    assert!(
        store
            .list_import_page(0, 100, 0)
            .unwrap()
            .iter()
            .all(|r| r.id != expired.summary.id)
    );
    let first = arc.import_page(None, 0).unwrap().unwrap();
    assert_eq!(first.records.len(), 50);
    assert!(first.has_more);
    let second = arc.import_page(None, IMPORT_PAGE_SIZE).unwrap().unwrap();
    assert_eq!(second.records.len(), 1);
    assert!(!second.has_more);
    let older = second.records[0].id.clone();
    assert!(first.records.iter().all(|r| r.id != older));
    assert!(
        arc.import_view(Some(&older))
            .unwrap()
            .unwrap()
            .detail
            .is_none()
    );
    assert!(
        arc.import_page(Some(&older), IMPORT_PAGE_SIZE)
            .unwrap()
            .unwrap()
            .detail
            .is_some()
    );
    assert!(arc.delete_import(&older, arc.import_epoch()).unwrap());
    assert!(
        arc.import_page(None, IMPORT_PAGE_SIZE)
            .unwrap()
            .unwrap()
            .records
            .is_empty()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn metadata_pin_deadline_reports_timeout_after_cooperative_checkpoint() {
    let elapsed = Instant::now()
        .checked_sub(PIN_TIMEOUT + Duration::from_secs(1))
        .unwrap();
    assert_eq!(
        MetadataPin::check_deadline(elapsed),
        Err(ImportError::Timeout)
    );
    let first = MetadataPin::try_acquire().unwrap();
    assert!(matches!(MetadataPin::try_acquire(), Err(ImportError::Busy)));
    drop(first);
    assert!(MetadataPin::try_acquire().is_ok());
}
