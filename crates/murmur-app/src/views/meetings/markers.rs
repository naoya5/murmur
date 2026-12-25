//! Minimal bookmarks: record a moment now, or jump to its nearest saved utterance later.

use murmur_core::meetings::{RecordState, TurnId, clock, frame_at, marker_label};
use murmur_runtime::adapters::store::{MarkerRow, TurnRow};
use murmur_runtime::meetings::{Detail, MAX_MARKERS, Snapshot};
use rune::{El, TextEdit, col, el, row, text};
use rune_kit::TextInput;

use crate::main_window::{Main, Tab};
use crate::theme::{Tokens, space, text as type_};
use crate::ui;

pub(super) fn live(main: &Main, t: Tokens, snapshot: &Snapshot) -> El {
    let Some(id) = snapshot.capture_id.clone() else {
        return el();
    };
    let count = snapshot.marker_count;
    let labels = &main.t().meetings;
    let button = ui::button(
        t,
        "meetings-mark",
        labels.marker_add,
        false,
        count >= MAX_MARKERS
            || matches!(
                snapshot.pause_mode,
                murmur_runtime::meetings::PauseMode::Pausing
                    | murmur_runtime::meetings::PauseMode::Resuming
            ),
        move |main: &mut Main| {
            if main.meetings().is_some_and(|m| m.mark_moment(&id)) {
                main.toast(main.t().meetings.marker_added);
                main.meetings_changed();
            }
        },
    );
    row()
        .key("meetings-bookmark-bar")
        .w_full()
        .gap(space::S2)
        .items_center()
        .child(button)
        .child(
            text(format!("{count}/{MAX_MARKERS}"))
                .key("meetings-bookmark-count")
                .font(type_::NUMERIC_SMALL)
                .color(t.ink2),
        )
        .child(
            text(labels.marker_help)
                .key("meetings-bookmark-help")
                .w(0.0)
                .grow(1.0)
                .font(type_::CAPTION)
                .color(t.ink2)
                .wrap(),
        )
}

#[derive(Default)]
pub(super) struct Editor {
    target: Option<(String, MarkerRow)>,
    value: TextEdit,
    revision: u64,
    pending: bool,
}

impl Editor {
    pub(super) fn clear(&mut self) {
        *self = Self {
            revision: self.revision.wrapping_add(1),
            ..Self::default()
        };
    }

    fn open(&mut self, id: String, marker: MarkerRow) {
        self.clear();
        self.value = TextEdit::new(marker.label.clone().unwrap_or_default());
        self.target = Some((id, marker));
    }
}

fn current<'a>(main: &'a Main, id: &str) -> Option<&'a Detail> {
    if main.tab() != Tab::Meetings || !main.shows_meetings_tab() || main.meeting_records_hidden {
        return None;
    }
    let view = main.snapshot()?.meetings.as_ref()?;
    let detail = view.detail.as_ref()?;
    (view.snapshot.enabled
        && view.snapshot.state.accepts_start()
        && view.snapshot.selected.as_deref() == Some(id)
        && detail.summary.id == id)
        .then_some(detail)
}

fn save(main: &mut Main) {
    let editor = &main.library.marker_editor;
    let Some((id, marker)) = editor.target.clone() else {
        return;
    };
    if editor.pending
        || marker_label(&editor.value.text).is_none()
        || current(main, &id).is_none_or(|d| {
            d.summary.state == RecordState::Interrupted || !d.markers.contains(&marker)
        })
    {
        return;
    }
    let Some(meetings) = main.meetings().cloned() else {
        return;
    };
    let revision = editor.revision;
    let value = editor.value.text.clone();
    main.library.marker_editor.pending = true;
    main.run(
        move || meetings.name_marker(&id, &marker, &value).unwrap_or(false),
        move |main, saved| {
            if main.library.marker_editor.revision == revision {
                main.library.marker_editor.clear();
                if !saved {
                    main.toast(main.t().meetings.marker_name_error);
                }
                main.meetings_changed();
            }
        },
    );
}

