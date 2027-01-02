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

mod agent_setup;
mod annotation_review;
mod dictionary_packs;

use super::*;
use crate::i18n;
use crate::tests::{Scratch, app_on_scratch};

mod desktop;
mod meeting_tags;
mod meetings_clarity;
#[cfg(target_os = "macos")]
mod profile_picker;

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

    /// Exercise a real handler's transaction, including immediate privacy concealment.
    fn update_tx(&mut self, change: impl FnOnce(&mut Main, &mut rune::Tx)) {
        self.rt.update(change);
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

mod reformat;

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
fn a_history_correction_requires_an_explicit_dictionary_save() {
    let settings = Settings {
        onboarding_completed: true,
        ui_language: UiLanguage::Ja,
        ..Settings::default()
    };
    let entry = row("misheard", 1, "今週は赤根さんが担当です。");
    let translation = translated("translated", 2, "An English result", "赤根さんです");
    let mut screen = Screen::new("dictionary-correction", settings, &[entry, translation]);
    screen.press("nav-history");
    assert_eq!(
        screen
            .rt
            .elements()
            .iter()
            .filter(|el| el.key.as_deref() == Some("hist-dictionary-correction"))
            .count(),
        1,
        "translated output is not offered as a dictation replacement",
    );
    screen.press("hist-dictionary-correction");
    assert!(screen.has("screen-dictionary"));
    assert!(screen.rt.state.dictionary.draft.written.text.is_empty());
    assert!(screen.rt.state.dictionary.draft.reading.text.is_empty());
    assert_eq!(screen.rt.state.dictionary.draft.scope, DictionaryScope::Ja);
    screen.press("form-cancel");
    assert!(screen.services.settings().dictionary.is_empty());
    screen.press("nav-history");
    screen.press("hist-dictionary-correction");
    screen.press("dictionary-written");
    screen.rt.ime(Ime::Commit("茜さん".into()));
    screen.settle();
    screen.press("form-save");
    assert!(screen.services.settings().dictionary.is_empty());
    assert!(
        screen
            .text()
            .contains(i18n::JA.dictionary.correction_required)
    );
    screen.press("dictionary-reading");
    screen.rt.ime(Ime::Commit("赤根さん".into()));
    screen.settle();
    assert!(screen.services.settings().dictionary.is_empty());
    screen.press("form-save");
    let saved = screen.services.settings();
    let [correction] = saved.dictionary.as_slice() else {
        panic!("one explicit dictionary entry must be saved");
    };
    assert_eq!(correction.written, "茜さん");
    assert_eq!(correction.readings, ["赤根さん"]);
    assert_eq!(correction.scope, DictionaryScope::Ja);
    assert_eq!(
        murmur_core::text::replace_dictionary("赤根さんです", Language::Ja, &saved.dictionary),
        "茜さんです",
    );
    assert_eq!(
        murmur_core::text::replace_dictionary("赤根さんです", Language::En, &saved.dictionary),
        "赤根さんです",
    );
    screen.press("nav-history");
    assert!(screen.text().contains("今週は赤根さんが担当です。"));
    screen.press("hist-dictionary-correction");
    screen.press("dictionary-written");
    screen.rt.ime(Ime::Commit("別の名前".into()));
    screen.settle();
    screen.press("dictionary-reading");
    screen.rt.ime(Ime::Commit("赤根さん".into()));
    screen.settle();
    screen.press("form-save");
    assert_eq!(screen.services.settings().dictionary.len(), 1);
    assert!(
        screen
            .text()
            .contains(i18n::JA.dictionary.correction_conflict)
    );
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
fn haas_active_dictation_keeps_legacy_model_badge_for_other_workflows_only() {
    for (ui_language, haas_label, legacy_label, old_label) in [
        (
            UiLanguage::Ja,
            "日本語の音声入力で選択中",
            "会議・翻訳などで使用中",
            "日本語で使用中",
        ),
        (
            UiLanguage::En,
            "Selected for Japanese dictation",
            "Other Japanese workflows",
            "Used for Japanese",
        ),
    ] {
        let mut settings = Settings {
            onboarding_completed: true,
            ui_language,
            ..Settings::default()
        };
        settings.haas_v15.dictation_enabled = true;
        let mut screen = Screen::sized("haas-legacy-model-role", settings, &[], (1120.0, 1480.0));
        screen.press("nav-models");
        screen.update(|main| {
            let snapshot = main.snapshot.as_mut().expect("models snapshot");
            snapshot.haas_ready = true;
            snapshot.haas_installed = true;
        });
        assert!(screen.has("haas-dictation-active"));
        let text = screen.text();
        assert!(text.contains(haas_label));
        assert!(text.contains(legacy_label));
        assert!(!text.contains(old_label));
    }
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
fn recording_screen_pins_backup_uids_and_changing_primary_withdraws_them() {
    use murmur_runtime::adapters::audio::InputDevice;
    let settings = Settings {
        onboarding_completed: true,
        microphone: Some("USB".into()),
        ui_language: UiLanguage::En,
        ..Default::default()
    };
    let mut screen = Screen::sized("backup-mic-settings", settings, &[], (1100.0, 1800.0));
    screen.update(|m| {
        m.settings_ui.device_fixture = Some(vec![
            InputDevice {
                name: "USB".into(),
                is_default: false,
                route_id: Some("usb-1".into()),
            },
            InputDevice {
                name: "Internal".into(),
                is_default: true,
                route_id: Some("built-in".into()),
            },
            InputDevice {
                name: "Ambiguous".into(),
                is_default: false,
                route_id: None,
            },
        ])
    });
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.recording));
    screen.press("settings-backup-microphone-dropdown-trigger");
    assert!(!screen.has("option-2")); // only the distinct, identifiable backup is offered
    screen.press("option-1");
    let stored = screen.services.settings();
    let pair = stored.backup_microphone.as_ref().unwrap();
    assert_eq!((&*pair.primary_id, &*pair.backup_id), ("usb-1", "built-in"));
    screen.update(|m| m.settings_ui.device_fixture = Some(vec![]));
    assert!(screen.text().contains("USB (Unavailable)"));
    assert!(screen.text().contains("Internal (Unavailable)"));
    screen.press("settings-microphone-dropdown-trigger");
    screen.press("option-0"); // explicitly follow the system; the old pair is revoked
    assert!(screen.services.settings().backup_microphone.is_none());
    assert!(screen.services.settings().microphone.is_none());
}

mod named_modes;
mod output_rules;

#[test]
fn app_profile_settings_add_validate_toggle_and_remove_through_rune() {
    use murmur_core::settings::DictationStyle;
    for language in [UiLanguage::En, UiLanguage::Ja] {
        let settings = Settings {
            onboarding_completed: true,
            ui_language: language,
            ..Settings::default()
        };
        let mut screen = Screen::sized("app-profile", settings, &[], (980.0, 1200.0));
        screen.press("nav-settings");
        screen.press(&format!("tab-{}", screen.rt.state.t().settings.output));
        assert!(!screen.has("settings-profile-bundle"));
        screen.press("settings-profiles");
        assert!(screen.has("settings-profile-bundle"));
        screen.press("settings-profile-bundle");
        screen.rt.ime(Ime::Commit("https://example.com".to_owned()));
        screen.press("settings-profile-add");
        assert!(screen.rt.state.settings().dictation_profiles.is_empty());
        screen.press("settings-profile-bundle");
        // The incorrect ID remains editable. Replace it with a valid exact ID.
        screen.key(Key::End);
        for _ in 0.."https://example.com".len() {
            screen.key(Key::Backspace);
        }
        screen.rt.ime(Ime::Commit("com.apple.TextEdit".to_owned()));
        screen.press("settings-profile-add");
        let live = screen.services.settings();
        assert_eq!(
            live.dictation_style("com.apple.TextEdit"),
            Some(DictationStyle::Casual)
        );
        assert!(screen.has("settings-profile-row-0"));
        screen.press(&format!(
            "settings-profile-style-0/segments/segment-{}",
            screen.rt.state.t().profiles().styles[2]
        ));
        let saved =
            murmur_runtime::adapters::settings_file::load(&screen.services.paths().settings);
        assert_eq!(
            saved.settings.dictation_style("com.apple.TextEdit"),
            Some(DictationStyle::Polished)
        );
        screen.press("settings-profiles");
        assert!(!screen.has("settings-profile-row-0"));
        assert_eq!(
            screen
                .services
                .settings()
                .dictation_style("com.apple.TextEdit"),
            None
        );
        screen.press("settings-profiles");
        assert!(screen.has("settings-profile-row-0"));
        screen.press("settings-profile-remove-0");
        assert!(screen.services.settings().dictation_profiles.is_empty());
    }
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
fn release(version: &str) -> crate::updater::Release {
    crate::updater::Release {
        info: crate::updater::UpdateInfo {
            version: version.to_owned(),
            notes: Some("Faster paste on long dictations.".to_owned()),
            date: Some("2025-02-01T09:00:00Z".to_owned()),
        },
        url: format!("https://example.invalid/{version}/fixture.app.tar.gz"),
        signature: "test-only-signature".to_owned(),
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
    screen.rt.state.apply_published_settings(&settings);
    // Deliver the scheduler result through the real Rune host (even before a window attaches),
    // then run the very same inbox dispatch closure that its attached AppHandle schedules.
    let host = crate::host::RuneHost::new(Arc::clone(&screen.services), false);
    host.offer_update(release("9.9.9"));
    screen.update(|main| host.update_inbox.deliver(main));
    screen.settle();
    assert!(screen.has("update-banner"), "the banner is up");
    assert!(
        screen.text().contains("Version 9.9.9 is available"),
        "it names the version: {}",
        screen.text()
    );
    screen.press("banner-install");
    // Real button, real install function; unbundled test binary refuses before network.
    // This used to return silently because background checks dropped the URL and signature.
    assert!(
        screen.text().contains("not running from a .app bundle"),
        "install was attempted"
    );
    assert!(screen.text().contains("Retry"));
    screen.press("banner-install");
    assert!(matches!(
        screen.rt.state.updates.status,
        updater::Status::Failed {
            release: Some(_),
            ..
        }
    ));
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
        main.offer_update(release("9.9.9"));
        let (attempt, _) = main.updates.begin_install(main.updates.revision()).unwrap();
        main.updates.install_failed(
            attempt,
            crate::updater::UpdateError::Install("the disk is full".into()),
        );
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
        main.offer_update(release("9.9.9"));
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
fn background_offer_about_button_installs_and_shows_japanese_progress() {
    let settings = Settings {
        onboarding_completed: true,
        ui_language: UiLanguage::Ja,
        ..Settings::default()
    };
    let mut screen = Screen::sized("update-jp-progress", settings, &[], (1200.0, 1200.0));
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::JA.settings.about));
    screen.update(|main| main.offer_update(release("9.9.9")));
    screen.press("settings-install-update");
    assert!(screen.text().contains("not running from a .app bundle"));
    assert!(screen.text().contains("再試行"));
    let (attempt, _) = screen
        .rt
        .state
        .updates
        .begin_install(screen.rt.state.updates.revision())
        .unwrap();
    screen
        .rt
        .state
        .updates
        .advance(attempt, updater::Progress::Downloading(Some(40)));
    screen.settle();
    assert!(screen.text().contains("ダウンロード中 (40%)"));
    screen
        .rt
        .state
        .updates
        .advance(attempt, updater::Progress::Verifying);
    screen.settle();
    assert!(screen.text().contains("署名を確認中"));
    assert!(
        screen
            .rt
            .state
            .updates
            .begin_install(screen.rt.state.updates.revision())
            .is_none()
    );
}

#[test]
fn recording_blocks_install_and_completion_never_quits_a_later_transcription() {
    use murmur_core::session::PillView;
    let mut screen = Screen::sized(
        "recording-update-guard",
        Settings {
            onboarding_completed: true,
            ui_language: UiLanguage::Ja,
            ..Settings::default()
        },
        &[],
        (1100.0, 760.0),
    );
    screen.update(|main| main.offer_update(release("9.9.9")));
    let idle = screen.services.pill_state();
    let mut busy = idle.clone();
    busy.view = PillView::Transcribing;
    screen.services.set_pill_state(busy.clone());
    screen.press("banner-install");
    assert!(screen.text().contains("文字起こしを終えて"));
    assert!(matches!(
        screen.rt.state.updates.status,
        updater::Status::Available(_)
    ));
    screen.services.set_pill_state(idle);
    let rev = screen.rt.state.updates.revision();
    let (request, _) = screen.rt.state.updates.begin_install(rev).unwrap();
    screen.services.set_pill_state(busy);
    screen.update(|main| main.updates.prepared(request));
    screen.settle();
    assert!(screen.text().contains("作業を終えて"));
    screen.press("banner-install");
    assert!(matches!(
        screen.rt.state.updates.status,
        updater::Status::Ready(_)
    ));
    assert!(matches!(
        screen.services.pill_state().view,
        PillView::Transcribing
    ));
    screen.update(|main| main.offer_update(release("10.0.0")));
    assert_eq!(screen.rt.state.updates.info().unwrap().version, "9.9.9");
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
    seed_meeting_with_markers(screen, minutes, &[])
}

fn seed_meeting_with_markers(screen: &Screen, minutes: i64, markers: &[u64]) -> String {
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
        content_revision: 0,
    };
    let turns = vec![
        murmur_runtime::adapters::store::TurnRow {
            ordinal: murmur_core::meetings::TurnId(0),
            source: murmur_core::meetings::Source::Microphone,
            start_frame: 0,
            end_frame: 16_000,
            text: "the local side".to_owned(),
        },
        murmur_runtime::adapters::store::TurnRow {
            ordinal: murmur_core::meetings::TurnId(1),
            source: murmur_core::meetings::Source::MacAudio,
            start_frame: 32_000,
            end_frame: 48_000,
            text: "the remote side".to_owned(),
        },
    ];
    screen
        .services
        .store()
        .insert_meeting_with_markers(&row, &turns, markers)
        .expect("the meeting is stored");
    meetings.reload();
    id
}

#[test]
fn meeting_handoff_reviews_one_time_slice_and_never_copies_a_changed_excerpt() {
    for japanese in [false, true] {
        let mut screen = meetings_screen("handoff", true, japanese, (980.0, 900.0));
        let first = seed_meeting(&screen, 6);
        let second = seed_meeting(&screen, 3);
        let store = Arc::clone(screen.services.store());
        let record = store.meeting(&first).unwrap().unwrap();
        let mut turns = store.meeting_turns(&first).unwrap();
        turns[1].text = "確認用の発言".into();
        store.delete_meeting(&record.id).unwrap();
        store.insert_meeting(&record, &turns).unwrap();
        screen.press("nav-meetings");
        screen.press("meetings-row-1");
        screen.press("meetings-handoff-open");
        assert!(!screen.has("meetings-handoff-copy"));
        for (key, value) in [
            ("meetings-handoff-from", "0:02"),
            ("meetings-handoff-to", "0:03"),
        ] {
            screen.press(key);
            screen.rt.key(KeyEvent {
                key: Key::Command('a'),
                mods: rune::Mods {
                    cmd: true,
                    ..Default::default()
                },
            });
            screen.rt.ime(Ime::Commit(value.into()));
            screen.settle();
        }
        screen.press("meetings-handoff-preview");
        assert!(
            screen.has("meetings-handoff-copy"),
            "fixture preview absent: {}",
            screen.text()
        );
        let excerpt = screen
            .rt
            .elements()
            .into_iter()
            .filter(|element| element.key.as_deref() == Some("meetings-handoff-quote"))
            .find_map(|element| element.text)
            .unwrap();
        assert!(excerpt.contains("確認用の発言"));
        assert!(!excerpt.contains("the local side"));
        assert!(!excerpt.contains("the remote side"));
        turns[1].text = "更新後の発言".into();
        store.delete_meeting(&record.id).unwrap();
        store.insert_meeting(&record, &turns).unwrap();
        screen.press("meetings-handoff-copy");
        assert!(!screen.has("meetings-handoff-copy"));
        assert!(
            screen
                .text()
                .contains(screen.rt.state.t().meeting_handoff().changed)
        );

        screen.press("meetings-handoff-preview");
        assert!(screen.has("meetings-handoff-copy"));
        screen.update(move |main| main.meetings_select(Some(second)));
        assert!(!screen.has("meetings-handoff-excerpt"));
        assert!(!screen.has("meetings-handoff-copy"));

        screen.press("meetings-handoff-open");
        screen.press("meetings-handoff-preview");
        assert!(screen.has("meetings-handoff-copy"));
        screen.update_tx(|main, tx| {
            let mut settings = main.settings().clone();
            settings.meeting_app_suggestions = true;
            main.apply_published_settings(&settings);
            main.open_meeting_suggestion(tx);
        });
        assert!(!screen.has("meetings-handoff-open"));
        assert!(!screen.has("meetings-handoff-copy"));
        screen.press("meeting-show-recordings");
        assert!(!screen.has("meetings-handoff-excerpt"));
    }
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
    screen.update_tx(Main::open_meeting_suggestion);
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
fn opening_from_the_tray_shields_recordings_without_enabling_suggestions() {
    let mut screen = meetings_screen("tray-shield", true, false, (980.0, 900.0));
    let id = seed_meeting(&screen, 5);
    screen.update(move |main| main.meetings_select(Some(id)));
    screen.press("nav-meetings");
    assert!(screen.text().contains("the local side"));
    screen.press("nav-settings");
    assert!(!screen.services.settings().meeting_app_suggestions);
    screen.update_tx(Main::open_private_meetings);
    screen.update(Main::reload);
    screen.settle();
    assert!(screen.has("screen-meetings"));
    assert!(!screen.text().contains("the local side"));
    assert!(!screen.has("meetings-copy"));
    assert!(screen.services.meetings().unwrap().can_suggest());
    screen.press("meeting-show-recordings");
    assert!(screen.text().contains("the local side"));
}

#[test]
fn a_stale_live_indicator_cannot_open_the_meeting_history() {
    let mut screen = meetings_screen("stale-live-indicator", true, false, SIZE);
    screen.update_tx(|main, tx| main.open_live_meeting(murmur_core::meetings::Generation(42), tx));
    assert_eq!(screen.rt.state.tab(), Tab::Home);
    assert!(!screen.rt.state.meeting_records_hidden);
    assert!(!screen.services.paths().meetings.exists());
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
fn preview_cancel_and_confirm_completed_retention_in_recording_settings() {
    use murmur_core::meetings::CompletedRetention;
    let mut screen = meetings_screen("retention-settings", true, false, (1100., 2000.));
    let id = seed_meeting(&screen, 2 * 24 * 60);
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.recording));
    screen.press("segment-1 day");
    assert!(screen.has("meeting-retention-preview"));
    assert!(screen.text().contains("expire now: 1"));
    assert!(screen.services.store().meeting(&id).unwrap().is_some());
    screen.press("meeting-retention-cancel");
    assert!(!screen.has("meeting-retention-confirm"));
    assert_eq!(
        screen.services.store().completed_retention(),
        CompletedRetention::Seven
    );
    screen.press("segment-1 day");
    screen.press("meeting-retention-confirm");
    assert_eq!(
        screen.services.store().completed_retention(),
        CompletedRetention::One
    );
    assert!(screen.services.store().meeting(&id).unwrap().is_none());
    assert!(!screen.services.settings().meetings_agent_access);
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
fn delayed_window_saves_cannot_restore_meeting_consent_suggestions_or_folder() {
    use murmur_runtime::adapters::settings_file;
    let mut screen = meetings_screen("meeting-delayed-settings", true, true, (980., 1600.));
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::JA.settings.recording));
    screen.press("settings-meetings-agent-access");
    screen.update(|m| m.save(|s| s.meeting_app_suggestions = true));
    screen.update(|m| m.save(|s| s.meetings_export_folder = Some("/synthetic/old".into())));
    let before = screen.services.settings();
    assert!(before.meetings_agent_access && before.meeting_app_suggestions);
    // An unrelated UI edit is formed while all three fields are set. Hold it until
    // after the user has turned off access, stopped suggestions and cleared the folder.
    screen.rt.state.save_active = true;
    screen.update(|m| m.save(|s| s.sounds = true));
    settings_apply::edit(&SilentHost, &screen.services, None, |s| {
        s.meetings_agent_access = false;
        s.meeting_app_suggestions = false;
        s.meetings_export_folder = None;
    })
    .unwrap();
    screen.rt.state.save_active = false;
    screen.update(Main::start_next_save);
    // Simulate an old notification being handled after that write has completed.
    screen.update(|m| {
        m.display_settings(&before);
        m.settings_changed();
    });
    let disk = settings_file::load(&screen.services.paths().settings);
    for current in [
        screen.rt.state.settings(),
        &*screen.services.settings(),
        &disk.settings,
    ] {
        assert!(current.meetings_enabled && current.sounds);
        assert!(!current.meetings_agent_access && !current.meeting_app_suggestions);
        assert!(current.meetings_export_folder.is_none());
    }
}

