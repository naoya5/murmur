use super::*;
use crate::views::annotation_review::Admission;
use murmur_core::annotations::Mark;
use murmur_runtime::adapters::{draw, image};
use murmur_runtime::host::{AnnotationCard, AnnotationReview};
use std::time::{Duration, Instant};

const SIZE: (u32, u32) = (760, 520);
const WORDS: [&str; 2] = [
    "青いボタンを、カードの上に移してください。",
    "スクロール後の通知行に、時刻を追加してください。",
];

fn screen() -> Screen {
    let screen = Screen::sized(
        "annotations-review",
        Settings {
            annotations_enabled: true,
            annotations_review: true,
            onboarding_completed: true,
            ui_language: UiLanguage::Ja,
            ..Settings::default()
        },
        &[],
        (SIZE.0 as f32, SIZE.1 as f32),
    );
    screen.services.begin_review_epoch(7);
    screen
}

// Fixed generated shapes only: no window capture, permission prompt or clipboard access.
fn fixture(screen: &Screen) -> AnnotationReview {
    let mut cards = Vec::new();
    for (i, words) in WORDS.iter().enumerate() {
        let mut bitmap = image::Bitmap::new(600, 286).unwrap();
        for (n, pixel) in bitmap.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (n % 600, n / 600);
            let rgb = if x < 87 {
                [27, 41, 61]
            } else if (107..581).contains(&x) && (21..263).contains(&y) {
                if i == 0 && (132..264).contains(&x) && (176..208).contains(&y) {
                    [51, 101, 213]
                } else if i == 1 && (125..555).contains(&x) && (142..180).contains(&y) {
                    [213, 234, 245]
                } else if (131..537).contains(&x) && y > 65 && y % 32 < 2 {
                    [218, 224, 230]
                } else if (132..312).contains(&x) && (43..49).contains(&y) {
                    [60, 76, 94]
                } else {
                    [255, 255, 255]
                }
            } else {
                [239, 243, 248]
            };
            pixel[..3].copy_from_slice(&[rgb[2], rgb[1], rgb[0]]);
        }
        let n = i + 1;
        let marks = [Mark {
            keyframe: n,
            label: n as u32,
            t0_ms: 1100,
            t1_ms: 1400,
            strokes: vec![if i == 0 {
                vec![(0.20, 0.74), (0.44, 0.74), (0.46, 0.68)]
            } else {
                vec![(0.22, 0.52), (0.22, 0.62), (0.88, 0.62)]
            }],
        }];
        let dir = screen._scratch.path().join(format!("sample-{n}"));
        std::fs::create_dir(&dir).unwrap();
        let frames = [draw::FrameInput {
            n,
            picture: &bitmap,
            marks: &marks,
        }];
        let mut rendered = draw::render_for_delivery(&frames, &dir, true).unwrap();
        cards.push(AnnotationCard {
            number: n,
            caption: (*words).to_owned(),
            picture: rendered.previews.pop(),
        });
    }
    AnnotationReview { session: 7, cards }
}

fn screenshot(screen: &mut Screen, name: &str) {
    // Optional for documentation; ordinary CI asserts the real view tree without a GPU.
    let Some(dir) = std::env::var_os("MURMUR_ANNOTATION_FIXTURE_OUTPUT") else {
        return;
    };
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, SIZE.0, SIZE.1);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut screen.rt);
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    write_png(&dir.join(name), SIZE.0, SIZE.1, &target.read(&gpu.device)).unwrap();
}

#[test]
fn review_selects_one_timeline_pair_and_closes_without_pasting() {
    let mut screen = screen();
    let review = fixture(&screen);
    let settings = screen.services.settings();
    let admission = Admission::new(Instant::now() + Duration::from_secs(2));
    screen.rt.update(|main, tx| {
        assert!(main.load_annotation_review(review, settings, tx, &admission, || true))
    });
    assert!(admission.wait());
    screen.settle();
    assert!(screen.has("annotation-frame") && screen.has("annotation-copy-picture"));
    assert!(screen.text().contains(WORDS[0]) && !screen.text().contains(WORDS[1]));
    screenshot(&mut screen, "frame-1.png");
    screen
        .rt
        .update(|main, tx| main.select_review_with(7, 1, tx, || true));
    screen.settle();
    assert!(!screen.text().contains(WORDS[0]) && screen.text().contains(WORDS[1]));
    screenshot(&mut screen, "frame-2.png");
    screen.press("annotation-review-close");
    assert!(!screen.has("annotation-review") && !screen.text().contains(WORDS[1]));
}

