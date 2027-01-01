//! Adapter: hotkeys, on top of `global-hotkey`.
//!
//! Registers the main hotkey, an optional alternate hotkey, the annotations hotkey and the
//! translation and quick-history hotkeys (each only while its feature is on) and plain Esc. Press
//! and release are reported separately so push-to-talk can work. Active shortcuts must differ.
//!
//! The shell owns the main thread: macOS installs and removes keyboard shortcuts with Carbon on
//! it, so the manager is created in `new` (the shell calls it during setup on the main thread)
//! and every later register and unregister call is dispatched there through
//! `MainThreadDispatch` and waits for it, as the Tauri global-shortcut plugin used to do. Events
//! arrive on the main thread through one process-wide handler and are routed by hotkey id.

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use global_hotkey::hotkey::{Code, HotKey};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::host::MainThreadDispatch;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyEvent {
    MainDown,
    MainUp,
    AlternateDown,
    AlternateUp,
    /// The annotations hotkey went down (press to start, press again to stop; no release event).
    Annotations,
    /// The translation hotkey (records Japanese for translation, like the main hotkey).
    TranslateDown,
    TranslateUp,
    QuickHistory,
    ModeDown(ModeChord),
    ModeUp(ModeChord),
    Esc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeChord {
    pub mode: u64,
    pub physical: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum HotkeyError {
    #[error("invalid accelerator: {0}")]
    Invalid(String),
    #[error("the key is already used by another Murmur shortcut")]
    Conflict,
    #[error("could not register the shortcut (another app may own it): {0}")]
    Register(String),
}

type Callback = Arc<dyn Fn(HotkeyEvent) + Send + Sync>;

/// What to report for one registered hotkey.
#[derive(Debug)]
struct Bindings {
    down: HotkeyEvent,
    up: Option<HotkeyEvent>,
    held: bool,
    session: Arc<()>,
}

impl Bindings {
    fn in_use(&self) -> bool {
        self.held || Arc::strong_count(&self.session) != 1
    }

    fn event(&mut self, state: HotKeyState) -> Option<HotkeyEvent> {
        if matches!(self.down, HotkeyEvent::ModeDown(_)) {
            let pressed = state == HotKeyState::Pressed;
            // Autorepeat must not stop a toggle recording; a release without a matching
            // registered press must never end another recording.
            if self.held == pressed {
                return None;
            }
            self.held = pressed;
        }
        match state {
            HotKeyState::Pressed => Some(self.down),
            HotKeyState::Released => self.up,
        }
    }
}

#[derive(Default)]
struct State {
    main: Option<HotKey>,
    alternate: Option<HotKey>,
    annotations: Option<HotKey>,
    translate: Option<HotKey>,
    quick_history: Option<HotKey>,
    modes: BTreeMap<u32, (u64, HotKey)>,
    esc: bool,
    /// While suspended, nothing is registered with the system; `resume` restores it all.
    suspended: bool,
}

/// Cheap to share: all state is behind one mutex.
pub struct Hotkeys {
    main_thread: Arc<dyn MainThreadDispatch>,
    /// `None` when the system manager could not be created: every setter then reports
    /// `Register`, and the app keeps running without hotkeys.
    manager: Option<Arc<GlobalHotKeyManager>>,
    state: Mutex<State>,
    // Read by the UI without acquiring the main-thread dispatch/registration lock.
    start_failures: Mutex<BTreeMap<u64, String>>,
}

/// The process-wide id -> callbacks table. `global-hotkey` delivers every event to one handler,
/// and an id is a pure function of modifiers and key, so one table serves every instance.
static ROUTES: OnceLock<Mutex<BTreeMap<u32, Bindings>>> = OnceLock::new();

fn routes() -> &'static Mutex<BTreeMap<u32, Bindings>> {
    ROUTES.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Installs the process-wide event handler once; every instance shares it.
fn install_handler(on_event: Callback) {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        let action = {
            let mut table = routes().lock().unwrap_or_else(|p| p.into_inner());
            table
                .get_mut(&event.id())
                .and_then(|b| b.event(event.state()))
        };
        if let Some(action) = action {
            on_event(action);
        }
    }));
}

