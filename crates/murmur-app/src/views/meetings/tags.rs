//! A tag picker and a small inline editor, loaded only after an explicit click.
//! A shield, a new selection, an edited transcript or a newer request invalidates old responses.
use crate::main_window::{Main, Tab};
use crate::theme::{Tokens, space, text as type_};
use crate::ui;
use murmur_core::meetings::{MAX_MEETING_TAGS, MeetingTag, RecordState, Summary};
use murmur_runtime::meetings::{TAG_PAGE_SIZE, TagAction};
use rune::{El, TextEdit, col, el, row, text};
use rune_kit::TextInput;

#[derive(Default)]
pub(super) struct Forms {
    generation: u64,
    page: Option<TagPage>,
    editor: Option<Editor>,
    input: TextEdit,
}
struct TagPage {
    epoch: u64,
    offset: u32,
    tags: Vec<(MeetingTag, i64)>,
}

struct Editor {
    id: String,
    revision: u32,
    epoch: u64,
    tags: Vec<MeetingTag>,
    busy: bool,
}
impl Forms {
    pub(super) fn clear(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Default::default()
        };
    }
}

fn available(main: &Main) -> bool {
    main.tab() == Tab::Meetings
        && main.shows_meetings_tab()
        && !main.meeting_records_hidden
        && !main.imports.active
        && !main.quick_history.open
        && !main.pending_meeting_removal
        && main
            .snapshot()
            .and_then(|s| s.meetings.as_ref())
            .is_some_and(|v| {
                v.snapshot.enabled && v.snapshot.supported && v.snapshot.state.accepts_start()
            })
}

fn recording_retained_at(main: &Main, started: i64, now: i64) -> bool {
    main.meetings()
        .is_some_and(|m| started >= m.completed_retention().cutoff(now))
}

fn selected(main: &Main, id: &str, revision: u32) -> bool {
    available(main)
        && main
            .snapshot()
            .and_then(|s| s.meetings.as_ref())
            .is_some_and(|v| {
                v.snapshot.selected.as_deref() == Some(id)
                    && v.detail.as_ref().is_some_and(|d| {
                        d.summary.id == id
                            && d.summary.state != RecordState::Interrupted
                            && d.summary.content_revision == revision
                            && recording_retained_at(
                                main,
                                d.summary.started_at_ms,
                                chrono::Utc::now().timestamp_millis(),
                            )
                    })
            })
}

fn load_page(main: &mut Main, offset: u32) {
    if !available(main) {
        return;
    }
    let Some(meetings) = main.meetings().cloned() else {
        return;
    };
    main.library.tags.clear();
    let generation = main.library.tags.generation;
    let epoch = meetings.content_epoch();
    main.run(
        move || meetings.recording_tag_page(offset),
        move |main, result| {
            if available(main)
                && generation == main.library.tags.generation
                && main.meetings().is_some_and(|m| m.content_epoch() == epoch)
            {
                match result {
                    Ok(tags) => {
                        main.library.tags.page = Some(TagPage {
                            epoch,
                            offset,
                            tags,
                        })
                    }
                    Err(_) => main.toast(main.t().meetings.search_error),
                }
            }
        },
    );
}

