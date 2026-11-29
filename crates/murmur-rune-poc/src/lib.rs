//! Phase 0 experiment: whether Rune can carry Murmur's macOS windows.
//!
//! The binary runs one Rune process with two surfaces, which is the shape Murmur's own app will
//! have after the migration:
//!
//! - a recording pill ([`pill`]): a transparent overlay drawn as a non-activating `NSPanel` on
//!   every Space, excluded from screen capture, with native Liquid Glass cut to the capsule and
//!   clicks passing through everywhere outside it;
//! - a main window ([`main_view`]): a `rune-kit` form with a `TextInput` to try Japanese IME and
//!   font rendering, and state buttons for the pill.
//!
//! [`Shared`] is the control bus the three inputs share (global hotkey, tray menu, main window).
//! [`macos`] reads the real AppKit state back through `objc2`, because Rune exposes no
//! `NSWindow` accessor, and prints it so the Go/No-Go claims can be checked on a real machine.
//!
//! Nothing here is wired into the Tauri app: `src-tauri/` is untouched.

pub mod main_view;
pub mod pill;
pub mod tray;

#[cfg(target_os = "macos")]
pub mod hotkey;
#[cfg(target_os = "macos")]
pub mod macos;

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use rune::{App, AppHandle, AppSpec, OverlayHandle, RunOptions, WindowSpec};

/// The control bus: the pill's current state, the running overlay, and the app handle. Cloning it
/// is cheap and every clone drives the same surfaces from any thread.
#[derive(Clone, Default)]
pub struct Shared {
    state: Arc<AtomicU8>,
    overlay: Arc<Mutex<Option<OverlayHandle<pill::Pill>>>>,
    app: Arc<Mutex<Option<AppHandle<main_view::Main>>>>,
}

impl Shared {
    /// The state the pill is in now.
    pub fn state(&self) -> pill::State {
        pill::State::from_slot(self.state.load(Ordering::Relaxed))
    }

    /// Sets the pill's state, from any thread. Before the overlay exists only the slot is written,
    /// so nothing is lost while the event loop starts.
    pub fn set(&self, state: pill::State) {
        self.state.store(state.slot(), Ordering::Relaxed);
        if let Some(overlay) = self.overlay() {
            overlay.update(move |pill: &mut pill::Pill, _tx| pill.state = state);
        }
    }

    /// Moves the pill to its next state: what the hotkey and the tray icon do.
    pub fn cycle(&self) {
        self.set(self.state().next());
    }

    /// Binds the running overlay, once. Called on the UI thread when the app builds its surfaces.
    pub fn attach_overlay(&self, overlay: OverlayHandle<pill::Pill>) {
        if let Ok(mut slot) = self.overlay.lock() {
            *slot = Some(overlay);
        }
    }

    /// Binds the running app, once, so the tray menu can quit it.
    pub fn attach_app(&self, app: AppHandle<main_view::Main>) {
        if let Ok(mut slot) = self.app.lock() {
            *slot = Some(app);
        }
    }

    /// Quits the app, if it is running.
    pub fn quit(&self) {
        let app = self.app.lock().ok().and_then(|slot| slot.clone());
        if let Some(app) = app {
            app.quit();
        }
    }

    fn overlay(&self) -> Option<OverlayHandle<pill::Pill>> {
        self.overlay.lock().ok().and_then(|slot| slot.clone())
    }
}

/// The main window's specification. `AppSpec::init` is a plain `fn`, so the spec starts the window
/// on its own bus; [`run`] overrides it with the process's shared one through `App::init`.
pub fn app_spec() -> AppSpec<main_view::Main> {
    AppSpec::new(
        "Murmur Rune PoC",
        main_view::SIZE,
        || main_view::Main::new(Shared::default()),
        main_view::view,
    )
}

/// Starts the experiment: one accessory app with the pill overlay and the main window.
///
/// `accessory` keeps macOS from giving the process a Dock icon or a default menu, which is how
/// Murmur runs while its main window is closed (`ActivationPolicy::Accessory` in
/// `src-tauri/src/windows.rs`).
pub fn run() {
    let share = Shared::default();
    #[cfg(target_os = "macos")]
    let _hotkey = hotkey::install(share.clone());
    // The tray must be made on the main thread and kept alive until the event loop returns.
    let _tray = tray::install(share.clone());

    let shared = share.clone();
    rune::run_windows_with(RunOptions { accessory: true }, move |_displays| {
        let window_share = shared.clone();
        let mut app = App::new(app_spec())
            .init(move || main_view::Main::new(window_share))
            .args(Vec::new());
        let overlay = app.overlay(
            pill::configured().on_created(|created| {
                #[cfg(target_os = "macos")]
                macos::report_panel("pill", created.window_number);
                #[cfg(not(target_os = "macos"))]
                let _ = created;
            }),
            pill::Pill::new(),
        );
        overlay.show();
        shared.attach_overlay(overlay);
        shared.attach_app(app.handle());
        let window: rune::AnyWindowSpec = WindowSpec::from_app("murmur-rune-poc", app).into();
        vec![window]
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shared_bus_moves_the_pill_through_its_states() {
        let share = Shared::default();
        assert_eq!(share.state(), pill::State::Idle, "a fresh bus is idle");
        share.cycle();
        assert_eq!(share.state(), pill::State::Recording);
        share.cycle();
        assert_eq!(share.state(), pill::State::Transcribing);
        share.cycle();
        assert_eq!(share.state(), pill::State::Idle, "and cycles back");
        share.set(pill::State::Recording);
        assert_eq!(share.state(), pill::State::Recording);
    }
}
