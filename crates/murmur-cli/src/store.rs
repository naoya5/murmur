//! One short-lived read snapshot per command. Do not use the app's startup path: it creates
//! directories, migrates the database and performs housekeeping, none of which belong here.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::Utc;
use murmur_core::BUNDLE_ID;
use murmur_core::meetings::{
    CompletedRetention, LEGACY_CAPTURE_VERSION, SCHEMA_VERSION, Source, frame_at, ms_at_frame,
};
use murmur_core::settings::{self, Settings};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::{Connection, OpenFlags, params};
use serde::Serialize;

use crate::query::{Query, Tool};

pub const DENIED: &str =
    "Access denied. Enable Meetings and Allow CLI and MCP access in Settings > Recording.";
const UNAVAILABLE: &str = "Meeting store unavailable or query timed out.";
const MAX_PAGE_BYTES: usize = 128 * 1024;

pub(crate) fn data_dir() -> Option<PathBuf> {
    if cfg!(debug_assertions)
        && let Some(dir) = std::env::var_os("MURMUR_DATA_DIR")
    {
        // On macOS /tmp and /var are symlinks. Resolve the debug scratch root only;
        // SQLite must still reject a symlink at the database itself.
        return PathBuf::from(dir).canonicalize().ok();
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    home.is_absolute()
        .then(|| home.join("Library/Application Support").join(BUNDLE_ID))
}

fn allowed(dir: &Path) -> Option<()> {
    let path = dir.join("settings.json");
    let meta = path.symlink_metadata().ok()?;
    if !dir.symlink_metadata().ok()?.is_dir() || !meta.is_file() || meta.len() > 4 * 1024 * 1024 {
        return None;
    }
    // Deserialize directly so duplicate flags and non-boolean values cannot grant access.
    let text = fs::read_to_string(path).ok()?;
    if !text.trim_start().starts_with('{') {
        return None;
    }
    let flags: Settings = serde_json::from_str(&text).ok()?;
    flags.validate().ok()?;
    (flags.schema_version == settings::SCHEMA_VERSION
        && flags.meetings_enabled
        && flags.meetings_agent_access)
        .then_some(())
}

#[derive(Serialize, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub started_at_ms: i64,
    pub duration_ms: u64,
    pub state: String,
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<Turn>,
}

#[derive(Serialize, PartialEq, Eq)]
pub struct Turn {
    pub ordinal: u32,
    pub start_ms: u64,
    pub end_ms: u64,
    pub source: Source,
    pub text: String,
}

#[derive(Serialize, PartialEq, Eq)]
pub struct Page {
    pub items: Vec<Item>,
    pub next_offset: Option<u32>,
    #[serde(skip)]
    revisions: Vec<u32>,
    #[serde(skip)]
    policy_generation: i64,
}

