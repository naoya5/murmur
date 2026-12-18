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
    fn meetings_changed(&self) {}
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
    assert!(
        !screen.has("home-chart"),
        "empty state before the first row"
    );
    screen
        .services
        .store()
        .insert_success(&row("fresh", 1, "あたらしいきろく"))
        .expect("the row is written");
    screen.rt.update(|main: &mut Main, _tx| main.refresh());
    screen.settle();
    assert!(
        screen.has("home-chart"),
        "the new row moved Home out of the empty state"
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
    assert!(
        !screen.has("home-recent"),
        "Home keeps the original layout without a recent transcripts list"
    );
}

#[test]
fn home_offers_no_preview_before_the_first_dictation() {
    // No rows: the empty state stands in for the whole screen.
    let screen = Screen::open("home-empty", &[]);
    assert!(screen.has("screen-home"));
    assert!(!screen.has("home-chart"), "no chart before the first row");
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
fn haas_selector_is_hidden_until_ready_and_can_turn_off_an_unavailable_selection() {
    let mut plain = Screen::open("haas-no-bundle", &[]);
    plain.press("nav-models");
    assert!(!plain.has("haas-dictation-select"));
    assert!(!plain.has("haas-output"));

    let mut settings = Settings {
        onboarding_completed: true,
        ..Settings::default()
    };
    let original = settings.models.ja.clone();
    settings.haas_v15.dictation_enabled = true;
    let mut selected = Screen::sized("haas-bundle-missing", settings, &[], (1100.0, 1250.0));
    selected.press("nav-models");
    assert!(selected.has("haas-dictation-unavailable"));
    assert!(!selected.has("haas-output"));
    assert!(!selected.has("haas-compute"));
    assert!(!selected.has("haas-live"));
    selected.press("haas-dictation-select");
    let after = selected.services.settings();
    assert!(!after.haas_v15.dictation_enabled);
    assert_eq!(after.models.ja, original);
}

#[test]
fn haas_loaded_fixture_shows_only_offline_style_and_saves_the_choice() {
    let mut settings = Settings {
        onboarding_completed: true,
        ..Settings::default()
    };
    settings.haas_v15.dictation_enabled = true;
    let mut screen = Screen::sized("haas-style", settings, &[], (1100.0, 1250.0));
    screen.press("nav-models");
    // Simulate a verified and loaded engine snapshot, without opening Core ML or using a microphone.
    screen.update(|main| {
        let snapshot = main.snapshot.as_mut().expect("models snapshot");
        snapshot.haas_ready = true;
        snapshot.haas_v15 = Some(views::models::HaasCapabilities {
            intended: true,
            streaming: false,
            compute: false,
            vocabulary: false,
        });
    });
    assert!(screen.has("haas-output"));
    assert!(!screen.has("haas-live"));
    assert!(!screen.has("haas-compute"));
    assert!(!screen.has("haas-boost"));
    screen.press("haas-output-select-trigger");
    screen.press("option-1");
    assert_eq!(
        screen.services.settings().haas_v15.output,
        murmur_core::settings::HaasOutput::Intended
    );
}

#[test]
fn haas_verified_compute_control_saves_cpu_only() {
    let mut settings = Settings {
        onboarding_completed: true,
        ..Settings::default()
    };
    settings.haas_v15.dictation_enabled = true;
    let mut screen = Screen::sized("haas-devices", settings, &[], (1100.0, 1450.0));
    screen.press("nav-models");
    screen.update(|main| {
        let snapshot = main.snapshot.as_mut().expect("models snapshot");
        snapshot.haas_ready = true;
        snapshot.haas_v15 = Some(views::models::HaasCapabilities {
            intended: true,
            streaming: false,
            compute: true,
            vocabulary: false,
        });
    });
    screen.press("haas-compute-select-trigger");
    assert_eq!(
        screen.has("option-2"),
        murmur_core::settings::HaasCompute::VERIFIED.len() > 2,
    );
    screen.press("option-1");
    assert_eq!(
        screen.services.settings().haas_v15.compute,
        murmur_core::settings::HaasCompute::CpuOnly
    );
}

#[test]
fn haas_boost_needs_reported_support_and_japanese_dictionary() {
    let mut settings = Settings {
        onboarding_completed: true,
        ..Settings::default()
    };
    settings.haas_v15.dictation_enabled = true;
    settings.dictionary.push(DictionaryEntry {
        id: "haas-term".into(),
        written: "朝霧時報".into(),
        readings: vec!["あさぎりじほう".into()],
        scope: DictionaryScope::Ja,
    });
    let mut screen = Screen::sized("haas-boost", settings, &[], (1100.0, 1450.0));
    screen.press("nav-models");
    let inject = |state: &mut Main, vocabulary| {
        let snap = state.snapshot.as_mut().expect("models snapshot");
        snap.haas_ready = true;
        snap.haas_v15 = Some(views::models::HaasCapabilities {
            intended: true,
            streaming: false,
            compute: false,
            vocabulary,
        });
    };
    screen.update(|state| inject(state, false));
    assert!(!screen.has("haas-boost"));
    screen.update(|state| inject(state, true));
    assert!(screen.has("haas-boost-hint"));
    assert!(!screen.has("haas-compute"));
    screen.press("haas-boost-select-trigger");
    screen.press("option-1");
    assert_eq!(
        screen
            .services
            .settings()
            .haas_v15
            .vocabulary_boost_quarters,
        Some(1)
    );
}

#[test]
fn exact_haas_live_capability_allows_stream_and_its_context_to_be_saved() {
    let mut settings = Settings {
        onboarding_completed: true,
        ..Settings::default()
    };
    settings.haas_v15.dictation_enabled = true;
    let mut screen = Screen::sized("haas-live-controls", settings, &[], (1100.0, 1450.0));
    screen.press("nav-models");
    let set_ready = |main: &mut Main| {
        let snap = main.snapshot.as_mut().expect("models snapshot");
        snap.haas_ready = true;
        snap.haas_v15 = Some(views::models::HaasCapabilities {
            intended: true,
            streaming: true,
            compute: false,
            vocabulary: false,
        });
    };
    screen.update(set_ready);
    assert!(screen.has("haas-live-hint"));
    assert!(!screen.has("haas-latency"));
    screen.press("haas-live-select-trigger");
    screen.press("option-1");
    assert_eq!(
        screen.services.settings().haas_v15.live,
        murmur_core::settings::HaasLive::Stream
    );
    screen.update(set_ready);
    assert!(screen.has("haas-latency"));
    screen.press("haas-latency-select-trigger");
    screen.press("option-0");
    assert_eq!(
        screen.services.settings().haas_v15.latency,
        murmur_core::settings::HaasLatency::Fast
    );
}

#[test]
fn haas_download_row_requires_opt_in_bundle_and_shows_progress_separately_from_selection() {
    let mut screen = Screen::open("haas-download-row", &[]);
    screen.press("nav-models");
    assert!(!screen.has("haas-install"));
    screen.update(|main| {
        let snapshot = main.snapshot.as_mut().expect("models snapshot");
        snapshot.haas_helper = true;
    });
    assert!(screen.has("haas-install"));
    assert!(!screen.has("haas-dictation-select"));
    screen.update(|main| {
        let snapshot = main.snapshot.as_mut().expect("models snapshot");
        snapshot.haas_progress = Some(murmur_runtime::adapters::models::DownloadProgress {
            received: 10,
            total: 40,
            bytes_per_sec: 20.0,
        });
    });
    assert!(screen.has("haas-install-progress"));
    assert!(screen.has("haas-install-cancel"));
    assert!(!screen.has("haas-install"));
    screen.update(|main| {
        let snapshot = main.snapshot.as_mut().expect("models snapshot");
        snapshot.haas_progress = None;
        snapshot.haas_installed = true;
        snapshot.haas_ready = true;
    });
    assert!(screen.has("haas-dictation-select"));
    assert!(!screen.has("haas-install"));
    assert!(!screen.services.settings().haas_v15.dictation_enabled);
}

#[test]
fn haas_profile_import_prompts_separately_and_only_retains_choice_until_dismissal() {
    let mut settings = Settings {
        onboarding_completed: true,
        ..Settings::default()
    };
    settings.haas_v15.dictation_enabled = true;
    let mut screen = Screen::sized("haas-voice-consent", settings, &[], (1100.0, 1450.0));
    screen.press("nav-models");
    assert!(!screen.has("haas-voice-choose"));
    screen.update(|main| {
        let snapshot = main.snapshot.as_mut().expect("models snapshot");
        snapshot.haas_ready = true;
        snapshot.haas_voice_ready = true;
        main.review_haas_clip(std::path::PathBuf::from("/no-access/synthetic.wav"));
        assert!(matches!(
            main.confirm().map(|r| &r.action),
            Some(ConfirmAction::EnrollHaasVoice)
        ));
    });
    assert!(screen.has("haas-voice-choose"));
    assert!(!screen.services.has_haas_focus_profile());
    screen.update(|main| {
        main.dismiss();
        assert!(main.pending_haas_clip.is_none());
        assert!(main.confirm().is_none());
    });
    assert!(!screen.services.has_haas_focus_profile());
}

#[test]
fn haas_profile_delete_is_explicit_and_removes_only_its_local_profile() {
    let settings = Settings {
        onboarding_completed: true,
        ..Settings::default()
    };
    let mut screen = Screen::sized("haas-delete-profile", settings, &[], (1100.0, 1400.0));
    let source = screen.services.paths().data.join("synthetic-source.wav");
    std::fs::write(&source, b"source sentinel").expect("synthetic source");
    let mut values = vec![0.0; 192];
    values[0] = 1.0;
    let voice = murmur_runtime::adapters::haas_profile::Voiceprint::from_values(values)
        .expect("synthetic embedding");
    murmur_runtime::adapters::haas_profile::ProfileStore::new(&screen.services.paths().data)
        .save_new(&voice)
        .expect("local synthetic profile");
    screen.press("nav-models");
    screen.press("haas-voice-forget");
    assert!(screen.services.has_haas_focus_profile());
    screen.update(|main| confirm_action(main, ConfirmAction::ForgetHaasVoice));
    assert!(!screen.services.has_haas_focus_profile());
    assert_eq!(
        std::fs::read(source).expect("source remains"),
        b"source sentinel"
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

// --- Meetings (experimental) ---

/// A window over an `App` that has the Meetings coordinator installed, as the shell does.
fn meetings_screen(name: &str, enabled: bool, japanese: bool, viewport: (f32, f32)) -> Screen {
    let settings = Settings {
        onboarding_completed: true,
        meetings_enabled: enabled,
        ui_language: if japanese {
            UiLanguage::Ja
        } else {
            UiLanguage::En
        },
        ..Settings::default()
    };
    let (services, scratch) = app_on_scratch(name);
    services.replace_settings(settings);
    let meetings = services.install_meetings();
    if enabled {
        meetings.set_enabled(true);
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

/// A stored meeting: `minutes` old, with one turn per source.
fn seed_meeting(screen: &Screen, minutes: i64) -> String {
    let meetings = screen
        .services
        .meetings()
        .expect("the coordinator is installed");
    let now = chrono::Utc::now().timestamp_millis();
    let started = now - minutes * 60_000;
    let id = format!("{started}-meeting");
    let row = murmur_runtime::adapters::store::MeetingRow {
        id: id.clone(),
        schema_version: murmur_core::meetings::SCHEMA_VERSION,
        started_at_ms: started,
        ended_at_ms: started + 60_000,
        duration_ms: 60_000,
        title: None,
        state: murmur_core::meetings::RecordState::Ready,
        language: Language::En,
        model_id: "test-model".to_owned(),
        warnings: Vec::new(),
        error: None,
        turns: 0,
    };
    let turns = vec![
        murmur_runtime::adapters::store::TurnRow {
            source: murmur_core::meetings::Source::Microphone,
            start_frame: 0,
            end_frame: 16_000,
            text: "the local side".to_owned(),
        },
        murmur_runtime::adapters::store::TurnRow {
            source: murmur_core::meetings::Source::MacAudio,
            start_frame: 32_000,
            end_frame: 48_000,
            text: "the remote side".to_owned(),
        },
    ];
    screen
        .services
        .store()
        .insert_meeting(&row, &turns)
        .expect("the meeting is stored");
    meetings.reload();
    id
}

#[test]
fn the_sidebar_hides_meetings_while_the_experiment_is_off() {
    let mut screen = Screen::sized(
        "meetings-off",
        Settings {
            onboarding_completed: true,
            ui_language: UiLanguage::En,
            ..Settings::default()
        },
        &[],
        (980.0, 1_200.0),
    );
    assert!(
        !screen.has("nav-meetings"),
        "no row while the experiment is off"
    );
    // The switch is still where the user turns it on.
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.recording));
    assert!(screen.has("settings-meetings"), "the switch is in Settings");
    assert!(!screen.has("settings-meeting-suggestions"));
    assert!(
        screen.has("settings-meetings-note"),
        "with what turning it on does"
    );
    assert!(
        !screen.services.paths().meetings.exists(),
        "no folder appears while it is off"
    );
}

#[test]
fn meeting_app_suggestions_have_a_separate_switch_and_never_start_capture() {
    let mut screen = meetings_screen("meeting-suggestions", true, false, (980.0, 1400.0));
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.recording));
    for expected in [true, false] {
        assert_eq!(
            screen.services.settings().meeting_app_suggestions,
            !expected
        );
        screen.press("settings-meeting-suggestions");
        screen.settle();
        assert_eq!(screen.services.settings().meeting_app_suggestions, expected);
        assert!(screen.services.meetings().unwrap().can_suggest());
        assert!(!screen.services.paths().meetings.exists());
    }
}

#[test]
fn suggestion_shows_only_the_notice_until_the_user_reveals_recordings() {
    let mut screen = meetings_screen("suggestion-shield", true, false, (980.0, 1400.0));
    let id = seed_meeting(&screen, 5);
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.recording));
    screen.press("settings-meeting-suggestions");
    screen.update(move |main| main.meetings_select(Some(id)));
    screen.press("nav-meetings");
    assert!(screen.text().contains("the local side"));
    screen.update(Main::open_meeting_suggestion);
    screen.update(Main::reload);
    screen.settle();
    assert!(screen.has("meetings-notice-consent"));
    assert!(screen.has("meetings-start"));
    assert!(screen.services.meetings().unwrap().can_suggest());
    assert!(!screen.text().contains("the local side"));
    assert!(!screen.has("meetings-list-pane"));
    assert!(!screen.has("meetings-copy"));
    screen.press("meeting-show-recordings");
    assert!(screen.text().contains("the local side"));
    screen.press("nav-settings");
    screen.press("settings-meetings");
    assert!(!screen.services.settings().meeting_app_suggestions);
}

