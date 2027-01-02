//! The main window: the sidebar, the content pane and the six screens behind it.
//!
//! Phase 2's placeholder is gone. This is Murmur's real window, a port of `src/App.tsx` and
//! `src/views/*` onto Rune with no IPC in between: a screen reads `Main`'s cached snapshot and its
//! handlers call `murmur-runtime` directly. Nothing is serialized twice, and the numbers a screen
//! prints came from the same `App` the controller drives.
//!
//! The state [`Main`] holds is a *copy* of what the runtime owns: the settings (replaced whenever
//! `RuntimeHost::settings_changed` fires) and one [`Snapshot`] of the dashboard, the history page,
//! the model list, the permissions and the refiner's status. [`Main::refresh`] re-reads it on the
//! runtime's blocking pool and pushes the result back through the window handle, so the UI thread
//! never waits on SQLite. When the window is built, and in a headless test, [`Main::reload`] reads
//! it inline: there is no event loop yet to push into.
//!
//! A first run (`settings.onboarding_completed == false`) shows [`onboarding::view`] instead of the
//! shell, and finishing it asks the runtime to save `onboarding_completed = true`.
//!
//! The window is a plain `AppSpec` window in the pill's ember palette. Murmur pins it to the dark
//! appearance, so there is one set of tokens and `Cx::system_dark` is not consulted.

use std::collections::VecDeque;
use std::sync::{Arc, Weak};
use std::time::Duration;

use murmur_core::settings::{DictionaryEntry, Settings};
use murmur_runtime::app::App;
use murmur_runtime::host::{Host, RuntimeHost};
use murmur_runtime::platform::macos::{self, PrivacyPane};
use murmur_runtime::settings_apply::{self, ApplyError};
use murmur_runtime::task;
use rune::{AppHandle, Cx, El, col, el, row, text};
use rune_kit::Kit;

use crate::i18n::Strings;
use crate::meeting_edge::Command as EdgeCommand;
use crate::theme::{Tokens, geometry, radius, space, text as type_};
use crate::ui::{self, Confirm, Toast};
use crate::updater;

mod history_reformat;

use crate::views::{
    self, Snapshot, dictionary, history, home, meetings, models, onboarding, settings,
};
use murmur_runtime::meetings::ControlStamp;

struct PlainCopy {
    permit: crate::views::history::reformat::CopyPermit,
    body: String,
}

impl PlainCopy {
    fn write(
        self,
        secure: impl FnOnce() -> bool,
        write: impl FnOnce(&str) -> bool,
    ) -> Option<bool> {
        self.permit
            .serialized(|| {
                let denied = secure();
                self.permit.current().then(|| !denied && write(&self.body))
            })
            .flatten()
    }
}

/// The window's size in points: room for the sidebar and a content panel.
pub const SIZE: (f32, f32) = (980.0, 660.0);

/// How long a toast stays before it takes itself away, as the React provider's 1.8 s.
const TOAST_LIFE: Duration = Duration::from_millis(1_800);

/// The screens the sidebar switches between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Home,
    History,
    /// Meetings, while the experiment is on (it sits next to History, as the mockup has it).
    Meetings,
    Dictionary,
    Models,
    Settings,
}

impl Tab {
    /// The key its sidebar row is found by.
    pub fn key(self) -> &'static str {
        match self {
            Tab::Home => "nav-home",
            Tab::History => "nav-history",
            Tab::Meetings => "nav-meetings",
            Tab::Dictionary => "nav-dictionary",
            Tab::Models => "nav-models",
            Tab::Settings => "nav-settings",
        }
    }

    /// All six, in sidebar order. [`Tab::Meetings`] is only drawn while the experiment is on.
    pub const ALL: [Tab; 6] = [
        Tab::Home,
        Tab::History,
        Tab::Meetings,
        Tab::Dictionary,
        Tab::Models,
        Tab::Settings,
    ];

    /// The tabs the sidebar draws, given whether the experiment is on.
    pub fn visible(meetings: bool) -> Vec<Tab> {
        Tab::ALL
            .into_iter()
            .filter(|tab| meetings || *tab != Tab::Meetings)
            .collect()
    }
}

/// A confirmation the window is waiting for, and what to do when it is confirmed.
#[derive(Clone, Debug)]
pub struct ConfirmRequest {
    pub overlay: Confirm,
    pub action: ConfirmAction,
}

/// Commands requiring a foreground, keyboard-accessible decision, never a second
/// click in the edge panel. No audio device is opened by presenting the sheet.
#[derive(Clone, Copy)]
enum EdgeSheet {
    Mic,
    Both,
    Stop,
}

/// What a confirmed sheet does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfirmAction {
    /// Delete one history row.
    DeleteHistory(String),
    /// Delete the whole history.
    ClearHistory,
    /// Delete one dictionary entry.
    DeleteDictionary(String),
    /// Delete one model from this Mac.
    DeleteModel(String),
    /// Zero the dictation totals.
    ResetStats,
    /// Finish the first-run guide, or show it again.
    SetOnboarding(bool),
    /// The user confirmed the two-source scope and participants' consent.
    StartMeeting,
    /// End only the recording for which the sheet was opened.
    StopMeeting(murmur_core::meetings::Generation),
    ResumeMeeting(String, u64),
    ResumeEdgeMic(ControlStamp),
    ResumeEdgeMeeting(ControlStamp),
    /// Delete one recording and the audio kept for it.
    DeleteMeeting(String),
    DeleteImport(murmur_runtime::adapters::store::ImportId, u64, u64, u64),
    RemoveMeetingTurns(String, u32, Vec<murmur_core::meetings::TurnId>),
    /// Turn the Meetings experiment off after the sheet named the outcome.
    DisableMeetings,
    EnrollHaasVoice,
    ForgetHaasVoice,
}

struct SaveJob {
    run: Box<dyn FnOnce() -> Result<Settings, ApplyError> + Send>,
    permit: settings_apply::PendingWrite,
    meeting_privacy: bool,
}

/// The main window's state.
pub struct Main {
    /// The services it reads. `None` only for the placeholder `AppSpec::init` target.
    services: Option<Arc<App>>,
    /// The shell's host, weakly: it owns this window's handle, so a strong link would be a cycle.
    host: Option<Weak<dyn RuntimeHost>>,
    /// This window's own handle, for a job that finishes after the frame that started it.
    handle: Option<AppHandle<Main>>,
    tab: Tab,
    /// The settings last published by the runtime.
    settings: Settings,
    queued_saves: VecDeque<SaveJob>,
    save_active: bool,
    pub(crate) meeting_privacy_saving: bool,
    /// The strings for `settings.ui_language`, resolved once per settings change.
    strings: &'static Strings,
    snapshot: Option<Snapshot>,
    /// The history screen's own state: its search field, its page and its expanded rows.
    pub history: history::State,
    pub(crate) quick_history: views::quick_history::Picker,
    pub(crate) annotation_review: Option<views::annotation_review::Draft>,
    development_prompt: Option<views::development_prompt::Draft>,
    closed_prompt_edit: rune::TextEdit,
    main_window_focused: bool,
    pub library: meetings::Library,
    pub(crate) imports: meetings::Imports,
    pub(crate) pending_meeting_removal: bool,
    pub(crate) active_meeting: meetings::Active,
    /// The dictionary screen's draft entry.
    pub dictionary: dictionary::State,
    /// The models screen's per-model download errors.
    pub models: models::State,
    /// The settings screen's tab, field errors and open dropdown.
    pub settings_ui: settings::State,
    /// The onboarding flow's step and its test field.
    pub onboarding: onboarding::State,
    /// The day index currently hovered on the Home trend chart, if any.
    pub home_hover: Option<usize>,
    /// The updater's status and the release on offer (the banner and the About tab read it).
    pub updates: updater::State,
    /// The toast stack, newest last.
    toasts: Vec<Toast>,
    /// The sheet that is up, if any.
    confirm: Option<ConfirmRequest>,
    pending_haas_clip: Option<std::path::PathBuf>,
    haas_picker_open: bool,
    pub(crate) haas_enrollment_busy: bool,
    haas_enrollment_cancel: Option<murmur_core::ports::CancelToken>,
    /// A suggestion can be opened during screen sharing. Do not render the library until
    /// the user explicitly shows it or navigates away.
    pub(crate) meeting_records_hidden: bool,
    meeting_edge: crate::meeting_edge::Edge,
    /// The id of the next toast.
    next_toast: u64,
}

impl Main {
    /// A window over a running runtime: reads its state now and reloads when the host says so.
    pub fn new(services: Arc<App>) -> Main {
        let mut main = Main::defaults(Some(services), None, None);
        main.reload();
        main
    }

    /// A window attached to the event loop: a job it starts comes back through the handle
    /// `attach_handle` binds, and its settings refusal is applied by the same `RuneHost` the
    /// controller uses.
    pub fn attached(services: Arc<App>, host: Weak<dyn RuntimeHost>) -> Main {
        let mut main = Main::defaults(Some(services), Some(host), None);
        main.reload();
        main
    }

    /// Binds this window's handle, once the event loop has built it. Until then a job a handler
    /// starts runs inline, which is what a headless test does.
    pub fn attach_handle(&mut self, handle: AppHandle<Main>) {
        self.handle = Some(handle);
    }

    /// The placeholder `AppSpec::init` target: no runtime, so the view says so.
    pub fn unstarted() -> Main {
        Main::defaults(None, None, None)
    }

    fn defaults(
        services: Option<Arc<App>>,
        host: Option<Weak<dyn RuntimeHost>>,
        handle: Option<AppHandle<Main>>,
    ) -> Main {
        let settings = match &services {
            Some(services) => (*services.settings()).clone(),
            None => Settings::default(),
        };
        Main {
            services,
            host,
            handle,
            tab: Tab::Home,
            strings: crate::i18n::for_ui_language(settings.ui_language),
            settings,
            queued_saves: VecDeque::new(),
            save_active: false,
            meeting_privacy_saving: false,
            snapshot: None,
            history: history::State::default(),
            quick_history: Default::default(),
            annotation_review: None,
            development_prompt: None,
            closed_prompt_edit: Default::default(),
            main_window_focused: false,
            library: meetings::Library::default(),
            imports: meetings::Imports::default(),
            pending_meeting_removal: false,
            active_meeting: Default::default(),
            dictionary: dictionary::State::default(),
            models: models::State::default(),
            settings_ui: settings::State::default(),
            onboarding: onboarding::State::default(),
            home_hover: None,
            updates: updater::State::default(),
            toasts: Vec::new(),
            confirm: None,
            pending_haas_clip: None,
            haas_picker_open: false,
            haas_enrollment_busy: false,
            haas_enrollment_cancel: None,
            next_toast: 0,
            meeting_records_hidden: false,
            meeting_edge: Default::default(),
        }
    }

