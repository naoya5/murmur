//! The menu bar tray: the same menu the Tauri shell builds, on Rune's `rune::Tray`.
//!
//! `rune::Tray`'s menu is flat (it has actions, checkmarks and separators, no submenus), so the
//! recent transcriptions that the Tauri menu nests under "Recent" here follow a disabled header
//! line instead. Everything else matches the Tauri shell's tray: the recording toggle, the
//! language checkmarks, the last result, the cleanups' and translations' originals, and Quit.
//!
//! Previews are transcript text: they are shown in the menu and never logged (G7). The cleanup
//! original is offered only when it differs from what was delivered; a successful translation
//! always offers its Japanese, even when the two texts are equal (D4).

use std::sync::Arc;

use murmur_core::Language;
use murmur_core::meetings::Generation;
use murmur_core::refine::{RefineKind, RefineStatus};
use murmur_runtime::adapters::store;
use murmur_runtime::app::App;
use murmur_runtime::meetings::{Activity, Notice};
use rune::{Tray, TrayError, TrayIcon, TrayItem, TraySpec};

/// The monochrome waveform glyph, 44 px (22 points at 2x). macOS masks its alpha channel and
/// tints it for the light and dark menu bars, so it is shipped as a template image.
const ICON_PNG: &[u8] = include_bytes!("../assets/tray@2x.png");
/// The item's identity in the status bar.
const TRAY_ID: &str = "io.github.naoya5.murmur.tray";
const TOOLTIP: &str = "Murmur";
const PREVIEW_CHARS: usize = 40;

/// What the menu shows. Built from the settings and the history, then turned into items.
#[derive(Clone)]
pub struct TrayModel {
    /// A session is running: the toggle reads "Stop recording".
    pub recording: bool,
    /// A meeting is being captured or transcribed: the menu shows it with a Stop command.
    pub meeting: Option<Activity>,
    /// The dictation language the checkmarks follow.
    pub language: Language,
    /// The newest rows, already cut to their previews.
    pub recent: Vec<RecentItem>,
    /// The menu's language, from the UI language setting.
    pub ui_ja: bool,
}

/// One recent history row: its id, its text and, when it differs, the text before the model step.
#[derive(Clone)]
pub struct RecentItem {
    pub id: String,
    pub text: String,
    pub before: Option<(RefineKind, String)>,
}

/// What a menu pick means. The shell turns it into a controller message or a clipboard write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    OpenMain,
    ToggleRecording,
    /// Open the Meetings screen beside the menu.
    OpenMeetings,
    /// Stop the live meeting capture and transcribe it.
    StopMeeting(Generation),
    SetLanguage(Language),
    CopyLast,
    CopyRecent(String),
    /// Copy the text of a recent item before its model step.
    CopyRecentBefore(String),
    /// Bring the window forward on the About tab and ask the release endpoint.
    CheckUpdates,
    Quit,
}

const ID_OPEN: &str = "open";
const ID_TOGGLE: &str = "toggle";
const ID_MEETING_STATE: &str = "meeting-state";
const ID_MEETING_STOP: &str = "meeting-stop:";
const ID_MEETING_OPEN: &str = "meeting-open";
const ID_LANG: &str = "language";
const ID_LANG_JA: &str = "lang-ja";
const ID_LANG_EN: &str = "lang-en";
const ID_COPY_LAST: &str = "copy-last";
const ID_RECENT_HEADER: &str = "recent";
const ID_RECENT_PREFIX: &str = "recent:";
const ID_RECENT_BEFORE_PREFIX: &str = "recent-before:";
const ID_NO_HISTORY: &str = "no-history";
const ID_UPDATES: &str = "updates";
const ID_QUIT: &str = "quit";

