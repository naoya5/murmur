//! The main window: a status page for Phase 2.
//!
//! Phase 3 replaces this view with Murmur's real screens (history, dictionary, settings, models).
//! Until then the window says what the shell is running and what the pill is doing, which is what
//! makes `RuntimeHost::show_main` and the tray's "Open Murmur" checkable by hand: every line is
//! read from `App` or from the runtime's own pill state, so nothing here is invented.
//!
//! The window is a plain `AppSpec` window (a title, a size, no chrome of its own) in the pill's
//! ember palette. `srgb_blend` is on, so the colours read as the CSS tokens write them.

use std::sync::Arc;

use murmur_core::Language;
use murmur_core::session::PillView;
use murmur_core::settings::UiLanguage;
use murmur_runtime::app::App;
use rune::{Cx, El, TextStyle, col, text};
use rune_kit::Kit;

use crate::pill;

/// The window's size in points.
pub const SIZE: (f32, f32) = (620.0, 420.0);

/// The main window's state: the services it reads, and nothing else.
///
/// `AppSpec::init` is a plain `fn`, which cannot carry the services, so the spec starts the window
/// unstarted and the shell overrides it with `App::init`. A window built the plain way says so
/// instead of drawing something wrong.
pub struct Main {
    services: Option<Arc<App>>,
}

impl Main {
    pub fn new(services: Arc<App>) -> Main {
        Main {
            services: Some(services),
        }
    }

    /// The placeholder `AppSpec::init` target.
    pub fn unstarted() -> Main {
        Main { services: None }
    }

    /// The pill's state as the runtime last published it, and the recording language.
    fn pill_line(&self) -> String {
        let Some(services) = &self.services else {
            return String::new();
        };
        let state = services.pill_state();
        let t = pill::Strings::of(matches!(services.settings().ui_language, UiLanguage::Ja));
        let view = match &state.view {
            PillView::Hidden => "idle".to_owned(),
            PillView::Recording { elapsed_ms, .. } => {
                format!("{} {}", t.recording, pill::format_clock(*elapsed_ms))
            }
            PillView::CancelPending { remaining_ms, .. } => {
                format!(
                    "{} ({} s)",
                    t.esc_to_undo,
                    pill::seconds_left(*remaining_ms)
                )
            }
            PillView::Transcribing | PillView::Delivering => t.transcribing.to_owned(),
            PillView::Refining { task } => t.refining(*task).to_owned(),
            PillView::Notice { .. } => t.transcribing.to_owned(),
        };
        let language = match state.language {
            Language::Ja => "日本語",
            Language::En => "English",
        };
        format!("{view} · {language}")
    }

    /// The settings the window shows, one line each.
    fn settings_lines(&self) -> Vec<String> {
        let Some(services) = &self.services else {
            return Vec::new();
        };
        let settings = services.settings();
        let mut lines = vec![
            format!("Hotkey: {}", settings.hotkey),
            format!(
                "Cleanup: {}",
                if settings.refine_enabled { "on" } else { "off" }
            ),
            format!(
                "Translation: {}",
                if settings.translate_enabled {
                    "on"
                } else {
                    "off"
                }
            ),
            format!("Data: {}", services.paths().data.display()),
        ];
        if settings.annotations_enabled {
            lines.push("Annotations: on (the drawing layer arrives in Phase 4)".to_owned());
        }
        lines
    }
}

/// The window's view.
pub fn view(main: &Main, cx: &mut Cx<Main>) -> El {
    let kit = Kit::neutral(cx.system_dark());
    let ink = kit.c.text_base;
    let faint = kit.c.text_faint;
    let mut root = col()
        .key("root")
        .w_full()
        .h_full()
        .padding(28.0)
        .gap(12.0)
        .child(
            text("Murmur")
                .key("title")
                .font(TextStyle::new(22.0, 600.0))
                .color(ink),
        )
        .child(
            text(format!(
                "Rune shell, Phase 2 · version {}",
                env!("CARGO_PKG_VERSION")
            ))
            .key("subtitle")
            .font(TextStyle::new(12.0, 400.0))
            .color(faint),
        );
    if main.services.is_none() {
        return root.child(
            text("The runtime is not attached.")
                .key("unstarted")
                .font(TextStyle::new(13.0, 400.0))
                .color(faint),
        );
    }
    root = root.child(
        text(main.pill_line())
            .key("pill")
            .font(TextStyle::new(15.0, 500.0))
            .color(ink),
    );
    let mut details = col().key("details").gap(5.0);
    for (index, line) in main.settings_lines().into_iter().enumerate() {
        details = details.child(
            text(line)
                .key(format!("detail-{index}"))
                .font(TextStyle::new(12.0, 400.0))
                .color(faint),
        );
    }
    root.child(details).child(
        text(
            "History, the dictionary, settings and models arrive in Phase 3. Press the hotkey to \
             record: the pill and the menu bar tray are the whole app for now.",
        )
        .key("note")
        .font(TextStyle::new(12.0, 400.0))
        .color(faint)
        .max_w(520.0),
    )
}

/// The window's specification: a title, a size and a view. The shell attaches the services with
/// `App::init`, which is what `AppSpec::init` cannot do (it is a plain `fn`).
pub fn spec() -> rune::AppSpec<Main> {
    rune::AppSpec::new("Murmur", SIZE, Main::unstarted, view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    fn render(main: Main) -> Runtime<Main> {
        let mut rt = Runtime::new(main, view, SIZE, Env::new(true, 2.0));
        rt.frame(0.0);
        rt
    }

    fn text_of(rt: &Runtime<Main>, key: &str) -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.text)
    }

    #[test]
    fn an_unattached_window_says_so_and_names_the_shell() {
        let rt = render(Main::unstarted());
        assert_eq!(text_of(&rt, "title").as_deref(), Some("Murmur"));
        let subtitle = text_of(&rt, "subtitle").unwrap_or_default();
        assert!(subtitle.starts_with("Rune shell, Phase 2"), "{subtitle}");
        assert_eq!(
            text_of(&rt, "unstarted").as_deref(),
            Some("The runtime is not attached.")
        );
    }

    #[test]
    fn the_window_reads_the_runtime_and_the_settings() {
        let (services, scratch) = crate::tests::app_on_scratch("main-window");
        let rt = render(Main::new(services.clone()));
        assert!(
            text_of(&rt, "pill").unwrap_or_default().starts_with("idle"),
            "a fresh app shows no session"
        );
        let details: Vec<String> = rt
            .elements()
            .into_iter()
            .filter_map(|element| element.text)
            .filter(|text| text.starts_with("Hotkey: ") || text.starts_with("Data: "))
            .collect();
        assert_eq!(details.len(), 2, "{details:?}");
        assert!(
            details[1].contains(&scratch.path().to_string_lossy().to_string()),
            "the data line names the scratch folder: {}",
            details[1]
        );

        // A published session shows in the window's own words.
        services.set_pill_state(murmur_runtime::host::PillSnapshot {
            view: PillView::Recording {
                elapsed_ms: 4_200,
                mode: murmur_core::settings::RecordMode::Toggle,
            },
            language: Language::En,
            refine: None,
            annotation: None,
        });
        let rt = render(Main::new(services));
        assert_eq!(
            text_of(&rt, "pill").as_deref(),
            Some("Recording 00:04 · English")
        );
    }
}
