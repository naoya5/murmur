//! The compact recording session and expanded transcript/memo view.
//! Only the window owns the mutable draft; it never enters a transcript, model or export.

use murmur_core::meetings::clock;
use murmur_runtime::meetings::{MicMode, Notice, PreviewSnapshot, Snapshot};
use rune::{El, TextEdit, col, el, row, text};
use rune_kit::TextArea;

use crate::main_window::Main;
use crate::theme::{Tokens, radius, space, text as type_};
use crate::ui;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Pane {
    #[default]
    Transcript,
    Memo,
}

#[derive(Default)]
pub(crate) struct Active {
    id: Option<String>,
    pane: Pane,
    expanded: bool,
    memo: TextEdit,
    // A headless Rune renderer has no audio session. Synthetic, in-memory captions can
    // exercise the real layout without starting a microphone or touching a local model.
    #[cfg(test)]
    pub(crate) fixture_preview: Option<PreviewSnapshot>,
}

impl Active {
    pub(crate) fn belongs_to(&self, id: &str) -> bool {
        self.id.as_deref() == Some(id)
    }

    pub(crate) fn begin(&mut self, id: String) {
        if !self.belongs_to(&id) {
            *self = Self {
                id: Some(id),
                ..Self::default()
            };
        }
    }
}

pub(super) fn canvas(
    main: &Main,
    t: Tokens,
    snapshot: &Snapshot,
    preview: Option<&PreviewSnapshot>,
) -> El {
    let s = main.t();
    let labels = &s.meetings;
    let elapsed = clock(snapshot.elapsed_ms);
    let active = &main.active_meeting;
    let draft_id = snapshot
        .capture_id
        .as_deref()
        .filter(|id| active.belongs_to(id));
    #[cfg(test)]
    let preview = preview.or_else(|| draft_id.and(active.fixture_preview.as_ref()));
    let stop_id = snapshot.capture_id.clone();
    let mic_id = snapshot.capture_id.clone();
    let (mic_action, mic_status, mute) = match snapshot.mic_mode {
        Some(MicMode::Muted) if snapshot.mic_dictation_active => {
            (labels.resume_mic, labels.mic_dictation_active, false)
        }
        Some(MicMode::Muted) => (labels.resume_mic, labels.mic_muted, false),
        Some(MicMode::Muting) => (labels.mic_muting, labels.mic_muting, true),
        Some(MicMode::Resuming) => (labels.mic_resuming, labels.mic_resuming, false),
        _ => (labels.mute_mic, labels.state_recording, true),
    };
    use murmur_runtime::meetings::PauseMode;
    let pause_id = snapshot.capture_id.clone();
    let pause_epoch = snapshot.pause_epoch;
    let pause_mode = snapshot.pause_mode;
    let (pause_label, status) = match pause_mode {
        PauseMode::Live => (labels.pause_all, mic_status),
        PauseMode::Pausing => (labels.pause_all, labels.pausing_all),
        PauseMode::Paused => (labels.resume_all, labels.paused_all),
        PauseMode::Resuming => (labels.resume_all, labels.resuming_all),
    };
    let source_loss = snapshot.warnings.iter().any(|warning| {
        matches!(
            warning,
            murmur_core::meetings::Warning::SourceLost { .. }
                | murmur_core::meetings::Warning::SourceMissing { .. }
        )
    });
    let header = row()
        .key("meetings-recording-toolbar")
        .w_full()
        .items_center()
        .gap(space::S2)
        .flex_wrap()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(labels.active_title)
                        .key("meetings-recording-title")
                        .font(type_::TITLE)
                        .color(t.ink),
                )
                .child(
                    row()
                        .items_center()
                        .gap(space::S2)
                        .child(
                            el().key("meetings-recording-dot")
                                .size(7.0, 7.0)
                                .radius(radius::FULL)
                                .fill(if pause_mode == PauseMode::Live {
                                    t.red
                                } else {
                                    t.ink2
                                })
                                .a11y_hidden(),
                        )
                        .child(
                            text(status)
                                .key("meetings-state")
                                .role("status")
                                .font(type_::SMALL)
                                .color(t.ink2),
                        )
                        .child(
                            text(elapsed.clone())
                                .key("meetings-elapsed")
                                .label(s.meeting_elapsed(&elapsed))
                                .font(type_::NUMERIC)
                                .color(t.ink),
                        ),
                ),
        )
        .child(ui::button(
            t,
            "meetings-stop",
            labels.stop,
            true,
            stop_id.is_none(),
            move |main: &mut Main| {
                if let Some(id) = &stop_id {
                    main.confirm_meeting_stop(id);
                }
            },
        ));
    let controls = row()
        .key("meetings-capture-controls")
        .w_full()
        .items_center()
        .gap(space::S2)
        .flex_wrap()
        .child(ui::button(
            t,
            "meetings-pause-toggle",
            pause_label,
            false,
            pause_id.is_none() || !snapshot.pause_ready,
            move |main: &mut Main| {
                if let Some(id) = pause_id.as_deref() {
                    if pause_mode == PauseMode::Paused {
                        main.confirm_meeting_resume(id, pause_epoch);
                    } else if let Some(m) = main.meetings() {
                        m.set_paused(id, pause_epoch, true);
                    }
                }
            },
        ))
        .child(ui::button(
            t,
            "meetings-mic-toggle",
            mic_action,
            false,
            mic_id.is_none() || !snapshot.mic_control_ready,
            move |main: &mut Main| {
                if let Some((meetings, id)) = main.meetings().zip(mic_id.as_deref()) {
                    meetings.set_mic_muted(id, mute);
                }
            },
        ))
        .child(el().grow(1.0))
        .child(ui::button(
            t,
            "meetings-hide",
            labels.active_hide,
            false,
            false,
            Main::hide_meeting_window,
        ));
    let header = col().w_full().gap(space::S2).child(header).child(controls);
    let handoff_id = snapshot.capture_id.clone();
    let enabled = snapshot.dictation_handoff_enabled;
    let epoch = snapshot.handoff_epoch;
    let header = header.child(ui::setting_row(
        t,
        "meetings-dictation-handoff",
        if enabled {
            labels.handoff_disable
        } else {
            labels.handoff_enable
        }
        .to_owned(),
        Some(
            if snapshot.auto_mic_return_pending {
                labels.handoff_pending
            } else {
                labels.handoff_hint
            }
            .to_owned(),
        ),
        None,
        Some(enabled),
        ui::toggle(t, enabled),
        Some(move |main: &mut Main| {
            if let Some((meetings, id)) = main.meetings().zip(handoff_id.as_deref()) {
                meetings.set_dictation_handoff(id, epoch, !enabled);
            }
        }),
    ));
    let header = if snapshot.mic_mode == Some(MicMode::Muted) {
        header.child(
            text(labels.pause_requires_mic)
                .font(type_::CAPTION)
                .color(t.ink2)
                .wrap(),
        )
    } else {
        header
    };
    let tabs = row()
        .key("meetings-live-toolbar")
        .w_full()
        .items_center()
        .gap(space::S1)
        .flex_wrap()
        .child(
            ui::tabs(
                t,
                "meetings-live-tabs",
                labels.active_title,
                &[labels.active_transcript, labels.active_memo],
                active.pane as usize,
                |main: &mut Main, selected| {
                    if let Some(pane) = [Pane::Transcript, Pane::Memo].get(selected) {
                        main.active_meeting.pane = *pane;
                        // Picking a tab is a request to focus that pane, even from split view.
                        main.active_meeting.expanded = false;
                    }
                },
            )
            .w(220.0)
            .grow(1.0),
        )
        .child(ui::button(
            t,
            "meetings-layout",
            if active.expanded {
                labels.active_collapse
            } else {
                labels.active_expand
            },
            false,
            false,
            |main: &mut Main| main.active_meeting.expanded = !main.active_meeting.expanded,
        ));

    let memo = || match draft_id {
        Some(id) => memo_panel(main, t, id, false),
        None => pane(t, "meetings-memo-panel"),
    };
    let transcript = || {
        transcript_panel(
            main,
            t,
            preview,
            snapshot.capture_id.clone(),
            snapshot.preview_blocked,
        )
    };
    let panels = if active.expanded {
        row()
            .key("meetings-live-split")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(space::S2)
            .child(transcript().w(0.0))
            .child(memo().w(0.0))
    } else {
        match active.pane {
            Pane::Memo => memo(),
            Pane::Transcript => transcript(),
        }
    };
    let mut frame = col()
        .key("meetings-recording-canvas")
        .w_full()
        .max_w(if active.expanded { 980.0 } else { 760.0 })
        .grow(1.0)
        .min_h(0.0)
        .padding(space::S3)
        .gap(space::S2)
        .radius(radius::CARD)
        .fill(t.well)
        .border(1.0, t.hairline)
        .child(header)
        .child(tabs);
    if let Some(error) = snapshot.error {
        frame = frame.child(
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
            .max_h(46.0)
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
        frame = frame.child(warnings);
    }
    col()
        .key("screen-meetings")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .items_center()
        .child(
            frame
                .child(panels)
                .child(super::markers::live(main, t, snapshot))
                .child(
                    row()
                        .key("meetings-recording-levels")
                        .w_full()
                        .gap(space::S4)
                        .child(meter(
                            t,
                            "meetings-level-mic",
                            labels.mic_source,
                            snapshot.levels[0],
                        ))
                        .child(meter(
                            t,
                            "meetings-level-mac",
                            labels.mac_source,
                            snapshot.levels[1],
                        )),
                )
                .child(
                    text(match pause_mode {
                        PauseMode::Live => match snapshot.mic_mode {
                            Some(MicMode::Muting) => labels.closing_mic_scope,
                            Some(MicMode::Resuming) => labels.reopening_mic_scope,
                            Some(MicMode::Muted) if snapshot.auto_mic_return_pending => {
                                labels.handoff_pending
                            }
                            Some(MicMode::Muted) if snapshot.mic_dictation_active => {
                                labels.borrowed_mic_scope
                            }
                            _ if source_loss => labels.source_loss_scope,
                            Some(MicMode::Muted) => labels.mic_scope,
                            _ => labels.both_scope,
                        },
                        PauseMode::Pausing => labels.pause_closing_scope,
                        PauseMode::Paused => labels.pause_scope,
                        PauseMode::Resuming => labels.pause_resume_scope,
                    })
                    .key("meetings-mic-scope")
                    .font(type_::CAPTION)
                    .color(t.ink3)
                    .wrap(),
                ),
        )
}

