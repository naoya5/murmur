//! macOS integration: permissions, secure input, privacy panes, activation policy, NSPanel.
//!
//! Guardrail G8: this file holds the ONE function per permission. The controller and the first-run
//! guide both call these functions, right before the permission is needed.

use std::ffi::c_void;
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2::runtime::Bool;
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_foundation::{NSDictionary, NSNumber, NSString};
use serde::{Deserialize, Serialize};

use crate::task;

/// Presents a single-file picker asynchronously on the AppKit thread.
/// It chooses a path only: the app must ask before reading it.
pub fn choose_haas_enrollment_clip(
    message: &str,
    on_choice: impl Fn(Option<std::path::PathBuf>) + 'static,
) -> bool {
    let Some(main) = objc2::MainThreadMarker::new() else {
        return false;
    };
    let panel = objc2_app_kit::NSOpenPanel::openPanel(main);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setResolvesAliases(false);
    panel.setMessage(Some(&NSString::from_str(message)));
    let chosen_panel = panel.clone();
    let handler = RcBlock::new(move |response: objc2_app_kit::NSModalResponse| {
        let path = if response == objc2_app_kit::NSModalResponseOK {
            chosen_panel
                .URL()
                .filter(|url| url.isFileURL())
                .and_then(|url| url.path())
                .map(|path| std::path::PathBuf::from(path.to_string()))
        } else {
            None
        };
        on_choice(path);
    });
    panel.beginWithCompletionHandler(&handler);
    true
}

/// The import picker is owned by one UI view and is independent of the
/// Haas enrollment panel. Its cancellation can be requested off the main
/// thread; only the main queue ever touches the AppKit object.
#[derive(Clone)]
pub struct ImportPickerLease(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl ImportPickerLease {
    pub fn new() -> Self {
        Self(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            false,
        )))
    }

    fn belongs_to(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }

    fn mark_cancelled(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }

    pub fn cancel(&self) {
        self.mark_cancelled();
        let lease = self.clone();
        dispatch2::DispatchQueue::main().exec_async(move || {
            // Take before cancelling so the completion block may safely reenter.
            let panel = IMPORT_PANEL.with(|slot| {
                let mut slot = slot.borrow_mut();
                if slot
                    .as_ref()
                    .is_some_and(|(owner, _)| lease.belongs_to(owner))
                {
                    slot.take().map(|(_, panel)| panel)
                } else {
                    None
                }
            });
            if let Some(panel) = panel {
                // SAFETY: AppKit main queue; only the panel owned by this lease;
                // nil sender is the documented optional parameter.
                unsafe { panel.cancel(None) };
            }
        });
    }
}

impl Default for ImportPickerLease {
    fn default() -> Self {
        Self::new()
    }
}

thread_local! {
    static IMPORT_PANEL: std::cell::RefCell<Option<(
        ImportPickerLease, objc2::rc::Retained<objc2_app_kit::NSOpenPanel>
    )>> = const { std::cell::RefCell::new(None) };
}

/// Explicit import file selection. The caller launches the bounded metadata
/// pin directly from this completion, away from AppKit's main queue. Consent
/// must not be shown until the descriptor is pinned. No source bytes here.
pub fn choose_import_audio_file(
    message: &str,
    lease: ImportPickerLease,
    on_choice: impl Fn(Option<std::path::PathBuf>) + 'static,
) -> bool {
    let Some(main) = objc2::MainThreadMarker::new() else {
        return false;
    };
    if lease.cancelled() || IMPORT_PANEL.with(|slot| slot.borrow().is_some()) {
        return false;
    }
    let panel = objc2_app_kit::NSOpenPanel::openPanel(main);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setResolvesAliases(false);
    panel.setMessage(Some(&NSString::from_str(message)));
    IMPORT_PANEL.with(|slot| *slot.borrow_mut() = Some((lease.clone(), panel.clone())));
    let chosen_panel = panel.clone();
    let handler = RcBlock::new(move |response: objc2_app_kit::NSModalResponse| {
        let current = IMPORT_PANEL.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot
                .as_ref()
                .is_some_and(|(owner, _)| lease.belongs_to(owner))
            {
                let _ = slot.take();
                true
            } else {
                false
            }
        });
        let path = if current && !lease.cancelled() && response == objc2_app_kit::NSModalResponseOK
        {
            chosen_panel
                .URL()
                .filter(|url| url.isFileURL())
                .and_then(|url| url.path())
                .map(|path| std::path::PathBuf::from(path.to_string()))
        } else {
            None
        };
        // Start only the metadata pin from this callback, not an extra UI
        // event round trip. The pin may perform VFS IO, so it must be off-main.
        on_choice(path);
    });
    panel.beginWithCompletionHandler(&handler);
    true
}

