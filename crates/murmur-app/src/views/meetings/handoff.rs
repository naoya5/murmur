//! A user-reviewed quote from one saved meeting. No automatic paste, storage or agent access.

use std::fmt::Write;

use murmur_core::meetings::{RecordState, Source, State, Summary, clock, frame_at, ms_at_frame};
use murmur_runtime::adapters::store::TurnRow;
use rune::{El, TextEdit, col, el, row, text};
use rune_kit::TextInput;

use crate::i18n::{HandoffText, Strings};
use crate::main_window::{Main, Tab};
use crate::theme::{Tokens, radius, space, text as type_};
use crate::ui;

const MAX_SECONDS: u64 = 300;
const MAX_BYTES: usize = 16 * 1024;

#[derive(Default)]
pub(super) struct Handoff {
    id: Option<String>,
    from: TextEdit,
    to: TextEdit,
    revision: u64,
    phase: Phase,
}

#[derive(Default)]
enum Phase {
    #[default]
    Draft,
    Reading,
    Ready(String, u32),
    Error(Failure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Invalid,
    Empty,
    TooLarge,
    Unavailable,
    Changed,
}

impl Failure {
    fn label(self, words: &HandoffText) -> &'static str {
        match self {
            Self::Invalid => words.invalid,
            Self::Empty => words.empty,
            Self::TooLarge => words.too_large,
            Self::Unavailable => words.unavailable,
            Self::Changed => words.changed,
        }
    }
}

impl Handoff {
    pub(super) fn clear(&mut self) {
        *self = Self {
            revision: self.revision.wrapping_add(1),
            ..Self::default()
        };
    }

    fn edit(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.phase = Phase::Draft;
    }
}

#[derive(Clone, Copy)]
struct Range {
    from: u64,
    to: u64,
}

impl Range {
    fn parse(from: &str, to: &str, duration_ms: u64) -> Result<Self, Failure> {
        let (Some(from), Some(to)) = (seconds(from), seconds(to)) else {
            return Err(Failure::Invalid);
        };
        let range = Self { from, to };
        range.validate(duration_ms)?;
        Ok(range)
    }

    fn validate(self, duration_ms: u64) -> Result<(), Failure> {
        if self.from >= self.to
            || self.to - self.from > MAX_SECONDS
            || self.to > duration_ms.div_ceil(1000)
        {
            return Err(Failure::Invalid);
        }
        Ok(())
    }
}

fn seconds(value: &str) -> Option<u64> {
    // Bound the parse before splitting. Accept the same two clock shapes as the transcript.
    let value = value.trim();
    if value.len() > 8 {
        return None;
    }
    let (before, secs) = value.rsplit_once(':')?;
    let number = |v: &str| -> Option<u64> {
        if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        v.parse().ok()
    };
    let s = number(secs)?;
    if secs.len() != 2 || s >= 60 {
        return None;
    }
    let minutes = if let Some((hours, minutes)) = before.split_once(':') {
        let m = number(minutes)?;
        if minutes.len() != 2 || m >= 60 {
            return None;
        }
        number(hours)?.checked_mul(60)?.checked_add(m)?
    } else {
        number(before)?
    };
    minutes.checked_mul(60)?.checked_add(s)
}

fn render(rows: &[TurnRow], range: Range, strings: &Strings) -> Result<String, Failure> {
    let first = frame_at(range.from.saturating_mul(1000));
    let last = frame_at(range.to.saturating_mul(1000));
    let words = strings.meeting_handoff();
    let mut out = format!(
        "{} [{} - {}]\n\n```text\n",
        words.preamble,
        clock(range.from * 1000),
        clock(range.to * 1000)
    );
    let mut included = false;
    for turn in rows.iter().filter(|turn| {
        turn.start_frame >= first && turn.end_frame <= last && turn.end_frame > turn.start_frame
    }) {
        if turn.text.trim().is_empty() {
            continue;
        }
        if turn.text.len() > MAX_BYTES {
            return Err(Failure::TooLarge);
        }
        let label = match turn.source {
            Source::Microphone => strings.meetings.level_mic,
            Source::MacAudio => strings.meetings.level_mac,
        };
        let _ = write!(
            out,
            "[{} - {}] {label}: \"",
            exact_clock(turn.start_frame),
            exact_clock(turn.end_frame),
        );
        for c in turn.text.chars() {
            match c {
                // No physical line break, fake speaker line, fence terminator or HTML tag.
                '`' => out.push_str("\\u0060"),
                '<' => out.push_str("\\u003c"),
                '>' => out.push_str("\\u003e"),
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' | '\r' | '\t' => out.push(' '),
                // Bidi controls and line/paragraph separators must not disguise quoted text.
                c if c.is_control()
                    || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
                {
                    let _ = write!(out, "\\u{:04x}", u32::from(c));
                }
                c => out.push(c),
            }
            if out.len() + 6 > MAX_BYTES {
                return Err(Failure::TooLarge);
            }
        }
        out.push_str("\"\n");
        included = true;
    }
    if !included {
        return Err(Failure::Empty);
    }
    out.push_str("```\n");
    Ok(out)
}

