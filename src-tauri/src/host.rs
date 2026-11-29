//! The Tauri implementation of the runtime's ports: windows, the tray, the login item, events and
//! the main thread. Everything here is toolkit work; the rules live in `murmur-runtime`.

use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use murmur_core::settings::Settings;
use murmur_runtime::app::App;
pub use murmur_runtime::host::Host;
use murmur_runtime::host::{MainThreadDispatch, OverlayPhase, PillSnapshot, RuntimeHost};
use tauri::AppHandle;
use tauri_specta::Event as _;

use crate::events::{AudioLevel, HistoryChanged, OverlayState, PillState, SettingsChanged};
use crate::windows;

/// How long a main-thread task may take before the caller stops waiting (G5).
const MAIN_THREAD_TIMEOUT: Duration = Duration::from_secs(5);

/// The app shell, as `murmur-runtime` sees it.
pub struct TauriHost {
    app: AppHandle,
    /// The tray menu is rebuilt from the settings and the history, so the host can read them.
    services: Arc<App>,
}

impl TauriHost {
    pub fn new(app: AppHandle, services: Arc<App>) -> TauriHost {
        TauriHost { app, services }
    }
}

impl RuntimeHost for TauriHost {
    fn pill_state(&self, state: &PillSnapshot) {
        // Only the pill page listens; the main window does not pay for the event.
        if let Err(error) = PillState::from(state).emit_to(&self.app, windows::PILL_LABEL) {
            tracing::warn!(%error, "pill state emit failed");
        }
    }

    fn audio_level(&self, level: f32) {
        let _ = AudioLevel { level }.emit_to(&self.app, windows::PILL_LABEL);
    }

    fn history_changed(&self) {
        if let Err(error) = HistoryChanged.emit(&self.app) {
            tracing::warn!(%error, "history-changed emit failed");
        }
    }

    fn settings_changed(&self, settings: &Settings) {
        if let Err(error) = (SettingsChanged {
            settings: settings.clone(),
        })
        .emit(&self.app)
        {
            tracing::warn!(%error, "settings-changed emit failed");
        }
    }

    fn overlay_state(&self, state: OverlayPhase) {
        if let Err(error) = OverlayState::from(state).emit(&self.app) {
            tracing::warn!(%error, "overlay state emit failed");
        }
    }

    fn set_pill_visible(&self, visible: bool) {
        windows::set_pill_visible(&self.app, visible);
    }

    fn show_main(&self) {
        windows::show_main(&self.app);
    }

    fn create_overlay(&self) -> Result<(), String> {
        windows::create_overlay(&self.app).map_err(|error| error.to_string())
    }

    fn destroy_overlay(&self) {
        windows::destroy_overlay(&self.app);
    }

    fn show_overlay(&self) {
        windows::show_overlay(&self.app);
    }

    fn hide_overlay(&self) {
        windows::hide_overlay(&self.app);
    }

    fn set_overlay_interactive(&self, interactive: bool) {
        windows::set_overlay_interactive(&self.app, interactive);
    }

    fn refresh_tray(&self) {
        crate::refresh_tray(&self.app, &self.services);
    }

    fn set_autostart(&self, enabled: bool) -> Result<(), String> {
        use tauri_plugin_autostart::ManagerExt;
        let manager = self.app.autolaunch();
        // An unreadable state is treated as "not what we want": the change below sets it.
        if let Ok(current) = manager.is_enabled()
            && current == enabled
        {
            return Ok(());
        }
        if enabled {
            manager.enable()
        } else {
            manager.disable()
        }
        .map_err(|error| error.to_string())
    }

    fn bundle_id(&self) -> &str {
        &self.app.config().identifier
    }
}

/// Runs one task on the main thread. macOS needs this for keyboard registration.
pub struct TauriMainThread {
    app: AppHandle,
    /// The thread the Tauri event loop runs on; a task asked for from here runs at once, which
    /// is what `run_on_main_thread` would otherwise queue behind a wait that never ends.
    main_thread: std::thread::ThreadId,
}

impl TauriMainThread {
    /// Must be called on the main thread (during setup).
    pub fn new(app: AppHandle) -> TauriMainThread {
        TauriMainThread {
            app,
            main_thread: std::thread::current().id(),
        }
    }
}

impl MainThreadDispatch for TauriMainThread {
    fn run(&self, task: Box<dyn FnOnce() + Send + 'static>) -> Result<(), String> {
        if std::thread::current().id() == self.main_thread {
            task();
            return Ok(());
        }
        let (tx, rx) = mpsc::channel();
        self.app
            .run_on_main_thread(move || {
                task();
                let _ = tx.send(());
            })
            .map_err(|error| error.to_string())?;
        rx.recv_timeout(MAIN_THREAD_TIMEOUT)
            .map_err(|error| format!("the main thread did not answer: {error}"))
    }
}
