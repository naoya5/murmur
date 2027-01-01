//! SOT: rune-app-shell
//!
//! What: the Rune shell for Murmur: one process that owns the recording pill overlay, the main
//! window, the menu bar tray and the login item, and drives `murmur-runtime` through
//! `murmur_runtime::host::RuntimeHost`.
//! Why: it replaces `src-tauri/` (three WebViews, the IPC boundary and `src/ipc/bindings.ts`,
//! all removed in Phase 4B) with native Metal drawing, so the pill can spring between widths and
//! nothing is serialized twice. The runtime was untouched by the swap: it already speaks only to
//! the ports in `host.rs`.
//! Where: `run` is the entry point (`src/main.rs` calls it); `pill.rs`, `tray.rs`, `host.rs`,
//! `main_window.rs`, `autostart.rs` and `single_instance.rs` hold the parts. It is the only shell
//! there is.
//!
//! Start-up order is the Tauri shell's, which the runtime depends on: single-instance lock ->
//! `Paths::resolve` -> logging -> settings -> the history store and spool recovery -> the
//! inference thread -> `App` -> `RuneHost` -> controller -> hotkeys -> the settings' first side
//! effects -> the tray -> the idle unload timer. Exit stops capture, stops the refine sidecars and
//! unloads the model before the process ends (Metal aborts while one is loaded).

pub mod autostart;
pub mod debug;
pub mod format;
pub mod host;
pub mod hotkey;
pub mod i18n;
pub mod main_window;
mod meeting_edge;
mod meeting_prompt;
pub mod overlay;
pub mod pill;
pub mod single_instance;
pub mod theme;
pub mod tray;
pub mod ui;
pub mod updater;
pub mod views;

use std::sync::Arc;
use std::time::Duration;

use murmur_core::Language;
use murmur_core::session::{Event, PillView};
use murmur_core::settings::RecordMode;
use murmur_runtime::adapters::hotkeys::{HotkeyEvent, Hotkeys};
use murmur_runtime::adapters::store::Store;
use murmur_runtime::adapters::{engine, output, settings_file};
use murmur_runtime::app::{App, Paths};
use murmur_runtime::controller::{ControllerHandle, Msg};
use murmur_runtime::host::{Host, RuntimeHost};
use murmur_runtime::inference::Inference;
use murmur_runtime::settings_apply;
use rune::{App as RuneApp, RunOptions, WindowOptions, WindowSpec};

use crate::host::{RuneHost, RuneMainThread};
use crate::main_window::Main;
use crate::pill::Pill;
use crate::tray::TrayAction;

/// How often the idle check runs for the "unload model after N minutes" setting.
const IDLE_CHECK: Duration = Duration::from_secs(60);
/// How long the inference thread gets to free the model before the process ends.
const INFERENCE_SHUTDOWN: Duration = Duration::from_secs(10);

