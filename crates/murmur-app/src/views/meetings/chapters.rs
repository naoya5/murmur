//! Per-selection outline. Keep only references, never persist, copy or export headings.

use murmur_core::catalog;
use murmur_core::meeting_chapters::{Chapter, MAX_TURNS};
use murmur_core::meetings::{RecordState, clock, ms_at_frame};
use murmur_core::ports::CancelToken;
use murmur_runtime::adapters::store::TurnRow;
use murmur_runtime::meetings::{Detail, chapters::Error};
use rune::{El, col, el, row, text};

use crate::main_window::{Main, Tab};
use crate::theme::{Tokens, radius, space, text as type_};
use crate::ui;

#[derive(Clone, PartialEq, Eq)]
struct Target {
    id: String,
    revision: u32,
    epoch: u64,
}

pub(super) struct Preview {
    target: Target,
    cancel: CancelToken,
    result: Option<Result<Vec<Chapter>, Error>>,
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn current<'a>(main: &'a Main, target: &Target) -> Option<&'a Detail> {
    if main.tab() != Tab::Meetings
        || !main.shows_meetings_tab()
        || main.meeting_records_hidden
        || main.pending_meeting_removal
        || main.imports.active
        || main.private_editor_open()
    {
        return None;
    }
    let view = main.snapshot()?.meetings.as_ref()?;
    let detail = view.detail.as_ref()?;
    let runtime = main.meetings()?;
    let now = chrono::Utc::now().timestamp_millis();
    (view.snapshot.content_epoch == target.epoch
        && runtime.content_epoch() == target.epoch
        && view.snapshot.selected.as_ref() == Some(&target.id)
        && runtime.permits_selected_excerpt(&target.id)
        && detail.summary.state != RecordState::Interrupted
        && !detail.turns.is_empty()
        && detail.summary.id == target.id
        && detail.summary.content_revision == target.revision
        && runtime.completed_retention().retains(
            detail.summary.state,
            detail.summary.started_at_ms,
            detail.summary.ended_at_ms,
            now,
        )
        && main
            .library
            .rows(&view.snapshot, Some(target.epoch), now)
            .iter()
            .any(|(row, _)| row.id == target.id && row.content_revision == target.revision))
    .then_some(detail)
}

fn create(main: &mut Main, target: &Target) {
    if current(main, target).is_none() {
        return;
    }
    let Some(job) = main
        .meetings()
        .and_then(|m| m.begin_chapters(&target.id, target.revision, target.epoch))
    else {
        main.toast(main.t().chapters().failed);
        return;
    };
    let cancel = job.cancel_token();
    main.library.chapters = Some(Preview {
        target: target.clone(),
        cancel: cancel.clone(),
        result: None,
    });
    let target = target.clone();
    main.run(
        move || job.run(),
        move |main, result| deliver(main, &target, &cancel, result),
    );
}

fn deliver(
    main: &mut Main,
    target: &Target,
    cancel: &CancelToken,
    result: Result<Vec<Chapter>, Error>,
) {
    if cancel.is_cancelled() {
        return;
    }
    if current(main, target).is_none() {
        if main
            .library
            .chapters
            .as_ref()
            .is_some_and(|p| &p.target == target)
        {
            main.library.clear_chapters();
        }
        return;
    }
    if let Some(preview) = &mut main.library.chapters
        && &preview.target == target
    {
        preview.result = Some(result);
    }
}

fn title<'a>(detail: &'a Detail, chapter: &Chapter) -> Option<&'a str> {
    let row = TurnRow::by_id(&detail.turns, chapter.turn)?;
    (ms_at_frame(row.start_frame) == chapter.start_ms
        && chapter.start_ms < chapter.end_ms
        && chapter.end_ms <= detail.summary.duration_ms)
        .then(|| row.text.get(chapter.title.clone()))
        .flatten()
}