pub fn read(query: &Query<'_>) -> Result<Page, &'static str> {
    let dir = data_dir().ok_or(DENIED)?;
    allowed(&dir).ok_or(DENIED)?;
    let page = snapshot(&dir.join("murmur.db"), query).map_err(|_| UNAVAILABLE)?;
    // A running stdio process must not retain a grant after the switch changes.
    allowed(&dir).ok_or(DENIED)?;
    Ok(page)
}

/// A second short read snapshot just before output. The JSON/Markdown wire shape and
/// authorized tables are unchanged. Earlier/in-flight external responses are not revocable.
pub fn validate_page(query: &Query<'_>, page: &Page) -> Result<(), &'static str> {
    let dir = data_dir().ok_or(DENIED)?;
    allowed(&dir).ok_or(DENIED)?;
    validate_snapshot(&dir.join("murmur.db"), query, page)?;
    allowed(&dir).ok_or(DENIED)
}

fn validate_snapshot(path: &Path, query: &Query<'_>, page: &Page) -> Result<(), &'static str> {
    let current = snapshot(path, query).map_err(|_| UNAVAILABLE)?;
    if &current != page {
        return Err(UNAVAILABLE);
    }
    Ok(())
}

fn authorize(ctx: AuthContext<'_>) -> Authorization {
    use AuthAction::*;
    let permitted = match ctx.action {
        Select => true,
        // Imports are a separate local-only origin. Never add imported_meetings
        // or imported_turns to an already granted captured-meeting scope.
        Read {
            table_name: "meetings" | "meeting_turns",
            ..
        } => ctx.database_name == Some("main"),
        Read {
            table_name: "capture_retention",
            column_name: "days" | "generation" | "singleton",
            ..
        } => ctx.database_name == Some("main"),
        Function {
            function_name: "lower" | "instr",
        } => true,
        _ => false,
    };
    if permitted && ctx.accessor.is_none() {
        Authorization::Allow
    } else {
        Authorization::Deny
    }
}

fn snapshot(path: &Path, q: &Query<'_>) -> rusqlite::Result<Page> {
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    let start = Instant::now();
    db.busy_timeout(Duration::from_secs(2))?;
    db.progress_handler(
        2_000,
        Some(move || start.elapsed() > Duration::from_secs(2)),
    )?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY;")?;
    // Schema 8 introduced the per-record revision. Old databases are still read-only
    // compatible; never query unrelated tables or grant new authorizer actions.
    db.execute_batch("BEGIN")?;
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > 11 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let revision = if version >= 8 {
        "m.content_revision"
    } else {
        "0"
    };
    db.authorizer(Some(authorize))?;
    let (policy, policy_generation) = if version >= 11 {
        db.query_row(
            "SELECT days,generation FROM capture_retention WHERE singleton=1",
            [],
            |row| {
                let policy = CompletedRetention::from_days(row.get(0)?)
                    .ok_or(rusqlite::Error::InvalidQuery)?;
                Ok((policy, row.get::<_, i64>(1)?))
            },
        )?
    } else {
        (CompletedRetention::default(), 0)
    };
    let now = Utc::now().timestamp_millis();

    // SQL fragments are constants. Bind every user value, including literal search terms.
    // Resolve latest inside this same snapshot *before* filtering on matching turns.
    let visible = "state IN ('ready','partial') AND started_at_ms >= ?1 AND schema_version = ?2";
    let (columns, join, filter, order) = if q.tool == Tool::List {
        ("", "", "", "")
    } else {
        (
            ",t.ordinal,t.source,t.start_frame,t.end_frame,t.text",
            "JOIN meeting_turns t ON t.meeting_id = m.id",
            "AND t.end_frame > ?4 AND t.start_frame < ?5
          AND (?6 IS NULL OR instr(lower(t.text), lower(?6)) > 0)",
            ", t.ordinal",
        )
    };
    let mut stmt = db.prepare(&format!(
        "SELECT m.id, m.started_at_ms, m.duration_ms, m.state, m.title {columns}, {revision}
         FROM meetings m {join} WHERE {visible}
         AND (?3 IS NULL OR m.id = CASE WHEN ?3 = 'latest'
             THEN (SELECT id FROM meetings WHERE {visible} ORDER BY started_at_ms DESC,id DESC LIMIT 1)
             ELSE ?3 END)
         {filter} ORDER BY m.started_at_ms DESC, m.id DESC {order} LIMIT ?7 OFFSET ?8"
    ))?;
    let mut rows = stmt.query(params![
        now.saturating_sub(q.since_ms as i64)
            .max(policy.cutoff(now)),
        if version >= 11 {
            SCHEMA_VERSION
        } else {
            LEGACY_CAPTURE_VERSION
        },
        q.meeting,
        frame_at(q.from_ms) as i64,
        frame_at(q.to_ms) as i64,
        q.needle,
        q.limit + 1,
        q.offset
    ])?;
    let mut page = Page {
        items: Vec::new(),
        next_offset: None,
        revisions: Vec::new(),
        policy_generation,
    };
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let turn = if q.tool == Tool::List {
            None
        } else {
            let source = Source::from_code(&row.get::<_, String>(6)?)
                .ok_or(rusqlite::Error::InvalidQuery)?;
            Some(Turn {
                ordinal: row.get(5)?,
                source,
                start_ms: ms_at_frame(row.get::<_, u32>(7)?.into()),
                end_ms: ms_at_frame(row.get::<_, u32>(8)?.into()),
                text: row.get(9)?,
            })
        };
        let item = Item {
            id: row.get(0)?,
            started_at_ms: row.get(1)?,
            duration_ms: row.get::<_, u32>(2)?.into(),
            state: row.get(3)?,
            title: row.get(4)?,
            turn,
        };
        bytes += serde_json::to_vec(&item)
            .map_err(|_| rusqlite::Error::InvalidQuery)?
            .len();
        let count = page.items.len() as u32;
        if count == q.limit || bytes > MAX_PAGE_BYTES {
            if count == 0 {
                return Err(rusqlite::Error::InvalidQuery);
            }
            page.next_offset = Some(q.offset + count);
            break;
        }
        page.revisions
            .push(row.get(if q.tool == Tool::List { 5 } else { 10 })?);
        page.items.push(item);
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cli_and_mcp_snapshot_uses_current_policy_and_revalidates_before_output() {
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("murmur-cli-retention-{}.db", std::process::id()));
        let db = Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA user_version=11;
            CREATE TABLE capture_retention(singleton INTEGER PRIMARY KEY,days INTEGER,generation INTEGER);
            INSERT INTO capture_retention VALUES (1,30,0);
            CREATE TABLE meetings(id TEXT PRIMARY KEY,schema_version INTEGER,started_at_ms INTEGER,duration_ms INTEGER,state TEXT,title TEXT,content_revision INTEGER);
            CREATE TABLE meeting_turns(meeting_id TEXT, ordinal INTEGER,source TEXT,start_frame INTEGER,end_frame INTEGER,text TEXT);").unwrap();
        let now = Utc::now().timestamp_millis();
        for (id, days) in [("new", 0), ("old", 9)] {
            db.execute(
                "INSERT INTO meetings VALUES (?1,2,?2,3000,'ready',NULL,0)",
                params![id, now - days * 86_400_000_i64],
            )
            .unwrap();
        }
        let args = json!({});
        let q = Query::parse(Tool::List, &args).unwrap();
        let old = snapshot(&path, &q).unwrap();
        assert_eq!(old.items.len(), 2, "read longer than historical seven days");
        db.execute("UPDATE capture_retention SET days=1,generation=1", [])
            .unwrap();
        assert_eq!(validate_snapshot(&path, &q, &old), Err(UNAVAILABLE));
        let new = snapshot(&path, &q).unwrap();
        assert_eq!(
            new.items.len(),
            1,
            "expired rows invisible even before physical cleanup"
        );
        db.execute("UPDATE capture_retention SET generation=2", [])
            .unwrap();
        assert_eq!(
            validate_snapshot(&path, &q, &new),
            Err(UNAVAILABLE),
            "reject a same-shaped stale page"
        );
        db.execute("UPDATE capture_retention SET days=99", [])
            .unwrap();
        assert!(
            snapshot(&path, &q).is_err(),
            "malformed policy must never fall back to a longer lifetime"
        );
        drop(db);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn same_visible_page_is_stale_when_another_turn_in_the_meeting_was_removed() {
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("murmur-cli-revision-{}.db", std::process::id()));
        let db = Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA user_version=8;
            CREATE TABLE meetings(id TEXT PRIMARY KEY,schema_version INTEGER,started_at_ms INTEGER,duration_ms INTEGER,state TEXT,title TEXT,content_revision INTEGER);
            CREATE TABLE meeting_turns(meeting_id TEXT,ordinal INTEGER,source TEXT,start_frame INTEGER,end_frame INTEGER,text TEXT);
            INSERT INTO meeting_turns VALUES ('a',3,'microphone',0,16000,'visible'),('a',7,'mac_audio',32000,48000,'other');").unwrap();
        db.execute(
            "INSERT INTO meetings VALUES ('a',1,?1,3000,'ready',NULL,0)",
            [Utc::now().timestamp_millis()],
        )
        .unwrap();
        let args = json!({"meeting":"a", "from":"0:00", "to":"0:01"});
        let q = Query::parse(Tool::Show, &args).unwrap();
        let before = snapshot(&path, &q).unwrap();
        assert_eq!(validate_snapshot(&path, &q, &before), Ok(()));
        db.execute_batch("BEGIN; DELETE FROM meeting_turns WHERE ordinal=7; UPDATE meetings SET content_revision=1 WHERE id='a'; COMMIT;").unwrap();
        let after = snapshot(&path, &q).unwrap();
        assert_eq!(
            serde_json::to_string(&before).unwrap(),
            serde_json::to_string(&after).unwrap()
        );
        assert_eq!(validate_snapshot(&path, &q, &before), Err(UNAVAILABLE));
        assert_eq!(validate_snapshot(&path, &q, &after), Ok(()));
        assert!(
            before != after,
            "the private revision invalidates even an unchanged visible page"
        );
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
