use super::*;
use crate::meetings::tests::{coordinator, draft, fixture, models_dir, temp_root, write_track};
use crate::meetings::{ProcessOutcome, Session, process};
use murmur_core::meetings::{Event, MeetingId};
use murmur_core::ports::ModelSpec;
use murmur_core::{Language, catalog};
use std::path::Path;
use std::time::Instant;

fn pipeline(models: &Path) -> Pipeline {
    let spec = |id| {
        let entry = catalog::find(id).unwrap();
        ModelSpec {
            entry,
            path: models.join(entry.file),
        }
    };
    Pipeline {
        language: Language::En,
        model: spec(catalog::DEFAULT_EN_MODEL),
        vad: spec(catalog::VAD_MODEL),
        vocabulary: Arc::from([]),
        dictionary: Vec::new(),
        apply_dictionary: false,
        remove_fillers: true,
        final_punctuation: true,
    }
}

fn reader(id: &str, preview: &Preview) -> Reader {
    Reader {
        owner: Weak::new(),
        id: id.to_owned(),
        activated: 1_000_000_001,
        cancel: preview.cancel.clone(),
        display: Arc::clone(&preview.display),
    }
}

fn fake() -> MeetingWindowText {
    MeetingWindowText {
        raw: RawTranscript {
            text: "redaction sentinel".into(),
            languages: vec![],
        },
        span: 800..9600,
    }
}