pub(super) fn panel(main: &Main, t: Tokens, detail: &Detail) -> El {
    let target = Target {
        id: detail.summary.id.clone(),
        revision: detail.summary.content_revision,
        epoch: main
            .snapshot()
            .and_then(|s| s.meetings.as_ref())
            .map_or(0, |v| v.snapshot.content_epoch),
    };
    if current(main, &target).is_none() {
        return el();
    }
    let s = main.t();
    let words = s.chapters();
    let mut card = col()
        .key("meeting-chapters")
        .instant_changes()
        .transition(rune::Transition::none())
        .w_full()
        .padding(space::S3)
        .gap(space::S2)
        .radius(radius::SM)
        .fill(t.well)
        .border(1.0, t.hairline);
    let head = row().w_full().gap(space::S2).items_center().child(
        text(words.title)
            .font(type_::BODY_STRONG)
            .color(t.ink)
            .grow(1.),
    );
    let hint = |message| text(message).font(type_::SMALL).color(t.ink2).wrap();
    if detail.turns.len() > MAX_TURNS {
        return card.child(head).child(hint(words.too_long));
    }
    let preview = main
        .library
        .chapters
        .as_ref()
        .filter(|p| p.target == target && !p.cancel.is_cancelled());
    match preview.map(|p| &p.result) {
        Some(None) => card
            .child(head.child(ui::button(
                t,
                "chapters-cancel",
                s.common.cancel,
                false,
                false,
                |m: &mut Main| m.library.chapters = None,
            )))
            .child(hint(words.working)),
        Some(Some(Ok(chapters))) => {
            card = card
                .child(head.child(ui::button(
                    t,
                    "chapters-close",
                    words.close,
                    false,
                    false,
                    |m: &mut Main| m.library.chapters = None,
                )))
                .child(hint(words.review));
            for chapter in chapters {
                let Some(heading) = title(detail, chapter) else {
                    return el();
                };
                let target = target.clone();
                let chapter = chapter.clone();
                let time = format!("{} – {}", clock(chapter.start_ms), clock(chapter.end_ms));
                let label = format!("{time}  {heading}");
                let link = ui::button_tx(
                    t,
                    format!("chapters-at-{}", chapter.turn.0),
                    time,
                    false,
                    false,
                    move |m: &mut Main, tx| {
                        if current(m, &target).is_some_and(|d| title(d, &chapter).is_some())
                            && m.library.chapters.as_ref().is_some_and(|p| {
                                p.target == target
                                    && !p.cancel.is_cancelled()
                                    && matches!(&p.result,Some(Ok(rows)) if rows.contains(&chapter))
                            })
                        {
                            m.library.full = true;
                            tx.scroll_into_view_in(
                                "meetings-detail",
                                format!("meetings-turn-{}", chapter.turn.0),
                            );
                        }
                    },
                )
                .label(label);
                card = card.child(
                    row()
                        .w_full()
                        .gap(space::S2)
                        .items_center()
                        .child(link)
                        .child(
                            text(heading.to_owned())
                                .font(type_::BODY)
                                .color(t.ink)
                                .min_w(0.)
                                .grow(1.)
                                .wrap(),
                        ),
                );
            }
            card
        }
        other => {
            let installed = main.snapshot().is_some_and(|d| {
                d.models
                    .iter()
                    .any(|m| m.entry.id == catalog::DEFAULT_CLEAN_MODEL && m.status.installed)
            });
            if !installed {
                return card
                    .child(head.child(ui::button(
                        t,
                        "chapters-models",
                        s.nav.models,
                        false,
                        false,
                        |m: &mut Main| m.set_tab(Tab::Models),
                    )))
                    .child(hint(s.notes().missing));
            }
            let message = match other {
                Some(Some(Err(Error::TooLong))) => words.too_long,
                Some(Some(Err(_))) => words.failed,
                _ => words.about,
            };
            card.child(head.child(ui::button(
                t,
                "chapters-create",
                if other.is_some() {
                    s.common.retry
                } else {
                    words.create
                },
                false,
                false,
                move |m| create(m, &target),
            )))
            .child(hint(message))
        }
    }
}

#[cfg(test)]
impl super::Library {
    pub(crate) fn fixture_pending_outline(
        &mut self,
        id: String,
        revision: u32,
        epoch: u64,
    ) -> impl FnOnce(&mut Main, Vec<Chapter>) + use<> {
        let cancel = CancelToken::new();
        let target = Target {
            id,
            revision,
            epoch,
        };
        self.chapters = Some(Preview {
            target: target.clone(),
            cancel: cancel.clone(),
            result: None,
        });
        move |main, chapters| deliver(main, &target, &cancel, Ok(chapters))
    }

    pub(crate) fn fixture_outline(
        &mut self,
        id: String,
        revision: u32,
        epoch: u64,
        chapters: Vec<Chapter>,
    ) {
        self.chapters = Some(Preview {
            target: Target {
                id,
                revision,
                epoch,
            },
            cancel: CancelToken::new(),
            result: Some(Ok(chapters)),
        });
    }
}
