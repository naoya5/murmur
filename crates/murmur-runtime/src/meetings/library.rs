//! Read-only library queries and an explicit, user-directed Markdown export.
//! No audio, remote service, transcript index or automatic export folder.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::Path;

use super::{Meetings, RecordState, StoreError, Summary, summary};

pub struct SearchHit {
    pub record: Summary,
    pub first_frame: Option<u64>,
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
        if !self.lock().enabled {
            return Ok(Vec::new());
        }
        let rows = self.store.search_meetings(query)?;
        Ok(rows
            .into_iter()
            .map(|(row, first_frame)| SearchHit {
                record: summary(&row),
                first_frame,
            })
            .collect())
    }

    /// Only called after the Save dialog returns a destination. Re-read after the dialog:
    /// a recording deleted in the meantime must not be exported from a stale UI snapshot.
    pub fn export_markdown(
        &self,
        id: &str,
        japanese: bool,
        path: &Path,
    ) -> Result<(), ExportError> {
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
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
        if row.state == RecordState::Interrupted || row.turns == 0 {
            return Err(ExportError::Unavailable);
        }
        let body = self
            .markdown(id, japanese)
            .map_err(|_| ExportError::Unavailable)?;
        if !self.lock().enabled {
            return Err(ExportError::Unavailable);
        }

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
}
