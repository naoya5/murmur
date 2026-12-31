//! Read-only library queries and an explicit, user-directed transcript export.
//! No audio, remote service, transcript index or automatic export folder.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::Path;

use murmur_core::meetings::{MarkdownLabels, SubtitleFormat};

use super::{Meetings, RecordState, StoreError, Summary, summary, wall_now_ms};

/// The same boundary used by the startup purge, checked again on access in long-lived apps.
pub(super) fn cutoff(now: i64) -> i64 {
    now.saturating_sub(i64::try_from(murmur_core::meetings::TRANSCRIPT_RETENTION_MS).unwrap_or(0))
}

/// Repeat retention checks at draw time for long-lived private library views.
pub fn recording_retained_at(started_at_ms: i64, now_ms: i64) -> bool {
    started_at_ms >= cutoff(now_ms)
}

pub use crate::adapters::store::MatchLocation;

pub struct SearchHit {
    pub record: Summary,
    pub location: MatchLocation,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Markdown,
    Subtitles(SubtitleFormat),
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Subtitles(SubtitleFormat::Srt) => "srt",
            Self::Subtitles(SubtitleFormat::WebVtt) => "vtt",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportError {
    InvalidName,
    NameTaken,
    Unavailable,
    Write,
}

impl Meetings {
    pub fn search(&self, query: &str) -> Result<Vec<SearchHit>, StoreError> {
        self.search_in_tag(query, None)
    }

    pub fn search_in_tag(
        &self,
        query: &str,
        tag: Option<&murmur_core::meetings::MeetingTag>,
    ) -> Result<Vec<SearchHit>, StoreError> {
        if !self.lock().enabled {
            return Ok(Vec::new());
        }
        let rows = self
            .store
            .search_meetings_in_tag(query, cutoff(wall_now_ms()), tag)?;
        Ok(rows
            .into_iter()
            .map(|(row, location)| SearchHit {
                record: summary(&row),
                location,
            })
            .collect())
    }

    /// Existing Markdown-only callers use the same protected write path.
    pub fn export_markdown(
        &self,
        id: &str,
        japanese: bool,
        path: &Path,
    ) -> Result<(), ExportError> {
        self.export_transcript(id, japanese, ExportFormat::Markdown, path)
    }

    /// Only called after the Save dialog returns a destination. Re-read after the dialog:
    /// a recording deleted in the meantime must not be exported from a stale UI snapshot.
    pub fn export_transcript(
        &self,
        id: &str,
        japanese: bool,
        format: ExportFormat,
        path: &Path,
    ) -> Result<(), ExportError> {
        let revision = self
            .store
            .meeting(id)
            .map_err(|_| ExportError::Unavailable)?
            .ok_or(ExportError::Unavailable)?
            .content_revision;
        self.export_version(id, revision, false, japanese, format, path)
    }

    /// A native Save dialog is bound to the exact displayed transcript revision.
    pub fn export_selected_revision(
        &self,
        id: &str,
        revision: u32,
        japanese: bool,
        format: ExportFormat,
        path: &Path,
    ) -> Result<(), ExportError> {
        self.export_version(id, revision, true, japanese, format, path)
    }

    fn export_version(
        &self,
        id: &str,
        revision: u32,
        selected: bool,
        japanese: bool,
        format: ExportFormat,
        path: &Path,
    ) -> Result<(), ExportError> {
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(format.extension()))
        {
            return Err(ExportError::InvalidName);
        }
        if !self.lock().enabled {
            return Err(ExportError::Unavailable);
        }
        let row = self
            .store
            .meeting(id)
            .map_err(|_| ExportError::Unavailable)?
            .ok_or(ExportError::Unavailable)?;
        if row.content_revision != revision
            || row.started_at_ms < cutoff(wall_now_ms())
            || row.state == RecordState::Interrupted
            || row.turns == 0
        {
            return Err(ExportError::Unavailable);
        }
        let body = match format {
            ExportFormat::Markdown => self
                .markdown(id, japanese)
                .map_err(|_| ExportError::Unavailable)?,
            ExportFormat::Subtitles(format) => {
                let labels = if japanese {
                    MarkdownLabels::japanese()
                } else {
                    MarkdownLabels::english()
                };
                let turns = self
                    .ordered_turns(id)
                    .map_err(|_| ExportError::Unavailable)?;
                format
                    .render(labels, &turns)
                    .ok_or(ExportError::Unavailable)?
            }
        };
        self.publish(id, revision, selected, || write_export(path, &body))
            .map_err(|_| ExportError::Unavailable)?
            .ok_or(ExportError::Unavailable)?
    }
}

fn write_export(path: &Path, body: &str) -> Result<(), ExportError> {
    // Atomically create only a fresh file. Never follow a final symlink or truncate a file
    // that appeared after the chooser closed. The user may choose a synced directory.
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| match error.kind() {
        ErrorKind::AlreadyExists => ExportError::NameTaken,
        _ => ExportError::Write,
    })?;
    if file
        .write_all(body.as_bytes())
        .and_then(|()| file.sync_all())
        .is_err()
    {
        // Best effort: clear the incomplete private copy via the descriptor we own.
        // Never unlink a path that may have been replaced since the initial open.
        let _ = file.set_len(0);
        return Err(ExportError::Write);
    }
    Ok(())
}