#[test]
fn preview_tracks_trim_preroll_skip_backlog_and_never_repeat_partial_windows() {
    let root = temp_root("preview-tail");
    let scratch = Scratch::new(root.join("meetings"));
    let id = uuid::Uuid::new_v4().to_string();
    draft(&scratch, &id, 1_000, 0);
    let preview = Preview::default();
    let reader = reader(&id, &preview);
    let mut tail = Tail::default();
    let pipeline = pipeline(&root);
    // Mac starts one second before the microphone. A slow reader skipped two mic windows.
    let mut mac = vec![0_i16; 16_000];
    mac.extend(vec![16_384; 32_000]);
    write_track(&scratch, &id, Source::MacAudio, &mac);
    write_track(&scratch, &id, Source::Microphone, &vec![16_384; 96_080]);
    let mut poll = || {
        reader.poll(&mut tail, &scratch, [1_000_000_001, 1], &pipeline, |req| {
            assert_eq!(req.pcm.len(), 32_000);
            assert!(req.pcm.iter().all(|n| *n == 0.5));
            Ok(Some(fake()))
        })
    };
    poll().unwrap();
    poll().unwrap();
    let snapshot = preview.display.lock().unwrap().clone();
    assert_eq!(snapshot.rows.len(), 2);
    assert_eq!(snapshot.rows[0].source, Source::Microphone);
    assert_eq!(snapshot.rows[0].start_frame, 64_800);
    assert_eq!(snapshot.rows[1].source, Source::MacAudio);
    assert_eq!(snapshot.rows[1].start_frame, 800);
    assert!(!format!("{snapshot:?}").contains("sentinel"));
    // Re-enabling after five seconds must not replay audio from earlier in the call.
    let late = Reader {
        activated: 6_000_000_001,
        ..reader
    };
    late.poll(
        &mut Tail::default(),
        &scratch,
        [1_000_000_001, 1],
        &pipeline,
        |_| panic!("old audio"),
    )
    .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_uncooperative_result_cannot_outlive_its_preview_and_rows_are_bounded() {
    let pipeline = pipeline(Path::new(""));
    let preview = Preview::default();
    let cancel = preview.cancel.clone();
    let window = Window {
        source: Source::Microphone,
        start: 0,
        pcm: vec![0.5; 32_000],
    };
    let result = window
        .recognize(&pipeline, &cancel, |_| {
            drop(preview);
            Ok(Some(fake()))
        })
        .unwrap();
    assert!(result.is_none());
    let mut snapshot = PreviewSnapshot::default();
    for start_frame in 0..80 {
        snapshot.publish(Caption {
            source: Source::Microphone,
            anchor_frame: start_frame,
            start_frame,
            updating: false,
            raw: Arc::new(fake().raw),
        });
    }
    assert_eq!(snapshot.rows.len(), MAX_ROWS);
    assert_eq!(snapshot.rows[0].start_frame, 79);
    let display = Mutex::new(snapshot);
    unavailable(&display);
    assert!(display.lock().unwrap().rows.is_empty());
}

fn words(text: &str, end: usize) -> Option<MeetingWindowText> {
    Some(MeetingWindowText {
        raw: RawTranscript {
            text: text.into(),
            languages: vec![],
        },
        span: 0..end,
    })
}

#[test]
fn live_reader_revises_the_same_passage_and_preserves_repeats_both_sources_and_boundaries() {
    let root = temp_root("preview-passages");
    let scratch = Scratch::new(root.join("meetings"));
    let id = uuid::Uuid::new_v4().to_string();
    draft(&scratch, &id, 1_000, 0);
    let preview = Preview::default();
    let reader = reader(&id, &preview);
    let mut tail = Tail::default();
    let pipeline = pipeline(&root);
    let hop = WINDOW as usize;
    let mut tick = |n: usize, expected: [usize; 2], texts: [Option<(&str, usize)>; 2]| {
        for source in Source::ALL {
            write_track(&scratch, &id, source, &vec![16_384; n * hop]);
        }
        let mut i = 0;
        reader
            .poll(
                &mut tail,
                &scratch,
                [reader.activated; 2],
                &pipeline,
                |req| {
                    let len = req.pcm.len();
                    assert_eq!(len, expected[i] * hop);
                    let out = texts[i].and_then(|(text, gap)| words(text, len - gap));
                    i += 1;
                    Ok(out)
                },
            )
            .unwrap();
        assert_eq!(i, 2);
        preview.display.lock().unwrap().rows.clone()
    };

    let first = tick(
        1,
        [1, 1],
        [Some(("来週の打ち合。", 0)), Some(("the API", 0))],
    );
    assert!(first.iter().all(|r| r.updating)); // punctuation at the cut is not a pause
    let next = tick(
        2,
        [2, 2],
        [
            Some(("来週の打ち合わせは、はい、はい。", SENTENCE_PAUSE as usize)),
            Some(("the API API v2 endpoint", 0)),
        ],
    );
    assert_eq!(next.len(), 2);
    assert_eq!(next[0].raw.text, "来週の打ち合わせは、はい、はい。");
    assert_eq!(next[1].raw.text, "the API API v2 endpoint");
    assert!(!next[0].updating && next[1].updating);
    let third = tick(3, [1, 3], [Some(("四時です", PAUSE as usize)), None]);
    assert_eq!(third.len(), 3);
    assert!(third.iter().all(|r| !r.updating)); // empty result keeps the previous Mac passage
    let _ = tick(4, [1, 2], [Some(("保留", 0)), None]);
    // A slow reader skips stale hops, does not bridge the gap and keeps the prior words.
    let delayed = tick(7, [1, 1], [Some(("別の発言", 0)), None]);
    assert!(delayed.iter().any(|r| r.raw.text == "保留" && !r.updating));
    assert_eq!(delayed[0].anchor_frame, 6 * WINDOW);
    // No endless growth on uninterrupted speech, even if it never emits punctuation.
    let _ = tick(8, [2, 2], [Some(("long", 0)), None]);
    let _ = tick(9, [3, 2], [Some(("longer", 0)), None]);
    let capped = tick(10, [4, 2], [Some(("unpunctuated phrase", 0)), None]);
    assert!(!capped[0].updating);
    let fresh = tick(11, [1, 2], [Some(("new passage", 0)), None]);
    assert_eq!(fresh[0].anchor_frame, 10 * WINDOW);
    // The first clipped Mac syllable returned None. Its unpublished audio is available
    // to recover the complete next word; silence does not erase or duplicate earlier text.
    let recovered = tick(12, [2, 2], [None, Some(("スケジュール", PAUSE as usize))]);
    assert!(recovered.iter().any(|r| r.source == Source::MacAudio
        && r.anchor_frame == 10 * WINDOW
        && r.raw.text == "スケジュール"));
    assert_eq!(
        Window {
            source: Source::Microphone,
            start: 0,
            pcm: vec![0.0; hop]
        }
        .recovery_anchor(),
        None
    );
    assert!(sentence_end("「もういい？」  "));
    assert!(!sentence_end("途中、"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn preview_toggle_is_recording_only_and_failure_leaves_the_capture_alone() {
    let root = temp_root("preview-state");
    let (owner, store) = coordinator(&root, true);
    let id = uuid::Uuid::new_v4().to_string();
    owner.set_preview(&id, true);
    assert!(owner.preview(&id).is_none());
    owner.set_enabled(true);
    let manifest = draft(&owner.scratch, &id, 1_000, 0);
    {
        let mut inner = owner.lock();
        let generation = inner.machine.generation();
        inner
            .machine
            .step(
                generation,
                Event::Start {
                    id: MeetingId(1),
                    now_ms: 1_000,
                },
            )
            .unwrap();
        let generation = inner.machine.generation();
        for source in Source::ALL {
            inner
                .machine
                .step(generation, Event::SourceReady { source })
                .unwrap();
        }
        inner.session = Some(Session {
            id: id.clone(),
            mic: None,
            mic_control: crate::meetings::MicControl::default(),
            pause: Default::default(),
            mac: None,
            manifest,
            lease: None,
            started_at: Instant::now(),
            ticking: Arc::default(),
            ticker: None,
            preview: None,
        });
    }
    assert!(owner.preview(&id).is_none());
    assert!(owner.recording_generation_for(&id).is_some());
    assert!(owner.recording_generation_for("stale-capture").is_none());
    owner.set_preview("stale-capture", true);
    assert!(owner.preview(&id).is_none());
    owner.set_preview(&id, true);
    assert!(owner.preview("stale-capture").is_none());
    // No App/model in this fixture. The user still gets Stop and no early DB row.
    assert!(owner.preview(&id).unwrap().unavailable);
    owner.set_preview(&id, false);
    assert_eq!(owner.snapshot().state, State::Recording);
    assert!(owner.preview(&id).is_none());
    owner.set_preview(&id, true);
    owner.stop_with(None, true);
    assert!(owner.preview(&id).is_none());
    assert!(store.list_meetings(10).unwrap().is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "runs local Parakeet and Silero models on a two-track fixture"]
fn preview_with_models_then_reconcile_from_the_original_tracks() {
    let root = temp_root("preview-metal");
    let scratch = Scratch::new(root.join("meetings"));
    let id = uuid::Uuid::new_v4().to_string();
    let pcm = fixture("en.wav");
    let manifest = draft(&scratch, &id, 1_000, pcm.len() as u64);
    let pipeline = pipeline(&models_dir());
    let inference = Inference::spawn(
        crate::adapters::engine::create_engine,
        crate::adapters::engine::create_vad,
    );
    let final_pass = || {
        process(
            &inference,
            &scratch,
            &manifest,
            &pipeline,
            &CancelToken::new(),
            None,
        )
    };
    for source in Source::ALL {
        write_track(&scratch, &id, source, &pcm);
    }
    let baseline = final_pass();
    let preview = Preview::default();
    let reader = reader(&id, &preview);
    let mut tail = Tail::default();
    for n in (32_000..pcm.len()).step_by(32_000) {
        for source in Source::ALL {
            write_track(&scratch, &id, source, &pcm[..n]);
        }
        reader
            .poll(
                &mut tail,
                &scratch,
                [reader.activated; 2],
                &pipeline,
                |req| inference.preview_window(req),
            )
            .unwrap();
    }
    let snapshot = preview.display.lock().unwrap().clone();
    drop(preview);
    for source in Source::ALL {
        write_track(&scratch, &id, source, &pcm);
    }
    let result = final_pass();
    inference.shutdown(Duration::from_secs(15));
    let (ProcessOutcome::Turned(before), ProcessOutcome::Turned(turns)) = (baseline, result) else {
        panic!("no final turns")
    };
    assert_eq!(
        before, turns,
        "source, words and frame boundaries must match"
    );
    for source in Source::ALL {
        assert!(snapshot.rows.iter().any(|row| row.source == source));
        assert!(turns.iter().any(|turn| turn.source == source));
    }
    eprintln!(
        "{} preview windows; {} final turns",
        snapshot.rows.len(),
        turns.len()
    );
    std::fs::remove_dir_all(root).unwrap();
}

mod replay;
