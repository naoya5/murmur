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
        assert!(!screen.has("hist-reformat"), "opt-in is off by default");
        screen.press("nav-settings");
        let privacy = if ja {
            i18n::JA.settings.privacy_tab
        } else {
            i18n::EN.settings.privacy_tab
        };
        screen.press(&format!("tab-{privacy}"));
        screen.press("settings-history-reformat");
        assert!(screen.services.settings().history_reformat_enabled);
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
                &draft.copy_permit(),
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
        history_reformat_enabled: true,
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
        history_reformat_enabled: true,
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
    let gate = crate::views::history::reformat::Draft::default();
    let permit = gate.copy_permit();
    let calls = std::cell::Cell::new(0);
    let copy = |_: &str| {
        calls.set(calls.get() + 1);
        Ok(())
    };
    assert!(copy_checked(&screen.services, &p, &permit, || true, copy).is_err());
    let checks = std::cell::Cell::new(0);
    assert!(
        copy_checked(
            &screen.services,
            &p,
            &permit,
            || {
                let n = checks.get();
                checks.set(n + 1);
                n > 0
            },
            copy
        )
        .is_err()
    );
    let mut disabled = settings.clone();
    disabled.history_reformat_enabled = false;
    screen.services.replace_settings(disabled);
    assert!(copy_checked(&screen.services, &p, &permit, || false, copy).is_err());
    let mut short = settings.clone();
    short.history_retention = HistoryRetention::Days { days: 1 };
    screen.services.replace_settings(short);
    assert!(copy_checked(&screen.services, &p, &permit, || false, copy).is_err());
    let mut edited = settings.clone();
    edited
        .dictation_modes
        .save_mode(Some(id), "Mail", Style::Plain)
        .unwrap();
    screen.services.replace_settings(edited.clone());
    assert!(copy_checked(&screen.services, &p, &permit, || false, copy).is_err());
    edited.dictation_modes.remove(id);
    screen.services.replace_settings(edited);
    assert!(copy_checked(&screen.services, &p, &permit, || false, copy).is_err());
    screen.services.replace_settings(settings);
    screen.services.store().delete(&row.id).unwrap();
    assert!(copy_checked(&screen.services, &p, &permit, || false, copy).is_err());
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
            history_reformat_enabled: true,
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

#[test]
fn delayed_copy_cannot_overwrite_a_newer_choice_or_survive_close() {
    use super::super::history_reformat::copy_checked;
    use crate::views::history::reformat::Draft;
    use std::{
        sync::{Mutex, mpsc},
        time::Duration,
    };

    let settings = Settings {
        onboarding_completed: true,
        history_reformat_enabled: true,
        ..Default::default()
    };
    let row = row("copy-order", 1, "テスト");
    let first = Preview::build(&row, &settings, Choice::Builtin(Style::Plain)).unwrap();
    let second = Preview::build(&row, &settings, Choice::Builtin(Style::Polished)).unwrap();
    let screen = Screen::new("copy-order", settings, std::slice::from_ref(&row));
    let sink = Mutex::new(Vec::new());
    let write = |text: &str| {
        sink.lock().unwrap().push(text.to_owned());
        Ok(())
    };
    let mut draft = Draft::default();
    let stale = draft.copy_permit();
    let latest = draft.copy_permit();
    assert!(copy_checked(&screen.services, &second, &latest, || false, write).is_ok());
    assert!(copy_checked(&screen.services, &first, &stale, || false, write).is_err());
    let closed = draft.copy_permit();
    draft.close();
    assert!(copy_checked(&screen.services, &first, &closed, || false, write).is_err());
    assert!(*sink.lock().unwrap() == ["テスト。"]);

    // Simulate an OS write already in progress: issuing/selecting is nonblocking, and even
    // then a later explicit copy lands last. No system pasteboard is touched.
    let services = &*screen.services;
    let (started, entered) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    let wait = Duration::from_secs(5);
    std::thread::scope(|scope| {
        let active = draft.copy_permit();
        let first = &first;
        let earlier = scope.spawn(move || {
            copy_checked(
                services,
                first,
                &active,
                || false,
                |body| {
                    started.send(()).unwrap();
                    paused.recv_timeout(wait).unwrap();
                    write(body)
                },
            )
        });
        entered.recv_timeout(wait).unwrap();
        let later = draft.copy_permit();
        let second = &second;
        let later = scope.spawn(move || copy_checked(services, second, &later, || false, write));
        resume.send(()).unwrap();
        assert!(earlier.join().unwrap().is_ok());
        assert!(later.join().unwrap().is_ok());
    });
    assert!(*sink.lock().unwrap() == ["テスト。", "テスト", "テスト。"]);
}

#[test]
fn delayed_notifications_do_not_close_a_current_preview_or_redisplay_a_revoked_one() {
    let mut settings = Settings {
        onboarding_completed: true,
        ..Default::default()
    };
    let disabled = settings.clone();
    settings.history_reformat_enabled = true;
    let mut screen = Screen::sized(
        "reformat-stale-notice",
        settings.clone(),
        &[row("i", 1, "原文")],
        (1160., 1000.),
    );
    screen.press("nav-history");
    screen.press("hist-reformat");
    screen.update(Main::settings_changed);
    assert!(screen.has("hist-reformat-panel"));
    screen.services.replace_settings(disabled);
    screen.update(Main::settings_changed);
    assert!(!screen.has("hist-reformat"));
    assert!(screen.rt.state.history.reformat.preview.is_none());
}

