//! An optional, non-activating shortcut to Meetings. Only the explicit Start on that screen
//! can record. No call inference: even a Teams chat can bring the Teams app to the front.

use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use dispatch2::{DispatchQueue, DispatchTime};
use murmur_core::meeting_prompt::{Client, Effect, Prompt};
use murmur_core::session::PillView;
use murmur_runtime::{adapters::frontmost, app::App};
use rune::{
    Align, AppHandle, Cx, El, KeyPolicy, OverlayHandle, OverlayInput, OverlayOptions, OverlaySpec,
    ScreenEdge, col, row, text,
};

use crate::i18n::{self, Strings};
use crate::main_window::Main;
use crate::theme::{Tokens, radius, space, text as type_};
use crate::ui;

const SIZE: (f32, f32) = (388.0, 126.0);

#[derive(Default)]
pub(super) struct Suggestions(Mutex<Option<Arc<Watcher>>>);

fn enabled(app: &App) -> bool {
    let s = app.settings();
    s.meetings_enabled
        && s.meeting_app_suggestions
        && s.onboarding_completed
        && app.meetings().is_some_and(|m| m.supported())
}

impl Suggestions {
    /// After settings are saved, and once when attaching the main window. No timer, focus
    /// queries or overlay when the feature is off. Other settings do not reset the cooldown.
    pub fn sync(&self, app: &Arc<App>, main: &AppHandle<Main>) {
        let Ok(mut slot) = self.0.lock() else { return };
        if !enabled(app) {
            *slot = None;
        } else if slot.is_none() {
            let watcher = Arc::new(Watcher {
                app: Arc::downgrade(app),
                main: main.clone(),
                panel: main.overlay(|| (configured(), Card::default())),
                start: Instant::now(),
            });
            watcher.schedule(Prompt::default());
            *slot = Some(watcher);
        }
    }
}

struct Watcher {
    app: Weak<App>,
    main: AppHandle<Main>,
    panel: OverlayHandle<Card>,
    start: Instant,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.panel.close();
    }
}

impl Watcher {
    /// One pending callback at a time, on the main queue where NSWorkspace stays current.
    /// Only weak references cross a delay or a button press: disabling drops the watcher.
    fn schedule(self: &Arc<Self>, mut prompt: Prompt) {
        let watcher = Arc::downgrade(self);
        let Ok(when) = DispatchTime::try_from(Duration::from_secs(1)) else {
            return;
        };
        let _ = DispatchQueue::main().after(when, move || {
            let Some(watcher) = watcher.upgrade() else {
                return;
            };
            let Some(app) = watcher.app.upgrade() else {
                return;
            };
            let client = current_client(&app, frontmost::meeting_client);
            match prompt.sample(watcher.start.elapsed(), client) {
                Effect::None => {}
                Effect::Hide => {
                    watcher.panel.hide();
                    watcher.panel.update(|card, _| *card = Card::default());
                }
                Effect::Show(client) => {
                    watcher.show(client, i18n::for_ui_language(app.settings().ui_language));
                }
            }
            watcher.schedule(prompt);
        });
    }

    fn show(self: &Arc<Self>, client: Client, strings: &'static Strings) {
        let weak = Arc::downgrade(self);
        self.panel.update(move |card, _| {
            *card = Card::new(client, strings, move |choice| {
                let Some(watcher) = weak.upgrade() else {
                    return;
                };
                watcher.panel.hide();
                if choice == Choice::Open
                    && let Some(app) = watcher.app.upgrade()
                    && current_client(&app, frontmost::meeting_client) == Some(client)
                {
                    watcher
                        .main
                        .update(|main, tx| main.open_meeting_suggestion(tx));
                }
            });
        });
        self.panel.show();
    }
}

