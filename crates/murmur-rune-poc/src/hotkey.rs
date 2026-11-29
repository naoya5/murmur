//! The global hotkey, through the `global-hotkey` crate: the same crate the app registers its
//! hotkeys with (`crates/murmur-runtime/src/adapters/hotkeys.rs`), so the PoC and the app agree.
//!
//! Rune also has its own registration (`App::global_shortcut`, Carbon `RegisterEventHotKey`), which
//! needs no Accessibility permission either; the PoC keeps the crate path because it is independent
//! of the UI runtime and is what the migration plan already names.

use crate::Shared;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::time::Duration;

/// How long the listener sleeps between drains of the event channel (G5: every wait is bounded).
const TICK: Duration = Duration::from_millis(40);

/// Keeps the registration alive: dropping it unregisters the hotkey.
pub struct HotKeys {
    _manager: GlobalHotKeyManager,
    hotkey: HotKey,
}

/// Registers the recording hotkey. Must run on the main thread on macOS.
pub fn install(share: Shared) -> Option<HotKeys> {
    let manager = match GlobalHotKeyManager::new() {
        Ok(manager) => manager,
        Err(error) => {
            eprintln!("hotkey: {error}");
            return None;
        }
    };
    // Control+Shift+Space: Murmur's own default is configurable; this avoids the system shortcuts
    // (Option+Space switches input source) so the PoC never steals one.
    let hotkey = HotKey::new(Some(Modifiers::CONTROL | Modifiers::SHIFT), Code::Space);
    if let Err(error) = manager.register(hotkey) {
        eprintln!("hotkey: {error}");
        return None;
    }
    let id = hotkey.id();
    std::thread::spawn(move || listen(id, share));
    Some(HotKeys {
        _manager: manager,
        hotkey,
    })
}

impl HotKeys {
    /// The accelerator this process listens for.
    pub fn hotkey(&self) -> HotKey {
        self.hotkey
    }
}

/// Drains the hotkey channel. The thread lives as long as the process: the app quits the whole
/// process, and `global-hotkey` drops its channel with it.
fn listen(id: u32, share: Shared) {
    let events = GlobalHotKeyEvent::receiver();
    loop {
        while let Ok(event) = events.try_recv() {
            if event.id() == id && event.state() == HotKeyState::Pressed {
                share.cycle();
            }
        }
        std::thread::sleep(TICK);
    }
}
