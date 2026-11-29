//! The events the UI listens to. The payload types are the IPC wire format (guardrail G4), so
//! they live in the shell: `murmur-runtime` reports through `RuntimeHost` and the shell words it.
//! `src/ipc/bindings.ts` is generated from these, so their names, fields and doc comments must
//! stay as they are.

use murmur_core::Language;
use murmur_core::refine::RefineKind;
use murmur_core::session::PillView;
use murmur_core::settings::Settings;
use murmur_runtime::host::{AnnotationPill, OverlayPhase, PillSnapshot};
use serde::Serialize;
use specta::Type;

/// What the pill window receives after every step.
#[derive(Debug, Clone, Serialize, Type, tauri_specta::Event)]
pub struct PillState {
    pub view: PillView,
    pub language: Language,
    /// Present while the session has a model step (the pill shows "JA -> EN" for a translation).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub refine: Option<RefineKind>,
    /// Present while the session is a screen annotation (absent: dictation or idle).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    pub annotation: Option<AnnotationPill>,
}

impl From<&PillSnapshot> for PillState {
    fn from(state: &PillSnapshot) -> PillState {
        PillState {
            view: state.view,
            language: state.language,
            refine: state.refine,
            annotation: state.annotation,
        }
    }
}

/// Audio level for the pill's waveform, about 30 per second while recording.
#[derive(Debug, Clone, Copy, Serialize, Type, tauri_specta::Event)]
pub struct AudioLevel {
    pub level: f32,
}

/// The history changed (insert, update, delete). The UI reloads what it shows.
#[derive(Debug, Clone, Copy, Serialize, Type, tauri_specta::Event)]
pub struct HistoryChanged;

/// Settings were saved; every window re-reads what it shows.
#[derive(Debug, Clone, Serialize, Type, tauri_specta::Event)]
pub struct SettingsChanged {
    pub settings: Settings,
}

/// Tells the drawing layer when to accept strokes. Times are epoch milliseconds (`Date.now()`),
/// the one clock the webview and the backend share; the backend converts them to recording time.
#[derive(Debug, Clone, Copy, Serialize, Type, tauri_specta::Event)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OverlayState {
    /// An annotation recording runs: show the hint, draw strokes, send each one when it ends.
    Shown { recording_started_ms: f64 },
    /// The recording stopped or was cancelled: clear the canvas, accept nothing.
    Hidden,
}

impl From<OverlayPhase> for OverlayState {
    fn from(state: OverlayPhase) -> OverlayState {
        match state {
            OverlayPhase::Shown {
                recording_started_ms,
            } => OverlayState::Shown {
                recording_started_ms,
            },
            OverlayPhase::Hidden => OverlayState::Hidden,
        }
    }
}