#[test]
fn quit_while_a_meeting_revocation_is_waiting_keeps_the_app_and_consent_ui_honest() {
    use murmur_runtime::adapters::settings_file;
    let mut screen = meetings_screen("meeting-consent-quit", true, false, (980., 1600.));
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.recording));
    screen.press("settings-meetings-agent-access");
    let path = screen.services.paths().settings.clone();
    assert!(settings_file::load(&path).settings.meetings_agent_access);
    let host = crate::host::RuneHost::new(Arc::clone(&screen.services), false);
    let window = rune::App::new(super::spec());
    host.attach_main(window.handle());

    // Hold the worker. The actual click queues a revoke behind a second settings write.
    screen.rt.state.save_active = true;
    screen.update(|m| m.save(|s| s.sounds = true));
    screen.press("settings-meetings-agent-access");
    assert!(screen.has("settings-meetings-saving"));
    assert!(screen.rt.state.settings().meetings_agent_access);
    assert_eq!(screen.rt.state.queued_saves.len(), 2);
    assert!(
        !host.quit(),
        "explicit Quit must not close the updater gate or the window"
    );
    assert_eq!(screen.rt.state.os_quit_request(), rune::QuitResponse::Defer);

    // A genuine persistence failure must not paint a successful revocation or trigger exit.
    let blocker = path.with_file_name("settings.json.tmp");
    std::fs::create_dir(&blocker).unwrap();
    screen.rt.state.save_active = false;
    screen.update(Main::start_next_save);
    assert!(!screen.has("settings-meetings-saving"));
    assert!(screen.rt.state.settings().meetings_agent_access);
    assert!(settings_file::load(&path).settings.meetings_agent_access);
    std::fs::remove_dir(blocker).unwrap();

    // User retries. The new settings are committed by the time we accept the second Quit.
    screen.press("settings-meetings-agent-access");
    assert!(!screen.rt.state.settings().meetings_agent_access);
    assert!(!settings_file::load(&path).settings.meetings_agent_access);
    assert_eq!(screen.rt.state.os_quit_request(), rune::QuitResponse::Quit);
    screen.update(|m| m.save(|s| s.meetings_agent_access = true));
    assert!(
        !settings_file::load(&path).settings.meetings_agent_access,
        "no saves accepted after quit"
    );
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
        main.apply_published_settings(&Settings {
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

// Headless dialog answers do not exercise Rune's native presenter. Keep its capability
// linked for the same Mac target whose main window offers Open, Save and Choose Folder.
#[cfg(target_os = "macos")]
#[test]
fn macos_shell_has_the_native_file_dialog_backend() {
    let _dialogs = rune::FileDialogs::native();
}

#[test]
fn meetings_save_folder_is_only_a_hint_and_can_be_forgotten() {
    let mut screen = meetings_screen("meetings-export-folder", true, false, (980.0, 1_300.0));
    let id = seed_meeting(&screen, 5);
    let favorite = screen._scratch.path().join("議事録");
    let elsewhere = screen._scratch.path().join("elsewhere.md");
    std::fs::create_dir(&favorite).unwrap();

    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.recording));
    screen.press("settings-meetings-export-choose");
    let (kind, options) = screen.rt.file_dialog().expect("folder chooser");
    assert_eq!(kind, rune::FileDialogKind::Folder);
    assert!(options.directory.is_none());
    screen.rt.resolve_file_dialog(None).unwrap();
    screen.settle();
    assert!(screen.services.settings().meetings_export_folder.is_none());

    screen.press("settings-meetings-export-choose");
    screen
        .rt
        .resolve_file_dialog(Some(favorite.clone()))
        .unwrap();
    screen.settle();
    assert_eq!(
        screen.services.settings().meetings_export_folder.as_deref(),
        favorite.to_str()
    );
    let json = std::fs::read_to_string(&screen.services.paths().settings).unwrap();
    assert_eq!(
        Settings::migrate(&json)
            .unwrap()
            .meetings_export_folder
            .as_deref(),
        favorite.to_str()
    );
    assert_eq!(std::fs::read_dir(&favorite).unwrap().count(), 0);

    screen.press("nav-meetings");
    screen.update(move |main| main.meetings_select(Some(id.clone())));
    screen.press("meetings-export");
    let (kind, options) = screen.rt.file_dialog().expect("manual Save dialog");
    assert_eq!(kind, rune::FileDialogKind::Save);
    assert_eq!(options.directory.as_ref(), Some(&favorite));
    screen.rt.resolve_file_dialog(None).unwrap();
    screen.settle();
    assert_eq!(std::fs::read_dir(&favorite).unwrap().count(), 0);
    screen.press("meetings-export");
    screen
        .rt
        .resolve_file_dialog(Some(elsewhere.clone()))
        .unwrap();
    screen.settle();
    assert!(
        elsewhere.is_file(),
        "save goes only to the destination confirmed"
    );
    assert_eq!(std::fs::read_dir(&favorite).unwrap().count(), 0);

    screen.press("nav-settings");
    screen.press("settings-meetings-export-forget");
    assert!(screen.services.settings().meetings_export_folder.is_none());
    screen.press("settings-meetings-export-choose");
    screen.rt.resolve_file_dialog(Some(favorite)).unwrap();
    screen.settle();
    screen.press("settings-meetings");
    assert!(screen.services.settings().meetings_export_folder.is_none());
    assert!(
        elsewhere.exists(),
        "forgetting never deletes exported copies"
    );
}

#[test]
fn clearing_search_does_not_restore_expired_or_old_epoch_recent_rows() {
    use murmur_core::meetings::TRANSCRIPT_RETENTION_MS;
    let mut screen = meetings_screen("stale-recent", true, true, SIZE);
    let id = seed_meeting(&screen, 5);
    screen.press("nav-meetings");
    screen.update(|main| main.meetings_select(Some(id)));
    let main = &screen.rt.state;
    let view = main.snapshot().unwrap().meetings.as_ref().unwrap();
    let snapshot = &view.snapshot;
    let epoch = snapshot.content_epoch;
    let started = snapshot.records[0].started_at_ms;
    let at_boundary = started + TRANSCRIPT_RETENTION_MS as i64;
    let rows = |e, now| main.library.rows(snapshot, Some(e), now).len();
    assert_eq!(rows(epoch, at_boundary), 1);
    assert_eq!(rows(epoch, at_boundary + 1), 0);
    assert_eq!(rows(epoch.wrapping_add(1), started), 0);
}

#[test]
fn delayed_detail_and_full_refresh_cannot_restore_a_previous_selection() {
    let mut screen = meetings_screen("stale-search-jump", true, true, SIZE);
    let a = seed_meeting(&screen, 5);
    let b = seed_meeting(&screen, 3);
    screen.press("nav-meetings");
    screen.update(|main| main.meetings_select(Some(a.clone())));
    let stale = screen.rt.state.snapshot().unwrap().clone();
    screen.update(|main| main.meetings_select(Some(b.clone())));
    let current = |m: &Main| {
        m.snapshot()
            .unwrap()
            .meetings
            .as_ref()
            .unwrap()
            .detail
            .as_ref()
            .unwrap()
            .summary
            .id
            .clone()
    };
    let recent = screen
        .rt
        .state
        .snapshot()
        .unwrap()
        .meetings
        .as_ref()
        .unwrap();
    assert_eq!(
        stale.meetings.as_ref().unwrap().snapshot.content_epoch,
        recent.snapshot.content_epoch
    );
    assert_eq!(current(&screen.rt.state), b);
    screen.update(|main| main.apply_meetings(stale.meetings.clone()));
    assert_eq!(current(&screen.rt.state), b);
    screen.update(|main| main.apply(stale));
    assert_eq!(current(&screen.rt.state), b);
}

