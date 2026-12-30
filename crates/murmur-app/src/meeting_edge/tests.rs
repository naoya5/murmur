use super::*;
use crate::i18n;
use murmur_core::meetings::{Generation, Source};
use rune::{Env, Runtime};
use std::cell::Cell;
use std::rc::Rc;

fn live(mic: MicMode, pause: PauseMode) -> RecordingControls {
    RecordingControls {
        stamp: ControlStamp {
            generation: Generation(7),
            pause_epoch: 3,
            mic_segment: 2,
        },
        elapsed_secs: 65,
        lost: None,
        mic,
        pause,
        mic_ready: pause == PauseMode::Live && matches!(mic, MicMode::Recording | MicMode::Muted),
        pause_ready: pause == PauseMode::Paused
            || (pause == PauseMode::Live && mic == MicMode::Recording),
    }
}

type Called = Rc<Cell<Option<(ControlStamp, Command)>>>;

fn screen(live: RecordingControls, s: &'static Strings) -> (Runtime<Card>, Called) {
    let called = Rc::new(Cell::new(None));
    let callback = called.clone();
    let mut rt = Runtime::new(
        Card {
            value: Some((live, s)),
            expanded: false,
            send: Box::new(move |stamp, cmd| callback.set(Some((stamp, cmd)))),
        },
        view,
        SIZE,
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    (rt, called)
}

fn press(rt: &mut Runtime<Card>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.016);
}

#[test]
fn edge_position_is_display_relative_and_fits_compact_screen() {
    for [x, y, w, h] in [[0., 0., 320., 480.], [-1440., 500., 2560., 1440.]] {
        assert_eq!(
            edge_position([x, y, w, h]),
            OverlayPlacement::Rect {
                x: w as f32 - SIZE.0 - 5.,
                y: (h as f32 - SIZE.1) / 2.,
                width: SIZE.0,
                height: SIZE.1
            }
        );
    }
}

#[test]
fn clock_remains_the_private_return_and_only_visible_controls_accept_clicks() {
    let options = configured().options;
    assert_eq!(options.keys, KeyPolicy::None);
    assert_eq!(options.input, OverlayInput::Regions);
    assert_eq!(options.display, DisplayTarget::Primary);
    assert!(!options.follow_pointer && options.exclude_from_capture && !options.prewarm);
    for s in [&i18n::JA, &i18n::EN] {
        for (mic, pause) in [
            (MicMode::Recording, PauseMode::Live),
            (MicMode::Muting, PauseMode::Live),
            (MicMode::Muted, PauseMode::Live),
            (MicMode::Resuming, PauseMode::Live),
            (MicMode::Recording, PauseMode::Pausing),
            (MicMode::Recording, PauseMode::Paused),
            (MicMode::Recording, PauseMode::Resuming),
        ] {
            let l = live(mic, pause);
            let (mut rt, called) = screen(l, s);
            let label = s.meeting_edge_status(l);
            assert!(
                rt.a11y_json()
                    .contains(&s.meeting_edge_open("01:05", label))
            );
            assert!(
                rt.elements()
                    .iter()
                    .any(|e| e.text.as_deref() == Some(label))
            );
            assert_eq!(rt.hit_regions().len(), 2);
            assert!(rt.hit_regions().iter().all(|r| r[0] > 125.));
            assert!(rt.find("edge-stop").is_none());
            press(&mut rt, "return-to-recording");
            assert_eq!(called.take(), Some((l.stamp, Command::Open)));
            press(&mut rt, "edge-options");
            assert!(called.get().is_none());
            // Collapsing or re-opening the menu never changes capture.
            press(&mut rt, "edge-options");
            press(&mut rt, "edge-options");
            assert!(rt.a11y_json().contains(&s.meeting_edge_options(true)));
            for el in rt.elements().into_iter().filter(|e| {
                matches!(
                    e.key.as_deref(),
                    Some(
                        "edge-options"
                            | "return-to-recording"
                            | "edge-mic"
                            | "edge-pause"
                            | "edge-stop"
                            | "edge-status"
                    )
                )
            }) {
                let [x, y, w, h] = el.rect;
                assert!(
                    x >= 0.
                        && y >= 0.
                        && w > 0.
                        && h > 0.
                        && x + w <= SIZE.0 + 0.1
                        && y + h <= SIZE.1 + 0.1,
                    "{:?}",
                    el.rect
                );
            }
            let expect = match pause {
                PauseMode::Paused => Some(Command::Resume),
                PauseMode::Live if mic == MicMode::Recording => Some(Command::Pause),
                _ => None,
            };
            press(&mut rt, "edge-pause");
            assert_eq!(called.take(), expect.map(|c| (l.stamp, c)));
            if !rt.state.expanded {
                press(&mut rt, "edge-options");
            }
            press(&mut rt, "edge-mic");
            let expect_mic = if l.mic_ready {
                Some(if mic == MicMode::Muted {
                    Command::ResumeMic
                } else {
                    Command::MuteMic
                })
            } else {
                None
            };
            assert_eq!(called.take(), expect_mic.map(|c| (l.stamp, c)));
            if !rt.state.expanded {
                press(&mut rt, "edge-options");
            }
            press(&mut rt, "edge-stop");
            assert_eq!(called.take(), Some((l.stamp, Command::Stop)));
            assert!(!rt.state.expanded);
        }
    }
}

