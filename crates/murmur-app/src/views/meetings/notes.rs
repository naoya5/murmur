//! Read-only excerpts. The only side effects are a user-requested classification and an
//! explicit copy. Neither model output nor the speakers can provide commands or links.

use murmur_core::catalog;
use murmur_core::meeting_notes::{Citation, Kind};
use murmur_core::meetings::{RecordState, Source, State, clock, ms_at_frame};
use murmur_runtime::adapters::store::TurnRow;
use murmur_runtime::meetings::{
    Detail,
    notes::{Failure, Status},
};
use rune::{El, col, el, row, text};

use crate::i18n::Strings;
use crate::main_window::{Main, Tab};
use crate::theme::{Tokens, radius, space, text as type_};
use crate::ui;

fn excerpt<'a>(detail: &'a Detail, cite: &Citation, s: &Strings) -> Option<(String, &'a str)> {
    let turn = TurnRow::by_id(&detail.turns, cite.turn)?;
    let quote = cite.quote(&turn.text)?;
    let label = match turn.source {
        Source::Microphone => s.meetings.level_mic,
        Source::MacAudio => s.meetings.level_mac,
    };
    Some((
        format!(
            "{} · {} · #{}",
            clock(ms_at_frame(turn.start_frame)),
            label,
            u64::from(cite.turn.0) + 1
        ),
        quote,
    ))
}

/// Indented quotes are literal even when the destination renders Markdown.
fn copy_text(detail: &Detail, s: &Strings) -> Option<String> {
    let Status::Ready(citations) = &detail.notes else {
        return None;
    };
    let words = s.notes();
    let mut output = format!("## {}\n\n{}\n", words.title, words.review);
    for (kind, label) in Kind::ALL.into_iter().zip(words.sections) {
        output.push_str(&format!("\n### {label}\n\n"));
        let mut empty = true;
        for cite in citations.iter().filter(|item| item.kind == kind) {
            let (at, quote) = excerpt(detail, cite, s)?;
            output.push_str(&format!("    [{at}] {quote}\n"));
            empty = false;
        }
        if empty {
            output.push_str(words.none);
            output.push('\n');
        }
    }
    Some(output)
}

fn copy(main: &mut Main, id: &str, revision: u32) {
    let Some(meetings) = main.meetings().cloned() else {
        return;
    };
    let id = id.to_owned();
    let target = id.clone();
    let s = main.t();
    main.run(
        move || {
            let detail = meetings.detail(&id).ok().flatten()?;
            if detail.summary.content_revision != revision {
                return None;
            }
            copy_text(&detail, s)
        },
        move |main, value| match value {
            Some(body) if main.tab() == Tab::Meetings && !main.meeting_records_hidden => {
                main.meetings_copy_body(target.clone(), revision, body)
            }
            Some(_) => {}
            None => main.toast(s.notes().storage),
        },
    );
}

fn generate(main: &mut Main, id: &str) {
    if let Some(job) = main.meetings().and_then(|m| m.begin_notes(id)) {
        main.meetings_changed();
        main.run(move || job.run(), |main, ()| main.meetings_changed());
    }
}