#[test]
fn extended_retention_search_anchor_cannot_reappear_after_confirmed_shortening() {
    use murmur_core::meetings::{CompletedRetention, TurnId};
    let mut screen = meetings_screen("retention-search-anchor", true, true, SIZE);
    let meetings = screen.services.meetings().unwrap().clone();
    let change = meetings
        .preview_completed_retention(CompletedRetention::Thirty)
        .unwrap();
    assert!(meetings.apply_completed_retention(&change).unwrap());

    let id = seed_meeting(&screen, 9 * 24 * 60);
    let store = screen.services.store();
    let row = store.meeting(&id).unwrap().unwrap();
    let mut turns = store.meeting_turns(&id).unwrap();
    turns[0].text = "ＡＰＩ　ﾊﾟﾈﾙを追加".into();
    turns[1].text = "他の項目の確認".into();
    store.delete_meeting(&id).unwrap();
    store.insert_meeting(&row, &turns).unwrap();
    meetings.reload();
    let hits = meetings.search("API パネル").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].record.id, id);
    assert_eq!(hits[0].location.first(), Some((TurnId(0), 0)));

    screen.press("nav-meetings");
    screen.press("meetings-search");
    screen.rt.ime(Ime::Commit("API パネル".into()));
    screen.settle();
    screen.key(Key::Enter);
    screen.press("meetings-row-0");
    assert!(screen.text().contains("ＡＰＩ　ﾊﾟﾈﾙを追加"));
    let stale = screen.rt.state.snapshot().unwrap().clone();
    let old_epoch = stale.meetings.as_ref().unwrap().snapshot.content_epoch;
    let shorten = meetings
        .preview_completed_retention(CompletedRetention::One)
        .unwrap();
    assert_eq!(shorten.count(), 1);
    assert!(meetings.apply_completed_retention(&shorten).unwrap());
    assert_ne!(meetings.content_epoch(), old_epoch);
    assert!(meetings.search("API パネル").unwrap().is_empty());
    assert!(meetings.detail(&id).unwrap().is_none());
    // Before even the next refresh, old match/recent data must not be drawn.
    let old = &stale.meetings.as_ref().unwrap().snapshot;
    assert!(
        screen
            .rt
            .state
            .library
            .rows(
                old,
                Some(meetings.content_epoch()),
                chrono::Utc::now().timestamp_millis()
            )
            .is_empty()
    );
    screen.update(|main| main.apply_meetings(stale.meetings.clone()));
    screen.update(|main| main.apply(stale));
    screen.update(Main::meetings_changed);
    screen.update_tx(Main::scroll_to_search_match);
    assert!(!screen.text().contains("ＡＰＩ　ﾊﾟﾈﾙを追加"));
    assert!(!screen.has("meetings-copy"));
}

#[test]
fn word_search_opens_its_best_original_turn_in_the_detail_scroller() {
    let mut screen = meetings_screen("search-anchor", true, true, SIZE);
    let id = seed_meeting(&screen, 5);
    let store = screen.services.store();
    let row = store.meeting(&id).unwrap().unwrap();
    let mut turns = store.meeting_turns(&id).unwrap();
    turns[0].text = "ﾊﾟﾈﾙをＡＰＩへ追加".into();
    turns[1].text = "API パネルの更新です".into();
    store.delete_meeting(&id).unwrap();
    store.insert_meeting(&row, &turns).unwrap();
    screen.press("nav-meetings");
    screen.press("meetings-search");
    screen.rt.ime(Ime::Commit("API パネル".into()));
    screen.settle();
    screen.key(Key::Enter);
    assert!(
        screen.text().contains("0:02"),
        "best is the literal second turn"
    );
    screen.press("meetings-row-0");
    let elements = screen.rt.elements();
    let find = |key| {
        elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap()
    };
    let best = find("meetings-turn-1");
    let folded = find("meetings-turn-0");
    assert!(screen.text().contains("API パネルの更新です"));
    assert!(screen.text().contains("ﾊﾟﾈﾙをＡＰＩへ追加"));
    assert!(
        best.rect[1] < folded.rect[1],
        "best opens before earlier folded turn"
    );
    assert!(
        best.visible[3] > 0.0 && best.visible[3] + 0.5 >= best.rect[3],
        "matched turn scrolled into view"
    );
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
    store.delete_meeting(&row.id).unwrap();
    store.insert_meeting(&row, &turns).unwrap();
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
fn meetings_subtitle_buttons_export_the_full_transcript_only_after_confirmation() {
    for japanese in [false, true] {
        let mut screen = meetings_screen("subtitle-export", true, japanese, SIZE);
        let id = seed_meeting(&screen, 5);
        let store = screen.services.store();
        let row = store.meeting(&id).unwrap().unwrap();
        let mut turns = store.meeting_turns(&id).unwrap();
        turns[1].text = "次の開発の予定".into();
        store.delete_meeting(&row.id).unwrap();
        store.insert_meeting(&row, &turns).unwrap();
        screen.press("nav-meetings");
        screen.press("meetings-search");
        screen.key(Key::Text("local".into()));
        screen.press("meetings-find");
        screen.press("meetings-row-0");
        assert!(!screen.text().contains("次の開発の予定"));
        let preferred = screen._scratch.path().join("preferred");
        std::fs::create_dir(&preferred).unwrap();
        let folder = preferred.to_string_lossy().into_owned();
        screen.update(move |main| {
            main.save(move |settings| settings.meetings_export_folder = Some(folder));
        });
        screen.settle();
        screen.press("meetings-export");
        let (_, options) = screen.rt.file_dialog().expect("Markdown picker");
        assert_eq!(options.directory.as_ref(), Some(&preferred));
        screen.rt.resolve_file_dialog(None).unwrap();
        screen.settle();
        for (key, extension, name) in [
            ("meetings-export-srt", "srt", "SRT"),
            ("meetings-export-vtt", "vtt", "WebVTT"),
        ] {
            let path = screen._scratch.path().join(format!("saved.{extension}"));
            screen.press(key);
            let (kind, options) = screen.rt.file_dialog().expect("save picker");
            assert_eq!(kind, rune::FileDialogKind::Save);
            assert!(
                options.directory.is_none(),
                "subtitle picker uses the default directory"
            );
            assert!(options.title.contains(name));
            assert!(
                options
                    .file_name
                    .as_deref()
                    .is_some_and(|file| file.ends_with(&format!(".{extension}")))
            );
            screen.rt.resolve_file_dialog(None).unwrap();
            screen.settle();
            assert!(!path.exists());
            screen.press(key);
            screen.rt.resolve_file_dialog(Some(path.clone())).unwrap();
            screen.settle();
            let exported = std::fs::read_to_string(&path).unwrap();
            assert!(exported.contains("次の開発の予定") && exported.contains("the local side"));
            assert!(exported.contains(if japanese {
                "[自分 / マイク]"
            } else {
                "[You / Microphone]"
            }));
            assert!(exported.starts_with(if extension == "vtt" {
                "WEBVTT\n\n00:00:00.000 --> 00:00:01.000"
            } else {
                "1\n00:00:00,000 --> 00:00:01,000"
            }));
        }
        screen.press("meetings-delete");
        assert!(screen.has("confirm-delete-meeting"));
        screen.press("sheet-cancel");
    }
}

#[test]
fn meeting_export_actions_fit_the_narrow_window() {
    for japanese in [false, true] {
        let mut screen = meetings_screen("narrow-export", true, japanese, (720.0, 480.0));
        let id = seed_meeting(&screen, 5);
        screen.update(move |main| main.meetings_select(Some(id)));
        screen.press("nav-meetings");
        for key in [
            "meetings-copy",
            "meetings-export",
            "meetings-export-srt",
            "meetings-export-vtt",
            "meetings-delete",
        ] {
            let find = |screen: &Screen| {
                screen
                    .rt
                    .elements()
                    .into_iter()
                    .find(|el| el.key.as_deref() == Some(key))
                    .unwrap()
            };
            let control = find(&screen);
            if control.visible[3] + 0.5 < control.rect[3] {
                let (x, y) = screen.rt.find("meetings-detail").unwrap();
                screen.rt.wheel(x, y, -36.0);
                screen.settle();
            }
            let control = find(&screen);
            let [x, y, width, height] = control.rect;
            assert!(
                width > 10.0
                    && height > 10.0
                    && x + width <= 720.0
                    && y + height <= 480.0
                    && control.visible[2] + 0.5 >= width
                    && control.visible[3] + 0.5 >= height,
                "{key} does not fit: {:?} visible {:?}",
                control.rect,
                control.visible
            );
            if key.starts_with("meetings-export") {
                screen.press(key);
                assert!(screen.rt.file_dialog().is_some());
                screen.rt.resolve_file_dialog(None).unwrap();
                screen.settle();
            } else if key == "meetings-delete" {
                screen.press(key);
                assert!(screen.has("confirm-delete-meeting"));
                screen.press("sheet-cancel");
            }
        }
    }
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
    store.delete_meeting(&row.id).unwrap();
    store.insert_meeting(&row, &turns).unwrap();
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
fn edge_decisions_open_only_the_current_meeting_and_require_confirmation() {
    use murmur_core::meetings::Generation;
    let stamp = ControlStamp {
        generation: Generation(53),
        pause_epoch: 2,
        mic_segment: 3,
    };
    for ja in [true, false] {
        let mut screen = meetings_screen("edge-consent", true, ja, (720., 480.));
        let old = seed_meeting(&screen, 2);
        screen.press("nav-meetings");
        screen.update(|main| main.meetings().unwrap().select(Some(old)));
        for (sheet, key, action) in [
            (
                EdgeSheet::Mic,
                "confirm-edge-mic-resume",
                ConfirmAction::ResumeEdgeMic(stamp),
            ),
            (
                EdgeSheet::Both,
                "confirm-resume-meeting",
                ConfirmAction::ResumeEdgeMeeting(stamp),
            ),
            (
                EdgeSheet::Stop,
                "confirm-stop-meeting",
                ConfirmAction::StopMeeting(stamp.generation),
            ),
        ] {
            screen.update_tx(|main, tx| main.open_edge_sheet(stamp, sheet, tx));
            assert!(screen.has(key));
            assert!(screen.rt.state.meeting_records_hidden);
            assert!(!screen.text().contains("the local side"));
            assert_eq!(screen.rt.state.confirm().unwrap().action, action);
            screen.key(Key::Escape);
            assert!(!screen.has(key));
            assert!(
                screen
                    .services
                    .meetings()
                    .unwrap()
                    .recording_controls()
                    .is_none()
            );
            // Accepting a stale sheet cannot start or stop a new capture.
            screen.update_tx(|main, tx| main.open_edge_sheet(stamp, sheet, tx));
            for _ in 0..4 {
                if screen
                    .rt
                    .elements()
                    .iter()
                    .any(|e| e.focused && e.key.as_deref() == Some("sheet-confirm"))
                {
                    break;
                }
                screen.key(Key::Tab);
            }
            assert!(
                screen
                    .rt
                    .elements()
                    .iter()
                    .any(|e| e.focused && e.key.as_deref() == Some("sheet-confirm"))
            );
            screen.key(Key::Text(" ".into()));
            screen.rt.key_up(Key::Text(" ".into()).into());
            screen.settle();
            assert!(
                screen.rt.state.confirm().is_none(),
                "Space released on confirm dismisses the sheet"
            );
            if matches!(sheet, EdgeSheet::Mic | EdgeSheet::Both) {
                let message = screen.rt.state.t().meeting_edge_resume_refused();
                assert_eq!(
                    ui::toast_text(screen.rt.state.toasts()),
                    Some(message.as_str())
                );
                assert!(
                    screen.text().contains(&message),
                    "the refusal must be visible"
                );
            }
            assert!(!screen.has(key));
            assert!(
                screen
                    .services
                    .meetings()
                    .unwrap()
                    .recording_controls()
                    .is_none()
            );
        }
    }
}

// UI-only input: a real Rune view over a fake recording snapshot and an idle coordinator.
fn fake_recording(screen: &mut Screen, id: &str, elapsed: u64) {
    let id = id.to_owned();
    screen.update(move |main| {
        main.active_meeting.begin(id.clone());
        let snapshot = &mut main
            .snapshot
            .as_mut()
            .unwrap()
            .meetings
            .as_mut()
            .unwrap()
            .snapshot;
        snapshot.capture_id = Some(id);
        snapshot.state = murmur_core::meetings::State::Recording;
        snapshot.elapsed_ms = elapsed;
        snapshot.levels = [0.30, 0.65];
    });
    screen.settle();
}

#[test]
fn recording_canvas_keeps_stop_and_sources_visible_in_both_layouts() {
    for japanese in [false, true] {
        for size in [SIZE, (720.0, 480.0)] {
            let mut screen = meetings_screen("meetings-preview", true, japanese, size);
            let id = seed_meeting(&screen, 5);
            screen.update(move |main| main.meetings_select(Some(id)));
            screen.press("nav-meetings");
            assert!(screen.has("meetings-export"));
            fake_recording(&mut screen, "live-fixture", 74_000);
            screen.update(|main| {
                main.snapshot
                    .as_mut()
                    .unwrap()
                    .meetings
                    .as_mut()
                    .unwrap()
                    .snapshot
                    .warnings = vec![murmur_core::meetings::Warning::SourceLost {
                    source: murmur_core::meetings::Source::MacAudio,
                    at_ms: 5_000,
                }];
            });
            screen.settle();
            assert!(screen.text().contains("1:14"));
            assert!(screen.has("meetings-recording-transcript"));
            assert!(screen.has("meetings-warning-0"));
            assert!(
                screen
                    .text()
                    .contains(screen.rt.state.t().meetings.source_loss_scope)
            );
            assert!(
                !screen
                    .text()
                    .contains(screen.rt.state.t().meetings.both_scope)
            );
            assert!(!screen.has("meetings-notice"));
            assert!(!screen.has("meetings-export"));
            assert!(!screen.text().contains("the local side"));
            assert!(screen.has("meetings-toggle-captions"));
            assert!(screen.has("meetings-captions-off"));
            assert!(!screen.has("meetings-summary-panel"));
            assert!(screen.has("meetings-bookmark-help"));
            let transcript = format!("tab-{}", screen.rt.state.t().meetings.active_transcript);
            screen.press(&transcript);
            assert!(
                screen
                    .text()
                    .contains(screen.rt.state.t().meetings.active_preview_off)
            );
            screen.press("meetings-layout");
            assert!(screen.has("meetings-live-split"));
            for key in [
                "meetings-stop",
                "meetings-mark",
                "meetings-hide",
                "meetings-toggle-captions",
                "meetings-memo-editor",
                "meetings-level-mic",
                "meetings-level-mac",
            ] {
                let control = screen
                    .rt
                    .elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap();
                let [x, y, w, h] = control.visible;
                assert!(
                    w > 0.0 && h > 0.0 && x + w <= size.0 && y + h <= size.1,
                    "{key}: {control:?}"
                );
            }
            screen.press("meetings-toggle-captions");
            assert!(
                screen
                    .services
                    .meetings()
                    .unwrap()
                    .preview("live-fixture")
                    .is_none()
            );
            // The synthetic snapshot cannot stop or present a confirmation for an idle recorder.
            screen.press("meetings-stop");
            assert!(screen.rt.state.confirm().is_none());
        }
    }
}

#[test]
fn meeting_mic_controls_show_acknowledged_state_and_caption_notice_in_both_languages() {
    use murmur_runtime::meetings::MicMode;
    for japanese in [false, true] {
        let mut screen = meetings_screen("meeting-mic-control", true, japanese, (720.0, 480.0));
        screen.press("nav-meetings");
        fake_recording(&mut screen, "live-mic-fixture", 74_000);
        for (mode, ready, dictation) in [
            (MicMode::Recording, true, false),
            (MicMode::Muting, false, false),
            (MicMode::Muted, true, false),
            (MicMode::Muted, false, true),
            (MicMode::Resuming, false, false),
        ] {
            screen.update(move |main| {
                let s = &mut main
                    .snapshot
                    .as_mut()
                    .unwrap()
                    .meetings
                    .as_mut()
                    .unwrap()
                    .snapshot;
                s.mic_mode = Some(mode);
                s.mic_control_ready = ready;
                s.mic_dictation_active = dictation;
                s.pause_ready = mode == MicMode::Recording;
                s.preview_blocked = mode != MicMode::Recording;
            });
            screen.settle();
            let labels = &screen.rt.state.t().meetings;
            let status = match mode {
                MicMode::Recording => labels.state_recording,
                MicMode::Muting => labels.mic_muting,
                MicMode::Muted if dictation => labels.mic_dictation_active,
                MicMode::Muted => labels.mic_muted,
                MicMode::Resuming => labels.mic_resuming,
            };
            assert!(screen.text().contains(status));
            let expected_scope = match mode {
                MicMode::Recording => labels.both_scope,
                MicMode::Muting => labels.closing_mic_scope,
                MicMode::Resuming => labels.reopening_mic_scope,
                MicMode::Muted if dictation => labels.borrowed_mic_scope,
                MicMode::Muted => labels.mic_scope,
            };
            assert!(screen.text().contains(expected_scope));
            if matches!(mode, MicMode::Muting | MicMode::Resuming) {
                assert!(!screen.text().contains(labels.mic_scope));
                assert!(!screen.text().contains(labels.borrowed_mic_scope));
            }
            if mode == MicMode::Muted {
                assert!(screen.text().contains(labels.resume_mic));
                assert!(screen.text().contains(labels.pause_requires_mic));
                assert!(screen.text().contains(labels.stop));
            }
            for key in [
                "meetings-mic-toggle",
                "meetings-pause-toggle",
                "meetings-stop",
                "meetings-level-mac",
            ] {
                let el = screen
                    .rt
                    .elements()
                    .into_iter()
                    .find(|el| el.key.as_deref() == Some(key))
                    .unwrap();
                let [x, y, w, h] = el.visible;
                assert!(
                    w > 0.0 && h > 0.0 && x + w <= 720.0 && y + h <= 480.0,
                    "{key}: {el:?}"
                );
            }
            // Fake drawing state cannot send a microphone command to the actual idle coordinator.
            screen.press("meetings-mic-toggle");
            assert_eq!(
                screen.services.meetings().unwrap().snapshot().mic_mode,
                None
            );
        }
        let transcript = format!("tab-{}", screen.rt.state.t().meetings.active_transcript);
        screen.press(&transcript);
        assert!(
            screen
                .text()
                .contains(screen.rt.state.t().meetings.mic_preview_blocked)
        );
        screen.press("meetings-toggle-captions");
        assert!(
            screen
                .services
                .meetings()
                .unwrap()
                .preview("live-mic-fixture")
                .is_none()
        );
    }
}

#[test]
#[ignore = "requires GPU; set MURMUR_PREVIEW_DIR to existing scratch directory"]
fn render_meeting_mic_muted_preview() {
    use murmur_runtime::meetings::MicMode;
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};
    let out = std::path::PathBuf::from(
        std::env::var_os("MURMUR_PREVIEW_DIR").expect("preview directory"),
    );
    let (w, h) = (720, 480);
    let gpu = Gpu::headless();
    let target = Offscreen::new(&gpu.device, w, h);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    for (japanese, dictation, name) in [
        (true, false, "Murmur-Mic-Muted-JA.png"),
        (false, false, "Murmur-Mic-Muted-EN.png"),
        (true, true, "Murmur-Mic-Dictation-JA.png"),
        (false, true, "Murmur-Mic-Dictation-EN.png"),
    ] {
        let mut screen = meetings_screen(
            "meeting-mic-muted-render",
            true,
            japanese,
            (w as f32, h as f32),
        );
        screen.press("nav-meetings");
        fake_recording(&mut screen, "mic-muted-render-fixture", 74_000);
        screen.update(move |main| {
            let s = &mut main
                .snapshot
                .as_mut()
                .unwrap()
                .meetings
                .as_mut()
                .unwrap()
                .snapshot;
            s.mic_mode = Some(MicMode::Muted);
            s.mic_control_ready = !dictation;
            s.mic_dictation_active = dictation;
            s.pause_ready = false;
            s.preview_blocked = true;
            s.levels = [0.0, 0.65];
        });
        let transcript = format!("tab-{}", screen.rt.state.t().meetings.active_transcript);
        screen.press(&transcript);
        screen.settle();
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut screen.rt);
        write_png(&out.join(name), w, h, &target.read(&gpu.device)).unwrap();
    }
}