#[test]
fn enabling_the_experiment_adds_the_row_and_the_notice() {
    let mut screen = meetings_screen("meetings-on", true, false, SIZE);
    assert!(screen.has("nav-meetings"), "the row is there now");
    screen.press("nav-meetings");
    assert!(screen.has("screen-meetings"));
    assert!(
        screen.has("meetings-notice-body"),
        "the notice is above Start"
    );
    assert!(screen.has("meetings-notice-consent"), "and says who to ask");
    assert!(screen.has("meetings-start"), "one primary action: Start");
    assert!(!screen.has("meetings-level-mic"), "nothing is live");
}

#[test]
fn a_saved_meeting_lists_its_turns_and_copies_them() {
    let mut screen = Screen::sized(
        "meetings-detail",
        Settings {
            onboarding_completed: true,
            meetings_enabled: true,
            ui_language: UiLanguage::En,
            ..Settings::default()
        },
        &[],
        (980.0, 900.0),
    );
    screen.services.install_meetings().set_enabled(true);
    let id = seed_meeting(&screen, 5);
    screen.update(move |main: &mut Main| main.meetings_select(Some(id)));
    screen.press("nav-meetings");
    screen.settle();
    let text = screen.text();
    assert!(text.contains("the local side"), "the transcript is shown");
    assert!(text.contains("the remote side"));
    assert!(text.contains("You / microphone"), "with its source label");
    assert!(screen.has("meetings-copy"), "and a copy button");
    assert!(
        !screen.has("meetings-retry"),
        "a finished record offers no retry"
    );
}