fn pane(t: Tokens, key: &'static str) -> El {
    col()
        .key(key)
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .padding(space::S2)
        .gap(space::S2)
        .radius(radius::SM)
        .border(1.0, t.hairline)
        .fill(t.card())
}

fn transcript_panel(
    main: &Main,
    t: Tokens,
    preview: Option<&PreviewSnapshot>,
    id: Option<String>,
    preview_blocked: bool,
) -> El {
    let labels = &main.t().meetings;
    let showing = preview.is_some();
    pane(t, "meetings-recording-transcript")
        .child(
            row()
                .w_full()
                .gap(space::S1)
                .flex_wrap()
                .items_center()
                .justify_between()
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
                    id.is_none() || preview_blocked,
                    move |main: &mut Main| {
                        if let Some((meetings, id)) = main.meetings().zip(id.as_deref()) {
                            meetings.set_preview(id, !showing);
                        }
                    },
                )),
        )
        .child(match preview {
            Some(preview) => super::captions(main, t, preview),
            None => col()
                .key("meetings-captions-off")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .justify_center()
                .gap(space::S1)
                .child(
                    text(labels.active_preview_off)
                        .font(type_::BODY_STRONG)
                        .color(t.ink2)
                        .wrap(),
                )
                .child(
                    text(if preview_blocked {
                        labels.mic_preview_blocked
                    } else {
                        labels.active_preview_help
                    })
                    .font(type_::SMALL)
                    .color(t.ink3)
                    .wrap(),
                ),
        })
}

