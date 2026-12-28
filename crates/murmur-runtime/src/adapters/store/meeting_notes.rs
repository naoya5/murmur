//! Notes belong to a single immutable transcript. Deleting or retrying a meeting cascades
//! to the notes. A delayed result can neither recreate that meeting nor overwrite old notes.

use murmur_core::meeting_notes::Citation;
use murmur_core::ports::CancelToken;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Store, StoreError, TurnRow};

/// Old notes hashed only the ordered contents, and indexed a contiguous array.
/// New notes also bind the actual stored ordinal; removing a turn cannot retarget a quote.
fn fingerprint(turns: &[TurnRow], stable: bool) -> [u8; 32] {
    let mut hash = Sha256::new();
    if stable {
        hash.update(b"murmur-meeting-notes-v2\0");
    }
    for turn in turns {
        if stable {
            hash.update(turn.ordinal.0.to_le_bytes());
        }
        hash.update(turn.source.code());
        hash.update(turn.start_frame.to_le_bytes());
        hash.update(turn.end_frame.to_le_bytes());
        if stable {
            hash.update((turn.text.len() as u64).to_le_bytes());
        } else {
            // The legacy hash used a machine-width length; keep that format byte-for-byte.
            hash.update(turn.text.len().to_le_bytes());
        }
        hash.update(turn.text.as_bytes());
    }
    hash.finalize().into()
}