/// Starts Murmur on the Rune shell and runs until the user quits.
pub fn run() {
    // A debug instance on a scratch data dir (end-to-end tests) runs beside the real app.
    let isolated = cfg!(debug_assertions) && std::env::var_os("MURMUR_DATA_DIR").is_some();
    let _instance = if isolated {
        None
    } else {
        match single_instance::Instance::acquire() {
            Ok(instance) => Some(instance),
            Err(single_instance::Error::AlreadyRunning) => {
                eprintln!("Murmur is already running");
                return;
            }
            // A lock that cannot be taken is not worth refusing to start over: the app is still
            // usable, and the user sees the log line.
            Err(error) => {
                eprintln!("could not take the single-instance lock: {error}");
                None
            }
        }
    };

    let shell = match start() {
        Ok(shell) => shell,
        Err(error) => {
            eprintln!("Murmur could not start: {error}");
            std::process::exit(1);
        }
    };
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        data = %shell.services.paths().data.display(),
        "the Rune shell is starting"
    );

    // The tray is made on the main thread and must outlive the event loop, so it is built here
    // and handed to the host, which rebuilds its menu on every settings or history change.
    match tray::install(&shell.host.tray_model(), tray_callback(&shell)) {
        Ok(tray) => shell.host.attach_tray(Arc::new(tray)),
        // No menu bar on this platform: the app still records through the hotkey.
        Err(error) => tracing::warn!(%error, "no menu bar icon"),
    }

    spawn_idle_unload(&shell);
    debug::install(
        shell.runtime.handle(),
        Arc::clone(&shell.host) as Host,
        Arc::clone(&shell.services),
        shell.controller.clone(),
    );

    // The background update check: it runs only while the user's setting is on, and it never
    // blocks start-up (it waits `START_DELAY` and then asks every six hours).
    {
        let enabled = Arc::clone(&shell.services);
        let notify = Arc::clone(&shell.host);
        updater::schedule(
            move |release| notify.offer_update(release),
            move || enabled.settings().auto_check_updates,
        );
    }

    let services = Arc::clone(&shell.services);
    let host = Arc::clone(&shell.host);
    let controller = shell.controller.clone();
    let ui_ja = host.ui_ja();
    // A finished onboarding means the app runs from the menu bar alone, as it does under Tauri;
    // a fresh install opens the window on the onboarding screen.
    // A debug build can ask for one screen at start (`debug::initial_view`).
    let debug_view = debug::initial_view();
    let main_visible_at_start = !services.settings().onboarding_completed || debug_view.is_some();
    let window_services = Arc::clone(&services);
    // The window holds the host weakly: the host holds this window's handle, and a strong link
    // would keep both alive forever.
    let shared: Host = Arc::clone(&host) as Host;
    let window_host = Arc::downgrade(&shared);

    rune::run_windows_with(RunOptions { accessory: true }, move |_displays| {
        let mut pill = Pill::new(ui_ja);
        pill.on_click = Some(pill_click_handler(controller.clone()));
        let window_host = window_host.clone();
        let mut app = RuneApp::new(main_window::spec())
            .init(move || Main::attached(Arc::clone(&window_services), window_host))
            .on_focus(|main, focused, tx| {
                main.meeting_window_focus(focused, tx);
                main.quick_history_focus(focused, tx);
            })
            .on_quit_request(|main, _| main.os_quit_request())
            .args(Vec::new())
            .titlebar(rune::Titlebar::new(30.0))
            // Murmur lives in the menu bar: closing the main window leaves the app (the hotkey,
            // the tray and the pill) running until Quit, as the Tauri shell's `prevent_exit` does.
            .keep_running();
        // The pill's overlay rides on the same app with its own state, so an overlay update never
        // touches the window's state and the window's never touches the pill's.
        let overlay = app.overlay(pill::configured(), pill);
        host.attach_pill(overlay);
        let handle = app.handle();
        // The window's own handle, for a job that finishes after the frame that started it. The
        // state is built by `init` during `run`, so the handle can only be bound here.
        handle.update({
            let handle = handle.clone();
            move |main: &mut Main, _tx| main.attach_handle(handle)
        });
        if let Some(tab) = debug_view {
            handle.update(move |main: &mut Main, _tx| main.set_tab(tab));
        }
        host.attach_main(handle);
        let window = WindowSpec::from_app("murmur-main", app).options(WindowOptions {
            transparent: true,
            visible: main_visible_at_start,
            min_size: Some((720.0, 480.0)),
            ..Default::default()
        });
        let windows: Vec<rune::AnyWindowSpec> = vec![window.into()];
        windows
    });

    updater::close_restart_gate();
    shutdown(&services);
    // The new copy checks this lock before opening any database or registering any hotkey.
    // Release it only after the old runtime and UI have shut down, then hand off the update.
    drop(services);
    drop(shell);
    updater::finish_restart(_instance);
}

/// Builds every service, in the order the runtime needs. An error here stops the app: it cannot
/// work without them.
struct Shell {
    services: Arc<App>,
    host: Arc<RuneHost>,
    controller: ControllerHandle,
    /// The executor the runtime's blocking jobs run on; kept for the process's whole life.
    runtime: tokio::runtime::Runtime,
}

