//! Settings: the five tabs that edit `murmur_core::settings::Settings` directly.
//!
//! A port of `src/views/Settings.tsx`. Every control writes one field and calls [`Main::save`],
//! which runs `settings_apply::update` on the runtime's blocking pool: validation, hotkey
//! registration, autostart and the file write all happen off the UI thread, and a refusal comes
//! back as a toast with the old value restored. The switch moves with the click, as it did in
//! React, so the control never lags the pointer.
//!
//! The five tabs are the React screen's: General, Recording (with the Experimental group under
//! it), Output, Privacy and About. Permissions are read through
//! `murmur_runtime::platform::macos` (G8), the same call the action needs.
//!
//! The microphone list is read once, lazily, the first time the Recording tab is built: cpal's
//! enumeration opens CoreAudio, which is not something to repeat on every settings change.

use std::sync::{Arc, OnceLock};

use murmur_core::Language;
use murmur_core::catalog::CATALOG;
use murmur_core::settings::{
    ANNOTATIONS_RETENTION_DAYS_RANGE, HistoryRetention, RecordMode, Settings, UiLanguage,
    valid_meetings_export_folder,
};
use murmur_runtime::adapters::audio::{self, InputDevice};
use murmur_runtime::platform::macos::{Permission, PrivacyPane};
use rune::{El, FileDialogOptions, Tx, col, row, text};

use crate::format::{format_attribution, format_bytes};
use crate::main_window::{ConfirmAction, Main, Tab};
use crate::theme::{Tokens, space, text as type_};
use crate::ui::{self, Confirm, Recorded};
use crate::updater;

mod completed_retention;
mod modes;
mod profiles;
pub(crate) mod search;

/// The value the microphone dropdown uses for "follow the system".
const SYSTEM_DEFAULT: &str = "__system_default__";

/// The idle minutes the "unload the model" dropdown offers.
const UNLOAD_MINUTES: [u32; 4] = [5, 15, 30, 60];

/// The settings screen's tabs, in order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsTab {
    #[default]
    General,
    Recording,
    Output,
    Privacy,
    About,
}

impl SettingsTab {
    /// All five, in tab order.
    pub const ALL: [SettingsTab; 5] = [
        SettingsTab::General,
        SettingsTab::Recording,
        SettingsTab::Output,
        SettingsTab::Privacy,
        SettingsTab::About,
    ];

    /// Its position in the tab bar.
    pub fn index(self) -> usize {
        match self {
            SettingsTab::General => 0,
            SettingsTab::Recording => 1,
            SettingsTab::Output => 2,
            SettingsTab::Privacy => 3,
            SettingsTab::About => 4,
        }
    }

    /// The tab at that position.
    pub fn from_index(index: usize) -> SettingsTab {
        *SettingsTab::ALL.get(index).unwrap_or(&SettingsTab::General)
    }
}

/// Which key recorder is waiting for a combination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorder {
    /// The main dictation hotkey.
    Main,
    /// The hotkey that records in the other language.
    Alternate,
    /// The annotation hotkey.
    Annotations,
    /// The translation hotkey.
    Translate,
}

/// The settings screen's own state: which tab, which dropdown, which recorder, the microphone list.
pub struct State {
    /// The tab being shown.
    tab: SettingsTab,
    /// The key of the dropdown that is open, if one is.
    pub open: Option<&'static str>,
    /// The key recorder that is listening, if one is.
    pub listening: Option<Recorder>,
    /// The days the retention field shows before the setting is switched to "days".
    pub retention_days: u32,
    profile_bundle: rune::TextEdit,
    profile_pick_generation: u64,
    pub(crate) search: search::Search,
    profile_style: murmur_core::settings::DictationStyle,
    /// The input devices, read on the first look at the Recording tab.
    devices: OnceLock<Vec<InputDevice>>,
    modes: modes::Editor,
    completed_retention: completed_retention::Editor,
}

impl Default for State {
    fn default() -> Self {
        State {
            tab: SettingsTab::General,
            open: None,
            listening: None,
            retention_days: 30,
            profile_bundle: rune::TextEdit::default(),
            profile_pick_generation: 0,
            search: search::Search::default(),
            profile_style: Default::default(),
            devices: OnceLock::new(),
            modes: Default::default(),
            completed_retention: Default::default(),
        }
    }
}

impl State {
    pub(crate) fn clear_retention_preview(&mut self) {
        self.completed_retention.clear()
    }
    /// A delayed native choice must never replace a newer draft, or one abandoned on navigation.
    pub(crate) fn invalidate_profile_pick(&mut self) {
        self.profile_pick_generation = self.profile_pick_generation.wrapping_add(1);
    }

    pub(crate) fn tab(&self) -> SettingsTab {
        self.tab
    }

    pub(crate) fn select_tab(&mut self, tab: SettingsTab) {
        if self.tab != tab {
            self.invalidate_profile_pick();
            self.clear_retention_preview();
            self.tab = tab;
        }
    }

    /// The input devices, enumerated once.
    pub fn devices(&self) -> &[InputDevice] {
        self.devices.get_or_init(audio::input_devices)
    }
}