    /// The strings for the current UI language.
    pub fn t(&self) -> &'static Strings {
        self.strings
    }

    /// The tokens. Murmur's windows are pinned to the dark appearance.
    pub fn tokens(&self) -> Tokens {
        Tokens::desktop()
    }

    /// The settings the runtime last published.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// A setup preview is not a grant. Read the runtime publication, not an optimistic checkbox.
    pub(crate) fn agent_reads_allowed(&self) -> bool {
        !self.meeting_privacy_saving
            && self.services.as_ref().is_some_and(|s| {
                let current = s.settings();
                current.meetings_enabled && current.meetings_agent_access
            })
    }

    /// What the last read found.
    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }

    /// The screen that is showing.
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// The sheet that is up.
    pub fn confirm(&self) -> Option<&ConfirmRequest> {
        self.confirm.as_ref()
    }

    /// The toasts on screen.
    pub fn toasts(&self) -> &[Toast] {
        &self.toasts
    }

    /// Whether the window has a runtime behind it.
    pub fn is_attached(&self) -> bool {
        self.services.is_some()
    }

    /// The shell's host, if it is still alive.
    pub fn host(&self) -> Option<Host> {
        self.host.as_ref().and_then(Weak::upgrade)
    }

    /// This window's handle, for a job that finishes later.
    pub fn handle(&self) -> Option<AppHandle<Main>> {
        self.handle.clone()
    }

    pub(crate) fn mode_shortcut_unavailable(&self, id: u64, key: &str) -> bool {
        self.services
            .as_ref()
            .and_then(|s| s.hotkeys())
            .is_none_or(|keys| keys.mode_unavailable(id, key))
    }

    /// The mode editor has its own compare-and-apply transaction. Update only its field
    /// in this window, so a late response never overwrites another control's pending edit.
    pub(crate) fn write_mode_change(
        &mut self,
        expected: murmur_core::settings::DictationModes,
        change: settings_apply::ModeChange,
        done: impl FnOnce(&mut Main, bool) + Send + 'static,
    ) {
        let Some(services) = self.services.clone() else {
            done(self, false);
            return;
        };
        self.run_settings(
            move || {
                let result = settings_apply::edit_dictation_modes(&services, &expected, change);
                (services, result)
            },
            move |main, (services, result)| {
                main.settings
                    .dictation_modes
                    .clone_from(&services.settings().dictation_modes);
                if let Err(error) = &result {
                    use settings_apply::ModeSaveError;
                    let words = main.t().modes();
                    let error = match error {
                        ModeSaveError::Changed => words.changed,
                        ModeSaveError::Shortcut => words.shortcut_error,
                        ModeSaveError::Invalid => main.t().settings.apply_invalid,
                        ModeSaveError::Apply(_) => main.t().settings.apply_save,
                    };
                    main.toast(error);
                }
                done(main, result.is_ok());
            },
        );
    }

    pub(crate) fn write_recipe(
        &mut self,
        target: murmur_core::output_rules::Target,
        style: murmur_core::settings::DictationStyle,
        expected: murmur_core::output_rules::Recipe,
        recipe: murmur_core::output_rules::Recipe,
    ) {
        let Some(services) = self.services.clone() else {
            return;
        };
        self.run_settings(
            move || settings_apply::save_recipe(&services, &target, style, expected, recipe),
            |main, result| {
                main.settings_changed();
                if let Err(error) = result {
                    main.toast(apply_error_text(&error, main.strings));
                }
            },
        );
    }

    /// The kit `rune-kit`'s text fields paint with, in Murmur's colours.
    pub fn kit(&self) -> Kit {
        ui::kit(self.tokens())
    }

    /// The data folder, as the Privacy tab shows it.
    pub fn data_dir(&self) -> Option<std::path::PathBuf> {
        self.services
            .as_ref()
            .map(|services| services.paths().data.clone())
    }

    /// Starts or stops a recording, as the tray's row and the onboarding's last step do.
    pub fn toggle_recording(&mut self) {
        let Some(services) = self.services.clone() else {
            return;
        };
        let Some(controller) = services.controller() else {
            return;
        };
        controller.event(murmur_core::session::Event::HotkeyDown {
            mode: services.settings().record_mode,
            refine: None,
        });
    }

    /// Switches the sidebar to `tab`, and re-reads the screen's data.
    pub fn set_tab(&mut self, tab: Tab) {
        if self.tab == tab {
            return;
        }
        self.history.reformat.close();
        if self.tab == Tab::Meetings {
            self.library.clear();
            self.close_imports();
        }
        if self.tab == Tab::Dictionary {
            self.dictionary.dismiss_pack();
        }
        if self.tab == Tab::Settings {
            self.settings_ui.search.close();
            self.settings_ui.rules.close();
            self.settings_ui.agent_setup.close();
            self.settings_ui.invalidate_profile_pick();
            self.settings_ui.clear_retention_preview();
        }
        self.meeting_records_hidden = false;
        self.tab = tab;
        self.sync_meeting_edge();
        // A screen that reads the runtime shows what it reads now, not what it read at launch.
        self.refresh();
    }

    /// Adds a toast, and takes it away again after a moment.
    pub fn toast(&mut self, message: impl Into<String>) {
        self.next_toast = self.next_toast.wrapping_add(1);
        let toast = Toast {
            id: self.next_toast,
            text: message.into(),
        };
        self.toasts.push(toast.clone());
        // Three at most, as the React provider kept.
        while self.toasts.len() > 3 {
            self.toasts.remove(0);
        }
        let Some(handle) = self.handle() else {
            // A headless window has no clock, so the toast stays for the test to read.
            return;
        };
        let id = toast.id;
        let removal = handle.clone();
        task::spawn(async move {
            tokio::time::sleep(TOAST_LIFE).await;
            removal.update(move |main: &mut Main, _tx| {
                main.toasts.retain(|toast| toast.id != id);
            });
        });
    }

    /// Asks the sheet to confirm something.
    pub fn ask(&mut self, overlay: Confirm, action: ConfirmAction) {
        self.pending_haas_clip = None;
        self.confirm = Some(ConfirmRequest { overlay, action });
    }

    /// Drops the sheet.
    pub fn dismiss(&mut self) {
        self.confirm = None;
        self.pending_haas_clip = None;
    }

    pub fn choose_haas_voice(&mut self) {
        if self.haas_picker_open
            || self.haas_enrollment_busy
            || !self.settings.haas_v15.dictation_enabled
            || !self
                .snapshot
                .as_ref()
                .is_some_and(|s| s.haas_voice_ready && !s.haas_profile_exists)
        {
            return;
        }
        let Some(handle) = self.handle() else {
            return;
        };
        self.haas_picker_open = true;
        let message = if self.t().locale.tight() {
            "同意済みの話者1人の音声を選択（2〜20秒、16 kHz、モノラルPCM16 WAV）"
        } else {
            "Choose a 2–20 second 16 kHz mono PCM16 WAV of one consenting speaker"
        };
        dispatch2::DispatchQueue::main().exec_async(move || {
            let finished = handle.clone();
            let shown = macos::choose_haas_enrollment_clip(message, move |path| {
                finished.update(move |main: &mut Main, _tx| {
                    main.haas_picker_open = false;
                    if let Some(path) = path {
                        main.review_haas_clip(path);
                    }
                });
            });
            if !shown {
                handle.update(|main: &mut Main, _tx| main.haas_picker_open = false);
            }
        });
    }

    fn review_haas_clip(&mut self, path: std::path::PathBuf) {
        let ja = self.t().locale.tight();
        if !self.settings.haas_v15.dictation_enabled
            || !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
        {
            self.toast(if ja {
                "WAVファイルを選んでください。"
            } else {
                "Choose a WAV file."
            });
            return;
        }
        let file = path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        let body = if ja {
            format!(
                "「{file}」に話者が1人だけで、本人が同意していることを確認してください。音声ファイルはコピーせず、認識用の声の特徴だけをこのMacに保存します。"
            )
        } else {
            format!(
                "Confirm that “{file}” contains one speaker who agreed to this use. The audio file is not copied. Only a voice profile is saved on this Mac."
            )
        };
        self.ask(
            Confirm {
                key: "confirm-haas-enroll",
                title: if ja {
                    "声のプロファイルを作る？"
                } else {
                    "Create a voice profile?"
                }
                .to_owned(),
                body,
                confirm_label: if ja {
                    "同意を確認して作成"
                } else {
                    "Confirm consent and create"
                }
                .to_owned(),
                cancel_label: self.t().common.cancel.to_owned(),
                destructive: false,
            },
            ConfirmAction::EnrollHaasVoice,
        );
        self.pending_haas_clip = Some(path);
    }

    fn enroll_haas_voice(&mut self, clip: std::path::PathBuf) {
        let (Some(services), Some(handle)) = (self.services.clone(), self.handle()) else {
            return;
        };
        if self.haas_enrollment_busy {
            return;
        }
        self.haas_enrollment_busy = true;
        let cancel = murmur_core::ports::CancelToken::new();
        self.haas_enrollment_cancel = Some(cancel.clone());
        task::spawn(async move {
            let result = services.enroll_haas_clip(clip, cancel.clone()).await;
            handle.update(move |main: &mut Main, _tx| {
                main.haas_enrollment_busy = false;
                main.haas_enrollment_cancel = None;
                let ja = main.t().locale.tight();
                if cancel.is_cancelled() {
                    main.refresh();
                    return;
                }
                main.toast(match result {
                    Ok(()) => if ja {
                        "プロファイルを保存しました。集中モードはまだオフです。"
                    } else {
                        "Voice profile saved. Speaker focus is still off."
                    }
                    .to_owned(),
                    Err(_) => if ja {
                        "登録できませんでした。対応WAVとアプリの状態を確認してください。"
                    } else {
                        "Could not create a voice profile. Check the WAV format and model state."
                    }
                    .to_owned(),
                });
                main.refresh();
            });
        });
    }

    pub fn cancel_haas_voice_enrollment(&mut self) {
        if let Some(cancel) = &self.haas_enrollment_cancel {
            cancel.cancel();
        }
        if let Some(services) = &self.services {
            services.interrupt_haas_enrollment();
        }
    }

    pub fn ask_forget_haas_voice(&mut self) {
        let ja = self.t().locale.tight();
        self.ask(
            Confirm {
                key: "confirm-haas-forget",
                title: if ja { "声のプロファイルを削除？" } else { "Delete the voice profile?" }.to_owned(),
                body: if ja { "声の特徴をこのMacから削除します。元の音声ファイルには触れません。" } else { "Delete the voice profile from this Mac. The original audio file is not changed." }.to_owned(),
                confirm_label: if ja { "削除" } else { "Delete" }.to_owned(),
                cancel_label: self.t().common.cancel.to_owned(),
                destructive: true,
            },
            ConfirmAction::ForgetHaasVoice,
        );
    }

    fn forget_haas_voice(&mut self) {
        let Some(services) = self.services.clone() else {
            return;
        };
        self.run(
            move || services.forget_haas_focus(),
            |main, result| {
                let ja = main.t().locale.tight();
                if result.is_ok() {
                    main.save(|settings| settings.haas_v15.focus_enabled = false);
                    main.refresh();
                } else {
                    main.toast(if ja {
                        "声のプロファイルを削除できませんでした。"
                    } else {
                        "Could not delete the voice profile."
                    });
                }
            },
        );
    }

    /// Reads every screen's data now, on the calling thread.
    pub fn reload(&mut self) {
        let Some(services) = self.services.clone() else {
            return;
        };
        let page = self.history.page_request();
        let snapshot = views::load(&services, &page);
        self.apply(snapshot);
    }

    /// Re-reads everything on the runtime's blocking pool and pushes the result back through the
    /// window handle. The UI thread only copies the page request it already holds.
    pub fn refresh(&mut self) {
        let Some(services) = self.services.clone() else {
            return;
        };
        let Some(handle) = self.handle() else {
            self.reload();
            return;
        };
        let page = self.history.page_request();
        let _job = task::spawn_blocking(move || {
            let snapshot = views::load(&services, &page);
            handle.update(move |main: &mut Main, _tx| main.apply(snapshot));
        });
    }

    fn meeting_view_is_current(&self, view: &views::MeetingView) -> bool {
        self.meetings().is_some_and(|m| {
            m.is_current_view(
                view.snapshot.content_epoch,
                view.snapshot.selected.as_deref(),
            )
        })
    }

    /// Takes a snapshot the runtime just produced.
    pub fn apply(&mut self, mut snapshot: Snapshot) {
        let epoch = self.meetings().map(|m| m.content_epoch());
        if self.pending_meeting_removal
            || snapshot
                .meetings
                .as_ref()
                .is_some_and(|view| !self.meeting_view_is_current(view))
        {
            // Full refreshes can precede deletion. Only an epoch-current previous view is
            // eligible; the pending deletion path has already cleared its detail.
            snapshot.meetings = self
                .snapshot
                .as_ref()
                .and_then(|s| s.meetings.as_ref())
                .filter(|view| self.meeting_view_is_current(view))
                .cloned();
        }
        // A page the total no longer covers (rows deleted, a search that matches less) slides back
        // to the last page that exists, and the next read asks for it.
        self.history
            .reformat
            .reconcile(snapshot.history.as_ref(), &self.settings);
        if let Some(page) = &snapshot.history {
            let clamped = views::clamp_offset(self.history.offset, page.total);
            if clamped != self.history.offset {
                self.history.offset = clamped;
                self.snapshot = Some(snapshot);
                self.refresh();
                return;
            }
        }
        self.snapshot = Some(snapshot);
        if self.library.needs_refresh(epoch) {
            self.search_meetings();
        }
        self.sync_imports();
    }

    // Used for both the optimistic switch click and the eventual persistence acknowledgement.
    fn display_settings(&mut self, settings: &Settings) {
        self.settings_ui.rules.reconcile(&self.settings, settings);
        if self.settings.dictation_profiles_enabled && !settings.dictation_profiles_enabled {
            self.settings_ui.invalidate_profile_pick();
        }
        self.settings.clone_from(settings);
        self.strings = crate::i18n::for_ui_language(settings.ui_language);
    }

    /// A queued notification or save completion may refer to a superseded commit.
    /// Read the published state when handling it, before applying any visibility decisions.
    pub fn settings_changed(&mut self) {
        let Some(current) = self.services.as_ref().map(|s| s.settings()) else {
            return;
        };
        self.apply_published_settings(&current);
    }

    fn apply_published_settings(&mut self, settings: &Settings) {
        if !settings.meetings_enabled {
            self.settings_ui.clear_retention_preview();
            self.library.clear();
            self.active_meeting = Default::default();
        }
        if !settings.quick_history_enabled
            || self.settings.history_retention != settings.history_retention
        {
            self.close_quick_history();
        }
        self.display_settings(settings);
        self.sync_meeting_edge();
        self.history.reformat.reconcile(
            self.snapshot.as_ref().and_then(|s| s.history.as_ref()),
            settings,
        );
        // Turning the experiment off hides its row: a window showing it returns to a screen that
        // exists rather than an empty one.
        self.keep_tab_reachable();
        self.sync_imports();
    }

    /// Saves a change through `settings_apply`, which validates it, applies its side effects and
    /// writes the file. The answer arrives through the window handle, so the UI thread never waits
    /// on the hotkey registration or the file write.
    pub fn save(&mut self, change: impl FnOnce(&mut Settings) + Clone + Send + 'static) {
        let Some(services) = self.services.clone() else {
            return;
        };
        let Some(host) = self.host() else {
            return;
        };
        let mut next = self.settings.clone();
        // Edits only assign settings. Preview once, then apply the same intent to the
        // current settings under the lock; never persist this optimistic snapshot.
        change.clone()(&mut next);
        let base_dictionary =
            (next.dictionary != self.settings.dictionary).then(|| self.settings.dictionary.clone());
        let meeting_privacy = next.meetings_enabled != self.settings.meetings_enabled
            || next.meetings_agent_access != self.settings.meetings_agent_access
            || next.meeting_app_suggestions != self.settings.meeting_app_suggestions
            || next.meetings_export_folder != self.settings.meetings_export_folder;
        if meeting_privacy && self.meeting_privacy_saving {
            return;
        }
        let Some(permit) = services.settings_exit.begin() else {
            return;
        };
        if meeting_privacy {
            // Never show a grant or a revocation as durable while the disk write is queued.
            self.meeting_privacy_saving = true;
        } else {
            self.display_settings(&next);
        }
        self.queued_saves.push_back(SaveJob {
            run: Box::new(move || {
                settings_apply::edit(&*host, &services, base_dictionary.as_deref(), change)
            }),
            permit,
            meeting_privacy,
        });
        self.start_next_save();
    }

    // Pool scheduling isn't FIFO. An explicit grant followed by a revocation must commit
    // in click order even when another settings write occupies the worker.
    fn start_next_save(&mut self) {
        if self.save_active {
            return;
        }
        let Some(job) = self.queued_saves.pop_front() else {
            return;
        };
        self.save_active = true;
        self.run(job.run, move |main, result| {
            let _permit = job.permit;
            if job.meeting_privacy {
                main.meeting_privacy_saving = false;
            }
            main.save_active = false;
            main.settings_changed();
            if let Err(error) = result {
                main.toast(apply_error_text(&error, main.strings));
            } else if main.handle().is_none() {
                main.refresh();
            }
            main.start_next_save();
        });
    }

    pub(crate) fn os_quit_request(&mut self) -> rune::QuitResponse {
        if self
            .services
            .as_ref()
            .is_none_or(|s| s.settings_exit.try_quit())
        {
            rune::QuitResponse::Quit
        } else {
            self.notify_quit_deferred();
            rune::QuitResponse::Defer
        }
    }

    pub(crate) fn notify_quit_deferred(&mut self) {
        self.toast(self.t().settings.quit_after_save);
    }

    pub(crate) fn run_settings<R: Send + 'static>(
        &mut self,
        job: impl FnOnce() -> R + Send + 'static,
        apply: impl FnOnce(&mut Main, R) + Send + 'static,
    ) {
        let Some(permit) = self.services.as_ref().and_then(|s| s.settings_exit.begin()) else {
            return;
        };
        self.run(job, move |main, result| {
            let _permit = permit;
            apply(main, result);
        });
    }

    /// Runs `job` off the UI thread and applies its result. Without a window handle (a headless
    /// window with no event loop) the job runs here, so the next frame reads its result.
    pub fn run<R: Send + 'static>(
        &mut self,
        job: impl FnOnce() -> R + Send + 'static,
        apply: impl FnOnce(&mut Main, R) + Send + 'static,
    ) {
        if let Some(handle) = self.handle() {
            let _job = task::spawn_blocking(move || {
                let value = job();
                handle.update(move |main: &mut Main, _tx| apply(main, value));
            });
            return;
        }
        let value = job();
        apply(self, value);
    }

    pub(crate) fn private_editor_open(&self) -> bool {
        self.annotation_review.is_some()
            || self.development_prompt.is_some()
            || self.quick_history.open
    }

    pub(crate) fn open_annotation_review(
        &mut self,
        review: murmur_runtime::host::AnnotationReview,
        settings: Arc<Settings>,
        tx: &mut rune::Tx,
        admission: &views::annotation_review::Admission,
    ) -> bool {
        self.load_annotation_review(
            review,
            settings,
            tx,
            admission,
            Self::annotation_review_permitted,
        )
    }

    fn annotation_review_permitted() -> bool {
        !murmur_runtime::platform::macos::secure_input_enabled()
            && murmur_runtime::platform::macos::screen_recording_granted()
    }

    fn load_annotation_review(
        &mut self,
        review: murmur_runtime::host::AnnotationReview,
        settings: Arc<Settings>,
        tx: &mut rune::Tx,
        admission: &views::annotation_review::Admission,
        permitted: impl Fn() -> bool,
    ) -> bool {
        if self.meeting_records_hidden
            || self.confirm.is_some()
            || self.imports.active
            || self.private_editor_open()
            || !settings.onboarding_completed
        {
            return false;
        }
        let session = review.session;
        let Some(services) = self.services.clone() else {
            return false;
        };
        if !services.with_annotation_review(&settings, session, || {}) || !permitted() {
            return false;
        }
        let Some(draft) = views::annotation_review::Draft::new(
            review,
            settings.clone(),
            !self.main_window_focused,
        ) else {
            return false;
        };
        let closed = draft.closed.clone();
        // Allocation is done. Check *again* at the final commit, under the settings
        // and recording epoch fences. Never open a private window for a timed-out caller.
        let mut accepted = false;
        services.with_annotation_review(&settings, session, || {
            if permitted() {
                accepted = admission.publish(|| self.annotation_review = Some(draft));
            }
        });
        if !accepted {
            return false;
        }
        self.history.reformat.close();
        self.settings_ui.agent_setup.close();
        self.library.clear_chapters();
        self.toasts.clear();
        tx.settle();
        self.sync_meeting_edge();
        if let Some(handle) = self.handle() {
            handle.open();
            task::spawn(async move {
                while !closed.load(std::sync::atomic::Ordering::Acquire) {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let closed = closed.clone();
                    handle.update_if(move |main, tx| {
                        if closed.load(std::sync::atomic::Ordering::Acquire) {
                            return false;
                        }
                        main.reconcile_annotation_review(tx)
                    });
                }
            });
        }
        true
    }

    fn annotation_review_current(&self) -> bool {
        self.annotation_review.as_ref().is_some_and(|draft| {
            self.services
                .as_ref()
                .is_some_and(|s| s.with_annotation_review(&draft.settings, draft.session, || {}))
                && draft.opened.elapsed() < Duration::from_secs(180)
        })
    }

    pub(crate) fn reconcile_annotation_review(&mut self, tx: &mut rune::Tx) -> bool {
        self.reconcile_review_with(tx, Self::annotation_review_permitted)
    }

    fn reconcile_review_with(&mut self, tx: &mut rune::Tx, permitted: impl Fn() -> bool) -> bool {
        if self.annotation_review.is_none() || (self.annotation_review_current() && permitted()) {
            return false;
        }
        tx.settle();
        self.close_annotation_review();
        true
    }

    pub(crate) fn close_annotation_review(&mut self) {
        if let Some(draft) = self.annotation_review.take() {
            self.history.reformat.close();
            if draft.return_to_other_app
                && let Some(handle) = self.handle()
            {
                handle.hide();
            }
            self.sync_meeting_edge();
        }
    }

    pub(crate) fn select_annotation_card(&mut self, session: u64, index: usize, tx: &mut rune::Tx) {
        self.select_review_with(session, index, tx, Self::annotation_review_permitted);
    }

    fn select_review_with(
        &mut self,
        session: u64,
        index: usize,
        tx: &mut rune::Tx,
        permitted: impl Fn() -> bool,
    ) {
        if !self.reconcile_review_with(tx, permitted)
            && let Some(draft) = self.annotation_review.as_mut()
            && draft.session == session
            && index < draft.cards.len()
        {
            tx.settle();
            draft.spelling.clear();
            draft.selected = index;
            draft.feedback = None;
        }
    }

    pub(crate) fn annotation_spelling(
        &mut self,
        session: u64,
        index: usize,
        generation: u64,
        action: views::annotation_review::spelling::Action,
        tx: &mut rune::Tx,
    ) {
        self.spelling_with(
            (session, index, generation),
            action,
            tx,
            Self::annotation_review_permitted,
            |value| murmur_runtime::adapters::output::copy_text(value).is_ok(),
        );
    }

    fn spelling_with(
        &mut self,
        (session, index, generation): (u64, usize, u64),
        action: views::annotation_review::spelling::Action,
        tx: &mut rune::Tx,
        permitted: impl Fn() -> bool,
        copy: impl FnOnce(&str) -> bool,
    ) {
        if self.reconcile_review_with(tx, &permitted) {
            return;
        }
        if let (Some(services), Some(draft)) = (&self.services, self.annotation_review.as_mut()) {
            let expected = draft.settings.clone();
            let mut valid = false;
            services.with_annotation_review(&expected, session, || {
                if permitted() && draft.opened.elapsed() < Duration::from_secs(180) {
                    valid = true;
                    draft.spelling_action(session, index, generation, action, |term| {
                        self.history.reformat.try_annotation_copy(|| copy(term))
                    });
                }
            });
            if !valid && draft.session == session {
                self.close_annotation_review();
            }
            tx.settle();
        }
    }

    pub(crate) fn copy_annotation(
        &mut self,
        session: u64,
        index: usize,
        picture: bool,
        tx: &mut rune::Tx,
    ) {
        if self.reconcile_annotation_review(tx) {
            return;
        }
        if let (Some(services), Some(draft)) = (&self.services, self.annotation_review.as_mut()) {
            let expected = draft.settings.clone();
            if !services.with_annotation_review(&expected, session, || {
                if !Self::annotation_review_permitted() {
                    return;
                }
                draft.copy_with(
                    session,
                    index,
                    picture,
                    |bytes| {
                        self.history.reformat.try_annotation_copy(|| {
                            murmur_runtime::adapters::output::copy_png(bytes).is_ok()
                        })
                    },
                    |text| {
                        self.history.reformat.try_annotation_copy(|| {
                            murmur_runtime::adapters::output::copy_text(text).is_ok()
                        })
                    },
                );
            }) {
                tx.settle();
                self.close_annotation_review();
            }
        }
    }

    pub(crate) fn open_development_prompt(
        &mut self,
        original: String,
        language: murmur_core::Language,
        tx: &mut rune::Tx,
    ) -> bool {
        self.load_development_prompt(
            original,
            language,
            tx,
            murmur_runtime::platform::macos::secure_input_enabled(),
        )
    }

    fn load_development_prompt(
        &mut self,
        original: String,
        language: murmur_core::Language,
        tx: &mut rune::Tx,
        secure: bool,
    ) -> bool {
        // Do not replace a draft that the user has been editing.
        if secure
            || self.private_editor_open()
            || !self.settings().onboarding_completed
            || original.trim().is_empty()
        {
            return false;
        }
        self.library.clear_chapters();
        self.close_imports();
        self.settings_ui.agent_setup.close();
        self.confirm = None;
        self.toasts.clear();
        tx.settle();
        self.development_prompt = Some(views::development_prompt::Draft::new(
            original,
            language,
            !self.main_window_focused,
        ));
        self.sync_meeting_edge();
        if let Some(handle) = self.handle() {
            handle.open();
        }
        true
    }

    pub(crate) fn development_prompt_field(&mut self, index: usize) -> &mut rune::TextEdit {
        // A late toolkit event after dismiss cannot re-create the draft.
        self.development_prompt
            .as_mut()
            .and_then(|draft| draft.fields.get_mut(index))
            .unwrap_or(&mut self.closed_prompt_edit)
    }

    pub(crate) fn close_development_prompt(&mut self) {
        if let Some(draft) = self.development_prompt.take() {
            self.closed_prompt_edit = Default::default();
            if draft.return_to_other_app
                && let Some(handle) = self.handle()
            {
                self.meeting_edge.set_focused(false);
                handle.hide();
            }
            self.sync_meeting_edge();
        }
    }

    pub(crate) fn copy_development_prompt(&mut self) {
        self.copy_development_prompt_with(
            murmur_runtime::platform::macos::secure_input_enabled,
            |body| murmur_runtime::adapters::output::copy_text(body).map_err(|_| ()),
        );
    }

    fn copy_development_prompt_with(
        &mut self,
        secure: impl FnOnce() -> bool,
        copy: impl FnOnce(&str) -> Result<(), ()>,
    ) {
        let Some(draft) = &mut self.development_prompt else {
            return;
        };
        // This explicit click is the only clipboard writer for the editor. No paste API is used.
        if secure() || copy(&draft.prompt()).is_err() {
            draft.copy_failed = true;
            return;
        }
        self.close_development_prompt();
        self.toast(self.t().common.copied);
    }

    pub(crate) fn close_quick_history(&mut self) {
        if !self.quick_history.open {
            return;
        }
        let hide = self.quick_history.return_to_other_app;
        self.quick_history.close();
        if hide && let Some(handle) = self.handle() {
            self.meeting_edge.set_focused(false);
            handle.hide();
        }
        self.sync_meeting_edge();
    }

    pub(crate) fn quick_history_focus(&mut self, focused: bool, tx: &mut rune::Tx) {
        self.main_window_focused = focused;
        if !focused {
            if self.annotation_review.is_some() {
                tx.settle();
                self.close_annotation_review();
            }
            if self.development_prompt.is_some() {
                tx.settle();
                self.close_development_prompt();
            }
            if self.quick_history.open {
                tx.settle();
                self.close_quick_history();
            }
        }
    }

    pub(crate) fn open_quick_history(&mut self, tx: &mut rune::Tx) {
        if self.quick_history.open || murmur_runtime::platform::macos::secure_input_enabled() {
            return;
        }
        self.load_quick_history(tx);
    }

    fn load_quick_history(&mut self, tx: &mut rune::Tx) {
        let Some(services) = self.services.clone() else {
            return;
        };
        let settings = services.settings();
        use murmur_core::session::PillView;
        if self.private_editor_open()
            || !settings.quick_history_enabled
            || !settings.onboarding_completed
            || !matches!(
                services.pill_state().view,
                PillView::Hidden | PillView::Notice { .. }
            )
        {
            return;
        }
        // Retire the entire previous surface (including exiting transcript text)
        // in this transaction, before opening the unrelated history picker.
        tx.settle();
        self.library.clear_chapters();
        self.close_imports();
        self.settings_ui.agent_setup.close();
        self.confirm = None;
        self.toasts.clear();
        self.quick_history.begin();
        self.quick_history.return_to_other_app = !self.main_window_focused;
        self.sync_meeting_edge();
        if let Some(handle) = self.handle() {
            handle.open();
            handle.update(|_, tx| tx.focus("quick-history-search", true));
            let closed = self.quick_history.closed.clone();
            // Secure Input and age-based retention can change while the picker sits idle.
            task::spawn(async move {
                while !closed.load(std::sync::atomic::Ordering::Acquire) {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    let closed = closed.clone();
                    handle.update_if(move |main, tx| {
                        !closed.load(std::sync::atomic::Ordering::Acquire)
                            && main.reconcile_quick_history_tx(tx)
                    });
                }
            });
        }
        self.read_quick_history();
    }

    pub(crate) fn quick_history_allowed(&self) -> bool {
        self.settings.quick_history_enabled
            && self.settings.onboarding_completed
            && self.services.as_ref().is_some_and(|s| {
                let settings = s.settings();
                settings.quick_history_enabled
                    && settings.onboarding_completed
                    && self.settings.history_retention == settings.history_retention
                    && matches!(
                        s.pill_state().view,
                        murmur_core::session::PillView::Hidden
                            | murmur_core::session::PillView::Notice { .. }
                    )
            })
            && !macos::secure_input_enabled()
    }

    pub(crate) fn quick_history_rows_current(&self) -> bool {
        self.services.as_ref().is_some_and(|services| {
            self.quick_history.current_rows(
                services.store().dictation_removal(),
                self.quick_history
                    .cutoff(services.settings().history_retention),
            )
        })
    }

    pub(crate) fn reconcile_quick_history_tx(&mut self, tx: &mut rune::Tx) -> bool {
        if !self.quick_history.open
            || (self.quick_history_allowed() && self.quick_history_rows_current())
        {
            return false;
        }
        tx.settle();
        self.reconcile_quick_history();
        true
    }

    fn reconcile_quick_history(&mut self) {
        if !self.quick_history.open {
            return;
        }
        if !self.quick_history_allowed() {
            self.close_quick_history();
        } else if !self.quick_history_rows_current() {
            self.quick_history.invalidate();
            self.read_quick_history();
        }
    }

    pub(crate) fn read_quick_history(&mut self) {
        if !self.quick_history.open || self.quick_history.reading.is_some() {
            return;
        }
        if !self.quick_history_allowed() {
            self.close_quick_history();
            return;
        }
        let Some(services) = self.services.clone() else {
            return;
        };
        let ticket = self.quick_history.ticket;
        self.quick_history.reading = Some(ticket);
        let cutoff = self
            .quick_history
            .cutoff(services.settings().history_retention);
        let cursor = self.quick_history.cursor();
        let query = self.quick_history.query.text.trim().to_owned();
        self.run(
            move || {
                services
                    .store()
                    .quick_history_page(cutoff, &query, cursor.as_ref())
                    .map_err(|_| ())
            },
            move |main, result| {
                main.quick_history.complete(ticket, result);
                if !main.quick_history.open {
                    return;
                }
                if main.quick_history.ticket != ticket {
                    // Coalesce typing: at most one database read and one latest request.
                    main.read_quick_history();
                } else {
                    main.reconcile_quick_history();
                }
            },
        );
    }

    pub(crate) fn copy_from_quick_history(
        &mut self,
        id: String,
        version: views::quick_history::Version,
    ) {
        if !self.quick_history.open
            || self.quick_history.pending
            || self.quick_history.selected_id() != Some(id.as_str())
            || self.quick_history.version != version
            || !self.quick_history_allowed()
            || !self.quick_history_rows_current()
        {
            self.reconcile_quick_history();
            return;
        }
        let Some(services) = self.services.clone() else {
            return;
        };
        let ticket = self.quick_history.ticket;
        let superseded = self.quick_history.superseded.clone();
        let epoch = services.store().dictation_removal();
        let days = self.quick_history.days;
        self.quick_history.pending = true;
        self.run(
            move || {
                copy_saved_quick_history(
                    &services,
                    &id,
                    version,
                    days,
                    || {
                        superseded.load(std::sync::atomic::Ordering::Acquire)
                            || services.store().dictation_removal() != epoch
                            || macos::secure_input_enabled()
                    },
                    |body| murmur_runtime::adapters::output::copy_text(body).map_err(|_| ()),
                )
            },
            move |main, result| {
                if !main.quick_history.open || main.quick_history.ticket != ticket {
                    return;
                }
                main.quick_history.pending = false;
                if result.is_ok() {
                    main.close_quick_history();
                    main.toast(main.t().common.copied);
                } else {
                    main.quick_history.copy_failed = true;
                }
            },
        );
    }

    /// Raw/delivered History text and the active meeting memo share the same write order
    /// as History formatting. An annotation modal invalidates pending work, including its toast.
    fn prepare_plain_copy(&self, body: &str) -> Option<PlainCopy> {
        (!self.private_editor_open()).then(|| PlainCopy {
            permit: self.history.reformat.copy_permit(),
            body: body.to_owned(),
        })
    }

    fn finish_plain_copy(
        &mut self,
        receipt: &crate::views::history::reformat::CopyPermit,
        ok: Option<bool>,
    ) {
        if !receipt.current() || self.private_editor_open() {
            return;
        }
        match ok {
            Some(true) => self.toast(self.t().common.copied),
            Some(false) => self.toast(self.t().history_reformat().clipboard),
            None => {}
        }
    }

    pub fn copy(&mut self, body: &str) {
        let Some(job) = self.prepare_plain_copy(body) else {
            return;
        };
        let receipt = job.permit.clone();
        self.run(
            move || {
                job.write(macos::secure_input_enabled, |value| {
                    murmur_runtime::adapters::output::copy_text(value).is_ok()
                })
            },
            move |main, result| main.finish_plain_copy(&receipt, result),
        );
    }

    /// Re-reads the permissions, after the user granted one in System Settings.
    pub fn refresh_permissions(&mut self) {
        self.refresh();
    }

    /// The Meetings coordinator, when the shell installed one.
    pub fn meetings(&self) -> Option<&Arc<murmur_runtime::meetings::Meetings>> {
        self.services.as_ref()?.meetings()
    }

    /// Re-reads only the Meetings screen: the snapshot is memory, the turns are one short query.
    /// Called at most a few times a second by `RuneHost::meetings_changed`.
    pub fn meetings_changed(&mut self) {
        if let Some(id) = self.meetings().and_then(|meetings| meetings.recording_id()) {
            self.active_meeting.begin(id);
        }
        self.sync_meeting_edge();
        let Some(services) = self.services.clone() else {
            return;
        };
        let Some(handle) = self.handle() else {
            self.apply_meetings(views::meeting_view(&services));
            return;
        };
        let _job = task::spawn_blocking(move || {
            let view = views::meeting_view(&services);
            handle.update(move |main: &mut Main, tx| {
                main.apply_meetings(view);
                main.scroll_to_search_match(tx);
            });
        });
    }

    /// Takes a Meetings view the runtime just produced.
    pub fn apply_meetings(&mut self, view: Option<views::MeetingView>) {
        if self.pending_meeting_removal {
            return;
        }
        let epoch = self.meetings().map(|m| m.content_epoch());
        if view
            .as_ref()
            .is_some_and(|view| !self.meeting_view_is_current(view))
        {
            if self
                .snapshot
                .as_ref()
                .and_then(|s| s.meetings.as_ref())
                .is_some_and(|old| !self.meeting_view_is_current(old))
            {
                if let Some(snapshot) = self.snapshot.as_mut() {
                    snapshot.meetings = None;
                }
                if self.library.needs_refresh(epoch) {
                    self.search_meetings();
                }
            }
            return;
        }
        let notice = view.as_ref().and_then(|view| view.snapshot.notice);
        // A live meter tick never reruns a transcript query. A changed library does.
        let refresh_search = self.library.active()
            && self
                .snapshot
                .as_ref()
                .and_then(|s| s.meetings.as_ref())
                .map(|v| &v.snapshot.records)
                != view.as_ref().map(|v| &v.snapshot.records);
        match &mut self.snapshot {
            Some(snapshot) => snapshot.meetings = view,
            // No snapshot yet: read everything, which builds one.
            None => self.refresh(),
        }
        if refresh_search || self.library.needs_refresh(epoch) {
            self.search_meetings();
        }
        // A new notice becomes a toast once; the runtime drops it so the next push is silent.
        if let Some(notice) = notice
            && self
                .meetings()
                .is_some_and(|meetings| meetings.take_notice_if(notice))
        {
            let sentence = self.strings.meeting_notice(notice);
            self.toast(sentence);
        }
        // A sidebar row that disappeared under the selection returns to Home.
        self.keep_tab_reachable();
        self.sync_imports();
    }

    /// Whether the Meetings row belongs in the sidebar: the experiment is on.
    pub fn shows_meetings_tab(&self) -> bool {
        self.settings.meetings_enabled
    }

    /// Returns to Home when the open screen is no longer in the sidebar.
    pub fn keep_tab_reachable(&mut self) {
        if self.tab() == Tab::Meetings && !self.shows_meetings_tab() {
            self.library.clear_chapters();
            self.meeting_records_hidden = false;
            self.close_imports();
            self.tab = Tab::Home;
        }
    }

    /// Open the existing notice, not Start. Apply the shield before requesting window
    /// activation; a later snapshot with a selected record must not reveal it.
    pub(crate) fn open_meeting_suggestion(&mut self, tx: &mut rune::Tx) {
        if self.settings.meeting_app_suggestions {
            self.open_private_meetings(tx);
        }
    }

    pub(crate) fn meeting_window_focus(&mut self, focused: bool, _: &mut rune::Tx) {
        self.meeting_edge.set_focused(focused);
        self.sync_meeting_edge();
    }

    fn showing_meetings(&self) -> bool {
        self.tab() == Tab::Meetings && !self.private_editor_open()
    }

    fn sync_meeting_edge(&mut self) {
        let live = self
            .settings
            .meetings_enabled
            .then(|| self.meetings().and_then(|m| m.recording_controls()))
            .flatten();
        let handle = self.handle();
        let meetings_tab = self.showing_meetings();
        self.meeting_edge
            .sync(handle, live, meetings_tab, self.strings);
    }

    pub(crate) fn edge_meeting_action(
        &mut self,
        stamp: ControlStamp,
        cmd: EdgeCommand,
        tx: &mut rune::Tx,
    ) {
        if !self.settings.meetings_enabled || !self.meeting_edge.showing(stamp) {
            return;
        }
        let Some(meetings) = self.meetings().cloned() else {
            return;
        };
        let Some(live) = meetings.recording_controls() else {
            return;
        };
        if live.stamp != stamp || !cmd.available(live) {
            return;
        }
        match cmd {
            EdgeCommand::Open => self.open_live_meeting(stamp.generation, tx),
            EdgeCommand::MuteMic => {
                meetings.set_edge_mic_muted(stamp, true);
            }
            EdgeCommand::Pause => {
                meetings.set_edge_paused(stamp, true);
            }
            EdgeCommand::Resume => self.open_edge_sheet(stamp, EdgeSheet::Both, tx),
            EdgeCommand::ResumeMic => self.open_edge_sheet(stamp, EdgeSheet::Mic, tx),
            EdgeCommand::Stop => self.open_edge_sheet(stamp, EdgeSheet::Stop, tx),
        }
    }

    fn open_edge_sheet(&mut self, stamp: ControlStamp, sheet: EdgeSheet, tx: &mut rune::Tx) {
        self.open_private_meetings(tx);
        match sheet {
            EdgeSheet::Both => self.ask_meeting_resume(ConfirmAction::ResumeEdgeMeeting(stamp)),
            EdgeSheet::Mic => {
                let s = self.t();
                self.ask(
                    Confirm {
                        key: "confirm-edge-mic-resume",
                        title: s.meetings.resume_mic.to_owned(),
                        body: s.meeting_edge_resume_mic_check(),
                        confirm_label: s.meetings.resume_mic.to_owned(),
                        cancel_label: s.common.cancel.to_owned(),
                        destructive: false,
                    },
                    ConfirmAction::ResumeEdgeMic(stamp),
                );
            }
            EdgeSheet::Stop => self.ask_meeting_stop(stamp.generation),
        }
    }

    pub(crate) fn open_live_meeting(
        &mut self,
        expected: murmur_core::meetings::Generation,
        tx: &mut rune::Tx,
    ) {
        use murmur_runtime::meetings::Activity;
        if matches!(self.meetings().and_then(|m| m.activity()),
            Some(Activity::Recording { generation, .. }) if expected == generation)
        {
            self.open_private_meetings(tx);
        }
    }

    /// A tray action can run during screen sharing, even with suggestions switched off.
    pub(crate) fn open_private_meetings(&mut self, tx: &mut rune::Tx) {
        self.close_imports();
        if !self.settings.meetings_enabled {
            return;
        }
        // The logical shield is not enough: Rune can retain a removed tag label, title
        // or transcript as an exiting visual for 240 ms. Cut the entire existing
        // transition, including already-exiting elements, before reopening the window.
        tx.settle();
        // A deliberate live-meeting return takes precedence over this transient picker.
        // Unlike Escape, this replaces the contents without hiding the window.
        self.quick_history.close();
        self.annotation_review = None;
        self.development_prompt = None;
        self.closed_prompt_edit = Default::default();
        self.dismiss();
        self.toasts.clear();
        self.set_tab(Tab::Meetings);
        self.meeting_records_hidden = true;
        self.library.clear();
        self.meetings_changed();
        if let Some(handle) = self.handle() {
            handle.open();
        }
    }

    /// Opening the screen or dismissing this sheet never opens a device.
    pub fn meetings_start(&mut self) {
        if self.meetings().is_some_and(|m| m.import_state().1.busy()) {
            return;
        }
        self.library.clear_private_forms();
        let strings = self.t();
        let overlay = Confirm {
            key: "confirm-start-meeting",
            title: strings.meetings.consent_title.to_owned(),
            body: strings.meetings.confirm_scope.to_owned(),
            confirm_label: strings.meetings.start.to_owned(),
            cancel_label: strings.common.cancel.to_owned(),
            destructive: false,
        };
        self.ask(overlay, ConfirmAction::StartMeeting);
    }

    /// Hiding is a window action only; keep the current capture and memo intact.
    pub(crate) fn hide_meeting_window(&mut self) {
        if let Some(handle) = self.handle() {
            self.meeting_edge.set_focused(false);
            self.sync_meeting_edge();
            handle.hide();
        }
    }

    pub(crate) fn confirm_meeting_resume(&mut self, id: &str, epoch: u64) {
        let Some(snapshot) = self.meetings().map(|m| m.snapshot()) else {
            return;
        };
        if snapshot.capture_id.as_deref() != Some(id)
            || snapshot.pause_epoch != epoch
            || snapshot.pause_mode != murmur_runtime::meetings::PauseMode::Paused
            || !snapshot.pause_ready
        {
            return;
        }
        self.ask_meeting_resume(ConfirmAction::ResumeMeeting(id.to_owned(), epoch));
    }

    fn ask_meeting_resume(&mut self, action: ConfirmAction) {
        let s = self.t();
        self.ask(
            Confirm {
                key: "confirm-resume-meeting",
                title: s.meetings.resume_all.to_owned(),
                body: s.meetings.resume_check.to_owned(),
                confirm_label: s.meetings.resume_all.to_owned(),
                cancel_label: s.common.cancel.to_owned(),
                destructive: false,
            },
            action,
        );
    }

    pub(crate) fn confirm_meeting_stop(&mut self, id: &str) {
        let Some(generation) = self
            .meetings()
            .and_then(|meetings| meetings.recording_generation_for(id))
        else {
            return;
        };
        self.ask_meeting_stop(generation);
    }

    fn ask_meeting_stop(&mut self, generation: murmur_core::meetings::Generation) {
        let s = self.t();
        self.ask(
            Confirm {
                key: "confirm-stop-meeting",
                title: s.meetings.active_end_title.to_owned(),
                body: s.meetings.active_end_body.to_owned(),
                confirm_label: s.meetings.stop.to_owned(),
                cancel_label: s.common.cancel.to_owned(),
                destructive: false,
            },
            ConfirmAction::StopMeeting(generation),
        );
    }

    /// Stops the live capture (or cancels a start that is still opening).
    pub fn meetings_stop(&mut self) {
        if let Some(meetings) = self.meetings() {
            meetings.stop();
        }
    }

    /// Cancels a transcription and keeps its audio for a retry.
    pub fn meetings_cancel(&mut self) {
        if let Some(meetings) = self.meetings() {
            meetings.cancel_processing();
        }
    }

    /// Asks the runtime which record to show. Details are read on the next refresh.
    pub fn meetings_select(&mut self, id: Option<String>) {
        self.library.clear_private_forms();
        if let Some(meetings) = self.meetings() {
            meetings.select(id);
            self.meetings_changed();
        }
    }

    /// Transcribes an interrupted record again from the audio it kept.
    pub fn meetings_retry(&mut self, id: String) {
        if let Some(meetings) = self.meetings() {
            meetings.retry(&id);
            self.meetings_changed();
        }
    }

    /// Deletes a record and its audio, after the sheet asked.
    pub fn meetings_delete(&mut self, id: String) {
        self.library.clear_private_forms();
        if let Some(meetings) = self.meetings() {
            let deleted = meetings.delete(&id);
            if deleted && self.active_meeting.belongs_to(&id) {
                self.active_meeting = Default::default();
            }
            // Results can include a recording older than the recent snapshot.
            if self.library.active() {
                self.search_meetings();
            }
            self.meetings_changed();
        }
    }

    /// Confirmed, irreversible text-only removal. Drop old details and private forms before
    /// dispatch, then fence any older full or partial refresh by the runtime content epoch.
    pub fn meetings_remove_turns(
        &mut self,
        id: String,
        revision: u32,
        ordinals: Vec<murmur_core::meetings::TurnId>,
    ) {
        if self.pending_meeting_removal
            || self.tab() != Tab::Meetings
            || self.meeting_records_hidden
            || self
                .snapshot()
                .and_then(|s| s.meetings.as_ref())
                .and_then(|v| v.detail.as_ref())
                .is_none_or(|d| d.summary.id != id || d.summary.content_revision != revision)
        {
            return;
        }
        let Some(meetings) = self.meetings().cloned() else {
            return;
        };
        self.pending_meeting_removal = true;
        let was_search = self.library.active();
        self.library.invalidate();
        if let Some(view) = self.snapshot.as_mut().and_then(|s| s.meetings.as_mut()) {
            view.detail = None;
        }
        self.run(
            move || {
                meetings
                    .remove_turns(&id, revision, &ordinals)
                    .unwrap_or(false)
            },
            move |main, removed| {
                main.pending_meeting_removal = false;
                main.meetings_changed();
                if was_search && main.tab() == Tab::Meetings && !main.meeting_records_hidden {
                    main.search_meetings();
                }
                let text = if removed {
                    main.t().meetings.remove_turns_done
                } else {
                    main.t().meetings.remove_turns_error
                };
                main.toast(text);
            },
        );
    }

    /// Publish a reviewed meeting output only if its transcript revision is still current.
    pub fn meetings_copy_body(&mut self, id: String, revision: u32, body: String) {
        if self.pending_meeting_removal {
            return;
        }
        let Some(meetings) = self.meetings().cloned() else {
            return;
        };
        self.run(
            move || meetings.copy_at_revision(&id, revision, &body),
            |main, result| match result {
                Ok(()) => main.toast(main.t().common.copied),
                Err(_) => main.toast(main.t().meetings.export_missing),
            },
        );
    }

    /// Copies the exact displayed transcript revision as Markdown.
    pub fn meetings_copy(&mut self, id: String, revision: u32) {
        if self.pending_meeting_removal {
            return;
        }
        let Some(meetings) = self.meetings().cloned() else {
            return;
        };
        let japanese = self.strings.locale.tight();
        self.run(
            move || {
                let body = meetings.markdown(&id, japanese)?;
                meetings.copy_at_revision(&id, revision, &body)
            },
            |main, result| match result {
                Ok(()) => main.toast(main.t().common.copied),
                Err(_) => main.toast(main.t().meetings.export_missing),
            },
        );
    }

    /// Turns the Meetings experiment on, or asks before turning it off while it is working: the
    /// sheet names what happens to the audio that is already captured.
    pub fn toggle_meetings(&mut self) {
        if !self.settings.meetings_enabled {
            self.save(|settings| settings.meetings_enabled = true);
            return;
        }
        let working = self
            .meetings()
            .map(|meetings| {
                let snapshot = meetings.snapshot();
                snapshot.state.is_live()
                    || snapshot.state == murmur_core::meetings::State::Processing
            })
            .unwrap_or(false);
        if !working {
            self.save(|settings| settings.meetings_enabled = false);
            return;
        }
        let overlay = Confirm {
            key: "confirm-disable-meetings",
            title: self.t().meetings.disable_title.to_owned(),
            body: self.t().meetings.disable_body.to_owned(),
            confirm_label: self.t().meetings.disable_confirm.to_owned(),
            cancel_label: self.t().common.cancel.to_owned(),
            destructive: true,
        };
        self.ask(overlay, ConfirmAction::DisableMeetings);
    }

    /// Opens the System Settings pane of one permission and polls briefly for the grant.
    pub fn open_pane(&mut self, pane: PrivacyPane) {
        macos::open_privacy_pane(pane);
        self.watch_permissions();
    }

    /// Asks macOS for the microphone; the system prompt shows on the first ask. If macOS refuses
    /// to show the prompt (still `NotDetermined`, common for unsigned/accessory dev runs), opens
    /// the Microphone privacy pane so the user is never stuck.
    pub fn request_microphone(&mut self) {
        let Some(handle) = self.handle() else {
            // A headless window cannot show the prompt; the read still reports the state.
            self.refresh();
            return;
        };
        task::spawn(async move {
            let answer = macos::request_microphone().await;
            tracing::info!(?answer, "microphone permission answered");
            if answer == macos::Permission::NotDetermined {
                macos::open_privacy_pane(PrivacyPane::Microphone);
            }
            handle.update(move |main: &mut Main, _tx| {
                main.refresh();
                if answer != macos::Permission::Granted {
                    main.watch_permissions();
                }
            });
        });
    }

    /// Shows the Accessibility prompt, which also registers Murmur in the list.
    pub fn request_accessibility(&mut self) {
        macos::request_accessibility();
        self.refresh();
        self.watch_permissions();
    }

    /// Asks macOS for Screen Recording, for the annotations experiment.
    pub fn request_screen_recording(&mut self) {
        macos::request_screen_recording();
        self.refresh();
        self.watch_permissions();
    }

    /// Re-reads permissions once a second for up to 30 s (G5) after opening a privacy pane, so a
    /// grant in System Settings unlocks the Next button as soon as the user flips the switch.
    fn watch_permissions(&self) {
        let Some(handle) = self.handle() else {
            return;
        };
        task::spawn(async move {
            let mut last = (
                macos::microphone_permission(),
                macos::accessibility_trusted(),
                macos::screen_recording_granted(),
            );
            for _ in 0..30 {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let now = (
                    macos::microphone_permission(),
                    macos::accessibility_trusted(),
                    macos::screen_recording_granted(),
                );
                if now != last {
                    last = now;
                    handle.update(|main: &mut Main, _tx| main.refresh());
                }
            }
        });
    }

    /// Transcribes a failed or recovered row again from its audio file.
    pub fn retry_row(&mut self, id: String) {
        let (Some(services), Some(host)) = (self.services.clone(), self.host()) else {
            return;
        };
        self.history.retrying = Some(id.clone());
        self.history.retry_error = None;
        let handle = self.handle();
        task::spawn(async move {
            let outcome = murmur_runtime::history::retry(host, services, id.clone()).await;
            let Some(handle) = handle else {
                return;
            };
            handle.update(move |main: &mut Main, _tx| {
                main.history.retrying = None;
                match outcome {
                    Ok(_) => {
                        // The row's text and status changed: the page and the totals both move.
                        main.refresh();
                    }
                    Err(error) => {
                        let sentence = retry_error_text(&error, main.strings);
                        main.history.set_retry_error(sentence);
                    }
                }
            });
        });
    }

    /// Deletes one history row and the audio kept for it.
    pub fn delete_history(&mut self, id: String) {
        let Some(services) = self.services.clone() else {
            return;
        };
        let store = services.store().clone();
        self.run(
            move || {
                let audio = store.delete(&id).map_err(|error| error.to_string())?;
                // Off the UI thread: removing a file can wait on the disk.
                remove_audio(audio);
                Ok(())
            },
            |main: &mut Main, result: Result<(), String>| match result {
                Ok(()) => {
                    let sentence = main.strings.common.deleted;
                    main.toast(sentence);
                    main.refresh();
                }
                Err(error) => main.toast(error),
            },
        );
    }

    /// Empties the history.
    pub fn clear_history(&mut self) {
        let Some(services) = self.services.clone() else {
            return;
        };
        let store = services.store().clone();
        self.run(
            move || {
                let paths = store.delete_all().map_err(|error| error.to_string())?;
                // Off the UI thread: removing the files can wait on the disk.
                for path in paths {
                    remove_audio(Some(path));
                }
                Ok(())
            },
            |main: &mut Main, result: Result<(), String>| match result {
                Ok(()) => {
                    main.history.offset = 0;
                    main.refresh();
                }
                Err(error) => main.toast(error),
            },
        );
    }

    /// Zeroes the dictation totals. The history is kept.
    pub fn reset_stats(&mut self) {
        let Some(services) = self.services.clone() else {
            return;
        };
        let store = services.store().clone();
        self.run(
            move || store.reset_stats().map_err(|error| error.to_string()),
            |main: &mut Main, result: Result<(), String>| match result {
                Ok(()) => {
                    let sentence = main.strings.common.done;
                    main.toast(sentence);
                    main.refresh();
                }
                Err(error) => main.toast(error),
            },
        );
    }

    /// Starts a model download, pushing every progress tick into the window.
    pub fn download_model(&mut self, id: String) {
        let Some(services) = self.services.clone() else {
            return;
        };
        let Some(handle) = self.handle() else {
            // Without an event loop a download has nowhere to report to, and a test must never
            // touch the network.
            return;
        };
        // Lock the first-run route synchronously, before the downloader
        // emits progress. Do not expose a cancellable Models operation until
        // it has actually registered with the model store.
        if self.models.progress.contains_key(&id) || self.onboarding.queued_downloads.contains(&id)
        {
            return;
        }
        self.models.errors.remove(&id);
        if !self.settings.onboarding_completed {
            self.onboarding.queued_downloads.insert(id.clone());
        }
        let catalogue = services.models().clone();
        let progress = handle.clone();
        let finished = handle.clone();
        let progress_id = id.clone();
        let finish_id = id.clone();
        task::spawn(async move {
            let tick = move |tick| {
                let id = progress_id.clone();
                progress.update(move |main: &mut Main, _tx| {
                    main.models.set_progress(&id, Some(tick));
                });
            };
            let outcome = if finish_id == murmur_core::settings::HAAS_V15_COREML_ID {
                services.download_haas(tick).await
            } else {
                catalogue.download(&finish_id, tick).await
            };
            if outcome.is_ok()
                && services.settings().haas_v15.dictation_enabled
                && services.settings().language == murmur_core::Language::Ja
                && matches!(
                    finish_id.as_str(),
                    murmur_core::settings::HAAS_V15_COREML_ID | murmur_core::catalog::VAD_MODEL
                )
            {
                let prepare = services.clone();
                let _job = task::spawn_blocking(move || prepare.prepare_haas_dictation());
            }
            let failure = outcome.as_ref().err().and_then(|error| {
                use murmur_runtime::adapters::models::ModelError;
                (!matches!(
                    error,
                    ModelError::Cancelled | ModelError::AlreadyDownloading
                ))
                .then(|| error.to_string())
            });
            finished.update(move |main: &mut Main, _tx| {
                main.onboarding.queued_downloads.remove(&finish_id);
                main.models.set_progress(&finish_id, None);
                if let Some(failure) = failure {
                    let sentence = main.download_error(&failure);
                    main.models.errors.insert(finish_id, sentence);
                }
                main.refresh();
            });
        });
    }

    /// Asks a running download to stop.
    pub fn cancel_download(&mut self, id: String) {
        if let Some(services) = &self.services {
            services.models().cancel(&id);
        }
        self.refresh();
    }

    /// Deletes a model from this Mac, stopping the inference thread if it is loaded.
    pub fn delete_model(&mut self, id: String) {
        let Some(services) = self.services.clone() else {
            return;
        };
        if services.inference().loaded_model() == Some(id.as_str()) {
            services.inference().unload();
        }
        let is_refine = murmur_core::catalog::find(&id)
            .is_some_and(|entry| entry.role == murmur_core::catalog::Role::Refinement);
        let refiner = services.refiner().clone();
        let catalogue = services.models().clone();
        self.run(
            move || {
                if is_refine {
                    refiner.stop_all();
                }
                catalogue.delete(&id).map_err(|error| error.to_string())
            },
            |main: &mut Main, result: Result<(), String>| match result {
                Ok(()) => {
                    let sentence = main.strings.common.deleted;
                    main.toast(sentence);
                    main.refresh();
                }
                Err(error) => main.toast(error),
            },
        );
    }

    /// The sentence for a model download that failed, worded by what went wrong.
    pub fn download_error(&self, message: &str) -> String {
        let lower = message.to_ascii_lowercase();
        let offline = [
            "offline",
            "network",
            "connection",
            "dns",
            "resolve",
            "timed out",
            "timeout",
        ]
        .iter()
        .any(|needle| lower.contains(needle));
        if offline {
            return self.strings.models.error_offline.to_owned();
        }
        let disk = ["disk", "space", "enospc"]
            .iter()
            .any(|needle| lower.contains(needle));
        if disk {
            return self.strings.models.error_disk.to_owned();
        }
        format!("{} {message}", self.strings.models.error_generic)
    }

    /// A pack is visible as saved (and undoable) only after the constrained write succeeds.
    pub(crate) fn write_reviewed_dictionary(
        &mut self,
        expected: Vec<DictionaryEntry>,
        next: Vec<DictionaryEntry>,
        done: impl FnOnce(&mut Main, bool) + Send + 'static,
    ) {
        let (Some(services), Some(host)) = (self.services.clone(), self.host()) else {
            done(self, false);
            return;
        };
        self.run_settings(
            move || {
                let result = settings_apply::replace_dictionary(&*host, &services, &expected, next);
                (services, result)
            },
            move |main, (services, result)| {
                // Update only the dictionary; do not overwrite unrelated pending controls.
                main.settings
                    .dictionary
                    .clone_from(&services.settings().dictionary);
                if let Err(error) = &result {
                    main.toast(apply_error_text(error, main.t()));
                }
                done(main, result.is_ok());
            },
        );
    }

    /// Export only the exact authorized, committed dictionary, not the cached UI settings.
    pub(crate) fn export_reviewed_dictionary(
        &mut self,
        expected: Vec<DictionaryEntry>,
        path: std::path::PathBuf,
        done: impl FnOnce(&mut Main, Result<(), murmur_core::dictionary_pack::Error>) + Send + 'static,
    ) {
        let Some(services) = self.services.clone() else {
            done(self, Err(murmur_core::dictionary_pack::Error::File));
            return;
        };
        self.run(
            move || {
                let result =
                    settings_apply::export_reviewed_dictionary(&services, &expected, &path);
                (services, result)
            },
            move |main, (services, result)| {
                if result == Err(murmur_core::dictionary_pack::Error::Changed) {
                    // Refresh just the dictionary. Do not roll back unrelated pending UI settings.
                    main.settings
                        .dictionary
                        .clone_from(&services.settings().dictionary);
                }
                done(main, result);
            },
        );
    }

    /// Deletes one dictionary entry and saves the list.
    pub fn delete_dictionary(&mut self, id: String) {
        let remaining: Vec<_> = self
            .settings
            .dictionary
            .iter()
            .filter(|entry| entry.id != id)
            .cloned()
            .collect();
        self.save(move |settings| settings.dictionary = remaining);
        let sentence = self.strings.common.deleted;
        self.toast(sentence);
    }

    /// Asks the update endpoint now, on the runtime's blocking pool: the About row's button and
    /// the tray's "Check for updates". Nothing is checked twice at once.
    pub fn check_updates(&mut self) {
        if self.updates.busy() {
            return;
        }
        self.updates.begin_check();
        self.run(
            updater::check_now,
            |main: &mut Main, result: Result<Option<updater::Release>, updater::UpdateError>| {
                match result {
                    Ok(found) => main.updates.checked(found),
                    Err(error) => main.updates.check_failed(error),
                }
            },
        );
    }

    /// A background check found a release: the banner offers it without a round trip.
    pub fn offer_update(&mut self, release: updater::Release) {
        self.updates.offer(release);
    }

    /// Puts the banner away until the next check finds something.
    pub fn dismiss_update(&mut self, rendered: u64) {
        if matches!(self.updates.status, updater::Status::Ready(_)) {
            self.updates
                .cancel_preparation(rendered, updater::cancel_prepared);
        } else {
            self.updates.dismiss(rendered);
        }
    }

    /// Downloads, verifies and installs the release on offer, then quits into the new build. The
    /// workflow is `useUpdates().install` in `src/app/updates.tsx`.
    pub fn install_update(&mut self, rendered: u64) {
        // A download may take minutes. Refuse to start in the middle of audio work,
        // and never exit from its completion callback even if that work started meanwhile.
        if self.updates.revision() != rendered || self.updates.busy() {
            return;
        }
        if self.services.as_ref().is_none_or(|app| {
            !matches!(
                app.pill_state().view,
                murmur_core::session::PillView::Hidden
                    | murmur_core::session::PillView::Notice { .. }
            ) || app.mic_lease().current().is_some()
                || app
                    .meetings()
                    .is_some_and(|meetings| meetings.audio_work_active())
        }) || self.haas_enrollment_busy
        {
            self.toast(self.t().settings.update_audio_busy);
            return;
        }
        let Some((attempt, release)) = self.updates.begin_install(rendered) else {
            return;
        };
        let handle = self.handle();
        self.run(
            move || {
                updater::install_now(&release, move |stage| {
                    if let Some(handle) = &handle {
                        handle.update(move |main: &mut Main, _tx| {
                            main.updates.advance(attempt, stage)
                        });
                    }
                })
            },
            move |main: &mut Main, result: Result<std::path::PathBuf, updater::UpdateError>| {
                match result {
                    // The app may now be recording. Only deliberate Quit can commit the
                    // staged artifact after all old helpers have finished using this bundle.
                    Ok(bundle) => {
                        tracing::info!(bundle = %bundle.display(), "the update was prepared");
                        main.updates.prepared(attempt);
                    }
                    Err(error) => main.updates.install_failed(attempt, error),
                }
            },
        );
    }
}