#[test]
fn cli_access_is_separate_and_disabling_meetings_revokes_it() {
    let mut screen = meetings_screen("agent-access", true, true, (980.0, 1_600.0));
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::JA.settings.recording));
    assert!(!screen.services.settings().meetings_agent_access);
    screen.press("settings-meetings-agent-access");
    screen.settle();
    assert!(screen.services.settings().meetings_agent_access);
    screen.press("settings-meetings");
    screen.settle();
    assert!(!screen.services.settings().meetings_agent_access);
    assert!(!screen.has("settings-meetings-agent-access"));
    screen.press("settings-meetings");
    screen.settle();
    assert!(screen.has("settings-meetings-agent-access"));
    assert!(!screen.services.settings().meetings_agent_access);
}

#[test]
fn deleting_a_meeting_asks_first_and_then_removes_it() {
    let mut screen = meetings_screen("meetings-delete", true, false, (980.0, 900.0));
    let id = seed_meeting(&screen, 3);
    screen.update(|main: &mut Main| main.meetings_select(Some(id.clone())));
    screen.press("nav-meetings");
    screen.settle();
    screen.press("meetings-delete");
    assert!(
        screen.has("confirm-delete-meeting"),
        "the sheet names what goes"
    );
    screen.press("sheet-confirm");
    screen.settle();
    assert!(
        !screen.has("meetings-copy"),
        "the details are gone with the record"
    );
    assert!(
        screen
            .services
            .store()
            .meeting(&id)
            .expect("the read works")
            .is_none(),
        "the row was deleted"
    );
}