#[cfg(test)]
#[test]
fn import_panel_leases_are_distinct_and_cancellation_cannot_affect_another() {
    let first = ImportPickerLease::new();
    let old_callback = first.clone();
    let second = ImportPickerLease::new();
    first.mark_cancelled();
    assert!(old_callback.cancelled());
    assert!(!second.cancelled());
    assert!(!first.belongs_to(&second));
    assert!(first.belongs_to(&old_callback));
}

/// How long `request_microphone` waits for the user to answer the system prompt (G5).
const MICROPHONE_PROMPT_TIMEOUT: Duration = Duration::from_secs(120);

/// State of one macOS privacy permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Permission {
    Granted,
    Denied,
    NotDetermined,
}

/// Which pane of System Settings > Privacy & Security to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrivacyPane {
    Microphone,
    Accessibility,
    ScreenCapture,
    /// Where macOS 15 lists "System Audio Recording Only". Meetings names it so a refused
    /// playback capture can send the user to the right switch.
    SystemAudio,
}

impl PrivacyPane {
    fn url(self) -> &'static str {
        match self {
            PrivacyPane::Microphone => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
            }
            PrivacyPane::Accessibility => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            }
            PrivacyPane::ScreenCapture => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            }
            PrivacyPane::SystemAudio => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_AudioCapture"
            }
        }
    }
}

/// Whether this Mac can run the Meetings experiment: Apple silicon and macOS 15 or newer.
///
/// The tap symbols are marked 14.2 in the SDK; Meetings starts at 15 on purpose and Murmur's own
/// bundle floor stays 14.0. Nothing here resolves a symbol: the check is the CPU and the running
/// system version, so an older Mac never loads the tap path.
pub fn meetings_supported() -> bool {
    macos15_apple_silicon(cfg!(target_arch = "aarch64"), macos_major_version())
}

fn macos15_apple_silicon(apple_silicon: bool, major: u32) -> bool {
    apple_silicon && major >= 15
}

#[cfg(test)]
#[test]
fn coreml_and_meetings_platform_floor_is_apple_silicon_macos15() {
    assert!(!macos15_apple_silicon(true, 14));
    assert!(!macos15_apple_silicon(false, 15));
    assert!(!macos15_apple_silicon(false, 26));
    assert!(macos15_apple_silicon(true, 15));
    assert!(macos15_apple_silicon(true, 26));
}

/// The running macOS major version (11 and later report their marketing major).
fn macos_major_version() -> u32 {
    let info = objc2_foundation::NSProcessInfo::processInfo();
    let version = info.operatingSystemVersion();
    u32::try_from(version.majorVersion).unwrap_or(0)
}

/// The verbatim version, for the log: no transcript, no personal data.
pub fn macos_version_string() -> String {
    let info = objc2_foundation::NSProcessInfo::processInfo();
    let version = info.operatingSystemVersion();
    format!(
        "{}.{}.{}",
        version.majorVersion, version.minorVersion, version.patchVersion
    )
}

// SAFETY (all declarations below): these are plain C functions and constants exported by the
// system frameworks named in `link`. The signatures match the Apple headers
// (HIServices/AXUIElement.h, HIToolbox/CarbonEventsCore.h). They are thread-safe to call.
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    /// `Boolean AXIsProcessTrustedWithOptions(CFDictionaryRef options)`
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
    /// `CFStringRef kAXTrustedCheckOptionPrompt`, an immortal constant string.
    static kAXTrustedCheckOptionPrompt: *const c_void;
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    /// `Boolean IsSecureEventInputEnabled(void)`
    fn IsSecureEventInputEnabled() -> u8;
}

/// Current microphone permission. Never prompts.
pub fn microphone_permission() -> Permission {
    // SAFETY: `AVMediaTypeAudio` is an immortal extern constant that is `Some` on every macOS
    // version we support (10.14+). `authorizationStatusForMediaType` is a class method with no
    // preconditions and is safe from any thread.
    let status = unsafe {
        match AVMediaTypeAudio {
            Some(media_type) => AVCaptureDevice::authorizationStatusForMediaType(media_type),
            None => return Permission::Denied,
        }
    };
    if status == AVAuthorizationStatus::Authorized {
        Permission::Granted
    } else if status == AVAuthorizationStatus::NotDetermined {
        Permission::NotDetermined
    } else {
        // Denied or Restricted (parental controls / MDM): the user cannot grant it in the prompt.
        Permission::Denied
    }
}

