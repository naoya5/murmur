//! Real-time replay through the live reader and the actual on-device recognition lane.
use super::*;
use std::collections::BTreeMap;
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
        let mut rows = BTreeMap::new();
        let mut durations = Vec::new();
        let mut updates = Vec::new();
        let mut hops_seen = 0;
        let mut calls = 0;
        let mut longest = 0;
        let clock = Instant::now();
        // Both inputs speak at once. Align to wall time, not a per-call counter. If the
        // two sequential requests take >2s, the reader advances to the latest hop.
        while hops_seen < 8 {
            let n = usize::try_from(clock.elapsed().as_millis() / 2000)
                .unwrap()
                .min(8);
            if n == hops_seen {
                std::thread::sleep(POLL);
                continue;
            }
            if !adaptive {
                tail.open = [None; 2];
            } // original fixed-window policy
            hops_seen = n;
            for source in Source::ALL {
                write_track(&scratch, &id, source, &pcm[..n * hop]);
            }
            let start = Instant::now();
            reader
                .poll(
                    &mut tail,
                    &scratch,
                    [reader.activated; 2],
                    &pipeline,
                    |req| {
                        calls += 1;
                        longest = longest.max(req.pcm.len());
                        inference.preview_window(req)
                    },
                )
                .unwrap();
            durations.push(start.elapsed().as_millis());
            let now = clock.elapsed().as_millis();
            let snap = preview.display.lock().unwrap();
            let mut changed = false;
            for row in &snap.rows {
                if row.source == Source::Microphone {
                    let value = row.raw.text.clone();
                    if rows.get(&row.anchor_frame) != Some(&value) {
                        rows.insert(row.anchor_frame, value);
                        changed = true;
                    }
                }
            }
            if changed {
                updates.push(now);
            }
        }
        assert!(!rows.is_empty());
        let mut gaps: Vec<_> = updates.windows(2).map(|w| w[1] - w[0]).collect();
        durations.sort_unstable();
        gaps.sort_unstable();
        let median = |v: &[u128]| v.get(v.len() / 2).copied().unwrap_or(0);
        let merged = rows.values().map(String::as_str).collect::<String>();
        eprintln!(
            "ja-live adaptive={adaptive}: first_ms={:?}, update_gap_median_ms={}, max_gap_ms={:?}, dual_poll_median_ms={}, max_poll_ms={:?}, decoder_calls={calls}/16, longest_frames={longest}, paragraphs={}, character_edits_to_final={}, both_keywords={}",
            updates.first(),
            median(&gaps),
            gaps.last(),
            median(&durations),
            durations.last(),
            rows.len(),
            text_difference(&merged, &authoritative),
            merged.contains("公園") && merged.contains("コーヒー")
        );
        if adaptive {
            assert!(longest as u64 <= MAX_CONTEXT);
            assert!(updates.len() >= 2);
            assert!(merged.contains("公園"));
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
