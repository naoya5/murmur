//! Adapters: each file wraps one external system behind a small API (guardrail G2).
//! The assembly (`controller.rs`, `inference.rs`, `app.rs`) and the shell's IPC layer call them;
//! adapters never call each other's internals.

pub mod audio;
pub mod dictionary_pack;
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
#[cfg(target_os = "macos")]
pub(crate) use murmur_import_codec as import_audio;
pub mod models;
pub mod output;
pub mod pointer;
#[cfg(target_os = "macos")]
pub mod profile_bundle;
pub mod refiner;
pub mod screen;
pub mod settings_file;
pub mod sounds;
pub mod store;
pub mod system_audio;
pub mod track;
