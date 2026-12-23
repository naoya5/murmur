//! A one-shot, local-only process boundary for the native macOS file decoder.
#![cfg(target_os = "macos")]
mod fd;
mod native;
mod peer;
mod protocol;
mod signed;
mod spawn;

pub use native::{DecodeError, Selection, inspect};
pub use peer::{decode_isolated, helper_entry};
