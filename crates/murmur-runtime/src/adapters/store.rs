//! SOT: db-schema
//! What: the SQLite schema (`transcripts`, `daily_stats`, `annotations`), the append-only
//!       migration list, and the `Store` that reads and writes them.
//! Why: history may be deleted, but the lifetime totals must survive, so `daily_stats` is a separate
//!      table that history deletion never touches. Migrations are an append-only array keyed by
//!      `PRAGMA user_version`; a shipped migration never changes (a test pins migration 1).
//! Where: the file lives at `<app data dir>/murmur.db`; the controller calls `Store` after the paste (G9);
//!        `crates/murmur-app`'s History view reads it through the shell's snapshot.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, Weak};
use std::time::Duration;

use murmur_core::Language;
use murmur_core::meetings::{
    ErrorCode, MAX_CAPTURE_MS, MarkerId, RecordState, Source, TurnId, Warning, marker_label,
};
use murmur_core::metrics::{Counts, DayTotals};
use murmur_core::refine::{RefineKind, RefineStatus};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::meeting_scratch::MAX_MARKERS;

mod imported_meetings;
mod meeting_notes;
pub use imported_meetings::{ImportDetail, ImportId, ImportSummary, ImportTurn};
pub(crate) use imported_meetings::{MAX_IMPORT_TURNS, import_title};

/// Append-only. Index N holds the SQL that takes `user_version` N to N + 1. Never edit a shipped entry.
const MIGRATIONS: &[&str] = &[
    // Migration 1: the initial schema (with daily_stats keyed by day number and language).
    "CREATE TABLE transcripts (
        id TEXT PRIMARY KEY,
        created_at INTEGER NOT NULL,
        status TEXT NOT NULL,
        text TEXT,
        raw_text TEXT,
        language TEXT,
        duration_ms INTEGER NOT NULL,
        latin_words INTEGER NOT NULL DEFAULT 0,
        cjk_chars INTEGER NOT NULL DEFAULT 0,
        model_id TEXT,
        latency_ms INTEGER,
        asr_ms INTEGER,
        audio_path TEXT,
        error TEXT
    );
    CREATE INDEX idx_transcripts_created ON transcripts(created_at);
    CREATE TABLE daily_stats (
        day INTEGER NOT NULL,
        language TEXT NOT NULL,
        sessions INTEGER NOT NULL DEFAULT 0,
        latin_words INTEGER NOT NULL DEFAULT 0,
        cjk_chars INTEGER NOT NULL DEFAULT 0,
        speech_ms INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (day, language)
    );",
    // Migration 2: annotation bundles (experimental). No spoken words and no window titles here:
    // the folder holds them. `folder` is the bundle folder name under the annotations root.
    "CREATE TABLE annotations (
        id TEXT PRIMARY KEY,
        created_at INTEGER NOT NULL,
        status TEXT NOT NULL,
        folder TEXT NOT NULL,
        duration_ms INTEGER NOT NULL,
        keyframes INTEGER NOT NULL,
        marks INTEGER NOT NULL,
        language TEXT,
        model_id TEXT,
        latency_ms INTEGER,
        asr_ms INTEGER,
        compose_ms INTEGER,
        error TEXT
    );
    CREATE INDEX idx_annotations_created ON annotations(created_at);",
    // Migration 3: the optional model step after the rule formatting (experimental). `text` stays
    // what was delivered; `pre_refine_text` keeps the rule-formatted text (the Japanese of a
    // translation). `refine_model_id` names every model that ran, joined with "+".
    "ALTER TABLE transcripts ADD COLUMN refine_kind TEXT;
    ALTER TABLE transcripts ADD COLUMN refine_status TEXT;
    ALTER TABLE transcripts ADD COLUMN pre_refine_text TEXT;
    ALTER TABLE transcripts ADD COLUMN refine_model_id TEXT;
    ALTER TABLE transcripts ADD COLUMN refine_ms INTEGER;",
    // Migration 4: Meetings (experimental). The words live here, apart from dictation history and
    // apart from the day totals: a meeting is not a dictation. `warnings` is a small JSON array of
    // typed codes, never text; the raw audio stays in the scratch folder until the record commits
    // and is deleted or expires.
    "CREATE TABLE meetings (
        id TEXT PRIMARY KEY,
        schema_version INTEGER NOT NULL,
        started_at_ms INTEGER NOT NULL,
        ended_at_ms INTEGER NOT NULL,
        duration_ms INTEGER NOT NULL,
        title TEXT,
        state TEXT NOT NULL,
        language TEXT NOT NULL,
        model_id TEXT NOT NULL,
        warnings TEXT NOT NULL,
        error TEXT
    );
    CREATE INDEX idx_meetings_started ON meetings(started_at_ms DESC);
    CREATE TABLE meeting_turns (
        meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
        ordinal INTEGER NOT NULL,
        source TEXT NOT NULL,
        start_frame INTEGER NOT NULL,
        end_frame INTEGER NOT NULL,
        text TEXT NOT NULL,
        PRIMARY KEY (meeting_id, ordinal)
    );",
    // Migration 5: only indexes into the original transcript, no second copy of the words.
    "CREATE TABLE meeting_notes (
        meeting_id TEXT PRIMARY KEY REFERENCES meetings(id) ON DELETE CASCADE,
        transcript_hash BLOB NOT NULL,
        citations TEXT NOT NULL
    );",
    // Migration 6: local user-placed moments, owned and expired by their parent meeting.
    "CREATE TABLE meeting_markers (
        meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
        ordinal INTEGER NOT NULL,
        at_ms INTEGER NOT NULL CHECK (at_ms >= 0),
        PRIMARY KEY (meeting_id, ordinal)
    );",
    // Migration 7: optional names for saved user bookmarks, never exported or used by AI.
    "ALTER TABLE meeting_markers ADD COLUMN label TEXT;",
    // Migration 8: transcript mutations advance a monotonic revision, never renumber turns.
    "ALTER TABLE meetings ADD COLUMN content_revision INTEGER NOT NULL DEFAULT 0
        CHECK(content_revision BETWEEN 0 AND 4294967295);",
    // Migration 9: imported audio is a different origin, never a third capture source.
    // Do NOT add these tables to the CLI/MCP read allowlist.
    "CREATE TABLE imported_meetings (
        id TEXT PRIMARY KEY,
        created_at_ms INTEGER NOT NULL,
        duration_frames INTEGER NOT NULL CHECK(duration_frames BETWEEN 1 AND 57600000),
        title TEXT,
        language TEXT NOT NULL
    );
    CREATE INDEX idx_imported_meetings_created ON imported_meetings(created_at_ms DESC);
    CREATE TABLE imported_turns (
        import_id TEXT NOT NULL REFERENCES imported_meetings(id) ON DELETE CASCADE,
        ordinal INTEGER NOT NULL CHECK(ordinal BETWEEN 0 AND 4294967295),
        start_frame INTEGER NOT NULL CHECK(start_frame >= 0),
        end_frame INTEGER NOT NULL CHECK(end_frame > start_frame),
        text TEXT NOT NULL,
        PRIMARY KEY(import_id,ordinal)
    );",
    // Migration 10: private project labels belong to retained captured meetings only.
    // No independent tag catalog: removing its last meeting removes the label, too.
    "CREATE TABLE meeting_tags (
        meeting_id TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
        label TEXT NOT NULL COLLATE NOCASE CHECK(length(label) BETWEEN 1 AND 32),
        PRIMARY KEY(meeting_id,label)
    ) WITHOUT ROWID;
    CREATE INDEX idx_meeting_tags_label ON meeting_tags(label,meeting_id);",
];

macro_rules! annotation_columns {
    () => {
        "id, created_at, status, folder, duration_ms, keyframes, marks, \
         language, model_id, latency_ms, asr_ms, compose_ms, error"
    };
}

/// How an annotation bundle ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationStatus {
    /// Pictures and summary were delivered.
    Ok,
    /// No picture could be made in time; the summary went out alone.
    TextOnly,
    /// The transcription failed; the pictures went out with a note.
    Failed,
}

impl AnnotationStatus {
    fn as_str(self) -> &'static str {
        match self {
            AnnotationStatus::Ok => "ok",
            AnnotationStatus::TextOnly => "text_only",
            AnnotationStatus::Failed => "failed",
        }
    }

    fn parse(s: &str) -> Option<AnnotationStatus> {
        match s {
            "ok" => Some(AnnotationStatus::Ok),
            "text_only" => Some(AnnotationStatus::TextOnly),
            "failed" => Some(AnnotationStatus::Failed),
            _ => None,
        }
    }
}

/// One annotation bundle. Counts and times only (G7): the words live in the folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AnnotationRow {
    pub id: String,
    pub created_at_ms: i64,
    pub status: AnnotationStatus,
    /// Folder name under the annotations root (`YYYYMMDD-HHMMSS-xxxx`).
    pub folder: String,
    pub duration_ms: u64,
    pub keyframes: u32,
    pub marks: u32,
    pub language: Option<Language>,
    pub model_id: Option<String>,
    pub latency_ms: Option<u64>,
    pub asr_ms: Option<u64>,
    pub compose_ms: Option<u64>,
    pub error: Option<String>,
}

macro_rules! columns {
    () => {
        "id, created_at, status, text, raw_text, language, duration_ms, latin_words, \
         cjk_chars, model_id, latency_ms, asr_ms, audio_path, error, refine_kind, \
         refine_status, pre_refine_text, refine_model_id, refine_ms"
    };
}

macro_rules! meeting_columns {
    () => {
        "id, schema_version, started_at_ms, ended_at_ms, duration_ms, title, state, \
         language, model_id, warnings, error"
    };
}

