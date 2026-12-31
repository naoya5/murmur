//! Completed capture policy is stored in SQLite, atomically with its effects.
//! Previews never copy titles or transcript text; cancel simply discards the token.
use super::{Connection, Store, StoreError};
use murmur_core::meetings::CompletedRetention;
use rusqlite::{TransactionBehavior, params};
use std::sync::atomic::Ordering;

#[derive(Clone, PartialEq, Eq)]
pub struct RetentionPreview {
    previous: CompletedRetention,
    pub target: CompletedRetention,
    generation: i64,
    /// Compare identities and revisions, not just counts: an equal-sized new set still needs consent.
    affected: Vec<(String, u32)>,
}
impl RetentionPreview {
    pub fn count(&self) -> usize {
        self.affected.len()
    }
}
pub(super) fn policy(db: &Connection) -> Result<(CompletedRetention, i64), StoreError> {
    let (days, generation): (u8, i64) = db.query_row(
        "SELECT days,generation FROM capture_retention WHERE singleton=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((
        CompletedRetention::from_days(days)
            .ok_or(StoreError::BadValue("capture_retention.days"))?,
        generation,
    ))
}
fn preview(
    db: &Connection,
    target: CompletedRetention,
    now: i64,
) -> Result<RetentionPreview, StoreError> {
    let (previous, generation) = policy(db)?;
    let mut stmt = db.prepare(
        "SELECT id,content_revision FROM meetings WHERE state IN ('ready','partial')
        AND started_at_ms>=?1 AND started_at_ms<?2 ORDER BY id",
    )?;
    let affected = stmt
        .query_map(params![previous.cutoff(now), target.cutoff(now)], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<_, _>>()?;
    Ok(RetentionPreview {
        previous,
        target,
        generation,
        affected,
    })
}
/// Fence stale scratch before the parent row disappears, including across a crash.
fn retire(db: &Connection, cutoff: i64) -> Result<(), StoreError> {
    db.execute(
        "INSERT OR IGNORE INTO retired_capture_scratch SELECT id FROM meetings
        WHERE state IN ('ready','partial') AND started_at_ms<?1 AND length(id)=36",
        [cutoff],
    )?;
    db.execute(
        "DELETE FROM meetings WHERE state IN ('ready','partial') AND started_at_ms<?1",
        [cutoff],
    )?;
    Ok(())
}
impl Store {
    pub fn completed_retention(&self) -> CompletedRetention {
        // Only the validated app writer updates this cache, under the same gate as publication.
        CompletedRetention::from_days(self.retention_days.load(Ordering::Acquire))
            .unwrap_or(CompletedRetention::One)
    }
    pub(crate) fn preview_retention(
        &self,
        target: CompletedRetention,
        now: i64,
    ) -> Result<RetentionPreview, StoreError> {
        let mut db = self.conn();
        let tx = db.transaction()?;
        preview(&tx, target, now)
    }
    /// Refuse rather than block a clipboard/export already admitted. No writes outside SQLite,
    /// including preferences JSON. An error or stale preview rolls the entire change back.
    pub(crate) fn apply_retention(
        &self,
        expected: &RetentionPreview,
        now: i64,
    ) -> Result<bool, StoreError> {
        let Ok(_gate) = self.retention_gate.try_write() else {
            return Ok(false);
        };
        let mut db = self.conn();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = preview(&tx, expected.target, now)?;
        if current != *expected || current.target == current.previous {
            return Ok(false);
        }
        // Expunge old-policy expirations before extending (never resurrect); delete only completed captures.
        retire(
            &tx,
            current.previous.cutoff(now).max(current.target.cutoff(now)),
        )?;
        let next = current
            .generation
            .checked_add(1)
            .ok_or(StoreError::BadValue("capture_retention.generation"))?;
        tx.execute(
            "UPDATE capture_retention SET days=?1,generation=?2 WHERE singleton=1",
            params![current.target as u8, next],
        )?;
        tx.commit()?;
        self.retention_days
            .store(current.target as u8, Ordering::Release);
        Ok(true)
    }
    pub(crate) fn clear_retired_scratch(
        &self,
        scratch: &crate::meeting_scratch::Scratch,
    ) -> Result<(), StoreError> {
        let ids = {
            let db = self.conn();
            let mut stmt = db.prepare("SELECT id FROM retired_capture_scratch")?;
            stmt.query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?
        };
        for id in ids {
            if scratch.delete(&id).is_ok() {
                self.conn()
                    .execute("DELETE FROM retired_capture_scratch WHERE id=?1", [id])?;
            }
        }
        Ok(())
    }
    pub(crate) fn purge_completed(&self, now: i64) -> Result<(), StoreError> {
        let Ok(_gate) = self.retention_gate.try_write() else {
            return Ok(());
        };
        let mut db = self.conn();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (period, _) = policy(&tx)?;
        retire(&tx, period.cutoff(now))?;
        tx.commit()?;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const DAY: i64 = 86_400_000;
    const NOW: i64 = 100 * DAY;
    fn add(db: &Store, id: &str, state: &str, start: i64) {
        db.conn().execute("INSERT INTO meetings (id,schema_version,started_at_ms,ended_at_ms,duration_ms,state,language,model_id,warnings) VALUES(?1,1,?3,?3,0,?2,'en','test','[]')",params![id,state,start]).unwrap();
    }
    fn exists(db: &Store, id: &str) -> bool {
        db.meeting(id).unwrap().is_some()
    }
    #[test]
    fn precise_boundary_scope_and_cascade_in_one_commit() {
        let db = Store::open_in_memory().unwrap();
        assert_eq!(db.completed_retention(), CompletedRetention::Seven);
        add(&db, "boundary", "ready", NOW - DAY);
        add(&db, "remove", "partial", NOW - DAY - 1);
        add(&db, "already-expired", "ready", NOW - 7 * DAY - 1);
        add(&db, "interrupted", "interrupted", NOW - 3 * DAY);
        db.conn()
            .execute_batch(
                "INSERT INTO meeting_turns VALUES('remove',0,'microphone',0,100,'test');
            INSERT INTO meeting_tags VALUES('remove','local');
            INSERT INTO meeting_markers VALUES('remove',0,1,'local');
            INSERT INTO meeting_notes VALUES('remove',X'00','[]');
            INSERT INTO imported_meetings VALUES('remove',1,1,NULL,'ja');",
            )
            .unwrap();
        let token = db.preview_retention(CompletedRetention::One, NOW).unwrap();
        assert_eq!(token.count(), 1, "only newly affected meetings are shown");
        assert!(exists(&db, "remove"), "preview alone never mutates");
        assert!(db.apply_retention(&token, NOW).unwrap());
        assert!(exists(&db, "boundary") && exists(&db, "interrupted"));
        assert!(!exists(&db, "remove") && !exists(&db, "already-expired"));
        for table in [
            "meeting_turns",
            "meeting_tags",
            "meeting_markers",
            "meeting_notes",
        ] {
            assert_eq!(
                db.conn()
                    .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                        .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
        assert_eq!(
            db.conn()
                .query_row("SELECT count(*) FROM imported_meetings", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        let extend = db
            .preview_retention(CompletedRetention::Thirty, NOW + 1)
            .unwrap();
        assert!(db.apply_retention(&extend, NOW + 1).unwrap());
        assert!(
            !exists(&db, "boundary"),
            "expired under old policy by one millisecond; cannot revive"
        );
        assert!(
            !db.apply_retention(&token, NOW + 1).unwrap(),
            "stale preview"
        );
    }
    #[test]
    fn stale_equal_counts_changed_content_and_output_conflicts_require_a_fresh_preview() {
        let db = Store::open_in_memory().unwrap();
        add(&db, "a", "ready", NOW - 2 * DAY);
        let p = db.preview_retention(CompletedRetention::One, NOW).unwrap();
        db.delete_meeting("a").unwrap();
        add(&db, "b", "ready", NOW - 2 * DAY);
        assert!(!db.apply_retention(&p, NOW).unwrap());
        let p = db.preview_retention(CompletedRetention::One, NOW).unwrap();
        db.conn()
            .execute("UPDATE meetings SET content_revision=1 WHERE id='b'", [])
            .unwrap();
        assert!(!db.apply_retention(&p, NOW).unwrap());
        let p = db.preview_retention(CompletedRetention::One, NOW).unwrap();
        assert_eq!(
            db.try_meeting_gate("b", || db.apply_retention(&p, NOW))
                .unwrap(),
            Some(false)
        );
        assert_eq!(db.completed_retention(), CompletedRetention::Seven);
        assert!(exists(&db, "b"));
        assert!(db.apply_retention(&p, NOW).unwrap());
    }
    #[test]
    fn longer_retention_survives_reopen_and_old_migration_has_no_data_side_effect() {
        let path = std::env::temp_dir().join(format!("murmur-retention-{}", uuid::Uuid::new_v4()));
        let old = Store::init(
            Connection::open(&path).unwrap(),
            &super::super::MIGRATIONS[..10],
        )
        .unwrap();
        add(&old, "live", "ready", NOW - 2 * DAY);
        add(&old, "expired", "partial", NOW - 8 * DAY);
        drop(old);
        let db = Store::open(&path).unwrap();
        assert!(exists(&db, "expired"), "migration alone does not delete");
        // This is the actual v0.4.0 CLI/MCP visibility predicate, including its fixed 7-day window.
        // Neither already-migrated rows nor a subsequently inserted capture are visible to that helper.
        let old_reader_count = || {
            db.conn().query_row(
            "SELECT count(*) FROM meetings WHERE state IN ('ready','partial') AND started_at_ms>=?1 AND schema_version=?2",
            params![NOW-7*DAY,1], |r|r.get::<_,usize>(0)).unwrap()
        };
        assert_eq!(old_reader_count(), 0);
        add(&db, "late", "ready", NOW - DAY);
        assert_eq!(old_reader_count(), 0);
        assert_eq!(db.meeting("late").unwrap().unwrap().schema_version, 2);
        let p = db
            .preview_retention(CompletedRetention::Thirty, NOW)
            .unwrap();
        assert_eq!(p.count(), 0);
        assert!(db.apply_retention(&p, NOW).unwrap());
        drop(db);
        let db = Store::open(&path).unwrap();
        assert_eq!(db.completed_retention(), CompletedRetention::Thirty);
        assert!(!exists(&db, "expired"));
        db.purge_completed(NOW + 25 * DAY).unwrap();
        assert!(exists(&db, "live"));
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
