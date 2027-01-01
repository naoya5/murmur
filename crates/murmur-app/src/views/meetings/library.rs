//! Ephemeral search state, with no transcript cache. A submitted query runs once on the
//! blocking pool, not per IME composition or on the live meter's refresh path.

use std::path::PathBuf;

use chrono::{DateTime, Local};
use murmur_core::meetings::{CompletedRetention, SubtitleFormat, Summary};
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
    /// Present only while this exact tag query is pending or has an accepted result.
    filter: Option<(murmur_core::meetings::MeetingTag, u64)>,
    generation: u64,
    result_epoch: Option<u64>,
    jump: Option<(String, u32, murmur_core::meetings::TurnId)>,
    results: Results,
    pub full: bool,
    pub(super) show_capture_details: bool,
    pub(super) chapters: Option<super::chapters::Preview>,
    pub(super) handoff: super::handoff::Handoff,
    pub(super) marker_editor: super::markers::Editor,
    pub(super) removal: super::removal::Selection,
}

#[derive(Default)]
enum Results {
    #[default]
    Recent,
    Pending,
    Editing,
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

    pub(crate) fn clear_chapters(&mut self) {
        self.chapters = None;
    }

    pub fn clear_private_forms(&mut self) {
        self.jump = None;
        self.clear_chapters();
        self.clear_handoff();
        self.marker_editor.clear();
        self.removal = Default::default();
        self.tags.clear();
    }

    pub fn invalidate(&mut self) {
        self.clear_private_forms();
        self.generation = self.generation.wrapping_add(1);
        self.result_epoch = None;
        self.results = Results::Recent;
        self.filter = None;
        self.full = false;
    }

    fn edit(&mut self) {
        let filter = self.filter.take();
        self.invalidate();
        if let Some((tag, epoch)) = filter {
            self.filter = Some((tag, epoch));
            self.results = Results::Editing;
        }
    }

    pub fn clear(&mut self) {
        self.invalidate();
        self.query = TextEdit::default();
    }

    fn accept(&mut self, generation: u64, result: Result<Vec<SearchHit>, ()>) {
        if self.generation == generation {
            self.results = match result {
                Ok(hits)
                    if self.filter.is_some()
                        && self.query.text.trim().is_empty()
                        && hits.is_empty() =>
                {
                    self.filter = None;
                    self.result_epoch = None;
                    Results::Recent
                }
                Ok(hits) => Results::Matches(hits),
                Err(()) => Results::Failed,
            };
        }
    }

    pub(crate) fn needs_refresh(&self, epoch: Option<u64>) -> bool {
        self.result_epoch.is_some_and(|e| Some(e) != epoch)
            || self.filter.as_ref().is_some_and(|(_, e)| Some(*e) != epoch)
    }

    pub(super) fn active_tag_label(
        &self,
        epoch: Option<u64>,
        now: i64,
        period: CompletedRetention,
    ) -> Option<&str> {
        let (tag, stamped) = self.filter.as_ref()?;
        let Results::Matches(hits) = &self.results else {
            return None;
        };
        (Some(*stamped) == epoch
            && hits.iter().any(|h| {
                period.retains(
                    h.record.state,
                    h.record.started_at_ms,
                    h.record.ended_at_ms,
                    now,
                )
            }))
        .then(|| tag.as_str())
    }

    pub(super) fn has_tag_filter(&self) -> bool {
        self.filter.is_some()
    }

