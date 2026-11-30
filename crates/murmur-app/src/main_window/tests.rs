//! Headless tests for the main window.
//!
//! Every test drives a real `Runtime` over a real `Main` over a real `App` on a scratch folder, so
//! what it presses and asserts is what the window does: the same snapshot the controller's
//! notifications produce, the same `settings_apply` behind a toggle, the same SQLite page behind
//! the History rows. Only the shell around them is missing: there is no event loop, so `Main` has
//! no window handle and a job a handler starts runs inline.
//!
//! G7: no test prints or `Debug`s a transcript. The seeded texts are constants of the test and the
//! assertions look for a key or a count, never a log line.

use std::sync::Arc;

use murmur_core::Language;
use murmur_core::refine::RefineKind;
use murmur_core::settings::{DictionaryEntry, DictionaryScope, Settings, UiLanguage};
use murmur_runtime::adapters::store::{TranscriptRow, TranscriptStatus};
use murmur_runtime::app::App;
use murmur_runtime::host::{Host, OverlayPhase, PillSnapshot, RuntimeHost};
use rune::{Env, Ime, Key, KeyEvent, Runtime};

use super::*;
use crate::i18n;
use crate::tests::{Scratch, app_on_scratch};

/// The runtime port, with no shell behind it: every notification and window operation is a no-op.
struct SilentHost;

impl RuntimeHost for SilentHost {
    fn pill_state(&self, _state: &PillSnapshot) {}
    fn audio_level(&self, _level: f32) {}
    fn history_changed(&self) {}
    fn settings_changed(&self, _settings: &Settings) {}
    fn overlay_state(&self, _state: OverlayPhase) {}
    fn set_pill_visible(&self, _visible: bool) {}
    fn show_main(&self) {}
    fn create_overlay(&self) -> Result<(), String> {
        Ok(())
    }
    fn destroy_overlay(&self) {}
    fn show_overlay(&self) {}
    fn hide_overlay(&self) {}
    fn set_overlay_interactive(&self, _interactive: bool) {}
    fn refresh_tray(&self) {}
    fn set_autostart(&self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }
    fn bundle_id(&self) -> &str {
        "io.github.naoya5.murmur.tests"
    }
}

/// One window, drawn headless, over its own scratch data folder.
struct Screen {
    rt: Runtime<Main>,
    /// The runtime the window reads, so a test can write what a notification would announce.
    services: Arc<App>,
    /// The host stays alive for the window's lifetime: `Main` holds it weakly.
    _host: Host,
    _scratch: Scratch,
}

impl Screen {
    /// A window over a scratch `App` with `settings` and the given history.
    fn new(name: &str, settings: Settings, rows: &[TranscriptRow]) -> Screen {
        Screen::sized(name, settings, rows, SIZE)
    }

    /// The same window drawn in `viewport`, so a long screen can be reached without scrolling.
    fn sized(
        name: &str,
        settings: Settings,
        rows: &[TranscriptRow],
        viewport: (f32, f32),
    ) -> Screen {
        let (services, scratch) = app_on_scratch(name);
        services.replace_settings(settings);
        for row in rows {
            services
                .store()
                .insert_success(row)
                .expect("the seeded row is written");
        }
        let host: Host = Arc::new(SilentHost);
        let main = Main::attached(Arc::clone(&services), Arc::downgrade(&host));
        let mut rt = Runtime::new(main, view, viewport, Env::new(true, 1.0));
        rt.frame(0.0);
        Screen {
            rt,
            services,
            _host: host,
            _scratch: scratch,
        }
    }

    /// A window whose onboarding is already finished.
    fn open(name: &str, rows: &[TranscriptRow]) -> Screen {
        let settings = Settings {
            onboarding_completed: true,
            ..Settings::default()
        };
        Screen::new(name, settings, rows)
    }

