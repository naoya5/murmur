//! Meetings (experimental): the notice, the two live tracks, the recordings and one transcript.
//!
//! The screen holds no state of its own beyond what `Main` keeps: it draws the coordinator's
//! snapshot (read by `views::load`), sends presses straight to the runtime, and asks before it
//! deletes anything. Every rule it looks like it makes is the runtime's: which action is legal in
//! which state, whether a retry can work, why a record is interrupted. The words all come from
//! `crate::i18n`.
//!
//! Layout: the notice and the live card above, then the recordings on the left and the selected
//! transcript on the right, each in its own scroll area, so 980x660 keeps Stop and Copy reachable.

mod active;
pub(crate) use active::Active;
mod imports;
pub(crate) use imports::Imports;
mod library;
pub use library::Library;
mod markers;
mod notes;
mod removal;
mod tags;

mod handoff;

use murmur_core::meetings::Summary;
use murmur_core::meetings::{self as core_meetings, RecordState, State};
use murmur_runtime::meetings::Snapshot;
use rune::{El, col, el, row, text};

use crate::format::{format_duration, format_when};
use crate::main_window::{ConfirmAction, Main};
use crate::theme::{Tokens, Tone, radius, space, text as type_};
use crate::ui::{self, Confirm};

/// The Meetings screen.
pub fn view(main: &Main, t: Tokens) -> El {
    let s = main.t();
    let Some(view) = main
        .snapshot()
        .and_then(|snapshot| snapshot.meetings.as_ref())
    else {
        // No coordinator behind the window (the placeholder spec): say so rather than guess.
        return ui::padded_panel(t).child(
            text(s.meetings.off_body.to_owned())
                .key("meetings-unavailable")
                .font(type_::BODY)
                .color(t.ink2)
                .wrap(),
        );
    };
    let snapshot = &view.snapshot;
    // Read only at draw time: a slow library refresh must not bring old captions back.
    if snapshot.enabled && snapshot.supported && snapshot.state == State::Recording {
        let preview = snapshot
            .capture_id
            .as_deref()
            .and_then(|id| main.meetings()?.preview(id));
        return active::canvas(main, t, snapshot, preview.as_ref());
    }
    let mut screen = col()
        .key("screen-meetings")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S3)
        .child(header(main, t, snapshot));
    if !snapshot.enabled {
        return screen.child(
            ui::padded_panel(t)
                .child(ui::empty_state(
                    t,
                    s.meetings.off_title.to_owned(),
                    Some(s.meetings.off_body),
                ))
                .child(ui::button(
                    t,
                    "meetings-open-settings",
                    s.meetings.open_settings,
                    false,
                    false,
                    |main: &mut Main| {
                        main.settings_ui
                            .select_tab(crate::views::settings::SettingsTab::Recording);
                        main.set_tab(crate::main_window::Tab::Settings);
                    },
                )),
        );
    }
    if !snapshot.supported {
        return screen.child(ui::padded_panel(t).child(ui::empty_state(
            t,
            s.meetings.unsupported_title.to_owned(),
            Some(s.meetings.unsupported_body),
        )));
    }
    if main.imports.active && !main.meeting_records_hidden && snapshot.state.accepts_start() {
        return imports::view(main, t, snapshot);
    }
    if snapshot.state.accepts_start() {
        screen = screen.child(notice_card(main, t));
    }
    // A static "Ready" panel competes with Start and says nothing about a saved recording.
    if !snapshot.state.accepts_start() || snapshot.error.is_some() {
        screen = screen.child(live_card(main, t, snapshot));
    }
    if !snapshot.warnings.is_empty() {
        screen = screen.child(warnings_card(main, t, snapshot));
    }
    screen.child(records(main, t, snapshot, view))
}