/// The action a menu id stands for. `None` for the header and the empty-history line.
pub fn action_from_id(id: &str) -> Option<TrayAction> {
    match id {
        ID_OPEN => Some(TrayAction::OpenMain),
        ID_TOGGLE => Some(TrayAction::ToggleRecording),
        id if id.starts_with(ID_MEETING_STOP) => id
            .strip_prefix(ID_MEETING_STOP)?
            .parse()
            .ok()
            .map(|n| TrayAction::StopMeeting(Generation(n))),
        ID_MEETING_OPEN => Some(TrayAction::OpenMeetings),
        ID_LANG_JA => Some(TrayAction::SetLanguage(Language::Ja)),
        ID_LANG_EN => Some(TrayAction::SetLanguage(Language::En)),
        ID_COPY_LAST => Some(TrayAction::CopyLast),
        ID_UPDATES => Some(TrayAction::CheckUpdates),
        ID_QUIT => Some(TrayAction::Quit),
        other => other
            .strip_prefix(ID_RECENT_PREFIX)
            .map(|id| TrayAction::CopyRecent(id.to_owned()))
            .or_else(|| {
                other
                    .strip_prefix(ID_RECENT_BEFORE_PREFIX)
                    .map(|id| TrayAction::CopyRecentBefore(id.to_owned()))
            }),
    }
}

/// The menu's labels, English and Japanese, short.
struct Labels {
    open: &'static str,
    start: &'static str,
    stop: &'static str,
    language: &'static str,
    copy_last: &'static str,
    recent: &'static str,
    /// Prefix of the item that copies a translation's Japanese.
    before_translation: &'static str,
    /// Prefix of the item that copies the text before a cleanup.
    before_cleanup: &'static str,
    no_history: &'static str,
    updates: &'static str,
    quit: &'static str,
    /// The live meeting's state line, and its Stop command.
    meeting_opening: &'static str,
    meeting_recording: &'static str,
    meeting_processing: &'static str,
    meeting_stop: &'static str,
    meeting_open: &'static str,
}

fn labels(ui_ja: bool) -> Labels {
    if ui_ja {
        Labels {
            open: "Murmur を開く",
            start: "録音を開始",
            stop: "録音を停止",
            language: "言語",
            copy_last: "直前の文字起こしをコピー",
            recent: "最近の文字起こし",
            before_translation: "翻訳前",
            before_cleanup: "整形前",
            no_history: "履歴はありません",
            updates: "アップデートを確認",
            quit: "Murmur を終了",
            meeting_opening: "会議: 準備中",
            meeting_recording: "会議: 録音中",
            meeting_processing: "会議: 文字起こし中",
            meeting_stop: "会議を停止して文字起こし",
            meeting_open: "会議を開く",
        }
    } else {
        Labels {
            open: "Open Murmur",
            start: "Start recording",
            stop: "Stop recording",
            language: "Language",
            copy_last: "Copy last transcript",
            recent: "Recent",
            before_translation: "Before translation",
            before_cleanup: "Before cleanup",
            no_history: "No history yet",
            updates: "Check for updates",
            quit: "Quit Murmur",
            meeting_opening: "Meeting: opening",
            meeting_recording: "Meeting: recording",
            meeting_processing: "Meeting: transcribing",
            meeting_stop: "Stop meeting and transcribe",
            meeting_open: "Open Meetings",
        }
    }
}

/// The dictation language's own name: it never follows the UI language.
fn language_name(language: Language) -> &'static str {
    match language {
        Language::Ja => "日本語",
        Language::En => "English",
    }
}

/// One line, at most 40 characters, with an ellipsis when cut.
pub fn preview(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= PREVIEW_CHARS {
        return flat;
    }
    let cut: String = flat.chars().take(PREVIEW_CHARS - 1).collect();
    format!("{cut}…")
}

/// Avoid duplicate cleanup entries without changing successful-translation original access.
pub fn before_text(
    kind: Option<RefineKind>,
    status: Option<RefineStatus>,
    before: Option<String>,
    delivered: &str,
) -> Option<(RefineKind, String)> {
    match (kind, status, before) {
        (Some(RefineKind::Clean), _, Some(text)) if text != delivered => {
            Some((RefineKind::Clean, text))
        }
        (Some(RefineKind::Translate), Some(RefineStatus::Ok), Some(text)) => {
            Some((RefineKind::Translate, text))
        }
        _ => None,
    }
}