/// The same columns plus the turn count, for reads (never for an INSERT).
macro_rules! meeting_select_columns {
    () => {
        "id, schema_version, started_at_ms, ended_at_ms, duration_ms, title, state, \
         language, model_id, warnings, error, \
         (SELECT COUNT(*) FROM meeting_turns t WHERE t.meeting_id = meetings.id), content_revision"
    };
}

mod meeting_tags;

/// One stored meeting. No transcript text: the list never needs it, and a `Debug` line never
/// carries words (G7).
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct MeetingRow {
    pub id: String,
    pub schema_version: u32,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub duration_ms: u64,
    /// A stored title, or `None` and the shell words one from the date.
    pub title: Option<String>,
    pub state: RecordState,
    pub language: Language,
    pub model_id: String,
    pub warnings: Vec<Warning>,
    pub error: Option<ErrorCode>,
    /// How many turns the record has (read from the subselect; 0 after an insert).
    pub turns: u32,
    pub content_revision: u32,
}

impl std::fmt::Debug for MeetingRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeetingRow")
            .field("id", &self.id)
            .field("started_at_ms", &self.started_at_ms)
            .field("duration_ms", &self.duration_ms)
            .field("state", &self.state)
            .field("language", &self.language)
            .field("model_id", &self.model_id)
            .field("warnings", &self.warnings)
            .field("error", &self.error)
            .finish()
    }
}

/// One stored utterance. Its `Debug` redacts the words (G7).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRow {
    /// Identity within the meeting; the capture assigns it once, after final ordering.
    pub ordinal: TurnId,
    pub source: Source,
    pub start_frame: u64,
    pub end_frame: u64,
    pub text: String,
}

impl TurnRow {
    /// Stored rows are sorted by ordinal, including when a particular id is absent.
    pub fn by_id(rows: &[Self], id: TurnId) -> Option<&Self> {
        rows.binary_search_by_key(&id, |row| row.ordinal)
            .ok()
            .and_then(|index| rows.get(index))
    }
}

impl std::fmt::Debug for TurnRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnRow")
            .field("ordinal", &self.ordinal)
            .field("source", &self.source)
            .field("start_frame", &self.start_frame)
            .field("end_frame", &self.end_frame)
            .field("chars", &self.text.chars().count())
            .finish()
    }
}

/// A saved moment. The user label is private, including in Debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct MarkerRow {
    pub ordinal: MarkerId,
    pub at_ms: u64,
    pub label: Option<String>,
}

impl std::fmt::Debug for MarkerRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MarkerRow")
            .field("ordinal", &self.ordinal)
            .field("at_ms", &self.at_ms)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptStatus {
    Ok,
    Failed,
    Recovered,
}

impl TranscriptStatus {
    fn as_str(self) -> &'static str {
        match self {
            TranscriptStatus::Ok => "ok",
            TranscriptStatus::Failed => "failed",
            TranscriptStatus::Recovered => "recovered",
        }
    }

    fn parse(s: &str) -> Option<TranscriptStatus> {
        match s {
            "ok" => Some(TranscriptStatus::Ok),
            "failed" => Some(TranscriptStatus::Failed),
            "recovered" => Some(TranscriptStatus::Recovered),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Serialize)]
pub struct TranscriptRow {
    pub id: String,
    pub created_at_ms: i64,
    pub status: TranscriptStatus,
    pub text: Option<String>,
    pub raw_text: Option<String>,
    pub language: Option<Language>,
    pub duration_ms: u64,
    pub latin_words: u32,
    pub cjk_chars: u32,
    pub model_id: Option<String>,
    pub latency_ms: Option<u64>,
    pub asr_ms: Option<u64>,
    pub audio_path: Option<String>,
    pub error: Option<String>,
    /// The model step of the session (experimental), when it had one.
    pub refine_kind: Option<RefineKind>,
    pub refine_status: Option<RefineStatus>,
    /// The rule-formatted text before the model step (a translation's Japanese).
    pub pre_refine_text: Option<String>,
    /// Every model that ran, joined with "+" (`catalog::refine_model_ids`).
    pub refine_model_id: Option<String>,
    /// Time from the refine request to the delivery: the model step's share of `latency_ms`.
    pub refine_ms: Option<u64>,
}

/// G7: never print transcript text, not even through `{:?}`.
impl std::fmt::Debug for TranscriptRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redact =
            |t: &Option<String>| t.as_ref().map(|s| format!("<{} bytes redacted>", s.len()));
        f.debug_struct("TranscriptRow")
            .field("id", &self.id)
            .field("created_at_ms", &self.created_at_ms)
            .field("status", &self.status)
            .field("text", &redact(&self.text))
            .field("raw_text", &redact(&self.raw_text))
            .field("language", &self.language)
            .field("duration_ms", &self.duration_ms)
            .field("latin_words", &self.latin_words)
            .field("cjk_chars", &self.cjk_chars)
            .field("model_id", &self.model_id)
            .field("latency_ms", &self.latency_ms)
            .field("asr_ms", &self.asr_ms)
            .field("audio_path", &self.audio_path)
            .field("error", &self.error)
            .field("refine_kind", &self.refine_kind)
            .field("refine_status", &self.refine_status)
            .field("pre_refine_text", &redact(&self.pre_refine_text))
            .field("refine_model_id", &self.refine_model_id)
            .field("refine_ms", &self.refine_ms)
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Db(String),
    #[error("file error: {0}")]
    Io(String),
    #[error("history is in use; try again")]
    DictationBusy,
    #[error("no such history item")]
    NotFound,
    #[error("database schema version {0} is newer than this app supports")]
    FutureSchema(i64),
    #[error("unreadable database value in column {0}")]
    BadValue(&'static str),
    #[error("unreadable stored data: {0}")]
    Encoding(String),
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Db(e.to_string())
    }
}

/// A quick-history page holds excerpts only, not whole dictations or audio metadata.
pub struct QuickPreview {
    pub id: String,
    pub created_at_ms: i64,
    pub processed: String,
    pub original: Option<String>,
}

pub const QUICK_PAGE_SIZE: usize = 8;

// SQLite trim() defaults to ASCII space. Rust str::trim uses Unicode White_Space.
const WHITE_SPACE: &str = "\t\n\u{b}\u{c}\r \u{85}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}";

pub struct Store {
    dictation_removal: AtomicU64,
    dictation_clipboard: RwLock<()>,
    conn: Mutex<Connection>,
    // Only in-process publication and explicit deletion of the same meeting contend.
    // Weak entries are swept so retention or long-running use cannot grow this map forever.
    meeting_gates: Mutex<HashMap<String, Weak<Mutex<()>>>>,
}