/// Removes a history row's audio file, ignoring a file that is already gone.
fn remove_audio(path: Option<String>) {
    let Some(path) = path else {
        return;
    };
    if let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "could not delete an audio file");
    }
}

/// The sentence for a settings refusal.
fn apply_error_text(error: &ApplyError, t: &Strings) -> String {
    let head = match error {
        ApplyError::Invalid(_) => t.settings.apply_invalid,
        ApplyError::RecipeChanged => return t.rules().changed.to_owned(),
        ApplyError::DictionaryChanged => return t.dictionary.pack_changed.to_owned(),
        ApplyError::Hotkey(_) => t.settings.apply_hotkey,
        ApplyError::Autostart(_) => t.settings.apply_autostart,
        ApplyError::Save(_) => t.settings.apply_save,
    };
    format!("{head}: {error}")
}

/// The sentence for a retry refusal.
fn retry_error_text(error: &murmur_runtime::history::RetryError, t: &Strings) -> String {
    use murmur_runtime::history::RetryError;
    match error {
        RetryError::NotFound => t.history.retry_not_found.to_owned(),
        RetryError::AudioMissing => t.history.retry_audio_missing.to_owned(),
        RetryError::ModelMissing => t.history.retry_model_missing.to_owned(),
        RetryError::NoSpeech => t.history.retry_no_speech.to_owned(),
        RetryError::Failed(message) => format!("{}: {message}", t.history.retry_failed),
    }
}