#[test]
fn meeting_memo_survives_switching_panes_but_only_appears_in_its_own_record() {
    let mut screen = meetings_screen("meetings-02b-memo", true, true, SIZE);
    let same = seed_meeting(&screen, 5);
    let other = seed_meeting(&screen, 4);
    screen.press("nav-meetings");
    fake_recording(&mut screen, &same, 74_000);
    screen.press("tab-メモ");
    screen.press("meetings-memo-editor");
    screen
        .rt
        .ime(Ime::Preedit("けってい".into(), None, Vec::new()));
    screen.rt.ime(Ime::Commit("来週レビュー".into()));
    screen.key(Key::Enter);
    screen.rt.ime(Ime::Commit("議題を共有する".into()));
    screen.press("tab-ライブ文字起こし");
    assert!(!screen.has("meetings-memo-editor"));
    screen.press("meetings-layout");
    assert!(screen.has("meetings-memo-editor"));
    assert!(screen.text().contains("来週レビュー\n議題を共有する"));
    screen.press("meetings-hide");
    // Headless has no window handle. Reopening the private view exercises the same
    // state-preserving path as the edge after its separate live-generation guard.
    screen.update_tx(Main::open_private_meetings);
    fake_recording(&mut screen, &same, 80_000);
    assert!(screen.has("meetings-live-split"));
    assert!(screen.text().contains("来週レビュー"));
    assert!(screen.text().contains("1:20"));
    screen.press("nav-home");
    screen.press("nav-meetings");
    screen.update(move |main| main.meetings_select(Some(other.clone())));
    assert!(!screen.has("meetings-review-memo"));
    assert!(!screen.text().contains("来週レビュー"));
    screen.update(|main| main.meetings_select(Some(same.clone())));
    assert!(screen.has("meetings-review-memo"));
    fake_recording(&mut screen, "next-fixture", 1000);
    assert!(!screen.has("meetings-live-split"));
    assert!(!screen.text().contains("来週レビュー"));
}

#[test]
#[ignore = "requires a GPU; set MURMUR_PREVIEW_DIR to an existing output directory"]
fn render_meeting_02b_preview() {
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};

    let out = std::env::var_os("MURMUR_PREVIEW_DIR").expect("preview directory");
    let out = std::path::PathBuf::from(out);
    let (w, h) = (980, 660);
    let mut screen = meetings_screen("meetings-02b-render", true, true, (w as f32, h as f32));
    screen.press("nav-meetings");
    fake_recording(&mut screen, "render-fixture", 74_000);
    screen.press("tab-メモ");
    screen.press("meetings-memo-editor");
    screen.rt.ime(Ime::Commit("来週のデモに向けて".into()));
    screen.key(Key::Enter);
    screen
        .rt
        .ime(Ime::Commit("議題を整理して金曜までに共有する。".into()));
    let gpu = Gpu::headless();
    let target = Offscreen::new(&gpu.device, w, h);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    for name in ["Murmur-02B-Rune-Compact.png", "Murmur-02B-Rune-Split.png"] {
        screen.settle();
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut screen.rt);
        write_png(&out.join(name), w, h, &target.read(&gpu.device)).unwrap();
        if !screen.has("meetings-live-split") {
            screen.press("meetings-layout");
        }
    }
}

#[test]
fn summary_citation_reveals_its_final_transcript_turn() {
    use murmur_core::meeting_notes::{Citation, Kind};
    use murmur_runtime::meetings::notes::Status;

    let mut screen = meetings_screen("meetings-02b-citation", true, false, SIZE);
    let id = seed_meeting(&screen, 5);
    screen.press("nav-meetings");
    screen.update(move |main| {
        main.meetings_select(Some(id));
        let detail = main
            .snapshot
            .as_mut()
            .unwrap()
            .meetings
            .as_mut()
            .unwrap()
            .detail
            .as_mut()
            .unwrap();
        let template = detail.turns[0].clone();
        detail.turns = (0..19)
            .map(|i| {
                let mut turn = template.clone();
                turn.ordinal = murmur_core::meetings::TurnId(i as u32);
                turn.start_frame = i * 32000;
                turn.end_frame = turn.start_frame + 16000;
                turn
            })
            .collect();
        let decision = "We decided to ship.";
        detail.turns[18].text = decision.to_owned();
        detail.notes = Status::Ready(vec![Citation {
            kind: Kind::Decision,
            turn: murmur_core::meetings::TurnId(18),
            bytes: 0..decision.len(),
        }]);
    });
    screen.settle();
    let visible_height = |screen: &Screen| {
        screen
            .rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("meetings-turn-18"))
            .unwrap()
            .visible[3]
    };
    assert_eq!(visible_height(&screen), 0.0);
    screen.press("notes-at-18-0");
    assert!(visible_height(&screen) > 0.0);
}

#[test]
fn a_marker_reveals_the_correct_transcript_turn_even_with_search_filtering() {
    use murmur_core::meetings::{Source, frame_at};
    use murmur_runtime::adapters::store::TurnRow;
    let mut screen = meetings_screen("meetings-markers", true, true, SIZE);
    let id = seed_meeting(&screen, 5);
    let store = screen.services.store();
    let row = store.meeting(&id).unwrap().unwrap();
    let turns: Vec<_> = (0..24)
        .map(|i| TurnRow {
            ordinal: murmur_core::meetings::TurnId(i as u32),
            source: Source::MacAudio,
            start_frame: frame_at(i * 2200),
            end_frame: frame_at(i * 2200 + 1500),
            text: if i == 0 {
                "開発の予定".into()
            } else {
                format!("発言 {i} のテスト")
            },
        })
        .collect();
    store.delete_meeting(&row.id).unwrap();
    store.insert_meeting(&row, &turns).unwrap();
    screen.press("nav-meetings");
    screen.press("meetings-search");
    screen.rt.ime(Ime::Commit("開発".into()));
    screen.key(Key::Enter);
    screen.settle();
    screen.press("meetings-row-0");
    screen.update(|main| {
        let detail = main
            .snapshot
            .as_mut()
            .unwrap()
            .meetings
            .as_mut()
            .unwrap()
            .detail
            .as_mut()
            .unwrap();
        detail.markers = [42_000, 59_900]
            .into_iter()
            .enumerate()
            .map(|(i, at_ms)| murmur_runtime::adapters::store::MarkerRow {
                ordinal: murmur_core::meetings::MarkerId(i as u32),
                at_ms,
                label: None,
            })
            .collect();
    });
    screen.settle();
    assert!(!screen.has("meetings-turn-19"));
    assert!(screen.has("meetings-marker-0"));
    assert!(screen.text().contains("近くに発言がありません"));
    screen.press("meetings-marker-0");
    assert!(screen.rt.state.library.full);
    let visible = screen
        .rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("meetings-turn-19"))
        .expect("the marker reveals its target")
        .visible;
    assert!(visible[2] > 0.0 && visible[3] > 0.0, "{visible:?}");
    screen.update(|main| main.meeting_records_hidden = true);
    screen.settle();
    assert!(!screen.has("meetings-marker-0"));
}

#[test]
fn a_named_marker_is_edited_through_rune_without_exporting_its_label() {
    let mut screen = meetings_screen("named-moment", true, true, (980.0, 960.0));
    let id = seed_meeting_with_markers(&screen, 5, &[500, 25_008]);
    screen.press("nav-meetings");
    screen.press("meetings-row-0");
    screen.press("meetings-marker-name-1");
    screen.press("meetings-marker-input");
    screen.rt.ime(Ime::Commit("📝 次回までの確認".into()));
    screen.settle();
    assert!(screen.has("meetings-marker-save"));
    screen.press("meetings-marker-save");
    let meetings = screen.services.meetings().unwrap();
    let detail = meetings.detail(&id).unwrap().unwrap();
    assert_eq!(
        detail.markers[1].label.as_deref(),
        Some("📝 次回までの確認")
    );
    assert_eq!(detail.markers[1].at_ms, 25_008);
    assert!(screen.text().contains("📝 次回までの確認"));
    assert!(screen.text().contains("00:25.008") || screen.text().contains("0:25.008"));
    assert!(
        !meetings
            .markdown(&id, true)
            .unwrap()
            .contains("次回までの確認")
    );
    assert!(meetings.search("次回までの確認").unwrap().is_empty());
    screen.press("meetings-marker-name-1");
    screen.press("meetings-marker-input");
    screen.rt.ime(Ime::Commit("下書き".into()));
    screen.press("meetings-marker-cancel");
    assert_eq!(
        screen
            .services
            .meetings()
            .unwrap()
            .detail(&id)
            .unwrap()
            .unwrap()
            .markers[1]
            .label
            .as_deref(),
        Some("📝 次回までの確認")
    );
}