    pub fn rows<'a>(
        &'a self,
        snapshot: &'a Snapshot,
        epoch: Option<u64>,
        now: i64,
    ) -> Vec<(&'a Summary, Option<u64>)> {
        if self.needs_refresh(epoch) || Some(snapshot.content_epoch) != epoch {
            return vec![];
        }
        match &self.results {
            Results::Recent => snapshot
                .records
                .iter()
                .filter(|r| {
                    snapshot.completed_retention.retains(
                        r.state,
                        r.started_at_ms,
                        r.ended_at_ms,
                        now,
                    )
                })
                .map(|record| (record, None))
                .collect(),
            Results::Matches(hits) => hits
                .iter()
                .filter(|hit| {
                    snapshot.completed_retention.retains(
                        hit.record.state,
                        hit.record.started_at_ms,
                        hit.record.ended_at_ms,
                        now,
                    )
                })
                .map(|hit| (&hit.record, hit.location.first().map(|(_, frame)| frame)))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Anchors contain no words. Bind them to the exact selected detail revision.
    pub fn turn_matches(
        &self,
        id: &str,
        revision: u32,
    ) -> Option<&murmur_runtime::meetings::MatchLocation> {
        let Results::Matches(hits) = &self.results else {
            return None;
        };
        hits.iter()
            .find(|h| {
                h.record.id == id
                    && h.record.content_revision == revision
                    && h.location.first().is_some()
            })
            .map(|h| &h.location)
    }

    pub fn empty(&self, main: &Main, t: Tokens) -> El {
        let s = main.t();
        let (title, body) = match self.results {
            Results::Recent => (s.meetings.empty_title, Some(s.meetings.empty_body)),
            Results::Pending => (s.common.loading, None),
            Results::Editing => (s.meetings.search, Some(s.meetings.search_help)),
            Results::Failed => (s.meetings.search_error, None),
            Results::Matches(_) if self.filter.is_some() => (s.meetings.no_matches, None),
            Results::Matches(_) => (s.meetings.no_matches, Some(s.meetings.search_help)),
        };
        ui::padded_panel(t).child(ui::empty_state(t, title.to_owned(), body))
    }
}

impl Main {
    pub(super) fn select_result(&mut self, id: String, revision: u32, tx: &mut rune::Tx) {
        let anchor = self
            .library
            .turn_matches(&id, revision)
            .and_then(|m| m.first());
        self.library.full = false;
        self.meetings_select(Some(id.clone()));
        self.library.jump = anchor.map(|(turn, _)| (id, revision, turn));
        self.scroll_to_search_match(tx);
    }

    pub(crate) fn scroll_to_search_match(&mut self, tx: &mut rune::Tx) {
        let Some((id, revision, turn)) = self.library.jump.as_ref() else {
            return;
        };
        if self.tab() != crate::main_window::Tab::Meetings
            || self.private_editor_open()
            || self.meeting_records_hidden
            || self.imports.active
            || self.pending_meeting_removal
            || self.library.full
            || self
                .library
                .needs_refresh(self.meetings().map(|m| m.content_epoch()))
        {
            self.library.jump = None;
            return;
        }
        if self
            .snapshot()
            .and_then(|s| s.meetings.as_ref())
            .is_some_and(|v| {
                Some(v.snapshot.content_epoch) == self.meetings().map(|m| m.content_epoch())
                    && v.snapshot.selected.as_ref() == Some(id)
                    && v.detail.as_ref().is_some_and(|d| {
                        d.summary.id == *id
                            && d.summary.content_revision == *revision
                            && v.snapshot.completed_retention.retains(
                                d.summary.state,
                                d.summary.started_at_ms,
                                d.summary.ended_at_ms,
                                chrono::Utc::now().timestamp_millis(),
                            )
                            && d.turns.iter().any(|t| t.ordinal == *turn)
                    })
            })
        {
            tx.scroll_into_view_in("meetings-detail", format!("meetings-turn-{}", turn.0));
            self.library.jump = None;
        }
    }

    pub fn search_meetings(&mut self) {
        let filter = self.library.filter.as_ref().map(|(tag, _)| tag.clone());
        self.find_meetings_with_tag(filter);
    }

    pub(super) fn find_meetings_with_tag(
        &mut self,
        filter: Option<murmur_core::meetings::MeetingTag>,
    ) {
        self.library.invalidate();
        let query = self.library.query.text.trim().to_owned();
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
        self.library.result_epoch = Some(epoch);
        self.library.filter = filter.as_ref().map(|tag| (tag.clone(), epoch));
        self.run(
            move || {
                match filter {
                    Some(tag) if query.is_empty() => meetings.filter_recording_tag(&tag),
                    Some(tag) => meetings.search_in_tag(&query, Some(&tag)),
                    None => meetings.search(&query),
                }
                .map_err(|_| ())
            },
            move |main, result| {
                if !main.pending_meeting_removal
                    && !main.meeting_records_hidden
                    && main.shows_meetings_tab()
                    && !main.imports.active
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
        .on_change(|main: &mut Main, _| main.library.edit())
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
            main.library.query.text.trim().is_empty() && !main.library.has_tag_filter(),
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
    fn tag_filter_requires_live_hits_and_its_own_request_generation() {
        use murmur_core::{
            Language,
            meetings::{MeetingTag, RecordState, TRANSCRIPT_RETENTION_MS},
        };
        let mut library = Library::default();
        let tag = MeetingTag::parse("private").unwrap();
        let hit = SearchHit {
            record: Summary {
                id: "x".into(),
                started_at_ms: 20,
                ended_at_ms: 30,
                duration_ms: 10,
                title: None,
                state: RecordState::Ready,
                language: Language::Ja,
                model_id: "test".into(),
                turns: 0,
                content_revision: 0,
                warnings: vec![],
                error: None,
            },
            location: Default::default(),
        };
        let stale = library.generation;
        library.invalidate();
        library.filter = Some((tag.clone(), 3));
        library.accept(library.generation, Ok(vec![hit]));
        library.accept(stale, Ok(vec![]));
        assert_eq!(
            library.active_tag_label(Some(3), 21, Default::default()),
            Some(tag.as_str())
        );
        assert!(
            library
                .active_tag_label(Some(4), 21, Default::default())
                .is_none()
        );
        assert!(
            library
                .active_tag_label(
                    Some(3),
                    21 + TRANSCRIPT_RETENTION_MS as i64,
                    Default::default()
                )
                .is_none()
        );
        library.accept(library.generation, Ok(vec![]));
        assert!(!library.active() && !library.has_tag_filter());
        library.filter = Some((tag, 4));
        library.invalidate();
        assert!(!library.active() && !library.has_tag_filter());
    }

    #[test]
    fn active_word_search_invalidates_on_changed_content_even_without_a_tag() {
        let mut library = Library {
            result_epoch: Some(10),
            ..Library::default()
        };
        assert!(!library.needs_refresh(Some(10)));
        assert!(library.needs_refresh(Some(11)));
        assert!(library.needs_refresh(None));
        library.clear();
        assert!(!library.needs_refresh(Some(11)));
    }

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
