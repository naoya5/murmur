//! Adapters: each file wraps one external system behind a small API (guardrail G2).
//! The assembly (`controller.rs`, `inference.rs`, `app.rs`) and the shell's IPC layer call them;
//! adapters never call each other's internals.

pub mod audio;
pub mod draw;
pub mod engine;
pub mod frontmost;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub mod haas_engine;
#[cfg(target_os = "macos")]
pub mod haas_model;
#[cfg(target_os = "macos")]
pub mod haas_profile;
pub mod hotkeys;
pub mod image;
#[cfg(all(test, target_os = "macos"))]
mod import_audio;
pub mod models;
pub mod output;
pub mod pointer;
pub mod refiner;
pub mod screen;
pub mod settings_file;
pub mod sounds;
pub mod store;
pub mod system_audio;
pub mod track;
