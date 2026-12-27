//! Ephemeral search state, with no transcript cache. A submitted query runs once on the
//! blocking pool, not per IME composition or on the live meter's refresh path.

use std::path::PathBuf;

use chrono::{DateTime, Local};
use murmur_core::meetings::{SubtitleFormat, Summary};
use murmur_core::settings::valid_meetings_export_folder;
use murmur_runtime::meetings::{ExportError, ExportFormat, SearchHit, Snapshot};
use rune::{El, FileDialogOptions, Key, TextEdit, el, row};
use rune_kit::TextInput;

use crate::main_window::Main;
use crate::theme::{Tokens, space};
use crate::ui;

#[derive(Default)]
pub struct Library {
    pub(super) query: TextEdit,
    pub(super) tags: super::tags::Forms,
    pub(super) filter: Option<murmur_core::meetings::MeetingTag>,
    generation: u64,
    results: Results,
    pub full: bool,
    pub(super) show_capture_details: bool,
    pub(super) handoff: super::handoff::Handoff,
    pub(super) marker_editor: super::markers::Editor,
    pub(super) removal: super::removal::Selection,
}

#[derive(Default)]
enum Results {
    #[default]
    Recent,
    Pending,
    Failed,
    Matches(Vec<SearchHit>),
}

impl Library {
    pub fn active(&self) -> bool {
        !matches!(self.results, Results::Recent)
    }

    pub fn clear_handoff(&mut self) {
        self.handoff.clear();
    }

    pub fn clear_private_forms(&mut self) {
        self.clear_handoff();
        self.marker_editor.clear();
        self.removal = Default::default();
        self.tags.clear();
    }

    pub fn invalidate(&mut self) {
        self.clear_private_forms();
        self.generation = self.generation.wrapping_add(1);
        self.results = Results::Recent;
        self.full = false;
    }

    pub fn clear(&mut self) {
        self.invalidate();
        self.query = TextEdit::default();
        self.filter = None;
    }

    fn accept(&mut self, generation: u64, result: Result<Vec<SearchHit>, ()>) {
        if self.generation == generation {
            self.results = match result {
                Ok(hits) => Results::Matches(hits),
                Err(()) => Results::Failed,
            };
        }
    }