    /// Presses the element with `key` at its centre, then re-renders.
    ///
    /// The boxes a hit test reads are the presented ones, and presentation lags a layout change by
    /// a frame (a form that closed, a list that opened), so both ends settle first.
    fn press(&mut self, key: &str) {
        self.settle();
        let at = self
            .rt
            .find(key)
            .unwrap_or_else(|| panic!("no element {key} to press"));
        self.rt.pointer_move(at.0, at.1);
        self.rt.pointer_down(at.0, at.1);
        self.rt.pointer_up(at.0, at.1);
        self.settle();
    }

    /// Runs the layout to its resting place and draws it.
    fn settle(&mut self) {
        self.rt.frame(0.0);
        self.rt.settle_all();
        self.rt.frame(0.0);
    }

    /// Whether an element with `key` is in the tree.
    fn has(&self, key: &str) -> bool {
        self.rt.find(key).is_some()
    }

    /// Every word the window draws, joined: the text a screen shows, whatever element it is in.
    fn text(&self) -> String {
        self.rt
            .elements()
            .into_iter()
            .filter_map(|element| element.text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Changes the window's own state through the runtime's update channel.
    fn update(&mut self, change: impl FnOnce(&mut Main)) {
        self.rt.update(|state: &mut Main, _tx| change(state));
        self.rt.frame(0.0);
    }

    /// Types into the focused field and re-renders.
    fn key(&mut self, key: Key) {
        self.rt.key(KeyEvent {
            key,
            mods: rune::Mods::default(),
        });
        self.rt.frame(0.0);
    }
}

/// A successful row, `age_minutes` old.
fn row(id: &str, age_minutes: i64, text: &str) -> TranscriptRow {
    let now = chrono::Utc::now().timestamp_millis();
    TranscriptRow {
        id: id.to_owned(),
        created_at_ms: now - age_minutes * 60_000,
        status: TranscriptStatus::Ok,
        text: Some(text.to_owned()),
        raw_text: Some(text.to_owned()),
        language: Some(Language::Ja),
        duration_ms: 2_000,
        latin_words: 0,
        cjk_chars: text.chars().count() as u32,
        model_id: Some(murmur_core::catalog::DEFAULT_JA_MODEL.to_owned()),
        latency_ms: Some(400),
        asr_ms: Some(300),
        audio_path: None,
        error: None,
        refine_kind: None,
        refine_status: None,
        pre_refine_text: None,
        refine_model_id: None,
        refine_ms: None,
    }
}

/// A translated row: the English is what was delivered, the Japanese is the original.
fn translated(id: &str, age_minutes: i64, english: &str, japanese: &str) -> TranscriptRow {
    let mut row = row(id, age_minutes, english);
    row.language = Some(Language::Ja);
    row.refine_kind = Some(RefineKind::Translate);
    row.refine_status = Some(murmur_core::refine::RefineStatus::Ok);
    row.pre_refine_text = Some(japanese.to_owned());
    row
}

/// A cleaned-up row: `text` is what the model rewrote, `pre_refine_text` the rules' version.
fn cleaned(id: &str, age_minutes: i64, cleaned: &str, raw: &str) -> TranscriptRow {
    let mut row = row(id, age_minutes, cleaned);
    row.language = Some(Language::Ja);
    row.refine_kind = Some(RefineKind::Clean);
    row.refine_status = Some(murmur_core::refine::RefineStatus::Ok);
    row.pre_refine_text = Some(raw.to_owned());
    row
}

/// A row whose transcription failed, as the retry button asks for.
fn failed(id: &str, age_minutes: i64) -> TranscriptRow {
    let mut row = row(id, age_minutes, "");
    row.status = TranscriptStatus::Failed;
    row.text = None;
    row.raw_text = None;
    row.error = Some("engine: no speech".to_owned());
    row
}

#[test]
fn the_first_run_shows_the_guide_and_finishing_opens_the_shell() {
    let mut screen = Screen::new("onboarding", Settings::default(), &[]);
    assert!(screen.has("onboard-panel"), "the guide is up");
    assert!(screen.has("onboard-step-0"), "the first step is marked");
    assert!(screen.has("onboard-mic"), "and it is the microphone step");
    assert!(
        !screen.has("shell"),
        "no sidebar while the guide is up: the window is a first run"
    );
    // Each step renders its own body; the guide's four steps are all reachable.
    for (step, key) in [(1, "onboard-ax"), (2, "onboard-model"), (3, "onboard-test")] {
        screen.update(|main| main.onboarding.step = step);
        assert!(screen.has(key), "step {step} draws {key}");
        assert!(screen.has("onboard-footer"), "with its footer");
    }
    assert!(screen.has("onboard-finish"), "the last step finishes");
    screen.press("onboard-finish");
    assert!(
        screen.rt.state.settings().onboarding_completed,
        "finishing saves the flag"
    );
    assert!(screen.has("shell"), "and the window shows the sidebar");
    assert!(screen.has("nav-home"), "on Home");
}

#[test]
fn a_history_change_reloads_the_window() {
    // The path `RuneHost::history_changed` takes: the window re-reads its snapshot, so a row the
    // controller just wrote appears without the window being rebuilt.
    let mut screen = Screen::open("reload", &[]);
    assert!(!screen.has("home-recent-0"), "nothing to preview yet");
    screen
        .services
        .store()
        .insert_success(&row("fresh", 1, "あたらしいきろく"))
        .expect("the row is written");
    screen.rt.update(|main: &mut Main, _tx| main.refresh());
    screen.settle();
    assert!(
        screen.has("home-recent-0"),
        "the new row reached the preview"
    );
    let total = screen
        .rt
        .state
        .snapshot()
        .and_then(|snapshot| snapshot.history.as_ref())
        .map(|page| page.total);
    assert_eq!(total, Some(1), "and the history count with it");
}

#[test]
fn every_sidebar_row_switches_the_screen() {
    let mut screen = Screen::open("nav", &[]);
    for (key, screen_key) in [
        ("nav-history", "screen-history"),
        ("nav-dictionary", "screen-dictionary"),
        ("nav-models", "screen-models"),
        ("nav-settings", "screen-settings"),
        ("nav-home", "screen-home"),
    ] {
        screen.press(key);
        assert!(screen.has(screen_key), "{key} shows {screen_key}");
    }
}

#[test]
fn home_shows_the_saved_time_the_totals_and_the_daily_chart() {
    let rows = [
        row("today-1", 5, "きょうのひとつめ"),
        row("today-2", 10, "きょうのふたつめ"),
        row("today-3", 15, "きょうのみっつめ"),
    ];
    let screen = Screen::open("home", &rows);
    assert!(screen.has("screen-home"));
    let text = screen.text();
    assert!(
        text.contains(i18n::EN.home.characters) || text.contains(i18n::JA.home.characters),
        "the characters card is drawn"
    );
    assert!(screen.has("home-chart"), "the daily chart is drawn");
    assert!(
        screen.has("trend-canvas"),
        "the trend spline canvas is drawn"
    );
    assert!(
        screen.has("home-heatmap"),
        "the 20-week activity heatmap is drawn"
    );
    assert!(
        text.contains('3'),
        "today's three dictations are on the screen"
    );
    // The newest three are previewed with their copy button, and the preview stops at three.
    assert!(
        screen.has("home-recent-0"),
        "the newest transcript is shown"
    );
    assert!(screen.has("home-recent-2"), "three of them");
    assert!(!screen.has("home-recent-3"), "and no more than three");
    assert!(
        screen.has("home-recent-copy-0"),
        "each row carries its own copy"
    );
}

#[test]
fn home_offers_no_preview_before_the_first_dictation() {
    // No rows: the empty state stands in for the whole screen, preview included.
    let screen = Screen::open("home-empty", &[]);
    assert!(screen.has("screen-home"));
    assert!(!screen.has("home-recent-0"), "nothing to preview yet");
}

#[test]
fn history_pages_searches_and_opens_the_original_text() {
    let mut rows: Vec<TranscriptRow> = (0..25)
        .map(|index| row(&format!("row-{index}"), index as i64, "けさのきろく"))
        .collect();
    rows.push(translated(
        "translated",
        -1,
        "Good morning.",
        "おはようございます。",
    ));
    let mut screen = Screen::open("history", &rows);
    screen.press("nav-history");
    assert!(screen.has("history-list"), "the first page is drawn");
    assert_eq!(screen.rt.state.history.offset, 0);

    // Older: the second page of a 26 row history.
    screen.press("pager-older");
    assert_eq!(
        screen.rt.state.history.offset,
        crate::views::PAGE_SIZE,
        "the pager moved one page"
    );
    screen.press("pager-newer");
    assert_eq!(screen.rt.state.history.offset, 0, "and back again");

    // Search: submitted with Return, as the field does.
    screen.press("history-search");
    for ch in "おはよう".chars() {
        screen.key(Key::Text(ch.to_string()));
    }
    screen.key(Key::Enter);
    assert_eq!(screen.rt.state.history.applied, "おはよう");
    let page = screen
        .rt
        .state
        .snapshot()
        .and_then(|snapshot| snapshot.history.as_ref())
        .map(|page| (page.total, page.items.len()));
    assert_eq!(page, Some((1, 1)), "one row matches the search");

    // The translation's Japanese is one press away, and its own copy button with it.
    assert!(screen.has("hist-before-toggle"), "the original is offered");
    assert!(!screen.has("hist-before-text"), "and hidden");
    screen.press("hist-before-toggle");
    assert!(screen.has("hist-before-text"), "and shown after the press");
    assert!(screen.has("hist-copy-before"), "with its own copy button");
}

#[test]
fn a_failed_row_offers_a_retry() {
    let mut screen = Screen::open("retry", &[failed("broken", 3)]);
    screen.press("nav-history");
    assert!(screen.has("hist-failed"), "the failure is marked");
    assert!(screen.has("hist-retry"), "and the row can be retried");
}

#[test]
fn a_cleaned_row_offers_what_the_rules_wrote() {
    // Cleanup keeps its original whatever the model's status, as the React page did.
    let mut screen = Screen::open(
        "cleaned",
        &[cleaned(
            "tidy",
            2,
            "今日は晴れです。",
            "えーと、きょうははれですね",
        )],
    );
    screen.press("nav-history");
    assert!(screen.has("hist-refined"), "the cleanup is marked");
    assert!(
        !screen.has("hist-before-text"),
        "the original starts hidden"
    );
    screen.press("hist-before-toggle");
    assert!(screen.has("hist-before-text"), "one press shows it");
    let text = screen.text();
    assert!(
        text.contains("えーと、きょうははれですね"),
        "and it is what the rules wrote"
    );
    assert!(screen.has("hist-copy-before"), "with a copy of its own");
}

#[test]
fn the_dictionary_takes_a_japanese_composition_and_adds_an_entry() {
    let settings = Settings {
        onboarding_completed: true,
        dictionary: vec![DictionaryEntry {
            id: "seed".to_owned(),
            written: "Claude Code".to_owned(),
            readings: vec!["クロードコード".to_owned()],
            scope: DictionaryScope::Both,
        }],
        ..Settings::default()
    };
    let mut screen = Screen::new("dictionary", settings, &[]);
    screen.press("nav-dictionary");
    assert!(screen.has("dictionary-row-0"), "the seeded entry is listed");

    screen.press("dictionary-add");
    assert!(screen.has("form-save"), "the form is open");
    screen.press("dictionary-written");
    // A Japanese input method composes first: the marked text is not part of the value yet.
    screen
        .rt
        .ime(Ime::Preedit("くろーど".to_owned(), None, Vec::new()));
    screen.rt.frame(0.0);
    assert_eq!(
        screen.rt.state.dictionary.draft.written.text, "",
        "a composition is not committed text"
    );
    screen.rt.ime(Ime::Commit("コード".to_owned()));
    screen.rt.frame(0.0);
    assert_eq!(
        screen.rt.state.dictionary.draft.written.text, "コード",
        "the commit lands in the field"
    );
    screen.press("form-save");
    assert!(screen.rt.state.dictionary.draft.written.text.is_empty());
    let saved = screen.rt.state.settings().dictionary.clone();
    assert_eq!(saved.len(), 2, "the new entry is in the settings");
    assert_eq!(saved[1].written, "コード");

    // Deleting asks first, then removes the entry it named.
    screen.press("dictionary-delete-0");
    assert!(screen.has("confirm-delete-word"), "the sheet is up");
    screen.press("sheet-confirm");
    let left = screen.rt.state.settings().dictionary.clone();
    assert_eq!(left.len(), 1, "one entry was removed");
    assert_eq!(left[0].written, "コード");
}

#[test]
fn the_models_screen_lists_the_catalog_and_the_refiners_only_when_asked() {
    let mut screen = Screen::open("models", &[]);
    screen.press("nav-models");
    assert!(screen.has("screen-models"));
    assert!(screen.has("model-row-0"), "the catalog is listed");
    assert!(
        !screen.has("models-refine-hint"),
        "the cleanup models stay out of the way while their features are off"
    );

    let settings = Settings {
        onboarding_completed: true,
        refine_enabled: true,
        ..Settings::default()
    };
    let mut screen = Screen::new("models-refine", settings, &[]);
    screen.press("nav-models");
    assert!(
        screen.has("models-refine-hint"),
        "the cleanup section appears with the experiment"
    );

    // Translation brings the same refinement models into view, and the helper stays listed.
    let settings = Settings {
        onboarding_completed: true,
        translate_enabled: true,
        ..Settings::default()
    };
    let mut screen = Screen::new("models-translate", settings, &[]);
    screen.press("nav-models");
    assert!(
        screen.has("models-refine-hint"),
        "the translation models are listed too"
    );
    assert!(
        screen.has("models-helper-hint"),
        "and the small helper model keeps its own section"
    );
}

#[test]
fn settings_renders_in_both_languages_and_a_toggle_saves() {
    let settings = Settings {
        onboarding_completed: true,
        ui_language: UiLanguage::En,
        ..Settings::default()
    };
    // A taller window, so the Experimental group is on screen without scrolling to it.
    let mut screen = Screen::sized("settings-en", settings, &[], (980.0, 1_200.0));
    screen.press("nav-settings");
    assert!(screen.has("screen-settings"));
    let text = screen.text();
    assert!(
        text.contains(i18n::EN.settings.launch_at_login),
        "the General tab is drawn in English"
    );

    // The switch: the whole row is the control, and the save goes through settings_apply.
    assert!(!screen.rt.state.settings().sounds);
    screen.press("settings-sounds");
    assert!(
        screen.rt.state.settings().sounds,
        "the toggle reached the settings"
    );

    // Recording holds the hotkey row.
    screen.press(&format!("tab-{}", i18n::EN.settings.recording));
    assert!(screen.has("settings-hotkey"), "the hotkey row is there");
    assert!(screen.has("settings-record-mode"), "and the record mode");

    // The same tabs, in Japanese.
    screen.update(|main| {
        main.save(|settings| settings.ui_language = UiLanguage::Ja);
    });
    let text = screen.text();
    assert!(
        text.contains(i18n::JA.settings.recording),
        "the UI language moved the window"
    );
    assert!(
        text.contains(i18n::JA.settings.hotkey),
        "and the Recording tab with it"
    );

    // The Experimental group is behind its toggle.
    screen.press(&format!("tab-{}", i18n::JA.settings.general));
    assert!(!screen.has("settings-refine"));
    screen.press(&format!("tab-{}", i18n::JA.settings.recording));
    assert!(screen.has("settings-refine"), "the experiment is listed");
    screen.press("settings-refine");
    assert!(
        screen.rt.state.settings().refine_enabled,
        "turning it on saves"
    );
    assert!(screen.has("settings-refine-lists"), "and its plans appear");
}

#[test]
fn the_privacy_tab_shows_the_retention_and_the_permissions() {
    let settings = Settings {
        onboarding_completed: true,
        ui_language: UiLanguage::En,
        ..Settings::default()
    };
    let mut screen = Screen::sized("settings-privacy", settings, &[], (980.0, 900.0));
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.privacy_tab));
    assert!(screen.has("settings-retention"), "the retention row is up");
    assert!(screen.has("settings-mic-permission"), "and the microphone");
    assert!(
        screen.has("settings-accessibility-permission"),
        "and accessibility"
    );
    screen.press(&format!("segment-{}", i18n::EN.settings.for_days));
    assert!(
        matches!(
            screen.rt.state.settings().history_retention,
            murmur_core::settings::HistoryRetention::Days { .. }
        ),
        "the retention switched to days"
    );
}