fn start() -> Result<Shell, String> {
    let paths = Paths::resolve()?;
    init_logging(&paths);
    tracing::info!(
        engine = engine::ENGINE_NAME,
        "Murmur starting on the Rune shell"
    );

    let mut loaded = settings_file::load(&paths.settings);
    // Missing settings alone can be a pre-existing installation with a removed
    // settings file. Never change its recognition route by guessing.
    let clean_data = loaded.first_run && paths.clean_install_data();
    if loaded.first_run && clean_data {
        loaded.prefer_fresh_haas(true, murmur_runtime::app::haas_platform_helper_available());
        // Persist before creating the database: closing the app in the welcome
        // guide must not silently revert the new default on the next launch.
        if loaded.settings.haas_v15.dictation_enabled
            && let Err(error) = settings_file::save(&paths.settings, &loaded.settings)
        {
            tracing::warn!(%error, "could not persist first-run model selection");
            loaded.settings.haas_v15.dictation_enabled = false;
        }
    }
    if loaded.recovered {
        tracing::warn!(
            "settings file was unreadable; started with defaults (old file kept as .bak)"
        );
    }
    let store = Store::open(&paths.db).map_err(|error| error.to_string())?;
    murmur_runtime::history::recover_spool(&store, &paths.spool);

    let inference = Inference::spawn(engine::create_engine, engine::create_vad);
    let services = Arc::new(App::new(paths, loaded.settings, store, inference));
    if services.settings().haas_v15.dictation_enabled {
        let haas = services.clone();
        let _job = murmur_runtime::task::spawn_blocking(move || haas.prepare_haas_dictation());
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_name("murmur-async")
        .enable_all()
        .build()
        .map_err(|error| format!("no async runtime: {error}"))?;
    let ui_ja = pill::wants_japanese(services.settings().ui_language);
    let host = Arc::new(RuneHost::new(Arc::clone(&services), ui_ja));
    // The runtime's port back into the shell, and the Meetings coordinator's owner: both are
    // installed before anything can ask for them.
    services.set_host(Arc::clone(&host) as Host);
    let meetings = services.install_meetings();
    if services.settings().meetings_enabled {
        // Enabled at launch: Idle, then the background scan offers the drafts a crash left.
        meetings.set_enabled(true);
    }

    let controller = {
        // Inside the executor's context, so the controller loop and every blocking job the
        // runtime spawns share its pool.
        let _entered = runtime.enter();
        let port: Host = Arc::clone(&host) as Host;
        let controller = murmur_runtime::controller::spawn(port, Arc::clone(&services));
        services.set_controller(controller.clone());
        controller
    };

    let hotkeys = Hotkeys::new(
        Arc::new(RuneMainThread::new()),
        hotkey_callback(controller.clone(), Arc::clone(&services)),
    );
    services.set_hotkeys(hotkeys);
    // The settings' first side effects (hotkeys, autostart, models). The tray comes after, as
    // under Tauri, so a failed side effect never leaves a menu pointing at nothing.
    settings_apply::apply_at_start(&*host, &services);

    Ok(Shell {
        services,
        host,
        controller,
        runtime,
    })
}

/// The tray's actions, as the Tauri shell handles them.
fn tray_callback(shell: &Shell) -> Arc<dyn Fn(TrayAction) + Send + Sync> {
    let host = Arc::clone(&shell.host);
    let services = Arc::clone(&shell.services);
    Arc::new(move |action| on_tray_action(action, &host, &services))
}

fn on_tray_action(action: TrayAction, host: &Arc<RuneHost>, services: &Arc<App>) {
    match action {
        TrayAction::OpenMain => host.show_main(),
        TrayAction::ToggleRecording => {
            if let Some(controller) = services.controller() {
                controller.event(Event::HotkeyDown {
                    mode: RecordMode::Toggle,
                    refine: None,
                });
            }
        }
        TrayAction::OpenMeetings => host.open_meetings(),
        TrayAction::StopMeeting(generation) => {
            // Keep the current app frontmost: Stop must not expose a transcript mid-call.
            if let Some(meetings) = services.meetings() {
                meetings.stop_recording(generation);
            }
        }
        TrayAction::SetLanguage(language) => {
            let Some(permit) = services.settings_exit.begin() else {
                return;
            };
            let (host, services) = (Arc::clone(host), Arc::clone(services));
            let _job = murmur_runtime::task::spawn_blocking(move || {
                let _permit = permit;
                if let Err(error) = settings_apply::edit(&*host, &services, None, |settings| {
                    settings.language = language;
                }) {
                    tracing::warn!(%error, "the language change from the tray failed");
                }
            });
        }
        TrayAction::CopyLast => {
            let services = Arc::clone(services);
            let _job = murmur_runtime::task::spawn_blocking(move || {
                if let Some(text) = services.last_text().or_else(|| last_saved_text(&services)) {
                    copy_text_now(&text);
                }
            });
        }
        TrayAction::CopyRecent(id) => {
            let services = Arc::clone(services);
            let _job = murmur_runtime::task::spawn_blocking(move || {
                if let Ok(Some(row)) = services.store().get(&id)
                    && let Some(text) = row.text
                {
                    copy_text_now(&text);
                }
            });
        }
        TrayAction::CopyRecentBefore(id) => {
            let services = Arc::clone(services);
            let _job = murmur_runtime::task::spawn_blocking(move || {
                if let Ok(Some(row)) = services.store().get(&id)
                    && let Some(text) = row.pre_refine_text
                {
                    copy_text_now(&text);
                }
            });
        }
        TrayAction::Quit => {
            host.quit();
        }
        TrayAction::CheckUpdates => host.open_updates(),
    }
}

/// The pill's click, back to the controller: the same `Event::PillClicked` the page's
/// `pillClicked` command sends.
fn pill_click_handler(controller: ControllerHandle) -> pill::ClickHandler {
    Arc::new(move || controller.event(Event::PillClicked))
}

/// The hotkeys, mapped to controller messages exactly as the Tauri shell maps them.
fn hotkey_callback(
    controller: ControllerHandle,
    services: Arc<App>,
) -> Arc<dyn Fn(HotkeyEvent) + Send + Sync> {
    Arc::new(move |event| match event {
        HotkeyEvent::MainDown => controller.event(Event::HotkeyDown {
            mode: services.settings().record_mode,
            refine: None,
        }),
        HotkeyEvent::MainUp | HotkeyEvent::AlternateUp | HotkeyEvent::TranslateUp => {
            controller.event(Event::HotkeyUp);
        }
        HotkeyEvent::TranslateDown => controller.send(Msg::TranslateHotkey),
        HotkeyEvent::AlternateDown => {
            let other = match services.settings().language {
                Language::Ja => Language::En,
                Language::En => Language::Ja,
            };
            controller.send(Msg::HotkeyDownWithLanguage(other));
        }
        HotkeyEvent::Annotations => controller.send(Msg::AnnotationsHotkey),
        HotkeyEvent::ModeDown(chord) => controller.send(Msg::ModeShortcut {
            chord,
            pressed: true,
        }),
        HotkeyEvent::ModeUp(chord) => controller.send(Msg::ModeShortcut {
            chord,
            pressed: false,
        }),
        HotkeyEvent::QuickHistory => controller.send(Msg::QuickHistoryHotkey),
        HotkeyEvent::Esc => controller.event(Event::Esc),
    })
}

fn last_saved_text(services: &App) -> Option<String> {
    services
        .store()
        .list("", 1, 0)
        .ok()?
        .into_iter()
        .next()?
        .text
}

fn copy_text_now(text: &str) {
    if let Err(error) = output::copy_text(text) {
        tracing::warn!(%error, "copy failed");
    }
}

/// Frees the model after the configured idle time. Off by default (speed first). The time counts
/// from the model's last use, which the inference thread records, so a dictation between two
/// checks restarts it; the refine sidecars stop after their own fixed idle time.
fn spawn_idle_unload(shell: &Shell) {
    let services = Arc::clone(&shell.services);
    shell.runtime.spawn(async move {
        loop {
            tokio::time::sleep(IDLE_CHECK).await;
            if services.refiner().has_idle() {
                let refiner = services.refiner().clone();
                let _job = murmur_runtime::task::spawn_blocking(move || refiner.stop_idle());
            }
            let busy = !matches!(
                services.pill_state().view,
                PillView::Hidden | PillView::Notice { .. }
            );
            let unused = services.inference().unused_for();
            let unused_ms = u64::try_from(unused.as_millis()).unwrap_or(u64::MAX);
            if !busy
                && services.settings().model_unload_due(unused_ms)
                && services.inference().loaded_model().is_some()
            {
                tracing::info!(
                    unused_s = unused.as_secs(),
                    "unloading the model after idle time"
                );
                services.inference().unload();
            }
        }
    });
}

/// Stops capture and unloads the models before the process ends.
pub fn shutdown(services: &Arc<App>) {
    if let Some(controller) = services.controller() {
        controller.send(Msg::Shutdown);
    }
    // A meeting that is live is sealed first: quitting keeps what it captured, as an interrupted
    // recording whose audio can still be transcribed. Bounded inside the coordinator.
    if let Some(meetings) = services.meetings() {
        meetings.shutdown();
    }
    // A sidecar also exits by itself when Murmur's end closes its input.
    services.refiner().shutdown();
    services.inference().shutdown(INFERENCE_SHUTDOWN);
    tracing::info!("Murmur stopped");
}

/// Logs to `~/Library/Logs/io.github.naoya5.murmur/`, one file per day, 7 days kept.
/// Transcript text is never logged (G7).
fn init_logging(paths: &Paths) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let file = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("murmur")
        .filename_suffix("log")
        .max_log_files(7)
        .build(&paths.logs);
    let filter = tracing_subscriber::EnvFilter::try_from_env("MURMUR_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let file_layer = file.ok().map(|appender| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(appender)
    });
    let stderr_layer = cfg!(debug_assertions)
        .then(|| tracing_subscriber::fmt::layer().with_writer(std::io::stderr));
    let result = tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(stderr_layer)
        .try_init();
    if result.is_err() {
        eprintln!("logging was already initialized");
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// A scratch data folder that removes itself.
    pub struct Scratch {
        dir: PathBuf,
    }

    impl Scratch {
        pub fn path(&self) -> &Path {
            &self.dir
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A real `App` on a scratch folder: an empty history, no models, one inference thread.
    pub fn app_on_scratch(name: &str) -> (Arc<App>, Scratch) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir()
            .canonicalize()
            .expect("scratch parent")
            .join(format!("murmur-app-{name}-{}-{unique}", std::process::id()));
        let paths = Paths {
            models: dir.join("models"),
            spool: dir.join("spool"),
            db: dir.join("murmur.db"),
            settings: dir.join("settings.json"),
            annotations: dir.join("annotations"),
            meetings: dir.join("meetings"),
            logs: dir.join("logs"),
            data: dir.clone(),
        };
        for folder in [&paths.data, &paths.models, &paths.spool, &paths.logs] {
            std::fs::create_dir_all(folder).expect("the scratch folders are created");
        }
        let store = Store::open(&paths.db).expect("the scratch database opens");
        let inference = Inference::spawn(engine::create_engine, engine::create_vad);
        let app = Arc::new(App::new(
            paths,
            murmur_core::settings::Settings::default(),
            store,
            inference,
        ));
        (app, Scratch { dir })
    }

    #[test]
    fn a_scratch_app_starts_hidden_and_idle() {
        let (services, scratch) = app_on_scratch("lib-scratch");
        assert!(matches!(services.pill_state().view, PillView::Hidden));
        assert!(
            services.controller().is_none(),
            "no controller before spawn"
        );
        assert!(scratch.path().is_dir(), "the data folder exists");
    }
}