    pub fn rows<'a>(&'a self, snapshot: &'a Snapshot) -> Vec<(&'a Summary, Option<u64>)> {
        match &self.results {
            Results::Recent => snapshot
                .records
                .iter()
                .map(|record| (record, None))
                .collect(),
            Results::Matches(hits) => hits
                .iter()
                .map(|hit| (&hit.record, hit.first_frame))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Metadata-only matches show the whole transcript.
    pub fn turn_query(&self, id: &str) -> Option<String> {
        if let Results::Matches(hits) = &self.results
            && hits
                .iter()
                .any(|hit| hit.record.id == id && hit.first_frame.is_some())
        {
            return Some(self.query.text.trim().to_ascii_lowercase());
        }
        None
    }

    pub fn empty(&self, main: &Main, t: Tokens) -> El {
        let s = main.t();
        let (title, body) = match self.results {
            Results::Recent => (s.meetings.empty_title, Some(s.meetings.empty_body)),
            Results::Pending => (s.common.loading, None),
            Results::Failed => (s.meetings.search_error, None),
            Results::Matches(_) => (s.meetings.no_matches, Some(s.meetings.search_help)),
        };
        ui::padded_panel(t).child(ui::empty_state(t, title.to_owned(), body))
    }
}

impl Main {
    pub fn search_meetings(&mut self) {
        self.library.invalidate();
        let query = self.library.query.text.trim().to_owned();
        let filter = self.library.filter.clone();
        if (query.is_empty() && filter.is_none())
            || !self.shows_meetings_tab()
            || self.meeting_records_hidden
            || self.pending_meeting_removal
        {
            return;
        }
        let Some(meetings) = self.meetings().cloned() else {
            return;
        };
        let generation = self.library.generation;
        self.library.results = Results::Pending;
        let epoch = meetings.content_epoch();
        self.run(
            move || {
                match filter {
                    Some(tag) => meetings.filter_recording_tag(&tag),
                    None => meetings.search(&query),
                }
                .map_err(|_| ())
            },
            move |main, result| {
                if !main.pending_meeting_removal
                    && main.meetings().is_some_and(|m| m.content_epoch() == epoch)
                {
                    main.library.accept(generation, result);
                }
            },
        );
    }
}

pub fn search_bar(main: &Main, t: Tokens) -> El {
    let s = main.t().meetings;
    let input = TextInput::new(&main.library.query)
        .label(s.search_hint)
        .placeholder(s.search_hint)
        .width(Some(220.0))
        .clear_button()
        .on_edit(|main: &mut Main| &mut main.library.query)
        .on_change(|main: &mut Main, _| {
            main.library.filter = None;
            main.library.invalidate();
        })
        .on_key(|main: &mut Main, event, _| {
            if event.key == Key::Escape && main.library.active() {
                main.library.clear();
                return true;
            }
            false
        })
        .on_submit(|main: &mut Main, _| main.search_meetings())
        .build(&main.kit());
    row()
        .gap(space::S2)
        .items_center()
        .child(el().key("meetings-search").w(220.0).child(input))
        .child(ui::button(
            t,
            "meetings-find",
            s.search,
            false,
            main.library.query.text.trim().is_empty(),
            Main::search_meetings,
        ))
}

pub fn local_time(ms: i64, format: &str) -> String {
    DateTime::from_timestamp_millis(ms)
        .map(|date| date.with_timezone(&Local).format(format).to_string())
        .unwrap_or_default()
}

pub fn export_buttons(main: &Main, t: Tokens, summary: &Summary) -> [El; 3] {
    [
        ExportFormat::Markdown,
        ExportFormat::Subtitles(SubtitleFormat::Srt),
        ExportFormat::Subtitles(SubtitleFormat::WebVtt),
    ]
    .map(|format| export_button(main, t, summary, format))
}

fn export_button(main: &Main, t: Tokens, summary: &Summary, format: ExportFormat) -> El {
    let s = main.t();
    let (key, label, name) = match format {
        ExportFormat::Markdown => ("meetings-export", s.meetings.export, "Markdown"),
        ExportFormat::Subtitles(SubtitleFormat::Srt) => {
            ("meetings-export-srt", s.meetings.export_srt, "SRT")
        }
        ExportFormat::Subtitles(SubtitleFormat::WebVtt) => {
            ("meetings-export-vtt", s.meetings.export_vtt, "WebVTT")
        }
    };
    let title = s.meetings.export_title.replace("{format}", name);
    let accessible_label = title.clone();
    let extension = format.extension();
    let id = summary.id.clone();
    let revision = summary.content_revision;
    let stamp = local_time(summary.started_at_ms, "%Y-%m-%d-%H%M%S");
    ui::button_tx(
        t,
        key,
        label,
        false,
        summary.turns == 0,
        move |main: &mut Main, tx| {
            let options = FileDialogOptions {
                title: title.clone(),
                file_name: Some(format!("Murmur-{stamp}.{extension}")),
                directory: match format {
                    ExportFormat::Markdown => main
                        .settings()
                        .meetings_export_folder
                        .as_deref()
                        .filter(|folder| valid_meetings_export_folder(folder))
                        .map(PathBuf::from),
                    ExportFormat::Subtitles(_) => None,
                },
                ..Default::default()
            }
            .filter(name, &[extension]);
            let id = id.clone();
            tx.save_file(options, move |main: &mut Main, answer, _| {
                let path = match answer {
                    Ok(Some(path)) => path,
                    Ok(None) => return,
                    Err(_) => return main.toast(s.meetings.export_error),
                };
                let Some(meetings) = main.meetings().cloned() else {
                    return;
                };
                main.run(
                    move || {
                        meetings.export_selected_revision(
                            &id,
                            revision,
                            s.locale.tight(),
                            format,
                            &path,
                        )
                    },
                    move |main, result| {
                        main.toast(match result {
                            Ok(()) => s.common.saved,
                            Err(ExportError::InvalidName | ExportError::NameTaken) => {
                                s.meetings.export_name
                            }
                            Err(ExportError::Unavailable) => s.meetings.export_missing,
                            Err(ExportError::Write) => s.meetings.export_error,
                        })
                    },
                );
            });
        },
    )
    .label(accessible_label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_search_response_cannot_replace_the_next_result_or_revive_a_cleared_search() {
        let mut library = Library::default();
        let old = library.generation;
        library.invalidate();
        library.accept(library.generation, Ok(Vec::new()));
        library.accept(old, Err(()));
        assert!(matches!(library.results, Results::Matches(_)));
        let active = library.generation;
        library.clear();
        library.accept(active, Ok(Vec::new()));
        assert!(!library.active());
    }
}
