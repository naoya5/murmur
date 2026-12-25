//! Exercise the same clickable Rune controls as the desktop window, without opening a device.
use super::*;

#[test]
fn recording_entry_separates_consent_and_library_without_starting_capture() {
    for ja in [false, true] {
        for size in [(720.0, 480.0), (980.0, 660.0)] {
            let mut screen = meetings_screen("meeting-clarity-entry", true, ja, size);
            screen.press("nav-meetings");
            assert!(screen.has("meetings-start"));
            assert!(screen.has("meetings-notice-consent"));
            assert!(screen.has("meetings-list-pane"));
            assert!(!screen.has("meetings-detail-pane"));
            assert!(!screen.has("meetings-live"));
            assert!(!screen.has("meetings-notice-scope"));
            screen.press("meetings-capture-details");
            assert!(screen.has("meetings-notice-scope"));
            screen.press("meetings-capture-details");
            screen.press("meetings-start");
            assert!(screen.rt.state.confirm().is_some());
            screen.press("sheet-cancel");
            assert!(screen.rt.state.confirm().is_none());
            assert!(
                screen
                    .services
                    .meetings()
                    .unwrap()
                    .recording_controls()
                    .is_none()
            );
            assert!(!screen.services.paths().meetings.exists());
        }
    }
}

#[test]
#[ignore = "render synthetic Rune states with Metal; set MURMUR_PREVIEW_DIR to scratch"]
fn render_meeting_clarity_flow() {
    use rune::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, write_png};
    let out = std::path::PathBuf::from(std::env::var_os("MURMUR_PREVIEW_DIR").unwrap());
    let gpu = Gpu::headless();
    for (w, h) in [(720, 480), (980, 660)] {
        let target = Offscreen::new(&gpu.device, w, h);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        for (ja, lang) in [(true, "ja"), (false, "en")] {
            let mut screen =
                meetings_screen("session-flow-preview", true, ja, (w as f32, h as f32));
            screen.press("nav-meetings");
            let mut write = |screen: &mut Screen, phase: &str| {
                screen.settle();
                renderer.render_runtime_to_offscreen(
                    &gpu.device,
                    &gpu.queue,
                    &target,
                    &mut screen.rt,
                );
                write_png(
                    &out.join(format!("Murmur-{lang}-{w}-{phase}.png")),
                    w,
                    h,
                    &target.read(&gpu.device),
                )
                .unwrap();
            };
            write(&mut screen, "start");
            fake_recording(&mut screen, "demo", 74_000);
            screen.update(|main| {
                let snap = &mut main
                    .snapshot
                    .as_mut()
                    .unwrap()
                    .meetings
                    .as_mut()
                    .unwrap()
                    .snapshot;
                snap.mic_mode = Some(murmur_runtime::meetings::MicMode::Recording);
                snap.mic_control_ready = true;
                snap.pause_ready = true;
                snap.marker_count = 1;
            });
            write(&mut screen, "session");
            // Fixed synthetic dialogue only. This checks presentation, not ASR accuracy.
            screen.update(move |main| {
                use murmur_core::{
                    meetings::{Source, frame_at},
                    ports::RawTranscript,
                };
                use murmur_runtime::meetings::{Caption, PreviewSnapshot};
                let rows = [
                    (
                        Source::Microphone,
                        69_000,
                        true,
                        if ja {
                            "では、金曜日の午後にもう一度確認しましょう。"
                        } else {
                            "Let’s review the draft together on Friday afternoon."
                        },
                    ),
                    (
                        Source::MacAudio,
                        58_000,
                        false,
                        if ja {
                            "木曜日までに資料をまとめます。最初に変更点を共有しますね。"
                        } else {
                            "I’ll have the notes ready on Thursday. I’ll start with what changed."
                        },
                    ),
                ]
                .into_iter()
                .map(|(source, at, updating, msg)| Caption {
                    source,
                    start_frame: frame_at(at),
                    anchor_frame: frame_at(at),
                    updating,
                    raw: RawTranscript {
                        text: msg.into(),
                        languages: vec![],
                    }
                    .into(),
                })
                .collect();
                main.active_meeting.fixture_preview = Some(PreviewSnapshot {
                    rows,
                    unavailable: false,
                });
            });
            screen.settle();
            for key in [
                "meetings-stop",
                "meetings-mark",
                "meetings-mic-toggle",
                "meetings-pause-toggle",
                "meetings-bookmark-help",
                "meetings-caption-text",
            ] {
                let item = screen
                    .rt
                    .elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap();
                assert!(
                    item.visible[2] > 0.0
                        && item.visible[3] > 0.0
                        && item.visible[2] + 0.5 >= item.rect[2]
                        && item.visible[3] + 0.5 >= item.rect[3],
                    "{lang}/{w}:{key} {:?} clipped to {:?}",
                    item.rect,
                    item.visible
                );
            }
            assert!(
                screen
                    .text()
                    .contains(screen.rt.state.t().meetings.preview_updating)
            );
            write(&mut screen, "live");
            if w == 980 {
                let memo = format!("tab-{}", screen.rt.state.t().meetings.active_memo);
                screen.press(&memo);
                screen.press("meetings-memo-editor");
                screen.rt.ime(Ime::Commit(
                    if ja {
                        "金曜日にデモを見せる。"
                    } else {
                        "Prepare Friday’s demo."
                    }
                    .into(),
                ));
                screen.press("meetings-layout");
                write(&mut screen, "split");
            }
        }
    }
}
