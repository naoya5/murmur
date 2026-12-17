//! A dedicated canvas for the live session. Keep Stop and the two source meters outside
//! the scrolling captions. Past recordings never appear in this view, even with preview off.

use murmur_core::meetings::clock;
use murmur_runtime::meetings::{Notice, PreviewSnapshot, Snapshot};
use rune::{El, col, el, row, text};

use crate::main_window::Main;
use crate::theme::{Tokens, radius, space, text as type_};
use crate::ui;

pub(super) fn canvas(
    main: &Main,
    t: Tokens,
    snapshot: &Snapshot,
    preview: Option<&PreviewSnapshot>,
) -> El {
    let s = main.t();
    let labels = &s.meetings;
    let showing = preview.is_some();
    let elapsed = clock(snapshot.elapsed_ms);
    let controls = row()
        .key("meetings-recording-toolbar")
        .w_full()
        .items_center()
        .justify_between()
        .gap(space::S3)
        .child(
            row()
                .items_center()
                .gap(space::S2)
                .child(
                    el().key("meetings-recording-dot")
                        .size(7.0, 7.0)
                        .radius(radius::FULL)
                        .fill(t.red)
                        .a11y_hidden(),
                )
                .child(
                    text(labels.state_recording)
                        .key("meetings-state")
                        .role("status")
                        .font(type_::BODY_STRONG)
                        .color(t.ink),
                )
                .child(
                    text(elapsed.clone())
                        .key("meetings-elapsed")
                        .label(s.meeting_elapsed(&elapsed))
                        .font(type_::NUMERIC)
                        .color(t.ink2),
                ),
        )
        .child(ui::button(
            t,
            "meetings-stop",
            labels.stop,
            true,
            false,
            Main::meetings_stop,
        ));

    let mut transcript = col()
        .key("meetings-recording-transcript")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(space::S4)
        .gap(space::S3)
        .radius(radius::CARD)
        .border(1.0, t.hairline)
        .fill(t.card())
        .child(
            row()
                .key("meetings-recording-transcript-tools")
                .w_full()
                .gap(space::S2)
                .flex_wrap()
                .justify_between()
                .items_center()
                .child(
                    text(labels.active_transcript)
                        .font(type_::BODY_STRONG)
                        .color(t.ink),
                )
                .child(ui::button(
                    t,
                    "meetings-toggle-captions",
                    if showing {
                        labels.preview_off
                    } else {
                        labels.preview_on
                    },
                    false,
                    false,
                    move |main: &mut Main| {
                        if let Some(meetings) = main.meetings() {
                            meetings.set_preview(!showing);
                        }
                    },
                )),
        );
    if let Some(error) = snapshot.error {
        transcript = transcript.child(
            text(s.meeting_notice(Notice::from_code(error)))
                .key("meetings-live-error")
                .role("alert")
                .font(type_::SMALL)
                .color(t.red)
                .wrap(),
        );
    }
    if !snapshot.warnings.is_empty() {
        let mut warnings = col()
            .key("meetings-warnings")
            .w_full()
            .max_h(62.0)
            .gap(space::S1)
            .scroll(rune::ScrollSpec::default());
        for (index, warning) in snapshot.warnings.iter().enumerate() {
            warnings = warnings.child(
                text(s.meeting_warning(warning))
                    .key(format!("meetings-warning-{index}"))
                    .role("alert")
                    .font(type_::SMALL)
                    .color(t.yellow)
                    .wrap(),
            );
        }
        transcript = transcript.child(warnings);
    }
    transcript = transcript.child(match preview {
        Some(preview) => super::captions(main, t, preview),
        None => col()
            .key("meetings-captions-off")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .justify_center()
            .items_center()
            .gap(space::S1)
            .child(
                text(labels.active_preview_off)
                    .font(type_::BODY_STRONG)
                    .color(t.ink2),
            )
            .child(
                text(labels.active_preview_help)
                    .font(type_::SMALL)
                    .color(t.ink3)
                    .max_w(320.0)
                    .wrap(),
            ),
    });
    transcript = transcript.child(
        col()
            .key("meetings-recording-sources")
            .w_full()
            .gap(space::S2)
            .child(el().w_full().h(1.0).fill(t.hairline).a11y_hidden())
            .child(
                row()
                    .key("meetings-recording-levels")
                    .w_full()
                    .gap(space::S4)
                    .child(meter(
                        t,
                        "meetings-level-mic",
                        labels.level_mic,
                        snapshot.levels[0],
                    ))
                    .child(meter(
                        t,
                        "meetings-level-mac",
                        labels.level_mac,
                        snapshot.levels[1],
                    )),
            ),
    );

    col()
        .key("screen-meetings")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .items_center()
        .child(
            col()
                .key("meetings-recording-canvas")
                .w_full()
                .max_w(660.0)
                .grow(1.0)
                .min_h(0.0)
                .gap(space::S4)
                .child(
                    col()
                        .w_full()
                        .gap(space::S2)
                        .child(controls)
                        .child(
                            text(labels.active_title)
                                .key("meetings-recording-title")
                                .font(type_::HEADING)
                                .color(t.ink),
                        )
                        .child(
                            text(labels.active_local)
                                .key("meetings-recording-privacy")
                                .font(type_::SMALL)
                                .color(t.ink2)
                                .wrap(),
                        ),
                )
                .child(transcript),
        )
}

fn meter(t: Tokens, key: &str, label: &str, level: f32) -> El {
    col()
        .key(key.to_owned())
        .grow(1.0)
        .min_w(0.0)
        .gap(space::S1)
        .child(
            text(label.to_owned())
                .font(type_::CAPTION)
                .color(t.ink2)
                .wrap()
                .a11y_hidden(),
        )
        .child(ui::progress(t, Some(level), label))
}
