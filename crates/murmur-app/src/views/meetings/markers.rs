//! Minimal bookmarks: record a moment now, or jump to its nearest saved utterance later.

use murmur_core::meetings::{clock, frame_at};
use murmur_runtime::adapters::store::TurnRow;
use murmur_runtime::meetings::{Detail, MAX_MARKERS, Snapshot};
use rune::{El, col, el, row, text};

use crate::main_window::{Main, Tab};
use crate::theme::{Tokens, space, text as type_};
use crate::ui;

pub(super) fn live(main: &Main, t: Tokens, snapshot: &Snapshot) -> El {
    let Some(id) = snapshot.capture_id.clone() else {
        return el();
    };
    let count = snapshot.marker_count;
    ui::button(
        t,
        "meetings-mark",
        format!("{} {count}/{MAX_MARKERS}", main.t().meetings.marker_add),
        false,
        count >= MAX_MARKERS
            || matches!(
                snapshot.pause_mode,
                murmur_runtime::meetings::PauseMode::Pausing
                    | murmur_runtime::meetings::PauseMode::Resuming
            ),
        move |main: &mut Main| {
            if main.meetings().is_some_and(|m| m.mark_moment(&id)) {
                main.meetings_changed();
            }
        },
    )
}

pub(super) fn review(main: &Main, t: Tokens, detail: &Detail) -> El {
    if detail.markers.is_empty() {
        return el();
    }
    let s = &main.t().meetings;
    let mut items = row().w_full().gap(space::S2).items_center().flex_wrap();
    for (ordinal, &offset_ms) in detail.markers.iter().enumerate() {
        let time = clock(offset_ms);
        let key = format!("meetings-marker-{ordinal}");
        let item = match nearest_turn(offset_ms, &detail.turns) {
            Some(index) => {
                let id = detail.summary.id.clone();
                ui::button_tx(
                    t,
                    key,
                    format!("{time} · {}", s.marker_jump),
                    false,
                    false,
                    move |main: &mut Main, tx| {
                        let current = main.snapshot().and_then(|data| data.meetings.as_ref());
                        if main.tab() == Tab::Meetings
                            && current
                                .and_then(|view| view.detail.as_ref())
                                .is_some_and(|detail| detail.summary.id == id)
                            && !main.meeting_records_hidden
                        {
                            // Search may have filtered this turn out. Mount the full transcript
                            // within the same commit before Rune resolves the reveal request.
                            main.library.full = true;
                            tx.scroll_into_view_in(
                                "meetings-detail",
                                format!("meetings-turn-{index}"),
                            );
                        }
                    },
                )
            }
            None => row()
                .key(key)
                .gap(space::S2)
                .child(text(time).font(type_::NUMERIC_SMALL).color(t.ink2))
                .child(
                    text(s.marker_unmatched)
                        .font(type_::SMALL)
                        .color(t.ink2)
                        .wrap(),
                ),
        };
        items = items.child(item);
    }
    col()
        .key("meetings-markers")
        .w_full()
        .gap(space::S2)
        .child(text(s.markers_title).font(type_::BODY_STRONG).color(t.ink))
        .child(items)
}

/// An exact containing turn wins; when two tracks overlap choose the latest start. For
/// silence, consider the nearest boundary only within three seconds. Never imply a
/// transcript exists at a distant bookmark. Return the final transcript's original ordinal.
fn nearest_turn(offset_ms: u64, turns: &[TurnRow]) -> Option<usize> {
    let at = frame_at(offset_ms);
    let max_distance = frame_at(3_000);
    turns
        .iter()
        .enumerate()
        .filter(|(_, t)| t.end_frame > t.start_frame)
        .map(|(i, t)| {
            let distance = t
                .start_frame
                .saturating_sub(at)
                .max(at.saturating_sub(t.end_frame.saturating_sub(1)));
            (i, distance, std::cmp::Reverse(t.start_frame))
        })
        .filter(|(_, distance, _)| *distance <= max_distance)
        .min_by_key(|(i, distance, start)| (*distance, *start, *i))
        .map(|(i, _, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::meetings::Source;

    fn span(start_ms: u64, end_ms: u64, source: Source) -> TurnRow {
        TurnRow {
            start_frame: frame_at(start_ms),
            end_frame: frame_at(end_ms),
            source,
            text: String::new(),
        }
    }

    #[test]
    fn finds_actual_ordinal_in_overlap_and_leaves_distant_silence_unmatched() {
        let turns = [
            span(1_000, 4_000, Source::MacAudio),
            span(2_000, 5_000, Source::Microphone),
        ];
        assert_eq!(nearest_turn(1_250, &turns), Some(0));
        assert_eq!(nearest_turn(2_250, &turns), Some(1));
        assert_eq!(nearest_turn(0, &turns), Some(0));
        assert_eq!(nearest_turn(7_000, &turns), Some(1));
        assert_eq!(nearest_turn(9_000, &turns), None);
        assert_eq!(nearest_turn(0, &[]), None);
    }
}
