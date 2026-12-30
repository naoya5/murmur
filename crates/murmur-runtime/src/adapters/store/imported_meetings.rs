//! Imported mixed audio has a separate record identity and store. Captured meetings,
//! their two audio sources, notes, markers, search and CLI/MCP remain unchanged.

use super::{Store, StoreError};
use murmur_core::Language;
use murmur_core::meetings::{MAX_CAPTURE_MS, TurnId, frame_at};
use rusqlite::{OptionalExtension, Row, params};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImportId(String);

impl ImportId {
    pub(crate) fn new() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }

    fn from_db(value: String) -> Result<Self, StoreError> {
        if uuid::Uuid::parse_str(&value)
            .ok()
            .is_some_and(|id| id.to_string() == value)
        {
            Ok(Self(value))
        } else {
            Err(StoreError::BadValue("imported_meetings.id"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ImportSummary {
    pub id: ImportId,
    pub created_at_ms: i64,
    pub duration_frames: u64,
    /// Only explicit user input. Never a source file name or embedded metadata.
    pub title: Option<String>,
    pub language: Language,
    pub turns: u32,
}

impl std::fmt::Debug for ImportSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportSummary")
            .field("id", &self.id)
            .field("created_at_ms", &self.created_at_ms)
            .field("duration_frames", &self.duration_frames)
            .field("turns", &self.turns)
            .finish()
    }
}

/// An immutable, mixed-audio utterance. No microphone/Mac/speaker assignment.
#[derive(Clone, PartialEq, Eq)]
pub struct ImportTurn {
    pub ordinal: TurnId,
    pub start_frame: u64,
    pub end_frame: u64,
    pub text: String,
}

impl std::fmt::Debug for ImportTurn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportTurn")
            .field("ordinal", &self.ordinal)
            .field("start_frame", &self.start_frame)
            .field("end_frame", &self.end_frame)
            .field("chars", &self.text.chars().count())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportDetail {
    pub summary: ImportSummary,
    pub turns: Vec<ImportTurn>,
}

pub(crate) const MAX_IMPORT_TURNS: usize =
    (MAX_CAPTURE_MS / murmur_core::meetings::SPLIT_MIN_MS + 2) as usize;

/// Reuse the captured marker's single-line, bounded user metadata rule,
/// including control and bidi-character rejection. Empty means no title.
pub(crate) fn import_title(value: &str) -> Option<Option<String>> {
    murmur_core::meetings::marker_label(value).map(|label| label.map(str::to_owned))
}

fn decode_summary(row: &Row<'_>) -> rusqlite::Result<Result<ImportSummary, StoreError>> {
    let id = row.get::<_, String>(0)?;
    let created_at_ms = row.get(1)?;
    let frames = row.get::<_, i64>(2)?;
    let title = row.get::<_, Option<String>>(3)?;
    let language = row.get::<_, String>(4)?;
    let turns = row.get::<_, i64>(5)?;
    Ok((|| {
        let id = ImportId::from_db(id)?;
        let duration_frames = u64::try_from(frames)
            .ok()
            .filter(|frames| (1..=frame_at(MAX_CAPTURE_MS)).contains(frames))
            .ok_or(StoreError::BadValue("imported_meetings.duration_frames"))?;
        if title
            .as_ref()
            .is_some_and(|v| import_title(v) != Some(Some(v.clone())))
        {
            return Err(StoreError::BadValue("imported_meetings.title"));
        }
        let language = Language::from_code(&language)
            .ok_or(StoreError::BadValue("imported_meetings.language"))?;
        let turns = u32::try_from(turns)
            .ok()
            .filter(|n| *n as usize <= MAX_IMPORT_TURNS)
            .ok_or(StoreError::BadValue("imported_turns.count"))?;
        Ok(ImportSummary {
            id,
            created_at_ms,
            duration_frames,
            title,
            language,
            turns,
        })
    })())
}

const COLUMNS: &str = "id, created_at_ms, duration_frames,
    CASE WHEN length(CAST(title AS BLOB)) > 512 THEN char(0) ELSE title END, language,
    (SELECT COUNT(*) FROM imported_turns t WHERE t.import_id=imported_meetings.id)";

/// Source is deliberately absent. Ordinals are created in clock order at commit
/// and are never reassigned; a later edit may remove a turn, never replace a record.
fn validate_turns(summary: &ImportSummary, turns: &[ImportTurn]) -> Result<(), StoreError> {
    if summary.duration_frames == 0
        || summary.duration_frames > frame_at(MAX_CAPTURE_MS)
        || summary.turns as usize != turns.len()
        || turns.is_empty()
        || turns.len() > MAX_IMPORT_TURNS
        || summary
            .title
            .as_ref()
            .is_some_and(|t| import_title(t) != Some(Some(t.clone())))
    {
        return Err(StoreError::BadValue("imported_meetings"));
    }
    let mut end = 0;
    let mut last_id = None;
    for turn in turns {
        if last_id.is_some_and(|last: TurnId| last.0 >= turn.ordinal.0)
            || turn.start_frame < end
            || turn.end_frame <= turn.start_frame
            || turn.end_frame > summary.duration_frames
            || turn.text.trim().is_empty()
            || turn.text.len() > 64 * 1024
        {
            return Err(StoreError::BadValue("imported_turns"));
        }
        end = turn.end_frame;
        last_id = Some(turn.ordinal);
    }
    Ok(())
}

impl Store {
    /// Insert only, never replace an immutable finalized import; parent and all turns
    /// commit atomically. Same UUID as a captured meeting is safe in its own namespace.
    pub(crate) fn insert_import(
        &self,
        summary: &ImportSummary,
        turns: &[ImportTurn],
    ) -> Result<(), StoreError> {
        validate_turns(summary, turns)?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO imported_meetings(id,created_at_ms,duration_frames,title,language)
             VALUES(?1,?2,?3,?4,?5)",
            params![
                summary.id.0,
                summary.created_at_ms,
                summary.duration_frames as i64,
                summary.title,
                summary.language.code()
            ],
        )?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO imported_turns(import_id,ordinal,start_frame,end_frame,text)
                VALUES(?1,?2,?3,?4,?5)",
            )?;
            for turn in turns {
                stmt.execute(params![
                    summary.id.0,
                    turn.ordinal.0,
                    turn.start_frame as i64,
                    turn.end_frame as i64,
                    turn.text
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn list_imports(
        &self,
        cutoff: i64,
        limit: u32,
    ) -> Result<Vec<ImportSummary>, StoreError> {
        self.list_import_page(cutoff, limit, 0)
    }

    pub(crate) fn list_import_page(
        &self,
        cutoff: i64,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<ImportSummary>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM imported_meetings WHERE created_at_ms>=?1
             ORDER BY created_at_ms DESC,id DESC LIMIT ?2 OFFSET ?3"
        ))?;
        let rows = stmt.query_map(params![cutoff, limit, offset], decode_summary)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// One SQLite snapshot for metadata and immutable turns.
    pub(crate) fn import_detail(
        &self,
        id: &ImportId,
        cutoff: i64,
    ) -> Result<Option<ImportDetail>, StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let Some(summary) = tx
            .query_row(
                &format!(
                    "SELECT {COLUMNS} FROM imported_meetings WHERE id=?1 AND created_at_ms>=?2"
                ),
                params![id.0, cutoff],
                decode_summary,
            )
            .optional()?
            .transpose()?
        else {
            return Ok(None);
        };
        let mut stmt = tx.prepare_cached(
            "SELECT ordinal,start_frame,end_frame,
            CASE WHEN length(CAST(text AS BLOB)) <= 65536 THEN text ELSE NULL END FROM imported_turns
            WHERE import_id=?1 ORDER BY ordinal LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![id.0, (MAX_IMPORT_TURNS + 1) as i64], |r| {
            Ok(ImportTurn {
                ordinal: TurnId(r.get(0)?),
                start_frame: u64::from(r.get::<_, u32>(1)?),
                end_frame: u64::from(r.get::<_, u32>(2)?),
                text: r.get(3)?,
            })
        })?;
        let turns = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);
        validate_turns(&summary, &turns)?;
        tx.commit()?;
        Ok(Some(ImportDetail { summary, turns }))
    }

    pub(crate) fn delete_import(&self, id: &ImportId) -> Result<bool, StoreError> {
        Ok(self
            .conn()
            .execute("DELETE FROM imported_meetings WHERE id=?1", [&id.0])?
            == 1)
    }

    pub(crate) fn purge_imports_before(&self, cutoff: i64) -> Result<bool, StoreError> {
        Ok(self.conn().execute(
            "DELETE FROM imported_meetings WHERE created_at_ms<?1",
            [cutoff],
        )? != 0)
    }
}

#[cfg(test)]
mod tests;