/// The title, the badge and the one primary action for the current state.
fn header(main: &Main, t: Tokens, snapshot: &Snapshot) -> El {
    let s = main.t();
    let state = snapshot.state;
    let mut trailing = row().key("meetings-actions").gap(space::S2).items_center();
    if snapshot.enabled && snapshot.supported {
        if state.accepts_start() && !main.meeting_records_hidden {
            trailing = trailing.child(ui::button(
                t,
                "meetings-audio-files",
                crate::i18n::import_strings(s.locale.tight()).nav,
                false,
                false,
                Main::open_imports,
            ));
        }
        trailing = match state {
            State::Off | State::Idle | State::Interrupted => trailing,
            State::Starting => trailing.child(ui::button(
                t,
                "meetings-cancel-open",
                s.meetings.cancel_open,
                true,
                false,
                |main: &mut Main| main.meetings_stop(),
            )),
            State::Recording => trailing,
            State::Stopping => trailing.child(ui::button(
                t,
                "meetings-stopping",
                s.meetings.cancel_open,
                true,
                true,
                |_: &mut Main| {},
            )),
            State::Processing => trailing.child(ui::button(
                t,
                "meetings-cancel-processing",
                s.meetings.cancel_processing,
                false,
                false,
                |main: &mut Main| main.meetings_cancel(),
            )),
        };
    }
    ui::view_header(
        t,
        s.meetings.title.to_owned(),
        Some(ui::badge(
            t,
            "meetings-badge",
            s.meetings.badge,
            Tone::Accent,
        )),
    )
    .child(el().grow(1.0))
    .child(trailing)
}

/// Keep the scope and consent visible at the point of action. Only the additional device
/// and retention details are collapsible; Start still opens the explicit confirmation sheet.
fn notice_card(main: &Main, t: Tokens) -> El {
    let labels = &main.t().meetings;
    let expanded = main.library.show_capture_details;
    let mut card = col()
        .key("meetings-notice")
        .w_full()
        .padding(space::S3)
        .gap(space::S2)
        .radius(radius::SM)
        .fill(t.well)
        .border(1.0, t.hairline)
        .child(
            text(labels.new_recording)
                .key("meetings-notice-title")
                .font(type_::TITLE)
                .color(t.ink),
        )
        .child(
            col()
                .w_full()
                .gap(2.0)
                .child(body(text(labels.capture_sources).key("meetings-notice-body")).color(t.ink))
                .child(
                    body(text(labels.consent_consent).key("meetings-notice-consent")).color(t.ink2),
                ),
        )
        .child(
            row()
                .gap(space::S2)
                .items_center()
                .flex_wrap()
                .child(ui::button(
                    t,
                    "meetings-start",
                    labels.start,
                    true,
                    main.meetings().is_some_and(|m| m.import_state().1.busy()),
                    Main::meetings_start,
                ))
                .child(ui::button(
                    t,
                    "meetings-capture-details",
                    if expanded {
                        labels.close_details
                    } else {
                        labels.capture_details
                    },
                    false,
                    false,
                    |main: &mut Main| {
                        main.library.show_capture_details = !main.library.show_capture_details
                    },
                )),
        );
    if expanded {
        card = card.child(
            col()
                .w_full()
                .max_h(92.0)
                .scroll(rune::ScrollSpec::default())
                .gap(space::S1)
                .child(body(text(labels.active_local)).color(t.ink2))
                .child(body(text(labels.consent_body)).color(t.ink2))
                .child(body(text(labels.consent_scope).key("meetings-notice-scope")).color(t.ink2)),
        );
    }
    card
}

fn body(element: El) -> El {
    element.font(type_::SMALL).wrap().max_w(720.0)
}

/// The live card: the state word, the clock, the two track levels and the progress.
fn live_card(main: &Main, t: Tokens, snapshot: &Snapshot) -> El {
    let s = main.t();
    let state_word = match snapshot.state {
        State::Off => s.meetings.state_idle,
        State::Idle => s.meetings.state_idle,
        State::Starting => s.meetings.state_opening,
        State::Recording => s.meetings.state_recording,
        State::Stopping => s.meetings.state_stopping,
        State::Processing => s.meetings.state_processing,
        State::Interrupted => s.meetings.state_idle,
    };
    let mut card = col()
        .key("meetings-live")
        .w_full()
        .padding(space::S3)
        .gap(space::S2)
        .radius(radius::SM)
        .fill(t.well)
        .border(1.0, t.hairline)
        .child(
            row()
                .key("meetings-live-head")
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text(state_word.to_owned())
                        .key("meetings-state")
                        .role("status")
                        .font(type_::BODY_STRONG)
                        .color(t.ink),
                )
                .child(
                    text(match snapshot.state {
                        State::Recording => {
                            s.meeting_elapsed(&core_meetings::clock(snapshot.elapsed_ms))
                        }
                        _ => String::new(),
                    })
                    .key("meetings-elapsed")
                    .font(type_::NUMERIC)
                    .color(t.ink2),
                ),
        );
    if snapshot.state == State::Recording || snapshot.state == State::Starting {
        card = card
            .child(level(
                t,
                "meetings-level-mic",
                s.meetings.level_mic,
                snapshot.levels[0],
            ))
            .child(level(
                t,
                "meetings-level-mac",
                s.meetings.level_mac,
                snapshot.levels[1],
            ));
    }
    if snapshot.state == State::Processing {
        let (done, total) = snapshot.progress.unwrap_or((0, 0));
        let fraction = if total == 0 {
            None
        } else {
            Some(done as f32 / total as f32)
        };
        card = card
            .child(ui::progress(t, fraction, s.meeting_progress(done, total)))
            .child(
                text(s.meeting_progress(done, total))
                    .key("meetings-progress")
                    .font(type_::SMALL)
                    .color(t.ink2),
            );
    }
    if let Some(error) = snapshot.error {
        card = card.child(
            text(s.meeting_notice(murmur_runtime::meetings::Notice::from_code(error)))
                .key("meetings-live-error")
                .role("alert")
                .font(type_::SMALL)
                .color(t.red)
                .wrap(),
        );
    }
    card
}

