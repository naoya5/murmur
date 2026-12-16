//! Notes belong to a single immutable transcript. Deleting or retrying a meeting cascades
//! to the notes. A delayed result can neither recreate that meeting nor overwrite old notes.

use murmur_core::meeting_notes::Citation;
use murmur_core::ports::CancelToken;
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

use super::{Store, StoreError, TurnRow};

fn fingerprint(turns: &[TurnRow]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for turn in turns {
        hash.update(turn.source.code());
        hash.update(turn.start_frame.to_le_bytes());
        hash.update(turn.end_frame.to_le_bytes());
        hash.update(turn.text.len().to_le_bytes());
        hash.update(turn.text.as_bytes());
    }
    hash.finalize().into()
}

fn valid(turns: &[TurnRow], citations: &[Citation]) -> bool {
    citations.iter().all(|cite| {
        turns.get(cite.turn).is_some_and(|turn| {
            turn.end_frame > turn.start_frame && cite.quote(&turn.text).is_some()
        })
    })
}

impl Store {
    pub(crate) fn save_notes(
        &self,
        id: &str,
        turns: &[TurnRow],
        citations: &[Citation],
        cancel: &CancelToken,
    ) -> Result<(), StoreError> {
        if turns.is_empty() || !valid(turns, citations) {
            return Err(StoreError::BadValue("meeting_notes.references"));
        }
        let encoded = serde_json::to_string(citations)
            .map_err(|_| StoreError::BadValue("meeting_notes.citations"))?;
        let hash = fingerprint(turns);
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if Self::meeting_turns_on(&tx, id)? != turns || cancel.is_cancelled() {
            return Err(StoreError::BadValue("meeting_notes.stale"));
        }
        tx.execute("INSERT INTO meeting_notes (meeting_id, transcript_hash, citations) VALUES (?1, ?2, ?3)",
            params![id, &hash[..], encoded])?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn meeting_notes(
        &self,
        id: &str,
        turns: &[TurnRow],
    ) -> Result<Option<Vec<Citation>>, StoreError> {
        let row: Option<(Vec<u8>, String)> = self
            .conn()
            .query_row(
                "SELECT transcript_hash, citations FROM meeting_notes WHERE meeting_id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((hash, encoded)) = row else {
            return Ok(None);
        };
        let citations: Vec<Citation> = serde_json::from_str(&encoded)
            .map_err(|_| StoreError::BadValue("meeting_notes.citations"))?;
        if hash != fingerprint(turns) || !valid(turns, &citations) {
            return Err(StoreError::BadValue("meeting_notes.references"));
        }
        Ok(Some(citations))
    }
}