#[test]
#[ignore = "requires a GPU; set MURMUR_PREVIEW_DIR to an existing output directory"]
fn render_named_moments_preview() {
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};
    let out = std::path::PathBuf::from(
        std::env::var_os("MURMUR_PREVIEW_DIR").expect("preview directory"),
    );
    let (w, h) = (980, 900);
    let mut screen = meetings_screen("named-moment-preview", true, true, (w as f32, h as f32));
    let id = seed_meeting_with_markers(&screen, 5, &[500, 4_500, 25_008]);
    screen.press("nav-meetings");
    screen.press("meetings-row-0");
    let meetings = screen.services.meetings().unwrap();
    let detail = meetings.detail(&id).unwrap().unwrap();
    assert!(
        meetings
            .name_marker(&id, &detail.markers[0], "開始時の確認")
            .unwrap()
    );
    assert!(
        meetings
            .name_marker(&id, &detail.markers[2], "来週までの対応")
            .unwrap()
    );
    screen.update(Main::meetings_changed);
    let gpu = Gpu::headless();
    let target = Offscreen::new(&gpu.device, w, h);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    for name in ["Murmur-Moments.png", "Murmur-Moments-Edit.png"] {
        screen.settle();
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut screen.rt);
        write_png(&out.join(name), w, h, &target.read(&gpu.device)).unwrap();
        if !screen.has("meetings-marker-input") {
            screen.press("meetings-marker-name-1");
        }
    }
}

#[test]
fn selected_utterance_removal_asks_first_and_rejects_old_rune_snapshots() {
    use murmur_core::meetings::TurnId;
    for japanese in [true, false] {
        let mut screen = meetings_screen("remove-selected", true, japanese, (980.0, 1050.0));
        let id = seed_meeting_with_markers(&screen, 5, &[3_500]);
        let store = screen.services.store().clone();
        let row = store.meeting(&id).unwrap().unwrap();
        let mut turns = store.meeting_turns(&id).unwrap();
        turns[1].text = "SECRET removal fixture".into();
        turns.push(murmur_runtime::adapters::store::TurnRow {
            ordinal: TurnId(11),
            source: murmur_core::meetings::Source::Microphone,
            start_frame: 80_000,
            end_frame: 96_000,
            text: "retained fixture".into(),
        });
        store.delete_meeting(&row.id).unwrap();
        store.insert_meeting(&row, &turns).unwrap();
        screen.services.meetings().unwrap().reload();
        screen.press("nav-meetings");
        screen.press("meetings-row-0");
        let stale = screen.rt.state.snapshot().unwrap().meetings.clone();
        screen.press("meetings-select-turns");
        screen.press("meetings-select-turn-1");
        screen.press("meetings-remove-turns");
        assert!(screen.has("confirm-remove-meeting-turns"));
        assert!(screen.text().contains(if japanese {
            "元に戻せません"
        } else {
            "cannot be undone"
        }));
        screen.press("sheet-cancel");
        assert_eq!(store.meeting_turns(&id).unwrap().len(), 3);
        screen.press("meetings-remove-turns");
        screen.press("sheet-confirm");
        assert_eq!(store.meeting(&id).unwrap().unwrap().content_revision, 1);
        let retained = store.meeting_turns(&id).unwrap();
        assert_eq!(
            retained.iter().map(|t| t.ordinal).collect::<Vec<_>>(),
            [TurnId(0), TurnId(11)]
        );
        assert!(!screen.text().contains("SECRET removal fixture"));
        assert!(screen.has("meetings-turn-11"));
        screen.update(|main| main.apply_meetings(stale));
        assert!(!screen.text().contains("SECRET removal fixture"));
        assert!(screen.has("meetings-turn-11"));
        // Selection of all surviving turns is not silently limited to one row.
        screen.press("meetings-select-turns");
        screen.press("meetings-select-turn-0");
        screen.press("meetings-select-turn-11");
        screen.press("meetings-remove-turns");
        screen.press("sheet-confirm");
        assert!(store.meeting_turns(&id).unwrap().is_empty());
        assert_eq!(store.meeting(&id).unwrap().unwrap().content_revision, 2);
        assert!(screen.text().contains(if japanese {
            "保存済みの発言はすべて削除"
        } else {
            "All saved utterances were deleted"
        }));
        assert!(!screen.has("meetings-select-turns"));
    }
}

#[test]
fn a_save_dialog_open_before_removal_cannot_export_the_old_revision() {
    use murmur_core::meetings::TurnId;
    let mut screen = meetings_screen("stale-save-removal", true, false, (980.0, 900.0));
    let id = seed_meeting(&screen, 5);
    screen.press("nav-meetings");
    screen.press("meetings-row-0");
    screen.press("meetings-export");
    let dir = std::env::temp_dir().join(format!("murmur-stale-save-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("stale.md");
    screen.update(|main| main.meetings_remove_turns(id.clone(), 0, vec![TurnId(1)]));
    screen.rt.resolve_file_dialog(Some(path.clone())).unwrap();
    screen.settle();
    assert!(!path.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "requires GPU; set MURMUR_PREVIEW_DIR to an existing directory"]
fn render_utterance_removal_preview() {
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};
    let out = std::path::PathBuf::from(
        std::env::var_os("MURMUR_PREVIEW_DIR").expect("preview directory"),
    );
    let (w, h) = (980, 900);
    let mut screen = meetings_screen("removal-preview", true, true, (w as f32, h as f32));
    let id = seed_meeting_with_markers(&screen, 5, &[750]);
    let store = screen.services.store().clone();
    let row = store.meeting(&id).unwrap().unwrap();
    let mut turns = store.meeting_turns(&id).unwrap();
    turns[0].text = "次回のデザインを確認します。".into();
    turns[1].text = "この発言は共有前に削除する例です。".into();
    store.delete_meeting(&row.id).unwrap();
    store.insert_meeting(&row, &turns).unwrap();
    screen.press("nav-meetings");
    screen.press("meetings-row-0");
    screen.press("meetings-select-turns");
    screen.press("meetings-select-turn-1");
    let gpu = Gpu::headless();
    let target = Offscreen::new(&gpu.device, w, h);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    for name in [
        "Murmur-Removal-Selected.png",
        "Murmur-Removal-Confirm.png",
        "Murmur-Removal-Done.png",
    ] {
        screen.settle();
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut screen.rt);
        write_png(&out.join(name), w, h, &target.read(&gpu.device)).unwrap();
        if name.contains("Selected") {
            screen.press("meetings-remove-turns");
        }
        if name.contains("Confirm") {
            screen.press("sheet-confirm");
        }
    }
}

#[test]
fn quick_history_picker_is_opt_in_and_switches_original_and_processed() {
    let inputs = [
        TranscriptRow {
            raw_text: Some("原文の例".to_owned()),
            ..translated("latest", 1, "processed fixture", "規則適用後の例")
        },
        row("older", 2, "second fixture"),
        row("expired", 3000, "expired fixture"),
        failed("failed", 0),
    ];
    let settings = Settings {
        onboarding_completed: true,
        history_retention: murmur_core::settings::HistoryRetention::Days { days: 1 },
        ..Settings::default()
    };
    let mut screen = Screen::sized(
        "quick-history",
        settings.clone(),
        &inputs[..3],
        (720.0, 480.0),
    );
    screen.services.store().insert(&inputs[3]).unwrap();
    screen.update_tx(Main::load_quick_history);
    assert!(!screen.has("quick-history-picker"));
    let enabled = Settings {
        quick_history_enabled: true,
        ..settings.clone()
    };
    screen.services.replace_settings(enabled.clone());
    screen.update(|main| main.apply_published_settings(&enabled));
    let mut pill = screen.services.pill_state();
    let idle = pill.clone();
    pill.view = murmur_core::session::PillView::Delivering;
    screen.services.set_pill_state(pill);
    screen.update_tx(Main::load_quick_history);
    assert!(
        !screen.has("quick-history-picker"),
        "do not divert an in-flight paste"
    );
    screen.services.set_pill_state(idle);
    screen.update_tx(Main::load_quick_history);
    assert!(screen.has("quick-history-picker"));
    assert!(!screen.has("nav-history"), "do not expose the prior screen");
    assert!(screen.text().contains("processed fixture"));
    assert!(!screen.text().contains("expired fixture"));
    assert!(!screen.has("quick-history-row-2"));
    screen.press("quick-history-original");
    assert!(screen.text().contains("原文の例"));
    screen.press("quick-history-processed");
    assert!(!screen.text().contains("原文の例"));
    screen.press("quick-history-row-1");
    assert!(screen.text().contains("second fixture"));
    screen.key(Key::Escape);
    screen.settle();
    assert!(!screen.has("quick-history-picker"));
    screen.update_tx(Main::load_quick_history);
    assert!(screen.has("quick-history-picker"));
    screen.update(|main| main.apply_published_settings(&settings));
    assert!(!screen.has("quick-history-picker"));
}

#[test]
fn quick_history_searches_older_originals_and_respects_date_deletion_and_keyboard_choice() {
    let settings = Settings {
        onboarding_completed: true,
        quick_history_enabled: true,
        history_retention: murmur_core::settings::HistoryRetention::Days { days: 30 },
        ..Settings::default()
    };
    let mut inputs: Vec<_> = (0..9)
        .map(|i| row(&format!("r{i}"), i, &format!("Recent {i}")))
        .collect();
    inputs.push(TranscriptRow {
        raw_text: Some("試験%_old".into()),
        ..row("older", 2900, "older processed")
    });
    inputs.push(TranscriptRow {
        raw_text: Some("試験%_new".into()),
        ..row("newer", 1800, "newer processed")
    });
    let mut screen = Screen::sized("searchable-picker", settings, &inputs, (720.0, 480.0));
    screen.update_tx(Main::load_quick_history);
    assert!(!screen.text().contains("older processed"));
    screen.press("quick-history-next");
    assert!(screen.text().contains("older processed"));
    screen.press("quick-history-prev");
    assert!(!screen.text().contains("older processed"));
    screen.press("quick-history-search");
    screen.rt.ime(Ime::Commit("試験%_".into()));
    screen.settle();
    assert!(screen.text().contains("older processed"));
    assert!(!screen.text().contains("Recent 0"));
    screen.key(Key::Down);
    screen.press("quick-history-original");
    assert!(screen.text().contains("試験%_old"));
    screen.press("quick-history-day");
    assert!(!screen.has("quick-history-copy"));
    screen.press("quick-history-week");
    assert!(screen.text().contains("older processed"));
    screen.services.store().delete("older").unwrap();
    screen.update(|_| ());
    assert!(
        !screen.text().contains("older processed"),
        "do not render stale rows"
    );
    screen.update(Main::reconcile_quick_history);
    assert!(screen.text().contains("newer processed"));
    assert!(!screen.text().contains("older processed"));
    screen.services.store().delete_all().unwrap();
    screen.update(Main::reconcile_quick_history);
    assert!(!screen.has("quick-history-copy"));
}

#[test]
fn quick_history_copy_resolves_current_row_and_checks_secure_input_again() {
    use crate::views::quick_history::Version;
    let settings = Settings {
        onboarding_completed: true,
        quick_history_enabled: true,
        history_retention: murmur_core::settings::HistoryRetention::Days { days: 1 },
        ..Settings::default()
    };
    let rows = [
        TranscriptRow {
            raw_text: Some("原文の例".to_owned()),
            ..translated("recent", 1, "processed fixture", "規則適用後の例")
        },
        row("expired", 3000, "expired"),
    ];
    let screen = Screen::new("quick-history-copy", settings, &rows);
    let clipboard = std::cell::RefCell::new(String::new());
    let copy = |body: &str| {
        clipboard.replace(body.to_owned());
        Ok(())
    };
    let evals = std::cell::Cell::new(0);
    let deny_second = || {
        let eval = evals.get();
        evals.set(eval + 1);
        eval == 1
    };
    let f =
        |id, version| copy_saved_quick_history(&screen.services, id, version, None, || false, copy);
    assert!(
        copy_saved_quick_history(
            &screen.services,
            "recent",
            Version::Original,
            None,
            deny_second,
            copy
        )
        .is_err()
    );
    assert_eq!(evals.get(), 2);
    assert!(clipboard.borrow().is_empty());
    assert!(f("recent", Version::Original).is_ok());
    assert_eq!(*clipboard.borrow(), "原文の例");
    assert!(f("recent", Version::Processed).is_ok());
    assert_eq!(*clipboard.borrow(), "processed fixture");
    assert!(f("expired", Version::Processed).is_err());
    assert!(f("missing-or-deleted", Version::Original).is_err());
    assert_eq!(*clipboard.borrow(), "processed fixture");
}

#[test]
fn admitted_quick_copy_cannot_be_overtaken_by_erase_or_another_publication() {
    use crate::views::quick_history::Version;
    use murmur_runtime::adapters::store::StoreError;
    use std::sync::mpsc::sync_channel;
    let settings = Settings {
        onboarding_completed: true,
        quick_history_enabled: true,
        history_retention: murmur_core::settings::HistoryRetention::Forever,
        ..Default::default()
    };
    let screen = Screen::new(
        "ordered-picker-copy",
        settings,
        &[row("old", 2000, "fixture")],
    );
    let app = screen.services.clone();
    let store = app.store();
    assert!(
        copy_saved_quick_history(
            &app,
            "old",
            Version::Processed,
            Some(1),
            || false,
            |_| Ok(())
        )
        .is_err()
    );
    let (inside, wait_inside) = sync_channel(1);
    let (resume, wait_resume) = sync_channel(1);
    let publisher = app.clone();
    std::thread::scope(|scope| {
        let first = scope.spawn(move || {
            copy_saved_quick_history(
                &publisher,
                "old",
                Version::Processed,
                None,
                || false,
                |_| {
                    inside.send(()).unwrap();
                    wait_resume.recv_timeout(Duration::from_secs(5)).unwrap();
                    Ok(())
                },
            )
        });
        wait_inside.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(
            store.delete("old"),
            Err(StoreError::DictationBusy)
        ));
        assert!(matches!(store.delete_all(), Err(StoreError::DictationBusy)));
        let (queued, wait_queued) = sync_channel(1);
        let retention_app = app.clone();
        let purge = scope.spawn(move || {
            queued.send(()).unwrap();
            murmur_runtime::history::apply_retention(
                retention_app.store(),
                murmur_core::settings::HistoryRetention::Days { days: 1 },
            );
        });
        wait_queued.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(store.get("old").unwrap().is_some());
        assert!(
            copy_saved_quick_history(
                &app,
                "old",
                Version::Processed,
                None,
                || false,
                |_| panic!("no second publish while first is in flight")
            )
            .is_err()
        );
        resume.send(()).unwrap();
        assert!(first.join().unwrap().is_ok());
        purge.join().unwrap();
    });
    assert!(store.get("old").unwrap().is_none());
    assert!(store.list("", 8, 0).unwrap().is_empty());
    assert!(
        copy_saved_quick_history(
            &app,
            "old",
            Version::Processed,
            None,
            || false,
            |_| panic!("no publish after erase")
        )
        .is_err()
    );
}

