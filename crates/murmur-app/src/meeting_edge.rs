//! An unobtrusive return path while a meeting is recording behind another window.

use murmur_core::meetings::{Generation, Source};
use murmur_runtime::meetings::{Activity, PauseMode};
use rune::{
    Align, AppHandle, Cx, DisplayTarget, El, KeyPolicy, OverlayHandle, OverlayInput,
    OverlayOptions, OverlayPlacement, OverlaySpec, ScreenEdge, col, el, row, text,
};

use crate::i18n::Strings;
use crate::main_window::Main;
use crate::theme::{Tokens, radius, space, text as type_};

const SIZE: (f32, f32) = (47.0, 63.0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Live {
    generation: Generation,
    secs: u64,
    lost: Option<Source>,
    pause: PauseMode,
}

impl Live {
    fn from_activity(activity: Option<Activity>) -> Option<Self> {
        match activity? {
            Activity::Recording {
                generation,
                elapsed_secs,
                lost,
                pause,
            } => Some(Self {
                generation,
                secs: elapsed_secs,
                lost,
                pause,
            }),
            Activity::Opening | Activity::Stopping | Activity::Processing => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Edge {
    focused: bool,
    panel: Option<OverlayHandle<Card>>,
    shown: Option<(Live, bool)>,
    placement: Option<OverlayPlacement>,
}

impl Edge {
    pub(crate) fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }

    /// Reuse a single panel per recording; no surface or timer when Meetings isn't recording.
    pub(crate) fn sync(
        &mut self,
        main: Option<AppHandle<Main>>,
        activity: Option<Activity>,
        meetings_tab: bool,
        strings: &'static Strings,
    ) {
        let Some(live) = Live::from_activity(activity) else {
            if let Some(panel) = self.panel.take() {
                panel.close();
            }
            self.shown = None;
            self.placement = None;
            return;
        };
        if self.focused && meetings_tab {
            if self.shown.take().is_some()
                && let Some(panel) = &self.panel
            {
                panel.hide();
            }
            return;
        }
        let Some(main) = main else { return };
        let state = (live, strings.locale.tight());
        if self.shown == Some(state) {
            return;
        }
        let panel = self.panel.get_or_insert_with(|| {
            let main_window = main.clone();
            main.overlay(move || {
                (
                    configured(),
                    Card {
                        value: None,
                        open: Box::new(move |generation| {
                            main_window.update(move |main, _| main.open_live_meeting(generation));
                        }),
                    },
                )
            })
        });
        // One stable location on the primary display, even when the pointer moves to
        // another monitor. Re-evaluate on the already-existing one-second status tick
        // so a changed resolution or primary display recentres the control.
        let displays = rune::displays();
        let placement = displays
            .iter()
            .find(|display| display.primary)
            .or_else(|| displays.first())
            .map(|display| edge_position(display.native_bounds()));
        if placement != self.placement {
            panel.set_placement(placement);
            self.placement = placement;
        }
        panel.update(move |card, _| card.value = Some((live, strings)));
        if self.shown.replace(state).is_none() {
            panel.show();
        }
    }
}

struct Card {
    value: Option<(Live, &'static Strings)>,
    open: Box<dyn Fn(Generation)>,
}

fn edge_position([_, _, width, height]: [f64; 4]) -> OverlayPlacement {
    OverlayPlacement::Rect {
        x: (width as f32 - SIZE.0 - 5.0).max(0.0),
        y: ((height as f32 - SIZE.1) * 0.5).max(0.0),
        width: SIZE.0,
        height: SIZE.1,
    }
}

fn configured() -> rune::ConfiguredOverlay<Card> {
    OverlaySpec {
        name: "murmur-live-meeting-edge",
        size: SIZE,
        edge: ScreenEdge::Top,
        margin: 96.0,
        align: Align::End,
        inset: 8.0,
        interactive: false,
        view,
    }
    .options(OverlayOptions {
        input: OverlayInput::Regions,
        keys: KeyPolicy::None,
        display: DisplayTarget::Primary,
        exclude_from_capture: true,
        ..Default::default()
    })
}

fn view(card: &Card, _: &mut Cx<Card>) -> El {
    let root = el().w_full().h_full().center();
    let Some((live, s)) = card.value else {
        return root;
    };
    let t = Tokens::dark();
    let clock = format!("{:02}:{:02}", live.secs / 60, live.secs % 60);
    let label = if live.pause == PauseMode::Live {
        s.meeting_return_to_live(&clock, live.lost)
    } else {
        format!(
            "{} {clock}",
            match live.pause {
                PauseMode::Pausing => s.meetings.pausing_all,
                PauseMode::Paused => s.meetings.paused_all,
                _ => s.meetings.resuming_all,
            }
        )
    };
    let signal = if live.lost.is_some() || live.pause != PauseMode::Live {
        t.yellow
    } else {
        t.green
    };
    let capture = live.generation;
    root.child(
        col()
            .key("return-to-recording")
            .size(43.0, 59.0)
            .center()
            .gap(space::S1)
            .radius(radius::PANEL)
            .fill(t.glass_solid)
            .border(1.0, t.glass_edge)
            .hover_fill(t.fill_hover)
            .press(t.fill_active)
            .role("button")
            .focusable(true)
            .label(label)
            .hit()
            .on_press(move |card: &mut Card| (card.open)(capture))
            .child(text("↗").font(type_::SMALL).color(t.ink2).a11y_hidden())
            .child(if live.pause == PauseMode::Live {
                row().items_center().gap(3.0).a11y_hidden().children(
                    [5.0, 9.0, 6.0]
                        .into_iter()
                        .map(|height| el().size(3.0, height).radius(radius::FULL).fill(signal))
                        .collect::<Vec<_>>(),
                )
            } else {
                // Distinct from the amber source-loss waveform, even without color.
                text("Ⅱ").font(type_::SMALL).color(signal).a11y_hidden()
            })
            .child(
                text(clock)
                    .key("elapsed")
                    .font(type_::NUMERIC_SMALL)
                    .color(t.ink)
                    .a11y_hidden(),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n;
    use rune::{Env, Runtime};
    use std::{cell::Cell, rc::Rc};

    #[test]
    fn only_active_capture_maps_to_an_edge_control() {
        for state in [
            None,
            Some(Activity::Opening),
            Some(Activity::Stopping),
            Some(Activity::Processing),
        ] {
            assert_eq!(Live::from_activity(state), None);
        }
        assert_eq!(
            Live::from_activity(Some(Activity::Recording {
                generation: Generation(13),
                elapsed_secs: 65,
                lost: Some(Source::Microphone),
                pause: PauseMode::Live,
            })),
            Some(Live {
                generation: Generation(13),
                secs: 65,
                lost: Some(Source::Microphone),
                pause: PauseMode::Live,
            }),
        );
    }

    #[test]
    fn edge_position_scales_with_resolution_and_ignores_native_origin() {
        for [x, y, w, h] in [[0., 0., 1440., 900.], [-1440., 500., 2560., 1440.]] {
            assert_eq!(
                edge_position([x, y, w, h]),
                OverlayPlacement::Rect {
                    x: w as f32 - SIZE.0 - 5.0,
                    y: (h as f32 - SIZE.1) / 2.0,
                    width: SIZE.0,
                    height: SIZE.1,
                }
            );
        }
    }

    #[test]
    fn live_control_is_nonactivating_localized_and_clickable() {
        let options = configured().options;
        assert_eq!(options.keys, KeyPolicy::None);
        assert_eq!(options.input, OverlayInput::Regions);
        assert_eq!(options.display, DisplayTarget::Primary);
        assert!(!options.follow_pointer && options.exclude_from_capture && !options.prewarm);
        for strings in [&i18n::EN, &i18n::JA] {
            let chosen = Rc::new(Cell::new(None));
            let clicked = chosen.clone();
            let mut rt = Runtime::new(
                Card {
                    value: Some((
                        Live {
                            generation: Generation(7),
                            secs: 65,
                            lost: None,
                            pause: PauseMode::Live,
                        },
                        strings,
                    )),
                    open: Box::new(move |id| clicked.set(Some(id))),
                },
                view,
                SIZE,
                Env::new(true, 2.0),
            );
            rt.frame(0.0);
            assert!(
                rt.elements()
                    .iter()
                    .any(|e| e.text.as_deref() == Some("01:05"))
            );
            assert!(
                rt.a11y_json()
                    .contains(&strings.meeting_return_to_live("01:05", None))
            );
            let (x, y) = rt.find("return-to-recording").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.01);
            assert_eq!(chosen.get(), Some(Generation(7)));
        }
    }
}
