//! Debug-build-only triggers, on the shell side, for `scripts/e2e.sh` and visual checks.
//!
//! Signals: SIGUSR1 acts as the main hotkey (toggle), SIGUSR2 as Esc, SIGINFO flips the
//! experimental annotations switch (the setting). With `MURMUR_DEBUG_HOTKEY=annotations`, SIGUSR1
//! acts as the annotations hotkey instead (SIGWINCH is not used: terminals send it on every
//! resize). Combined with the `wav:<path>` microphone, a test drives a full dictation:
//! `kill -USR1 <pid>`, wait, `kill -USR1 <pid>`.
//!
//! `MURMUR_DEBUG_VIEW=<home|history|dictionary|models|settings>` opens the main window on that
//! screen at start, so the real app can be looked at without clicking through the tray.
//!
//! The inputs the controller reads itself (screen, pointer script, compose delay) live in
//! `murmur_runtime::debug`; they need no shell. Release builds have none of these inputs.

use std::sync::Arc;

use murmur_runtime::app::App;
use murmur_runtime::controller::ControllerHandle;
use murmur_runtime::host::Host;

use crate::main_window::Tab;

/// The screen `MURMUR_DEBUG_VIEW` asks for. `None` in release builds, when the variable is unset,
/// or when it names no screen.
pub fn initial_view() -> Option<Tab> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let view = std::env::var("MURMUR_DEBUG_VIEW").ok()?;
    let tab = parse_view(&view);
    if tab.is_none() {
        tracing::warn!(view, "MURMUR_DEBUG_VIEW names no screen");
    }
    tab
}

fn parse_view(view: &str) -> Option<Tab> {
    match view {
        "home" => Some(Tab::Home),
        "history" => Some(Tab::History),
        "dictionary" => Some(Tab::Dictionary),
        "models" => Some(Tab::Models),
        "settings" => Some(Tab::Settings),
        _ => None,
    }
}

/// Installs the signal triggers on `runtime`. Debug builds only: a release build returns at once.
pub fn install(
    runtime: &tokio::runtime::Handle,
    host: Host,
    services: Arc<App>,
    controller: ControllerHandle,
) {
    if cfg!(debug_assertions) {
        runtime.spawn(listen(host, services, controller));
    }
}

async fn listen(host: Host, services: Arc<App>, controller: ControllerHandle) {
    use murmur_core::session::Event;
    use murmur_core::settings::RecordMode;
    use murmur_runtime::controller::Msg;
    use tokio::signal::unix::{SignalKind, signal};

    let (Ok(mut hotkey), Ok(mut esc), Ok(mut toggle)) = (
        signal(SignalKind::user_defined1()),
        signal(SignalKind::user_defined2()),
        signal(SignalKind::info()),
    ) else {
        tracing::warn!("debug signal triggers unavailable");
        return;
    };
    let annotations_hotkey = std::env::var("MURMUR_DEBUG_HOTKEY").is_ok_and(|v| v == "annotations");
    // `scripts/e2e.sh` waits for this line and reads the pid from it.
    tracing::info!(
        pid = std::process::id(),
        annotations_hotkey,
        "debug triggers: SIGUSR1 = hotkey, SIGUSR2 = Esc, SIGINFO = annotations on/off"
    );
    loop {
        tokio::select! {
            Some(()) = hotkey.recv() => {
                if annotations_hotkey {
                    controller.send(Msg::AnnotationsHotkey);
                } else {
                    controller.event(Event::HotkeyDown {
                        mode: RecordMode::Toggle,
                        refine: None,
                    });
                }
            }
            Some(()) = esc.recv() => controller.event(Event::Esc),
            Some(()) = toggle.recv() => {
                let (host, services) = (host.clone(), services.clone());
                let _job = murmur_runtime::task::spawn_blocking(move || {
                    let current = services.settings();
                let mut settings = (*current).clone();
                    settings.annotations_enabled = !settings.annotations_enabled;
                    let enabled = settings.annotations_enabled;
                    match murmur_runtime::settings_apply::update(&*host, &services, &current.dictionary, settings) {
                        Ok(_) => tracing::info!(enabled, "debug: annotations switch flipped"),
                        Err(error) => tracing::warn!(%error, "debug: annotations switch failed"),
                    }
                });
            }
            else => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_screen_name_maps_to_its_tab() {
        assert_eq!(parse_view("home"), Some(Tab::Home));
        assert_eq!(parse_view("history"), Some(Tab::History));
        assert_eq!(parse_view("dictionary"), Some(Tab::Dictionary));
        assert_eq!(parse_view("models"), Some(Tab::Models));
        assert_eq!(parse_view("settings"), Some(Tab::Settings));
        assert_eq!(parse_view("onboarding"), None);
        assert_eq!(parse_view(""), None);
    }
}