#[test]
fn review_admission_rechecks_timeout_epoch_permissions_and_settings_after_preparation() {
    for case in [
        "timeout",
        "epoch",
        "permission",
        "settings",
        "confirm",
        "import",
    ] {
        let mut screen = screen();
        let settings = screen.services.settings();
        let services = screen.services.clone();
        let deadline = Instant::now() + Duration::from_secs(2);
        let admission = Admission::new(if case == "timeout" {
            Instant::now()
        } else {
            deadline
        });
        if case == "timeout" {
            assert!(!admission.wait());
        }
        let calls = std::cell::Cell::new(0);
        let review = fixture(&screen);
        screen.rt.update(|main, tx| {
            if case == "confirm" {
                main.ask_forget_haas_voice();
            }
            if case == "import" {
                main.imports.active = true;
            }
            let ok = main.load_annotation_review(review, settings.clone(), tx, &admission, || {
                let count = calls.get() + 1;
                calls.set(count);
                if count == 1 && case == "settings" {
                    services.replace_settings((*settings).clone());
                }
                if count == 1 && case == "epoch" {
                    services.begin_review_epoch(8);
                }
                !(count == 2 && case == "permission")
            });
            assert!(!ok);
            if case == "confirm" {
                assert!(main.confirm().is_some());
            }
            if case == "import" {
                assert!(main.imports.active);
            }
        });
        screen.settle();
        assert!(!screen.has("annotation-review") && !screen.text().contains(WORDS[0]));
    }
}

#[test]
fn spelling_review_never_rewrites_and_fences_every_manual_copy() {
    use crate::views::annotation_review::spelling::Action;
    use murmur_core::settings::{DictionaryEntry, DictionaryScope};
    let mut screen = screen();
    let mut settings = (*screen.services.settings()).clone();
    settings.dictionary.push(DictionaryEntry {
        id: "fixture".into(),
        written: "Rust".into(),
        readings: vec!["ラスト".into()],
        scope: DictionaryScope::Ja,
    });
    screen.services.replace_settings(settings);
    let settings = screen.services.settings();
    let mut review = fixture(&screen);
    review.cards[0].caption = "これでラストです。".into();
    let admission = Admission::new(Instant::now() + Duration::from_secs(2));
    screen.rt.update(|m, tx| {
        assert!(m.load_annotation_review(review, settings, tx, &admission, || true))
    });
    screen.settle();
    assert!(!screen.text().contains("Rust"));
    let mut copied = vec![];
    for (gen_id, action) in [(0, Action::Open), (0, Action::Copy(0))] {
        screen.rt.update(|m, tx| {
            m.spelling_with(
                (7, 0, gen_id),
                action,
                tx,
                || true,
                |_| panic!("unexpected copy"),
            )
        });
    }
    screen.settle();
    assert!(screen.has("annotation-spelling-copy-0"));
    assert!(screen.text().contains("Rust") && screen.text().contains("これでラストです。"));
    screen.rt.update(|m, tx| {
        m.spelling_with(
            (7, 0, 1),
            Action::Copy(0),
            tx,
            || true,
            |s| {
                copied.push(s.to_owned());
                true
            },
        )
    });
    assert_eq!(copied, ["Rust"]);
    screen
        .rt
        .update(|m, tx| m.spelling_with((7, 0, 1), Action::Dismiss, tx, || true, |_| panic!()));
    screen.settle();
    assert!(!screen.text().contains("Rust") && screen.text().contains("これでラストです。"));
    screen.rt.update(|m, tx| {
        m.spelling_with((7, 0, 2), Action::Open, tx, || true, |_| panic!());
        m.select_review_with(7, 1, tx, || true);
        m.select_review_with(7, 0, tx, || true);
        m.spelling_with(
            (7, 0, 3),
            Action::Copy(0),
            tx,
            || true,
            |_| panic!("stale card"),
        );
        let n = std::cell::Cell::new(0);
        m.spelling_with(
            (7, 0, 5),
            Action::Open,
            tx,
            || {
                n.set(n.get() + 1);
                n.get() == 1
            },
            |_| panic!("revoked"),
        );
    });
    screen.settle();
    assert!(!screen.has("annotation-review"));
}