/// The menu, top to bottom. Rebuilt on every settings or history change; `rune::Tray::set_menu`
/// swaps it in place.
pub fn menu(model: &TrayModel) -> Vec<TrayItem> {
    let t = labels(model.ui_ja);
    // Meeting controls come first. The menu may be visible on a screen share: do not
    // populate it with previous dictations, or offer dictation while the mic is leased.
    let mut items = Vec::new();
    if let Some(meeting) = model.meeting {
        let strings = if model.ui_ja {
            &crate::i18n::JA
        } else {
            &crate::i18n::EN
        };
        let state = match meeting {
            Activity::Opening => t.meeting_opening,
            Activity::Recording { pause, .. } => match pause {
                murmur_runtime::meetings::PauseMode::Live => t.meeting_recording,
                murmur_runtime::meetings::PauseMode::Pausing => strings.meetings.pausing_all,
                murmur_runtime::meetings::PauseMode::Paused => strings.meetings.paused_all,
                murmur_runtime::meetings::PauseMode::Resuming => strings.meetings.resuming_all,
            },
            Activity::Stopping => strings.meetings.state_stopping,
            Activity::Processing => t.meeting_processing,
        };
        items.push(TrayItem::action(ID_MEETING_STATE, state).enabled(false));
        if let Activity::Recording {
            generation, lost, ..
        } = meeting
        {
            if let Some(source) = lost {
                items.push(
                    TrayItem::action(
                        "meeting-warning",
                        strings.meeting_notice(Notice::SourceLost(source)),
                    )
                    .enabled(false),
                );
            }
            items.push(TrayItem::action(
                format!("{ID_MEETING_STOP}{}", generation.0),
                t.meeting_stop,
            ));
        }
        items.push(TrayItem::action(ID_MEETING_OPEN, t.meeting_open));
        items.push(TrayItem::Separator);
        if meeting == Activity::Processing {
            items.push(TrayItem::action(
                ID_TOGGLE,
                if model.recording { t.stop } else { t.start },
            ));
        }
        items.push(TrayItem::action(ID_QUIT, t.quit));
        return items;
    }
    items.push(TrayItem::action(ID_OPEN, t.open));
    items.push(TrayItem::action(
        ID_TOGGLE,
        if model.recording { t.stop } else { t.start },
    ));
    items.push(TrayItem::Separator);
    let mut items = {
        let mut full = items;
        full.push(TrayItem::action(ID_LANG, t.language).enabled(false));
        full.push(
            TrayItem::action(ID_LANG_JA, language_name(Language::Ja))
                .checked(model.language == Language::Ja),
        );
        full.push(
            TrayItem::action(ID_LANG_EN, language_name(Language::En))
                .checked(model.language == Language::En),
        );
        full.push(TrayItem::Separator);
        full.push(TrayItem::action(ID_COPY_LAST, t.copy_last).enabled(!model.recent.is_empty()));
        full.push(TrayItem::action(ID_RECENT_HEADER, t.recent).enabled(false));
        full
    };
    if model.recent.is_empty() {
        items.push(TrayItem::action(ID_NO_HISTORY, t.no_history).enabled(false));
    } else {
        for item in &model.recent {
            items.push(TrayItem::action(
                format!("{ID_RECENT_PREFIX}{}", item.id),
                preview(&item.text),
            ));
            if let Some((kind, before)) = &item.before {
                let label = match kind {
                    RefineKind::Translate => t.before_translation,
                    RefineKind::Clean => t.before_cleanup,
                };
                items.push(TrayItem::action(
                    format!("{ID_RECENT_BEFORE_PREFIX}{}", item.id),
                    format!("{label}: {}", preview(before)),
                ));
            }
        }
    }
    items.push(TrayItem::Separator);
    items.push(TrayItem::action(ID_UPDATES, t.updates));
    items.push(TrayItem::action(ID_QUIT, t.quit));
    items
}

/// The menu model for the app as it is now: settings, the running session and the newest rows.
/// The history read is a database query, so `refresh` runs it on a blocking thread.
pub fn model(services: &App, ui_ja: bool) -> TrayModel {
    let meeting = services.meetings().and_then(|m| m.activity());
    model_for(services, ui_ja, meeting)
}

