//! Captured-recording metadata only. No payload crosses into the transcript, notes or exports.
use super::{Connection, MeetingRow, Store, StoreError, meeting_row, params};
use murmur_core::meetings::{MAX_MEETING_TAGS, MeetingTag};
use rusqlite::Row;

fn parse(row: &Row<'_>) -> Result<Result<MeetingTag, StoreError>, rusqlite::Error> {
    let label: String = row.get(0)?;
    Ok(MeetingTag::parse(&label)
        .filter(|t| t.as_str() == label)
        .ok_or(StoreError::BadValue("meeting_tags.label")))
}

fn labels(conn: &Connection, id: &str) -> Result<Vec<MeetingTag>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT label FROM meeting_tags WHERE meeting_id=?1 ORDER BY label LIMIT ?2",
    )?;
    let mut tags = Vec::new();
    for label in stmt.query_map(params![id, (MAX_MEETING_TAGS + 1) as i64], parse)? {
        tags.push(label??);
    }
    if tags.len() > MAX_MEETING_TAGS {
        return Err(StoreError::BadValue("meeting_tags.count"));
    }
    Ok(tags)
}

impl Store {
    pub(crate) fn recording_tags(
        &self,
        id: &str,
        revision: u32,
        cutoff: i64,
    ) -> Result<Option<Vec<MeetingTag>>, StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if !taggable(&tx, id, revision, cutoff)? {
            return Ok(None);
        }
        let tags = labels(&tx, id)?;
        Ok(Some(tags))
    }

    pub(crate) fn change_recording_tag(
        &self,
        id: &str,
        revision: u32,
        expected: &[MeetingTag],
        tag: &MeetingTag,
        add: bool,
        cutoff: i64,
    ) -> Result<bool, StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if !taggable(&tx, id, revision, cutoff)? || labels(&tx, id)? != expected {
            return Ok(false);
        }
        let changed = if add {
            if expected.len() >= MAX_MEETING_TAGS {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO meeting_tags(meeting_id,label) VALUES (?1,?2)
                       ON CONFLICT(meeting_id,label) DO NOTHING",
                params![id, tag.as_str()],
            )?
        } else {
            tx.execute(
                "DELETE FROM meeting_tags WHERE meeting_id=?1 AND label=?2",
                params![id, tag.as_str()],
            )?
        };
        tx.commit()?;
        Ok(changed == 1)
    }

    /// Filter the entire retained recording library, not only the 50 recent rows.
    pub(crate) fn by_recording_tag(
        &self,
        tag: &MeetingTag,
        cutoff: i64,
    ) -> Result<Vec<MeetingRow>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(concat!(
            "SELECT ",
            meeting_select_columns!(),
            " FROM meetings WHERE state IN ('ready','partial') AND started_at_ms>=?2
              AND id IN (SELECT meeting_id FROM meeting_tags WHERE label=?1)
              ORDER BY started_at_ms DESC,id DESC"
        ))?;
        stmt.query_map(params![tag.as_str(), cutoff], meeting_row)?
            .map(|row| row?)
            .collect()
    }

    /// At most one screenful (+1 for the next-page indicator). Stable spelling for case variants.
    pub(crate) fn recording_tag_page(
        &self,
        offset: u32,
        limit: u32,
        cutoff: i64,
    ) -> Result<Vec<(MeetingTag, i64)>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT min(t.label COLLATE BINARY),max(m.started_at_ms) FROM meeting_tags t JOIN meetings m ON m.id=t.meeting_id
             WHERE m.state IN ('ready','partial') AND m.started_at_ms>=?1
             GROUP BY t.label ORDER BY t.label LIMIT ?2 OFFSET ?3")?;
        stmt.query_map(params![cutoff, limit, offset], |row| {
            let label = parse(row)?;
            let newest = row.get(1)?;
            Ok(label.map(|tag| (tag, newest)))
        })?
        .map(|row| row?)
        .collect()
    }
}

fn taggable(conn: &Connection, id: &str, revision: u32, cutoff: i64) -> Result<bool, StoreError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM meetings WHERE id=?1 AND content_revision=?2
        AND started_at_ms>=?3 AND state IN ('ready','partial'))",
        params![id, revision, cutoff],
        |r| r.get(0),
    )?)
}

#[cfg(test)]
mod tests;