#[test]
fn turning_it_off_returns_to_home_and_keeps_the_records() {
    let mut screen = meetings_screen("meetings-off-again", true, false, (980.0, 1_200.0));
    seed_meeting(&screen, 2);
    screen.press("nav-meetings");
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.recording));
    screen.press("settings-meetings");
    screen.settle();
    assert!(
        !screen.services.settings().meetings_enabled,
        "the switch saved off"
    );
    assert!(!screen.has("nav-meetings"), "the row is gone");
    assert_eq!(
        screen.rt.state.tab(),
        Tab::Settings,
        "the screen the user was on stays, because it still exists"
    );
    assert!(
        !screen
            .services
            .store()
            .list_meetings(10)
            .expect("the list reads")
            .is_empty(),
        "saved records stay on this Mac"
    );

    // A window that is showing the hidden screen returns to Home instead of an empty pane.
    screen.update(|main: &mut Main| {
        main.settings.meetings_enabled = true;
        main.tab = Tab::Meetings;
        main.settings_changed(&Settings {
            meetings_enabled: false,
            ..Settings::default()
        });
    });
    screen.settle();
    assert_eq!(
        screen.rt.state.tab(),
        Tab::Home,
        "an off experiment cannot be the open screen"
    );
}

#[test]
fn a_meeting_never_lands_in_the_dictation_history() {
    let screen = meetings_screen("meetings-history", true, false, SIZE);
    seed_meeting(&screen, 1);
    let page = screen
        .services
        .store()
        .list_page("", 20, 0)
        .expect("the history reads");
    assert_eq!(page.1, 0, "no dictation row was written");
    let totals = screen
        .services
        .store()
        .day_totals()
        .expect("the totals read");
    assert!(
        totals.iter().all(|day| day.sessions == 0),
        "no session was counted"
    );
}