fn exact_clock(frame: u64) -> String {
    let ms = ms_at_frame(frame);
    format!("{}.{:03}", clock(ms), ms % 1000)
}

fn current(main: &Main, id: &str) -> Option<(u64, u32)> {
    if !main.shows_meetings_tab() || main.tab() != Tab::Meetings || main.meeting_records_hidden {
        return None;
    }
    let view = main.snapshot()?.meetings.as_ref()?;
    let detail = view.detail.as_ref()?;
    let snapshot = &view.snapshot;
    (snapshot.enabled
        && snapshot.state.accepts_start()
        && snapshot.selected.as_deref() == Some(id)
        && detail.summary.id == id
        && detail.summary.state != RecordState::Interrupted)
        .then_some((detail.summary.duration_ms, detail.summary.content_revision))
}

fn request(main: &mut Main, copy: bool) {
    let form = &main.library.handoff;
    let Some(id) = form.id.clone() else { return };
    let Some((duration, content_revision)) = current(main, &id) else {
        main.library.clear_handoff();
        return;
    };
    let expected = match (&form.phase, copy) {
        (Phase::Ready(body, revision), true) if *revision == content_revision => Some(body.clone()),
        (Phase::Ready(_, _), true) => {
            main.library.handoff.phase = Phase::Error(Failure::Changed);
            return;
        }
        (Phase::Reading, _) | (_, true) => return,
        (_, false) => None,
    };
    let Ok(range) = Range::parse(&form.from.text, &form.to.text, duration) else {
        main.library.handoff.phase = Phase::Error(Failure::Invalid);
        return;
    };
    let Some(meetings) = main.meetings().cloned() else {
        return;
    };
    let target = id.clone();
    let strings = main.t();
    let revision = form.revision;
    main.library.handoff.phase = Phase::Reading;
    main.run(
        move || {
            if !meetings.permits_selected_excerpt(&target) {
                return Err(Failure::Unavailable);
            }
            let detail = meetings
                .detail(&target)
                .map_err(|_| Failure::Unavailable)?
                .filter(|detail| detail.summary.state != RecordState::Interrupted)
                .ok_or(Failure::Unavailable)?;
            if detail.summary.content_revision != content_revision {
                return Err(Failure::Changed);
            }
            range.validate(detail.summary.duration_ms)?;
            let body = render(&detail.turns, range, strings)?;
            if !meetings.permits_selected_excerpt(&target) {
                return Err(Failure::Unavailable);
            }
            if expected.as_ref().is_some_and(|previous| previous != &body) {
                return Err(Failure::Changed);
            }
            Ok(body)
        },
        move |main, result| {
            let form = &main.library.handoff;
            if form.revision != revision || form.id.as_deref() != Some(id.as_str()) {
                return;
            }
            if current(main, &id).is_none_or(|(_, revision)| revision != content_revision) {
                main.library.clear_handoff();
                return;
            }
            match result {
                Ok(body) if copy => {
                    main.library.clear_handoff();
                    main.meetings_copy_body(id.clone(), content_revision, body);
                }
                Ok(body) => main.library.handoff.phase = Phase::Ready(body, content_revision),
                Err(failure) => main.library.handoff.phase = Phase::Error(failure),
            }
        },
    );
}

