//! The Rune shell's implementation of the runtime's ports: the pill, the main window, the
//! annotations drawing layer, the tray, the login item and the main thread.
//!
//! Everything here is toolkit work; the rules live in `murmur-runtime`. The handles are attached
//! after the Rune event loop builds each surface, and every method is safe to call before that:
//! a snapshot pushed while the pill does not exist yet is kept in `App` (the controller writes
//! `App::pill_state` as well), and the pill takes it when it is created.
//!
//! The drawing layer is the one surface that is created on demand: the settings ask for it when
//! the annotations experiment goes on (`create_overlay`) and for its destruction when it goes off
//! (`destroy_overlay`), so it never exists while the feature is off. A request that arrives before
//! the event loop has built the main window is remembered and honoured by `attach_main`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use murmur_core::settings::Settings;
use murmur_runtime::app::App;
use murmur_runtime::controller::Msg;
use murmur_runtime::host::{MainThreadDispatch, OverlayPhase, PillSnapshot, RuntimeHost};
use murmur_runtime::task;
use rune::{AppHandle, OverlayHandle, OverlayInput, Tray};

use crate::main_window::Main;
use crate::meeting_prompt::Suggestions;
use crate::overlay::{Overlay, configured as overlay_spec};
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
    /// The annotations drawing layer, while the feature has it created.
    overlay: Mutex<Option<OverlayHandle<Overlay>>>,
    /// Whether the settings want the drawing layer. A request that arrives before the window
    /// exists is served by `attach_main`, so the feature is on as soon as the loop can build it.
    overlay_wanted: AtomicBool,
    /// The phase the runtime last published, for a layer created after it.
    overlay_phase: Mutex<OverlayPhase>,
    /// The menu bar tray, made on the main thread before the event loop runs.
    tray: Mutex<Option<Arc<Tray>>>,
    tray_updates: Arc<Mutex<tray::TrayUpdates>>,
    /// The pill's UI language, which the tray labels follow. Read from the settings on every push.
    ui_ja: Mutex<bool>,
    suggestions: Suggestions,
    pub(crate) update_inbox: Arc<UpdateInbox>,
}

/// Background checks can finish before Rune attaches its window. Both the warm and early
/// notification paths deliver the same complete release through this inbox.
#[derive(Default)]
pub(crate) struct UpdateInbox(Mutex<Option<crate::updater::Release>>);

impl UpdateInbox {
    fn put(&self, release: crate::updater::Release) {
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot.as_ref().is_none_or(|old| {
            crate::updater::is_newer(&old.info.version, &release.info.version) == Ok(true)
        }) {
            *slot = Some(release);
        }
    }

    pub(crate) fn deliver(&self, main: &mut Main) {
        let offer = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(release) = offer {
            main.offer_update(release);
        }
    }
}

impl RuneHost {
    /// A host with nothing attached yet. `ui_ja` decides the tray and pill labels.
    pub fn new(services: Arc<App>, ui_ja: bool) -> RuneHost {
        RuneHost {
            services,
            pill: Mutex::new(None),
            main: Mutex::new(None),
            overlay: Mutex::new(None),
            overlay_wanted: AtomicBool::new(false),
            overlay_phase: Mutex::new(OverlayPhase::Hidden),
            tray: Mutex::new(None),
            tray_updates: Arc::default(),
            ui_ja: Mutex::new(ui_ja),
            suggestions: Suggestions::default(),
            update_inbox: Arc::default(),
        }
    }

    /// Binds the running pill overlay. Called once, on the event loop's thread.
    pub fn attach_pill(&self, pill: OverlayHandle<Pill>) {
        if let Ok(mut slot) = self.pill.lock() {
            *slot = Some(pill);
        }
    }

    /// Binds the running main window. Called once, on the event loop's thread. A drawing layer the
    /// settings asked for before the loop was up is created here, so it exists from the moment the
    /// shell can make one.
    pub fn attach_main(&self, main: AppHandle<Main>) {
        if let Ok(mut slot) = self.main.lock() {
            self.suggestions.sync(&self.services, &main);
            *slot = Some(main);
        }
        self.deliver_update_offer();
        if self.overlay_wanted.load(Ordering::SeqCst)
            && let Err(error) = self.build_overlay()
        {
            tracing::warn!(%error, "the annotations drawing layer did not come up");
        }
    }

    /// Asks the main window to re-read the dashboard, the history page and the model list. The
    /// read runs on the blocking pool; only the snapshot comes back to the UI thread.
    fn reload_main(&self) {
        let main = self.main.lock().ok().and_then(|slot| slot.clone());
        if let Some(main) = main {
            main.update(|main: &mut Main, tx| {
                main.reconcile_quick_history_tx(tx);
                main.refresh();
            });
        }
    }