#[test]
fn private_meeting_return_supersedes_the_quick_history_picker() {
    let mut screen = meetings_screen("integrated-meeting-return", true, false, SIZE);
    let mut settings = screen.services.settings().as_ref().clone();
    settings.quick_history_enabled = true;
    screen.services.replace_settings(settings.clone());
    screen.update(|main| main.apply_published_settings(&settings));
    screen.press("nav-meetings");
    assert!(screen.rt.state.showing_meetings());
    screen.update_tx(Main::load_quick_history);
    assert!(screen.has("quick-history-picker"));
    assert!(!screen.rt.state.showing_meetings());
    screen.update_tx(Main::open_private_meetings);
    assert!(screen.rt.state.showing_meetings());
    assert!(!screen.has("quick-history-picker"));
    assert!(screen.rt.state.meeting_records_hidden);
}

#[test]
fn whole_meeting_pause_toolbar_has_localized_status_at_minimum_size() {
    use murmur_runtime::meetings::{MicMode, PauseMode};
    for japanese in [true, false] {
        let mut screen = meetings_screen("meeting-pause-ui", true, japanese, (720.0, 480.0));
        screen.press("nav-meetings");
        fake_recording(&mut screen, "pause-ui-fixture", 74_000);
        for mode in [PauseMode::Pausing, PauseMode::Paused, PauseMode::Resuming] {
            screen.update(|main| {
                let s = &mut main
                    .snapshot
                    .as_mut()
                    .unwrap()
                    .meetings
                    .as_mut()
                    .unwrap()
                    .snapshot;
                s.pause_mode = mode;
                s.pause_ready = mode == PauseMode::Paused;
                s.mic_mode = Some(MicMode::Recording);
                s.mic_control_ready = false;
                s.preview_blocked = true;
                s.levels = [0.0, 0.0];
            });
            screen.settle();
            let labels = &screen.rt.state.t().meetings;
            let status = match mode {
                PauseMode::Pausing => labels.pausing_all,
                PauseMode::Paused => labels.paused_all,
                _ => labels.resuming_all,
            };
            let scope = match mode {
                PauseMode::Pausing => labels.pause_closing_scope,
                PauseMode::Paused => labels.pause_scope,
                _ => labels.pause_resume_scope,
            };
            assert!(screen.text().contains(status));
            assert!(screen.text().contains(scope));
            assert!(!screen.text().contains(labels.mic_scope));
            assert!(screen.has("meetings-pause-toggle"));
            assert!(screen.has("meetings-stop"));
        }
    }
}

#[test]
#[ignore = "requires GPU; set MURMUR_PREVIEW_DIR to existing scratch directory"]
fn render_meeting_paused_preview() {
    use murmur_runtime::meetings::{MicMode, PauseMode};
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};
    let out = std::path::PathBuf::from(
        std::env::var_os("MURMUR_PREVIEW_DIR").expect("preview directory"),
    );
    let (w, h) = (720, 480);
    let gpu = Gpu::headless();
    let target = Offscreen::new(&gpu.device, w, h);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    for (japanese, mode, name) in [
        (true, PauseMode::Paused, "Murmur-Paused-JA.png"),
        (false, PauseMode::Paused, "Murmur-Paused-EN.png"),
        (true, PauseMode::Resuming, "Murmur-Resuming-JA.png"),
        (false, PauseMode::Resuming, "Murmur-Resuming-EN.png"),
        (true, PauseMode::Live, "Murmur-Resumed-JA.png"),
        (false, PauseMode::Live, "Murmur-Resumed-EN.png"),
    ] {
        let mut screen = meetings_screen(
            "meeting-paused-render",
            true,
            japanese,
            (w as f32, h as f32),
        );
        screen.press("nav-meetings");
        fake_recording(&mut screen, "paused-render-fixture", 74_000);
        screen.update(|main| {
            let s = &mut main
                .snapshot
                .as_mut()
                .unwrap()
                .meetings
                .as_mut()
                .unwrap()
                .snapshot;
            s.pause_mode = mode;
            s.pause_ready = mode != PauseMode::Resuming;
            s.mic_mode = Some(MicMode::Recording);
            s.mic_control_ready = mode == PauseMode::Live;
            s.preview_blocked = true;
            s.levels = if mode == PauseMode::Live {
                [0.4, 0.65]
            } else {
                [0.0, 0.0]
            };
        });
        screen.settle();
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut screen.rt);
        write_png(&out.join(name), w, h, &target.read(&gpu.device)).unwrap();
    }
}

#[test]
fn fresh_haas_onboarding_lists_only_the_selected_route_and_preserves_english() {
    use murmur_core::catalog::VAD_MODEL;
    use murmur_core::settings::HAAS_V15_COREML_ID;
    for ui_language in [UiLanguage::Ja, UiLanguage::En] {
        let mut settings = Settings {
            ui_language,
            ..Settings::default()
        };
        settings.haas_v15.dictation_enabled = true;
        let mut screen = Screen::sized("fresh-haas-onboarding", settings, &[], (1000.0, 900.0));
        screen.update(|main| {
            main.onboarding.step = 2;
            let snapshot = main.snapshot.as_mut().unwrap();
            snapshot.haas_helper = true;
            snapshot.haas_installed = false;
            snapshot.haas_ready = false;
        });
        screen.settle();
        assert!(screen.text().contains("Haas-ja-v1.5 (Core ML)"));
        assert!(!screen.text().contains("Haas-ja-v1.0 (Q8_0)"));
        assert!(screen.has("onboard-download"));
        assert!(screen.has("onboard-use-legacy"));
        screen.press("onboard-next");
        assert_eq!(
            screen.rt.state.onboarding.step, 2,
            "missing model cannot advance automatically"
        );
        screen.update(|main| {
            main.onboarding
                .queued_downloads
                .insert(HAAS_V15_COREML_ID.to_owned());
        });
        screen.press("onboard-use-legacy");
        assert!(
            screen.services.settings().haas_v15.dictation_enabled,
            "queued download locks route selection"
        );
        let english = format!("segment-{}", screen.rt.state.t().common.english);
        screen.press(&english);
        assert_eq!(
            screen.services.settings().language,
            Language::Ja,
            "queued download locks language"
        );
        screen.update(|main| {
            main.onboarding.queued_downloads.remove(HAAS_V15_COREML_ID);
        });
        let english = format!("segment-{}", screen.rt.state.t().common.english);
        screen.press(&english);
        assert_eq!(screen.services.settings().language, Language::En);
        assert!(screen.services.settings().haas_v15.dictation_enabled);
        assert!(!screen.text().contains("Haas-ja-v1.5 (Core ML)"));
        assert!(screen.text().contains("Parakeet"));
        let japanese = format!("segment-{}", screen.rt.state.t().common.japanese);
        screen.press(&japanese);
        screen.update(|main| {
            let snapshot = main.snapshot.as_mut().unwrap();
            snapshot.haas_helper = true;
            snapshot.haas_installed = true;
            snapshot.haas_ready = false;
        });
        screen.press("onboard-next");
        assert_eq!(
            screen.rt.state.onboarding.step, 2,
            "missing VAD blocks Next"
        );
        screen.update(|main| {
            let snapshot = main.snapshot.as_mut().unwrap();
            snapshot.haas_ready = true;
            snapshot
                .models
                .iter_mut()
                .find(|info| info.entry.id == VAD_MODEL)
                .unwrap()
                .status
                .installed = true;
        });
        screen.press("onboard-next");
        assert_eq!(
            screen.rt.state.onboarding.step, 3,
            "verified model and VAD are sufficient"
        );
        screen.update(|main| main.onboarding.step = 2);
        screen.press("onboard-use-legacy");
        assert!(!screen.services.settings().haas_v15.dictation_enabled);
        assert!(!screen.text().contains("Haas-ja-v1.5 (Core ML)"));
        assert!(screen.text().contains("Haas-ja-v1.0"));
    }
}

#[test]
fn onboarding_with_missing_haas_helper_offers_explicit_legacy_choice() {
    let mut settings = Settings {
        ui_language: UiLanguage::Ja,
        ..Settings::default()
    };
    settings.haas_v15.dictation_enabled = true;
    let mut screen = Screen::sized("haas-onboarding-no-helper", settings, &[], (1000.0, 900.0));
    screen.update(|main| {
        main.onboarding.step = 2;
        let snapshot = main.snapshot.as_mut().unwrap();
        snapshot.haas_helper = false;
        snapshot.haas_installed = false;
    });
    assert!(screen.has("onboard-haas-scope"));
    assert!(screen.text().contains("検証済みエンジンが利用できません"));
    screen.press("onboard-use-legacy");
    assert!(!screen.services.settings().haas_v15.dictation_enabled);
    assert!(screen.text().contains("Haas-ja-v1.0"));
}

#[test]
fn recording_settings_model_label_follows_actual_dictation_route_and_readiness() {
    for language in [UiLanguage::Ja, UiLanguage::En] {
        let mut settings = Settings {
            onboarding_completed: true,
            ui_language: language,
            ..Settings::default()
        };
        settings.haas_v15.dictation_enabled = true;
        let mut screen = Screen::sized("recording-model-label", settings, &[], (980.0, 1200.0));
        screen.press("nav-settings");
        let tab = format!("tab-{}", screen.rt.state.t().settings.recording);
        screen.press(&tab);
        let expected = if language == UiLanguage::Ja {
            "準備が必要"
        } else {
            "Setup needed"
        };
        assert!(screen.text().contains("Haas-ja-v1.5 (Core ML)"));
        assert!(screen.text().contains(expected));
        screen.update(|main| main.snapshot.as_mut().unwrap().haas_ready = true);
        assert!(!screen.text().contains(expected));
        let english = format!("segment-{}", screen.rt.state.t().common.english);
        screen.press(&english);
        assert!(screen.text().contains("Parakeet"));
        assert!(!screen.text().contains("Haas-ja-v1.5 (Core ML)"));
        let japanese = format!("segment-{}", screen.rt.state.t().common.japanese);
        screen.press(&japanese);
        screen.press("settings-model");
        assert!(screen.has("haas-dictation-select"));
        screen.press("haas-dictation-select");
        assert!(!screen.services.settings().haas_v15.dictation_enabled);
        screen.press("nav-settings");
        screen.press(&tab);
        assert!(screen.text().contains("Haas-ja-v1.0"));
        assert!(!screen.text().contains("Haas-ja-v1.5 (Core ML)"));
    }
}

#[cfg(target_os = "macos")]
fn import_fixture() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/ja.wav")
        .canonicalize()
        .unwrap()
}