/// The window's view.
pub fn view(main: &Main, _cx: &mut Cx<Main>) -> El {
    let t = main.tokens();
    let mut root = col()
        .key("window")
        .on_key_preview(settings::search::shortcut)
        .w_full()
        .h_full()
        .fill(t.page())
        // Drag strip across the overlay titlebar area (macOS traffic lights sit at the top-left).
        .child(
            el().key("titlebar-drag")
                .w_full()
                .h(30.0)
                .absolute(0.0, 0.0)
                .window_drag()
                .a11y_hidden(),
        );
    if !main.is_attached() {
        return root.padding(28.0).gap(space::S2).child(
            text("The runtime is not attached.")
                .key("unstarted")
                .font(type_::LEAD)
                .color(t.ink2),
        );
    }
    if let Some(draft) = &main.annotation_review {
        return if main.annotation_review_current() {
            root.child(views::annotation_review::view(main, t, draft))
        } else {
            root
        };
    }
    if let Some(draft) = &main.development_prompt {
        return root.child(views::development_prompt::view(main, t, draft));
    }
    if main.quick_history.open {
        return root.child(views::quick_history::view(main, t));
    }
    if !main.settings().onboarding_completed {
        root = root.child(onboarding::view(main, t));
    } else {
        root = root.child(shell(main, t));
    }
    if !main.toasts().is_empty() {
        root = root.child(ui::toasts(t, main.toasts()));
    }
    if let Some(confirm) = main.confirm() {
        let action = confirm.action.clone();
        let overlay = confirm.overlay.clone();
        root = root.child(ui::sheet(
            t,
            &overlay,
            move |main: &mut Main| confirm_action(main, action.clone()),
            |main: &mut Main| main.dismiss(),
        ));
    }
    root
}