#[test]
fn history_result_cannot_publish_across_annotation_admission_or_overwrite_term_copy() {
    use crate::views::annotation_review::spelling::Action;
    use murmur_core::settings::{DictionaryEntry, DictionaryScope};
    let mut screen = screen();
    let mut settings = (*screen.services.settings()).clone();
    settings.history_reformat_enabled = true;
    settings.dictionary.push(DictionaryEntry {
        id: "test".into(),
        written: "Rust".into(),
        readings: vec!["ラスト".into()],
        scope: DictionaryScope::Ja,
    });
    screen.services.replace_settings(settings);
    let settings = screen.services.settings();
    let mut review = fixture(&screen);
    review.cards[0].caption = "ラスト".into();
    let admission = Admission::new(Instant::now() + Duration::from_secs(2));
    let mut permit = None;
    let mut ticket = 0;
    screen.rt.update(|m, _| {
        m.tab = Tab::History;
        ticket = m.history.reformat.start("prior", Default::default());
        permit = Some(m.history.reformat.copy_permit());
    });
    let old = permit.unwrap();
    old.serialized(|| {
        screen.rt.update(|m, tx| {
            assert!(m.load_annotation_review(review, settings, tx, &admission, || true));
            assert!(!old.current() && !m.history.reformat.accepts(ticket));
            m.spelling_with((7, 0, 0), Action::Open, tx, || true, |_| panic!());
            m.spelling_with(
                (7, 0, 1),
                Action::Copy(0),
                tx,
                || true,
                |_| panic!("prior write in flight"),
            );
            assert_eq!(m.annotation_review.as_ref().unwrap().feedback, Some(false));
        });
    })
    .unwrap();
    assert!(
        old.serialized(|| panic!("queued obsolete History write"))
            .is_none()
    );
    let mut copied = None;
    screen.rt.update(|m, tx| {
        m.spelling_with(
            (7, 0, 1),
            Action::Copy(0),
            tx,
            || true,
            |term| {
                copied = Some(term.to_owned());
                true
            },
        );
        assert_eq!(m.annotation_review.as_ref().unwrap().feedback, Some(true));
        m.close_annotation_review();
        assert!(!old.current());
        assert!(m.history.reformat.copy_permit().current());
    });
    assert_eq!(copied.as_deref(), Some("Rust"));
}

#[test]
fn annotation_invalidates_deferred_raw_text_and_its_receipt_but_not_a_fresh_copy() {
    let mut screen = screen();
    let review = fixture(&screen);
    let settings = screen.services.settings();
    let admission = Admission::new(Instant::now() + Duration::from_secs(2));
    screen.rt.update(|m, tx| {
        let prior = m.prepare_plain_copy("older memo or transcript").unwrap();
        let receipt = prior.permit.clone();
        assert!(receipt.current());
        assert!(m.load_annotation_review(review, settings, tx, &admission, || true));
        assert!(!receipt.current());
        assert!(
            prior
                .write(
                    || panic!("stale OS query"),
                    |_| panic!("stale raw text published")
                )
                .is_none()
        );
        assert!(m.prepare_plain_copy("old control").is_none());
        m.finish_plain_copy(&receipt, Some(true));
        assert!(m.toasts.is_empty());
        m.close_annotation_review();
        m.finish_plain_copy(&receipt, Some(true));
        assert!(m.toasts.is_empty());
        let delayed = m
            .prepare_plain_copy("cancel during secure-input lookup")
            .unwrap();
        let ok = delayed.write(
            || {
                m.history.reformat.close();
                false
            },
            |_| panic!("revoked during OS check"),
        );
        assert!(ok.is_none());
        let denied = m.prepare_plain_copy("explicit but protected").unwrap();
        assert_eq!(
            denied.write(|| true, |_| panic!("secure input")),
            Some(false)
        );
        let fresh = m.prepare_plain_copy("explicit fresh memo").unwrap();
        let current = fresh.permit.clone();
        let ok = fresh.write(|| false, |s| s == "explicit fresh memo");
        assert_eq!(ok, Some(true));
        m.finish_plain_copy(&current, ok);
        assert_eq!(m.toasts.len(), 1);
    });
}