#[test]
fn meetings_require_confirmation_and_a_busy_microphone_never_opens_a_second_stream() {
    use murmur_runtime::mic_lease::Holder;
    let mut screen = meetings_screen("meetings-consent", true, false, (980.0, 900.0));
    let _lease = screen
        .services
        .mic_lease()
        .try_acquire(Holder::Dictation)
        .unwrap();
    screen.press("nav-meetings");
    screen.press("meetings-start");
    assert!(screen.has("confirm-start-meeting"));
    screen.press("sheet-cancel");
    assert!(screen.has("meetings-start"));
    assert!(!screen.services.paths().meetings.exists());
    for _ in 0..2 {
        screen.press("meetings-start");
        screen.press("sheet-confirm");
        screen.update(Main::meetings_changed);
        screen.settle();
        assert!(screen.text().contains("The microphone is in use"));
        assert!(screen.has("meetings-start"));
        assert_eq!(
            screen.services.mic_lease().current(),
            Some(Holder::Dictation)
        );
        assert!(!screen.services.paths().meetings.exists());
    }
}

#[test]
fn meetings_search_uses_the_ime_and_saves_only_after_the_dialog() {
    let mut screen = meetings_screen("library", true, true, SIZE);
    let id = seed_meeting(&screen, 5);
    let store = screen.services.store();
    let mut row = store.meeting(&id).unwrap().unwrap();
    row.title = Some("Weekly".into());
    let mut turns = store.meeting_turns(&id).unwrap();
    turns[1].text = "次の開発の予定".to_owned();
    store.complete_meeting(&row, &turns).unwrap();
    seed_meeting(&screen, 3);
    screen.press("nav-meetings");
    screen.press("meetings-search");
    screen
        .rt
        .ime(Ime::Preedit("かいはつ".into(), None, Vec::new()));
    screen.settle();
    assert!(screen.has("meetings-row-1"), "composition does not filter");
    screen.rt.ime(Ime::Commit("開発".into()));
    screen.settle();
    screen.key(Key::Enter);
    screen.settle();
    assert!(!screen.has("meetings-row-1"));
    assert!(screen.text().contains("0:02"), "first match on the list");
    screen.press("meetings-row-0");
    assert!(screen.text().contains("次の開発の予定"));
    assert!(!screen.text().contains("the local side"));
    screen.press("meetings-toggle-matches");
    assert!(screen.text().contains("the local side"));
    screen.press("meetings-toggle-matches");
    let path = screen._scratch.path().join("saved.md");
    screen.press("meetings-export");
    let (kind, options) = screen.rt.file_dialog().expect("save picker");
    assert_eq!(kind, rune::FileDialogKind::Save);
    assert!(
        options
            .file_name
            .as_ref()
            .is_some_and(|name| name.starts_with("Murmur-") && name.ends_with(".md"))
    );
    screen.rt.resolve_file_dialog(None).unwrap();
    screen.settle();
    assert!(!path.exists());
    screen.press("meetings-export");
    screen.rt.resolve_file_dialog(Some(path.clone())).unwrap();
    screen.settle();
    let exported = std::fs::read_to_string(&path).expect("full Japanese Markdown");
    assert!(exported.contains("the local side"));
    assert!(exported.contains("[0:02] 相手側 / Mac の出力音"));
    assert!(exported.contains("次の開発の予定"));
    screen.press("meetings-delete");
    screen.press("sheet-confirm");
    assert!(screen.text().contains(i18n::JA.meetings.no_matches));
    assert!(!screen.has("meetings-copy"));
    assert!(path.exists(), "exports have their own lifetime");
    screen.press("meetings-search");
    screen.key(Key::Escape);
    screen.settle();
    assert!(
        screen.has("meetings-row-0"),
        "Escape restores recent meetings"
    );
}

