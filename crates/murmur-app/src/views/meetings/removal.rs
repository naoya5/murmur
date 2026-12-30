//! Select whole final utterances by their stored IDs. Deletion is always a separate
//! confirmed action; the selection itself never changes the transcript or the exports.

use std::collections::BTreeSet;

use murmur_core::meetings::{RecordState, Source, TurnId, clock, ms_at_frame};
use murmur_runtime::{adapters::store::TurnRow, meetings::Detail};
use rune::{El, el, row, text};

use crate::{
    main_window::{ConfirmAction, Main, Tab},
    theme::{Tokens, space, text as type_},
    ui::{self, Confirm},
};

#[derive(Default)]
pub(super) struct Selection {
    target: Option<(String, u32)>,
    ids: BTreeSet<TurnId>,
}

impl Selection {
    fn matches(&self, detail: &Detail) -> bool {
        self.target.as_ref().is_some_and(|(id, rev)| {
            id == &detail.summary.id && *rev == detail.summary.content_revision
        })
    }
}

fn current<'a>(main: &'a Main, id: &str, rev: u32) -> Option<&'a Detail> {
    if main.pending_meeting_removal
        || main.tab() != Tab::Meetings
        || main.meeting_records_hidden
        || !main.shows_meetings_tab()
    {
        return None;
    }
    let view = main.snapshot()?.meetings.as_ref()?;
    let detail = view.detail.as_ref()?;
    (view.snapshot.enabled
        && view.snapshot.state.accepts_start()
        && view.snapshot.selected.as_deref() == Some(id)
        && detail.summary.id == id
        && detail.summary.content_revision == rev
        && detail.summary.state != RecordState::Interrupted)
        .then_some(detail)
}

pub(super) fn toolbar(main: &Main, t: Tokens, detail: &Detail) -> El {
    let summary = &detail.summary;
    if detail.turns.is_empty() || current(main, &summary.id, summary.content_revision).is_none() {
        return el();
    }
    let s = main.t();
    let id = summary.id.clone();
    let rev = summary.content_revision;
    let selection = &main.library.removal;
    if !selection.matches(detail) {
        return row().child(ui::button(
            t,
            "meetings-select-turns",
            s.meetings.select_turns,
            false,
            false,
            move |main: &mut Main| {
                if current(main, &id, rev).is_some() {
                    main.library.clear_private_forms();
                    main.library.removal.target = Some((id.clone(), rev));
                }
            },
        ));
    }
    let count = selection.ids.len();
    row()
        .gap(space::S2)
        .items_center()
        .flex_wrap()
        .child(
            text(if s.locale.tight() {
                format!("{count}件を選択中")
            } else {
                format!("{count} selected")
            })
            .font(type_::SMALL)
            .color(t.ink2),
        )
        .child(ui::button(
            t,
            "meetings-remove-turns",
            s.meetings.remove_turns,
            false,
            count == 0,
            move |main: &mut Main| {
                let Some(detail) = current(main, &id, rev) else {
                    return;
                };
                let selection = &main.library.removal;
                if !selection.matches(detail) || selection.ids.is_empty() {
                    return;
                }
                let ids: Vec<_> = selection.ids.iter().copied().collect();
                let Some(selected) = ids
                    .iter()
                    .map(|id| TurnRow::by_id(&detail.turns, *id))
                    .collect::<Option<Vec<_>>>()
                else {
                    return;
                };
                let s = main.t();
                let times = selected
                    .iter()
                    .take(4)
                    .map(|turn| {
                        format!(
                            "{} {}",
                            clock(ms_at_frame(turn.start_frame)),
                            match turn.source {
                                Source::Microphone => s.meetings.level_mic,
                                Source::MacAudio => s.meetings.level_mac,
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" / ");
                let count = ids.len();
                let count_label = if s.locale.tight() {
                    format!("{count}件")
                } else {
                    format!("{count} utterances")
                };
                let overlay = Confirm {
                    key: "confirm-remove-meeting-turns",
                    title: s.meetings.remove_turns_title.to_owned(),
                    body: format!(
                        "{count_label} · {times}{}\n\n{}",
                        if count > 4 { " …" } else { "" },
                        s.meetings.remove_turns_body
                    ),
                    confirm_label: s.meetings.remove_turns.to_owned(),
                    cancel_label: s.common.cancel.to_owned(),
                    destructive: true,
                };
                main.ask(
                    overlay,
                    ConfirmAction::RemoveMeetingTurns(id.clone(), rev, ids),
                );
            },
        ))
        .child(ui::button(
            t,
            "meetings-cancel-turn-selection",
            s.common.cancel,
            false,
            false,
            |main: &mut Main| main.library.removal = Selection::default(),
        ))
}

pub(super) fn toggle(main: &Main, t: Tokens, detail: &Detail, turn: &TurnRow) -> El {
    let summary = &detail.summary;
    let selection = &main.library.removal;
    if !selection.matches(detail) || current(main, &summary.id, summary.content_revision).is_none()
    {
        return el();
    }
    let id = summary.id.clone();
    let rev = summary.content_revision;
    let ordinal = turn.ordinal;
    let selected = selection.ids.contains(&ordinal);
    let s = main.t().meetings;
    let label = if selected {
        s.turn_selected
    } else {
        s.turn_unselected
    };
    ui::button(
        t,
        format!("meetings-select-turn-{}", ordinal.0),
        label,
        selected,
        false,
        move |main: &mut Main| {
            let Some(detail) = current(main, &id, rev) else {
                return;
            };
            if !main.library.removal.matches(detail)
                || TurnRow::by_id(&detail.turns, ordinal).is_none()
            {
                return;
            }
            if !main.library.removal.ids.remove(&ordinal) {
                main.library.removal.ids.insert(ordinal);
            }
        },
    )
    .label(format!(
        "{label} · {} · #{}",
        clock(ms_at_frame(turn.start_frame)),
        u64::from(ordinal.0) + 1
    ))
}