/// Ask for the microphone. Shows the system prompt only when the state is `NotDetermined`.
/// Does not block the caller's thread (the wait runs on the blocking pool) and gives up after
/// `MICROPHONE_PROMPT_TIMEOUT`, returning the state at that moment.
pub async fn request_microphone() -> Permission {
    match microphone_permission() {
        Permission::NotDetermined => {}
        other => return other,
    }
    let waited = task::spawn_blocking(|| {
        let (tx, rx) = mpsc::channel::<bool>();
        let handler = RcBlock::new(move |granted: Bool| {
            let _ = tx.send(granted.as_bool());
        });
        // SAFETY: the media type constant is valid (see `microphone_permission`). The block is
        // copied by AVFoundation, so it may outlive this stack frame; it only owns a `Sender`.
        unsafe {
            if let Some(media_type) = AVMediaTypeAudio {
                AVCaptureDevice::requestAccessForMediaType_completionHandler(media_type, &handler);
            }
        }
        // The handler fires on an arbitrary queue; a timeout covers a prompt nobody answers.
        let _ = rx.recv_timeout(MICROPHONE_PROMPT_TIMEOUT);
    })
    .await;
    if waited.is_err() {
        eprintln!("microphone request task failed");
    }
    microphone_permission()
}

/// Whether this process may control the computer (needed to post Cmd+V). Never prompts.
pub fn accessibility_trusted() -> bool {
    // SAFETY: a null options dictionary is documented as "no options".
    unsafe { AXIsProcessTrustedWithOptions(std::ptr::null()) != 0 }
}

/// Show the system Accessibility prompt (once per app build) and register the app in the list.
pub fn request_accessibility() {
    // SAFETY: `kAXTrustedCheckOptionPrompt` is a CFString constant, and CFString is toll-free
    // bridged to NSString, so reading it as `&NSString` is valid for the process lifetime. The
    // NSDictionary is toll-free bridged to CFDictionary and outlives the call.
    unsafe {
        let key: &NSString = &*(kAXTrustedCheckOptionPrompt as *const NSString);
        let yes = NSNumber::new_bool(true);
        let options: objc2::rc::Retained<NSDictionary<NSString, NSNumber>> =
            NSDictionary::from_slices(&[key], &[&*yes]);
        AXIsProcessTrustedWithOptions(&*options as *const _ as *const c_void);
    }
}

/// Whether this process may record the screen (annotations). Never prompts, and does not add the
/// app to the Screen Recording list.
pub fn screen_recording_granted() -> bool {
    core_graphics::access::ScreenCaptureAccess.preflight()
}

/// Shows the system Screen Recording prompt the first time (later calls only return the state)
/// and registers the app in the Screen Recording list. Returns at once; macOS may ask for a
/// restart after the user allows it. Called right before an annotation recording (G8).
pub fn request_screen_recording() -> bool {
    core_graphics::access::ScreenCaptureAccess.request()
}

/// Whether some app has enabled secure event input (a password field has focus). While it is
/// on, synthesized key events are dropped, so pasting with Cmd+V would silently do nothing.
pub fn secure_input_enabled() -> bool {
    // SAFETY: no arguments, no preconditions.
    unsafe { IsSecureEventInputEnabled() != 0 }
}

/// Open the matching pane of System Settings. Failure to launch is ignored: it is a convenience.
pub fn open_privacy_pane(pane: PrivacyPane) {
    let _ = std::process::Command::new("/usr/bin/open")
        .arg(pane.url())
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_urls_point_to_the_security_pane() {
        for pane in [
            PrivacyPane::Microphone,
            PrivacyPane::Accessibility,
            PrivacyPane::ScreenCapture,
        ] {
            assert!(
                pane.url().starts_with(
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_"
                )
            );
        }
    }

    /// The queries must not crash or prompt. The values depend on the machine.
    #[test]
    fn permission_queries_do_not_crash() {
        let _ = microphone_permission();
        let _ = accessibility_trusted();
        let _ = secure_input_enabled();
        let _ = screen_recording_granted();
    }
}