fn current_client(app: &App, probe: impl FnOnce() -> Option<Client>) -> Option<Client> {
    if !enabled(app)
        || !app.meetings()?.can_suggest()
        || !matches!(app.pill_state().view, PillView::Hidden)
    {
        return None;
    }
    probe()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Choice {
    Skip,
    Open,
}

#[derive(Default)]
struct Card {
    offer: Option<(Client, &'static Strings)>,
    choose: Option<Box<dyn FnOnce(Choice)>>,
}

impl Card {
    fn new(
        client: Client,
        strings: &'static Strings,
        choose: impl FnOnce(Choice) + 'static,
    ) -> Self {
        Self {
            offer: Some((client, strings)),
            choose: Some(Box::new(choose)),
        }
    }

    fn respond(&mut self, choice: Choice) {
        self.offer = None;
        if let Some(choose) = self.choose.take() {
            choose(choice);
        }
    }
}

fn configured() -> rune::ConfiguredOverlay<Card> {
    OverlaySpec {
        name: "murmur-meeting-suggestion",
        size: SIZE,
        edge: ScreenEdge::Top,
        margin: space::S4,
        align: Align::End,
        inset: space::S4,
        interactive: false,
        view,
    }
    .options(OverlayOptions {
        input: OverlayInput::Regions,
        keys: KeyPolicy::None,
        exclude_from_capture: true,
        ..Default::default()
    })
}

fn view(card: &Card, _: &mut Cx<Card>) -> El {
    let root = col().key("suggestion").w_full().h_full();
    let Some((client, s)) = card.offer else {
        return root;
    };
    let t = Tokens::dark();
    root.radius(radius::CARD)
        .fill(t.glass_solid)
        .border(1.0, t.glass_edge)
        .px(space::S4)
        .py(space::S3)
        .gap(space::S1)
        .child(
            row()
                .items_center()
                .gap(space::S2)
                .child(
                    text(s.common.app_name)
                        .font(type_::BODY_STRONG)
                        .color(t.accent),
                )
                .child(
                    text(s.meeting_app_in_front(client.name()))
                        .key("client")
                        .font(type_::BODY_STRONG)
                        .color(t.ink),
                ),
        )
        .child(
            text(s.meetings.suggestion_hint)
                .font(type_::SMALL)
                .color(t.ink2)
                .wrap(),
        )
        .child(row().grow(1.0))
        .child(
            row()
                .w_full()
                .gap(space::S2)
                .child(row().grow(1.0))
                .child(
                    ui::button(
                        t,
                        "skip",
                        s.meetings.suggestion_skip,
                        false,
                        false,
                        |card: &mut Card| card.respond(Choice::Skip),
                    )
                    .hit(),
                )
                .child(
                    ui::button(
                        t,
                        "open",
                        s.meetings.suggestion_open,
                        true,
                        false,
                        |card: &mut Card| card.respond(Choice::Open),
                    )
                    .hit(),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};
    use std::{cell::RefCell, rc::Rc};

    #[test]
    fn suggestion_checks_both_switches_and_idle_state_before_reading_focus() {
        let (app, _scratch) = crate::tests::app_on_scratch("meeting-prompt");
        let meetings = app.install_meetings();
        let mut settings = murmur_core::settings::Settings {
            onboarding_completed: true,
            ..Default::default()
        };
        let unexpected = || panic!("must not check the foreground app");
        for (feature, suggest) in [(false, false), (false, true), (true, false)] {
            settings.meetings_enabled = feature;
            settings.meeting_app_suggestions = suggest;
            app.replace_settings(settings.clone());
            meetings.set_enabled(feature);
            assert_eq!(current_client(&app, unexpected), None);
        }
        settings.meeting_app_suggestions = true;
        app.replace_settings(settings);
        assert_eq!(
            current_client(&app, || Some(Client::Zoom)),
            Some(Client::Zoom)
        );
        let idle = app.pill_state();
        let mut busy = idle.clone();
        busy.view = PillView::Transcribing;
        app.set_pill_state(busy);
        assert_eq!(current_client(&app, unexpected), None);
        app.set_pill_state(idle);
        meetings.set_enabled(false);
        assert_eq!(current_client(&app, unexpected), None);
    }

    #[test]
    fn suggestion_buttons_are_localized_nonactivating_and_single_use() {
        let options = configured().options;
        assert_eq!(options.input, OverlayInput::Regions);
        assert_eq!(options.keys, KeyPolicy::None);
        assert!(options.exclude_from_capture);
        for s in [&i18n::EN, &i18n::JA] {
            for (button, choice) in [("skip", Choice::Skip), ("open", Choice::Open)] {
                let choices = Rc::new(RefCell::new(vec![]));
                let seen = choices.clone();
                let card = Card::new(Client::FaceTime, s, move |c| seen.borrow_mut().push(c));
                let mut rt = Runtime::new(card, view, SIZE, Env::new(true, 2.0));
                rt.frame(0.0);
                assert!(
                    rt.elements()
                        .iter()
                        .any(|e| e.text.as_deref() == Some(&s.meeting_app_in_front("FaceTime")))
                );
                let (x, y) = rt.find(button).unwrap();
                assert!(x > 0.0 && y > 0.0 && x < SIZE.0 && y < SIZE.1);
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.0);
                assert!(rt.find("open").is_none());
                rt.state.respond(Choice::Open);
                assert_eq!(*choices.borrow(), vec![choice]);
            }
        }
    }
}
