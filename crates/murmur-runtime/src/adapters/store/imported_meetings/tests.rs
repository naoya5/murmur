use super::*;
use crate::adapters::store::{MIGRATIONS, MeetingRow, TurnRow};
use murmur_core::meetings::{RecordState, SCHEMA_VERSION, Source};
use rusqlite::Connection;

fn summary(id: ImportId, created: i64) -> ImportSummary {
    ImportSummary {
        id,
        created_at_ms: created,
        duration_frames: 32000,
        title: Some("任意のタイトル".into()),
        language: Language::Ja,
        turns: 2,
    }
}
fn turns() -> Vec<ImportTurn> {
    vec![
        ImportTurn {
            ordinal: TurnId(0),
            start_frame: 0,
            end_frame: 16000,
            text: "import one".into(),
        },
        ImportTurn {
            ordinal: TurnId(4),
            start_frame: 18000,
            end_frame: 32000,
            text: "import two".into(),
        },
    ]
}

#[test]
fn append_only_schema_and_same_id_origin_isolation_after_reopen() {
    let path = std::env::temp_dir().join(format!("murmur-import-db-{}", uuid::Uuid::new_v4()));
    let id = ImportId::new();
    let title = Some("captured".to_owned());
    // Open exactly the previous schema, create an existing capture, and close.
    let old = Store::init(Connection::open(&path).unwrap(), &MIGRATIONS[..8]).unwrap();
    let captured = MeetingRow {
        id: id.0.clone(),
        schema_version: SCHEMA_VERSION,
        started_at_ms: 100,
        ended_at_ms: 101,
        duration_ms: 2000,
        title,
        state: RecordState::Ready,
        language: Language::Ja,
        model_id: "test".into(),
        warnings: vec![],
        error: None,
        turns: 0,
        content_revision: 0,
    };
    old.insert_meeting(
        &captured,
        &[TurnRow {
            ordinal: TurnId(0),
            source: Source::Microphone,
            start_frame: 0,
            end_frame: 16000,
            text: "capture only".into(),
        }],
    )
    .unwrap();
    drop(old);
    {
        let store = Store::init(Connection::open(&path).unwrap(), &MIGRATIONS[..9]).unwrap();
        assert_eq!(store.list_imports(0, 50).unwrap(), []);
        store
            .insert_import(&summary(id.clone(), 200), &turns())
            .unwrap();
        assert!(
            store
                .insert_import(&summary(id.clone(), 201), &turns())
                .is_err(),
            "never replace a finalized import"
        );
        assert_eq!(
            store.meeting_turns(id.as_str()).unwrap()[0].text,
            "capture only"
        );
        assert_eq!(store.list_meetings(50).unwrap().len(), 1);
        assert_eq!(
            store.import_detail(&id, 0).unwrap().unwrap().turns[1].ordinal,
            TurnId(4)
        );
        assert_eq!(
            store.list_imports(201, 50).unwrap(),
            [],
            "expired excluded on read"
        );
        assert!(store.import_detail(&id, 201).unwrap().is_none());
    }
    assert!(matches!(
        Store::init(Connection::open(&path).unwrap(), &MIGRATIONS[..8]),
        Err(StoreError::FutureSchema(9))
    ));
    let store = Store::open(&path).unwrap();
    assert_eq!(store.import_detail(&id, 0).unwrap().unwrap().turns, turns());
    assert!(store.delete_import(&id).unwrap());
    assert!(store.import_detail(&id, 0).unwrap().is_none());
    assert_eq!(
        store.meeting_turns(id.as_str()).unwrap()[0].text,
        "capture only"
    );
    store
        .insert_import(&summary(id.clone(), 200), &turns())
        .unwrap();
    store.purge_imports_before(201).unwrap();
    assert!(store.import_detail(&id, 0).unwrap().is_none());
    assert!(store.meeting(id.as_str()).unwrap().is_some());
    assert_eq!(
        store
            .conn()
            .query_row("SELECT count(*) FROM imported_turns", [], |r| r
                .get::<_, u32>(0))
            .unwrap(),
        0
    );
    drop(store);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn invalid_imports_fail_atomically_and_title_is_optional_and_bounded() {
    let store = Store::open_in_memory().unwrap();
    let id = ImportId::new();
    let row = summary(id.clone(), 1);
    let mut malformed = turns();
    malformed[1].end_frame = 33000;
    assert!(store.insert_import(&row, &malformed).is_err());
    assert!(store.import_detail(&id, 0).unwrap().is_none());
    let mut malformed = turns();
    malformed[1].ordinal = TurnId(0);
    assert!(store.insert_import(&row, &malformed).is_err());
    assert_eq!(store.list_imports(0, 10).unwrap(), []);
    assert_eq!(import_title("  "), Some(None));
    assert_eq!(import_title(" メモ "), Some(Some("メモ".into())));
    assert!(import_title("bad\nname").is_none());
    assert!(import_title(&"あ".repeat(81)).is_none());
}
