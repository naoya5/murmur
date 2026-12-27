use super::*;
use crate::adapters::store::{MIGRATIONS, migrate};
use murmur_core::{Language, meetings::RecordState};

fn tag(s: &str) -> MeetingTag {
    MeetingTag::parse(s).unwrap()
}
fn row(id: &str, started: i64, state: RecordState) -> MeetingRow {
    MeetingRow {
        id: id.into(),
        schema_version: 1,
        started_at_ms: started,
        ended_at_ms: started + 1,
        duration_ms: 1,
        title: None,
        state,
        language: Language::Ja,
        model_id: "fixture".into(),
        warnings: vec![],
        error: None,
        turns: 0,
        content_revision: 0,
    }
}

#[test]
fn nine_to_ten_migration_preserves_captures_and_never_tags_an_import_or_interrupt() {
    let path = std::env::temp_dir().join(format!("murmur-tags-{}", uuid::Uuid::new_v4()));
    let old = Store::init(Connection::open(&path).unwrap(), &MIGRATIONS[..9]).unwrap();
    old.insert_meeting(&row("b", 90, RecordState::Ready), &[])
        .unwrap();
    old.conn()
        .execute(
            "INSERT INTO imported_meetings VALUES ('b',90,10,NULL,'ja'),('other',91,10,NULL,'ja')",
            [],
        )
        .unwrap();
    drop(old);
    let db = Store::open(&path).unwrap();
    db.insert_meeting(&row("draft", 91, RecordState::Interrupted), &[])
        .unwrap();
    let label = tag("研究");
    for id in ["draft", "other"] {
        assert!(
            !db.change_recording_tag(id, 0, &[], &label, true, 0)
                .unwrap()
        );
    }
    assert!(
        db.change_recording_tag("b", 0, &[], &label, true, 0)
            .unwrap()
    );
    drop(db);
    let db = Store::open(&path).unwrap();
    assert_eq!(
        db.recording_tags("b", 0, 0).unwrap().unwrap(),
        vec![label.clone()]
    );
    assert!(db.recording_tags("b", 0, 91).unwrap().is_none());
    assert!(db.by_recording_tag(&label, 91).unwrap().is_empty());
    assert!(db.recording_tag_page(0, 6, 91).unwrap().is_empty());
    assert!(
        !db.change_recording_tag("b", 0, std::slice::from_ref(&label), &label, false, 91)
            .unwrap()
    );
    assert!(db.purge_meetings_before(91).unwrap().contains(&"b".into()));
    assert!(db.recording_tag_page(0, 6, 0).unwrap().is_empty());
    assert_eq!(
        db.conn()
            .query_row("SELECT count(*) FROM meeting_tags", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        db.conn()
            .query_row("SELECT count(*) FROM imported_meetings", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        2
    );
    drop(db);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn failed_migration_does_not_advance_schema_version() {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate(&mut conn, &MIGRATIONS[..9]).unwrap();
    conn.execute("CREATE TABLE meeting_tags(invalid TEXT)", [])
        .unwrap();
    assert!(migrate(&mut conn, MIGRATIONS).is_err());
    assert_eq!(
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        9
    );
}

#[test]
fn compare_and_change_is_bounded_literal_and_cascades_on_delete() {
    let db = Store::open_in_memory().unwrap();
    for (name, state) in [("old", RecordState::Partial), ("new", RecordState::Ready)] {
        db.insert_meeting(&row(name, if name == "old" { 10 } else { 20 }, state), &[])
            .unwrap();
    }
    let first = tag("Project %_");
    assert!(
        db.change_recording_tag("old", 0, &[], &first, true, 0)
            .unwrap()
    );
    assert!(
        !db.change_recording_tag("old", 1, std::slice::from_ref(&first), &first, false, 0)
            .unwrap()
    );
    assert!(
        !db.change_recording_tag("old", 0, &[], &tag("other"), true, 0)
            .unwrap()
    );
    assert!(
        !db.change_recording_tag(
            "old",
            0,
            std::slice::from_ref(&first),
            &tag("PROJECT %_"),
            true,
            0
        )
        .unwrap()
    );
    assert!(
        db.change_recording_tag("new", 0, &[], &tag("project %_"), true, 0)
            .unwrap()
    );
    assert_eq!(
        db.recording_tag_page(0, 6, 0).unwrap(),
        vec![(first.clone(), 20)]
    );
    assert!(db.by_recording_tag(&tag("%_"), 0).unwrap().is_empty());
    assert_eq!(
        db.by_recording_tag(&first, 0)
            .unwrap()
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        ["new", "old"]
    );
    assert!(db.search_meetings(first.as_str(), 0).unwrap().is_empty());
    for n in 1..MAX_MEETING_TAGS {
        let expected = db.recording_tags("new", 0, 0).unwrap().unwrap();
        assert!(
            db.change_recording_tag("new", 0, &expected, &tag(&n.to_string()), true, 0)
                .unwrap()
        );
    }
    let full = db.recording_tags("new", 0, 0).unwrap().unwrap();
    assert!(
        !db.change_recording_tag("new", 0, &full, &tag("overflow"), true, 0)
            .unwrap()
    );
    assert!(
        db.change_recording_tag("new", 0, &full, &first, false, 0)
            .unwrap()
    );
    assert_eq!(db.by_recording_tag(&first, 0).unwrap().len(), 1);
    assert!(db.delete_meeting("old").unwrap());
    assert!(db.by_recording_tag(&first, 0).unwrap().is_empty());
    assert!(
        !db.change_recording_tag("old", 0, &[], &first, true, 0)
            .unwrap()
    );
}