/// A release the tests hand to the window: no network, only the words it draws.
fn release(version: &str) -> crate::updater::UpdateInfo {
    crate::updater::UpdateInfo {
        version: version.to_owned(),
        notes: Some("Faster paste on long dictations.".to_owned()),
        date: Some("2025-02-01T09:00:00Z".to_owned()),
    }
}

#[test]
fn the_banner_offers_a_release_and_can_be_put_away() {
    let settings = Settings {
        onboarding_completed: true,
        ui_language: UiLanguage::En,
        ..Settings::default()
    };
    let mut screen = Screen::open("updates-banner", &[]);
    screen.rt.state.settings_changed(&settings);
    screen.update(|main: &mut Main| main.updates.offer(release("9.9.9")));
    screen.settle();
    assert!(screen.has("update-banner"), "the banner is up");
    assert!(
        screen.text().contains("Version 9.9.9 is available"),
        "it names the version: {}",
        screen.text()
    );
    screen.press("banner-install");
    // The window has no bundle and no event loop here, so nothing is installed: the press must
    // still leave the banner where it was rather than take the window away.
    screen.press("banner-dismiss");
    assert!(!screen.has("update-banner"), "the banner goes away");
    assert!(
        screen.rt.state.updates.info().is_some(),
        "and the release is still known to the About tab"
    );
}