/// Copy exactly the requested version of a still-retained dictation, never the preview text.
fn copy_saved_quick_history(
    services: &App,
    id: &str,
    version: views::quick_history::Version,
    days: Option<u32>,
    secure_input: impl Fn() -> bool,
    copy: impl FnOnce(&str) -> Result<(), ()>,
) -> Result<(), ()> {
    use views::quick_history::{date_cutoff, version_text};
    services
        .store()
        .try_quick_publish(|| {
            if secure_input() {
                return Err(());
            }
            let item = services.store().get(id).map_err(|_| ())?.ok_or(())?;
            let body = version_text(&item, version).ok_or(())?;
            let settings = services.settings();
            if !settings.quick_history_enabled
                || !settings.onboarding_completed
                || !matches!(
                    services.pill_state().view,
                    murmur_core::session::PillView::Hidden
                        | murmur_core::session::PillView::Notice { .. }
                )
                || item.created_at_ms < date_cutoff(settings.history_retention, days)
                || item.status != murmur_runtime::adapters::store::TranscriptStatus::Ok
                || secure_input()
            {
                return Err(());
            }
            copy(body)
        })
        .map_err(|_| ())?
}

/// Runs a confirmed action.
fn confirm_action(main: &mut Main, action: ConfirmAction) {
    // A late click from a cancelled/import-delete sheet must neither perform
    // the destructive action nor dismiss a newer sheet for the same record.
    if matches!(action, ConfirmAction::DeleteImport(..))
        && !main
            .confirm
            .as_ref()
            .is_some_and(|request| request.action == action)
    {
        return;
    }
    let clip = matches!(action, ConfirmAction::EnrollHaasVoice)
        .then(|| main.pending_haas_clip.take())
        .flatten();
    main.dismiss();
    match action {
        ConfirmAction::DeleteHistory(id) => main.delete_history(id),
        ConfirmAction::ClearHistory => main.clear_history(),
        ConfirmAction::DeleteDictionary(id) => main.delete_dictionary(id),
        ConfirmAction::DeleteModel(id) => main.delete_model(id),
        ConfirmAction::ResetStats => main.reset_stats(),
        ConfirmAction::SetOnboarding(done) => main.save(move |settings| {
            settings.onboarding_completed = done;
        }),
        ConfirmAction::StartMeeting => {
            if let Some(meetings) = main.meetings() {
                meetings.start();
            }
        }
        ConfirmAction::StopMeeting(generation) => {
            if let Some(meetings) = main.meetings() {
                meetings.stop_recording(generation);
            }
        }
        ConfirmAction::ResumeEdgeMic(stamp) | ConfirmAction::ResumeEdgeMeeting(stamp) => {
            let accepted = main.meetings().is_some_and(|m| {
                if matches!(action, ConfirmAction::ResumeEdgeMic(_)) {
                    m.set_edge_mic_muted(stamp, false)
                } else {
                    m.set_edge_paused(stamp, false)
                }
            });
            if !accepted {
                // A different capture, an intervening transition or a dictation
                // lease may invalidate consent while the sheet is on screen.
                main.meetings_changed();
                main.toast(main.t().meeting_edge_resume_refused());
            }
        }
        ConfirmAction::ResumeMeeting(id, epoch) => {
            if let Some(m) = main.meetings() {
                m.set_paused(&id, epoch, false);
            }
        }
        ConfirmAction::DeleteMeeting(id) => main.meetings_delete(id),
        ConfirmAction::DeleteImport(id, epoch, ticket, _nonce) => {
            main.delete_import_record(id, epoch, ticket)
        }
        ConfirmAction::RemoveMeetingTurns(id, rev, ids) => main.meetings_remove_turns(id, rev, ids),
        ConfirmAction::DisableMeetings => main.save(|settings| settings.meetings_enabled = false),
        ConfirmAction::EnrollHaasVoice => {
            if let Some(clip) = clip {
                main.enroll_haas_voice(clip);
            }
        }
        ConfirmAction::ForgetHaasVoice => main.forget_haas_voice(),
    }
}

