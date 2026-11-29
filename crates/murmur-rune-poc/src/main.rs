//! Phase 0 binary: `cargo run -p murmur-rune-poc` opens the main window and the recording pill.
//!
//! Headless runs of the same code path need no window: `cargo test -p murmur-rune-poc` renders the
//! pill and the main window with Rune's `Runtime` and checks the element tree.

fn main() {
    murmur_rune_poc::run();
}