/// The Settings screen.
pub fn view(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let state = &main.settings_ui;
    let labels = [
        s.settings.general,
        s.settings.recording,
        s.settings.output,
        s.settings.privacy_tab,
        s.settings.about,
    ];
    if state.search.open {
        return search::view(main, t);
    }
    let body = match state.tab {
        SettingsTab::General => general(main, t),
        SettingsTab::Recording => recording(main, t),
        SettingsTab::Output => output(main, t),
        SettingsTab::Privacy => privacy(main, t),
        SettingsTab::About => about(main, t),
    };
    col()
        .key("screen-settings")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S3)
        .child(ui::view_header(
            t,
            s.settings.title.to_owned(),
            Some(search::trigger(main, t)),
        ))
        .child(ui::tabs(
            t,
            "settings-tabs",
            s.settings.title,
            &labels,
            state.tab().index(),
            |main: &mut Main, index: usize| {
                main.settings_ui.select_tab(SettingsTab::from_index(index))
            },
        ))
        .child(body)
}

/// A row with no press of its own: a dropdown, a segmented control, a recorder.
fn row_plain(
    t: Tokens,
    icon: Option<ui::Icon>,
    key: &'static str,
    label: &str,
    detail: Option<&str>,
    control: El,
) -> El {
    ui::setting_row_with_icon(
        t,
        icon,
        key,
        label.to_owned(),
        detail.map(str::to_owned),
        None,
        None,
        control,
        no_press::<Main>(),
    )
}

/// A switch row: the whole row is the switch, as the React rows were.
#[allow(clippy::too_many_arguments)]
fn switch_row(
    t: Tokens,
    icon: Option<ui::Icon>,
    key: &'static str,
    label: &str,
    detail: Option<&str>,
    on: bool,
    set: impl Fn(&mut Settings, bool) + Send + Sync + 'static,
) -> El {
    // The row's press runs more than once, so the change is held behind a shared handle: a plain
    // capture would move the closure out on the first press.
    let change = Arc::new(set);
    ui::setting_row_with_icon(
        t,
        icon,
        key,
        label.to_owned(),
        detail.map(str::to_owned),
        None,
        Some(on),
        ui::toggle(t, on),
        Some(move |main: &mut Main| {
            let change = Arc::clone(&change);
            let next = !on;
            main.save(move |settings| change(settings, next));
        }),
    )
}

/// `None` for the `press` argument of a row that is not pressable.
fn no_press<S: 'static>() -> Option<fn(&mut S)> {
    None
}

/// A recorder row: the hotkey, and the keys it is currently bound to.
#[allow(clippy::too_many_arguments)]
fn recorder_row(
    t: Tokens,
    icon: Option<ui::Icon>,
    main: &Main,
    key: &'static str,
    label: &str,
    detail: &str,
    value: Option<&str>,
    slot: Recorder,
    clearable: bool,
    on_record: impl Fn(&mut Main, Option<String>) + 'static,
) -> El {
    let s = main.t();
    let listening = main.settings_ui.listening == Some(slot);
    let state = if listening {
        Recorded::Listening
    } else if value.is_some_and(|value| !value.is_empty()) {
        Recorded::Combo
    } else {
        Recorded::Empty
    };
    let control = ui::key_recorder(
        t,
        key,
        label,
        value,
        state,
        s.hotkey.press_keys,
        clearable,
        s.hotkey.esc_to_cancel,
        move |main: &mut Main, tx: &mut Tx| {
            main.settings_ui.listening = Some(slot);
            // The recorder takes the keys only once it has focus.
            tx.focus(key, false);
        },
        move |main: &mut Main, recorded: Option<String>| {
            main.settings_ui.listening = None;
            on_record(main, recorded);
        },
    );
    row_plain(t, icon, key, label, Some(detail), control)
}

