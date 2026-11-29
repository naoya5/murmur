//! Reading the real AppKit state back through `objc2`.
//!
//! This is the only part of the PoC Rune does not cover. Rune exposes no `NSWindow` or `NSPanel`
//! accessor and re-exports neither `objc2` nor `objc2-app-kit` (`crates/rune/src/lib.rs`), so an
//! app reads native state itself: the same `objc2` 0.6 / `objc2-app-kit` 0.3 versions Rune builds
//! its panel with, matching on the CGWindowID Rune hands out (`OverlayCreated::window_number`).
//!
//! Nothing here *sets* native state: the pill's non-activating panel, its Liquid Glass material, its
//! capture exclusion and its all-Spaces behaviour all come from Rune's own options. This module only
//! prints what those options produced, so the Go/No-Go claims can be checked on a real machine
//! instead of trusted.

use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSWindow, NSWindowCollectionBehavior, NSWindowSharingType, NSWindowStyleMask,
};

/// What a Rune overlay's panel actually is, read from AppKit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Panel {
    /// The CGWindowID the panel was found by.
    pub window_number: isize,
    /// `NSWindowStyleMask::NonactivatingPanel`: a click never activates the app.
    pub nonactivating_panel: bool,
    /// Whether the panel may become key. A pill must not.
    pub can_become_key: bool,
    /// `NSWindowSharingType::None`: screen capture clients see nothing of it.
    pub excluded_from_capture: bool,
    /// `NSWindowCollectionBehavior::CanJoinAllSpaces`: it follows the user across Spaces.
    pub all_spaces: bool,
    /// `NSWindow.ignoresMouseEvents`: clicks outside the capsule pass through.
    pub ignores_mouse_events: bool,
    /// `NSWindow.Level` (status level is 25).
    pub level: NSWindowLevel,
    pub visible: bool,
}

/// `objc2-app-kit`'s window level is an `NSInteger`.
type NSWindowLevel = isize;

/// Reads the panel for `window_number`, or `None` when it is not ours or the call is off the main
/// thread (AppKit may only be read there).
pub fn describe(window_number: u32) -> Option<Panel> {
    let mtm = MainThreadMarker::new()?;
    let windows = NSApplication::sharedApplication(mtm).windows();
    for index in 0..windows.count() {
        let window = windows.objectAtIndex(index);
        if window.windowNumber() == window_number as isize {
            return Some(read(&window));
        }
    }
    None
}

fn read(window: &NSWindow) -> Panel {
    let style = window.styleMask();
    let behavior = window.collectionBehavior();
    Panel {
        window_number: window.windowNumber(),
        nonactivating_panel: style.contains(NSWindowStyleMask::NonactivatingPanel),
        can_become_key: window.canBecomeKeyWindow(),
        excluded_from_capture: window.sharingType() == NSWindowSharingType::None,
        all_spaces: behavior.contains(NSWindowCollectionBehavior::CanJoinAllSpaces),
        ignores_mouse_events: window.ignoresMouseEvents(),
        level: window.level(),
        visible: window.isVisible(),
    }
}

impl Panel {
    /// One line per read, so a run's output is the evidence.
    pub fn report(&self, who: &str) {
        eprintln!(
            "macos: {who} window {}: nonactivating_panel={} can_become_key={} shared_none={} \
             all_spaces={} ignores_mouse={} level={} visible={}",
            self.window_number,
            self.nonactivating_panel,
            self.can_become_key,
            self.excluded_from_capture,
            self.all_spaces,
            self.ignores_mouse_events,
            self.level,
            self.visible
        );
    }

    /// True when the panel satisfies every Murmur pill requirement this PoC can read back.
    pub fn meets_pill_requirements(&self) -> bool {
        self.nonactivating_panel
            && !self.can_become_key
            && self.excluded_from_capture
            && self.all_spaces
    }
}

/// Prints what the overlay's panel turned out to be, by the window number Rune reported.
pub fn report_panel(who: &str, window_number: Option<u32>) {
    let Some(number) = window_number else {
        eprintln!("macos: {who}: Rune reported no window number");
        return;
    };
    match describe(number) {
        Some(panel) => {
            panel.report(who);
            if !panel.meets_pill_requirements() {
                eprintln!("macos: {who}: the panel misses a pill requirement, see the line above");
            }
        }
        None => {
            eprintln!("macos: {who}: no NSWindow for CGWindowID {number} (off the main thread?)")
        }
    }
}