pub(super) fn filter(main: &Main, t: Tokens) -> El {
    if !available(main) {
        return el();
    }
    let s = main.t();
    let page = main.library.tags.page.as_ref().filter(|page| {
        main.meetings()
            .is_some_and(|m| m.content_epoch() == page.epoch)
    });
    let mut panel = col().gap(space::S1).w_full().child(ui::button(
        t,
        "meetings-tag-filter",
        s.meetings.filter_tags,
        false,
        false,
        |main: &mut Main| {
            if main.library.tags.page.take().is_some() {
                main.library.tags.clear();
            } else {
                load_page(main, 0);
            }
        },
    ));
    let epoch = main.meetings().map(|m| m.content_epoch());
    let now = chrono::Utc::now().timestamp_millis();
    if main.library.has_tag_filter() {
        let label = main
            .meetings()
            .and_then(|m| {
                main.library
                    .active_tag_label(epoch, now, m.completed_retention())
            })
            .map_or_else(
                || s.meetings.clear_tag.to_owned(),
                |name| format!("{}: {name}", s.meetings.clear_tag),
            );
        panel = panel.child(ui::button(
            t,
            "meetings-clear-tag",
            label,
            false,
            false,
            |main: &mut Main| main.library.clear(),
        ));
    }
    if let Some(TagPage {
        epoch,
        offset,
        tags,
    }) = page
    {
        if !tags
            .iter()
            .any(|(_, last)| recording_retained_at(main, *last, now))
        {
            panel = panel.child(
                text(s.meetings.no_tags)
                    .font(type_::SMALL)
                    .color(t.ink2)
                    .wrap(),
            );
        }
        let mut choices = row().flex_wrap().gap(space::S1);
        for (i, (tag, last)) in tags.iter().take(TAG_PAGE_SIZE as usize).enumerate() {
            if !recording_retained_at(main, *last, now) {
                continue;
            }
            let value = tag.clone();
            let epoch = *epoch;
            choices = choices.child(ui::button(
                t,
                format!("meetings-filter-tag-{i}"),
                tag.as_str(),
                false,
                false,
                move |main: &mut Main| {
                    if available(main)
                        && main.meetings().is_some_and(|m| m.content_epoch() == epoch)
                        && main.library.tags.page.as_ref().is_some_and(|page| {
                            page.epoch == epoch
                                && page.tags.get(i).is_some_and(|(name, last)| {
                                    name == &value
                                        && recording_retained_at(
                                            main,
                                            *last,
                                            chrono::Utc::now().timestamp_millis(),
                                        )
                                })
                        })
                    {
                        main.library.query = TextEdit::default();
                        main.find_meetings_with_tag(Some(value.clone()));
                    }
                },
            ));
        }
        let previous = offset.saturating_sub(TAG_PAGE_SIZE);
        let next = offset.saturating_add(TAG_PAGE_SIZE);
        if *offset > 0 {
            choices = choices.child(ui::button(
                t,
                "meetings-tags-prev",
                s.common.back,
                false,
                false,
                move |main: &mut Main| load_page(main, previous),
            ));
        }
        if tags.len() > TAG_PAGE_SIZE as usize {
            choices = choices.child(ui::button(
                t,
                "meetings-tags-next",
                s.common.next,
                false,
                false,
                move |main: &mut Main| load_page(main, next),
            ));
        }
        panel = panel.child(choices);
    }
    panel
}

fn open_editor(main: &mut Main, id: String, revision: u32) {
    if !selected(main, &id, revision) {
        return;
    }
    let Some(meetings) = main.meetings().cloned() else {
        return;
    };
    main.library.tags.clear();
    let epoch = meetings.content_epoch();
    let generation = main.library.tags.generation;
    let target = id.clone();
    main.run(
        move || meetings.selected_recording_tags(&target, revision),
        move |main, result| {
            if generation != main.library.tags.generation
                || !selected(main, &id, revision)
                || main.meetings().is_none_or(|m| m.content_epoch() != epoch)
            {
                return;
            }
            if let Ok(Some(tags)) = result {
                main.library.tags.editor = Some(Editor {
                    id,
                    revision,
                    epoch,
                    tags,
                    busy: false,
                });
            } else {
                main.toast(main.t().meetings.tag_error);
            }
        },
    );
}