/// The sidebar and the content pane.
fn shell(main: &Main, t: Tokens) -> El {
    row()
        .key("shell")
        .w_full()
        .h_full()
        .child(sidebar(main, t))
        .child(content(main, t))
}

/// Quiet navigation: focused destinations, grouped by what the user is trying to do.
fn sidebar(main: &Main, t: Tokens) -> El {
    let desktop = main.t().desktop();
    let mut column = col()
        .key("sidebar")
        .role("navigation")
        .label(desktop.navigation)
        .w(geometry::SIDEBAR_W)
        .h_full()
        .pt(40.0)
        .px(space::S2)
        .pb(space::S3)
        .gap(2.0)
        .child(
            row()
                .key("desktop-brand")
                .h(32.0)
                .px(space::S2)
                .items_center()
                .gap(space::S2)
                .child(
                    el().size(24.0, 24.0)
                        .radius(radius::SM)
                        .fill(t.accent_soft)
                        .center()
                        .child(ui::icon(ui::Icon::Mic, 13.0, t.accent))
                        .a11y_hidden(),
                )
                .child(text("Murmur").font(type_::BODY_STRONG).color(t.ink)),
        );
    for tab in Tab::visible(main.shows_meetings_tab()) {
        if let Some(group) = match tab {
            Tab::Home => Some(desktop.workspace),
            Tab::Dictionary => Some(desktop.library),
            Tab::Settings => Some(desktop.settings_group),
            _ => None,
        } {
            column = column.child(
                text(group)
                    .key(format!("desktop-nav-group-{}", tab.key()))
                    .font(type_::CAPTION)
                    .color(t.ink3)
                    .pt(space::S3)
                    .pb(space::S1)
                    .px(space::S2),
            );
        }
        let selected = main.tab() == tab;
        let (label, icon) = match tab {
            Tab::Home => (main.t().nav.home, ui::Icon::Home),
            Tab::History => (main.t().nav.history, ui::Icon::History),
            Tab::Meetings => (main.t().nav.meetings, ui::Icon::Mic),
            Tab::Dictionary => (main.t().nav.dictionary, ui::Icon::Dictionary),
            Tab::Models => (main.t().nav.models, ui::Icon::Models),
            Tab::Settings => (main.t().nav.settings, ui::Icon::Settings),
        };
        let mut item = row()
            .key(tab.key())
            .role("button")
            .label(label)
            .focusable(true)
            .w_full()
            .h(32.0)
            .px(space::S2)
            .items_center()
            .gap(space::S2)
            .radius(radius::SM)
            .hover(if selected { t.fill_active } else { t.fill })
            .press(t.fill_active)
            .on_press(move |main: &mut Main| main.set_tab(tab));
        if selected {
            item = item
                .current(rune::Current::Page)
                .fill(t.fill_hover)
                .border(1.0, t.hairline)
                .child(
                    el().key("nav-current-marker")
                        .size(2.0, 14.0)
                        .absolute(3.0, 9.0)
                        .radius(1.0)
                        .fill(t.accent)
                        .a11y_hidden(),
                );
        }
        column = column.child(
            item.child(ui::icon(
                icon,
                15.0,
                if selected { t.accent } else { t.ink3 },
            ))
            .child(
                text(label)
                    .key("label")
                    .font(if selected {
                        type_::BODY_STRONG
                    } else {
                        type_::BODY
                    })
                    .color(if selected { t.ink } else { t.ink2 })
                    .a11y_hidden(),
            ),
        );
    }
    column.child(el().grow(1.0)).child(
        row()
            .key("desktop-local")
            .items_center()
            .gap(space::S1)
            .px(space::S2)
            .child(
                text(desktop.local)
                    .font(type_::CAPTION)
                    .color(t.ink3)
                    .wrap(),
            ),
    )
}