/// One track's level, with its source label.
fn level(t: Tokens, key: &'static str, label: &str, value: f32) -> El {
    row()
        .key(key)
        .w_full()
        .items_center()
        .gap(space::S3)
        .child(
            text(label.to_owned())
                .key("meetings-level-label")
                .font(type_::SMALL)
                .color(t.ink2)
                .max_w(180.0)
                .a11y_hidden(),
        )
        .child(
            el().grow(1.0)
                .min_w(0.0)
                .child(ui::progress(t, Some(value), label)),
        )
}

/// The typed warnings of the last run, as sentences.
fn warnings_card(main: &Main, t: Tokens, snapshot: &Snapshot) -> El {
    let s = main.t();
    let mut card = col()
        .key("meetings-warnings")
        .w_full()
        .padding(space::S3)
        .gap(space::S1)
        .radius(radius::SM)
        .fill(t.well)
        .border(1.0, t.hairline)
        .child(
            text(s.meetings.warnings.to_owned())
                .key("meetings-warnings-title")
                .font(type_::BODY_STRONG)
                .color(t.yellow),
        );
    for warning in &snapshot.warnings {
        card = card.child(
            text(s.meeting_warning(warning))
                .key("meetings-warning")
                .font(type_::SMALL)
                .color(t.ink2)
                .wrap(),
        );
    }
    card
}

/// A short, newest-first feed. The stop control and preview label stay outside the scroll area.
fn captions(main: &Main, t: Tokens, preview: &murmur_runtime::meetings::PreviewSnapshot) -> El {
    let labels = &main.t().meetings;
    let mut feed = col()
        .key("meetings-caption-feed")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S2)
        .scroll(rune::ScrollSpec::default());
    if preview.rows.is_empty() {
        feed = feed.child(
            text(if preview.unavailable {
                labels.preview_unavailable
            } else {
                labels.preview_waiting
            })
            .key("meetings-caption-status")
            .role("status")
            .font(type_::SMALL)
            .color(if preview.unavailable {
                t.yellow
            } else {
                t.ink2
            })
            .wrap(),
        );
    }
    for caption in &preview.rows {
        let source = match caption.source {
            core_meetings::Source::Microphone => labels.mic_source,
            core_meetings::Source::MacAudio => labels.mac_source,
        };
        let time = core_meetings::clock(core_meetings::ms_at_frame(caption.start_frame));
        let source_id = caption.source.order();
        let anchor = caption.anchor_frame;
        let meta = if caption.updating {
            format!("{time}   {source} · {}", labels.preview_updating)
        } else {
            format!("{time}   {source}")
        };
        feed = feed.child(
            col()
                .key(format!("meetings-caption-{source_id}-{anchor}"))
                .w_full()
                .gap(2.0)
                .child(
                    text(meta)
                        .key("meetings-caption-time")
                        .font(type_::CAPTION)
                        .color(t.ink2),
                )
                .child(
                    text(caption.raw.text.clone())
                        .key("meetings-caption-text")
                        .font(type_::BODY)
                        .color(t.ink)
                        .wrap(),
                ),
        );
    }
    col()
        .key("meetings-captions")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S2)
        .child(
            text(labels.preview_title)
                .key("meetings-caption-title")
                .font(type_::SMALL)
                .color(t.ink2)
                .wrap(),
        )
        .child(feed)
}