#[cfg(target_os = "macos")]
fn wait_import_admission(screen: &Screen, path: &std::path::Path) {
    use murmur_runtime::meetings::ImportError;
    let m = screen.services.meetings().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match m.inspect_import(m.import_epoch(), path.to_path_buf()) {
            Ok(selection) => {
                drop(selection);
                break;
            }
            Err(ImportError::Busy) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => panic!("synthetic admission failed {error:?}"),
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn imported_audio_chooser_consent_rejects_stale_navigation_and_missing_models() {
    let path = import_fixture();
    for ja in [true, false] {
        let mut screen = meetings_screen("import-consent", true, ja, (720.0, 480.0));
        wait_import_admission(&screen, &path);
        screen.press("nav-meetings");
        screen.press("meetings-audio-files");
        assert!(screen.has("screen-imports"));
        assert!(!screen.has("meetings-start"));
        screen.press("import-choose");
        // Deliver a metadata-only pin after cancel. It must not open a consent
        // card even though it had already pinned a real synthetic file.
        let mut delayed = None;
        screen.update(|main| delayed = main.prepare_delayed_synthetic_pin(path.clone()));
        let (ticket, epoch, result) = delayed.unwrap();
        assert!(screen.has("import-cancel-pin"));
        screen.press("import-cancel-pin");
        screen.update(|main| main.finish_delayed_synthetic_pin(ticket, epoch, result));
        screen.settle();
        assert!(!screen.has("import-consent"));
        screen.press("import-choose");
        screen.update(|main| main.complete_synthetic_import_picker(None));
        assert!(!screen.has("import-consent"));
        screen.press("import-choose");
        screen.update(|main| main.complete_synthetic_import_picker(Some(path.clone())));
        assert!(screen.has("import-consent"));
        assert!(screen.text().contains(if ja {
            "許可がある"
        } else {
            "permission to transcribe"
        }));
        assert!(!screen.services.meetings().unwrap().import_state().1.busy());
        screen.press("import-discard");
        assert!(!screen.has("import-consent"));
        screen.press("import-choose");
        let (ticket, epoch) = screen.rt.state.synthetic_import_picker_ticket().unwrap();
        screen.press("import-back");
        screen.press("meetings-audio-files");
        screen.update(|main| main.import_picker_result(ticket, epoch, Some(path.clone())));
        assert!(
            !screen.has("import-consent"),
            "a stale picker cannot reveal a file or consent"
        );
        screen.press("import-choose");
        screen.update(|main| main.complete_synthetic_import_picker(Some(path.clone())));
        assert!(screen.has("import-consent"));
        screen.press("import-confirm");
        assert!(screen.text().contains(if ja {
            "認識モデルとVAD"
        } else {
            "recognition model and VAD"
        }));
        assert!(
            screen
                .services
                .meetings()
                .unwrap()
                .import_view(None)
                .unwrap()
                .unwrap()
                .records
                .is_empty()
        );
        assert!(!screen.services.meetings().unwrap().live());
    }
}

#[cfg(target_os = "macos")]
fn install_public_import_fixture_models(screen: &Screen) {
    let models = std::path::PathBuf::from(
        std::env::var_os("MURMUR_TEST_MODELS").expect("existing public fixture models"),
    );
    use murmur_core::catalog;
    for id in [catalog::DEFAULT_JA_MODEL, catalog::VAD_MODEL] {
        let entry = catalog::find(id).unwrap();
        let source = models.join(entry.file);
        let dest = screen.services.paths().models.join(entry.file);
        // APFS clone into the isolated test data dir. Only public model weights,
        // never the user's settings, audio or history. Verify cloned bytes.
        let status = std::process::Command::new("/bin/cp")
            .arg("-c")
            .arg(&source)
            .arg(&dest)
            .status()
            .unwrap();
        assert!(status.success(), "fixture clone");
        let out = std::process::Command::new("/usr/bin/shasum")
            .args(["-a", "256"])
            .arg(&dest)
            .output()
            .unwrap();
        assert!(out.status.success());
        let digest = String::from_utf8(out.stdout).unwrap();
        assert_eq!(digest.split_whitespace().next(), Some(entry.sha256));
        let meta = std::fs::metadata(&dest).unwrap();
        assert_eq!(meta.len(), entry.bytes);
        let mtime_ms = meta
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        std::fs::write(
            screen
                .services
                .paths()
                .models
                .join(format!("{}.verified", entry.file)),
            serde_json::to_vec(
                &serde_json::json!({"size":entry.bytes,"sha256":entry.sha256,"mtime_ms":mtime_ms}),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(screen.services.models().spec(id).is_some());
    }
}

#[cfg(target_os = "macos")]
fn wait_import_done(screen: &mut Screen) -> murmur_runtime::meetings::ImportStatus {
    let m = screen.services.meetings().unwrap().clone();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let status = m.import_state().1;
        screen.update(Main::meetings_changed);
        screen.settle();
        if !status.busy() {
            return status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "synthetic import worker did not finish"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "real local ASR, existing public models and GPU; no native app or microphone"]
fn real_import_rune_wav_m4a_consent_error_cancellation_and_delete() {
    use murmur_runtime::meetings::{ImportError, ImportStatus};
    use std::io::Write;
    let source = import_fixture();
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};
    let mut preview = std::env::var_os("MURMUR_PREVIEW_DIR").map(|dir| {
        let dir = std::path::PathBuf::from(dir);
        let gpu = Gpu::headless();
        let target = Offscreen::new(&gpu.device, 720, 480);
        let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        (dir, gpu, target, renderer)
    });
    let mut capture = |screen: &mut Screen, label: &str, ja: bool| {
        if let Some((dir, gpu, target, renderer)) = &mut preview {
            screen.settle();
            renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, target, &mut screen.rt);
            let name = format!(
                "Murmur-Import-{}-{}.png",
                if ja { "JA" } else { "EN" },
                label
            );
            write_png(&dir.join(name), 720, 480, &target.read(&gpu.device)).unwrap();
        }
    };
    for ja in [true, false] {
        let mut screen = meetings_screen("import-real-rune", true, ja, (720.0, 480.0));
        install_public_import_fixture_models(&screen);
        wait_import_admission(&screen, &source);
        screen.press("nav-meetings");
        screen.press("meetings-audio-files");
        let m = screen.services.meetings().unwrap().clone();
        capture(&mut screen, "01-Library", ja);
        let m4a = screen.services.paths().data.join("synthetic.m4a");
        assert!(
            std::process::Command::new("/usr/bin/afconvert")
                .args(["-f", "m4af", "-d", "aac"])
                .arg(&source)
                .arg(&m4a)
                .status()
                .unwrap()
                .success()
        );
        let mut baseline = None;
        for (i, path) in [&source, &m4a].into_iter().enumerate() {
            let bytes = std::fs::read(path).unwrap();
            let before = std::fs::metadata(path).unwrap().modified().unwrap();
            wait_import_admission(&screen, path);
            screen.press("import-choose");
            screen.update(|main| main.complete_synthetic_import_picker(Some(path.clone())));
            assert!(screen.has("import-consent"));
            if i == 0 {
                screen.press("import-title-field");
                screen.rt.ime(Ime::Commit("合成インポート".into()));
                screen.settle();
            }
            if i == 0 {
                capture(&mut screen, "02-Consent", ja);
            }
            screen.press("import-confirm");
            let ImportStatus::Completed(id) = wait_import_done(&mut screen) else {
                panic!("fixture import not completed");
            };
            let detail = m.import_view(Some(&id)).unwrap().unwrap().detail.unwrap();
            let text = detail
                .turns
                .iter()
                .map(|t| t.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(text.contains("公園"));
            if i == 0 {
                assert_eq!(detail.summary.title.as_deref(), Some("合成インポート"));
                baseline = Some(text);
            } else {
                assert_eq!(detail.summary.title, None);
                assert_eq!(baseline.as_ref(), Some(&text));
            }
            assert!(screen.has("import-origin"));
            assert!(screen.text().contains(if ja {
                "話者の区別なし"
            } else {
                "speakers not identified"
            }));
            assert!(screen.has("import-turn-0"));
            assert!(screen.has("import-copy"));
            if i == 1 {
                capture(&mut screen, "03-Transcript", ja);
            }
            assert!(!screen.has("meeting-handoff"));
            assert!(m.snapshot().records.is_empty());
            assert_eq!(bytes, std::fs::read(path).unwrap());
            assert_eq!(before, std::fs::metadata(path).unwrap().modified().unwrap());
        }
        // Both privacy-sensitive entry points hide past import titles and words.
        // A pending native picker callback from the old import view cannot
        // repopulate it, and opening the library programmatically is refused.
        for from_suggestion in [false, true] {
            screen.press("import-choose");
            let (ticket, epoch) = screen.rt.state.synthetic_import_picker_ticket().unwrap();
            screen.update_tx(|main, tx| {
                if from_suggestion {
                    let mut settings = main.settings.clone();
                    settings.meeting_app_suggestions = true;
                    main.apply_published_settings(&settings);
                    main.open_meeting_suggestion(tx);
                } else {
                    main.open_private_meetings(tx);
                }
            });
            screen.settle();
            assert!(screen.has("meeting-show-recordings"));
            assert!(!screen.has("meetings-audio-files"));
            assert!(!screen.has("screen-imports"));
            assert!(!screen.text().contains("合成インポート"));
            assert!(!screen.text().contains("公園"));
            screen.update(|main| {
                main.open_imports();
                main.import_picker_result(ticket, epoch, Some(source.clone()));
                main.meetings_changed();
            });
            assert!(!screen.has("import-consent"));
            assert!(!screen.has("import-origin"));
            assert!(!screen.text().contains("公園"));
            screen.press("meeting-show-recordings");
            screen.press("meetings-audio-files");
            assert!(screen.has("import-row-0"));
        }
        // Quick history overlays replace the visible import surface even
        // without changing tabs. Old picker callbacks cannot reopen it.
        screen.press("import-choose");
        let (picker_ticket, picker_epoch) =
            screen.rt.state.synthetic_import_picker_ticket().unwrap();
        let mut settings = (*screen.services.settings()).clone();
        settings.quick_history_enabled = true;
        screen.services.replace_settings(settings.clone());
        screen.update_tx(|main, tx| {
            main.apply_published_settings(&settings);
            main.load_quick_history(tx);
        });
        screen.settle();
        assert!(screen.has("quick-history-picker"));
        screen.update(|main| {
            main.import_picker_result(picker_ticket, picker_epoch, Some(source.clone()))
        });
        assert!(!screen.has("import-consent"));
        screen.update(Main::close_quick_history);
        screen.settle();
        assert!(!screen.has("screen-imports"));
        screen.press("meetings-audio-files");
        // Format validation happens after separate confirmation, not in picker.
        let bad = screen.services.paths().data.join("bad.wav");
        std::fs::write(&bad, b"not an audio file").unwrap();
        wait_import_admission(&screen, &bad);
        screen.press("import-choose");
        screen.update(|main| main.complete_synthetic_import_picker(Some(bad.clone())));
        screen.press("import-confirm");
        assert_eq!(
            wait_import_done(&mut screen),
            ImportStatus::Failed(ImportError::InvalidFile)
        );
        capture(&mut screen, "04-Error", ja);
        // The exact synthetic source is pinned at picker completion; replace
        // its pathname before consent. The new inode must never be decoded.
        let swapped = screen.services.paths().data.join("replace-me.wav");
        std::fs::copy(&source, &swapped).unwrap();
        wait_import_admission(&screen, &swapped);
        screen.press("import-choose");
        let mut delayed = None;
        screen.update(|main| delayed = main.prepare_delayed_synthetic_pin(swapped.clone()));
        let old = swapped.with_extension("old");
        std::fs::rename(&swapped, &old).unwrap();
        std::fs::copy(&source, &swapped).unwrap();
        let (ticket, epoch, result) = delayed.unwrap();
        screen.update(|main| main.finish_delayed_synthetic_pin(ticket, epoch, result));
        screen.settle();
        assert!(screen.has("import-consent"));
        screen.press("import-confirm");
        assert_eq!(
            wait_import_done(&mut screen),
            ImportStatus::Failed(ImportError::Changed)
        );
        assert_eq!(m.import_view(None).unwrap().unwrap().records.len(), 2);
        let long_name = screen
            .services
            .paths()
            .data
            .join(format!("{}.wav", "とても長い会議資料".repeat(8)));
        std::fs::copy(&source, &long_name).unwrap();
        wait_import_admission(&screen, &long_name);
        screen.press("import-choose");
        screen.update(|main| main.complete_synthetic_import_picker(Some(long_name.clone())));
        assert!(screen.has("import-consent"));
        assert!(
            !screen.has("import-status"),
            "old error does not fill the consent view"
        );
        capture(&mut screen, "02b-LongConsent", ja);
        screen.press("import-discard");
        assert!(!screen.has("import-consent"));
        // 1h of synthetic sparse PCM silence makes cancellation visibly available,
        // while the actual worker never requests mic/system-audio permission.
        let long = screen.services.paths().data.join("silent.wav");
        let mut file = std::fs::File::create(&long).unwrap();
        let bytes = 115_200_000u32;
        let mut header = Vec::new();
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&(36 + bytes).to_le_bytes());
        header.extend_from_slice(b"WAVEfmt ");
        header.extend_from_slice(&16u32.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&16_000u32.to_le_bytes());
        header.extend_from_slice(&32_000u32.to_le_bytes());
        header.extend_from_slice(&2u16.to_le_bytes());
        header.extend_from_slice(&16u16.to_le_bytes());
        header.extend_from_slice(b"data");
        header.extend_from_slice(&bytes.to_le_bytes());
        file.write_all(&header).unwrap();
        file.set_len(44 + u64::from(bytes)).unwrap();
        drop(file);
        wait_import_admission(&screen, &long);
        screen.press("import-choose");
        screen.update(|main| main.complete_synthetic_import_picker(Some(long.clone())));
        screen.press("import-confirm");
        screen.update(Main::meetings_changed);
        assert!(
            screen.has("import-cancel-worker"),
            "cancel available while real decoder owns its job"
        );
        // Capture the active real worker state before requesting cancellation.
        capture(&mut screen, "05-Active", ja);
        screen.press("import-cancel-worker");
        assert_eq!(
            wait_import_done(&mut screen),
            ImportStatus::Failed(ImportError::Cancelled)
        );
        assert_eq!(m.import_view(None).unwrap().unwrap().records.len(), 2);
        assert!(!m.live());
        assert!(
            std::fs::read_dir(screen.services.paths().meetings.clone())
                .unwrap()
                .next()
                .is_none()
        );
        screen.press("import-row-0");
        screen.press("import-delete");
        assert!(screen.has("confirm-import-delete"));
        capture(&mut screen, "06-Delete", ja);
        let stale_action = screen.rt.state.confirm().unwrap().action.clone();
        screen.press("sheet-cancel");
        assert_eq!(m.import_view(None).unwrap().unwrap().records.len(), 2);
        // Old confirm after cancel (same selection) must not delete.
        screen.update(|main| confirm_action(main, stale_action.clone()));
        assert_eq!(m.import_view(None).unwrap().unwrap().records.len(), 2);
        screen.press("import-delete");
        // Even a second confirmation on the same record has a new nonce.
        screen.update(|main| confirm_action(main, stale_action.clone()));
        screen.settle();
        assert!(screen.has("confirm-import-delete"));
        assert_eq!(m.import_view(None).unwrap().unwrap().records.len(), 2);
        screen.press("sheet-cancel");
        // Deliver a prior confirm event after selecting another imported ID.
        screen.press("import-row-1");
        screen.update(|main| confirm_action(main, stale_action));
        assert_eq!(m.import_view(None).unwrap().unwrap().records.len(), 2);
        screen.press("import-delete");
        screen.press("sheet-confirm");
        assert_eq!(m.import_view(None).unwrap().unwrap().records.len(), 1);
        screen.press("import-back");
        assert!(screen.has("screen-meetings"));
        assert!(!screen.has("import-transcript"));
        screen
            .services
            .inference()
            .shutdown(std::time::Duration::from_secs(30));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn import_library_pages_allow_older_record_read_and_delete() {
    use std::fmt::Write as _;
    let mut screen = meetings_screen("import-paging-rune", true, false, (720.0, 480.0));
    wait_import_admission(&screen, &import_fixture());
    // Only the test app's scratch database, no user data or model reads.
    let now = chrono::Utc::now().timestamp_millis();
    let mut sql = String::from("PRAGMA foreign_keys=ON; BEGIN; ");
    for i in 0..51 {
        let id = format!("00000000-0000-4000-8000-{i:012}");
        writeln!(&mut sql, "INSERT INTO imported_meetings VALUES('{id}',{},16000,'Fixture import {i}','en'); INSERT INTO imported_turns VALUES('{id}',0,0,16000,'Fixture transcript {i}');",now-i*1_000).unwrap();
    }
    let expired = "00000000-0000-4000-8000-000000000099";
    writeln!(&mut sql,"INSERT INTO imported_meetings VALUES('{expired}',{},16000,'Expired private fixture','en'); INSERT INTO imported_turns VALUES('{expired}',0,0,16000,'Expired fixture'); COMMIT;",
        now-murmur_core::meetings::TRANSCRIPT_RETENTION_MS as i64-1).unwrap();
    let status = std::process::Command::new("/usr/bin/sqlite3")
        .arg(&screen.services.paths().db)
        .arg(sql)
        .status()
        .unwrap();
    assert!(status.success());
    screen.press("nav-meetings");
    screen.press("meetings-audio-files");
    assert!(screen.has("import-next"));
    assert!(!screen.text().contains("Expired private fixture"));
    screen.press("import-next");
    assert!(screen.has("import-prev"));
    assert!(screen.text().contains("Fixture import 50"));
    // Natural retention can expire the only older row while a page is on
    // screen. Simulate that clock boundary without a timing-dependent sleep.
    screen.update(Main::simulate_visible_import_page_expiry);
    screen.settle();
    assert!(!screen.has("import-row-0"));
    assert!(
        screen.has("import-prev"),
        "expired second page cannot strand navigation"
    );
    screen.press("import-prev");
    screen.press("import-next");
    screen.press("import-row-0");
    assert!(screen.text().contains("Fixture transcript 50"));
    screen.press("import-prev");
    assert!(!screen.text().contains("Fixture transcript 50"));
    screen.press("import-next");
    screen.press("import-row-0");
    screen.press("import-delete");
    screen.press("sheet-confirm");
    assert!(!screen.text().contains("Fixture import 50"));
    assert!(
        !screen.has("import-next"),
        "empty last page returns to the first"
    );
    assert_eq!(
        screen
            .services
            .meetings()
            .unwrap()
            .import_view(None)
            .unwrap()
            .unwrap()
            .records
            .len(),
        50
    );
}

#[test]
fn quick_history_replaces_a_meeting_or_a_closed_prompt_on_the_first_frame() {
    for from_meeting in [true, false] {
        let mut screen = meetings_screen("private-editor-switch", true, false, SIZE);
        let settings = Settings {
            quick_history_enabled: true,
            ..(*screen.services.settings()).clone()
        };
        screen.services.replace_settings(settings.clone());
        screen.update(|main| main.apply_published_settings(&settings));
        if from_meeting {
            seed_meeting(&screen, 2);
            screen.press("nav-meetings");
            screen.press("meetings-row-0");
            assert!(screen.text().contains("the local side"));
        } else {
            screen.update_tx(|main, tx| {
                assert!(main.load_development_prompt(
                    "private original fixture".into(),
                    Language::En,
                    tx,
                    false
                ));
            });
            screen.press("development-prompt-field-0");
            screen.rt.ime(Ime::Commit("private edited fixture".into()));
            screen.settle();
            assert!(screen.text().contains("private original fixture"));
            assert_eq!(
                screen.rt.state.development_prompt_field(0).text,
                "private edited fixture"
            );
        }
        if !from_meeting {
            screen.update(Main::close_development_prompt);
            let dismissed = screen.text();
            assert!(!dismissed.contains("private original fixture"));
            assert!(!dismissed.contains("private edited fixture"));
        }
        screen.update_tx(Main::load_quick_history);
        assert!(screen.has("quick-history-picker"));
        let first = screen.text();
        assert!(
            !first.contains("the local side"),
            "meeting transcript must not exit into picker"
        );
        assert!(
            !first.contains("private original fixture"),
            "original must not exit into picker"
        );
        assert!(
            !first.contains("private edited fixture"),
            "edit must not exit into picker"
        );
    }
}

#[test]
fn settings_find_does_not_steal_a_development_draft_or_discard_a_retention_preview() {
    let mut screen = meetings_screen("settings-behind-draft", true, false, (1100., 2000.));
    let id = seed_meeting(&screen, 2 * 24 * 60);
    screen.press("nav-settings");
    screen.press(&format!("tab-{}", i18n::EN.settings.recording));
    screen.press("segment-1 day");
    assert!(screen.has("meeting-retention-preview"));
    screen.update_tx(|main, tx| {
        assert!(main.load_development_prompt("fixture".into(), Language::En, tx, false));
    });
    screen.press("development-prompt-field-0");
    screen.rt.key(KeyEvent {
        key: Key::Command('k'),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    screen.settle();
    screen.rt.ime(Ime::Commit("focused".into()));
    screen.rt.frame(0.);
    assert_eq!(screen.rt.state.development_prompt_field(0).text, "focused");
    screen.key(Key::Escape);
    screen.settle();
    assert!(!screen.has("development-prompt-picker"));
    assert!(!screen.has("settings-search-input"));
    assert!(screen.has("meeting-retention-confirm"));
    assert!(screen.services.store().meeting(&id).unwrap().is_some());
}

#[test]
fn development_prompt_ui_preserves_original_and_requires_explicit_copy() {
    use murmur_core::{Language, settings::UiLanguage};
    for (ui_language, language, original, purpose, expected) in [
        (
            UiLanguage::Ja,
            Language::Ja,
            "foo::bar を確認する。\n--dry-run",
            "正確性",
            "## 目的\n正確性\n\n## 発話原文（変更なし）\nfoo::bar を確認する。\n--dry-run",
        ),
        (
            UiLanguage::En,
            Language::En,
            "Check foo::bar.\n--dry-run",
            "Correctness",
            "## Purpose\nCorrectness\n\n## Original dictation (unchanged)\nCheck foo::bar.\n--dry-run",
        ),
    ] {
        let mut screen = Screen::sized(
            "development-prompt",
            Settings {
                onboarding_completed: true,
                ui_language,
                ..Settings::default()
            },
            &[],
            (720.0, 560.0),
        );
        screen.update_tx(|main, tx| {
            assert!(!main.load_development_prompt(original.to_owned(), language, tx, true))
        });
        assert!(!screen.has("development-prompt-picker"));
        screen.update_tx(|main, tx| {
            assert!(main.load_development_prompt(original.to_owned(), language, tx, false))
        });
        assert!(screen.has("development-prompt-picker"));
        assert!(screen.has("development-prompt-copy"));
        assert!(!screen.has("nav-history"));
        assert!(screen.text().contains("foo::bar"));
        screen.press("development-prompt-field-0");
        if language == Language::Ja {
            screen.rt.ime(Ime::Commit(purpose.to_owned()));
            screen.rt.frame(0.0);
        } else {
            for ch in purpose.chars() {
                screen.key(Key::Text(ch.to_string()));
            }
        }
        assert_eq!(screen.rt.state.development_prompt_field(0).text, purpose);
        screen.update_tx(|main, tx| {
            assert!(!main.load_development_prompt("another recording".into(), language, tx, false))
        });
        screen.update(|main| {
            main.copy_development_prompt_with(|| true, |_| panic!("secure input must block copy"))
        });
        assert!(screen.has("development-prompt-picker"));
        screen.update(|main| {
            main.copy_development_prompt_with(
                || false,
                |body| {
                    assert_eq!(body, expected);
                    Ok(())
                },
            )
        });
        assert!(!screen.has("development-prompt-picker"));
        screen.update_tx(|main, tx| {
            assert!(main.load_development_prompt(original.to_owned(), language, tx, false))
        });
        screen.press("development-prompt-close");
        screen.settle();
        assert!(!screen.has("development-prompt-picker"));
        screen.update_tx(|main, tx| {
            assert!(main.load_development_prompt(original.to_owned(), language, tx, false))
        });
        screen.update_tx(|main, tx| main.quick_history_focus(false, tx));
        assert!(!screen.has("development-prompt-picker"));
        screen.update(|main| {
            main.copy_development_prompt_with(|| false, |_| panic!("closed preview must not copy"))
        });
    }
}

#[test]
fn outline_and_pending_result_follow_current_retention_and_private_editor_fence() {
    use murmur_core::{
        meeting_chapters::Chapter,
        meetings::{CompletedRetention, TurnId},
    };
    let mut screen = meetings_screen("chapter-retention-render", true, false, SIZE);
    let meetings = screen.services.meetings().unwrap().clone();
    let extend = meetings
        .preview_completed_retention(CompletedRetention::Thirty)
        .unwrap();
    assert!(meetings.apply_completed_retention(&extend).unwrap());
    let id = seed_meeting(&screen, 9 * 24 * 60);
    screen.press("nav-meetings");
    screen.press("meetings-row-0");
    let epoch = meetings.content_epoch();
    let rows = vec![Chapter {
        turn: TurnId(0),
        title: 0.."the local side".len(),
        start_ms: 0,
        end_ms: 60_000,
    }];
    screen.update(|m| {
        m.library
            .fixture_outline(id.clone(), 0, epoch, rows.clone())
    });
    assert!(screen.has("chapters-at-0"));
    let mut callback = None;
    screen.update(|m| callback = Some(m.library.fixture_pending_outline(id.clone(), 0, epoch)));
    screen.update_tx(|m, tx| {
        assert!(m.load_development_prompt("fixture".into(), Language::En, tx, false));
    });
    let late = callback.take().unwrap();
    screen.update(|m| late(m, rows.clone()));
    assert!(!screen.has("chapters-at-0"));
    screen.update(Main::close_development_prompt);
    assert!(!screen.has("chapters-at-0"));
    screen.update(|m| m.library.fixture_outline(id.clone(), 0, epoch, rows));
    assert!(screen.has("chapters-at-0"));
    let shorten = meetings
        .preview_completed_retention(CompletedRetention::One)
        .unwrap();
    assert!(meetings.apply_completed_retention(&shorten).unwrap());
    screen.update(Main::meetings_changed);
    assert!(!screen.has("chapters-at-0"));
    assert!(!screen.text().contains("the local side"));
}

#[test]
fn topic_outline_jumps_to_a_filtered_source_turn_and_disappears_on_private_reopen() {
    use murmur_core::meeting_chapters::Chapter;
    use murmur_core::meetings::{TurnId, frame_at};
    let mut screen = meetings_screen("chapters-jump", true, true, (980., 740.));
    let id = seed_meeting(&screen, 5);
    let store = screen.services.store();
    let row = store.meeting(&id).unwrap().unwrap();
    let seed = store.meeting_turns(&id).unwrap().remove(0);
    let turns: Vec<_> = (0..24)
        .map(|i| murmur_runtime::adapters::store::TurnRow {
            ordinal: TurnId(i),
            start_frame: frame_at(u64::from(i) * 2000),
            end_frame: frame_at(u64::from(i) * 2000 + 900),
            text: match i {
                0 => "設計の議題。".into(),
                20 => "予算を確認。".into(),
                _ => format!("発言 {i}"),
            },
            ..seed.clone()
        })
        .collect();
    store.delete_meeting(&id).unwrap();
    store.insert_meeting(&row, &turns).unwrap();
    screen.press("nav-meetings");
    screen.press("meetings-search");
    screen.rt.ime(Ime::Commit("設計".into()));
    screen.key(Key::Enter);
    screen.settle();
    screen.press("meetings-row-0");
    assert!(screen.has("chapters-models"));
    assert!(!screen.has("chapters-at-20"));
    screen.update(move |m| {
        let epoch = m.meetings().unwrap().content_epoch();
        m.library.fixture_outline(
            id.clone(),
            0,
            epoch,
            vec![
                Chapter {
                    turn: TurnId(0),
                    title: 0..turns[0].text.len(),
                    start_ms: 0,
                    end_ms: 40_000,
                },
                Chapter {
                    turn: TurnId(20),
                    title: 0..turns[20].text.len(),
                    start_ms: 40_000,
                    end_ms: 60_000,
                },
            ],
        );
    });
    screen.settle();
    assert!(!screen.has("meetings-turn-20"));
    screen.press("chapters-at-20");
    let visible = screen
        .rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("meetings-turn-20"))
        .unwrap()
        .visible;
    assert!(visible[3] > 0., "{visible:?}");
    let mut settings = screen.services.settings().as_ref().clone();
    settings.quick_history_enabled = true;
    screen.services.replace_settings(settings.clone());
    screen.update(|m| m.apply_published_settings(&settings));
    screen.update_tx(Main::load_quick_history);
    assert!(screen.has("quick-history-picker"));
    assert!(!screen.has("chapters-at-20"));
    assert!(!screen.text().contains("予算を確認"));
    screen.update(Main::close_quick_history);
    assert!(!screen.has("chapters-at-20"));
    screen.update_tx(Main::open_private_meetings);
    assert!(!screen.has("chapters-at-20"));
    assert!(!screen.text().contains("予算を確認"));
    screen.press("meeting-show-recordings");
    assert!(!screen.has("chapters-at-20"));
}

#[test]
fn quick_history_interrupts_a_pending_outline_and_never_restores_its_private_result() {
    use murmur_core::{meeting_chapters::Chapter, meetings::TurnId};
    let mut screen = meetings_screen("chapters-quick-interrupt", true, false, (980., 900.));
    let mut settings = screen.services.settings().as_ref().clone();
    settings.quick_history_enabled = true;
    screen.services.replace_settings(settings.clone());
    screen.update(|m| m.apply_published_settings(&settings));
    let id = seed_meeting(&screen, 1);
    screen.press("nav-meetings");
    screen.press("meetings-row-0");
    let epoch = screen.rt.state.meetings().unwrap().content_epoch();
    let mut delayed = None;
    screen.update(|m| delayed = Some(m.library.fixture_pending_outline(id, 0, epoch)));
    let late = delayed.unwrap();
    assert!(screen.has("chapters-cancel"));
    screen.update_tx(Main::load_quick_history);
    assert!(screen.has("quick-history-picker"));
    assert!(!screen.has("chapters-cancel"));
    screen.update(Main::close_quick_history);
    screen.update(|m| {
        late(
            m,
            vec![Chapter {
                turn: TurnId(0),
                start_ms: 0,
                end_ms: 1000,
                title: 0..1,
            }],
        )
    });
    assert!(!screen.has("chapters-at-0"));
    assert!(!screen.has("chapters-cancel"));
    assert!(screen.has("chapters-models"));
}

/// Optional local-model acceptance on synthetic text only, with the existing sidecar
/// and a read-only test fixture. A model change that stops obeying the protocol is a failure.
#[test]
#[ignore = "requires MURMUR_TEST_VERIFIED_MODELS and the bundled murmur-llm"]
fn topic_chapters_with_models_generate_from_the_completed_meeting_screen() {
    let mut screen = meetings_screen("chapters-real-model", true, true, (980., 1000.));
    let source = std::path::PathBuf::from(std::env::var_os("MURMUR_TEST_VERIFIED_MODELS").unwrap());
    let model = murmur_core::catalog::refine_model(RefineKind::Clean);
    for file in [model.file.to_owned(), format!("{}.verified", model.file)] {
        std::os::unix::fs::symlink(
            source.join(&file),
            screen.services.paths().models.join(&file),
        )
        .unwrap();
    }
    let id = seed_meeting(&screen, 3);
    let store = screen.services.store();
    let row = store.meeting(&id).unwrap().unwrap();
    let mut turns = store.meeting_turns(&id).unwrap();
    turns[0].text = "交通費の予算について確認します。".into();
    turns[1].text = "次に製品の発売日を考えましょう。".into();
    store.delete_meeting(&id).unwrap();
    store.insert_meeting(&row, &turns).unwrap();
    screen.services.meetings().unwrap().reload();
    screen.press("nav-meetings");
    screen.press("meetings-row-0");
    screen.press("chapters-create");
    assert!(screen.has("chapters-at-0"));
    assert!(
        screen.has("chapters-at-1"),
        "expected the explicit change from budget to release date"
    );
    screen.press("chapters-at-1");
    assert!(screen.rt.state.library.full);
    screen.press("chapters-close");
    assert!(!screen.has("chapters-at-0"));
    assert_eq!(screen.services.store().meeting_turns(&id).unwrap(), turns);
    assert!(screen.has("notes-create")); // never creates or replaces the saved notes
}
