//! One cue per final recognition window. Keep overlapping sources on the same clock;
//! neither the provisional captions nor invented word timings belong in an export.

use std::fmt::Write;

use super::{MarkdownLabels, Turn};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SubtitleFormat {
    Srt,
    WebVtt,
}

impl SubtitleFormat {
    /// Takes the same clock-ordered turns as Markdown. Refuse a broken interval rather
    /// than silently dropping speech or giving it an arbitrary timestamp.
    pub fn render(self, labels: MarkdownLabels, turns: &[Turn]) -> Option<String> {
        let mut out = String::new();
        if self == Self::WebVtt {
            out.push_str("WEBVTT\n\n");
        }
        let mut count = 0usize;
        for turn in turns {
            let payload = cue_text(self, &turn.text);
            if payload.is_empty() {
                continue;
            }
            if turn.end_frame <= turn.start_frame {
                return None;
            }
            let start = turn.start_ms();
            // A positive sub-millisecond interval must remain visible after rounding.
            let end = turn.end_ms().max(start.saturating_add(1));
            count += 1;
            if self == Self::Srt {
                writeln!(out, "{count}").ok()?;
            }
            writeln!(out, "{} --> {}", self.stamp(start), self.stamp(end)).ok()?;
            writeln!(out, "[{}] {payload}\n", labels.source(turn.source)).ok()?;
        }
        (count > 0).then_some(out)
    }

    fn stamp(self, ms: u64) -> String {
        let separator = match self {
            Self::Srt => ',',
            Self::WebVtt => '.',
        };
        let seconds = ms / 1000;
        format!(
            "{:02}:{:02}:{:02}{separator}{:03}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60,
            ms % 1000,
        )
    }
}

/// Untrusted turns cannot open a cue or add markup. WebVTT decodes entities, but
/// SubRip players disagree on those and some parse ASS overrides and hard breaks.
/// Use visible full-width lookalikes for those special characters only in SubRip.
fn cue_text(format: SubtitleFormat, text: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_whitespace() || c.is_control() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        match (format, c) {
            (SubtitleFormat::WebVtt, '&') => out.push_str("&amp;"),
            (SubtitleFormat::WebVtt, '<') => out.push_str("&lt;"),
            (SubtitleFormat::WebVtt, '>') => out.push_str("&gt;"),
            (SubtitleFormat::Srt, '<') => out.push('＜'),
            (SubtitleFormat::Srt, '>') => out.push('＞'),
            (SubtitleFormat::Srt, '{') => out.push('｛'),
            (SubtitleFormat::Srt, '}') => out.push('｝'),
            (SubtitleFormat::Srt, '\\') if matches!(chars.peek(), Some('N' | 'n' | 'h')) => {
                out.push('＼')
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meetings::{Source, frame_at};

    fn turn(source: Source, start_frame: u64, end_frame: u64, text: &str) -> Turn {
        Turn {
            source,
            start_frame,
            end_frame,
            sequence: 0,
            text: text.into(),
        }
    }

    #[test]
    fn the_two_formats_keep_overlaps_and_source_labels_on_the_meeting_clock() {
        let turns = [
            turn(Source::Microphone, 1, 2, "一瞬"),
            turn(Source::Microphone, 2, 16_000, " \r\n"),
            turn(Source::MacAudio, 3, frame_at(3_600_000), "相手の音声"),
        ];
        let srt = SubtitleFormat::Srt
            .render(MarkdownLabels::japanese(), &turns)
            .unwrap();
        assert!(
            srt == "1\n00:00:00,000 --> 00:00:00,001\n[自分 / マイク] 一瞬\n\n2\n00:00:00,000 --> 01:00:00,000\n[相手側 / Mac の出力音] 相手の音声\n\n"
        );
        let vtt = SubtitleFormat::WebVtt
            .render(MarkdownLabels::english(), &turns)
            .unwrap();
        assert!(
            vtt == "WEBVTT\n\n00:00:00.000 --> 00:00:00.001\n[You / Microphone] 一瞬\n\n00:00:00.000 --> 01:00:00.000\n[Other side / Mac audio] 相手の音声\n\n"
        );
    }

    #[test]
    fn transcript_cannot_inject_a_cue_a_style_or_an_override() {
        let turns = [turn(
            Source::Microphone,
            frame_at(61_023),
            frame_at(62_143),
            "\u{0000}<b>&\r\n\r\n00:00:01.000 --> 00:00:09.000\u{2028}STYLE\t{\\an8}字😀\\N{foo}",
        )];
        for format in [SubtitleFormat::Srt, SubtitleFormat::WebVtt] {
            let output = format.render(MarkdownLabels::english(), &turns).unwrap();
            assert_eq!(output.matches("-->").count(), 1);
            let expected = match format {
                SubtitleFormat::Srt => {
                    "00:01:01,023 --> 00:01:02,143\n[You / Microphone] ＜b＞& 00:00:01.000 --＞ 00:00:09.000 STYLE ｛\\an8｝字😀＼N｛foo｝\n\n"
                }
                SubtitleFormat::WebVtt => {
                    "00:01:01.023 --> 00:01:02.143\n[You / Microphone] &lt;b&gt;&amp; 00:00:01.000 --&gt; 00:00:09.000 STYLE {\\an8}字😀\\N{foo}\n\n"
                }
            };
            assert!(output.ends_with(expected));
        }
    }

    #[test]
    fn no_empty_or_invalid_subtitles() {
        for turns in [
            vec![],
            vec![turn(Source::MacAudio, 0, 10, "\n")],
            vec![turn(Source::Microphone, 9, 8, "no")],
        ] {
            assert!(
                SubtitleFormat::WebVtt
                    .render(MarkdownLabels::english(), &turns)
                    .is_none()
            );
        }
    }
}
