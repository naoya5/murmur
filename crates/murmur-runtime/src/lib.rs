//! Murmur's backend runtime: everything the app does, with no UI toolkit in sight.
//!
//! Capture, recognition, refine and translation, annotations, history, settings and the session
//! controller live here. The app shell (`crates/murmur-app`) drives this crate through
//! [`host::RuntimeHost`] and owns only what needs a window toolkit: windows, the tray and the
//! login item.
//!
//! Start-up order belongs to the shell; this crate only assembles what it is given
//! ([`app::App`]). Guardrails: no `tauri`, `wry`, `tao` or `rune` in the dependency tree, the
//! speech SDK in `adapters/engine.rs` alone (G2) and HTTP in `adapters/models.rs` alone (G11).

pub mod adapters;
pub mod annotation_session;
pub mod app;
pub mod bundles;
pub mod controller;
pub mod debug;
#[cfg(target_os = "macos")]
mod haas_focus;
pub mod history;
pub mod host;
pub mod inference;
pub mod meeting_scratch;
pub mod meetings;
pub mod mic_lease;
pub mod platform;
pub mod refine_session;
pub mod settings_apply;
pub mod task;