#[test]
fn failed_source_dictation_loan_and_replaced_generation_never_accept_a_stale_action() {
    let mut l = live(MicMode::Muted, PauseMode::Live);
    l.mic_ready = false; // The microphone is on loan to dictation.
    for loss in [None, Some(Source::Microphone), Some(Source::MacAudio)] {
        l.lost = loss;
        let (mut rt, called) = screen(l, &i18n::EN);
        assert!(rt.a11y_json().contains(i18n::EN.meeting_edge_status(l)));
        press(&mut rt, "edge-options");
        press(&mut rt, "edge-mic");
        assert!(called.get().is_none());
        // The next recording never inherits a visible menu or a captured button command.
        let mut next = live(MicMode::Recording, PauseMode::Live);
        next.stamp.generation = Generation(8);
        rt.update(|card, tx| card.apply(next, &i18n::EN, tx));
        rt.state.dispatch(l.stamp, Command::Stop);
        rt.state.dispatch(l.stamp, Command::Open);
        assert!(!rt.state.expanded && called.get().is_none());
    }
}

#[test]
fn a_held_action_is_cancelled_on_mode_or_generation_change_but_not_on_clock_ticks() {
    let l = live(MicMode::Recording, PauseMode::Live);
    let (mut rt, called) = screen(l, &i18n::EN);
    press(&mut rt, "edge-options");
    let (x, y) = rt.find("edge-pause").unwrap();
    rt.pointer_down(x, y);
    let paused = live(MicMode::Recording, PauseMode::Paused);
    rt.update(|card, tx| card.apply(paused, &i18n::EN, tx));
    rt.frame(0.016);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    assert!(called.take().is_none());
    let (x, y) = rt.find("return-to-recording").unwrap();
    rt.pointer_down(x, y);
    let next = RecordingControls {
        stamp: ControlStamp {
            generation: Generation(8),
            ..l.stamp
        },
        ..l
    };
    rt.update(|card, tx| card.apply(next, &i18n::EN, tx));
    rt.frame(0.016);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    assert!(called.take().is_none());
    rt.pointer_down(x, y);
    let tick = RecordingControls {
        elapsed_secs: next.elapsed_secs + 1,
        ..next
    };
    rt.update(|card, tx| card.apply(tick, &i18n::EN, tx));
    rt.frame(0.016);
    rt.pointer_up(x, y);
    rt.frame(0.016);
    assert_eq!(called.take(), Some((next.stamp, Command::Open)));
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "renders synthetic edge controls with Metal; set MURMUR_PREVIEW_DIR"]
fn render_meeting_edge_states() {
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};
    let out = std::path::PathBuf::from(std::env::var_os("MURMUR_PREVIEW_DIR").unwrap());
    let (w, h) = (SIZE.0 as u32, SIZE.1 as u32);
    let gpu = Gpu::headless();
    let target = Offscreen::new(&gpu.device, w, h);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    for (lang, s) in [("ja", &i18n::JA), ("en", &i18n::EN)] {
        for (name, l, expanded) in [
            ("folded", live(MicMode::Recording, PauseMode::Live), false),
            ("recording", live(MicMode::Recording, PauseMode::Live), true),
            ("mac-only", live(MicMode::Muted, PauseMode::Live), true),
            ("paused", live(MicMode::Recording, PauseMode::Paused), true),
        ] {
            let (mut rt, _) = screen(l, s);
            if expanded {
                press(&mut rt, "edge-options");
            }
            for _ in 0..60 {
                rt.frame(1.0 / 60.0);
            }
            rt.settle_all();
            rt.frame(0.0);
            renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
            write_png(
                &out.join(format!("meeting-edge-{lang}-{name}.png")),
                w,
                h,
                &target.read(&gpu.device),
            )
            .unwrap();
        }
    }
}
