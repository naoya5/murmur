//! The Rune shell's implementation of the runtime's ports: the pill, the main window, the tray,
//! the login item and the main thread.
//!
//! Everything here is toolkit work; the rules live in `murmur-runtime`. The handles are attached
//! after the Rune event loop builds each surface, and every method is safe to call before that:
//! a snapshot pushed while the pill does not exist yet is kept in `App` (the controller writes
//! `App::pill_state` as well), and the pill takes it when it is created.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use murmur_core::settings::Settings;
use murmur_runtime::app::App;
use murmur_runtime::host::{MainThreadDispatch, OverlayPhase, PillSnapshot, RuntimeHost};
use murmur_runtime::task;
use rune::{AppHandle, OverlayHandle, Tray};

use crate::main_window::Main;
use crate::pill::{Pill, wants_japanese};
use crate::tray::{self, TrayModel};

/// How long a main-thread task may take before the caller stops waiting (G5). The Tauri shell
/// uses the same bound.
pub const MAIN_THREAD_TIMEOUT: Duration = Duration::from_secs(5);

/// The app shell, as `murmur-runtime` sees it.
pub struct RuneHost {
    services: Arc<App>,
    /// The recording pill's overlay, once the event loop built it.
    pill: Mutex<Option<OverlayHandle<Pill>>>,
    /// The main window's handle, once the event loop built it.
    main: Mutex<Option<AppHandle<Main>>>,
    /// The menu bar tray, made on the main thread before the event loop runs.
    tray: Mutex<Option<Arc<Tray>>>,
    /// The pill's UI language, which the tray labels follow. Read from the settings on every push.
    ui_ja: Mutex<bool>,
}

impl RuneHost {
    /// A host with nothing attached yet. `ui_ja` decides the tray and pill labels.
    pub fn new(services: Arc<App>, ui_ja: bool) -> RuneHost {
        RuneHost {
            services,
            pill: Mutex::new(None),
            main: Mutex::new(None),
            tray: Mutex::new(None),
            ui_ja: Mutex::new(ui_ja),
        }
    }

    /// Binds the running pill overlay. Called once, on the event loop's thread.
    pub fn attach_pill(&self, pill: OverlayHandle<Pill>) {
        if let Ok(mut slot) = self.pill.lock() {
            *slot = Some(pill);
        }
    }

    /// Binds the running main window. Called once, on the event loop's thread.
    pub fn attach_main(&self, main: AppHandle<Main>) {
        if let Ok(mut slot) = self.main.lock() {
            *slot = Some(main);
        }
    }

    /// Asks the main window to re-read the dashboard, the history page and the model list. The
    /// read runs on the blocking pool; only the snapshot comes back to the UI thread.
    fn reload_main(&self) {
        let main = self.main.lock().ok().and_then(|slot| slot.clone());
        if let Some(main) = main {
            main.update(|main: &mut Main, _tx| main.refresh());
        }
    }

    /// Binds the menu bar tray, made on the main thread.
    pub fn attach_tray(&self, tray: Arc<Tray>) {
        if let Ok(mut slot) = self.tray.lock() {
            *slot = Some(tray);
        }
    }

    /// The services, for the shell's own wiring (the tray's actions, the hotkeys).
    pub fn services(&self) -> &Arc<App> {
        &self.services
    }

    /// Whether the labels are Japanese now.
    pub fn ui_ja(&self) -> bool {
        self.ui_ja.lock().map(|guard| *guard).unwrap_or(false)
    }

    /// Quits the app: the event loop ends and [`crate::shutdown`] unloads the models.
    pub fn quit(&self) {
        let main = self.main.lock().ok().and_then(|slot| slot.clone());
        if let Some(main) = main {
            main.quit();
        }
    }

    /// The tray's model as it is now.
    pub fn tray_model(&self) -> TrayModel {
        tray::model(&self.services, self.ui_ja())
    }

    fn pill_handle(&self) -> Option<OverlayHandle<Pill>> {
        self.pill.lock().ok().and_then(|slot| slot.clone())
    }