fn model_for(services: &App, ui_ja: bool, meeting: Option<Activity>) -> TrayModel {
    let settings = services.settings();
    let recent = if meeting.is_some() {
        Vec::new()
    } else {
        services
            .store()
            .list("", 5, 0)
            .map(|rows| {
                rows.into_iter()
                    .filter_map(|row: store::TranscriptRow| {
                        let text = row.text?;
                        let before = before_text(
                            row.refine_kind,
                            row.refine_status,
                            row.pre_refine_text,
                            &text,
                        );
                        Some(RecentItem {
                            id: row.id,
                            text,
                            before,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    TrayModel {
        recording: !matches!(
            services.pill_state().view,
            murmur_core::session::PillView::Hidden | murmur_core::session::PillView::Notice { .. }
        ),
        meeting,
        language: settings.language,
        recent,
        ui_ja,
    }
}

/// Adds the menu bar icon. macOS makes the item on the main thread and keeps it until the process
/// ends; dropping the returned `Tray` removes it again early.
pub fn install(
    model: &TrayModel,
    on_action: Arc<dyn Fn(TrayAction) + Send + Sync>,
) -> Result<Tray, TrayError> {
    let spec = TraySpec::new(TRAY_ID, TOOLTIP, icon())
        .tooltip(TOOLTIP)
        .menu(menu(model));
    let tray = Tray::new(spec, move |event| {
        // `TrayEvent` is `#[non_exhaustive]`: a click on the icon itself only focuses the menu, so
        // the primary click is left alone and menu picks carry the actions.
        if let rune::TrayEvent::Menu(id) = event
            && let Some(action) = action_from_id(&id)
        {
            on_action(action);
        }
    })?;
    tray.set_title(title(model.meeting));
    Ok(tray)
}

fn title(activity: Option<Activity>) -> String {
    match activity {
        Some(Activity::Recording {
            elapsed_secs,
            lost,
            pause,
            ..
        }) => {
            let mark = if lost.is_some() {
                "⚠︎"
            } else if pause != murmur_runtime::meetings::PauseMode::Live {
                "Ⅱ"
            } else {
                "●"
            };
            format!("{mark} {:02}:{:02}", elapsed_secs / 60, elapsed_secs % 60)
        }
        _ => String::new(),
    }
}

/// Meter ticks come at 8 Hz. Do not rebuild the native menu, query history or mutate
/// the title on every pulse. A session or source change still updates both immediately.
#[derive(Default)]
pub(crate) struct TrayUpdates {
    last: Option<Activity>,
    revision: u64,
}

#[derive(PartialEq, Debug)]
enum Update {
    Menu,
    Clock,
    None,
}

impl TrayUpdates {
    fn change(&mut self, next: Option<Activity>, force_menu: bool) -> Update {
        let last = std::mem::replace(&mut self.last, next);
        if !force_menu && next == last {
            return Update::None;
        }
        self.revision = self.revision.wrapping_add(1);
        if force_menu {
            return Update::Menu;
        }
        match (last, next) {
            (
                Some(Activity::Recording {
                    generation: a,
                    lost: left,
                    pause: pa,
                    ..
                }),
                Some(Activity::Recording {
                    generation: b,
                    lost: right,
                    pause: pb,
                    ..
                }),
            ) if a == b && left == right && pa == pb => Update::Clock,
            _ => Update::Menu,
        }
    }

    /// Only an idle menu ever needs to restore recent dictations. Fence its
    /// asynchronous read so an old query can never replace live meeting controls.
    pub(crate) fn can_restore_history(&self, revision: u64) -> bool {
        self.last.is_none() && revision == self.revision
    }

    pub(crate) fn refresh(&mut self, tray: &Tray, services: &App, force_menu: bool) -> Option<u64> {
        let next = services.meetings().and_then(|m| m.activity());
        match self.change(next, force_menu) {
            Update::None => return None,
            Update::Clock => {}
            Update::Menu if next.is_none() => {
                tray.set_title("");
                return Some(self.revision);
            }
            Update::Menu => {
                let ja = crate::pill::wants_japanese(services.settings().ui_language);
                tray.set_menu(menu(&model_for(services, ja, next)));
            }
        }
        tray.set_title(title(next));
        None
    }
}

/// The template image: straight (not premultiplied) RGBA, masked by macOS.
pub fn icon() -> TrayIcon {
    match decode_png(ICON_PNG) {
        Ok((width, height, rgba)) => TrayIcon::rgba(width, height, rgba).template(true),
        // A glyph that fails to decode still needs an icon: a small empty template draws nothing
        // rather than a wrong picture, and the menu keeps working.
        Err(error) => {
            tracing::warn!(%error, "the tray icon did not decode; using an empty icon");
            TrayIcon::rgba(1, 1, vec![0, 0, 0, 0]).template(true)
        }
    }
}

/// Why a tray glyph could not be turned into RGBA.
#[derive(Debug)]
pub enum IconError {
    /// The PNG itself was unreadable.
    Png(png::DecodingError),
    /// A pixel layout the decoder could not expand to 8-bit colour.
    Unsupported(png::ColorType),
}

impl std::fmt::Display for IconError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IconError::Png(error) => write!(f, "{error}"),
            IconError::Unsupported(kind) => write!(f, "unsupported PNG colour type {kind:?}"),
        }
    }
}

impl std::error::Error for IconError {}

/// Decodes a PNG to straight RGBA rows: `width x height x 4` bytes, as `TrayIcon::rgba` wants.
pub fn decode_png(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), IconError> {
    let mut decoder = png::Decoder::new(bytes);
    // The tray glyph is 8-bit RGBA; let the decoder expand palettes and low-bit greys anyway, so
    // a re-exported icon still decodes.
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(IconError::Png)?;
    let mut pixels = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut pixels).map_err(IconError::Png)?;
    let rgba = to_straight_rgba(&pixels, &info)?;
    Ok((info.width, info.height, rgba))
}

/// Copies a decoded frame to one RGBA row per pixel, in the order `png` reports.
fn to_straight_rgba(pixels: &[u8], info: &png::OutputInfo) -> Result<Vec<u8>, IconError> {
    let count = (info.width as usize).saturating_mul(info.height as usize);
    let mut out = vec![0_u8; count.saturating_mul(4)];
    match info.color_type {
        png::ColorType::Rgba => {
            let length = out.len();
            out.copy_from_slice(&pixels[..length]);
        }
        png::ColorType::Rgb => {
            for index in 0..count {
                out[index * 4] = pixels[index * 3];
                out[index * 4 + 1] = pixels[index * 3 + 1];
                out[index * 4 + 2] = pixels[index * 3 + 2];
                out[index * 4 + 3] = 0xff;
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for index in 0..count {
                let value = pixels[index * 2];
                out[index * 4] = value;
                out[index * 4 + 1] = value;
                out[index * 4 + 2] = value;
                out[index * 4 + 3] = pixels[index * 2 + 1];
            }
        }
        png::ColorType::Grayscale => {
            for index in 0..count {
                let value = pixels[index];
                out[index * 4] = value;
                out[index * 4 + 1] = value;
                out[index * 4 + 2] = value;
                out[index * 4 + 3] = 0xff;
            }
        }
        // `EXPAND` turns a palette into RGB or RGBA, so this cannot come back from `png`.
        png::ColorType::Indexed => return Err(IconError::Unsupported(png::ColorType::Indexed)),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(recent: Vec<RecentItem>) -> TrayModel {
        TrayModel {
            recording: false,
            meeting: None,
            language: Language::Ja,
            recent,
            ui_ja: false,
        }
    }

    fn item(id: &str) -> RecentItem {
        RecentItem {
            id: id.to_owned(),
            text: format!("transcript {id}"),
            before: None,
        }
    }

    fn ids(items: &[TrayItem]) -> Vec<String> {
        items
            .iter()
            .filter_map(|item| match item {
                TrayItem::Action { id, .. } | TrayItem::Check { id, .. } => Some(id.clone()),
                TrayItem::Separator => None,
                _ => None,
            })
            .collect()
    }

    fn label(items: &[TrayItem], id: &str) -> Option<String> {
        items.iter().find_map(|item| match item {
            TrayItem::Action {
                id: item_id, label, ..
            }
            | TrayItem::Check {
                id: item_id, label, ..
            } if item_id == id => Some(label.clone()),
            _ => None,
        })
    }

    fn checked(items: &[TrayItem], id: &str) -> Option<bool> {
        items.iter().find_map(|item| match item {
            TrayItem::Check {
                id: item_id,
                checked,
                ..
            } if item_id == id => Some(*checked),
            _ => None,
        })
    }

    fn enabled(items: &[TrayItem], id: &str) -> Option<bool> {
        items.iter().find_map(|item| match item {
            TrayItem::Action {
                id: item_id,
                enabled,
                ..
            }
            | TrayItem::Check {
                id: item_id,
                enabled,
                ..
            } if item_id == id => Some(*enabled),
            _ => None,
        })
    }

    fn recording(elapsed_secs: u64) -> Activity {
        Activity::Recording {
            generation: Generation(7),
            elapsed_secs,
            lost: None,
            pause: murmur_runtime::meetings::PauseMode::Live,
        }
    }

    #[test]
    fn meeting_title_follows_only_a_live_capture_and_reuses_the_native_menu() {
        let mut updates = TrayUpdates::default();
        assert_eq!(updates.change(None, true), Update::Menu);
        let history = updates.revision;
        assert!(updates.can_restore_history(history));
        assert_eq!(updates.change(Some(Activity::Opening), false), Update::Menu);
        assert!(!updates.can_restore_history(history));
        assert_eq!(title(Some(Activity::Opening)), "");
        assert_eq!(updates.change(Some(recording(0)), false), Update::Menu);
        assert_eq!(title(Some(recording(0))), "● 00:00");
        for _ in 0..7 {
            assert_eq!(updates.change(Some(recording(0)), false), Update::None);
        }
        assert_eq!(updates.change(Some(recording(1)), false), Update::Clock);
        assert_eq!(title(Some(recording(65))), "● 01:05");
        assert_eq!(title(Some(recording(3599))), "● 59:59");
        let lost = Some(Activity::Recording {
            generation: Generation(7),
            elapsed_secs: 65,
            lost: Some(murmur_core::meetings::Source::MacAudio),
            pause: murmur_runtime::meetings::PauseMode::Live,
        });
        assert_eq!(updates.change(lost, false), Update::Menu);
        assert_eq!(title(lost), "⚠︎ 01:05");
        for next in [Some(Activity::Stopping), Some(Activity::Processing), None] {
            assert_eq!(updates.change(next, false), Update::Menu);
            assert_eq!(title(next), "");
            assert!(!updates.can_restore_history(history));
        }
        assert!(updates.can_restore_history(updates.revision));
        assert_eq!(updates.change(Some(recording(3)), false), Update::Menu);
        assert_eq!(updates.change(None, false), Update::Menu);
    }

    #[test]
    fn meeting_controls_are_private_and_stop_is_session_specific() {
        let mut model = sample(vec![item("private")]);
        for ja in [true, false] {
            model.ui_ja = ja;
            for state in [
                Activity::Opening,
                Activity::Stopping,
                Activity::Processing,
                recording(5),
            ] {
                model.meeting = Some(state);
                let items = menu(&model);
                let recording = matches!(state, Activity::Recording { .. });
                assert_eq!(enabled(&items, "meeting-stop:7"), recording.then_some(true));
                assert_eq!(enabled(&items, ID_MEETING_OPEN), Some(true));
                assert_eq!(enabled(&items, ID_MEETING_STATE), Some(false));
                assert_eq!(
                    enabled(&items, ID_TOGGLE),
                    (state == Activity::Processing).then_some(true)
                );
                assert_eq!(label(&items, "recent:private"), None);
                assert_eq!(label(&items, ID_COPY_LAST), None);
            }
            model.meeting = Some(Activity::Recording {
                generation: Generation(9),
                elapsed_secs: 5,
                lost: Some(murmur_core::meetings::Source::Microphone),
                pause: murmur_runtime::meetings::PauseMode::Live,
            });
            let items = menu(&model);
            assert_eq!(enabled(&items, "meeting-warning"), Some(false));
            assert_eq!(enabled(&items, "meeting-stop:9"), Some(true));
            assert_eq!(enabled(&items, "meeting-stop:7"), None);
        }
        assert_eq!(
            action_from_id("meeting-stop:7"),
            Some(TrayAction::StopMeeting(Generation(7)))
        );
        assert_eq!(action_from_id("meeting-stop:"), None);
        assert_eq!(action_from_id("meeting-stop"), None);
        assert_eq!(
            action_from_id(ID_MEETING_OPEN),
            Some(TrayAction::OpenMeetings)
        );
    }

    #[test]
    fn ids_map_to_actions_and_the_headers_map_to_nothing() {
        assert_eq!(action_from_id("open"), Some(TrayAction::OpenMain));
        assert_eq!(action_from_id("toggle"), Some(TrayAction::ToggleRecording));
        assert_eq!(
            action_from_id("lang-ja"),
            Some(TrayAction::SetLanguage(Language::Ja))
        );
        assert_eq!(
            action_from_id("lang-en"),
            Some(TrayAction::SetLanguage(Language::En))
        );
        assert_eq!(action_from_id("copy-last"), Some(TrayAction::CopyLast));
        assert_eq!(
            action_from_id("recent:abc-123"),
            Some(TrayAction::CopyRecent("abc-123".into()))
        );
        assert_eq!(
            action_from_id("recent-before:abc-123"),
            Some(TrayAction::CopyRecentBefore("abc-123".into()))
        );
        assert_eq!(action_from_id("updates"), Some(TrayAction::CheckUpdates));
        assert_eq!(action_from_id("quit"), Some(TrayAction::Quit));
        assert_eq!(action_from_id("no-history"), None);
        assert_eq!(action_from_id("language"), None);
        assert_eq!(action_from_id("recent"), None);
    }

    #[test]
    fn the_menu_names_every_action_in_order() {
        let items = menu(&sample(vec![item("a")]));
        assert_eq!(
            ids(&items),
            [
                "open",
                "toggle",
                "language",
                "lang-ja",
                "lang-en",
                "copy-last",
                "recent",
                "recent:a",
                "updates",
                "quit"
            ]
        );
        assert_eq!(label(&items, "open").as_deref(), Some("Open Murmur"));
        assert_eq!(
            label(&items, "updates").as_deref(),
            Some("Check for updates")
        );
        assert_eq!(label(&items, "quit").as_deref(), Some("Quit Murmur"));
        assert!(items.contains(&TrayItem::Separator));
    }

    #[test]
    fn a_running_session_turns_the_toggle_into_a_stop() {
        let mut running = sample(Vec::new());
        running.recording = true;
        let items = menu(&running);
        assert_eq!(label(&items, "toggle").as_deref(), Some("Stop recording"));
        let items = menu(&sample(Vec::new()));
        assert_eq!(label(&items, "toggle").as_deref(), Some("Start recording"));
    }

    #[test]
    fn the_language_checkmarks_follow_the_setting() {
        let items = menu(&sample(Vec::new()));
        assert_eq!(checked(&items, "lang-ja"), Some(true));
        assert_eq!(checked(&items, "lang-en"), Some(false));
        let mut english = sample(Vec::new());
        english.language = Language::En;
        let items = menu(&english);
        assert_eq!(checked(&items, "lang-ja"), Some(false));
        assert_eq!(checked(&items, "lang-en"), Some(true));
    }

    #[test]
    fn an_empty_history_disables_the_copy_items_and_says_so() {
        let items = menu(&sample(Vec::new()));
        assert_eq!(enabled(&items, "copy-last"), Some(false));
        assert_eq!(enabled(&items, "no-history"), Some(false));
        assert_eq!(
            label(&items, "no-history").as_deref(),
            Some("No history yet")
        );
    }

    #[test]
    fn recent_items_carry_their_previews_and_their_originals() {
        let recent = RecentItem {
            id: "row-1".to_owned(),
            text: "  the delivered   text \n here ".to_owned(),
            before: Some((RefineKind::Clean, "the text before".to_owned())),
        };
        let items = menu(&sample(vec![recent]));
        assert_eq!(
            label(&items, "recent:row-1").as_deref(),
            Some("the delivered text here")
        );
        assert_eq!(
            label(&items, "recent-before:row-1").as_deref(),
            Some("Before cleanup: the text before")
        );
        let translation = RecentItem {
            id: "row-2".to_owned(),
            text: "Hello".to_owned(),
            before: Some((RefineKind::Translate, "こんにちは".to_owned())),
        };
        let items = menu(&sample(vec![translation]));
        assert_eq!(
            label(&items, "recent-before:row-2").as_deref(),
            Some("Before translation: こんにちは")
        );
        assert_eq!(enabled(&items, "copy-last"), Some(true));
    }

    #[test]
    fn the_labels_exist_in_both_languages() {
        let mut japanese = sample(Vec::new());
        japanese.ui_ja = true;
        let items = menu(&japanese);
        assert_eq!(label(&items, "open").as_deref(), Some("Murmur を開く"));
        assert_eq!(
            label(&items, "no-history").as_deref(),
            Some("履歴はありません")
        );
        assert_eq!(label(&items, "quit").as_deref(), Some("Murmur を終了"));
        assert_eq!(
            label(&items, "updates").as_deref(),
            Some("アップデートを確認")
        );
        assert_eq!(labels(true).before_cleanup, "整形前");
        assert_eq!(labels(false).before_cleanup, "Before cleanup");
    }

    #[test]
    fn preview_is_one_line_and_short() {
        assert_eq!(preview("hello\n  world"), "hello world");
        let long = "あ".repeat(100);
        let p = preview(&long);
        assert_eq!(p.chars().count(), PREVIEW_CHARS);
        assert!(p.ends_with('…'));
        assert_eq!(preview("short"), "short");
    }

    #[test]
    fn cleanup_originals_are_offered_only_when_changed_for_any_status() {
        for status in [
            None,
            Some(RefineStatus::Ok),
            Some(RefineStatus::Skipped),
            Some(RefineStatus::Failed),
            Some(RefineStatus::Timeout),
        ] {
            assert_eq!(
                before_text(Some(RefineKind::Clean), status, Some("same".into()), "same"),
                None
            );
            assert_eq!(
                before_text(
                    Some(RefineKind::Clean),
                    status,
                    Some("before".into()),
                    "after"
                ),
                Some((RefineKind::Clean, "before".into()))
            );
            assert_eq!(
                before_text(Some(RefineKind::Clean), status, None, "after"),
                None
            );
        }
        assert_eq!(
            before_text(None, None, Some("before".into()), "after"),
            None
        );
    }

    #[test]
    fn translation_originals_keep_success_only_access_even_when_identical() {
        for status in [
            None,
            Some(RefineStatus::Ok),
            Some(RefineStatus::Skipped),
            Some(RefineStatus::Failed),
            Some(RefineStatus::Timeout),
        ] {
            let expected = (status == Some(RefineStatus::Ok))
                .then(|| (RefineKind::Translate, "same".to_owned()));
            assert_eq!(
                before_text(
                    Some(RefineKind::Translate),
                    status,
                    Some("same".into()),
                    "same"
                ),
                expected
            );
        }
        assert_eq!(
            before_text(
                Some(RefineKind::Translate),
                Some(RefineStatus::Ok),
                Some("before".into()),
                "after"
            ),
            Some((RefineKind::Translate, "before".into()))
        );
        assert_eq!(
            before_text(
                Some(RefineKind::Translate),
                Some(RefineStatus::Ok),
                None,
                "after"
            ),
            None
        );
    }

    #[test]
    fn the_icon_is_the_shipped_template_glyph() {
        let (width, height, rgba) = decode_png(ICON_PNG).expect("the tray glyph decodes");
        assert_eq!((width, height), (44, 44), "22 points at 2x");
        assert_eq!(rgba.len(), 44 * 44 * 4, "one straight RGBA texel per pixel");
        assert!(
            rgba.chunks(4).any(|texel| texel[3] > 0),
            "the glyph has opaque pixels"
        );
        assert!(
            rgba.chunks(4).any(|texel| texel[3] == 0),
            "and transparent ones, so the template mask has a shape"
        );
    }
}