pub(super) fn review(main: &Main, t: Tokens, detail: &Detail) -> El {
    if detail.markers.is_empty() {
        return el();
    }
    let s = &main.t().meetings;
    let id = &detail.summary.id;
    let mut items = col().w_full().gap(space::S2);
    for marker in &detail.markers {
        let time = format!("{}.{:03}", clock(marker.at_ms), marker.at_ms % 1000);
        let key = format!("meetings-marker-{}", marker.ordinal.0);
        let mut line = row()
            .w_full()
            .gap(space::S2)
            .items_center()
            .flex_wrap()
            .child(text(time.clone()).font(type_::NUMERIC_SMALL).color(t.ink2));
        if let Some(label) = marker.label.as_ref() {
            line = line.child(
                text(label.clone())
                    .font(type_::BODY_STRONG)
                    .color(t.ink)
                    .max_w(200.0)
                    .wrap(),
            );
        }
        let target = marker.clone();
        match nearest_turn(marker.at_ms, &detail.turns) {
            Some((turn, exact)) => {
                let id = id.clone();
                let action = if exact {
                    s.marker_jump
                } else {
                    s.marker_nearby
                };
                line = line.child(
                    ui::button_tx(t, key, action, false, false, move |main: &mut Main, tx| {
                        if current(main, &id).is_some_and(|d| {
                            d.markers
                                .iter()
                                .any(|m| m.ordinal == target.ordinal && m.at_ms == target.at_ms)
                                && nearest_turn(target.at_ms, &d.turns)
                                    .is_some_and(|(found, _)| found == turn)
                        }) {
                            main.library.full = true;
                            tx.scroll_into_view_in(
                                "meetings-detail",
                                format!("meetings-turn-{}", turn.0),
                            );
                        }
                    })
                    .label(format!("{action} · {time}")),
                );
            }
            None => {
                line = line.child(
                    text(s.marker_unmatched)
                        .key(key)
                        .font(type_::SMALL)
                        .color(t.ink2)
                        .wrap(),
                )
            }
        }
        if detail.summary.state != RecordState::Interrupted {
            let target = marker.clone();
            let id = id.clone();
            let selected =
                main.library.marker_editor.target.as_ref().is_some_and(
                    |(selected_id, selected)| selected_id == &id && selected == marker,
                );
            if selected {
                let editor = &main.library.marker_editor;
                let input = TextInput::new(&editor.value)
                    .label(s.marker_name)
                    .placeholder(s.marker_placeholder)
                    .width(Some(180.0))
                    .on_edit(|main: &mut Main| &mut main.library.marker_editor.value)
                    .on_submit(|main: &mut Main, _| save(main))
                    .build(&main.kit());
                items = items.child(line).child(
                    col()
                        .gap(space::S1)
                        .w_full()
                        .child(
                            text(s.marker_local)
                                .font(type_::CAPTION)
                                .color(t.ink2)
                                .wrap(),
                        )
                        .child(
                            row()
                                .gap(space::S2)
                                .items_center()
                                .flex_wrap()
                                .child(
                                    el().key("meetings-marker-input")
                                        .w(180.0)
                                        .disabled(editor.pending)
                                        .child(input),
                                )
                                .child(ui::button(
                                    t,
                                    "meetings-marker-save",
                                    main.t().common.save,
                                    true,
                                    editor.pending || marker_label(&editor.value.text).is_none(),
                                    save,
                                ))
                                .child(ui::button(
                                    t,
                                    "meetings-marker-cancel",
                                    main.t().common.cancel,
                                    false,
                                    editor.pending,
                                    |main: &mut Main| main.library.marker_editor.clear(),
                                )),
                        ),
                );
                continue;
            }
            line = line.child(
                ui::button(
                    t,
                    format!("meetings-marker-name-{}", marker.ordinal.0),
                    s.marker_rename,
                    false,
                    main.library.marker_editor.pending,
                    move |main: &mut Main| {
                        if current(main, &id).is_some_and(|d| {
                            d.summary.state != RecordState::Interrupted
                                && d.markers.contains(&target)
                        }) {
                            main.library.marker_editor.open(id.clone(), target.clone());
                        }
                    },
                )
                .label(format!("{} · {time}", s.marker_name)),
            );
        }
        items = items.child(line);
    }
    col()
        .key("meetings-markers")
        .w_full()
        .gap(space::S2)
        .child(text(s.markers_title).font(type_::BODY_STRONG).color(t.ink))
        .child(items)
}

/// An exact containing turn wins; with two tracks choose the latest start. For silence,
/// only consider the nearest boundary within three seconds, explicitly labelled nearby.
/// Otherwise the bookmark stays a time, not a fabricated utterance.
fn nearest_turn(offset_ms: u64, turns: &[TurnRow]) -> Option<(TurnId, bool)> {
    let at = frame_at(offset_ms);
    let max_distance = frame_at(3_000);
    turns
        .iter()
        .filter(|t| t.end_frame > t.start_frame)
        .map(|t| {
            let distance = t
                .start_frame
                .saturating_sub(at)
                .max(at.saturating_sub(t.end_frame.saturating_sub(1)));
            (t.ordinal, distance, std::cmp::Reverse(t.start_frame))
        })
        .filter(|(_, distance, _)| *distance <= max_distance)
        .min_by_key(|(id, distance, start)| (*distance, *start, *id))
        .map(|(id, distance, _)| (id, distance == 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::meetings::Source;

    fn span(ordinal: u32, start_ms: u64, end_ms: u64, source: Source) -> TurnRow {
        TurnRow {
            ordinal: TurnId(ordinal),
            start_frame: frame_at(start_ms),
            end_frame: frame_at(end_ms),
            source,
            text: String::new(),
        }
    }

    #[test]
    fn finds_actual_ordinal_in_overlap_and_leaves_distant_silence_unmatched() {
        let turns = [
            span(3, 1_000, 4_000, Source::MacAudio),
            span(19, 2_000, 5_000, Source::Microphone),
        ];
        assert_eq!(nearest_turn(1_250, &turns), Some((TurnId(3), true)));
        assert_eq!(nearest_turn(2_250, &turns), Some((TurnId(19), true)));
        assert_eq!(nearest_turn(0, &turns), Some((TurnId(3), false)));
        assert_eq!(nearest_turn(7_000, &turns), Some((TurnId(19), false)));
        assert_eq!(nearest_turn(9_000, &turns), None);
        assert_eq!(nearest_turn(0, &[]), None);
    }
}