fn valid(turns: &[TurnRow], citations: &[Citation]) -> bool {
    citations.iter().all(|cite| {
        TurnRow::by_id(turns, cite.turn).is_some_and(|turn| {
            turn.end_frame > turn.start_frame && cite.quote(&turn.text).is_some()
        })
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StableNotes {
    version: u32,
    citations: Vec<Citation>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredNotes {
    Stable(StableNotes),
    Legacy(Vec<Citation>),
}

fn decode(turns: &[TurnRow], hash: &[u8], encoded: &str) -> Result<Vec<Citation>, StoreError> {
    let parsed: StoredNotes = serde_json::from_str(encoded)
        .map_err(|_| StoreError::BadValue("meeting_notes.citations"))?;
    let citations = match parsed {
        StoredNotes::Stable(notes) if notes.version == 2 && hash == fingerprint(turns, true) => {
            notes.citations
        }
        // The old ordinal-free hash is insufficient if a row is missing or corrupt. Never
        // reinterpret legacy array positions as IDs in a noncontiguous transcript.
        StoredNotes::Legacy(citations)
            if hash == fingerprint(turns, false)
                && turns
                    .iter()
                    .enumerate()
                    .all(|(i, turn)| turn.ordinal.0 as usize == i) =>
        {
            citations
        }
        _ => return Err(StoreError::BadValue("meeting_notes.references")),
    };
    if !valid(turns, &citations) {
        return Err(StoreError::BadValue("meeting_notes.references"));
    }
    Ok(citations)
}

impl Store {
    pub(crate) fn save_notes(
        &self,
        id: &str,
        revision: u32,
        turns: &[TurnRow],
        citations: &[Citation],
        cancel: &CancelToken,
    ) -> Result<(), StoreError> {
        if turns.is_empty() || !valid(turns, citations) {
            return Err(StoreError::BadValue("meeting_notes.references"));
        }
        let encoded = serde_json::to_string(&StableNotes {
            version: 2,
            citations: citations.to_vec(),
        })
        .map_err(|_| StoreError::BadValue("meeting_notes.citations"))?;
        let hash = fingerprint(turns, true);
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let current: Option<u32> = tx.query_row("SELECT content_revision FROM meetings WHERE id=?1 AND state IN ('ready','partial')", [id], |row| row.get(0)).optional()?;
        if current != Some(revision)
            || Self::meeting_turns_on(&tx, id)? != turns
            || cancel.is_cancelled()
        {
            return Err(StoreError::BadValue("meeting_notes.stale"));
        }
        let previous: Option<(Vec<u8>, String)> = tx
            .query_row(
                "SELECT transcript_hash, citations FROM meeting_notes WHERE meeting_id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((previous_hash, previous_notes)) = previous {
            if decode(turns, &previous_hash, &previous_notes).is_ok() {
                return Err(StoreError::BadValue("meeting_notes.exists"));
            }
            tx.execute("DELETE FROM meeting_notes WHERE meeting_id = ?1", [id])?;
        }
        if cancel.is_cancelled() {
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
        decode(turns, &hash, &encoded).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::store::MIGRATIONS;
    use murmur_core::meeting_notes::Kind;
    use murmur_core::meetings::{MarkerId, Source, TurnId};
    use rusqlite::Connection;

    #[test]
    fn schema_eight_removal_survives_reopen_and_publication_is_serialized() {
        use std::sync::{Arc, mpsc};
        use std::time::Duration;
        let root =
            std::env::temp_dir().join(format!("murmur-remove-fixture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("fixture.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            super::super::migrate(&mut conn, &MIGRATIONS[..7]).unwrap();
            conn.execute("INSERT INTO meetings VALUES ('old',1,5,3005,3000,NULL,'ready','ja','test','[]',NULL)", []).unwrap();
            conn.execute(
                "INSERT INTO meeting_turns VALUES ('old',4,'microphone',0,16000,'keep')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO meeting_turns VALUES ('old',9,'mac_audio',32000,48000,'remove')",
                [],
            )
            .unwrap();
        }
        let store = Arc::new(Store::open(&path).unwrap());
        assert_eq!(store.meeting("old").unwrap().unwrap().content_revision, 0);
        assert!(
            !store
                .remove_meeting_turns("old", 0, &[TurnId(9)], 6)
                .unwrap()
        );
        let (entered, wait_entered) = mpsc::channel();
        let (release, wait_release) = mpsc::channel();
        let publisher = store.clone();
        let published = std::thread::spawn(move || {
            publisher
                .publish_meeting("old", 0, 0, || {
                    entered.send(()).unwrap();
                    wait_release.recv_timeout(Duration::from_secs(3)).unwrap();
                    true
                })
                .unwrap()
        });
        wait_entered.recv_timeout(Duration::from_secs(3)).unwrap();
        // A slow sink holds the gate only for its meeting. Same-meeting deletion reports
        // busy and other DB work proceeds before the sink is released.
        let (done, wait_done) = mpsc::channel();
        let remover = store.clone();
        let other = std::thread::spawn(move || {
            assert!(
                !remover
                    .remove_meeting_turns("old", 0, &[TurnId(9)], 0)
                    .unwrap()
            );
            assert!(remover.delete_meeting("old").is_err());
            assert_eq!(remover.meeting("old").unwrap().unwrap().content_revision, 0);
            assert!(!remover.delete_meeting("unrelated").unwrap());
            done.send(()).unwrap();
        });
        wait_done.recv_timeout(Duration::from_secs(1)).unwrap();
        release.send(()).unwrap();
        other.join().unwrap();
        assert_eq!(published.join().unwrap(), Some(true));
        assert!(
            store
                .remove_meeting_turns("old", 0, &[TurnId(9)], 0)
                .unwrap()
        );
        assert!(
            store
                .publish_meeting("old", 0, 0, || panic!("old result"))
                .unwrap()
                .is_none()
        );
        drop(store);
        let reopened = Store::open(&path).unwrap();
        assert_eq!(
            reopened.meeting("old").unwrap().unwrap().content_revision,
            1
        );
        assert_eq!(reopened.meeting_turns("old").unwrap()[0].ordinal, TurnId(4));
        assert_eq!(reopened.meeting_turns("old").unwrap().len(), 1);
        reopened
            .conn()
            .execute(
                "UPDATE meetings SET content_revision=4294967295 WHERE id='old'",
                [],
            )
            .unwrap();
        assert!(
            !reopened
                .remove_meeting_turns("old", u32::MAX, &[TurnId(4)], 0)
                .unwrap()
        );
        assert_eq!(reopened.meeting_turns("old").unwrap().len(), 1);
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn schema_eight_bad_migration_does_not_advance_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        super::super::migrate(&mut conn, &MIGRATIONS[..7]).unwrap();
        conn.execute(
            "ALTER TABLE meetings ADD COLUMN content_revision INTEGER",
            [],
        )
        .unwrap();
        assert!(super::super::migrate(&mut conn, MIGRATIONS).is_err());
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 7);
    }

    #[test]
    fn committed_turn_ids_survive_retry_and_duplicate_writes_rollback() {
        use crate::adapters::store::MeetingRow;
        use murmur_core::{Language, meetings::RecordState};
        let root = std::env::temp_dir().join(format!(
            "murmur-sparse-turn-fixture-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("fixture.db");
        let store = Store::open(&path).unwrap();
        let row = MeetingRow {
            id: "stable".into(),
            schema_version: 1,
            started_at_ms: 1,
            ended_at_ms: 5000,
            duration_ms: 4999,
            title: None,
            state: RecordState::Interrupted,
            language: Language::Ja,
            model_id: "test".into(),
            warnings: vec![],
            error: None,
            turns: 0,
            content_revision: 0,
        };
        store
            .insert_meeting_with_markers(&row, &[], &[1005])
            .unwrap();
        let completed = MeetingRow {
            state: RecordState::Ready,
            ..row.clone()
        };
        let turns = [
            TurnRow {
                ordinal: TurnId(7),
                source: Source::Microphone,
                start_frame: 0,
                end_frame: 16000,
                text: "予算は未定。".into(),
            },
            TurnRow {
                ordinal: TurnId(29),
                source: Source::MacAudio,
                start_frame: 32000,
                end_frame: 48000,
                text: "明日送ります。".into(),
            },
        ];
        store
            .write_meeting(&completed, &turns, &[1005], true)
            .unwrap();
        let current = store.meeting_turns("stable").unwrap();
        assert_eq!(current, turns);
        let citation = Citation {
            kind: Kind::Action,
            turn: TurnId(29),
            bytes: 0..turns[1].text.len(),
        };
        store
            .save_notes(
                "stable",
                0,
                &current,
                std::slice::from_ref(&citation),
                &CancelToken::new(),
            )
            .unwrap();
        // Finalized records cannot be replayed via retry; notes and name stay intact.
        let marker = store.meeting_markers("stable").unwrap().remove(0);
        assert!(
            store
                .name_meeting_marker("stable", &marker, Some("確認"), 0)
                .unwrap()
        );
        let mut duplicate = turns.clone();
        duplicate[1].ordinal = duplicate[0].ordinal;
        assert!(
            store
                .write_meeting(&completed, &duplicate, &[1005], true)
                .is_err()
        );
        assert_eq!(store.meeting_turns("stable").unwrap(), current);
        assert_eq!(
            store.meeting_markers("stable").unwrap()[0].label.as_deref(),
            Some("確認")
        );
        assert_eq!(
            store.meeting_notes("stable", &current).unwrap().unwrap(),
            [citation]
        );
        // Duplicate ids on a new insert leave no meeting at all.
        let other = MeetingRow {
            id: "other".into(),
            ..completed.clone()
        };
        assert!(store.insert_meeting(&other, &duplicate).is_err());
        assert!(store.meeting("other").unwrap().is_none());
        let interrupted = MeetingRow {
            id: "interrupted".into(),
            ..row.clone()
        };
        store
            .insert_meeting_with_markers(&interrupted, &[], &[1005])
            .unwrap();
        let retry = MeetingRow {
            state: RecordState::Ready,
            ..interrupted.clone()
        };
        assert!(
            store
                .write_meeting(&retry, &duplicate, &[1005], true)
                .is_err()
        );
        assert_eq!(
            store.meeting("interrupted").unwrap().unwrap().state,
            RecordState::Interrupted
        );
        assert_eq!(store.meeting_markers("interrupted").unwrap()[0].at_ms, 1005);
        assert!(store.meeting_turns("interrupted").unwrap().is_empty());
        store.delete_meeting("interrupted").unwrap();
        assert!(store.write_meeting(&retry, &turns, &[1005], true).is_err());
        assert!(store.meeting("interrupted").unwrap().is_none());
        assert!(
            store
                .insert_meeting_with_markers(&other, &turns, &[0; 33])
                .is_err()
        );
        assert!(store.meeting("other").unwrap().is_none());
        for malformed in [-1_i64, i64::from(u32::MAX) + 1] {
            store
                .conn()
                .execute(
                    "UPDATE meeting_turns SET ordinal=?1 WHERE meeting_id='stable' AND ordinal=7",
                    [malformed],
                )
                .unwrap();
            assert!(store.meeting_turns("stable").is_err());
            store
                .conn()
                .execute(
                    "UPDATE meeting_turns SET ordinal=7 WHERE meeting_id='stable' AND ordinal=?1",
                    [malformed],
                )
                .unwrap();
        }
        assert_eq!(store.meeting_turns("stable").unwrap(), current);
        drop(store);
        let reopened = Store::open(&path).unwrap();
        assert_eq!(reopened.meeting_turns("stable").unwrap(), current);
        let notes = reopened.meeting_notes("stable", &current).unwrap().unwrap();
        assert_eq!(notes[0].turn, TurnId(29));
        assert_eq!(
            TurnRow::by_id(&current, notes[0].turn).unwrap().text,
            "明日送ります。"
        );
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn migration_seven_failure_keeps_the_previous_schema_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        super::super::migrate(&mut conn, &MIGRATIONS[..6]).unwrap();
        // A damaged/externally modified schema must not be marked current.
        conn.execute("ALTER TABLE meeting_markers ADD COLUMN label TEXT", [])
            .unwrap();
        assert!(super::super::migrate(&mut conn, MIGRATIONS).is_err());
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, 6);
    }

    #[test]
    fn migration_seven_preserves_legacy_notes_and_marker_ids_and_names_survive_restart() {
        let root =
            std::env::temp_dir().join(format!("murmur-marker-fixture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("fixture.db");
        let text = "明日送ります。";
        let turns = [
            TurnRow {
                ordinal: TurnId(0),
                source: Source::Microphone,
                start_frame: 0,
                end_frame: 16000,
                text: "開発".into(),
            },
            TurnRow {
                ordinal: TurnId(1),
                source: Source::MacAudio,
                start_frame: 32000,
                end_frame: 48000,
                text: text.into(),
            },
        ];
        // Frozen SHA-256 from the pre-v7 64-bit algorithm (old source + little endian frames
        // and native-width UTF-8 byte length for each row). Don't generate a legacy fixture
        // exclusively with the new implementation.
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            fingerprint(&turns, false),
            [
                57, 31, 50, 207, 10, 142, 0, 27, 105, 135, 167, 49, 113, 92, 127, 125, 178, 194,
                136, 225, 221, 28, 80, 193, 127, 188, 145, 174, 229, 222, 219, 18
            ]
        );
        let legacy = Citation {
            kind: Kind::Action,
            turn: TurnId(1),
            bytes: 0..text.len(),
        };
        {
            let mut conn = Connection::open(&path).unwrap();
            super::super::migrate(&mut conn, &MIGRATIONS[..6]).unwrap();
            conn.execute("INSERT INTO meetings VALUES ('old',1,5,3005,3000,NULL,'ready','ja','test','[]',NULL)", []).unwrap();
            for turn in &turns {
                conn.execute(
                    "INSERT INTO meeting_turns VALUES ('old',?1,?2,?3,?4,?5)",
                    params![
                        turn.ordinal.0,
                        turn.source.code(),
                        turn.start_frame as i64,
                        turn.end_frame as i64,
                        turn.text
                    ],
                )
                .unwrap();
            }
            conn.execute("INSERT INTO meeting_markers VALUES ('old',4,1005)", [])
                .unwrap();
            conn.execute("INSERT INTO meeting_markers VALUES ('old',7,2500)", [])
                .unwrap();
            conn.execute(
                "INSERT INTO meeting_notes VALUES ('old',?1,?2)",
                params![
                    &fingerprint(&turns, false)[..],
                    serde_json::to_string(std::slice::from_ref(&legacy)).unwrap()
                ],
            )
            .unwrap();
        }
        {
            let store = Store::open(&path).unwrap();
            assert_eq!(store.meeting_turns("old").unwrap(), turns);
            assert_eq!(
                store
                    .meeting_notes("old", &turns)
                    .unwrap()
                    .unwrap()
                    .as_slice(),
                std::slice::from_ref(&legacy)
            );
            let moments = store.meeting_markers("old").unwrap();
            assert_eq!(moments[0].ordinal, MarkerId(4));
            assert_eq!(moments[0].at_ms, 1005);
            assert_eq!(moments[1].ordinal, MarkerId(7));
            assert_eq!(moments[1].label, None);
            assert!(
                store
                    .name_meeting_marker("old", &moments[1], Some("決定事項"), 0)
                    .unwrap()
            );
            assert!(
                !store
                    .name_meeting_marker("old", &moments[1], Some("stale"), 0)
                    .unwrap()
            );
            assert!(
                !store
                    .name_meeting_marker("old", &moments[0], Some("expired"), 6)
                    .unwrap()
            );
            assert!(
                store
                    .name_meeting_marker("old", &moments[0], Some("line\nbreak"), 0)
                    .is_err()
            );
            assert!(store.search_meetings("決定事項", 0).unwrap().is_empty());
            assert!(!format!("{:?}", store.meeting_markers("old").unwrap()).contains("決定事項"));
        }
        {
            let store = Store::open(&path).unwrap();
            let moments = store.meeting_markers("old").unwrap();
            assert_eq!(moments[1].ordinal, MarkerId(7));
            assert_eq!(moments[1].label.as_deref(), Some("決定事項"));
            assert_eq!(moments[1].at_ms, 2500);
            assert!(
                store
                    .name_meeting_marker("old", &moments[1], None, 0)
                    .unwrap()
            );
            assert_eq!(store.meeting_markers("old").unwrap()[1].label, None);
            // The former array positions no longer identify these rows after damage.
            store
                .conn()
                .execute(
                    "UPDATE meeting_turns SET ordinal=9 WHERE meeting_id='old' AND ordinal=1",
                    [],
                )
                .unwrap();
            let sparse = store.meeting_turns("old").unwrap();
            assert_eq!(sparse[1].ordinal, TurnId(9));
            assert!(store.meeting_notes("old", &sparse).is_err());
            let stable = Citation {
                turn: TurnId(9),
                ..legacy
            };
            store
                .save_notes(
                    "old",
                    0,
                    &sparse,
                    std::slice::from_ref(&stable),
                    &CancelToken::new(),
                )
                .unwrap();
            assert_eq!(
                store.meeting_notes("old", &sparse).unwrap().unwrap(),
                [stable]
            );
            let dropped = &sparse[1..];
            assert!(store.meeting_notes("old", dropped).is_err());
            store.conn().execute("UPDATE meeting_turns SET source='unknown' WHERE meeting_id='old' AND ordinal=0", []).unwrap();
            assert!(store.meeting_turns("old").is_err());
            store.purge_meetings_before(6).unwrap();
            assert!(store.meeting_markers("old").unwrap().is_empty());
            assert!(store.meeting_notes("old", &sparse).unwrap().is_none());
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