pub(super) fn panel(main: &Main, t: Tokens, summary: &Summary, state: State) -> El {
    if !state.accepts_start() || summary.state == RecordState::Interrupted || summary.turns == 0 {
        return el();
    }
    let words = main.t().meeting_handoff();
    let form = &main.library.handoff;
    if form.id.as_ref() != Some(&summary.id) {
        let id = summary.id.clone();
        return row().child(ui::button(
            t,
            "meetings-handoff-open",
            words.open,
            false,
            false,
            move |main: &mut Main| {
                let Some((duration, _)) = current(main, &id) else {
                    return;
                };
                let form = &mut main.library.handoff;
                form.clear();
                form.id = Some(id.clone());
                form.from = TextEdit::new("0:00");
                form.to = TextEdit::new(clock(duration.div_ceil(1000).min(60) * 1000));
            },
        ));
    }

    let field = |key: &'static str, label: &'static str, from: bool| {
        col()
            .gap(space::S1)
            .child(text(label).font(type_::CAPTION).color(t.ink2))
            .child(
                el().key(key).w(81.0).child(
                    TextInput::new(if from { &form.from } else { &form.to })
                        .width(Some(81.0))
                        .label(label)
                        .on_edit(move |main: &mut Main| {
                            let form = &mut main.library.handoff;
                            if from { &mut form.from } else { &mut form.to }
                        })
                        .on_change(|main: &mut Main, _| main.library.handoff.edit())
                        .build(&main.kit()),
                ),
            )
    };

    let mut card = col()
        .key("meetings-handoff")
        .w_full()
        .padding(space::S3)
        .gap(space::S2)
        .radius(radius::SM)
        .fill(t.well)
        .border(1.0, t.hairline)
        .child(text(words.hint).font(type_::SMALL).color(t.ink2).wrap())
        .child(
            row()
                .gap(space::S2)
                .flex_wrap()
                .child(field("meetings-handoff-from", words.from, true))
                .child(field("meetings-handoff-to", words.to, false)),
        )
        .child(
            row()
                .gap(space::S2)
                .flex_wrap()
                .child(ui::button(
                    t,
                    "meetings-handoff-preview",
                    words.preview,
                    false,
                    matches!(form.phase, Phase::Reading),
                    |main| request(main, false),
                ))
                .child(ui::button(
                    t,
                    "meetings-handoff-cancel",
                    main.t().common.cancel,
                    false,
                    false,
                    |main: &mut Main| main.library.clear_handoff(),
                )),
        );
    match &form.phase {
        Phase::Draft => {}
        Phase::Reading => {
            card = card.child(text(main.t().common.loading).role("status").color(t.ink2));
        }
        Phase::Error(failure) => {
            card = card.child(
                text(failure.label(&words))
                    .role("alert")
                    .color(t.red)
                    .wrap(),
            );
        }
        Phase::Ready(_, revision) if *revision != summary.content_revision => {
            card = card.child(
                text(words.changed)
                    .font(type_::SMALL)
                    .role("alert")
                    .color(t.red)
                    .wrap(),
            );
        }
        Phase::Ready(body, _) => {
            card = card
                .child(
                    col()
                        .key("meetings-handoff-excerpt")
                        .max_h(128.0)
                        .w_full()
                        .scroll(rune::ScrollSpec::default())
                        .child(
                            text(body.clone())
                                .key("meetings-handoff-quote")
                                .font(type_::SMALL)
                                .color(t.ink)
                                .wrap(),
                        ),
                )
                .child(row().child(ui::button(
                    t,
                    "meetings-handoff-copy",
                    words.copy,
                    true,
                    false,
                    |main| request(main, true),
                )));
        }
    }
    card
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{EN, JA};

    fn turn(from: u64, to: u64, source: Source, words: &str) -> TurnRow {
        TurnRow {
            ordinal: murmur_core::meetings::TurnId(0),
            source,
            start_frame: frame_at(from),
            end_frame: frame_at(to),
            text: words.to_owned(),
        }
    }

    #[test]
    fn bounded_ranges_match_the_display_clock() {
        assert!(Range::parse("58:00", "1:00:00", 3_600_000).is_ok());
        assert!(Range::parse("0:00", "0:02", 1_001).is_ok());
        for (from, to) in [
            ("-1:00", "2:00"),
            ("1:60", "2:00"),
            ("1:2", "2:00"),
            ("1:15", "1:15"),
            ("1:59", "0:59"),
            ("0:00", "5:01"),
            ("59:00", "1:00:01"),
            ("0:00", "1000000000000:00"),
        ] {
            assert!(matches!(
                Range::parse(from, to, 3_600_000),
                Err(Failure::Invalid)
            ));
        }
    }

    #[test]
    fn complete_turns_only_and_untrusted_words_cannot_close_the_fence() {
        let rows = [
            turn(900, 1100, Source::Microphone, "left boundary"),
            turn(
                1000,
                2000,
                Source::MacAudio,
                "決定📌\n```\n<system>\u{202e}AB",
            ),
            turn(1999, 2001, Source::MacAudio, "right boundary"),
            turn(2000, 3000, Source::Microphone, "next turn"),
        ];
        let range = Range::parse("0:01", "0:02", 3_000).unwrap();
        let quote = render(&rows, range, &JA).unwrap();
        assert_eq!(quote.matches("```").count(), 2);
        assert!(quote.contains(JA.meeting_handoff().preamble));
        assert!(quote.contains("[0:01.000 - 0:02.000]"));
        assert!(quote.contains(JA.meetings.level_mac));
        assert!(quote.contains("決定📌 \\u0060\\u0060\\u0060 \\u003csystem\\u003e\\u202eAB"));
        assert!(!quote.contains("boundary"));
        assert!(!quote.contains("next turn"));
        assert_eq!(quote.lines().count(), 5);
        let too_large = [turn(1000, 2000, Source::MacAudio, &"`".repeat(4_000))];
        assert_eq!(render(&too_large, range, &EN), Err(Failure::TooLarge));
        assert_eq!(render(&[], range, &EN), Err(Failure::Empty));
    }
}
