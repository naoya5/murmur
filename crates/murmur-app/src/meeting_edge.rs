//! A content-free return path and controls for a meeting behind another window.

use crate::i18n::Strings;
use crate::main_window::Main;
use crate::theme::{Tokens, radius, space, text as type_};
use crate::ui;
use murmur_runtime::meetings::{ControlStamp, MicMode, PauseMode, RecordingControls};
use rune::{
    Align, AppHandle, Cx, DisplayTarget, El, KeyPolicy, OverlayHandle, OverlayInput,
    OverlayOptions, OverlayPlacement, OverlaySpec, ScreenEdge, col, row, text,
};

// Only the two compact buttons accept clicks while folded. The transparent
// space to their left fits the expanded menu without moving the clock.
const SIZE: (f32, f32) = (298.0, 126.0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    Open,
    MuteMic,
    ResumeMic,
    Pause,
    Resume,
    Stop,
}

impl Command {
    pub(crate) fn available(self, live: RecordingControls) -> bool {
        match self {
            Self::Open | Self::Stop => true,
            Self::MuteMic => live.mic_ready && live.mic == MicMode::Recording,
            Self::ResumeMic => live.mic_ready && live.mic == MicMode::Muted,
            Self::Pause => live.pause_ready && live.pause == PauseMode::Live,
            Self::Resume => live.pause_ready && live.pause == PauseMode::Paused,
        }
    }
}

#[derive(Default)]
pub(crate) struct Edge {
    focused: bool,
    panel: Option<OverlayHandle<Card>>,
    shown: Option<(RecordingControls, bool)>,
    placement: Option<OverlayPlacement>,
}

impl Edge {
    pub(crate) fn showing(&self, stamp: ControlStamp) -> bool {
        self.shown
            .is_some_and(|(l, _)| l.stamp.generation == stamp.generation)
    }

    pub(crate) fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }

    /// Reuse a single panel per recording; no surface or timer when Meetings isn't recording.
    pub(crate) fn sync(
        &mut self,
        main: Option<AppHandle<Main>>,
        live: Option<RecordingControls>,
        meetings_tab: bool,
        strings: &'static Strings,
    ) {
        let Some(live) = live else {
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
                panel.update(|card, tx| {
                    tx.cancel_pointer();
                    card.value = None;
                    card.expanded = false;
                });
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
                        expanded: false,
                        send: Box::new(move |stamp, cmd| {
                            main_window
                                .update(move |main, tx| main.edge_meeting_action(stamp, cmd, tx));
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
        panel.update(move |card, tx| card.apply(live, strings, tx));
        if self.shown.replace(state).is_none() {
            panel.show();
        }
    }
}

struct Card {
    value: Option<(RecordingControls, &'static Strings)>,
    expanded: bool,
    send: Box<dyn Fn(ControlStamp, Command)>,
}

impl Card {
    fn apply(&mut self, live: RecordingControls, s: &'static Strings, tx: &mut rune::Tx) {
        // A held press must not turn from "pause" into "resume" while the
        // pointer rests over the same coordinates. Ordinary clock ticks are fine.
        if self.value.is_some_and(|(before, strings)| {
            let before = RecordingControls {
                elapsed_secs: live.elapsed_secs,
                ..before
            };
            before != live || strings.locale.tight() != s.locale.tight()
        }) {
            tx.cancel_pointer();
        }
        if self
            .value
            .is_none_or(|(prev, _)| prev.stamp.generation != live.stamp.generation)
        {
            self.expanded = false;
        }
        self.value = Some((live, s));
    }

    fn dispatch(&mut self, seen: ControlStamp, cmd: Command) {
        let Some((live, _)) = self.value else { return };
        if live.stamp != seen || !cmd.available(live) || (!self.expanded && cmd != Command::Open) {
            return;
        }
        self.expanded = false;
        (self.send)(seen, cmd);
    }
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
    let mut root = row()
        .w_full()
        .h_full()
        .items_center()
        .justify_end()
        .gap(space::S1);
    let Some((live, s)) = card.value else {
        return root;
    };
    let t = Tokens::dark();
    let stamp = live.stamp;
    let clock = format!(
        "{:02}:{:02}",
        live.elapsed_secs / 60,
        live.elapsed_secs % 60
    );
    let status = s.meeting_edge_status(live);
    let signal = if live.lost.is_some() {
        t.red
    } else if live.pause != PauseMode::Live || live.mic != MicMode::Recording {
        t.yellow
    } else {
        t.green
    };
    let symbol = match (live.lost, live.pause, live.mic) {
        (Some(_), _, _) => "!",
        (_, PauseMode::Paused, _) => "Ⅱ",
        (_, PauseMode::Live, MicMode::Recording | MicMode::Muted) => "●",
        _ => "…",
    };
    if card.expanded {
        let mic = match live.mic {
            MicMode::Muted | MicMode::Resuming => (Command::ResumeMic, s.meetings.resume_mic),
            _ => (Command::MuteMic, s.meeting_edge_mute()),
        };
        let pause = match live.pause {
            PauseMode::Paused | PauseMode::Resuming => (Command::Resume, s.meetings.resume_all),
            _ => (Command::Pause, s.meetings.pause_all),
        };
        let mut menu = col()
            .key("edge-actions")
            .hit()
            .w(144.0)
            .padding(space::S1)
            .gap(space::S1)
            .radius(radius::PANEL)
            .fill(t.glass_solid)
            .border(1.0, t.glass_edge);
        for (key, (cmd, label)) in [
            ("edge-mic", mic),
            ("edge-pause", pause),
            ("edge-stop", (Command::Stop, s.meetings.stop)),
        ] {
            let enabled = cmd.available(live);
            let button = ui::button(t, key, label, false, !enabled, move |card: &mut Card| {
                card.dispatch(stamp, cmd)
            })
            .w_full();
            menu = menu.child(if enabled { button.hit() } else { button });
        }
        root = root.child(menu);
    }
    root.child(
        row()
            .key("edge-pill")
            .items_center()
            .padding(space::S1)
            .gap(2.0)
            .radius(radius::PANEL)
            .fill(t.glass_solid)
            .border(1.0, t.glass_edge)
            .child(
                col()
                    .key("return-to-recording")
                    .size(102.0, 44.0)
                    .center()
                    .gap(1.0)
                    .radius(radius::CONTROL)
                    .hover_fill(t.fill_hover)
                    .press(t.fill_active)
                    .role("button")
                    .focusable(true)
                    .label(s.meeting_edge_open(&clock, status))
                    .hit()
                    .on_press(move |card: &mut Card| card.dispatch(stamp, Command::Open))
                    .child(
                        text(status)
                            .key("edge-status")
                            .font(type_::CAPTION)
                            .color(signal)
                            .a11y_hidden(),
                    )
                    .child(
                        row()
                            .items_center()
                            .gap(space::S1)
                            .a11y_hidden()
                            .child(text(symbol).font(type_::CAPTION).color(signal))
                            .child(text(clock).key("elapsed").font(type_::NUMERIC).color(t.ink))
                            .child(text("↗").font(type_::CAPTION).color(t.ink2)),
                    ),
            )
            .child(
                ui::icon_button(
                    t,
                    "edge-options",
                    if card.expanded { "×" } else { "⋯" },
                    s.meeting_edge_options(card.expanded),
                    false,
                    move |card: &mut Card| {
                        if card
                            .value
                            .is_some_and(|(l, _)| l.stamp.generation == stamp.generation)
                        {
                            card.expanded = !card.expanded;
                        }
                    },
                )
                .size(30.0, 44.0)
                .hit(),
            ),
    )
}

#[cfg(test)]
mod tests;