fn esc_hotkey() -> HotKey {
    HotKey::new(None, Code::Escape)
}

/// Parse and validate an accelerator such as `Alt+Space` or `Cmd+Shift+D`.
/// A bare key is only allowed for function keys, so normal typing keeps working.
pub fn parse_accelerator(accelerator: &str) -> Result<HotKey, HotkeyError> {
    let hotkey = HotKey::from_str(accelerator)
        .map_err(|e| HotkeyError::Invalid(format!("{accelerator}: {e}")))?;
    let is_function_key = {
        let name = format!("{:?}", hotkey.key);
        name.strip_prefix('F')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    if hotkey.mods.is_empty() && !is_function_key {
        return Err(HotkeyError::Invalid(format!(
            "{accelerator}: needs a modifier key"
        )));
    }
    Ok(hotkey)
}

impl Hotkeys {
    /// Must run on the shell's main thread (macOS installs the Carbon handler there).
    pub fn new(
        main_thread: Arc<dyn MainThreadDispatch>,
        on_event: Arc<dyn Fn(HotkeyEvent) + Send + Sync>,
    ) -> Hotkeys {
        install_handler(Arc::clone(&on_event));
        let manager = match GlobalHotKeyManager::new() {
            Ok(manager) => Some(Arc::new(manager)),
            Err(error) => {
                tracing::error!(%error, "the global hotkey manager did not start");
                None
            }
        };
        Hotkeys {
            main_thread,
            manager,
            state: Mutex::new(State::default()),
            start_failures: Mutex::new(BTreeMap::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A poisoned lock only means another thread panicked; the data is still consistent.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs one register or unregister call on the shell's main thread and waits for it.
    fn on_main_thread(&self, hotkey: HotKey, register: bool) -> Result<(), HotkeyError> {
        let Some(manager) = self.manager.clone() else {
            return Err(HotkeyError::Register(
                "the hotkey manager did not start".to_owned(),
            ));
        };
        let cleanup_manager = manager.clone();
        dispatch_key(
            self.main_thread.as_ref(),
            register,
            move || {
                if register {
                    manager.register(hotkey)
                } else {
                    manager.unregister(hotkey)
                }
                .map_err(|e| e.to_string())
            },
            move || {
                if let Err(error) = cleanup_manager.unregister(hotkey) {
                    tracing::warn!(%error,"could not release expired shortcut");
                }
            },
        )
    }

    fn register(
        &self,
        hotkey: HotKey,
        down: HotkeyEvent,
        up: Option<HotkeyEvent>,
    ) -> Result<(), HotkeyError> {
        self.on_main_thread(hotkey, true)?;
        let mut table = routes()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        table.insert(
            hotkey.id(),
            Bindings {
                down,
                up,
                held: false,
                session: Arc::new(()),
            },
        );
        Ok(())
    }

    fn unregister(&self, hotkey: HotKey) {
        let _ = self.on_main_thread(hotkey, false);
        let mut table = routes()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        table.remove(&hotkey.id());
    }

    /// Replace the main hotkey. On failure the old one stays registered.
    pub fn set_main(&self, accelerator: &str) -> Result<(), HotkeyError> {
        let new = parse_accelerator(accelerator)?;
        let mut state = self.lock();
        if state.modes.contains_key(&new.id())
            || [
                state.alternate,
                state.annotations,
                state.translate,
                state.quick_history,
            ]
            .contains(&Some(new))
        {
            return Err(HotkeyError::Conflict);
        }
        if state.main == Some(new) {
            return Ok(());
        }
        if !state.suspended {
            self.register(new, HotkeyEvent::MainDown, Some(HotkeyEvent::MainUp))?;
            if let Some(old) = state.main {
                self.unregister(old);
            }
        }
        state.main = Some(new);
        Ok(())
    }

    /// Set or clear the alternate hotkey. On failure the old one stays registered.
    pub fn set_alternate(&self, accelerator: Option<&str>) -> Result<(), HotkeyError> {
        let new = accelerator.map(parse_accelerator).transpose()?;
        let mut state = self.lock();
        if new.is_some_and(|k| state.modes.contains_key(&k.id()))
            || new.is_some()
                && [
                    state.main,
                    state.annotations,
                    state.translate,
                    state.quick_history,
                ]
                .contains(&new)
        {
            return Err(HotkeyError::Conflict);
        }
        if new == state.alternate {
            return Ok(());
        }
        if !state.suspended {
            if let Some(new) = new {
                self.register(
                    new,
                    HotkeyEvent::AlternateDown,
                    Some(HotkeyEvent::AlternateUp),
                )?;
            }
            if let Some(old) = state.alternate {
                self.unregister(old);
            }
        }
        state.alternate = new;
        Ok(())
    }

    /// Set or clear the annotations hotkey (cleared while the feature is off). On failure the
    /// old one stays registered.
    pub fn set_annotations(&self, accelerator: Option<&str>) -> Result<(), HotkeyError> {
        let new = accelerator.map(parse_accelerator).transpose()?;
        let mut state = self.lock();
        if new.is_some_and(|k| state.modes.contains_key(&k.id()))
            || new.is_some()
                && [
                    state.main,
                    state.alternate,
                    state.translate,
                    state.quick_history,
                ]
                .contains(&new)
        {
            return Err(HotkeyError::Conflict);
        }
        if new == state.annotations {
            return Ok(());
        }
        if !state.suspended {
            if let Some(new) = new {
                self.register(new, HotkeyEvent::Annotations, None)?;
            }
            if let Some(old) = state.annotations {
                self.unregister(old);
            }
        }
        state.annotations = new;
        Ok(())
    }

    /// Set or clear the translation hotkey (cleared while the feature is off). On failure the
    /// old one stays registered.
    pub fn set_translate(&self, accelerator: Option<&str>) -> Result<(), HotkeyError> {
        let new = accelerator.map(parse_accelerator).transpose()?;
        let mut state = self.lock();
        if new.is_some_and(|k| state.modes.contains_key(&k.id()))
            || new.is_some()
                && [
                    state.main,
                    state.alternate,
                    state.annotations,
                    state.quick_history,
                ]
                .contains(&new)
        {
            return Err(HotkeyError::Conflict);
        }
        if new == state.translate {
            return Ok(());
        }
        if !state.suspended {
            if let Some(new) = new {
                self.register(
                    new,
                    HotkeyEvent::TranslateDown,
                    Some(HotkeyEvent::TranslateUp),
                )?;
            }
            if let Some(old) = state.translate {
                self.unregister(old);
            }
        }
        state.translate = new;
        Ok(())
    }

    /// Registers the fixed, opt-in copy-only history shortcut.
    pub fn set_quick_history(&self, on: bool) -> Result<(), HotkeyError> {
        let key = parse_accelerator(murmur_core::settings::QUICK_HISTORY_HOTKEY)?;
        let mut state = self.lock();
        if state.quick_history.is_some() == on {
            return Ok(());
        }
        if on && state.modes.contains_key(&key.id())
            || on
                && [
                    state.main,
                    state.alternate,
                    state.annotations,
                    state.translate,
                ]
                .contains(&Some(key))
        {
            return Err(HotkeyError::Conflict);
        }
        if !state.suspended {
            if on {
                self.register(key, HotkeyEvent::QuickHistory, None)?;
            } else {
                self.unregister(key);
            }
        }
        state.quick_history = on.then_some(key);
        Ok(())
    }

    pub fn mode_unavailable(&self, id: u64, shortcut: &str) -> bool {
        self.start_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&id)
            .is_some_and(|key| same_shortcut(key, shortcut))
    }

    /// Unavailable shortcuts after relaunch are independent: don't take down healthy keys
    /// because another application acquired just one while Murmur was closed.
    pub fn restore_modes(&self, modes: &murmur_core::settings::DictationModes) {
        let mut state = self.lock();
        let failures = restore_individually(modes, |id, text| {
            let key = parse_accelerator(text)?;
            let chord = ModeChord {
                mode: id,
                physical: key.id(),
            };
            if [
                state.main,
                state.alternate,
                state.annotations,
                state.translate,
                state.quick_history,
            ]
            .contains(&Some(key))
                || state.modes.contains_key(&key.id())
            {
                return Err(HotkeyError::Conflict);
            }
            self.register(
                key,
                HotkeyEvent::ModeDown(chord),
                Some(HotkeyEvent::ModeUp(chord)),
            )?;
            state.modes.insert(key.id(), (id, key));
            Ok(())
        });
        *self
            .start_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = failures;
    }

    /// The same binding that admitted the press must remain routable until the session ends,
    /// even after a toggle key has been physically released. No permanent registration on drop.
    pub fn pin_mode(&self, chord: ModeChord) -> Option<Arc<()>> {
        let table = routes().lock().unwrap_or_else(|p| p.into_inner());
        let binding = table.get(&chord.physical)?;
        (binding.down == HotkeyEvent::ModeDown(chord)).then(|| binding.session.clone())
    }

    /// Reserve new system keys first, but keep their routes invisible until persistence
    /// succeeds. A failed OS registration or disk write leaves the old routes intact.
    pub fn commit_modes<E: From<HotkeyError>>(
        &self,
        modes: &murmur_core::settings::DictationModes,
        retry: Option<u64>,
        persist: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        let mut state = self.lock();
        let mut failures = self
            .start_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        failures.retain(|id, key| {
            retry != Some(*id)
                && modes.entries.iter().any(|m| {
                    m.id == *id && m.shortcut.as_deref().is_some_and(|s| same_shortcut(s, key))
                })
        });
        let mut desired = BTreeMap::new();
        for entry in &modes.entries {
            if !failures.contains_key(&entry.id)
                && let Some(text) = &entry.shortcut
            {
                let key = parse_accelerator(text)?;
                if desired.insert(key.id(), (entry.id, key)).is_some() {
                    return Err(HotkeyError::Conflict.into());
                }
            }
        }
        if desired == state.modes {
            persist()?;
            *self
                .start_failures
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = failures;
            return Ok(());
        }
        if state.suspended {
            return Err(HotkeyError::Register(
                "finish recording the shortcut before saving".into(),
            )
            .into());
        }
        if [
            state.main,
            state.alternate,
            state.annotations,
            state.translate,
            state.quick_history,
        ]
        .into_iter()
        .flatten()
        .any(|key| desired.contains_key(&key.id()))
        {
            return Err(HotkeyError::Conflict.into());
        }
        commit_mode_routes(
            &state.modes,
            &desired,
            routes(),
            |key| self.on_main_thread(key, true),
            |key| self.unregister(key),
            persist,
        )?;
        state.modes = desired;
        *self
            .start_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = failures;
        Ok(())
    }

    /// Turn plain Esc on or off. Esc is only registered while a session is active, so other
    /// apps keep their Esc the rest of the time.
    pub fn set_esc(&self, on: bool) -> Result<(), HotkeyError> {
        let mut state = self.lock();
        if state.esc == on {
            return Ok(());
        }
        if !state.suspended {
            if on {
                self.register(esc_hotkey(), HotkeyEvent::Esc, None)?;
            } else {
                self.unregister(esc_hotkey());
            }
        }
        state.esc = on;
        Ok(())
    }

    /// Unregister everything while the key recorder listens for a new combination.
    pub fn suspend(&self) -> Result<(), HotkeyError> {
        let mut state = self.lock();
        if state.suspended {
            return Ok(());
        }
        {
            let mut table = routes().lock().unwrap_or_else(|p| p.into_inner());
            if table.values().any(Bindings::in_use) {
                return Err(HotkeyError::Register(
                    "finish recording before suspending shortcuts".into(),
                ));
            }
            // Pin admission and suspension share this lock. No late event can acquire a pin.
            table.retain(|id, _| !state.modes.contains_key(id));
        }
        for hotkey in [
            state.main,
            state.alternate,
            state.annotations,
            state.translate,
            state.quick_history,
        ]
        .into_iter()
        .flatten()
        {
            self.unregister(hotkey);
        }
        for (_, key) in state.modes.values() {
            self.unregister(*key);
        }
        if state.esc {
            self.unregister(esc_hotkey());
        }
        state.suspended = true;
        Ok(())
    }

    /// Register again what `suspend` removed. Stops at the first failure and reports it; the
    /// entries that did register stay registered.
    pub fn resume(&self) -> Result<(), HotkeyError> {
        let mut state = self.lock();
        if !state.suspended {
            return Ok(());
        }
        state.suspended = false;
        let mut first_error = None;
        let mut note = |result: Result<(), HotkeyError>| {
            if let Err(e) = result {
                first_error.get_or_insert(e);
            }
        };
        if let Some(main) = state.main {
            note(self.register(main, HotkeyEvent::MainDown, Some(HotkeyEvent::MainUp)));
        }
        if let Some(alternate) = state.alternate {
            note(self.register(
                alternate,
                HotkeyEvent::AlternateDown,
                Some(HotkeyEvent::AlternateUp),
            ));
        }
        if let Some(annotations) = state.annotations {
            note(self.register(annotations, HotkeyEvent::Annotations, None));
        }
        if let Some(translate) = state.translate {
            note(self.register(
                translate,
                HotkeyEvent::TranslateDown,
                Some(HotkeyEvent::TranslateUp),
            ));
        }
        if let Some(history) = state.quick_history {
            note(self.register(history, HotkeyEvent::QuickHistory, None));
        }
        let (failed, result) = resume_mode_keys(&mut state.modes, |chord, key| {
            self.register(
                key,
                HotkeyEvent::ModeDown(chord),
                Some(HotkeyEvent::ModeUp(chord)),
            )
        });
        // Never hold the UI's status lock while dispatching to the main thread.
        self.start_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .extend(failed);
        note(result);
        if state.esc {
            note(self.register(esc_hotkey(), HotkeyEvent::Esc, None));
        }
        first_error.map_or(Ok(()), Err)
    }
}

/// A main-queue timeout does not cancel its queued closure. Never leave behind a reservation
/// after its owner returned failure: skip before admission, or undo a late successful install
/// on the same serial queue. Retirement still executes in queue order to free the old key.
fn dispatch_key(
    thread: &dyn MainThreadDispatch,
    register: bool,
    operation: impl FnOnce() -> Result<(), String> + Send + 'static,
    undo: impl FnOnce() + Send + 'static,
) -> Result<(), HotkeyError> {
    enum Progress {
        Waiting,
        Running,
        Complete(Result<(), String>),
        Abandoned,
    }
    let progress = Arc::new(Mutex::new(Progress::Waiting));
    let worker = progress.clone();
    let queued = thread.run(Box::new(move || {
        {
            let mut state = worker.lock().unwrap_or_else(|p| p.into_inner());
            if register && matches!(*state, Progress::Abandoned) {
                return;
            }
            *state = Progress::Running;
        }
        let result = operation();
        let mut state = worker.lock().unwrap_or_else(|p| p.into_inner());
        if matches!(*state, Progress::Abandoned) && register && result.is_ok() {
            drop(state);
            undo();
        } else {
            *state = Progress::Complete(result);
        }
    }));
    let mut state = progress.lock().unwrap_or_else(|p| p.into_inner());
    match std::mem::replace(&mut *state, Progress::Abandoned) {
        Progress::Complete(actual) => actual.map_err(HotkeyError::Register),
        _ => Err(HotkeyError::Register(queued.err().unwrap_or_else(|| {
            "the main thread did not run the shortcut call".into()
        }))),
    }
}

fn same_shortcut(a: &str, b: &str) -> bool {
    a == b
        || parse_accelerator(a)
            .ok()
            .zip(parse_accelerator(b).ok())
            .is_some_and(|(a, b)| a == b)
}

/// After resuming, the map must describe OS reservations that actually succeeded.
/// Keep failed choices in the displayed configuration; saving that mode can retry.
fn resume_mode_keys(
    live: &mut ModeKeys,
    mut register: impl FnMut(ModeChord, HotKey) -> Result<(), HotkeyError>,
) -> (BTreeMap<u64, String>, Result<(), HotkeyError>) {
    let mut failed = BTreeMap::new();
    let mut first = None;
    live.retain(|&physical, (mode, key)| {
        if let Err(error) = register(
            ModeChord {
                mode: *mode,
                physical,
            },
            *key,
        ) {
            first.get_or_insert(error);
            failed.insert(*mode, key.to_string());
            false
        } else {
            true
        }
    });
    (failed, first.map_or(Ok(()), Err))
}

fn restore_individually(
    modes: &murmur_core::settings::DictationModes,
    mut reserve: impl FnMut(u64, &str) -> Result<(), HotkeyError>,
) -> BTreeMap<u64, String> {
    let mut failed = BTreeMap::new();
    for entry in &modes.entries {
        if let Some(key) = &entry.shortcut
            && let Err(error) = reserve(entry.id, key)
        {
            tracing::warn!(%error, mode_id=entry.id, "a saved mode shortcut is unavailable");
            failed.insert(entry.id, key.clone());
        }
    }
    failed
}

type ModeKeys = BTreeMap<u32, (u64, HotKey)>;

fn commit_mode_routes<E: From<HotkeyError>>(
    old: &ModeKeys,
    desired: &ModeKeys,
    routes: &Mutex<BTreeMap<u32, Bindings>>,
    mut reserve: impl FnMut(HotKey) -> Result<(), HotkeyError>,
    mut remove: impl FnMut(HotKey),
    persist: impl FnOnce() -> Result<(), E>,
) -> Result<(), E> {
    let mut fresh = Vec::new();
    for (id, (_, key)) in desired {
        if !old.contains_key(id) {
            if let Err(error) = reserve(*key) {
                for key in fresh {
                    remove(key);
                }
                return Err(error.into());
            }
            fresh.push(*key);
        }
    }
    let result = {
        let mut table = routes.lock().unwrap_or_else(|p| p.into_inner());
        let retired = old.iter().filter(|(id, old)| desired.get(id) != Some(*old));
        // Do not strand a held push-to-talk key by removing its release notification.
        if retired
            .clone()
            .any(|(id, _)| table.get(id).is_some_and(|b| b.in_use()))
        {
            Err(HotkeyError::Register("release the mode shortcut before changing it".into()).into())
        } else {
            persist().map(|()| {
                for (id, _) in retired {
                    table.remove(id);
                }
                for (&id, &(mode, _)) in desired {
                    table.entry(id).or_insert_with(|| {
                        let chord = ModeChord { mode, physical: id };
                        Bindings {
                            down: HotkeyEvent::ModeDown(chord),
                            up: Some(HotkeyEvent::ModeUp(chord)),
                            held: false,
                            session: Arc::new(()),
                        }
                    });
                }
            })
        }
    };
    if let Err(error) = result {
        for key in fresh {
            remove(key);
        }
        return Err(error);
    }
    for (id, (_, key)) in old {
        if !desired.contains_key(id) {
            remove(*key);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_routes_keep_old_release_on_key_or_disk_failure_and_ignore_repeats() {
        let f1 = parse_accelerator("Ctrl+F1").unwrap();
        let f2 = parse_accelerator("Ctrl+F2").unwrap();
        let old = BTreeMap::from([(f1.id(), (1, f1))]);
        let desired = BTreeMap::from([(f2.id(), (2, f2))]);
        let routes = Mutex::new(BTreeMap::new());
        let ok = || Ok::<(), HotkeyError>(());
        commit_mode_routes(&ModeKeys::new(), &old, &routes, |_| Ok(()), |_| {}, ok).unwrap();
        let send = |key: HotKey, state| {
            routes
                .lock()
                .unwrap()
                .get_mut(&key.id())
                .and_then(|b| b.event(state))
        };
        let chord = ModeChord {
            mode: 1,
            physical: f1.id(),
        };
        assert_eq!(send(f1, HotKeyState::Released), None);
        assert_eq!(
            send(f1, HotKeyState::Pressed),
            Some(HotkeyEvent::ModeDown(chord))
        );
        assert_eq!(send(f1, HotKeyState::Pressed), None);
        let mut released = vec![];
        assert!(
            commit_mode_routes(
                &old,
                &desired,
                &routes,
                |_| Ok(()),
                |k| released.push(k),
                || -> Result<(), HotkeyError> { panic!("held key") }
            )
            .is_err()
        );
        assert_eq!(released, [f2]);
        assert_eq!(
            send(f1, HotKeyState::Released),
            Some(HotkeyEvent::ModeUp(chord))
        );
        assert!(
            commit_mode_routes(
                &old,
                &desired,
                &routes,
                |_| Err(HotkeyError::Conflict),
                |_| panic!("no fresh keys"),
                || -> Result<(), HotkeyError> { panic!("unavailable key") }
            )
            .is_err()
        );
        assert!(
            commit_mode_routes(
                &old,
                &desired,
                &routes,
                |_| Ok(()),
                |k| assert_eq!(k, f2),
                || Err(HotkeyError::Register("disk".into()))
            )
            .is_err()
        );
        assert!(routes.lock().unwrap().contains_key(&f1.id()));
        assert!(!routes.lock().unwrap().contains_key(&f2.id()));
        commit_mode_routes(
            &old,
            &desired,
            &routes,
            |_| Ok(()),
            |k| assert_eq!(k, f1),
            ok,
        )
        .unwrap();
        assert!(send(f1, HotKeyState::Pressed).is_none());
        assert!(matches!(
            send(f2, HotKeyState::Pressed),
            Some(HotkeyEvent::ModeDown(ModeChord { mode: 2, .. }))
        ));
    }

    #[test]
    fn recording_pin_survives_physical_key_up_and_preserves_stop_for_both_record_modes() {
        use murmur_core::session::{Event, Machine, State as Session};
        use murmur_core::settings::RecordMode;
        for mode in [RecordMode::Toggle, RecordMode::PushToTalk] {
            let key = parse_accelerator("F6").unwrap();
            let keys = ModeKeys::from([(key.id(), (12, key))]);
            let routes = Mutex::new(BTreeMap::new());
            let mut machine = Machine::new();
            let ok = || Ok::<(), HotkeyError>(());
            commit_mode_routes(&ModeKeys::new(), &keys, &routes, |_| Ok(()), |_| {}, ok).unwrap();
            let send = |machine: &mut Machine, time, state| {
                let event = routes
                    .lock()
                    .unwrap()
                    .get_mut(&key.id())
                    .unwrap()
                    .event(state)
                    .unwrap();
                machine.step(
                    match event {
                        HotkeyEvent::ModeDown(_) => Event::HotkeyDown { mode, refine: None },
                        HotkeyEvent::ModeUp(_) => Event::HotkeyUp,
                        _ => unreachable!(),
                    },
                    time,
                );
            };
            send(&mut machine, 0, HotKeyState::Pressed);
            let pin = routes
                .lock()
                .unwrap()
                .get(&key.id())
                .unwrap()
                .session
                .clone();
            assert!(matches!(machine.state(), Session::Recording(_)));
            send(&mut machine, 500, HotKeyState::Released);
            assert!(
                commit_mode_routes(&keys, &ModeKeys::new(), &routes, |_| Ok(()), |_| {}, ok)
                    .is_err()
            );
            if mode == RecordMode::Toggle {
                assert!(matches!(machine.state(), Session::Recording(_)));
                send(&mut machine, 1000, HotKeyState::Pressed);
                send(&mut machine, 1100, HotKeyState::Released);
            }
            assert!(matches!(machine.state(), Session::Transcribing(_)));
            drop(pin);
            commit_mode_routes(&keys, &ModeKeys::new(), &routes, |_| Ok(()), |_| {}, ok).unwrap();
        }
    }

    #[test]
    fn relaunch_isolates_one_unavailable_key_without_modifying_saved_modes() {
        use murmur_core::settings::{DictationModes, DictationStyle};
        let mut modes = DictationModes::default();
        for (name, key) in [("Mail", "F5"), ("Dev", "F6")] {
            modes.save_mode(None, name, DictationStyle::Plain).unwrap();
            modes.entries.last_mut().unwrap().shortcut = Some(key.into());
        }
        let before = modes.clone();
        let mut live = Vec::new();
        let failed = restore_individually(&modes, |id, key| {
            if key == "F5" {
                Err(HotkeyError::Conflict)
            } else {
                live.push(id);
                Ok(())
            }
        });
        assert_eq!(
            failed.get(&modes.entries[0].id).map(String::as_str),
            Some("F5")
        );
        assert_eq!(live, [modes.entries[1].id]);
        assert_eq!(modes, before);
    }

    #[test]
    fn resume_drops_failed_os_ownership_so_retry_of_identical_settings_really_registers() {
        let a = parse_accelerator("Ctrl+Shift+D").unwrap();
        let b = parse_accelerator("F6").unwrap();
        let saved = ModeKeys::from([(a.id(), (1, a)), (b.id(), (2, b))]);
        let mut live = saved.clone();
        let (failed, result) = resume_mode_keys(&mut live, |_, key| {
            if key == a {
                Err(HotkeyError::Conflict)
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert!(same_shortcut(&failed[&1], "Shift+Control+KeyD"));
        assert!(!live.contains_key(&a.id()));
        assert!(live.contains_key(&b.id()));
        let mut reacquired = vec![];
        commit_mode_routes(
            &live,
            &saved,
            &Mutex::new(BTreeMap::new()),
            |key| {
                reacquired.push(key);
                Ok(())
            },
            |_| {},
            || Ok::<(), HotkeyError>(()),
        )
        .unwrap();
        assert_eq!(reacquired, [a]);
    }

    #[test]
    fn delayed_main_queue_never_orphans_a_key_after_timeout() {
        use std::sync::mpsc;
        use std::time::Duration;
        type Job = Box<dyn FnOnce() + Send + 'static>;
        struct Delayed(Mutex<Option<Job>>);
        impl MainThreadDispatch for Delayed {
            fn run(&self, task: Job) -> Result<(), String> {
                *self.0.lock().unwrap() = Some(task);
                Err("timeout".into())
            }
        }
        let delayed = Delayed(Mutex::new(None));
        assert!(
            dispatch_key(
                &delayed,
                true,
                || panic!("expired reservation"),
                || panic!("nothing to release")
            )
            .is_err()
        );
        delayed.0.lock().unwrap().take().unwrap()();

        struct Started(Mutex<mpsc::Receiver<()>>);
        impl MainThreadDispatch for Started {
            fn run(&self, task: Job) -> Result<(), String> {
                std::thread::spawn(task);
                self.0
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap();
                Err("timeout".into())
            }
        }
        let (entered, admitted) = mpsc::channel();
        let (go, wait) = mpsc::channel();
        let (cleanup, removed) = mpsc::channel();
        assert!(
            dispatch_key(
                &Started(Mutex::new(admitted)),
                true,
                move || {
                    entered.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(2)).unwrap();
                    Ok(())
                },
                move || cleanup.send(()).unwrap()
            )
            .is_err()
        );
        go.send(()).unwrap();
        removed.recv_timeout(Duration::from_secs(2)).unwrap();

        let (release, done) = mpsc::channel();
        assert!(
            dispatch_key(
                &delayed,
                false,
                move || {
                    release.send(()).unwrap();
                    Ok(())
                },
                || panic!("retirement must not re-register")
            )
            .is_err()
        );
        delayed.0.lock().unwrap().take().unwrap()();
        done.recv_timeout(Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn accepts_modifier_combos_and_function_keys() {
        assert_eq!(
            parse_accelerator("alt+space").unwrap(),
            parse_accelerator("Alt+Space").unwrap()
        );
        // The defaults of the feature hotkeys, registered only at start when the feature is on.
        assert!(parse_accelerator(murmur_core::settings::DEFAULT_ANNOTATIONS_HOTKEY).is_ok());
        assert!(parse_accelerator(murmur_core::settings::DEFAULT_TRANSLATE_HOTKEY).is_ok());
        assert!(parse_accelerator(murmur_core::settings::QUICK_HISTORY_HOTKEY).is_ok());
        assert!(parse_accelerator("CommandOrControl+Shift+D").is_ok());
        assert!(parse_accelerator("F5").is_ok());
        assert!(parse_accelerator("Ctrl+Option+KeyM").is_ok());
    }

    #[test]
    fn rejects_bare_keys_and_garbage() {
        for input in ["A", "Escape", "", "Alt+", "Alt+NoSuchKey", "Alt+A+B"] {
            assert!(
                matches!(parse_accelerator(input), Err(HotkeyError::Invalid(_))),
                "{input:?}"
            );
        }
    }
}