/// The General tab: the app's language, the login item, updates, sounds and the stats inputs.
fn general(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let settings = main.settings();
    let ui_labels = [s.common.system, s.common.english, s.common.japanese];
    let ui_index = match settings.ui_language {
        UiLanguage::System => 0,
        UiLanguage::En => 1,
        UiLanguage::Ja => 2,
    };
    let language = row_plain(
        t,
        Some(ui::Icon::Globe),
        "settings-ui-language",
        s.settings.ui_language,
        Some(s.settings.ui_language_hint),
        ui::segmented(
            t,
            "settings-ui-language-control",
            s.settings.ui_language,
            &ui_labels,
            ui_index,
            false,
            |main: &mut Main, index: usize| {
                let language = match index {
                    1 => UiLanguage::En,
                    2 => UiLanguage::Ja,
                    _ => UiLanguage::System,
                };
                main.save(move |settings| settings.ui_language = language);
            },
        ),
    );
    let mut rows = vec![switch_row(
        t,
        Some(ui::Icon::Power),
        "settings-launch-at-login",
        s.settings.launch_at_login,
        None,
        settings.launch_at_login,
        |settings, on| settings.launch_at_login = on,
    )];
    rows.push(switch_row(
        t,
        Some(ui::Icon::RefreshCw),
        "settings-auto-check-updates",
        s.settings.auto_check_updates,
        Some(s.settings.auto_check_updates_hint),
        settings.auto_check_updates,
        |settings, on| settings.auto_check_updates = on,
    ));
    rows.push(switch_row(
        t,
        Some(ui::Icon::Volume2),
        "settings-sounds",
        s.settings.sounds,
        None,
        settings.sounds,
        |settings, on| settings.sounds = on,
    ));
    let mut stats = vec![ui::note_row(
        t,
        "settings-typing-hint",
        s.settings.typing_hint.to_owned(),
    )];
    stats.push(row_plain(
        t,
        Some(ui::Icon::Gauge),
        "settings-typing-wpm",
        s.settings.typing_wpm,
        None,
        ui::number_field(
            t,
            "settings-typing-wpm-field".to_owned(),
            s.settings.typing_wpm,
            settings.typing_wpm_en,
            10,
            200,
            s.home.wpm,
            |main: &mut Main, value: u32| {
                main.save(move |settings| settings.typing_wpm_en = value);
            },
        ),
    ));
    stats.push(row_plain(
        t,
        Some(ui::Icon::Gauge),
        "settings-typing-cpm",
        s.settings.typing_cpm,
        None,
        ui::number_field(
            t,
            "settings-typing-cpm-field".to_owned(),
            s.settings.typing_cpm,
            settings.typing_cpm_ja,
            20,
            400,
            s.home.cpm,
            |main: &mut Main, value: u32| {
                main.save(move |settings| settings.typing_cpm_ja = value);
            },
        ),
    ));
    stats.push(ui::link_row_with_icon(
        t,
        Some(ui::Icon::Trash2),
        "settings-reset-stats",
        s.settings.reset_stats,
        None,
        s.settings.reset_confirm,
        |main: &mut Main| {
            let overlay = Confirm {
                key: "confirm-reset-stats",
                title: main.t().settings.reset_title.to_owned(),
                body: main.t().settings.reset_body.to_owned(),
                confirm_label: main.t().settings.reset_confirm.to_owned(),
                cancel_label: main.t().common.cancel.to_owned(),
                destructive: true,
            };
            main.ask(overlay, ConfirmAction::ResetStats);
        },
    ));
    col()
        .key("settings-tab-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S4)
        .scroll(rune::ScrollSpec::default())
        .child(ui::group(
            t,
            Some(s.desktop().general_interface),
            vec![language],
        ))
        .child(ui::group(t, Some(s.desktop().general_behavior), rows))
        .child(ui::group(t, Some(s.settings.stats), stats))
}

/// The Recording tab: the hotkeys, the mode, the input, the language and the Experimental group.
fn recording(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let settings = main.settings();
    let hotkey = settings.hotkey.clone();
    let alternate = settings.alternate_language_hotkey.clone();
    let mut rows = vec![
        recorder_row(
            t,
            Some(ui::Icon::Keyboard),
            main,
            "settings-hotkey",
            s.settings.hotkey,
            s.settings.hotkey_hint,
            Some(&hotkey),
            Recorder::Main,
            false,
            |main: &mut Main, recorded: Option<String>| {
                if let Some(accelerator) = recorded {
                    main.save(move |settings| settings.hotkey = accelerator);
                }
            },
        ),
        recorder_row(
            t,
            Some(ui::Icon::Keyboard),
            main,
            "settings-alternate-hotkey",
            s.settings.alternate_hotkey,
            s.settings.alternate_hotkey_hint,
            alternate.as_deref(),
            Recorder::Alternate,
            true,
            |main: &mut Main, recorded: Option<String>| {
                main.save(move |settings| settings.alternate_language_hotkey = recorded);
            },
        ),
    ];
    let mode_labels = [s.settings.toggle, s.settings.push_to_talk];
    let mode_index = match settings.record_mode {
        RecordMode::Toggle => 0,
        RecordMode::PushToTalk => 1,
    };
    rows.push(row_plain(
        t,
        Some(ui::Icon::Mic),
        "settings-record-mode",
        s.settings.record_mode,
        None,
        ui::segmented(
            t,
            "settings-record-mode-control",
            s.settings.record_mode,
            &mode_labels,
            mode_index,
            false,
            |main: &mut Main, index: usize| {
                let mode = if index == 1 {
                    RecordMode::PushToTalk
                } else {
                    RecordMode::Toggle
                };
                main.save(move |settings| settings.record_mode = mode);
            },
        ),
    ));
    let mut microphone = vec![(
        SYSTEM_DEFAULT.to_owned(),
        s.settings.system_default.to_owned(),
    )];
    for device in main.settings_ui.devices() {
        microphone.push((device.name.clone(), device.name.clone()));
    }
    let values: Vec<String> = microphone.iter().map(|(value, _)| value.clone()).collect();
    let selected = match &settings.microphone {
        Some(name) => microphone
            .iter()
            .position(|(value, _)| value == name)
            .unwrap_or(0),
        None => 0,
    };
    rows.push(row_plain(
        t,
        Some(ui::Icon::Mic),
        "settings-microphone",
        s.settings.microphone,
        None,
        ui::select(
            t,
            "settings-microphone-dropdown".to_owned(),
            s.settings.microphone,
            &microphone,
            selected,
            main.settings_ui.open == Some("settings-microphone"),
            false,
            |main: &mut Main| {
                main.settings_ui.open = if main.settings_ui.open == Some("settings-microphone") {
                    None
                } else {
                    Some("settings-microphone")
                };
            },
            move |main: &mut Main, index: usize| {
                main.settings_ui.open = None;
                let chosen = match values.get(index) {
                    Some(value) if value != SYSTEM_DEFAULT => Some(value.clone()),
                    _ => None,
                };
                main.save(move |settings| settings.microphone = chosen);
            },
        ),
    ));
    let language_labels = [s.common.japanese, s.common.english];
    let language_index = match settings.language {
        Language::Ja => 0,
        Language::En => 1,
    };
    rows.push(row_plain(
        t,
        Some(ui::Icon::Globe),
        "settings-language",
        s.settings.language,
        Some(s.settings.language_hint),
        ui::segmented(
            t,
            "settings-language-control",
            s.settings.language,
            &language_labels,
            language_index,
            false,
            |main: &mut Main, index: usize| {
                let language = if index == 1 {
                    Language::En
                } else {
                    Language::Ja
                };
                main.save(move |settings| settings.language = language);
            },
        ),
    ));
    let model = if settings.language == Language::Ja && settings.haas_v15.dictation_enabled {
        let label = "Haas-ja-v1.5 (Core ML)";
        if main.snapshot().is_some_and(|snapshot| snapshot.haas_ready) {
            label.to_owned()
        } else {
            format!(
                "{label} · {}",
                if s.locale.tight() {
                    "準備が必要"
                } else {
                    "Setup needed"
                }
            )
        }
    } else {
        let id = settings.models.for_language(settings.language);
        murmur_core::catalog::find(id)
            .map_or(id, |entry| entry.display_name)
            .to_owned()
    };
    rows.push(ui::link_row_with_icon(
        t,
        Some(ui::Icon::Models),
        "settings-model",
        s.settings.model,
        Some(model),
        s.settings.manage_models,
        |main: &mut Main| main.set_tab(Tab::Models),
    ));
    let mut unload: Vec<(String, String)> =
        vec![("0".to_owned(), s.settings.keep_loaded.to_owned())];
    for minutes in UNLOAD_MINUTES {
        unload.push((minutes.to_string(), s.unload_after(minutes)));
    }
    let unload_values = UNLOAD_MINUTES;
    let unload_selected = match settings.unload_model_after_min {
        Some(minutes) => UNLOAD_MINUTES
            .iter()
            .position(|candidate| *candidate == minutes)
            .map(|index| index + 1)
            .unwrap_or(0),
        None => 0,
    };
    rows.push(row_plain(
        t,
        Some(ui::Icon::HardDrive),
        "settings-unload-model",
        s.settings.unload_model,
        Some(s.settings.unload_model_hint),
        ui::select(
            t,
            "settings-unload-dropdown".to_owned(),
            s.settings.unload_model,
            &unload,
            unload_selected,
            main.settings_ui.open == Some("settings-unload"),
            false,
            |main: &mut Main| {
                main.settings_ui.open = if main.settings_ui.open == Some("settings-unload") {
                    None
                } else {
                    Some("settings-unload")
                };
            },
            move |main: &mut Main, index: usize| {
                main.settings_ui.open = None;
                let chosen = index
                    .checked_sub(1)
                    .and_then(|offset| unload_values.get(offset).copied());
                main.save(move |settings| settings.unload_model_after_min = chosen);
            },
        ),
    ));
    let recording_group = ui::group(t, Some(s.settings.recording), rows);
    let mut panel = col()
        .key("settings-tab-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S4)
        .scroll(rune::ScrollSpec::default())
        .child(recording_group)
        .child(meetings_group(main, t));
    for group in experimental_groups(main, t) {
        panel = panel.child(group);
    }
    panel
}

/// The three Experimental cards: annotations, cleanup and translation, each in its own group
/// matching the original Settings layout.
fn experimental_groups(main: &Main, t: Tokens) -> Vec<El> {
    let s = main.t();
    let settings = main.settings();

    // 1. Screen annotations (with the Experimental header + badge).
    let mut ann_rows = vec![switch_row(
        t,
        Some(ui::Icon::Camera),
        "settings-annotations",
        s.settings.annotations_toggle,
        Some(s.settings.annotations_hint),
        settings.annotations_enabled,
        |settings, on| settings.annotations_enabled = on,
    )];
    if settings.annotations_enabled {
        let annotations = settings.annotations_hotkey.clone();
        ann_rows.push(recorder_row(
            t,
            Some(ui::Icon::Keyboard),
            main,
            "settings-annotations-hotkey",
            s.settings.annotations_hotkey,
            s.settings.annotations_hotkey_hint,
            Some(&annotations),
            Recorder::Annotations,
            false,
            |main: &mut Main, recorded: Option<String>| {
                if let Some(accelerator) = recorded {
                    main.save(move |settings| settings.annotations_hotkey = accelerator);
                }
            },
        ));
        ann_rows.push(annotations_permission_row(main, t));
        ann_rows.push(row_plain(
            t,
            Some(ui::Icon::Clock),
            "settings-annotations-retention",
            s.settings.annotations_retention,
            Some(s.settings.annotations_retention_hint),
            ui::number_field(
                t,
                "settings-annotations-retention-field".to_owned(),
                s.settings.annotations_retention,
                settings.annotations_retention_days,
                *ANNOTATIONS_RETENTION_DAYS_RANGE.start(),
                *ANNOTATIONS_RETENTION_DAYS_RANGE.end(),
                s.settings.days,
                |main: &mut Main, value: u32| {
                    main.save(move |settings| settings.annotations_retention_days = value);
                },
            ),
        ));
    }
    ann_rows.push(ui::note_row(
        t,
        "settings-annotations-note",
        s.settings.annotations_storage_note.to_owned(),
    ));
    let ann_group = ui::group_with_badge(
        t,
        Some(s.settings.experimental_title),
        Some(ui::badge(
            t,
            "settings-experimental-badge",
            s.settings.experimental_badge,
            crate::theme::Tone::Accent,
        )),
        ann_rows,
    );

    // 2. Cleanup (LLM).
    let mut refine_rows = vec![switch_row(
        t,
        Some(ui::Icon::Sparkles),
        "settings-refine",
        s.settings.refine,
        Some(s.settings.refine_hint),
        settings.refine_enabled,
        |settings, on| settings.refine_enabled = on,
    )];
    if settings.refine_enabled {
        refine_rows.push(cleanup_model_row(main, t));
        refine_rows.push(switch_row(
            t,
            None,
            "settings-refine-lists",
            s.settings.refine_lists,
            Some(s.settings.refine_lists_hint),
            settings.refine_lists,
            |settings, on| settings.refine_lists = on,
        ));
    }
    refine_rows.push(ui::note_row(
        t,
        "settings-refine-note",
        s.settings.refine_note.to_owned(),
    ));
    let refine_group = ui::group(t, None, refine_rows);

    // 3. Translation (JA -> EN).
    let mut translate_rows = vec![switch_row(
        t,
        Some(ui::Icon::Languages),
        "settings-translate",
        s.settings.translate,
        Some(s.settings.translate_hint),
        settings.translate_enabled,
        |settings, on| settings.translate_enabled = on,
    )];
    if settings.translate_enabled {
        let translate = settings.translate_hotkey.clone();
        translate_rows.push(recorder_row(
            t,
            None,
            main,
            "settings-translate-hotkey",
            s.settings.translate_hotkey,
            s.settings.translate_hotkey_hint,
            Some(&translate),
            Recorder::Translate,
            false,
            |main: &mut Main, recorded: Option<String>| {
                if let Some(accelerator) = recorded {
                    main.save(move |settings| settings.translate_hotkey = accelerator);
                }
            },
        ));
        translate_rows.push(translate_models_row(main, t));
    }
    translate_rows.push(ui::note_row(
        t,
        "settings-translate-note",
        s.settings.translate_note.to_owned(),
    ));
    let translate_group = ui::group(t, None, translate_rows);

    vec![ann_group, refine_group, translate_group]
}

fn meetings_export_folder_row(main: &Main, t: Tokens) -> El {
    let words = main.t().meetings;
    let chosen = main.settings().meetings_export_folder.as_deref();
    let mut buttons = row().gap(space::S2).flex_wrap().child(ui::button_tx(
        t,
        "settings-meetings-export-choose",
        words.export_folder_choose,
        false,
        false,
        move |main: &mut Main, tx| {
            tx.open_folder(
                FileDialogOptions {
                    title: words.export_folder.to_owned(),
                    directory: main
                        .settings()
                        .meetings_export_folder
                        .as_deref()
                        .map(Into::into),
                    ..Default::default()
                },
                move |main: &mut Main, answer, _| {
                    if !main.settings().meetings_enabled {
                        return;
                    }
                    match answer {
                        Ok(Some(path)) => match path.into_os_string().into_string() {
                            Ok(folder) if valid_meetings_export_folder(&folder) => {
                                main.save(move |s| s.meetings_export_folder = Some(folder));
                            }
                            _ => main.toast(words.export_error),
                        },
                        Ok(None) => {}
                        Err(_) => main.toast(words.export_error),
                    }
                },
            );
        },
    ));
    if chosen.is_some() {
        buttons = buttons.child(ui::button(
            t,
            "settings-meetings-export-forget",
            words.export_folder_forget,
            false,
            false,
            |main: &mut Main| main.save(|s| s.meetings_export_folder = None),
        ));
    }
    col()
        .key("settings-meetings-export-folder")
        .w_full()
        .padding(space::S3)
        .gap(space::S2)
        .child(
            text(words.export_folder)
                .font(type_::BODY_STRONG)
                .color(t.ink),
        )
        .child(
            text(chosen.unwrap_or(words.export_folder_default))
                .font(type_::SMALL)
                .color(t.ink)
                .wrap(),
        )
        .child(
            text(words.export_folder_help)
                .font(type_::SMALL)
                .color(t.ink2)
                .wrap(),
        )
        .child(buttons)
}

/// The Meetings experiment's switch. Turning it off while a capture or a transcription runs asks
/// first, because the sheet names what happens to the audio that is already captured.
fn meetings_group(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let on = main.settings().meetings_enabled;
    let mut rows = vec![ui::setting_row_with_icon(
        t,
        Some(ui::Icon::Mic),
        "settings-meetings",
        s.settings.meetings.to_owned(),
        Some(s.settings.meetings_hint.to_owned()),
        None,
        Some(on),
        ui::toggle(t, on),
        Some(|main: &mut Main| main.toggle_meetings()),
    )];
    if on
        && main
            .snapshot()
            .and_then(|s| s.meetings.as_ref())
            .is_some_and(|view| view.snapshot.supported)
    {
        let suggest = main.settings().meeting_app_suggestions;
        rows.push(ui::setting_row(
            t,
            "settings-meeting-suggestions",
            s.settings.suggestion.to_owned(),
            Some(s.settings.suggestion_hint.to_owned()),
            None,
            Some(suggest),
            ui::toggle(t, suggest),
            Some(move |main: &mut Main| {
                main.save(move |settings| {
                    settings.meeting_app_suggestions = !suggest;
                })
            }),
        ));
        rows.push(completed_retention::view(main, t));
        rows.push(meetings_export_folder_row(main, t));
    }
    rows.push(ui::note_row(
        t,
        "settings-meetings-note",
        s.settings.meetings_note.to_owned(),
    ));
    if on {
        rows.push(switch_row(
            t,
            None,
            "settings-meetings-agent-access",
            s.settings.meetings_agent_access,
            Some(s.settings.meetings_agent_access_hint),
            main.settings().meetings_agent_access,
            |settings, allow| settings.meetings_agent_access = allow,
        ));
    }
    if main.meeting_privacy_saving {
        rows.push(ui::note_row(
            t,
            "settings-meetings-saving",
            s.settings.saving_preferences,
        ));
    }
    ui::group_keyed(
        t,
        "group-meetings",
        Some(s.settings.experimental_title),
        Some(ui::badge(
            t,
            "settings-meetings-badge",
            s.settings.experimental_badge,
            crate::theme::Tone::Accent,
        )),
        rows,
    )
    .disabled(main.meeting_privacy_saving)
}

/// Whether the cleanup model is on this Mac, and why its sidecar did not start.
fn cleanup_model_row(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let ja = s.locale.tight();
    let installed = main
        .snapshot()
        .and_then(|snapshot| {
            snapshot.models.iter().find(|info| {
                info.entry.role == murmur_core::catalog::Role::Refinement
                    && info
                        .entry
                        .tasks
                        .contains(&murmur_core::refine::RefineKind::Clean)
            })
        })
        .map(|info| (info.status.installed, info.entry));
    let detail = match installed {
        Some((true, entry)) => s.refine_model_ready(entry.display_name),
        Some((false, entry)) => s.refine_model_missing(&format_bytes(entry.bytes, ja)),
        None => s.settings.refine_model_missing.to_owned(),
    };
    let error = main
        .snapshot()
        .and_then(|snapshot| snapshot.refiner.clean_error.clone())
        .map(|code| s.clean_start_failed(&code));
    ui::setting_row(
        t,
        "settings-cleanup-model",
        detail,
        error,
        None,
        None,
        ui::button(
            t,
            "settings-open-models",
            s.settings.open_models,
            false,
            false,
            |main: &mut Main| main.set_tab(Tab::Models),
        ),
        no_press::<Main>(),
    )
}

/// Whether the two models a translation needs are on this Mac.
fn translate_models_row(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let ja = s.locale.tight();
    let refiners: Vec<&crate::views::ModelInfo> = match main.snapshot() {
        Some(snapshot) => snapshot
            .models
            .iter()
            .filter(|info| info.entry.role == murmur_core::catalog::Role::Refinement)
            .collect(),
        None => Vec::new(),
    };
    let missing: Vec<&&crate::views::ModelInfo> = refiners
        .iter()
        .filter(|info| !info.status.installed)
        .collect();
    let detail = if refiners.is_empty() {
        s.settings.translate_models_missing.to_owned()
    } else if missing.is_empty() {
        s.settings.translate_models_ready.to_owned()
    } else {
        let bytes: u64 = missing.iter().map(|info| info.entry.bytes).sum();
        s.translate_models_missing(&format_bytes(bytes, ja))
    };
    let error = main
        .snapshot()
        .and_then(|snapshot| snapshot.refiner.translate_error.clone())
        .map(|code| s.translate_start_failed(&code));
    ui::setting_row(
        t,
        "settings-translate-models",
        detail,
        error,
        None,
        None,
        ui::button(
            t,
            "settings-translate-open-models",
            s.settings.open_models,
            false,
            false,
            |main: &mut Main| main.set_tab(Tab::Models),
        ),
        no_press::<Main>(),
    )
}

/// The Screen Recording permission, which the annotations need.
fn annotations_permission_row(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let granted = main
        .snapshot()
        .is_some_and(|snapshot| snapshot.permissions.screen_recording);
    let control = if granted {
        ui::badge(
            t,
            "settings-annotations-permission-state",
            s.settings.granted,
            crate::theme::Tone::Ok,
        )
    } else {
        ui::button(
            t,
            "settings-annotations-permission-open",
            s.settings.open_system_settings,
            false,
            false,
            |main: &mut Main| main.open_pane(PrivacyPane::ScreenCapture),
        )
    };
    row_plain(
        t,
        Some(ui::Icon::Shield),
        "settings-annotations-permission",
        s.settings.annotations_permission,
        Some(s.settings.annotations_permission_hint),
        control,
    )
    .focusable(granted)
    .label(s.settings.annotations_permission)
}

/// The Output tab: what happens to the text once it is transcribed.
fn output(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let settings = main.settings();
    let rows = vec![
        switch_row(
            t,
            Some(ui::Icon::ClipboardCheck),
            "settings-auto-paste",
            s.settings.auto_paste,
            Some(s.settings.auto_paste_hint),
            settings.auto_paste,
            |settings, on| settings.auto_paste = on,
        ),
        switch_row(
            t,
            Some(ui::Icon::History),
            "settings-restore-clipboard",
            s.settings.restore_clipboard,
            Some(s.settings.restore_clipboard_hint),
            settings.restore_clipboard,
            |settings, on| settings.restore_clipboard = on,
        ),
        switch_row(
            t,
            Some(ui::Icon::Eraser),
            "settings-remove-fillers",
            s.settings.remove_fillers,
            Some(s.settings.remove_fillers_hint),
            settings.remove_fillers,
            |settings, on| settings.remove_fillers = on,
        ),
        switch_row(
            t,
            Some(ui::Icon::Check),
            "settings-final-punctuation",
            s.settings.final_punctuation,
            None,
            settings.add_final_punctuation,
            |settings, on| settings.add_final_punctuation = on,
        ),
        ui::link_row_with_icon(
            t,
            Some(ui::Icon::Dictionary),
            "settings-dictionary",
            s.settings.dictionary,
            Some(s.dictionary_hint(settings.dictionary.len())),
            s.settings.open_dictionary,
            |main: &mut Main| main.set_tab(Tab::Dictionary),
        ),
    ];
    col()
        .key("settings-tab-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S4)
        .scroll(rune::ScrollSpec::default())
        .child(ui::group(t, Some(s.settings.text), rows))
        .child(profiles::panel(main, t))
        .child(modes::panel(main, t))
}

/// The Privacy tab: how long the history is kept, the permissions, the data folder.
fn privacy(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let settings = main.settings();
    let days = match settings.history_retention {
        HistoryRetention::Days { days } => days,
        HistoryRetention::Forever => main.settings_ui.retention_days.max(1),
    };
    let retention_index = match settings.history_retention {
        HistoryRetention::Forever => 0,
        HistoryRetention::Days { .. } => 1,
    };
    let retention_labels = [s.settings.forever, s.settings.for_days];
    let mut retention = vec![row_plain(
        t,
        Some(ui::Icon::Lock),
        "settings-retention",
        s.settings.retention,
        None,
        ui::segmented(
            t,
            "settings-retention-control",
            s.settings.retention,
            &retention_labels,
            retention_index,
            false,
            |main: &mut Main, index: usize| {
                let retention = if index == 1 {
                    HistoryRetention::Days {
                        days: main.settings_ui.retention_days.max(1),
                    }
                } else {
                    HistoryRetention::Forever
                };
                main.save(move |settings| settings.history_retention = retention);
            },
        ),
    )];
    if matches!(settings.history_retention, HistoryRetention::Days { .. }) {
        retention.push(row_plain(
            t,
            Some(ui::Icon::Clock),
            "settings-retention-days",
            s.settings.days,
            None,
            ui::number_field(
                t,
                "settings-retention-days-field".to_owned(),
                s.settings.days,
                days,
                1,
                365,
                s.settings.days,
                |main: &mut Main, value: u32| {
                    main.settings_ui.retention_days = value;
                    main.save(move |settings| {
                        settings.history_retention = HistoryRetention::Days { days: value };
                    });
                },
            ),
        ));
    }
    retention.push(switch_row(
        t,
        Some(ui::Icon::Clock),
        "settings-quick-history",
        s.history.quick_history,
        Some(s.history.quick_history_hint),
        settings.quick_history_enabled,
        |settings, enabled| settings.quick_history_enabled = enabled,
    ));
    let reformat = s.history_reformat();
    let on = settings.history_reformat_enabled;
    retention.push(ui::setting_row_with_icon(
        t,
        Some(ui::Icon::Clock),
        "settings-history-reformat",
        reformat.enabled,
        Some(reformat.hint.to_owned()),
        None,
        Some(on),
        ui::toggle(t, on),
        (!main.history.reformat_saving)
            .then_some(move |m: &mut Main| m.write_history_reformat_consent(!on)),
    ));
    let microphone = main
        .snapshot()
        .map(|snapshot| snapshot.permissions.microphone)
        .unwrap_or(Permission::NotDetermined);
    let accessibility = main
        .snapshot()
        .is_some_and(|snapshot| snapshot.permissions.accessibility);
    let permissions = vec![
        permission_row(
            t,
            main,
            "settings-mic-permission",
            s.settings.mic_permission,
            None,
            microphone_label(s, microphone),
            microphone != Permission::Granted,
            matches!(microphone, Permission::Denied),
        ),
        permission_row(
            t,
            main,
            "settings-accessibility-permission",
            s.settings.accessibility_permission,
            Some(s.settings.accessibility_hint),
            if accessibility {
                s.settings.granted
            } else {
                s.settings.denied
            },
            !accessibility,
            true,
        ),
    ];
    let data = vec![
        ui::card_row(
            t,
            "settings-data-dir",
            s.settings.data_dir,
            main.data_dir()
                .map(|dir| dir.display().to_string())
                .unwrap_or_default(),
        )
        .focusable(true)
        .label(s.settings.data_dir),
    ];
    col()
        .key("settings-tab-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S4)
        .scroll(rune::ScrollSpec::default())
        .child(ui::group(t, Some(s.settings.privacy), retention))
        .child(ui::group(t, Some(s.settings.permissions), permissions))
        .child(ui::group(t, Some(s.settings.data_dir), data))
        .child(ui::note_row(
            t,
            "settings-privacy-note",
            s.settings.privacy_note.to_owned(),
        ))
}

/// The label one permission's state is shown with.
fn microphone_label(s: &crate::i18n::Strings, permission: Permission) -> &'static str {
    match permission {
        Permission::Granted => s.settings.granted,
        Permission::Denied => s.settings.denied,
        Permission::NotDetermined => s.settings.not_determined,
    }
}

/// A permission: its state, and the button that asks for it or opens its pane.
#[allow(clippy::too_many_arguments)]
fn permission_row(
    t: Tokens,
    main: &Main,
    key: &'static str,
    label: &str,
    detail: Option<&str>,
    state: &'static str,
    missing: bool,
    open_pane: bool,
) -> El {
    let s = main.t();
    let icon = if key == "settings-mic-permission" {
        Some(ui::Icon::Mic)
    } else {
        Some(ui::Icon::Shield)
    };
    if !missing {
        return row_plain(
            t,
            icon,
            key,
            label,
            detail,
            ui::badge(t, format!("{key}-state"), state, crate::theme::Tone::Ok),
        )
        .focusable(true)
        .label(label);
    }
    let control = if open_pane {
        ui::button(
            t,
            format!("{key}-open"),
            s.settings.open_system_settings,
            false,
            false,
            move |main: &mut Main| {
                let pane = if key == "settings-mic-permission" {
                    PrivacyPane::Microphone
                } else {
                    PrivacyPane::Accessibility
                };
                main.open_pane(pane);
            },
        )
    } else {
        ui::button(
            t,
            format!("{key}-allow"),
            s.settings.allow,
            true,
            false,
            |main: &mut Main| main.request_microphone(),
        )
    };
    row_plain(t, icon, key, label, Some(detail.unwrap_or(state)), control)
}

/// The About tab: the version, the updater, the engine, the settings format, the guide and the
/// model credits.
fn about(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let version = env!("CARGO_PKG_VERSION");
    let engine = murmur_runtime::adapters::engine::ENGINE_NAME;
    let schema = main.settings().schema_version.to_string();
    let credits = vec![
        ui::card_row(t, "about-version", s.settings.version, version)
            .focusable(true)
            .label(s.settings.version),
        ui::card_row(t, "about-engine", s.settings.engine, engine),
        ui::card_row(t, "about-schema", s.settings.schema, schema),
    ];
    let mut license_rows = vec![license_row(
        t,
        "about-license-speech-cpp",
        "speech.cpp",
        "MIT",
        None,
    )];
    for entry in CATALOG {
        let detail = match format_attribution(entry.attribution, entry.license) {
            Some(credit) => format!("{}. {credit}", entry.license),
            None => entry.license.to_owned(),
        };
        license_rows.push(license_row(
            t,
            format!("about-license-{}", entry.id),
            entry.display_name,
            &detail,
            Some(entry.repository),
        ));
    }
    license_rows.push(license_row(
        t,
        "about-license-lucide",
        "Lucide",
        "ISC",
        None,
    ));
    let onboarding = ui::link_row_with_icon(
        t,
        Some(ui::Icon::Info),
        "settings-show-onboarding",
        s.settings.show_onboarding,
        Some(if main.settings().onboarding_completed {
            s.settings.onboarding_done.to_owned()
        } else {
            s.settings.show_onboarding_action.to_owned()
        }),
        s.settings.show_onboarding_action,
        |main: &mut Main| {
            main.save(|settings: &mut Settings| settings.onboarding_completed = false)
        },
    );
    col()
        .key("settings-tab-panel")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S4)
        .scroll(rune::ScrollSpec::default())
        .child(ui::group(t, Some(s.settings.about), credits))
        .child(updates_group(main, t))
        .child(ui::padded_panel(t).child(onboarding))
        .child(ui::group(t, Some(s.models.license), license_rows))
}

/// One license attribution row inside the About tab's license group.
fn license_row(
    t: Tokens,
    key: impl Into<String>,
    name: &str,
    detail: &str,
    repo: Option<&str>,
) -> El {
    let mut item = col()
        .key(key)
        .w_full()
        .padding(space::S3)
        .gap(2.0)
        .child(
            text(name.to_owned())
                .font(type_::BODY_STRONG)
                .color(t.ink)
                .wrap(),
        )
        .child(
            text(detail.to_owned())
                .font(type_::SMALL)
                .color(t.ink2)
                .wrap(),
        );
    if let Some(repo) = repo {
        item = item.child(
            text(repo.to_owned())
                .font(type_::CAPTION)
                .color(t.ink3)
                .wrap(),
        );
    }
    item
}

/// The About tab's update group: the status, the check button, the install button and the notes.
fn updates_group(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let updates = &main.updates;
    let status = match &updates.status {
        updater::Status::Idle => None,
        updater::Status::Checking => Some(s.settings.checking.to_owned()),
        updater::Status::Ready(_) => Some(s.settings.update_quit_hint.to_owned()),
        updater::Status::UpToDate => Some(s.settings.up_to_date.to_owned()),
        updater::Status::Available(release) => Some(s.update_available(&release.info.version)),
        updater::Status::Installing(_, stage) => Some(s.update_progress(*stage)),
        // The error line already says what went wrong.
        updater::Status::Failed { .. } => None,
    };
    let error = match &updates.status {
        updater::Status::Failed { error, .. } => Some(s.update_failed(error)),
        _ => None,
    };
    let installing = matches!(updates.status, updater::Status::Installing(..));
    let mut control = row().gap(space::S2).child(ui::button(
        t,
        "settings-check-updates",
        s.settings.check_for_updates,
        false,
        updates.busy(),
        |main: &mut Main| main.check_updates(),
    ));
    if updates.info().is_some() {
        let rendered = updates.revision();
        control = control.child(ui::button(
            t,
            "settings-install-update",
            if matches!(updates.status, updater::Status::Ready(_)) {
                s.settings.update_ready
            } else if installing {
                s.settings.installing
            } else if error.is_some() {
                s.common.retry
            } else {
                s.settings.install_update
            },
            true,
            updates.busy(),
            move |main: &mut Main| main.install_update(rendered),
        ));
    }
    if matches!(updates.status, updater::Status::Ready(_)) {
        let rendered = updates.revision();
        control = control.child(ui::button(
            t,
            "settings-cancel-prepared-update",
            s.settings.cancel_prepared,
            false,
            false,
            move |main: &mut Main| main.dismiss_update(rendered),
        ));
    }
    let mut rows = vec![
        ui::setting_row_with_icon(
            t,
            Some(ui::Icon::RefreshCw),
            "settings-updates",
            s.settings.updates.to_owned(),
            status,
            error,
            None,
            control,
            no_press::<Main>(),
        )
        .focusable(updates.busy() && updates.info().is_none()),
    ];
    if let Some(notes) = updates.info().and_then(|info| info.notes.clone()) {
        rows.push(
            text(notes)
                .key("settings-update-notes")
                .font(type_::CAPTION)
                .color(t.ink2)
                .wrap(),
        );
    }
    ui::group(t, Some(s.settings.updates), rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tabs_round_trip_by_index() {
        for tab in SettingsTab::ALL {
            assert_eq!(SettingsTab::from_index(tab.index()), tab);
        }
        assert_eq!(SettingsTab::from_index(99), SettingsTab::General);
    }

    #[test]
    fn the_device_list_is_read_once() {
        let state = State::default();
        let first = state.devices().as_ptr();
        let second = state.devices().as_ptr();
        assert_eq!(first, second, "the enumeration is cached");
    }
}