#[test]
fn meetings_search_hides_nonmatching_selection_and_clears_on_navigation() {
    let mut screen = meetings_screen("library-empty", true, false, SIZE);
    let id = seed_meeting(&screen, 5);
    screen.update(|main| main.meetings_select(Some(id)));
    screen.press("nav-meetings");
    assert!(screen.has("meetings-export"));
    screen.press("meetings-search");
    screen.key(Key::Text("%".to_owned()));
    screen.press("meetings-find");
    assert!(screen.text().contains(i18n::EN.meetings.no_matches));
    assert!(!screen.has("meetings-export"));
    assert!(!screen.has("meetings-delete"));
    screen.press("nav-home");
    screen.press("nav-meetings");
    assert!(screen.has("meetings-export"));
    assert!(!screen.rt.state.library.active());
}

#[test]
fn meeting_notes_offer_the_existing_model_without_enabling_cleanup() {
    let mut screen = meetings_screen("notes-unavailable", true, true, (980.0, 900.0));
    let id = seed_meeting(&screen, 1);
    screen.update(move |main| main.meetings_select(Some(id)));
    screen.press("nav-meetings");
    assert!(screen.has("notes-models"));
    assert!(!screen.has("notes-create"));
    assert!(screen.has("meetings-copy"));
    screen.press("notes-models");
    assert!(screen.has("models-refine-hint"));
    assert!(!screen.services.settings().refine_enabled);
}