    /// The pill state the runtime last pushed.
    fn push_pill_state(&self, state: &PillSnapshot) {
        let Some(pill) = self.pill_handle() else {
            return;
        };
        let snapshot = state.clone();
        pill.update(move |pill: &mut Pill, _tx| pill.apply(&snapshot));
    }
}

impl RuntimeHost for RuneHost {
    fn pill_state(&self, state: &PillSnapshot) {
        self.push_pill_state(state);
    }

    fn audio_level(&self, level: f32) {
        // About thirty pushes a second while recording: the level only, nothing else changes.
        let Some(pill) = self.pill_handle() else {
            return;
        };
        pill.update(move |pill: &mut Pill, _tx| pill.level(level));
    }

    fn history_changed(&self) {
        // A row was written, retried or deleted: the History screen and the Home totals both
        // move, so the window re-reads its snapshot on the blocking pool.
        self.reload_main();
        self.refresh_tray();
    }

    fn settings_changed(&self, settings: &Settings) {
        let ui_ja = wants_japanese(settings.ui_language);
        if let Ok(mut slot) = self.ui_ja.lock() {
            *slot = ui_ja;
        }
        let pill = self.pill_handle();
        if let Some(pill) = pill {
            pill.update(move |pill: &mut Pill, _tx| pill.ui_ja = ui_ja);
        }
        let main = self.main.lock().ok().and_then(|slot| slot.clone());
        if let Some(main) = main {
            let settings = settings.clone();
            // The window takes the new settings (its strings move with the UI language) and
            // re-reads what they change: the dictionary hint, the model choice, the refiner's
            // status. The read runs on the blocking pool.
            main.update(move |main: &mut Main, _tx| {
                main.settings_changed(&settings);
                main.refresh();
            });
        }
        self.refresh_tray();
    }

    fn overlay_state(&self, _state: OverlayPhase) {
        // Phase 4 creates the drawing layer; until then there is nothing to tell it.
    }

    fn set_pill_visible(&self, visible: bool) {
        let Some(pill) = self.pill_handle() else {
            return;
        };
        if visible {
            pill.show();
        } else {
            pill.hide();
        }
    }

    fn show_main(&self) {
        let main = self.main.lock().ok().and_then(|slot| slot.clone());
        if let Some(main) = main {
            main.open();
        }
    }

    fn create_overlay(&self) -> Result<(), String> {
        // Phase 4: the annotations drawing layer is a second overlay.
        Ok(())
    }

    fn destroy_overlay(&self) {}

    fn show_overlay(&self) {}

    fn hide_overlay(&self) {}

    fn set_overlay_interactive(&self, _interactive: bool) {}

    fn refresh_tray(&self) {
        let tray = self.tray.lock().ok().and_then(|slot| slot.clone());
        let Some(tray) = tray else {
            return;
        };
        let services = Arc::clone(&self.services);
        let ui_ja = self.ui_ja();
        // The history read is a database query: it runs on a blocking thread, never on the thread
        // that asked (G9 keeps the delivery path clear, and a menu rebuild is never urgent).
        task::spawn_blocking(move || {
            let model = tray::model(&services, ui_ja);
            tray::refresh(&tray, &model);
        });
    }

    /// Makes the login item match `enabled` through a LaunchAgent, which is the one mechanism that
    /// also works for an unbundled run (see [`crate::autostart`]).
    fn set_autostart(&self, enabled: bool) -> Result<(), String> {
        crate::autostart::set_enabled(enabled)
    }

    fn bundle_id(&self) -> &str {
        murmur_runtime::app::BUNDLE_ID
    }
}

/// Runs one task on the process's main thread and waits for it, with a bound (G5).
///
/// macOS needs the main thread for keyboard registration (Carbon) and for window work. A task
/// asked for from the main thread runs at once: its caller is that thread, so queueing behind a
/// wait would never end.
pub struct RuneMainThread {
    /// The thread the event loop runs on.
    main_thread: std::thread::ThreadId,
    timeout: Duration,
}

