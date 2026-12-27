use super::*;
use murmur_core::settings::DictationStyle;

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