/// The content canvas is brighter than navigation, with a single quiet outline.
fn content(main: &Main, t: Tokens) -> El {
    let screen = match main.tab() {
        Tab::Home => home::view(main, t),
        Tab::History => history::view(main, t),
        Tab::Meetings => meetings::view(main, t),
        Tab::Dictionary => dictionary::view(main, t),
        Tab::Models => models::view(main, t),
        Tab::Settings => settings::view(main, t),
    };
    let mut panel = col()
        .key("content")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .px(space::S6)
        .pt(space::S5)
        .pb(space::S5)
        .gap(space::S3)
        .fill(t.glass_top)
        .radius(radius::SM)
        .clip_rounded(radius::SM)
        .border(1.0, t.glass_edge);
    if let Some(banner) = banner_of(main) {
        let rendered = main.updates.revision();
        panel = panel.child(ui::update_banner(
            t,
            main.t(),
            &banner,
            |main: &mut Main| {
                // "What changed" opens the About tab, where the notes are.
                main.settings_ui.select_tab(settings::SettingsTab::About);
                main.set_tab(Tab::Settings);
            },
            move |main: &mut Main| main.install_update(rendered),
            move |main: &mut Main| main.dismiss_update(rendered),
        ));
    }
    col()
        .key("content-frame")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .pt(30.0)
        .pr(geometry::GAP)
        .pb(geometry::GAP)
        .child(panel.child(screen))
}

/// The banner's words, while there is a release to offer and the user has not put it away.
fn banner_of(main: &Main) -> Option<ui::Banner> {
    let info = main.updates.banner()?;
    let error = match &main.updates.status {
        updater::Status::Failed { error, .. } => Some(main.t().update_failed(error)),
        _ => None,
    };
    Some(ui::Banner {
        title: if matches!(main.updates.status, updater::Status::Ready(_)) {
            main.t().settings.update_quit_hint.to_owned()
        } else {
            main.updates
                .progress()
                .map(|stage| main.t().update_progress(stage))
                .unwrap_or_else(|| main.t().update_available(&info.version))
        },
        error,
        installing: main.updates.progress().is_some(),
        ready: matches!(main.updates.status, updater::Status::Ready(_)),
    })
}

/// The window's specification: a title, a size and a view. The shell attaches the services with
/// `App::init`, which is what `AppSpec::init` cannot do (it is a plain `fn`).
pub fn spec() -> rune::AppSpec<Main> {
    let mut spec = rune::AppSpec::new("Murmur", SIZE, Main::unstarted, view);
    spec.on_key = Some(settings::search::shortcut);
    spec
}

#[cfg(test)]
mod tests;
