//! Real-time replay through the live reader and the actual on-device recognition lane.
use super::*;
use std::collections::BTreeMap;
use std::io::Write;
use std::time::Duration;

// Character differences from the authoritative ASR output, not ground-truth CER.
fn text_difference(left: &str, right: &str) -> usize {
    let chars = |s: &str| {
        s.chars()
            .filter(|c| {
                !c.is_whitespace()
                    && !c.is_ascii_punctuation()
                    && !matches!(c, '、' | '。' | '！' | '？')
            })
            .collect::<Vec<_>>()
    };
    let (left, right) = (chars(left), chars(right));
    let mut row = (0..=right.len()).collect::<Vec<_>>();
    for (i, a) in left.iter().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, b) in right.iter().enumerate() {
            let diagonal = previous + usize::from(a != b);
            previous = row[j + 1];
            row[j + 1] = diagonal.min(1 + row[j].min(previous));
        }
    }
    row[right.len()]
}

#[test]
#[ignore = "real-time Japanese replay; requires the existing Haas-ja v1.0 and Silero weights"]
fn japanese_preview_with_models_revises_live_and_leaves_final_turns_identical() {
    let root = temp_root("ja-live-replay");
    let scratch = Scratch::new(root.join("meetings"));
    let id = uuid::Uuid::new_v4().to_string();
    let hop = WINDOW as usize;
    let mut pcm = fixture("ja.wav");
    pcm.resize(3 * hop, 0);
    pcm.extend(fixture("ja60.wav").into_iter().take(5 * hop));
    assert_eq!(pcm.len(), 8 * hop);
    let manifest = draft(&scratch, &id, 1_000, pcm.len() as u64);
    let models = models_dir();
    let mut pipeline = pipeline(&models);
    pipeline.language = Language::Ja;
    let entry = catalog::find(catalog::DEFAULT_JA_MODEL).unwrap();
    pipeline.model = ModelSpec {
        entry,
        path: models.join(entry.file),
    };
    let inference = Inference::spawn(
        crate::adapters::engine::create_engine,
        crate::adapters::engine::create_vad,
    );
    let final_pass = || {
        for source in Source::ALL {
            write_track(&scratch, &id, source, &pcm);
        }
        let ProcessOutcome::Turned(turns) = process(
            &inference,
            &scratch,
            &manifest,
            &pipeline,
            &CancelToken::new(),
            None,
        ) else {
            panic!("missing final turns")
        };
        turns
    };
    let before = final_pass(); // warm both models before either replay
    let authoritative: String = before
        .iter()
        .filter(|t| t.source == Source::Microphone)
        .map(|t| t.text.as_str())
        .collect();
    for adaptive in [false, true] {
        let preview = Preview::default();
        let reader = reader(&id, &preview);
        let mut tail = Tail::default();
        let mut rows: [BTreeMap<u64, String>; 2] = Default::default();
        let mut durations = Vec::new();
        let mut updates: [Vec<u128>; 2] = Default::default();
        let mut calls = [0; 2];
        let mut skipped = [0; 2];
        let mut longest = 0;
        let clock = Instant::now();
        for source in Source::ALL {
            write_track(&scratch, &id, source, &[]);
        }
        std::thread::scope(|scope| {
            // An independent writer advances both tracks even if one source is mid-ASR.
            scope.spawn(|| {
                let mut files = Source::ALL.map(|source| {
                    std::fs::OpenOptions::new()
                        .append(true)
                        .open(scratch.track_path(&id, source))
                        .unwrap()
                });
                let frames = meetings::FRAME_HZ as usize / 10;
                for (index, chunk) in pcm.chunks(frames).enumerate() {
                    let target = Duration::from_millis(100 * (index as u64 + 1));
                    std::thread::sleep(target.saturating_sub(clock.elapsed()));
                    let bytes: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
                    for file in &mut files {
                        file.write_all(&bytes).unwrap();
                    }
                }
            });
            while tail.cursors.iter().any(|cursor| *cursor < pcm.len() as u64) {
                assert!(
                    clock.elapsed() < Duration::from_secs(60),
                    "replay reader stalled"
                );
                std::thread::sleep(POLL); // production Reader::run cadence, even after ASR
                if !adaptive {
                    tail.open = [None; 2];
                } // old independent 2s windows
                let old = tail.cursors;
                let start = Instant::now();
                let mut completed = Vec::new();
                reader
                    .poll(
                        &mut tail,
                        &scratch,
                        [reader.activated; 2],
                        &pipeline,
                        |req| {
                            longest = longest.max(req.pcm.len());
                            let result = inference.preview_window(req);
                            completed.push(clock.elapsed().as_millis()); // just before publication
                            result
                        },
                    )
                    .unwrap();
                if completed.is_empty() {
                    continue;
                }
                // Report the cost of completing the pair separately from individual updates.
                if completed.len() == 2 {
                    durations.push(start.elapsed().as_millis());
                }
                let mut completed = completed.into_iter();
                let snap = preview.display.lock().unwrap();
                for source in Source::ALL {
                    let i = usize::from(source.order());
                    let advanced = (tail.cursors[i] - old[i]) / WINDOW;
                    if advanced == 0 {
                        continue;
                    }
                    let published = completed.next().unwrap();
                    calls[i] += 1;
                    skipped[i] += advanced - 1;
                    let mut changed = false;
                    for row in snap.rows.iter().filter(|r| r.source == source) {
                        if rows[i].get(&row.anchor_frame) != Some(&row.raw.text) {
                            rows[i].insert(row.anchor_frame, row.raw.text.clone());
                            changed = true;
                        }
                    }
                    if changed {
                        updates[i].push(published);
                    }
                }
                assert!(completed.next().is_none());
            }
        });
        durations.sort_unstable();
        let median = |v: &[u128]| v.get(v.len() / 2).copied().unwrap_or(0);
        for source in Source::ALL {
            let i = usize::from(source.order());
            assert!(!rows[i].is_empty());
            let mut gaps: Vec<_> = updates[i].windows(2).map(|w| w[1] - w[0]).collect();
            gaps.sort_unstable();
            let merged = rows[i].values().map(String::as_str).collect::<String>();
            eprintln!(
                "ja-live adaptive={adaptive} source={source:?}: first_ms={:?}, update_gap_median_ms={}, max_gap_ms={:?}, dual_poll_median_ms={}, max_dual_poll_ms={:?}, calls={}, skipped_hops={}, longest_frames={longest}, paragraphs={}, character_edits_to_final={}, both_keywords={}",
                updates[i].first(),
                median(&gaps),
                gaps.last(),
                median(&durations),
                durations.last(),
                calls[i],
                skipped[i],
                rows[i].len(),
                text_difference(&merged, &authoritative),
                merged.contains("公園") && merged.contains("コーヒー")
            );
            assert_eq!(calls[i] + skipped[i], 8);
            if adaptive {
                assert!(longest as u64 <= MAX_CONTEXT);
                assert!(updates[i].len() >= 2);
                assert!(merged.contains("公園"));
            }
        }
        assert_eq!(
            before,
            final_pass(),
            "preview must not affect final words or timing"
        );
    }
    inference.shutdown(Duration::from_secs(15));
    std::fs::remove_dir_all(root).unwrap();
}
