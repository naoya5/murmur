//! History -> Reformat with only synthetic dictations and an injected copy sink.
use super::*;
use crate::views::history::reformat::{Choice, Preview};
use murmur_core::settings::{DictationStyle as Style, HistoryRetention};

#[test]
fn history_reformats_raw_and_named_modes_without_updating_history_or_active_mode() {
    for (lang, ja) in [(UiLanguage::En, false), (UiLanguage::Ja, true)] {
        let source = "um, testing the panel";
        let entry = TranscriptRow {
            language: Some(Language::En),
            raw_text: Some(source.into()),
            pre_refine_text: Some("different earlier text".into()),
            ..row("r", 1, "original delivered text")
        };
        let mut settings = Settings {
            onboarding_completed: true,
            ui_language: lang,
            ..Default::default()
        };
        let id = settings
            .dictation_modes
            .save_mode(None, "Work", Style::Plain)
            .unwrap();
        let mut screen = Screen::sized(
            "history-reformat",
            settings.clone(),
            std::slice::from_ref(&entry),
            (1160., 1060.),
        );
        screen.press("nav-history");
        assert!(!screen.has("hist-reformat-panel"));
        screen.press("hist-reformat");
        assert!(screen.has("hist-reformat-panel"));
        let text = screen.text();
        assert!(text.contains(if ja {
            "元の文 · 音声認識の出力"
        } else {
            "Source · recognizer output"
        }));
        assert!(text.contains(source) && text.contains("Testing the panel."));
        assert!(!text.contains("different earlier text"));
        screen.press("hist-reformat-modes-trigger");
        screen.press(&format!("option-history-mode-{id}"));
        assert!(screen.text().contains("Um, testing the panel"));
        let draft = &screen.rt.state.history.reformat;
        let preview = draft.preview.as_ref().unwrap();
        let copied = std::cell::RefCell::new(String::new());
        assert!(
            super::super::history_reformat::copy_checked(
                &screen.services,
                preview,
                || false,
                |body| {
                    *copied.borrow_mut() = body.to_owned();
                    Ok(())
                }
            )
            .is_ok()
        );
        assert!(*copied.borrow() == "Um, testing the panel");
        assert!(screen.services.store().get("r").unwrap().as_ref() == Some(&entry));
        assert_eq!(
            screen.services.settings().dictation_modes,
            settings.dictation_modes
        );
        screen.press("nav-home");
        screen.press("nav-history");
        assert!(!screen.has("hist-reformat-panel"));
    }
}

#[test]
fn fallback_sources_have_distinct_labels_and_languages_and_no_empty_copy() {
    let mut entry = translated("x", 1, "saved english", "日本語の文");
    entry.raw_text = Some("  ".into());
    let settings = Settings {
        onboarding_completed: true,
        ui_language: UiLanguage::En,
        ..Default::default()
    };
    let screen_for = |r: &TranscriptRow| {
        let mut screen = Screen::sized(
            "reformat-fallback",
            settings.clone(),
            std::slice::from_ref(r),
            (1160., 970.),
        );
        screen.press("nav-history");
        screen.press("hist-reformat");
        screen
    };
    let screen = screen_for(&entry);
    assert!(
        screen
            .text()
            .contains("Source · saved text before cleanup or translation")
    );
    assert!(screen.text().contains("日本語の文。"));
    entry.pre_refine_text = None;
    let screen = screen_for(&entry);
    assert!(
        screen
            .text()
            .contains("Source · saved result (original unavailable)")
    );
    assert!(screen.text().contains("Saved english."));
    entry.raw_text = Some("um".to_owned());
    entry.language = Some(Language::En);
    let screen = screen_for(&entry);
    assert!(screen.text().contains("This style leaves no text to copy."));
    assert!(
        screen
            .rt
            .state
            .history
            .reformat
            .preview
            .as_ref()
            .unwrap()
            .output()
            .is_none()
    );
    entry.status = TranscriptStatus::Failed;
    assert!(Preview::build(&entry, &settings, Choice::default()).is_none());
    entry.status = TranscriptStatus::Recovered;
    assert!(Preview::build(&entry, &settings, Choice::default()).is_none());
}

#[test]
fn stale_mode_secure_input_expiry_and_deleted_rows_never_reach_clipboard() {
    use super::super::history_reformat::copy_checked;
    let mut settings = Settings {
        onboarding_completed: true,
        ..Default::default()
    };
    let id = settings
        .dictation_modes
        .save_mode(None, "Mail", Style::Casual)
        .unwrap();
    let row = row("private", 2 * 24 * 60, "テストです");
    let p = Preview::build(&row, &settings, Choice::Named(id)).unwrap();
    let screen = Screen::new(
        "reformat-copy-gates",
        settings.clone(),
        std::slice::from_ref(&row),
    );
    let calls = std::cell::Cell::new(0);
    let copy = |_: &str| {
        calls.set(calls.get() + 1);
        Ok(())
    };
    assert!(copy_checked(&screen.services, &p, || true, copy).is_err());
    let checks = std::cell::Cell::new(0);
    assert!(
        copy_checked(
            &screen.services,
            &p,
            || {
                let n = checks.get();
                checks.set(n + 1);
                n > 0
            },
            copy
        )
        .is_err()
    );
    let mut short = settings.clone();
    short.history_retention = HistoryRetention::Days { days: 1 };
    screen.services.replace_settings(short);
    assert!(copy_checked(&screen.services, &p, || false, copy).is_err());
    let mut edited = settings.clone();
    edited
        .dictation_modes
        .save_mode(Some(id), "Mail", Style::Plain)
        .unwrap();
    screen.services.replace_settings(edited.clone());
    assert!(copy_checked(&screen.services, &p, || false, copy).is_err());
    edited.dictation_modes.remove(id);
    screen.services.replace_settings(edited);
    assert!(copy_checked(&screen.services, &p, || false, copy).is_err());
    screen.services.replace_settings(settings);
    screen.services.store().delete(&row.id).unwrap();
    assert!(copy_checked(&screen.services, &p, || false, copy).is_err());
    assert_eq!(calls.get(), 0);
}

#[test]
fn bounded_unicode_comparison_copies_the_complete_result_and_wont_reopen_a_deleted_row() {
    let body = format!("{}終端", "あ".repeat(480));
    let r = row("paged", 2, &body);
    let mut screen = Screen::sized(
        "reformat-long",
        Settings {
            onboarding_completed: true,
            ..Default::default()
        },
        &[r],
        (1280., 2400.),
    );
    screen.press("nav-history");
    screen.press("hist-reformat");
    assert!(screen.has("hist-reformat-pages"));
    screen.press("hist-reformat-next");
    assert!(screen.text().contains("2 / 2") && screen.text().contains("終端。"));
    let full = screen.rt.state.history.reformat.preview.clone().unwrap();
    assert!(full.output() == Some(format!("{body}。").as_str()));
    screen.services.store().delete("paged").unwrap();
    screen.update(Main::reload);
    assert!(!screen.has("hist-reformat-panel"));
    assert!(screen.rt.state.history.reformat.preview.is_none());
}