fn change(main: &mut Main, tag: MeetingTag, action: TagAction) {
    let Some(editor) = main.library.tags.editor.as_ref() else {
        return;
    };
    if editor.busy || !selected(main, &editor.id, editor.revision) {
        return;
    }
    let Some(meetings) = main.meetings().cloned() else {
        return;
    };
    let (id, revision, epoch, expected) = (
        editor.id.clone(),
        editor.revision,
        editor.epoch,
        editor.tags.clone(),
    );
    let generation = main.library.tags.generation;
    if let Some(editor) = &mut main.library.tags.editor {
        editor.busy = true;
    }
    let target = id.clone();
    main.run(
        move || {
            meetings
                .change_recording_tag(&target, revision, epoch, &expected, &tag, action)
                .unwrap_or(false)
        },
        move |main, success| {
            if main.library.tags.generation != generation || !selected(main, &id, revision) {
                return;
            }
            main.library.tags.clear();
            if !success {
                main.toast(main.t().meetings.tag_error);
            }
            main.meetings_changed();
            if main.library.has_tag_filter() {
                main.search_meetings();
            }
            open_editor(main, id, revision);
        },
    );
}

fn add(main: &mut Main) {
    if let Some(tag) = MeetingTag::parse(&main.library.tags.input.text) {
        change(main, tag, TagAction::Add);
    }
}

pub(super) fn editor(main: &Main, t: Tokens, record: &Summary) -> El {
    if !selected(main, &record.id, record.content_revision) {
        return el();
    }
    let s = main.t();
    let revision = record.content_revision;
    let id = record.id.clone();
    let editor = main.library.tags.editor.as_ref().filter(|e| {
        e.id == id
            && e.revision == revision
            && main
                .meetings()
                .is_some_and(|m| m.content_epoch() == e.epoch)
    });
    let opened = editor.is_some();
    let mut panel = col().gap(space::S1).w_full().child(ui::button(
        t,
        "meetings-edit-tags",
        s.meetings.tags,
        false,
        false,
        move |main: &mut Main| {
            if opened {
                main.library.tags.clear();
            } else {
                open_editor(main, id.clone(), revision);
            }
        },
    ));
    if let Some(ed) = editor {
        panel = panel.child(
            text(s.meetings.tag_help)
                .font(type_::CAPTION)
                .color(t.ink2)
                .wrap(),
        );
        let mut labels = row().gap(space::S1).flex_wrap();
        for (i, tag) in ed.tags.iter().enumerate() {
            let remove = tag.clone();
            let target = ed.id.clone();
            let epoch = ed.epoch;
            labels = labels.child(
                ui::button(
                    t,
                    format!("meetings-remove-tag-{i}"),
                    format!("{} ×", tag.as_str()),
                    false,
                    ed.busy,
                    move |main: &mut Main| {
                        if main.library.tags.editor.as_ref().is_some_and(|e| {
                            e.id == target && e.epoch == epoch && e.tags.get(i) == Some(&remove)
                        }) {
                            change(main, remove.clone(), TagAction::Remove);
                        }
                    },
                )
                .label(format!("{}: {}", s.common.delete, tag.as_str())),
            );
        }
        let input = TextInput::new(&main.library.tags.input)
            .label(s.meetings.tag_name)
            .placeholder(s.meetings.tag_name)
            .width(Some(150.0))
            .on_edit(|main: &mut Main| &mut main.library.tags.input)
            .on_submit(|main: &mut Main, _| add(main))
            .build(&main.kit());
        let disabled = ed.busy || ed.tags.len() >= MAX_MEETING_TAGS;
        let duplicate_or_invalid = MeetingTag::parse(&main.library.tags.input.text)
            .is_none_or(|tag| ed.tags.iter().any(|t| t.matches(&tag)));
        panel = panel.child(labels).child(
            row()
                .gap(space::S2)
                .items_center()
                .flex_wrap()
                .child(
                    el().key("meetings-tag-input")
                        .w(150.0)
                        .disabled(disabled)
                        .child(input),
                )
                .child(ui::button(
                    t,
                    "meetings-add-tag",
                    s.common.add,
                    false,
                    disabled || duplicate_or_invalid,
                    add,
                )),
        );
    }
    panel
}