pub(super) fn panel(main: &Main, t: Tokens, detail: &Detail, state: State) -> El {
    if detail.summary.state == RecordState::Interrupted || detail.turns.is_empty() {
        return el();
    }
    let s = main.t();
    let words = s.notes();
    let id = detail.summary.id.clone();
    let revision = detail.summary.content_revision;
    let mut card = col()
        .key("meeting-notes")
        .w_full()
        .gap(space::S2)
        .padding(space::S3)
        .radius(radius::SM)
        .fill(t.well)
        .border(1.0, t.hairline);
    let mut head = row().w_full().gap(space::S2).items_center().child(
        text(words.title)
            .font(type_::BODY_STRONG)
            .color(t.ink)
            .grow(1.0),
    );
    let hint = |body: &'static str| {
        text(body)
            .key("notes-hint")
            .font(type_::SMALL)
            .color(t.ink2)
            .wrap()
    };
    let installed = main.snapshot().is_some_and(|data| {
        data.models
            .iter()
            .any(|info| info.entry.id == catalog::DEFAULT_CLEAN_MODEL && info.status.installed)
    });
    match &detail.notes {
        Status::Running => {
            head = head.child(ui::button(
                t,
                "notes-cancel",
                s.common.cancel,
                false,
                false,
                |main: &mut Main| {
                    if let Some(meetings) = main.meetings() {
                        meetings.cancel_notes();
                    }
                    main.meetings_changed();
                },
            ));
            card = card.child(head).child(hint(words.reading));
        }
        Status::Ready(citations) => {
            head = head.child(ui::button(
                t,
                "notes-copy",
                words.copy,
                false,
                false,
                move |main| copy(main, &id, revision),
            ));
            card = card.child(head).child(hint(words.review));
            for (kind, label) in Kind::ALL.into_iter().zip(words.sections) {
                card = card.child(text(label).font(type_::BODY_STRONG).color(t.ink));
                let mut empty = true;
                for cite in citations.iter().filter(|item| item.kind == kind) {
                    if let Some((at, quote)) = excerpt(detail, cite, s) {
                        card = card.child(
                            col()
                                .w_full()
                                .gap(space::S1)
                                .child({
                                    let target = detail.summary.id.clone();
                                    let citation = cite.clone();
                                    let jump_key = format!("meetings-turn-{}", cite.turn.0);
                                    ui::button_tx(
                                        t,
                                        format!("notes-at-{}-{}", cite.turn.0, cite.bytes.start),
                                        at,
                                        false,
                                        false,
                                        move |main: &mut Main, tx| {
                                            if main.tab() == Tab::Meetings
                                                && !main.meeting_records_hidden
                                                && main
                                                    .snapshot()
                                                    .and_then(|s| s.meetings.as_ref())
                                                    .and_then(|v| v.detail.as_ref())
                                                    .is_some_and(|detail| {
                                                        detail.summary.id == target
                                                            && excerpt(detail, &citation, main.t())
                                                                .is_some()
                                                    })
                                            {
                                                main.library.full = true;
                                                tx.scroll_into_view_in(
                                                    "meetings-detail",
                                                    jump_key.clone(),
                                                );
                                            }
                                        },
                                    )
                                })
                                .child(
                                    text(quote.to_owned())
                                        .key("notes-quote")
                                        .font(type_::BODY)
                                        .color(t.ink)
                                        .selectable(true)
                                        .wrap(),
                                ),
                        );
                        empty = false;
                    }
                }
                if empty {
                    card = card.child(text(words.none).font(type_::SMALL).color(t.ink3).wrap());
                }
            }
        }
        _ if !installed => {
            head = head.child(ui::button(
                t,
                "notes-models",
                s.nav.models,
                false,
                false,
                |main: &mut Main| main.set_tab(Tab::Models),
            ));
            card = card.child(head).child(hint(words.missing));
        }
        _ if !matches!(state, State::Idle | State::Interrupted) => {
            card = card.child(head).child(hint(words.pause));
        }
        status => {
            let (button, message) = match status {
                Status::Failed(error) => (
                    s.common.retry,
                    match error {
                        Failure::Busy => words.pause,
                        Failure::MissingModel => words.missing,
                        Failure::Unavailable => words.unavailable,
                        Failure::Unverified => words.unverified,
                        Failure::TimedOut => words.timeout,
                        Failure::Storage => words.storage,
                    },
                ),
                _ => (words.create, words.about),
            };
            head = head.child(ui::button(
                t,
                "notes-create",
                button,
                false,
                false,
                move |main| generate(main, &id),
            ));
            card = card.child(head).child(hint(message));
        }
    }
    col()
        .w_full()
        .gap(space::S3)
        .child(card)
        .child(text(words.transcript).font(type_::BODY_STRONG).color(t.ink))
}