#[test]
fn a_failed_install_says_so_in_the_banner() {
    let settings = Settings {
        onboarding_completed: true,
        ui_language: UiLanguage::En,
        ..Settings::default()
    };
    let mut screen = Screen::new("updates-failed", settings, &[]);
    screen.update(|main: &mut Main| {
        main.updates.offer(release("9.9.9"));
        main.updates.begin_install();
        main.updates
            .install_failed(crate::updater::UpdateError::Install(
                "the disk is full".into(),
            ));
    });
    screen.settle();
    let text = screen.text();
    assert!(
        text.contains("The update could not be installed. the disk is full"),
        "the banner explains the failure: {text}"
    );
    assert!(screen.has("banner-dismiss"), "and can still be dismissed");
}

#[test]
fn the_about_tab_shows_the_updater_and_its_release() {
    let settings = Settings {
        onboarding_completed: true,
        ui_language: UiLanguage::En,
        ..Settings::default()
    };
    let mut screen = Screen::sized("settings-about-updates", settings, &[], (980.0, 900.0));
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.about));
    assert!(screen.has("settings-updates"), "the updates row is up");
    assert!(
        screen.has("settings-check-updates"),
        "with the check button"
    );
    assert!(
        !screen.has("settings-install-update"),
        "and nothing to install yet"
    );
    // A release on offer adds the install button and the notes.
    screen.update(|main: &mut Main| {
        main.updates.offer(release("9.9.9"));
    });
    screen.settle();
    assert!(screen.has("settings-install-update"));
    let text = screen.text();
    assert!(
        text.contains("Faster paste on long dictations."),
        "the notes are shown: {text}"
    );
    assert!(text.contains("Version 9.9.9 is available"), "{text}");
}

#[test]
fn the_about_tab_words_a_failed_check() {
    let settings = Settings {
        onboarding_completed: true,
        ui_language: UiLanguage::En,
        ..Settings::default()
    };
    let mut screen = Screen::sized("settings-about-offline", settings, &[], (980.0, 900.0));
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.about));
    screen.update(|main: &mut Main| {
        main.updates.begin_check();
        main.updates
            .check_failed(crate::updater::UpdateError::Check("offline".into()));
    });
    screen.settle();
    let text = screen.text();
    assert!(
        text.contains("Could not reach GitHub to check for updates. offline"),
        "the row says what failed: {text}"
    );
    assert!(
        !screen.has("banner-install"),
        "a failed check has nothing to install"
    );
}
