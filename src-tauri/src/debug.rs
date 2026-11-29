//! Debug-build-only triggers, on the shell side. Signals: SIGUSR1 acts as the main hotkey
//! (toggle), SIGUSR2 as Esc, SIGINFO flips the experimental annotations switch (the setting).
//! With `MURMUR_DEBUG_HOTKEY=annotations`, SIGUSR1 acts as the annotations hotkey instead
//! (SIGWINCH is not used: terminals send it on every resize). Combined with the `wav:<path>`
//! microphone, a test drives a full dictation: `kill -USR1 <pid>`, wait, `kill -USR1 <pid>`.
//!
//! The inputs the controller reads itself (screen, pointer script, compose delay) live in
//! `murmur_runtime::debug`; they need no shell.

/// Installs the signal triggers. Debug builds only: release builds have no such inputs.
#[cfg(debug_assertions)]
pub fn install(
    host: crate::host::Host,
    services: std::sync::Arc<murmur_runtime::app::App>,
    controller: murmur_runtime::controller::ControllerHandle,
) {
    use murmur_core::session::Event;
    use murmur_core::settings::RecordMode;
    use murmur_runtime::controller::Msg;
    use tokio::signal::unix::{SignalKind, signal};

    tauri::async_runtime::spawn(async move {
        let (Ok(mut hotkey), Ok(mut esc), Ok(mut toggle)) = (
            signal(SignalKind::user_defined1()),
            signal(SignalKind::user_defined2()),
            signal(SignalKind::info()),
        ) else {
            tracing::warn!("debug signal triggers unavailable");
            return;
        };
        let annotations_hotkey =
            std::env::var("MURMUR_DEBUG_HOTKEY").is_ok_and(|v| v == "annotations");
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
                    tauri::async_runtime::spawn_blocking(move || {
                        let mut settings = (*services.settings()).clone();
                        settings.annotations_enabled = !settings.annotations_enabled;
                        let enabled = settings.annotations_enabled;
                        match murmur_runtime::settings_apply::update(&*host, &services, settings) {
                            Ok(_) => tracing::info!(enabled, "debug: annotations switch flipped"),
                            Err(error) => tracing::warn!(%error, "debug: annotations switch failed"),
                        }
                    });
                }
                else => break,
            }
        }
    });
}

/// `MURMUR_DEBUG_VIEW=<view>` opens the main window on that view at start (visual QA of the real
/// app without clicking through the tray).
#[cfg(debug_assertions)]
pub fn show_initial_view(handle: &tauri::AppHandle, host: &crate::host::Host) {
    use tauri_specta::Event as _;
    let Ok(view) = std::env::var("MURMUR_DEBUG_VIEW") else {
        return;
    };
    host.show_main();
    let app = handle.clone();
    tauri::async_runtime::spawn(async move {
        // Give the page time to subscribe to events.
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let _ = crate::ipc::Navigate { view }.emit(&app);
    });
}