impl Store {
    /// WAL, foreign keys, busy timeout 2 s, migrations.
    pub fn open(path: &Path) -> Result<Store, StoreError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| StoreError::Io(e.to_string()))?;
        }
        Self::init(Connection::open(path)?, MIGRATIONS)
    }

    pub fn open_in_memory() -> Result<Store, StoreError> {
        Self::init(Connection::open_in_memory()?, MIGRATIONS)
    }

    fn init(mut conn: Connection, migrations: &[&str]) -> Result<Store, StoreError> {
        conn.busy_timeout(Duration::from_secs(2))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        migrate(&mut conn, migrations)?;
        Ok(Store {
            dictation_removal: AtomicU64::new(0),
            dictation_clipboard: RwLock::new(()),
            conn: Mutex::new(conn),
            meeting_gates: Mutex::new(HashMap::new()),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock cannot leave SQLite in a bad state (it is transactional).
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn insert(&self, row: &TranscriptRow) -> Result<(), StoreError> {
        Self::insert_on(&self.conn(), row)
    }

    fn insert_on(conn: &Connection, row: &TranscriptRow) -> Result<(), StoreError> {
        let mut stmt = conn.prepare_cached(concat!(
            "INSERT INTO transcripts (",
            columns!(),
            ") VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)"
        ))?;
        stmt.execute(params![
            row.id,
            row.created_at_ms,
            row.status.as_str(),
            row.text,
            row.raw_text,
            row.language.map(Language::code),
            to_i64(row.duration_ms),
            row.latin_words,
            row.cjk_chars,
            row.model_id,
            row.latency_ms.map(to_i64),
            row.asr_ms.map(to_i64),
            row.audio_path,
            row.error,
            row.refine_kind.map(RefineKind::code),
            row.refine_status.map(RefineStatus::code),
            row.pre_refine_text,
            row.refine_model_id,
            row.refine_ms.map(to_i64),
        ])?;
        Ok(())
    }

    fn complete_retry_on(
        conn: &Connection,
        id: &str,
        row: &TranscriptRow,
    ) -> Result<(), StoreError> {
        let changed = conn.execute(
            "UPDATE transcripts SET status = 'ok', text = ?2, raw_text = ?3, language = ?4, duration_ms = ?5,
                 latin_words = ?6, cjk_chars = ?7, model_id = ?8, latency_ms = ?9, asr_ms = ?10,
                 audio_path = NULL, error = NULL
             WHERE id = ?1 AND status IN ('failed', 'recovered')",
            params![
                id,
                row.text,
                row.raw_text,
                row.language.map(Language::code),
                to_i64(row.duration_ms),
                row.latin_words,
                row.cjk_chars,
                row.model_id,
                row.latency_ms.map(to_i64),
                row.asr_ms.map(to_i64),
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    /// Commits a delivered transcript and its day totals together.
    pub fn insert_success(&self, row: &TranscriptRow) -> Result<(), StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        Self::insert_on(&tx, row)?;
        Self::add_row_totals(&tx, row)?;
        tx.commit()?;
        Ok(())
    }

    /// Commits the retry and totals together, retaining the audio reference on failure.
    pub fn complete_retry(&self, id: &str, row: &TranscriptRow) -> Result<(), StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        Self::complete_retry_on(&tx, id, row)?;
        // The original date belongs to the persisted row, not to the retry request.
        let created: i64 = tx.query_row(
            "SELECT created_at FROM transcripts WHERE id = ?1",
            [id],
            |r| r.get(0),
        )?;
        let mut saved = row.clone();
        saved.created_at_ms = created;
        Self::add_row_totals(&tx, &saved)?;
        tx.commit()?;
        Ok(())
    }

    fn add_row_totals(conn: &Connection, row: &TranscriptRow) -> Result<(), StoreError> {
        let language = row
            .language
            .ok_or(StoreError::BadValue("transcripts.language"))?;
        Self::add_day_totals_on(
            conn,
            local_day(row.created_at_ms),
            language,
            Counts {
                latin_words: row.latin_words,
                cjk_chars: row.cjk_chars,
            },
            row.duration_ms,
        )
    }

    pub fn set_error(&self, id: &str, error: &str) -> Result<(), StoreError> {
        let changed = self.conn().execute(
            "UPDATE transcripts SET error = ?2 WHERE id = ?1",
            params![id, error],
        )?;
        if changed == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<Option<TranscriptRow>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(concat!(
            "SELECT ",
            columns!(),
            " FROM transcripts WHERE id = ?1"
        ))?;
        let row = stmt.query_row([id], read_row).optional()?;
        row.transpose()
    }

    /// Do not allow deletion or a second publish to finish inside an admitted clipboard
    /// write. Never hold the global SQLite connection across clipboard I/O or wait on the OS
    /// pasteboard from a deletion thread: a conflicting operation explicitly asks for a retry.
    pub fn try_quick_publish<R>(&self, publish: impl FnOnce() -> R) -> Result<R, StoreError> {
        let _guard = self
            .dictation_clipboard
            .try_write()
            .map_err(|_| StoreError::DictationBusy)?;
        Ok(publish())
    }

    /// Cheap visibility fence for in-process dictation deletions; not a persisted identifier.
    pub fn dictation_removal(&self) -> u64 {
        self.dictation_removal.load(Ordering::Acquire)
    }

    /// One page of retained, successful dictations. The timestamp/id cursor remains stable when
    /// another dictation arrives. The ninth row only indicates that there is another page.
    pub fn quick_history_page(
        &self,
        cutoff_ms: i64,
        query: &str,
        before: Option<&(i64, String)>,
    ) -> Result<(u64, Vec<QuickPreview>), StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT id, created_at, substr(trim(text, ?5), 1, 221),
                 substr(trim(original, ?5), 1, 221)
             FROM (SELECT id, created_at, text, status,
                 CASE WHEN trim(raw_text, ?5) != '' THEN raw_text ELSE pre_refine_text END AS original
                 FROM transcripts)
             WHERE status = 'ok' AND trim(text, ?5) != ''
             AND created_at >= ?1 AND created_at <= ?2
             AND (?3 IS NULL OR (created_at, id) < (?2, ?3))
             AND (?4 IS NULL OR text LIKE ?4 ESCAPE '\\' OR original LIKE ?4 ESCAPE '\\')
             ORDER BY created_at DESC, id DESC LIMIT ?6"
        )?;
        let rows = stmt.query_map(
            params![
                cutoff_ms,
                before.map_or(i64::MAX, |(ms, _)| *ms),
                before.map(|(_, id)| id.as_str()),
                like_pattern(query),
                WHITE_SPACE,
                (QUICK_PAGE_SIZE + 1) as i64,
            ],
            |r| {
                Ok(QuickPreview {
                    id: r.get(0)?,
                    created_at_ms: r.get(1)?,
                    processed: r.get(2)?,
                    original: r.get::<_, Option<String>>(3)?.filter(|s| !s.is_empty()),
                })
            },
        )?;
        let result = rows.collect::<Result<Vec<_>, _>>()?;
        Ok((self.dictation_removal(), result))
    }

    /// Newest first. `query` is a plain substring (empty = everything); `%` and `_` are literal.
    pub fn list(
        &self,
        query: &str,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<TranscriptRow>, StoreError> {
        Self::list_on(&self.conn(), query, limit, offset)
    }

    pub fn count(&self, query: &str) -> Result<u32, StoreError> {
        Self::count_on(&self.conn(), query)
    }

    /// Fetches one history page and total match count under a single connection lock.
    pub fn list_page(
        &self,
        query: &str,
        limit: u32,
        offset: u32,
    ) -> Result<(Vec<TranscriptRow>, u32), StoreError> {
        let conn = self.conn();
        let items = Self::list_on(&conn, query, limit, offset)?;
        let total = Self::count_on(&conn, query)?;
        Ok((items, total))
    }

    fn list_on(
        conn: &Connection,
        query: &str,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<TranscriptRow>, StoreError> {
        let mut out = Vec::new();
        if let Some(pattern) = like_pattern(query) {
            let mut stmt = conn.prepare_cached(concat!(
                "SELECT ",
                columns!(),
                " FROM transcripts
                 WHERE (text LIKE ?1 ESCAPE '\\' OR pre_refine_text LIKE ?1 ESCAPE '\\')
                 ORDER BY created_at DESC, id DESC LIMIT ?2 OFFSET ?3"
            ))?;
            let rows = stmt.query_map(params![pattern, limit, offset], read_row)?;
            for row in rows {
                out.push(row??);
            }
        } else {
            let mut stmt = conn.prepare_cached(concat!(
                "SELECT ",
                columns!(),
                " FROM transcripts
                 ORDER BY created_at DESC, id DESC LIMIT ?1 OFFSET ?2"
            ))?;
            let rows = stmt.query_map(params![limit, offset], read_row)?;
            for row in rows {
                out.push(row??);
            }
        }
        Ok(out)
    }

    fn count_on(conn: &Connection, query: &str) -> Result<u32, StoreError> {
        let n: i64 = if let Some(pattern) = like_pattern(query) {
            let mut stmt = conn.prepare_cached(
                "SELECT COUNT(*) FROM transcripts
                 WHERE (text LIKE ?1 ESCAPE '\\' OR pre_refine_text LIKE ?1 ESCAPE '\\')",
            )?;
            stmt.query_row([pattern], |r| r.get(0))?
        } else {
            let mut stmt = conn.prepare_cached("SELECT COUNT(*) FROM transcripts")?;
            stmt.query_row([], |r| r.get(0))?
        };
        Ok(u32::try_from(n).unwrap_or(u32::MAX))
    }

    /// Returns the audio path to delete (if the item had one). Totals are untouched.
    pub fn delete(&self, id: &str) -> Result<Option<String>, StoreError> {
        let _guard = self
            .dictation_clipboard
            .try_read()
            .map_err(|_| StoreError::DictationBusy)?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let path: Option<String> = tx
            .query_row(
                "SELECT audio_path FROM transcripts WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let changed = tx.execute("DELETE FROM transcripts WHERE id = ?1", [id])?;
        tx.commit()?;
        if changed != 0 {
            self.dictation_removal.fetch_add(1, Ordering::Release);
        }
        Ok(path)
    }

    /// Deletes all history; returns the audio paths to delete. Totals are untouched.
    pub fn delete_all(&self) -> Result<Vec<String>, StoreError> {
        let _guard = self
            .dictation_clipboard
            .try_read()
            .map_err(|_| StoreError::DictationBusy)?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let paths = audio_paths_where(&tx, "1 = 1", [])?;
        let changed = tx.execute("DELETE FROM transcripts", [])?;
        tx.commit()?;
        if changed != 0 {
            self.dictation_removal.fetch_add(1, Ordering::Release);
        }
        Ok(paths)
    }

    /// Retention: deletes `ok` items created before `cutoff_ms`; returns their audio paths (normally none).
    /// Failed and recovered items keep their audio until the user retries or deletes them.
    pub fn purge_before(&self, cutoff_ms: i64) -> Result<Vec<String>, StoreError> {
        // Unlike an explicit delete, scheduled retention has nobody to click Retry. Queue the
        // background purge behind an admitted copy, without holding the SQLite connection;
        // normal reads/writes stay available while the pasteboard completes.
        let _guard = self
            .dictation_clipboard
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let paths = audio_paths_where(&tx, "status = 'ok' AND created_at < ?1", [cutoff_ms])?;
        let changed = tx.execute(
            "DELETE FROM transcripts WHERE status = 'ok' AND created_at < ?1",
            [cutoff_ms],
        )?;
        tx.commit()?;
        if changed != 0 {
            self.dictation_removal.fetch_add(1, Ordering::Release);
        }
        Ok(paths)
    }

    // --- annotations ---

    pub fn insert_annotation(&self, row: &AnnotationRow) -> Result<(), StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(concat!(
            "INSERT INTO annotations (",
            annotation_columns!(),
            ") VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)"
        ))?;
        stmt.execute(params![
            row.id,
            row.created_at_ms,
            row.status.as_str(),
            row.folder,
            to_i64(row.duration_ms),
            row.keyframes,
            row.marks,
            row.language.map(Language::code),
            row.model_id,
            row.latency_ms.map(to_i64),
            row.asr_ms.map(to_i64),
            row.compose_ms.map(to_i64),
            row.error,
        ])?;
        Ok(())
    }

    /// Every bundle, oldest first (the size cap removes from the front).
    pub fn list_annotations_oldest_first(&self) -> Result<Vec<AnnotationRow>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(concat!(
            "SELECT ",
            annotation_columns!(),
            " FROM annotations ORDER BY created_at ASC, id ASC"
        ))?;
        let rows = stmt.query_map([], annotation_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    pub fn delete_annotation(&self, id: &str) -> Result<(), StoreError> {
        self.conn()
            .execute("DELETE FROM annotations WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Retention: deletes the bundles created before `cutoff_ms`, whatever their status, and
    /// returns their folder names so the caller can remove the folders.
    pub fn purge_annotations_before(&self, cutoff_ms: i64) -> Result<Vec<String>, StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let folders = {
            let mut stmt = tx.prepare("SELECT folder FROM annotations WHERE created_at < ?1")?;
            let rows = stmt.query_map([cutoff_ms], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };
        tx.execute("DELETE FROM annotations WHERE created_at < ?1", [cutoff_ms])?;
        tx.commit()?;
        Ok(folders)
    }

    // --- meetings (experimental) ---

    /// Commits a finished meeting and its turns in one transaction. Fails if the id exists: a
    /// retry uses [`Store::complete_meeting`].
    pub fn insert_meeting(&self, row: &MeetingRow, turns: &[TurnRow]) -> Result<(), StoreError> {
        self.insert_meeting_with_markers(row, turns, &[])
    }

    /// Commits a new record from a capture with its exact bookmark offsets.
    pub fn insert_meeting_with_markers(
        &self,
        row: &MeetingRow,
        turns: &[TurnRow],
        markers: &[u64],
    ) -> Result<(), StoreError> {
        self.write_meeting(row, turns, markers, false)
    }

    /// Replaces a draft with its finished form, in one transaction.
    pub fn complete_meeting(&self, row: &MeetingRow, turns: &[TurnRow]) -> Result<(), StoreError> {
        self.write_meeting(row, turns, &[], true)
    }

    /// Atomically writes the record, transcript and local markers. Retry replaces the
    /// prior snapshot as a unit, so bookmarks are neither lost nor counted twice.
    pub(crate) fn write_meeting(
        &self,
        row: &MeetingRow,
        turns: &[TurnRow],
        markers: &[u64],
        replace: bool,
    ) -> Result<(), StoreError> {
        if markers.len() > MAX_MARKERS || markers.iter().any(|&time| time > MAX_CAPTURE_MS) {
            return Err(StoreError::BadValue("meeting_markers"));
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if replace {
            // Retry may replace only an interrupted draft, never a final record. A first
            // interrupted capture can create its draft; a final retry requires that draft
            // still exist (no resurrection after deletion or retention).
            let current: Option<(String, u32)> = tx
                .query_row(
                    "SELECT state, content_revision FROM meetings WHERE id = ?1",
                    [&row.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            match current {
                Some((state, 0)) if state == RecordState::Interrupted.code() => {
                    tx.execute("DELETE FROM meetings WHERE id = ?1", [&row.id])?;
                }
                None if row.state == RecordState::Interrupted => {}
                _ => return Err(StoreError::BadValue("meetings.retry_target")),
            }
        }
        Self::insert_meeting_on(&tx, row, turns)?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO meeting_markers (meeting_id, ordinal, at_ms) VALUES (?1,?2,?3)",
            )?;
            for (ordinal, at_ms) in markers.iter().enumerate() {
                insert.execute(params![row.id, ordinal as i64, to_i64(*at_ms)])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn meeting_markers(&self, id: &str) -> Result<Vec<MarkerRow>, StoreError> {
        let conn = self.conn();
        let mut read = conn.prepare_cached(
            "SELECT ordinal, at_ms, label FROM meeting_markers WHERE meeting_id = ?1 ORDER BY at_ms, ordinal LIMIT ?2",
        )?;
        let mut rows = read.query(params![id, (MAX_MARKERS + 1) as i64])?;
        let mut markers = Vec::new();
        while let Some(r) = rows.next()? {
            let ordinal = MarkerId(r.get::<_, u32>(0)?);
            let at_ms = u64::try_from(r.get::<_, i64>(1)?)
                .map_err(|_| StoreError::BadValue("meeting_markers.at_ms"))?;
            let label = r.get::<_, Option<String>>(2)?;
            if markers.len() >= MAX_MARKERS
                || ordinal.0 >= MAX_MARKERS as u32
                || at_ms > MAX_CAPTURE_MS
                || label
                    .as_deref()
                    .is_some_and(|name| marker_label(name) != Some(Some(name)))
            {
                return Err(StoreError::BadValue("meeting_markers"));
            }
            markers.push(MarkerRow {
                ordinal,
                at_ms,
                label,
            });
        }
        Ok(markers)
    }

    /// Only a finalized, retained record can be named. Match the expected moment and
    /// previous value; a stale command cannot edit another row or overwrite a newer name.
    pub(crate) fn name_meeting_marker(
        &self,
        id: &str,
        marker: &MarkerRow,
        name: Option<&str>,
        cutoff_ms: i64,
    ) -> Result<bool, StoreError> {
        if marker.ordinal.0 >= MAX_MARKERS as u32
            || marker.at_ms > MAX_CAPTURE_MS
            || name.is_some_and(|label| marker_label(label) != Some(Some(label)))
        {
            return Err(StoreError::BadValue("meeting_markers.label"));
        }
        let changed = self.conn().execute(
            "UPDATE meeting_markers SET label = ?1
             WHERE meeting_id = ?2 AND ordinal = ?3 AND at_ms = ?4 AND label IS ?5
             AND EXISTS (SELECT 1 FROM meetings WHERE id = ?2 AND state IN ('ready','partial')
                 AND started_at_ms >= ?6)",
            params![
                name,
                id,
                marker.ordinal.0,
                to_i64(marker.at_ms),
                marker.label,
                cutoff_ms
            ],
        )?;
        Ok(changed == 1)
    }

    fn insert_meeting_on(
        conn: &Connection,
        row: &MeetingRow,
        turns: &[TurnRow],
    ) -> Result<(), StoreError> {
        let warnings = serde_json::to_string(&row.warnings)
            .map_err(|error| StoreError::Encoding(error.to_string()))?;
        conn.prepare_cached(concat!(
            "INSERT INTO meetings (",
            meeting_columns!(),
            ") VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)"
        ))?
        .execute(params![
            row.id,
            row.schema_version,
            row.started_at_ms,
            row.ended_at_ms,
            to_i64(row.duration_ms),
            row.title,
            row.state.code(),
            row.language.code(),
            row.model_id,
            warnings,
            row.error.map(ErrorCode::code),
        ])?;
        let mut stmt = conn.prepare_cached(
            "INSERT INTO meeting_turns (meeting_id, ordinal, source, start_frame, end_frame, text)
             VALUES (?1,?2,?3,?4,?5,?6)",
        )?;
        for turn in turns {
            stmt.execute(params![
                row.id,
                turn.ordinal.0,
                turn.source.code(),
                to_i64(turn.start_frame),
                to_i64(turn.end_frame),
                turn.text,
            ])?;
        }
        Ok(())
    }

    /// Newest first, at most `limit`.
    pub fn list_meetings(&self, limit: u32) -> Result<Vec<MeetingRow>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(concat!(
            "SELECT ",
            meeting_select_columns!(),
            " FROM meetings ORDER BY started_at_ms DESC, id DESC LIMIT ?1"
        ))?;
        let rows = stmt.query_map([limit], meeting_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Search all retained meetings, not just the recent list. The only transcript data that
    /// leaves SQLite is the first matching frame. SQLite lower() folds ASCII; other scripts,
    /// including Japanese, match literally. No LIKE wildcards, FTS copy or search history.
    pub fn search_meetings(
        &self,
        query: &str,
        cutoff_ms: i64,
    ) -> Result<Vec<(MeetingRow, Option<u64>)>, StoreError> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(concat!(
            "WITH hits AS (
                SELECT meeting_id, MIN(start_frame) AS first_frame
                FROM meeting_turns WHERE instr(lower(text), lower(?1)) > 0
                GROUP BY meeting_id
             )
             SELECT ",
            meeting_select_columns!(),
            ", hits.first_frame FROM meetings LEFT JOIN hits ON hits.meeting_id = meetings.id
             WHERE started_at_ms >= ?2 AND (hits.first_frame IS NOT NULL
                OR instr(lower(title), lower(?1)) > 0
                OR instr(strftime('%Y-%m-%d %H:%M', started_at_ms/1000, 'unixepoch', 'localtime'),
                         replace(?1, '/', '-')) > 0)
             ORDER BY started_at_ms DESC, id DESC"
        ))?;
        let rows = stmt.query_map(rusqlite::params![query, cutoff_ms], |row| {
            let frame = row.get::<_, Option<i64>>("first_frame")?.map(to_u64);
            Ok(meeting_row(row)?.map(|meeting| (meeting, frame)))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    pub fn meeting(&self, id: &str) -> Result<Option<MeetingRow>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(concat!(
            "SELECT ",
            meeting_select_columns!(),
            " FROM meetings WHERE id = ?1"
        ))?;
        let mut rows = stmt.query([id])?;
        match rows.next()? {
            Some(row) => Ok(Some(meeting_row(row)??)),
            None => Ok(None),
        }
    }

    /// One record's turns, in stored order.
    pub fn meeting_turns(&self, id: &str) -> Result<Vec<TurnRow>, StoreError> {
        Self::meeting_turns_on(&self.conn(), id)
    }

    fn meeting_turns_on(conn: &Connection, id: &str) -> Result<Vec<TurnRow>, StoreError> {
        let mut stmt = conn.prepare_cached(
            "SELECT ordinal, source, start_frame, end_frame, text FROM meeting_turns
             WHERE meeting_id = ?1 ORDER BY ordinal ASC",
        )?;
        let rows = stmt.query_map([id], |row| {
            Ok((
                TurnId(row.get::<_, u32>(0)?),
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (ordinal, source, start_frame, end_frame, text) = row?;
            let source =
                Source::from_code(&source).ok_or(StoreError::BadValue("meeting_turns.source"))?;
            out.push(TurnRow {
                ordinal,
                source,
                start_frame: u64::try_from(start_frame)
                    .map_err(|_| StoreError::BadValue("meeting_turns.start_frame"))?,
                end_frame: u64::try_from(end_frame)
                    .map_err(|_| StoreError::BadValue("meeting_turns.end_frame"))?,
                text,
            });
        }
        Ok(out)
    }

    /// A busy output is not allowed to block recording, settings or unrelated DB
    /// operations. Try the per-meeting gate and report busy instead of waiting.
    pub(crate) fn try_meeting_gate<T>(
        &self,
        id: &str,
        job: impl FnOnce() -> Result<T, StoreError>,
    ) -> Result<Option<T>, StoreError> {
        let gate = {
            let mut gates = self
                .meeting_gates
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            gates.retain(|_, gate| gate.strong_count() != 0);
            if let Some(existing) = gates.get(id).and_then(Weak::upgrade) {
                existing
            } else {
                let gate = Arc::new(Mutex::new(()));
                gates.insert(id.to_owned(), Arc::downgrade(&gate));
                gate
            }
        };
        let Ok(guard) = gate.try_lock() else {
            return Ok(None);
        };
        let result = job();
        drop(guard);
        result.map(Some)
    }

    #[cfg(test)]
    pub(crate) fn remove_meeting_turns(
        &self,
        id: &str,
        revision: u32,
        ordinals: &[TurnId],
        cutoff_ms: i64,
    ) -> Result<bool, StoreError> {
        self.try_meeting_gate(id, || {
            self.remove_meeting_turns_under_gate(id, revision, ordinals, cutoff_ms)
        })
        .map(|value| value.unwrap_or(false))
    }

    /// One atomic mutation: expected revision, exact stable IDs, retained final record.
    /// No compaction of ordinals, no shadow transcript, no stale quote set.
    pub(crate) fn remove_meeting_turns_under_gate(
        &self,
        id: &str,
        revision: u32,
        ordinals: &[TurnId],
        cutoff_ms: i64,
    ) -> Result<bool, StoreError> {
        let Some(next) = revision.checked_add(1) else {
            return Ok(false);
        };
        if ordinals.is_empty() || ordinals.iter().collect::<HashSet<_>>().len() != ordinals.len() {
            return Ok(false);
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE meetings SET content_revision=?1 WHERE id=?2 AND content_revision=?3
              AND started_at_ms >= ?4 AND state IN ('ready','partial')",
            params![next, id, revision, cutoff_ms],
        )?;
        if changed != 1 {
            return Ok(false);
        }
        for ordinal in ordinals {
            if tx.execute(
                "DELETE FROM meeting_turns WHERE meeting_id=?1 AND ordinal=?2",
                params![id, ordinal.0],
            )? != 1
            {
                return Ok(false);
            }
        }
        tx.execute("DELETE FROM meeting_notes WHERE meeting_id=?1", [id])?;
        tx.commit()?;
        Ok(true)
    }

    /// Final revision/expiry check; keep the meeting gate, not a global DB lock,
    /// during external IO. The gate is acquired before the runtime lock.
    pub(crate) fn can_publish_meeting(
        &self,
        id: &str,
        revision: u32,
        cutoff_ms: i64,
    ) -> Result<bool, StoreError> {
        Ok(self.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM meetings WHERE id=?1 AND content_revision=?2
              AND started_at_ms>=?3 AND state IN ('ready','partial'))",
            params![id, revision, cutoff_ms],
            |row| row.get(0),
        )?)
    }

    #[cfg(test)]
    pub(crate) fn publish_meeting<T>(
        &self,
        id: &str,
        revision: u32,
        cutoff_ms: i64,
        output: impl FnOnce() -> T,
    ) -> Result<Option<T>, StoreError> {
        self.try_meeting_gate(id, || {
            Ok(self
                .can_publish_meeting(id, revision, cutoff_ms)?
                .then(output))
        })
        .map(Option::flatten)
    }

    /// Deletes a record and its turns in one transaction. Returns whether a row existed.
    pub fn delete_meeting(&self, id: &str) -> Result<bool, StoreError> {
        self.try_meeting_gate(id, || self.delete_meeting_under_gate(id))?
            .ok_or(StoreError::BadValue("meetings.output_busy"))
    }

    fn delete_meeting_under_gate(&self, id: &str) -> Result<bool, StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM meeting_turns WHERE meeting_id = ?1", [id])?;
        let removed = tx.execute("DELETE FROM meetings WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(removed > 0)
    }

    /// Retention: deletes the records that started before `cutoff_ms` and returns their ids, so
    /// the caller can remove their scratch folders.
    pub fn purge_meetings_before(&self, cutoff_ms: i64) -> Result<Vec<String>, StoreError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let ids = {
            let mut stmt = tx.prepare("SELECT id FROM meetings WHERE started_at_ms < ?1")?;
            let rows = stmt.query_map([cutoff_ms], |row| row.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };
        tx.execute(
            "DELETE FROM meeting_turns WHERE meeting_id IN
             (SELECT id FROM meetings WHERE started_at_ms < ?1)",
            [cutoff_ms],
        )?;
        tx.execute("DELETE FROM meetings WHERE started_at_ms < ?1", [cutoff_ms])?;
        tx.commit()?;
        Ok(ids)
    }

    /// Every meeting id the database still knows (orphan scratch cleanup).
    pub fn meeting_ids(&self) -> Result<HashSet<String>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT id FROM meetings")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = HashSet::new();
        for row in rows {
            out.insert(row?);
        }
        Ok(out)
    }

    /// The ids of the interrupted drafts, newest first: what the enabled startup scan offers.
    pub fn interrupted_meetings(&self) -> Result<Vec<MeetingRow>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(concat!(
            "SELECT ",
            meeting_select_columns!(),
            " FROM meetings WHERE state = 'interrupted' ORDER BY started_at_ms DESC"
        ))?;
        let rows = stmt.query_map([], meeting_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Every audio path the history refers to (for spool recovery and orphan cleanup).
    pub fn audio_paths(&self) -> Result<HashSet<String>, StoreError> {
        let conn = self.conn();
        Ok(audio_paths_where(&conn, "1 = 1", [])?.into_iter().collect())
    }

    /// Adds test fixtures without inserting a history row.
    #[cfg(test)]
    fn add_day_totals(
        &self,
        day: i32,
        language: Language,
        counts: Counts,
        speech_ms: u64,
    ) -> Result<(), StoreError> {
        Self::add_day_totals_on(&self.conn(), day, language, counts, speech_ms)
    }

    fn add_day_totals_on(
        conn: &Connection,
        day: i32,
        language: Language,
        counts: Counts,
        speech_ms: u64,
    ) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO daily_stats (day, language, sessions, latin_words, cjk_chars, speech_ms)
             VALUES (?1, ?2, 1, ?3, ?4, ?5)
             ON CONFLICT(day, language) DO UPDATE SET
                 sessions = sessions + 1,
                 latin_words = latin_words + excluded.latin_words,
                 cjk_chars = cjk_chars + excluded.cjk_chars,
                 speech_ms = speech_ms + excluded.speech_ms",
            params![
                day,
                language.code(),
                counts.latin_words,
                counts.cjk_chars,
                to_i64(speech_ms)
            ],
        )?;
        Ok(())
    }

    pub fn day_totals(&self) -> Result<Vec<DayTotals>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT day, language, sessions, latin_words, cjk_chars, speech_ms FROM daily_stats
             ORDER BY day, language",
        )?;
        let rows = stmt.query_map([], |r| {
            let lang = parse_language(ref_str(r, 1)?);
            Ok(lang.map(|language| -> rusqlite::Result<DayTotals> {
                Ok(DayTotals {
                    day: r.get(0)?,
                    language,
                    sessions: r.get(2)?,
                    latin_words: r.get(3)?,
                    cjk_chars: r.get(4)?,
                    speech_ms: to_u64(r.get::<_, i64>(5)?),
                })
            }))
        })?;
        let mut out = Vec::new();
        for row in rows {
            match row? {
                Some(Ok(total)) => out.push(total),
                Some(Err(err)) => return Err(err.into()),
                None => return Err(StoreError::BadValue("daily_stats.language")),
            }
        }
        Ok(out)
    }

    /// Latencies (stop -> clipboard) of the newest `n` ok items, newest first.
    pub fn recent_latencies(&self, n: u32) -> Result<Vec<u64>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT latency_ms FROM transcripts WHERE status = 'ok' AND latency_ms IS NOT NULL
             ORDER BY created_at DESC, id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([n], |r| r.get::<_, i64>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(to_u64(row?));
        }
        Ok(out)
    }

    pub fn reset_stats(&self) -> Result<(), StoreError> {
        self.conn().execute("DELETE FROM daily_stats", [])?;
        Ok(())
    }
}

/// Days since 1970-01-01 in the local time zone.
pub fn local_day(ms: i64) -> i32 {
    use chrono::{Datelike, TimeZone};
    const DAYS_FROM_CE_TO_EPOCH: i32 = 719_163;
    match chrono::Local.timestamp_millis_opt(ms).single() {
        Some(t) => t.date_naive().num_days_from_ce() - DAYS_FROM_CE_TO_EPOCH,
        // A nonexistent or out-of-range local time: fall back to UTC days.
        None => i32::try_from(ms.div_euclid(86_400_000)).unwrap_or(0),
    }
}

/// Applies the migrations that `PRAGMA user_version` says are missing, each in its own transaction.
fn migrate(conn: &mut Connection, migrations: &[&str]) -> Result<(), StoreError> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let applied = usize::try_from(version).map_err(|_| StoreError::FutureSchema(version))?;
    if applied > migrations.len() {
        return Err(StoreError::FutureSchema(version));
    }
    for (index, sql) in migrations.iter().enumerate().skip(applied) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(
            None,
            "user_version",
            i64::try_from(index + 1).unwrap_or(i64::MAX),
        )?;
        tx.commit()?;
    }
    Ok(())
}

/// `%x%` with `\`, `%` and `_` escaped; `None` for an empty query (no filter).
fn like_pattern(query: &str) -> Option<String> {
    if query.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(query.len() + 2);
    out.push('%');
    for c in query.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    Some(out)
}

fn ref_str<'a>(r: &'a Row<'_>, idx: usize) -> rusqlite::Result<&'a str> {
    Ok(r.get_ref(idx)?.as_str()?)
}

fn ref_opt_str<'a>(r: &'a Row<'_>, idx: usize) -> rusqlite::Result<Option<&'a str>> {
    match r.get_ref(idx)? {
        ValueRef::Null => Ok(None),
        other => Ok(Some(other.as_str()?)),
    }
}

/// One meeting row. `warnings` is a small JSON array of typed codes, never text.
fn meeting_row(r: &Row<'_>) -> rusqlite::Result<Result<MeetingRow, StoreError>> {
    let Some(state) = RecordState::from_code(ref_str(r, 6)?) else {
        return Ok(Err(StoreError::BadValue("meetings.state")));
    };
    let language = match Language::from_code(ref_str(r, 7)?) {
        Some(language) => language,
        None => return Ok(Err(StoreError::BadValue("meetings.language"))),
    };
    let warnings: Vec<Warning> = match serde_json::from_str(ref_str(r, 9)?) {
        Ok(warnings) => warnings,
        Err(_) => return Ok(Err(StoreError::BadValue("meetings.warnings"))),
    };
    let error = match ref_opt_str(r, 10)? {
        None => None,
        Some(code) => match ErrorCode::from_code(code) {
            Some(code) => Some(code),
            None => return Ok(Err(StoreError::BadValue("meetings.error"))),
        },
    };
    let version: i64 = r.get(1)?;
    let duration: i64 = r.get(4)?;
    Ok(Ok(MeetingRow {
        id: ref_str(r, 0)?.to_owned(),
        schema_version: u32::try_from(version).unwrap_or(0),
        started_at_ms: r.get(2)?,
        ended_at_ms: r.get(3)?,
        duration_ms: to_u64(duration),
        title: ref_opt_str(r, 5)?.map(str::to_owned),
        state,
        language,
        model_id: ref_str(r, 8)?.to_owned(),
        warnings,
        error,
        turns: u32::try_from(r.get::<_, i64>(11)?).unwrap_or(0),
        content_revision: r.get(12)?,
    }))
}

fn annotation_row(r: &Row<'_>) -> rusqlite::Result<Result<AnnotationRow, StoreError>> {
    let Some(status) = AnnotationStatus::parse(ref_str(r, 2)?) else {
        return Ok(Err(StoreError::BadValue("status")));
    };
    let language = match ref_opt_str(r, 7)? {
        None => None,
        Some(code) => match Language::from_code(code) {
            Some(l) => Some(l),
            None => return Ok(Err(StoreError::BadValue("language"))),
        },
    };
    let duration: i64 = r.get(4)?;
    let keyframes: i64 = r.get(5)?;
    let marks: i64 = r.get(6)?;
    let latency: Option<i64> = r.get(9)?;
    let asr: Option<i64> = r.get(10)?;
    let compose: Option<i64> = r.get(11)?;
    Ok(Ok(AnnotationRow {
        id: r.get(0)?,
        created_at_ms: r.get(1)?,
        status,
        folder: r.get(3)?,
        duration_ms: to_u64(duration),
        keyframes: u32::try_from(keyframes).unwrap_or(0),
        marks: u32::try_from(marks).unwrap_or(0),
        language,
        model_id: r.get(8)?,
        latency_ms: latency.map(to_u64),
        asr_ms: asr.map(to_u64),
        compose_ms: compose.map(to_u64),
        error: r.get(12)?,
    }))
}

fn audio_paths_where<P: rusqlite::Params>(
    conn: &Connection,
    condition: &str,
    params: P,
) -> Result<Vec<String>, StoreError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT audio_path FROM transcripts WHERE audio_path IS NOT NULL AND {condition}"
    ))?;
    let rows = stmt.query_map(params, |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn parse_language(code: &str) -> Option<Language> {
    Language::ALL.into_iter().find(|l| l.code() == code)
}

fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn to_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

fn read_row(r: &Row<'_>) -> rusqlite::Result<Result<TranscriptRow, StoreError>> {
    let Some(status) = TranscriptStatus::parse(ref_str(r, 2)?) else {
        return Ok(Err(StoreError::BadValue("transcripts.status")));
    };
    let refine_kind = match ref_opt_str(r, 14)? {
        None => None,
        Some(code) => match RefineKind::from_code(code) {
            Some(kind) => Some(kind),
            None => return Ok(Err(StoreError::BadValue("transcripts.refine_kind"))),
        },
    };
    let refine_status = match ref_opt_str(r, 15)? {
        None => None,
        Some(code) => match RefineStatus::from_code(code) {
            Some(status) => Some(status),
            None => return Ok(Err(StoreError::BadValue("transcripts.refine_status"))),
        },
    };
    let language = match ref_opt_str(r, 5)? {
        None => None,
        Some(code) => match parse_language(code) {
            Some(l) => Some(l),
            None => return Ok(Err(StoreError::BadValue("transcripts.language"))),
        },
    };
    Ok(Ok(TranscriptRow {
        id: r.get(0)?,
        created_at_ms: r.get(1)?,
        status,
        text: r.get(3)?,
        raw_text: r.get(4)?,
        language,
        duration_ms: to_u64(r.get(6)?),
        latin_words: r.get(7)?,
        cjk_chars: r.get(8)?,
        model_id: r.get(9)?,
        latency_ms: r.get::<_, Option<i64>>(10)?.map(to_u64),
        asr_ms: r.get::<_, Option<i64>>(11)?.map(to_u64),
        audio_path: r.get(12)?,
        error: r.get(13)?,
        refine_kind,
        refine_status,
        pre_refine_text: r.get(16)?,
        refine_model_id: r.get(17)?,
        refine_ms: r.get::<_, Option<i64>>(18)?.map(to_u64),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Instant;

    fn temp_db(name: &str) -> (PathBuf, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("murmur-store-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (dir.clone(), dir.join("murmur.db"))
    }

    fn row(id: &str, created: i64, text: &str) -> TranscriptRow {
        TranscriptRow {
            id: id.into(),
            created_at_ms: created,
            status: TranscriptStatus::Ok,
            text: Some(text.into()),
            raw_text: Some(text.to_lowercase()),
            language: Some(Language::En),
            duration_ms: 2000,
            latin_words: 3,
            cjk_chars: 0,
            model_id: Some("m".into()),
            latency_ms: Some(150),
            asr_ms: Some(90),
            audio_path: None,
            error: None,
            refine_kind: None,
            refine_status: None,
            pre_refine_text: None,
            refine_model_id: None,
            refine_ms: None,
        }
    }

    fn failed(id: &str, created: i64, audio: &str) -> TranscriptRow {
        TranscriptRow {
            status: TranscriptStatus::Failed,
            text: None,
            raw_text: None,
            latency_ms: None,
            asr_ms: None,
            audio_path: Some(audio.into()),
            error: Some("boom".into()),
            ..row(id, created, "")
        }
    }

    #[test]
    fn quick_search_only_matches_the_original_that_can_actually_be_copied() {
        let db = Store::open_in_memory().unwrap();
        let mut available = row("available", 2, "final");
        available.raw_text = Some("raw literal".into());
        available.pre_refine_text = Some("hidden version".into());
        db.insert(&available).unwrap();
        let mut fallback = row("fallback", 1, &"表".repeat(5000));
        fallback.raw_text = Some("\t\u{3000}".into());
        fallback.pre_refine_text = Some("visible fallback".into());
        db.insert(&fallback).unwrap();
        assert!(
            db.quick_history_page(0, "hidden", None)
                .unwrap()
                .1
                .is_empty()
        );
        let matched = db.quick_history_page(0, "visible", None).unwrap().1;
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, "fallback");
        assert_eq!(matched[0].original.as_deref(), Some("visible fallback"));
        assert_eq!(matched[0].processed.chars().count(), 221);
        let matched = db.quick_history_page(0, "raw literal", None).unwrap().1;
        assert_eq!(matched[0].original.as_deref(), Some("raw literal"));
    }

    #[test]
    fn quick_picker_cursor_literal_search_and_retention_do_not_mix_records() {
        let store = Store::open_in_memory().unwrap();
        for i in 0..14 {
            let mut record = row(&format!("id-{i:02}"), 500, "processed");
            record.raw_text = Some(if i == 2 {
                "試験%_".into()
            } else {
                "pQr".into()
            });
            store.insert(&record).unwrap();
        }
        store.insert(&failed("failed", 500, "spool")).unwrap();
        store.insert(&row("expired", 100, "試験%_")).unwrap();
        let (epoch, first) = store.quick_history_page(200, "", None).unwrap();
        assert_eq!(first.len(), 9);
        assert_eq!(first[0].id, "id-13");
        let cursor = (first[7].created_at_ms, first[7].id.clone());
        store.insert(&row("future", 600, "new")).unwrap();
        let (_, second) = store.quick_history_page(200, "", Some(&cursor)).unwrap();
        assert_eq!(second.len(), 6);
        assert_eq!(second[0].id, "id-05");
        let (_, literal) = store.quick_history_page(200, "試験%_", None).unwrap();
        assert_eq!(literal.len(), 1);
        assert_eq!(literal[0].id, "id-02");
        assert_eq!(
            store.quick_history_page(200, "PQR", None).unwrap().1.len(),
            9
        );
        store.purge_before(200).unwrap();
        assert_ne!(store.dictation_removal(), epoch);
    }

    #[test]
    fn success_and_retry_commit_totals_once() {
        let store = Store::open_in_memory().unwrap();
        let saved = row("success", 1_700_000_000_000, "three whole words");
        store.insert_success(&saved).unwrap();
        assert!(store.insert_success(&saved).is_err());
        store
            .insert(&failed("retry", saved.created_at_ms, "/spool/retry.pcm"))
            .unwrap();
        let mut retried = saved.clone();
        retried.created_at_ms += 86_400_000;
        store.complete_retry("retry", &retried).unwrap();
        assert!(matches!(
            store.complete_retry("retry", &retried),
            Err(StoreError::NotFound)
        ));
        let totals = store.day_totals().unwrap();
        assert_eq!(totals.len(), 1, "retry uses the original date");
        assert_eq!(totals[0].sessions, 2);
        assert_eq!(totals[0].latin_words, saved.latin_words * 2);
        assert_eq!(totals[0].speech_ms, saved.duration_ms * 2);
        let back = store.get("retry").unwrap().unwrap();
        assert_eq!(back.status, TranscriptStatus::Ok);
        assert_eq!(back.audio_path, None);
    }

    #[test]
    fn totals_failure_rolls_back_insert_and_retry() {
        let store = Store::open_in_memory().unwrap();
        let original = failed("retry", 1_700_000_000_000, "/spool/retry.pcm");
        store.insert(&original).unwrap();
        store.conn().execute_batch("CREATE TRIGGER reject_totals BEFORE INSERT ON daily_stats BEGIN SELECT RAISE(ABORT, 'injected totals failure'); END;").unwrap();
        let saved = row("success", original.created_at_ms, "three whole words");
        assert!(store.insert_success(&saved).is_err());
        assert!(store.get("success").unwrap().is_none());
        assert!(store.complete_retry("retry", &saved).is_err());
        let back = store.get("retry").unwrap().unwrap();
        assert_eq!(back.status, TranscriptStatus::Failed);
        assert_eq!(back.audio_path, original.audio_path);
        assert_eq!(back.error, original.error);
        assert_eq!(back.text, original.text);
        assert!(store.day_totals().unwrap().is_empty());
    }

    #[test]
    fn crud_round_trip() {
        let store = Store::open_in_memory().unwrap();
        let r = row("a", 1000, "Hello world");
        store.insert(&r).unwrap();
        assert_eq!(store.get("a").unwrap(), Some(r));
        assert_eq!(store.get("zzz").unwrap(), None);
        assert!(store.insert(&row("a", 2, "dup")).is_err());
        store.set_error("a", "later").unwrap();
        assert_eq!(
            store.get("a").unwrap().unwrap().error.as_deref(),
            Some("later")
        );
        assert!(matches!(
            store.set_error("nope", "x"),
            Err(StoreError::NotFound)
        ));
        assert_eq!(store.delete("a").unwrap(), None);
        assert_eq!(store.get("a").unwrap(), None);
    }

    #[test]
    fn debug_redacts_text() {
        let shown = format!("{:?}", row("a", 1, "secret sentence"));
        assert!(!shown.contains("secret"), "{shown}");
        assert!(shown.contains("redacted"));
    }

    #[test]
    fn search_paging_and_escaping() {
        let store = Store::open_in_memory().unwrap();
        store.insert(&row("1", 100, "100% sure")).unwrap();
        store.insert(&row("2", 200, "snake_case name")).unwrap();
        store.insert(&row("3", 300, "plain text")).unwrap();
        store.insert(&row("4", 400, "今日はいい天気です")).unwrap();
        store.insert(&row("5", 500, "back\\slash")).unwrap();
        let ids = |q: &str| -> Vec<String> {
            store
                .list(q, 50, 0)
                .unwrap()
                .into_iter()
                .map(|r| r.id)
                .collect()
        };
        assert_eq!(ids(""), ["5", "4", "3", "2", "1"], "newest first");
        assert_eq!(ids("%"), ["1"], "% is literal");
        assert_eq!(ids("_"), ["2"], "_ is literal");
        assert_eq!(ids("\\"), ["5"], "backslash is literal");
        assert_eq!(ids("天気"), ["4"]);
        assert_eq!(ids("PLAIN"), ["3"], "ASCII is case-insensitive");
        assert_eq!(ids("nothing"), Vec::<String>::new());
        assert_eq!(store.count("").unwrap(), 5);
        assert_eq!(store.count("天気").unwrap(), 1);
        let page: Vec<String> = store
            .list("", 2, 2)
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(page, ["3", "2"]);
        assert!(store.list("", 2, 10).unwrap().is_empty());
    }

    #[test]
    fn retry_and_audio_paths() {
        let store = Store::open_in_memory().unwrap();
        store.insert(&failed("f", 10, "/spool/f.pcm")).unwrap();
        let mut rec = failed("r", 20, "/spool/r.pcm");
        rec.status = TranscriptStatus::Recovered;
        store.insert(&rec).unwrap();
        store.insert(&row("ok", 30, "fine")).unwrap();
        let paths = store.audio_paths().unwrap();
        assert_eq!(paths.len(), 2);
        assert!(paths.contains("/spool/f.pcm") && paths.contains("/spool/r.pcm"));

        store
            .complete_retry("f", &row("ignored", 999, "Retried text"))
            .unwrap();
        let back = store.get("f").unwrap().unwrap();
        assert_eq!(back.status, TranscriptStatus::Ok);
        assert_eq!(back.text.as_deref(), Some("Retried text"));
        assert_eq!(back.created_at_ms, 10, "creation time is kept");
        assert_eq!((back.audio_path, back.error), (None, None));
        // An ok item cannot be retried again.
        assert!(matches!(
            store.complete_retry("ok", &row("x", 1, "y")),
            Err(StoreError::NotFound)
        ));
        assert_eq!(store.audio_paths().unwrap().len(), 1);
        assert_eq!(store.delete("r").unwrap().as_deref(), Some("/spool/r.pcm"));
    }

    #[test]
    fn retention_purge_and_delete_all_keep_totals() {
        let store = Store::open_in_memory().unwrap();
        store.insert(&row("old", 100, "old")).unwrap();
        store.insert(&failed("oldf", 150, "/spool/o.pcm")).unwrap();
        store.insert(&row("new", 900, "new")).unwrap();
        let counts = Counts {
            latin_words: 3,
            cjk_chars: 0,
        };
        store
            .add_day_totals(19_000, Language::En, counts, 2000)
            .unwrap();

        // Only ok rows are purged: the old failed item keeps its audio.
        assert!(store.purge_before(500).unwrap().is_empty());
        assert_eq!(store.count("").unwrap(), 2);
        assert!(store.get("old").unwrap().is_none());
        assert!(store.get("oldf").unwrap().is_some());
        assert!(store.audio_paths().unwrap().contains("/spool/o.pcm"));
        assert!(store.purge_before(500).unwrap().is_empty());
        assert_eq!(
            store.delete("oldf").unwrap().as_deref(),
            Some("/spool/o.pcm")
        );
        store.insert(&failed("f2", 950, "/spool/2.pcm")).unwrap();
        assert_eq!(store.delete_all().unwrap(), ["/spool/2.pcm"]);
        assert_eq!(store.count("").unwrap(), 0);
        assert_eq!(
            store.day_totals().unwrap().len(),
            1,
            "history deletion keeps totals"
        );
        store.reset_stats().unwrap();
        assert!(store.day_totals().unwrap().is_empty());
    }

    #[test]
    fn day_totals_upsert() {
        let store = Store::open_in_memory().unwrap();
        let en = Counts {
            latin_words: 4,
            cjk_chars: 0,
        };
        let ja = Counts {
            latin_words: 0,
            cjk_chars: 10,
        };
        store
            .add_day_totals(20_000, Language::En, en, 1000)
            .unwrap();
        store.add_day_totals(20_000, Language::En, en, 500).unwrap();
        store.add_day_totals(20_000, Language::Ja, ja, 700).unwrap();
        store.add_day_totals(19_999, Language::Ja, ja, 300).unwrap();
        let totals = store.day_totals().unwrap();
        assert_eq!(totals.len(), 3);
        assert_eq!((totals[0].day, totals[0].language), (19_999, Language::Ja));
        let en_row = &totals[1];
        assert_eq!((en_row.day, en_row.language), (20_000, Language::En));
        assert_eq!(
            (
                en_row.sessions,
                en_row.latin_words,
                en_row.cjk_chars,
                en_row.speech_ms
            ),
            (2, 8, 0, 1500)
        );
        assert_eq!(totals[2].cjk_chars, 10);
    }

    #[test]
    fn latencies_newest_first_ok_only() {
        let store = Store::open_in_memory().unwrap();
        for (i, ms) in [100_u64, 200, 300, 400].into_iter().enumerate() {
            let mut r = row(&format!("r{i}"), i as i64 * 10, "x");
            r.latency_ms = Some(ms);
            store.insert(&r).unwrap();
        }
        store.insert(&failed("f", 100, "/p")).unwrap();
        assert_eq!(store.recent_latencies(3).unwrap(), [400, 300, 200]);
        assert_eq!(store.recent_latencies(10).unwrap().len(), 4);
    }

    #[test]
    fn reopen_keeps_data_and_wal_is_on() {
        let (dir, path) = temp_db("reopen");
        {
            let store = Store::open(&path).unwrap();
            store.insert(&row("a", 1, "kept")).unwrap();
            store
                .add_day_totals(1, Language::En, Counts::default(), 5)
                .unwrap();
            let mode: String = store
                .conn()
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode, "wal");
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.count("kept").unwrap(), 1);
        assert_eq!(store.day_totals().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn readers_proceed_while_writing() {
        let (dir, path) = temp_db("wal");
        let writer = Store::open(&path).unwrap();
        for i in 0..50 {
            writer.insert(&row(&format!("seed{i}"), i, "seed")).unwrap();
        }
        let reader_path = path.clone();
        let reader = std::thread::spawn(move || {
            let store = Store::open(&reader_path).unwrap();
            let mut last = 0;
            for _ in 0..200 {
                last = store.count("").unwrap();
                assert!(last >= 50);
            }
            last
        });
        for i in 0..200 {
            writer
                .insert(&row(&format!("w{i}"), 1000 + i, "write"))
                .unwrap();
        }
        let seen = reader.join().unwrap();
        assert!(seen <= 250);
        assert_eq!(writer.count("").unwrap(), 250);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn refine_columns_round_trip_and_the_japanese_is_searchable() {
        let store = Store::open_in_memory().unwrap();
        let translated = TranscriptRow {
            language: Some(Language::Ja),
            refine_kind: Some(RefineKind::Translate),
            refine_status: Some(RefineStatus::Ok),
            pre_refine_text: Some("会議は4時からです。".into()),
            refine_model_id: Some("a+b".into()),
            refine_ms: Some(640),
            ..row("translated", 1_700_000_000_000, "The meeting is at four.")
        };
        store.insert_success(&translated).unwrap();
        store
            .insert(&row("plain", 1_700_000_000_001, "other words"))
            .unwrap();
        assert_eq!(store.get("translated").unwrap(), Some(translated.clone()));
        assert_eq!(store.get("plain").unwrap().unwrap().refine_kind, None);
        // The history finds a translation by its English and by its Japanese.
        for query in ["meeting", "4時"] {
            let found = store.list(query, 10, 0).unwrap();
            assert_eq!(found.len(), 1, "{query}");
            assert_eq!(found[0].id, "translated");
            assert_eq!(store.count(query).unwrap(), 1, "{query}");
        }
        // G7: the Japanese is redacted like the other texts.
        assert!(!format!("{translated:?}").contains("会議"));
    }

    #[test]
    fn cleanup_history_keeps_the_original_and_true_status_for_every_outcome() {
        let store = Store::open_in_memory().unwrap();
        for status in [
            RefineStatus::Ok,
            RefineStatus::Skipped,
            RefineStatus::Failed,
            RefineStatus::Timeout,
        ] {
            let id = format!("clean-{}", status.code());
            let cleaned = TranscriptRow {
                language: Some(Language::Ja),
                refine_kind: Some(RefineKind::Clean),
                refine_status: Some(status),
                pre_refine_text: Some("あの、会議は4時からです。".into()),
                refine_model_id: (status != RefineStatus::Skipped).then(|| "qwen".into()),
                refine_ms: (status != RefineStatus::Skipped).then_some(320),
                ..row(&id, 1_700_000_000_000, "会議は4時からです。")
            };
            store.insert_success(&cleaned).unwrap();
            assert_eq!(store.get(&id).unwrap(), Some(cleaned));
        }
        // Both the history and tray read these same rows; originals remain searchable.
        let rows = store.list("あの", 10, 0).unwrap();
        assert_eq!(rows.len(), 4);
        assert!(
            rows.iter()
                .all(|row| row.refine_kind == Some(RefineKind::Clean)
                    && row.pre_refine_text.is_some())
        );
    }

    #[test]
    fn migration_one_is_frozen() {
        // Shipped migrations never change: any edit to migration 1 changes this checksum (FNV-1a).
        let hash = MIGRATIONS[0]
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            });
        assert_eq!(
            hash, MIGRATION_1_FNV,
            "migration 1 changed after shipping; add a new migration instead"
        );
    }
    const MIGRATION_1_FNV: u64 = 13_705_755_494_882_677_023;

    #[test]
    fn old_database_upgrades() {
        let (dir, path) = temp_db("upgrade");
        {
            // An "old" app version that only knew migration 1.
            let mut conn = Connection::open(&path).unwrap();
            migrate(&mut conn, &MIGRATIONS[..1]).unwrap();
            conn.execute(
                "INSERT INTO transcripts (id, created_at, status, duration_ms) VALUES ('old', 5, 'ok', 100)",
                [],
            )
            .unwrap();
        }
        // The "new" app has a migration 2.
        let newer = [
            MIGRATIONS[0],
            "ALTER TABLE transcripts ADD COLUMN starred INTEGER NOT NULL DEFAULT 0;",
        ];
        let mut conn = Connection::open(&path).unwrap();
        migrate(&mut conn, &newer).unwrap();
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 2);
        let starred: i64 = conn
            .query_row(
                "SELECT starred FROM transcripts WHERE id = 'old'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(starred, 0, "old data survives the upgrade");
        // Running again is a no-op, and a database from a newer app is refused.
        migrate(&mut conn, &newer).unwrap();
        assert!(matches!(
            migrate(&mut conn, &MIGRATIONS[..1]),
            Err(StoreError::FutureSchema(2))
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fresh_database_is_at_latest_version() {
        let store = Store::open_in_memory().unwrap();
        let v: i64 = store
            .conn()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());
    }

    #[test]
    fn local_day_matches_calendar() {
        use chrono::TimeZone;
        // Local noon on 2024-03-05 is day 19787 in every time zone.
        let noon = chrono::Local
            .with_ymd_and_hms(2024, 3, 5, 12, 0, 0)
            .unwrap();
        assert_eq!(local_day(noon.timestamp_millis()), 19_787);
        let next = chrono::Local.with_ymd_and_hms(2024, 3, 6, 0, 0, 1).unwrap();
        assert_eq!(local_day(next.timestamp_millis()), 19_788);
        assert!(local_day(0).abs() <= 1);
    }

    #[test]
    #[ignore = "perf: 100k rows"]
    fn list_with_query_on_100k_rows_is_fast() {
        let (dir, path) = temp_db("perf");
        let store = Store::open(&path).unwrap();
        {
            let mut conn = store.conn();
            let tx = conn.transaction().unwrap();
            for i in 0..100_000_i64 {
                let text =
                    format!("sentence number {i} about nothing in particular, 今日は晴れです");
                tx.execute(
                    "INSERT INTO transcripts (id, created_at, status, text, duration_ms) VALUES (?1, ?2, 'ok', ?3, 1000)",
                    params![format!("id{i}"), i, text],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        for q in ["number 77777", "晴れ", "zzz-no-match"] {
            let t = Instant::now();
            let rows = store.list(q, 50, 0).unwrap();
            let n = store.count(q).unwrap();
            let took = t.elapsed();
            println!("query {q:?}: {} rows, count {n}, {took:?}", rows.len());
            assert!(took < Duration::from_millis(50), "{q}: {took:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    // --- annotations ---

    fn annotation(id: &str, created: i64) -> AnnotationRow {
        AnnotationRow {
            id: id.to_owned(),
            created_at_ms: created,
            status: AnnotationStatus::Ok,
            folder: format!("20261102-093015-{id}"),
            duration_ms: 42_000,
            keyframes: 3,
            marks: 4,
            language: Some(Language::Ja),
            model_id: Some("haas-ja-v1.0-q8_0".to_owned()),
            latency_ms: Some(1_200),
            asr_ms: Some(400),
            compose_ms: Some(250),
            error: None,
        }
    }

    #[test]
    fn annotations_round_trip_oldest_first() {
        let store = Store::open_in_memory().unwrap();
        let b = annotation("b", 2_000);
        let a = annotation("a", 1_000);
        let failed = AnnotationRow {
            status: AnnotationStatus::Failed,
            error: Some("timeout".to_owned()),
            language: None,
            model_id: None,
            latency_ms: None,
            asr_ms: None,
            compose_ms: None,
            ..annotation("c", 3_000)
        };
        for r in [&b, &a, &failed] {
            store.insert_annotation(r).unwrap();
        }
        let rows = store.list_annotations_oldest_first().unwrap();
        assert_eq!(rows, vec![a.clone(), b.clone(), failed.clone()]);
        let text_only = AnnotationRow {
            status: AnnotationStatus::TextOnly,
            ..annotation("d", 4_000)
        };
        store.insert_annotation(&text_only).unwrap();
        assert_eq!(
            store.list_annotations_oldest_first().unwrap()[3].status,
            AnnotationStatus::TextOnly
        );
        store.delete_annotation("b").unwrap();
        store.delete_annotation("no-such").unwrap();
        let ids: Vec<String> = store
            .list_annotations_oldest_first()
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids, vec!["a", "c", "d"]);
    }

    #[test]
    fn annotation_purge_returns_the_folders_of_every_status() {
        let store = Store::open_in_memory().unwrap();
        store.insert_annotation(&annotation("a", 1_000)).unwrap();
        store
            .insert_annotation(&AnnotationRow {
                status: AnnotationStatus::Failed,
                ..annotation("b", 2_000)
            })
            .unwrap();
        store.insert_annotation(&annotation("c", 3_000)).unwrap();
        let folders = store.purge_annotations_before(2_500).unwrap();
        assert_eq!(
            folders,
            vec![
                "20261102-093015-a".to_owned(),
                "20261102-093015-b".to_owned()
            ]
        );
        let rows = store.list_annotations_oldest_first().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "c");
        assert!(store.purge_annotations_before(0).unwrap().is_empty());
    }

    #[test]
    fn annotations_do_not_touch_the_transcripts() {
        let store = Store::open_in_memory().unwrap();
        store.insert(&row("t", 1_000, "hello")).unwrap();
        store.insert_annotation(&annotation("a", 1_000)).unwrap();
        store.purge_annotations_before(5_000).unwrap();
        assert_eq!(store.count("").unwrap(), 1);
        store.delete_all().unwrap();
        assert_eq!(store.list_annotations_oldest_first().unwrap().len(), 0);
        // Erasing user data must not reset the schema version.
        let v: i64 = store
            .conn()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());
    }
}
