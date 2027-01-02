use super::*;
use murmur_core::settings::DictationStyle;

#[test]
fn development_output_is_explicit_and_conflicting_shortcut_preserves_editor_in_both_locales() {
    for lang in [UiLanguage::Ja, UiLanguage::En] {
        let initial = Settings {
            onboarding_completed: true,
            ui_language: lang,
            ..Default::default()
        };
        let reserved = initial.hotkey.clone();
        let mut screen = Screen::sized("mode-preview-setup", initial, &[], (1080.0, 2000.0));
        screen.press("nav-settings");
        screen.press(&format!("tab-{}", screen.rt.state.t().settings.output));
        screen.press("settings-mode-new");
        screen.press("settings-mode-name");
        screen.rt.ime(Ime::Commit("Dev".into()));
        let words = screen.rt.state.t().modes();
        screen.press(&format!(
            "settings-mode-output/segments/segment-{}",
            words.outputs[1]
        ));
        assert!(screen.text().contains(words.prompt_hint));
        assert!(!screen.has("settings-mode-style"));
        screen.press("settings-mode-shortcut");
        screen.rt.ime(Ime::Commit(reserved.clone()));
        screen.press("settings-mode-save");
        assert!(screen.text().contains(words.shortcut_error));
        assert!(
            screen
                .services
                .settings()
                .dictation_modes
                .entries
                .is_empty()
        );
        screen.press("settings-mode-shortcut");
        screen.key(Key::End);
        for _ in reserved.chars() {
            screen.key(Key::Backspace);
        }
        screen.press("settings-mode-save");
        let saved = screen.services.settings();
        assert_eq!(saved.dictation_modes.active_id, None);
        assert!(saved.dictation_modes.entries[0].development_prompt);
        assert!(saved.dictation_modes.entries[0].shortcut.is_none());
    }
}

#[test]
fn create_select_edit_and_remove_modes_through_output_settings() {
    for lang in [UiLanguage::Ja, UiLanguage::En] {
        let mut screen = Screen::sized(
            "named-modes",
            Settings {
                onboarding_completed: true,
                ui_language: lang,
                ..Default::default()
            },
            &[],
            (1080.0, 1800.0),
        );
        screen.press("nav-settings");
        screen.press(&format!("tab-{}", screen.rt.state.t().settings.output));
        let words = screen.rt.state.t().modes();
        assert!(screen.text().contains(words.automatic));
        screen.press("settings-mode-new");
        screen.press("settings-mode-save");
        assert!(screen.text().contains(words.invalid_name));
        screen.press("settings-mode-name");
        screen.rt.ime(Ime::Commit("開発".into()));
        let polished = screen.rt.state.t().profiles().styles[2];
        screen.press(&format!("settings-mode-style/segments/segment-{polished}"));
        assert!(screen.text().contains(words.preview));
        screen.press("settings-mode-save");
        let saved = screen.services.settings();
        let modes = &saved.dictation_modes;
        assert_eq!(modes.entries.len(), 1);
        assert_eq!(modes.active_id, None, "saving never activates a mode");
        let id = modes.entries[0].id;
        assert_eq!(modes.entries[0].style, DictationStyle::Polished);
        screen.press("settings-modes-dropdown-trigger");
        screen.press(&format!("option-{id}"));
        let loaded =
            murmur_runtime::adapters::settings_file::load(&screen.services.paths().settings);
        assert_eq!(
            loaded.settings.dictation_modes.active().unwrap().name,
            "開発"
        );

        screen.press(&format!("mode-edit-{id}"));
        screen.press("settings-mode-name");
        screen.key(Key::End);
        screen.rt.ime(Ime::Commit("用".into()));
        screen.press("settings-mode-save");
        let saved = screen.services.settings();
        let modes = &saved.dictation_modes;
        assert_eq!(modes.active_id, Some(id));
        assert_eq!(modes.active().unwrap().name, "開発用");

        screen.press("settings-modes-dropdown-trigger");
        screen.press("option-auto");
        assert!(
            screen
                .services
                .settings()
                .dictation_modes
                .active()
                .is_none()
        );
        screen.press("settings-modes-dropdown-trigger");
        screen.press(&format!("option-{id}"));
        screen.press(&format!("mode-remove-{id}"));
        screen.press(&format!("mode-keep-{id}"));
        assert_eq!(
            screen.services.settings().dictation_modes.active_id,
            Some(id)
        );
        screen.press(&format!("mode-remove-{id}"));
        screen.press(&format!("mode-confirm-{id}"));
        let saved = screen.services.settings();
        let modes = &saved.dictation_modes;
        assert!(modes.entries.is_empty());
        assert_eq!(modes.active_id, None);
    }
}

#[test]
fn settings_mode_failed_save_retains_draft_and_a_stale_notification_cannot_erase_mode() {
    use murmur_runtime::settings_apply::{self, ModeChange};
    let initial = Settings {
        onboarding_completed: true,
        ui_language: UiLanguage::En,
        ..Default::default()
    };
    let mut screen = Screen::sized("named-mode-failure", initial.clone(), &[], (1080.0, 1800.0));
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", screen.rt.state.t().settings.output));
    screen.press("settings-mode-new");
    screen.press("settings-mode-name");
    screen.rt.ime(Ime::Commit("Draft".into()));
    let temp = screen
        .services
        .paths()
        .settings
        .with_file_name("settings.json.tmp");
    std::fs::create_dir(&temp).unwrap();
    screen.press("settings-mode-save");
    assert!(
        screen.has("settings-mode-name"),
        "save failed: keep the draft"
    );
    assert!(
        screen
            .services
            .settings()
            .dictation_modes
            .entries
            .is_empty()
    );
    std::fs::remove_dir(&temp).unwrap();
    screen.press("settings-mode-save");
    let committed = screen.services.settings();
    let id = committed.dictation_modes.entries[0].id;
    assert_eq!(committed.dictation_modes.entries[0].name, "Draft");
    assert!(!screen.has("settings-mode-name"));

    // A regular settings task captured before the mode existed, but reaches the lock after
    // the mode is committed. It changes its own setting and cannot erase the new catalog.
    let mut stale = initial.clone();
    stale.auto_paste = !stale.auto_paste;
    let host = SilentHost;
    settings_apply::edit(&host, &screen.services, None, |s| {
        s.auto_paste = stale.auto_paste
    })
    .unwrap();
    assert_eq!(
        screen.services.settings().dictation_modes,
        committed.dictation_modes
    );
    assert_ne!(screen.services.settings().auto_paste, initial.auto_paste);

    // The UI must not offer an old catalog when a previous worker notification arrives late.
    screen.rt.state.settings_changed();
    assert_eq!(
        screen.rt.state.settings().dictation_modes,
        committed.dictation_modes
    );
    screen.settle();
    screen.press("settings-modes-dropdown-trigger");
    screen.press(&format!("option-{id}"));
    let chosen = screen.services.settings();
    assert_eq!(chosen.dictation_modes.active_id, Some(id));

    // Deliver a delayed selection from before creation. It must fail rather than clear the
    // newly selected mode, and unrelated settings stay untouched.
    assert!(matches!(
        settings_apply::edit_dictation_modes(
            &screen.services,
            &initial.dictation_modes,
            ModeChange::Select(None)
        ),
        Err(settings_apply::ModeSaveError::Changed)
    ));
    let saved = murmur_runtime::adapters::settings_file::load(&screen.services.paths().settings);
    assert_eq!(saved.settings.dictation_modes, chosen.dictation_modes);
    assert_ne!(saved.settings.auto_paste, initial.auto_paste);
}