    /// Binds the menu bar tray, made on the main thread.
    pub fn attach_tray(&self, tray: Arc<Tray>) {
        if let Ok(mut slot) = self.tray.lock() {
            *slot = Some(tray);
        }
    }

    /// Apply the privacy shield before activating the window from the tray.
    pub fn open_meetings(&self) {
        let main = self.main.lock().ok().and_then(|slot| slot.clone());
        if let Some(main) = main {
            main.update(|main: &mut Main, tx| main.open_private_meetings(tx));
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
    pub fn quit(&self) -> bool {
        let main = self.main.lock().ok().and_then(|slot| slot.clone());
        if let Some(main) = main {
            if !self.services.settings_exit.try_quit() {
                main.update(|main, _| main.notify_quit_deferred());
                return false;
            }
            crate::updater::request_explicit_quit();
            main.quit();
            true
        } else {
            false
        }
    }

    /// The tray's "Check for updates": the window comes forward on its About tab and asks the
    /// endpoint. Any thread.
    pub fn open_updates(&self) {
        let main = self.main.lock().ok().and_then(|slot| slot.clone());
        let Some(main) = main else {
            return;
        };
        main.open();
        main.update(|main: &mut Main, _tx| {
            // The About tab first, so the check's answer shows where the button was pressed.
            main.settings_ui
                .select_tab(crate::views::settings::SettingsTab::About);
            main.set_tab(crate::main_window::Tab::Settings);
            main.check_updates();
        });
    }

    /// A background check found a release: the window's banner offers it the next time it draws.
    pub fn offer_update(&self, release: crate::updater::Release) {
        self.update_inbox.put(release);
        self.deliver_update_offer();
    }

    fn deliver_update_offer(&self) {
        if let Some(handle) = self.main.lock().ok().and_then(|slot| slot.clone()) {
            let inbox = Arc::clone(&self.update_inbox);
            handle.update(move |main: &mut Main, _tx| inbox.deliver(main));
        }
    }

    /// The tray's model as it is now.
    pub fn tray_model(&self) -> TrayModel {
        tray::model(&self.services, self.ui_ja())
    }

    /// Only an idle menu needs a database query. A meter tick must not spawn
    /// a thread or fetch a history; active menu state fits entirely in memory.
    fn update_tray(&self, force_menu: bool) {
        let tray = self.tray.lock().ok().and_then(|slot| slot.clone());
        let Some(tray) = tray else {
            return;
        };
        let Ok(mut updates) = self.tray_updates.lock() else {
            return;
        };
        let Some(revision) = updates.refresh(&tray, &self.services, force_menu) else {
            return;
        };
        drop(updates);
        let services = Arc::clone(&self.services);
        let updates = Arc::clone(&self.tray_updates);
        task::spawn_blocking(move || {
            let model = tray::model(&services, wants_japanese(services.settings().ui_language));
            if let Ok(updates) = updates.lock()
                && updates.can_restore_history(revision)
                && model.meeting.is_none()
            {
                tray.set_menu(tray::menu(&model));
            }
        });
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

    /// The drawing layer's handle, while the feature has it created.
    fn overlay_handle(&self) -> Option<OverlayHandle<Overlay>> {
        self.overlay.lock().ok().and_then(|slot| slot.clone())
    }

    /// The phase the runtime last published.
    fn phase(&self) -> OverlayPhase {
        self.overlay_phase
            .lock()
            .map(|guard| *guard)
            .unwrap_or(OverlayPhase::Hidden)
    }

    /// Creates the drawing layer on the running app. Before the event loop has built the main
    /// window there is nothing to hang it on: `attach_main` does it then, so this is not an error.
    fn build_overlay(&self) -> Result<(), String> {
        if self.overlay_handle().is_some() {
            return Ok(());
        }
        let Some(main) = self.main.lock().ok().and_then(|slot| slot.clone()) else {
            return Ok(());
        };
        // A finished stroke goes to the controller, as the page's `submit_ink_stroke` did. Without
        // a controller (the runtime is still starting) a stroke is drawn and not sent.
        let stroke_handler = self.services.controller().cloned().map(|controller| {
            let handler: crate::overlay::StrokeHandler =
                Arc::new(move |points, started_ms, ended_ms| {
                    controller.send(Msg::InkStroke {
                        points,
                        started_ms,
                        ended_ms,
                    });
                });
            handler
        });
        let phase = self.phase();
        let ui_ja = self.ui_ja();
        let handle = main.overlay(move || {
            let mut overlay = Overlay::new(ui_ja);
            overlay.on_stroke = stroke_handler;
            overlay.apply(phase);
            (overlay_spec(), overlay)
        });
        if let Ok(mut slot) = self.overlay.lock() {
            *slot = Some(handle);
        }
        // The layer's first frame is up: ask for the current state, as the page's `overlayReady`
        // did, so a recording that started before the layer existed still draws.
        if let Some(controller) = self.services.controller() {
            controller.send(Msg::OverlayReady);
        }
        tracing::info!("annotations drawing layer created");
        Ok(())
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

    fn meetings_changed(&self) {
        // The coordinator already bounds level ticks. Never throttle state changes: a
        // refusal, cancelled open or completed run has no subsequent tick to correct the UI.
        let main = self.main.lock().ok().and_then(|slot| slot.clone());
        if let Some(main) = main {
            main.update(|main: &mut Main, _tx| main.meetings_changed());
        }
        self.update_tray(false);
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
        if let Some(overlay) = self.overlay_handle() {
            overlay.update(move |overlay: &mut Overlay, _tx| overlay.ui_ja = ui_ja);
        }
        let main = self.main.lock().ok().and_then(|slot| slot.clone());
        if let Some(main) = main {
            self.suggestions.sync(&self.services, &main);
            // The window takes the new settings (its strings move with the UI language) and
            // re-reads what they change: the dictionary hint, the model choice, the refiner's
            // status. The read runs on the blocking pool.
            main.update(move |main: &mut Main, tx| {
                main.reconcile_annotation_review(tx);
                main.reconcile_quick_history_tx(tx);
                main.settings_changed();
                main.refresh();
            });
        }
    }

    fn overlay_state(&self, state: OverlayPhase) {
        if let Ok(mut slot) = self.overlay_phase.lock() {
            *slot = state;
        }
        let Some(overlay) = self.overlay_handle() else {
            // The layer is created later (or not at all while the feature is off): the phase is
            // kept, and `build_overlay` starts the new layer in it.
            return;
        };
        overlay.update(move |overlay: &mut Overlay, _tx| overlay.apply(state));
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

    fn show_quick_history(&self) {
        let main = self.main.lock().ok().and_then(|slot| slot.clone());
        if let Some(main) = main {
            main.update(Main::open_quick_history);
        }
    }

    fn show_annotation_review(
        &self,
        review: murmur_runtime::host::AnnotationReview,
        settings: Arc<Settings>,
    ) -> bool {
        let Some(main) = self.main.lock().ok().and_then(|slot| slot.clone()) else {
            return false;
        };
        let budget = Duration::from_secs(1);
        let deadline = std::time::Instant::now() + budget;
        let (tx, rx) = mpsc::channel();
        main.update(move |state, transaction| {
            let accepted = std::time::Instant::now() < deadline
                && state.open_annotation_review(review, settings, transaction);
            let _ = tx.send(accepted);
        });
        rx.recv_timeout(budget).unwrap_or(false)
    }

    fn show_development_prompt(&self, original: String, language: murmur_core::Language) -> bool {
        if murmur_runtime::platform::macos::secure_input_enabled() {
            return false;
        }
        let Some(main) = self.main.lock().ok().and_then(|slot| slot.clone()) else {
            return false;
        };
        let budget = Duration::from_secs(1);
        let deadline = std::time::Instant::now() + budget;
        let (tx, rx) = mpsc::channel();
        main.update(move |state, transaction| {
            // A delayed shell update must not unexpectedly open a private transcript.
            let accepted = std::time::Instant::now() < deadline
                && state.open_development_prompt(original, language, transaction);
            let _ = tx.send(accepted);
        });
        rx.recv_timeout(budget).unwrap_or(false)
    }

    fn create_overlay(&self) -> Result<(), String> {
        self.overlay_wanted.store(true, Ordering::SeqCst);
        self.build_overlay()
    }

    fn destroy_overlay(&self) {
        self.overlay_wanted.store(false, Ordering::SeqCst);
        if let Ok(mut slot) = self.overlay.lock()
            && let Some(overlay) = slot.take()
        {
            // Closing is Rune's destroy: the event loop drops the native panel on its next turn.
            overlay.close();
            tracing::info!("annotations drawing layer destroyed");
        }
    }

    fn show_overlay(&self) {
        if let Some(overlay) = self.overlay_handle() {
            overlay.show();
        }
    }

    fn hide_overlay(&self) {
        if let Some(overlay) = self.overlay_handle() {
            overlay.hide();
        }
    }

    fn set_overlay_interactive(&self, interactive: bool) {
        let Some(overlay) = self.overlay_handle() else {
            return;
        };
        // Shift held: the whole display takes the pointer. Released: every click goes through to
        // the app below again, as the Tauri panel's `ignoresMouseEvents` did.
        overlay.set_input(if interactive {
            OverlayInput::All
        } else {
            OverlayInput::None
        });
        overlay.update(move |overlay: &mut Overlay, _tx| overlay.interactive = interactive);
    }

    /// Replaces the menu. `rune::Tray::set_menu` may be called from any thread.
    fn refresh_tray(&self) {
        self.update_tray(true);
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