/// Supply only the existing model and its verified marker from a test directory, and put
/// the bundled sidecar and its Metal libraries beside the test executable. No live audio,
/// network, paste or clipboard access. The press goes through the actual Rune hit target.
#[test]
#[ignore = "requires MURMUR_TEST_VERIFIED_MODELS and the bundled murmur-llm"]
fn meeting_notes_with_models_classify_and_reopen_from_the_japanese_detail() {
    use murmur_core::meeting_notes::Kind;
    use murmur_runtime::meetings::notes::Status;
    let mut screen = meetings_screen("notes-local", true, true, (980.0, 900.0));
    let source = std::path::PathBuf::from(std::env::var_os("MURMUR_TEST_VERIFIED_MODELS").unwrap());
    let model = murmur_core::catalog::refine_model(RefineKind::Clean);
    for file in [model.file.to_owned(), format!("{}.verified", model.file)] {
        std::os::unix::fs::symlink(
            source.join(&file),
            screen.services.paths().models.join(&file),
        )
        .unwrap();
    }
    let id = seed_meeting(&screen, 1);
    let store = screen.services.store();
    let mut row = store.meeting(&id).unwrap().unwrap();
    row.language = Language::Ja;
    let mut turns = store.meeting_turns(&id).unwrap();
    turns[0].text =
        "リリース日は金曜日に決定しました。田中さんが木曜日までに資料を作ります。".to_owned();
    turns[1].text = "予算はどうしますか？".to_owned();
    store.complete_meeting(&row, &turns).unwrap();
    screen.services.meetings().unwrap().reload();
    screen.update(|main| main.meetings_select(Some(id.clone())));
    screen.press("nav-meetings");
    assert!(screen.has("notes-create"));
    screen.press("notes-create");
    assert!(screen.has("notes-copy"));
    assert!(screen.text().contains("0:02 ·"));
    screen.update(|main| main.meetings_select(None));
    screen.update(|main| main.meetings_select(Some(id.clone())));
    assert!(screen.has("notes-copy"));
    let detail = screen
        .services
        .meetings()
        .unwrap()
        .detail(&id)
        .unwrap()
        .unwrap();
    assert_eq!(detail.turns, turns);
    let Status::Ready(items) = detail.notes else {
        panic!("no saved notes")
    };
    assert_eq!(
        items.iter().map(|item| item.kind).collect::<Vec<_>>(),
        Kind::ALL
    );
    assert!(!screen.services.settings().refine_enabled);
    screen.services.refiner().shutdown();
}

#[test]
fn provisional_caption_toggle_keeps_stop_reachable_without_starting_a_device() {
    for japanese in [false, true] {
        let mut screen = meetings_screen("meetings-preview", true, japanese, SIZE);
        screen.press("nav-meetings");
        assert!(!screen.has("meetings-toggle-captions"));
        // Only the UI has the recording snapshot. A delayed click must not activate
        // captions over the actual idle coordinator.
        screen.update(|main| {
            let view = main.snapshot.as_mut().unwrap().meetings.as_mut().unwrap();
            view.snapshot.state = murmur_core::meetings::State::Recording;
        });
        screen.settle();
        let (toggle_x, _) = screen.rt.find("meetings-toggle-captions").unwrap();
        let (stop_x, stop_y) = screen.rt.find("meetings-stop").unwrap();
        assert!(toggle_x < stop_x && stop_x < SIZE.0 && stop_y < SIZE.1);
        screen.press("meetings-toggle-captions");
        assert!(screen.services.meetings().unwrap().preview().is_none());
    }
}
