//! SOT: runtime-host
//!
//! What: `RuntimeHost` is the one port between the backend runtime and the app shell. It carries
//! every effect the runtime cannot do by itself: showing state in the UI, driving windows, the
//! tray, the login item, and running work on the shell's main thread.
//! Why: the runtime must stay usable from any shell, and it was driven by the Tauri shell until
//! Phase 4B and by the Rune shell (`crates/murmur-app`) since. Anything that names a toolkit type
//! would leak that toolkit into the runtime, so the shell implements this trait instead and the
//! runtime never sees `tauri`, `wry`, `tao` or `rune` (`scripts/guardrails.sh` checks the
//! dependency tree).
//! Where: implement it in a shell (`crates/murmur-app/src/host.rs`); use it from `controller.rs`,
//! `settings_apply.rs` and `history.rs`. A new notification or window operation is a new method
//! here plus one call site in the shell.

use std::sync::Arc;

use murmur_core::Language;
use murmur_core::refine::RefineKind;
use murmur_core::session::PillView;
use murmur_core::settings::Settings;
use serde::{Deserialize, Serialize};

/// The host, shared. Cloning it is cheap and every runtime service holds one.
pub type Host = Arc<dyn RuntimeHost>;

/// What the pill shows after every step. The shell turns this into its own pill event.
#[derive(Debug, Clone)]
pub struct PillSnapshot {
    pub using_backup: bool,
    pub mic_interrupted: bool,
    pub view: PillView,
    pub waiting_for_meeting_mic: bool,
    pub language: Language,
    /// Present while the session has a model step (the pill shows "JA -> EN" for a translation).
    pub refine: Option<RefineKind>,
    /// Present while the session is a screen annotation (absent: dictation or idle).
    pub annotation: Option<AnnotationPill>,
}

/// The annotation part of the pill: a camera mark, the pictures kept so far, a warning when the
/// screen capture stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AnnotationPill {
    /// Candidate pictures kept so far while recording; the keyframe count once chosen.
    pub images: u32,
    /// The screen capture failed; the recording goes on with the pictures taken before.
    pub screen_lost: bool,
}

/// What the drawing layer should do: draw while an annotation is recorded, and stay inert
/// otherwise. Times are epoch milliseconds (`Date.now()`), the one clock the UI and the backend
/// share; the backend converts them to recording time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OverlayPhase {
    /// An annotation recording runs: show the hint, draw strokes, send each one when it ends.
    Shown { recording_started_ms: f64 },
    /// The recording stopped or was cancelled: clear the canvas, accept nothing.
    Hidden,
}

/// A point of an ink stroke, as a share of the overlay window's width and height (0 to 1). The
/// overlay covers the recorded display exactly, so these are also shares of the display.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct InkPoint {
    pub x: f32,
    pub y: f32,
}

/// Immutable, in-memory review input; never print picture or transcript contents.
pub struct AnnotationReview {
    pub session: u64,
    pub cards: Vec<AnnotationCard>,
}

pub struct AnnotationCard {
    pub number: usize,
    pub caption: String,
    pub picture: Option<AnnotationPicture>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct AnnotationPicture {
    pub png: Arc<[u8]>,
    pub thumb_width: u32,
    pub thumb_height: u32,
    pub rgba: Arc<[u8]>,
}

impl std::fmt::Debug for AnnotationPicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnnotationPicture")
            .field("bytes", &self.png.len())
            .field("thumbnail", &(self.thumb_width, self.thumb_height))
            .finish()
    }
}

/// Everything the runtime needs from the app shell. Send + Sync because the controller, the
/// inference callbacks and the history writer all hold it.
pub trait RuntimeHost: Send + Sync + 'static {
    // --- UI notifications ---

    /// The pill state changed. Only the recording pill shows it.
    fn pill_state(&self, state: &PillSnapshot);
    /// Input level for the pill's waveform, about 30 times a second while recording.
    fn audio_level(&self, level: f32);
    /// A history row was inserted, updated or deleted.
    fn history_changed(&self);
    /// The Meetings state moved (a level tick, a start, a stop, a finished transcript). The shell
    /// re-reads the in-memory snapshot; no database read happens here.
    fn meetings_changed(&self);
    /// Settings were saved; every window re-reads what it shows.
    fn settings_changed(&self, settings: &Settings);
    /// Tells the drawing layer whether to accept strokes.
    fn overlay_state(&self, state: OverlayPhase);

    // --- windows ---

    /// Shows or hides the recording pill.
    fn set_pill_visible(&self, visible: bool);
    /// Brings the main window to the front.
    fn show_main(&self);
    /// Opens the opt-in, copy-only dictation history; headless hosts have no window.
    fn show_quick_history(&self) {}
    fn show_annotation_review(&self, _review: AnnotationReview, _settings: Arc<Settings>) -> bool {
        false
    }
    /// Offers the exact transcription to a local, copy-only editor. Never writes to the clipboard.
    /// False means no editor accepted the draft (for example, secure input or a headless host).
    fn show_development_prompt(&self, _original: String, _language: Language) -> bool {
        false
    }
    /// Creates the annotations drawing layer (the feature just went on).
    fn create_overlay(&self) -> Result<(), String>;
    /// Destroys the annotations drawing layer (the feature was turned off).
    fn destroy_overlay(&self);
    /// Shows the drawing layer over the recorded display.
    fn show_overlay(&self);
    /// Hides the drawing layer.
    fn hide_overlay(&self);
    /// While interactive, the layer takes clicks (Shift held); otherwise they pass through.
    fn set_overlay_interactive(&self, interactive: bool);

    // --- shell services ---

    /// Rebuilds the menu bar tray (after settings or history changes).
    fn refresh_tray(&self);
    /// Makes the login item match `enabled`. The Tauri shell uses `tauri-plugin-autostart`, the
    /// Rune shell `SMAppService`.
    fn set_autostart(&self, enabled: bool) -> Result<(), String>;
    /// This app's bundle identifier, so a screen capture can leave its own windows out.
    fn bundle_id(&self) -> &str;
}

/// Runs `task` on the shell's main thread and waits for it. macOS needs this for keyboard
/// registration (Carbon) and for window work; the runtime itself has no main thread to hop to.
pub trait MainThreadDispatch: Send + Sync + 'static {
    fn run(&self, task: Box<dyn FnOnce() + Send + 'static>) -> Result<(), String>;
}