impl RuneMainThread {
    /// Must be called on the main thread (before the event loop starts).
    pub fn new() -> RuneMainThread {
        RuneMainThread {
            main_thread: std::thread::current().id(),
            timeout: MAIN_THREAD_TIMEOUT,
        }
    }

    /// The same, with a shorter wait, for tests that must not hang a suite.
    pub fn with_timeout(timeout: Duration) -> RuneMainThread {
        RuneMainThread {
            main_thread: std::thread::current().id(),
            timeout,
        }
    }

    /// Whether the caller is the main thread.
    pub fn on_main_thread(&self) -> bool {
        std::thread::current().id() == self.main_thread
    }
}

impl Default for RuneMainThread {
    fn default() -> Self {
        RuneMainThread::new()
    }
}

impl MainThreadDispatch for RuneMainThread {
    fn run(&self, task: Box<dyn FnOnce() + Send + 'static>) -> Result<(), String> {
        if self.on_main_thread() {
            task();
            return Ok(());
        }
        dispatch_to_main(task, self.timeout)
    }
}

/// Queues `task` on the main queue and waits at most `timeout` for it to finish.
#[cfg(target_os = "macos")]
fn dispatch_to_main(
    task: Box<dyn FnOnce() + Send + 'static>,
    timeout: Duration,
) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    dispatch2::DispatchQueue::main().exec_async(move || {
        task();
        let _ = tx.send(());
    });
    rx.recv_timeout(timeout)
        .map_err(|error| format!("the main thread did not answer: {error}"))
}

/// Elsewhere there is no main queue to hop to: the task runs on a thread of its own, and the
/// caller is told so rather than waiting for work that would never run.
#[cfg(not(target_os = "macos"))]
fn dispatch_to_main(
    task: Box<dyn FnOnce() + Send + 'static>,
    _timeout: Duration,
) -> Result<(), String> {
    drop(task);
    Err("no main thread queue on this platform".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    #[test]
    fn a_task_asked_for_on_the_main_thread_runs_at_once() {
        let main = RuneMainThread::new();
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let result = main.run(Box::new(move || flag.store(true, Ordering::SeqCst)));
        assert!(result.is_ok(), "the inline path never fails");
        assert!(
            ran.load(Ordering::SeqCst),
            "the task ran before it returned"
        );
    }

    #[test]
    fn a_task_asked_for_from_another_thread_is_dispatched_and_bounded() {
        // No event loop runs in a test, so the main queue never drains: the wait must end by
        // itself (G5) instead of hanging the suite.
        let main = Arc::new(RuneMainThread::with_timeout(Duration::from_millis(50)));
        let worker = main.clone();
        let started = Arc::new(AtomicU32::new(0));
        let counter = started.clone();
        let handle = std::thread::spawn(move || {
            let ran = Arc::new(AtomicBool::new(false));
            let flag = ran.clone();
            let result = worker.run(Box::new(move || {
                flag.store(true, Ordering::SeqCst);
                counter.fetch_add(1, Ordering::SeqCst);
            }));
            (result, ran.load(Ordering::SeqCst))
        });
        let (result, ran_here) = handle.join().expect("the test thread finishes");
        assert!(!ran_here, "a queued task does not run on the caller");
        assert_eq!(started.load(Ordering::SeqCst), 0);
        match result {
            Err(message) => assert!(
                message.contains("did not answer"),
                "the bound reports what went wrong: {message}"
            ),
            // A main loop that does drain the queue (a host with one) runs the task instead.
            Ok(()) => assert_eq!(started.load(Ordering::SeqCst), 1),
        }
    }

    #[test]
    fn the_main_thread_guard_knows_where_it_is() {
        let main = RuneMainThread::new();
        assert!(main.on_main_thread(), "the test thread is the main one");
        let other = std::thread::spawn(move || main.on_main_thread())
            .join()
            .expect("the test thread finishes");
        assert!(!other, "another thread is not the main one");
    }
}