fn memo_panel(main: &Main, t: Tokens, id: &str, review: bool) -> El {
    let s = main.t();
    let memo = &main.active_meeting.memo;
    let copy_id = id.to_owned();
    let enter_id = id.to_owned();
    let box_ = TextArea::new(memo)
        .width(None)
        .rows(if review { 6 } else { 3 })
        .max_height(if review { 180.0 } else { 96.0 })
        .scroll_bar(true)
        .label(s.meetings.active_memo)
        .description(s.meetings.active_memo_local)
        .placeholder(s.meetings.active_memo_hint)
        .on_edit(|main: &mut Main| &mut main.active_meeting.memo)
        .on_submit(move |main: &mut Main, _| {
            if main.active_meeting.belongs_to(&enter_id) {
                main.active_meeting.memo.insert("\n");
            }
        })
        .build(&ui::kit(t))
        .key(format!("meeting-memo-{id}"));
    let box_ = col().key("meetings-memo-editor").w_full().child(box_);
    let header = row()
        .w_full()
        .gap(space::S1)
        .flex_wrap()
        .items_center()
        .justify_between()
        .child(
            text(s.meetings.active_memo)
                .font(type_::BODY_STRONG)
                .color(t.ink),
        )
        .child(ui::button(
            t,
            "meetings-copy-memo",
            s.common.copy,
            false,
            memo.text.is_empty(),
            move |main: &mut Main| {
                if main.active_meeting.belongs_to(&copy_id)
                    && !main.active_meeting.memo.text.is_empty()
                {
                    let body = main.active_meeting.memo.text.clone();
                    main.copy(&body);
                }
            },
        ));
    let body = text(s.meetings.active_memo_local)
        .font(type_::CAPTION)
        .color(t.ink2)
        .wrap();
    if review {
        return col()
            .key("meetings-review-memo")
            .w_full()
            .gap(space::S2)
            .child(header)
            .child(box_)
            .child(body);
    }
    pane(t, "meetings-memo-panel")
        .child(header)
        .child(box_)
        .child(body)
}

pub(super) fn review_memo(main: &Main, t: Tokens, id: &str) -> El {
    let memo = &main.active_meeting.memo;
    if main.active_meeting.belongs_to(id) && !memo.text.is_empty() {
        memo_panel(main, t, id, true)
    } else {
        el().a11y_hidden()
    }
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
