use super::*;
use murmur_core::output_rules::Step;
use murmur_core::settings::DictationStyle;

#[test]
fn settings_try_reorder_cancel_save_and_disable_without_persisting_sample() {
    for language in [UiLanguage::En, UiLanguage::Ja] {
        let mut s = Settings {
            onboarding_completed: true,
            ui_language: language,
            language: Language::En,
            ..Settings::default()
        };
        let id = s
            .dictation_modes
            .save_mode(None, "Project", DictationStyle::Polished)
            .unwrap();
        let mut window = Screen::sized("rules", s, &[], (1080.0, 2300.0));
        window.press("nav-settings");
        window.press(&format!("tab-{}", window.rt.state.t().settings.output));
        let open = |w: &mut Screen| {
            w.press("settings-output-rules-target-trigger");
            w.press("option-0");
        };
        open(&mut window);
        window.press("rules-add-1");
        window.press("rules-add-2");
        window.press("rules-try");
        assert!(
            window
                .text()
                .contains("Check the build.\nThen run the tests.")
        );
        window.press("rules-up-1");
        assert!(!window.has("rules-result"));
        window.press("rules-try");
        assert!(
            window
                .text()
                .contains("Check the build. Then run the tests.")
        );
        window.press("rules-cancel");
        assert!(window.services.settings().output_rules.mode(id).empty());
        open(&mut window);
        window.press("rules-add-2");
        window.press("rules-input");
        window.rt.ime(Ime::Commit(" unique-scratch-sample".into()));
        window.press("rules-try");
        assert!(window.has("rules-result"));
        window.press("rules-save");
        assert_eq!(
            window
                .services
                .settings()
                .output_rules
                .mode(id)
                .steps()
                .collect::<Vec<_>>(),
            vec![Step::SentenceLines]
        );
        let json = std::fs::read_to_string(&window.services.paths().settings).unwrap();
        assert!(!json.contains("unique-scratch-sample"));
        assert!(
            window
                .services
                .settings()
                .dictation_modes
                .active()
                .is_none()
        );
        open(&mut window);
        window.press("rules-remove-0");
        window.press("rules-save");
        assert!(window.services.settings().output_rules.mode(id).empty());
    }
}
