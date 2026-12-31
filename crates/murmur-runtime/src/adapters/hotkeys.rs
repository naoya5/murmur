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
#[derive(Debug, Clone, Copy)]
struct Bindings {
    down: HotkeyEvent,
    up: Option<HotkeyEvent>,
    held: bool,
}

impl Bindings {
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
        let outcome: Arc<Mutex<Option<Result<(), String>>>> = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&outcome);
        let run: Box<dyn FnOnce() + Send> = Box::new(move || {
            let result = if register {
                manager.register(hotkey)
            } else {
                manager.unregister(hotkey)
            }
            .map_err(|error| error.to_string());
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(result);
            }
        });
        self.main_thread.run(run).map_err(HotkeyError::Register)?;
        let taken = match outcome.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        match taken {
            Some(Ok(())) => Ok(()),
            Some(Err(error)) => Err(HotkeyError::Register(error)),
            None => Err(HotkeyError::Register(
                "the main thread did not run the shortcut call".to_owned(),
            )),
        }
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

    /// Reserve new system keys first, but keep their routes invisible until persistence
    /// succeeds. A failed OS registration or disk write leaves the old routes intact.
    pub fn commit_modes<E: From<HotkeyError>>(
        &self,
        modes: &murmur_core::settings::DictationModes,
        persist: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), E> {
        let mut desired = BTreeMap::new();
        for entry in &modes.entries {
            if let Some(text) = &entry.shortcut {
                let key = parse_accelerator(text)?;
                if desired.insert(key.id(), (entry.id, key)).is_some() {
                    return Err(HotkeyError::Conflict.into());
                }
            }
        }
        let mut state = self.lock();
        if desired == state.modes {
            return persist();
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
        if routes()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .any(|b| b.held)
        {
            return Err(HotkeyError::Register(
                "release the mode shortcut first".into(),
            ));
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
        for (&physical, &(mode, key)) in &state.modes {
            let chord = ModeChord { mode, physical };
            note(self.register(
                key,
                HotkeyEvent::ModeDown(chord),
                Some(HotkeyEvent::ModeUp(chord)),
            ));
        }
        if state.esc {
            note(self.register(esc_hotkey(), HotkeyEvent::Esc, None));
        }
        first_error.map_or(Ok(()), Err)
    }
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
            .any(|(id, _)| table.get(id).is_some_and(|b| b.held))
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