#[test]
fn delayed_general_settings_writes_cannot_restore_revoked_consent_on_disk_or_in_memory() {
    use murmur_runtime::{adapters::settings_file, settings_apply};
    let settings = Settings {
        onboarding_completed: true,
        ..Default::default()
    };
    let screen = Screen::new("reformat-consent-transaction", settings, &[]);
    let services = &screen.services;
    // Reproduce the ordering exactly: a tray/other settings writer takes an enabled
    // snapshot, the explicit opt-out commits, then the delayed general write commits.
    settings_apply::set_history_reformat_enabled(services, true).unwrap();
    let mut stale = (*services.settings()).clone();
    settings_apply::set_history_reformat_enabled(services, false).unwrap();
    stale.sounds = !stale.sounds;
    let saved =
        settings_apply::edit(&SilentHost, services, None, |s| s.sounds = stale.sounds).unwrap();
    assert!(!saved.history_reformat_enabled && !services.settings().history_reformat_enabled);
    assert_eq!(saved.sounds, stale.sounds);
    let loaded = settings_file::load(&services.paths().settings);
    assert!(!loaded.settings.history_reformat_enabled);
    assert_eq!(loaded.settings.sounds, stale.sounds);
    // Conversely an explicit opt-in cannot be lost when another writer carries an old off bit.
    settings_apply::set_history_reformat_enabled(services, true).unwrap();
    settings_apply::edit(&SilentHost, services, None, |s| s.sounds = saved.sounds).unwrap();
    assert!(services.settings().history_reformat_enabled);
    assert!(
        settings_file::load(&services.paths().settings)
            .settings
            .history_reformat_enabled
    );
}

#[test]
fn site_preset_registers_only_after_add_and_copies_only_the_manually_selected_row() {
    use super::super::history_reformat::copy_checked;
    use murmur_runtime::settings_apply::{SiteEdit, edit_manual_site};
    for language in [UiLanguage::En, UiLanguage::Ja] {
        let entry = TranscriptRow {
            language: Some(Language::En),
            raw_text: Some("um, testing the panel".into()),
            ..row("explicit", 1, "delivered earlier")
        };
        let mut screen = Screen::sized(
            "manual-site-style",
            Settings {
                onboarding_completed: true,
                ui_language: language,
                ..Default::default()
            },
            std::slice::from_ref(&entry),
            (1160., 1800.),
        );
        screen.press("nav-settings");
        screen.press(&format!("tab-{}", screen.rt.state.t().settings.privacy_tab));
        assert!(!screen.has("site-host-input"));
        screen.press("settings-history-reformat");
        // OFF is being saved: an old Add callback cannot win the race to the settings lock.
        screen.rt.state.history.reformat_saving = true;
        screen.settle();
        assert!(!screen.has("site-host-input"));
        screen
            .rt
            .state
            .write_manual_site(SiteEdit::Add("late.example".into(), Style::Plain));
        assert!(screen.services.settings().manual_sites.entries().is_empty());
        screen.rt.state.history.reformat_saving = false;
        screen.settle();
        screen.press("site-host-input");
        screen.rt.ime(Ime::Commit("DOCS.Example".into()));
        assert!(screen.services.settings().manual_sites.entries().is_empty());
        screen.press("site-add");
        let saved = screen.services.settings();
        let preset = &saved.manual_sites.entries()[0];
        assert_eq!(preset.host, "docs.example");
        assert_eq!(preset.style, Style::Casual);
        let id = preset.id;
        screen.press("nav-history");
        screen.press("hist-reformat");
        screen.press("hist-reformat-modes-trigger");
        screen.press(&format!("option-history-site-{id}"));
        let draft = &screen.rt.state.history.reformat;
        let preview = draft.preview.as_ref().unwrap().clone();
        assert!(matches!(preview.choice,Choice::ManualSite(i) if i==id));
        assert!(
            screen
                .text()
                .contains(screen.rt.state.t().manual_site().manual)
        );
        let permit = draft.copy_permit();
        assert!(
            copy_checked(
                &screen.services,
                &preview,
                &permit,
                || true,
                |_| panic!("secure copy")
            )
            .is_err()
        );
        let delivered = std::cell::RefCell::new(String::new());
        assert!(
            copy_checked(
                &screen.services,
                &preview,
                &permit,
                || false,
                |text| {
                    *delivered.borrow_mut() = text.to_owned();
                    Ok(())
                }
            )
            .is_ok()
        );
        assert!(delivered.borrow().as_str() == "Testing the panel");
        assert!(screen.services.store().get(&entry.id).unwrap().as_ref() == Some(&entry));
        edit_manual_site(&screen.services, SiteEdit::Remove(id)).unwrap();
        edit_manual_site(
            &screen.services,
            SiteEdit::Add("docs.example".into(), Style::Casual),
        )
        .unwrap();
        assert!(
            copy_checked(
                &screen.services,
                &preview,
                &permit,
                || false,
                |_| panic!("reassigned preset")
            )
            .is_err()
        );
        // The two direct backend calls above deliberately raced a still-visible preview.
        // Deliver the same publish notification as the real editor before testing UI removal.
        screen.rt.state.settings_changed();
        screen.settle();
        assert!(!screen.rt.state.history.reformat.is_open(&entry.id));
        screen.press("nav-settings");
        screen.press(&format!("tab-{}", screen.rt.state.t().settings.privacy_tab));
        screen.press("settings-history-reformat");
        assert!(!screen.has("site-host-input"));
        let new_id = screen.services.settings().manual_sites.entries()[0].id;
        screen.press(&format!("site-remove-{new_id}"));
        assert!(screen.services.settings().manual_sites.entries().is_empty());
        assert!(
            edit_manual_site(
                &screen.services,
                SiteEdit::Add("docs.example".into(), Style::Casual)
            )
            .is_err()
        );
    }
}