/// The recordings on the left and the selected transcript on the right.
fn records(main: &Main, t: Tokens, snapshot: &Snapshot, view: &crate::views::MeetingView) -> El {
    let s = main.t();
    if main.meeting_records_hidden {
        return ui::button(
            t,
            "meeting-show-recordings",
            s.meetings.show_recordings,
            false,
            false,
            |main: &mut Main| main.meeting_records_hidden = false,
        );
    }
    let records = main.library.rows(
        snapshot,
        main.meetings().map(|m| m.content_epoch()),
        chrono::Utc::now().timestamp_millis(),
    );
    let selected = records.iter().find_map(|(summary, _)| {
        (snapshot.selected.as_deref() == Some(summary.id.as_str())).then_some(*summary)
    });
    let list = if records.is_empty() {
        main.library.empty(main, t)
    } else {
        let rows: Vec<El> = records
            .into_iter()
            .enumerate()
            .map(|(index, (record, first))| record_row(main, t, snapshot, record, index, first))
            .collect();
        col()
            .key("meetings-list")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(rune::ScrollSpec::default())
            .child(ui::panel(t).children(rows))
    };
    let list_pane = col()
        .key("meetings-list-pane")
        .h_full()
        .min_h(0.0)
        .gap(space::S2)
        .child(ui::section_header(t, s.meetings.list_title))
        .child(library::search_bar(main, t))
        .child(tags::filter(main, t))
        .child(list);
    let mut body = row()
        .key("meetings-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(space::S3);
    if selected.is_none() {
        return body.child(list_pane.w_full());
    }
    body = body.child(list_pane.w(290.0).min_w(220.0));
    body.child(
        col()
            .key("meetings-detail-pane")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .min_h(0.0)
            .gap(space::S2)
            .child(ui::section_header(t, s.meetings.detail_title))
            .child(detail_pane(main, t, selected, view)),
    )
}

/// One recording: when, how long, how it ended, and how many turns it holds.
fn record_row(
    main: &Main,
    t: Tokens,
    snapshot: &Snapshot,
    record: &Summary,
    index: usize,
    first: Option<u64>,
) -> El {
    let s = main.t();
    let ja = s.locale.tight();
    let selected = snapshot.selected.as_deref() == Some(record.id.as_str());
    let id = record.id.clone();
    let when = format_when(record.started_at_ms, ja);
    let title = record.title.as_deref().unwrap_or(&when);
    let status_tone = match record.state {
        RecordState::Ready => Tone::Ok,
        RecordState::Partial => Tone::Warn,
        RecordState::Interrupted => Tone::Warn,
    };
    let mut line = row()
        .key("meetings-row-line")
        .w_full()
        .items_center()
        .gap(space::S2)
        .child(
            text(title.to_owned())
                .key("meetings-row-when")
                .font(if selected {
                    type_::BODY_STRONG
                } else {
                    type_::BODY
                })
                .color(t.ink)
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            text(format_duration(record.duration_ms, s))
                .key("meetings-row-duration")
                .font(type_::NUMERIC_SMALL)
                .color(t.ink2),
        )
        .child(ui::badge(
            t,
            "meetings-row-status",
            s.meeting_status(record.state),
            status_tone,
        ));
    if record.warnings.iter().any(|warning| {
        matches!(
            warning,
            core_meetings::Warning::SourceMissing { .. }
                | core_meetings::Warning::Gap { .. }
                | core_meetings::Warning::SourceLost { .. }
        )
    }) {
        line = line.child(ui::dot(t, crate::theme::DotTone::Warn));
    }
    let mut caption = s.meeting_turns(record.turns);
    if record.title.is_some() {
        caption = format!("{when} · {caption}");
    }
    if let Some(frame) = first {
        let clock = core_meetings::clock(core_meetings::ms_at_frame(frame));
        caption = format!("{} {clock} · {caption}", s.meetings.match_time);
    }
    col()
        .key(format!("meetings-row-{index}"))
        .w_full()
        .padding(space::S2)
        .gap(space::S1)
        .radius(radius::SM)
        .fill(if selected { t.fill_active } else { t.fill })
        .border(1.0, if selected { t.glass_edge } else { t.hairline })
        .role("button")
        .label(format!("{title} {caption}"))
        .focusable(true)
        .hover(if selected {
            t.fill_active
        } else {
            t.fill_hover
        })
        .on_press(move |main: &mut Main| {
            main.library.full = false;
            main.meetings_select(Some(id.clone()));
        })
        .child(line)
        .child(
            text(caption)
                .key("meetings-row-turns")
                .font(type_::CAPTION)
                .color(t.ink3),
        )
}

/// The selected record: its turns, then copy, retry and delete.
fn detail_pane(
    main: &Main,
    t: Tokens,
    selected: Option<&Summary>,
    view: &crate::views::MeetingView,
) -> El {
    let s = main.t();
    let empty = || {
        ui::padded_panel(t).child(
            text(s.meetings.detail_empty.to_owned())
                .key("meetings-detail-empty")
                .font(type_::SMALL)
                .color(t.ink3)
                .wrap(),
        )
    };
    let Some((summary, detail)) = selected
        .zip(view.detail.as_ref())
        .filter(|(summary, detail)| {
            summary.id == detail.summary.id
                && summary.content_revision == detail.summary.content_revision
        })
    else {
        return col()
            .key("meetings-detail")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(empty());
    };
    let snapshot = &view.snapshot;
    let id = summary.id.clone();
    let mut turns = col().key("meetings-turns").w_full().gap(space::S2);
    let matches = main.library.turn_matches(&id, summary.content_revision);
    if matches.is_some() {
        turns = turns.child(ui::button(
            t,
            "meetings-toggle-matches",
            if main.library.full {
                s.meetings.matches_only
            } else {
                s.meetings.full_text
            },
            false,
            false,
            |main: &mut Main| main.library.full = !main.library.full,
        ));
    }
    // On selection the best match is the first visible turn (not the first
    // chronological approximate hit). Full text always restores original order.
    let filtered = matches.filter(|_| !main.library.full);
    let first = filtered.and_then(|m| m.first()).map(|(id, _)| id);
    let best = first.and_then(|id| detail.turns.iter().find(|t| t.ordinal == id));
    for turn in best.into_iter().chain(
        detail
            .turns
            .iter()
            .filter(|t| Some(t.ordinal) != first && filtered.is_none_or(|m| m.includes(t.ordinal))),
    ) {
        turns = turns.child(
            col()
                .key(format!("meetings-turn-{}", turn.ordinal.0))
                .w_full()
                .gap(2.0)
                .child(
                    row()
                        .key("meetings-turn-head")
                        .gap(space::S2)
                        .items_center()
                        .child(
                            text(core_meetings::clock(core_meetings::ms_at_frame(
                                turn.start_frame,
                            )))
                            .key("meetings-turn-time")
                            .font(type_::NUMERIC_SMALL)
                            .color(t.ink3),
                        )
                        .child(
                            text(match turn.source {
                                core_meetings::Source::Microphone => s.meetings.level_mic,
                                core_meetings::Source::MacAudio => s.meetings.level_mac,
                            })
                            .key("meetings-turn-source")
                            .font(type_::CAPTION)
                            .color(t.ink2),
                        )
                        .child(removal::toggle(main, t, detail, turn)),
                )
                .child(
                    text(turn.text.clone())
                        .key("meetings-turn-text")
                        .font(type_::BODY)
                        .color(t.ink)
                        .selectable(true)
                        .wrap(),
                ),
        );
    }
    if detail.turns.is_empty() {
        turns = turns.child(
            text(if summary.state == RecordState::Interrupted {
                s.meeting_status(summary.state)
            } else if detail.summary.content_revision > 0 {
                s.meetings.no_turns_removed
            } else {
                s.meetings.no_turns
            })
            .key("meetings-detail-none")
            .font(type_::SMALL)
            .color(t.ink3)
            .wrap(),
        );
    }
    let mut turns = col()
        .gap(space::S2)
        .child(removal::toolbar(main, t, detail))
        .child(turns);
    let mut actions = row()
        .key("meetings-detail-actions")
        .w_full()
        .flex_wrap()
        .gap(space::S2)
        .items_center();
    if summary.state != RecordState::Interrupted {
        let target = id.clone();
        let revision = summary.content_revision;
        actions = actions
            .child(
                ui::button(
                    t,
                    "meetings-copy",
                    s.common.copy,
                    false,
                    summary.turns == 0,
                    move |main: &mut Main| main.meetings_copy(target.clone(), revision),
                )
                .label(s.meetings.copy),
            )
            .children(library::export_buttons(main, t, summary));
        turns = col()
            .gap(space::S2)
            .child(
                text(s.meetings.export_note)
                    .key("meetings-export-note")
                    .font(type_::CAPTION)
                    .color(t.ink2)
                    .wrap(),
            )
            .child(turns);
    }
    if summary.state == RecordState::Interrupted {
        let retryable = view.retry.as_ref().is_some_and(|check| check.retryable);
        let target = id.clone();
        actions = actions.child(ui::button(
            t,
            "meetings-retry",
            s.meetings.retry,
            true,
            !retryable || !snapshot.state.accepts_start(),
            move |main: &mut Main| main.meetings_retry(target.clone()),
        ));
        if let Some(reason) = view
            .retry
            .as_ref()
            .and_then(|check| s.meeting_retry_block(check))
        {
            actions = actions.child(
                text(reason.to_owned())
                    .key("meetings-retry-block")
                    .font(type_::SMALL)
                    .color(t.ink2)
                    .max_w(260.0)
                    .wrap(),
            );
        }
    }
    let delete_target = id.clone();
    actions = actions.child(ui::button(
        t,
        "meetings-delete",
        s.meetings.delete,
        false,
        snapshot.state == State::Processing,
        move |main: &mut Main| {
            let overlay = Confirm {
                key: "confirm-delete-meeting",
                title: main.t().meetings.delete_title.to_owned(),
                body: main.t().meetings.delete_body.to_owned(),
                confirm_label: main.t().meetings.delete_confirm.to_owned(),
                cancel_label: main.t().common.cancel.to_owned(),
                destructive: true,
            };
            main.ask(overlay, ConfirmAction::DeleteMeeting(delete_target.clone()));
        },
    ));
    let controls = col()
        .child(handoff::panel(main, t, summary, snapshot.state))
        .child(tags::editor(main, t, summary))
        .child(actions)
        .child(active::review_memo(main, t, &id))
        .child(markers::review(main, t, detail));
    let notes = notes::panel(main, t, detail, view.snapshot.state);
    let sections = if first.is_some() {
        [turns, controls, notes]
    } else if main.library.active() {
        [controls, turns, notes]
    } else {
        [controls, notes, turns]
    };
    col()
        .key(format!("meetings-detail-{id}-{:?}", first.map(|i| i.0)))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(rune::ScrollSpec::default())
        .child(
            ui::panel(t)
                .child(
                    row()
                        .key("meetings-detail-head")
                        .w_full()
                        .items_center()
                        .gap(space::S2)
                        .child(
                            text(library::local_time(summary.started_at_ms, "%Y-%m-%d %H:%M"))
                                .key("meetings-detail-when")
                                .font(type_::BODY_STRONG)
                                .color(t.ink)
                                .grow(1.0),
                        )
                        .child(
                            text(format_duration(summary.duration_ms, s))
                                .key("meetings-detail-duration")
                                .font(type_::NUMERIC_SMALL)
                                .color(t.ink2),
                        )
                        .child(ui::badge(
                            t,
                            "meetings-detail-status",
                            s.meeting_status(summary.state),
                            if summary.state == RecordState::Interrupted {
                                Tone::Warn
                            } else {
                                Tone::Ok
                            },
                        )),
                )
                .children(sections),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::ports::RawTranscript;
    use murmur_runtime::meetings::{Caption, PreviewSnapshot};
    use rune::{Env, Runtime};

    #[test]
    fn provisional_rows_show_source_and_time_but_no_copy_or_save_actions() {
        let mut rt = Runtime::new(
            Main::unstarted(),
            |main, _cx| {
                let rows = core_meetings::Source::ALL
                    .into_iter()
                    .map(|source| Caption {
                        source,
                        anchor_frame: core_meetings::frame_at(12_000),
                        updating: source == core_meetings::Source::Microphone,
                        start_frame: core_meetings::frame_at(12_000),
                        raw: RawTranscript {
                            text: "sample".into(),
                            languages: vec![],
                        }
                        .into(),
                    })
                    .collect();
                captions(
                    main,
                    main.tokens(),
                    &PreviewSnapshot {
                        rows,
                        unavailable: false,
                    },
                )
            },
            (680.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        let text = rt
            .elements()
            .into_iter()
            .filter_map(|el| el.text)
            .collect::<Vec<_>>()
            .join("\n");
        let labels = &rt.state.t().meetings;
        assert!(text.contains(labels.preview_title));
        assert!(text.contains(labels.preview_updating));
        assert!(text.contains(labels.mic_source) && text.contains(labels.mac_source));
        assert!(text.contains(&core_meetings::clock(12_000)));
        assert!(rt.find("meetings-copy").is_none());
    }
}
