//! Meeting scratch: one draft's private folder, its versioned manifest and its cleanup.
//!
//! Layout, under `<app data dir>/meetings/`:
//!
//! ```text
//! <uuid>/microphone.pcm   raw 16 kHz mono s16le, the frames that were captured
//! <uuid>/mac_audio.pcm    the same for the Mac's playback
//! <uuid>/manifest.json    versioned metadata: tracks, frame counts, gaps, stop reason
//! ```
//!
//! Rules: the root and each child are 0700, files are 0600, a folder is created only while the
//! experiment is on and a capture runs (never at startup for a user who keeps Meetings off).
//! Only a UUID names a folder; recovery and deletion refuse symlinks and any path that escapes
//! the root. The manifest never holds transcript text. Lengths and offsets are checked
//! arithmetic, so a corrupted manifest cannot ask for an enormous read.
//!
//! The transcript is committed to SQLite before this folder is deleted, so a crash after the
//! commit leaves an orphan folder that the next enabled startup removes without reprocessing.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use murmur_core::Language;
use murmur_core::meetings::{self, SCHEMA_VERSION, Source, Warning};
use serde::{Deserialize, Serialize};

/// Maximum number of user-placed bookmarks in one capture.
pub const MAX_MARKERS: usize = 32;

/// Longest manifest this app writes or reads: a malformed or hostile file is refused, not parsed.
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
/// Longest a single read of stored frames may be (an hour of one track, clamped by the caller).
const MAX_READ_FRAMES: u64 = 60 * 60 * 16_000;

#[derive(Debug, thiserror::Error)]
pub enum ScratchError {
    #[error("the meeting folder could not be used: {0}")]
    Io(String),
    #[error("the meeting folder is not something this app wrote")]
    Invalid,
    #[error("no such meeting folder")]
    Missing,
    #[error("the stored manifest is unreadable")]
    Manifest,
}

impl From<std::io::Error> for ScratchError {
    fn from(error: std::io::Error) -> Self {
        ScratchError::Io(error.to_string())
    }
}

/// How a draft ended, as the manifest records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftState {
    /// Permission and playback verification are pending. Never recover this folder as audio.
    Preparing,
    /// A capture was running when this manifest was last written.
    Recording,
    /// Both tracks were sealed; processing has not committed yet.
    Sealed,
    /// Processing stopped (a failure, a cancel, a disable, a quit); a retry may still work.
    Interrupted,
}

/// One track's numbers. `trim_frames` is the leading audio before the session's common origin,
/// which is skipped so both tracks start on the same frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackInfo {
    pub source: Source,
    pub frames: u64,
    pub trim_frames: u64,
    pub first_host_ns: u64,
    pub last_host_ns: u64,
    pub drift_ms: i64,
    /// Half-open frame ranges the transport refused and filled with silence.
    #[serde(default)]
    pub gaps: Vec<(u64, u64)>,
}

impl TrackInfo {
    pub fn empty(source: Source) -> TrackInfo {
        TrackInfo {
            source,
            frames: 0,
            trim_frames: 0,
            first_host_ns: 0,
            last_host_ns: 0,
            drift_ms: 0,
            gaps: Vec::new(),
        }
    }

    /// Frames that carry the session's audio (after the trim).
    pub fn usable_frames(&self) -> u64 {
        self.frames.saturating_sub(self.trim_frames)
    }
}

/// The versioned manifest of one draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    /// The folder's UUID, which is also the meeting id.
    pub id: String,
    /// UTC epoch milliseconds of the capture's start.
    pub started_at_ms: i64,
    /// UTC epoch milliseconds of the last durable checkpoint.
    pub ended_at_ms: i64,
    pub language: Language,
    pub model_id: String,
    pub state: DraftState,
    /// A stable code, never an OS message.
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub warnings: Vec<Warning>,
    pub tracks: Vec<TrackInfo>,
    /// User-placed bookmarks on the same host clock as the two tracks. No text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    marker_host_ns: Vec<u64>,
}

impl Manifest {
    pub fn new(id: String, started_at_ms: i64, language: Language, model_id: String) -> Manifest {
        Manifest {
            schema_version: SCHEMA_VERSION,
            id,
            started_at_ms,
            ended_at_ms: started_at_ms,
            language,
            model_id,
            state: DraftState::Recording,
            stop_reason: None,
            warnings: Vec::new(),
            tracks: Source::ALL.iter().map(|s| TrackInfo::empty(*s)).collect(),
            marker_host_ns: Vec::new(),
        }
    }

    pub(crate) fn marker_count(&self) -> usize {
        self.marker_host_ns.len()
    }

    pub(crate) fn mark(&mut self, host_ns: u64) -> bool {
        // The UI shows whole seconds; a rapid double-click should not make duplicate labels.
        const SPACING_NS: u64 = 1_000_000_000;
        if host_ns == 0
            || self.marker_count() >= MAX_MARKERS
            || self
                .marker_host_ns
                .last()
                .is_some_and(|last| host_ns.saturating_sub(*last) < SPACING_NS)
        {
            return false;
        }
        self.marker_host_ns.push(host_ns);
        true
    }

    /// Translate to the same relative clock as final turns. Keep a marker after the last
    /// received sample at its real elapsed time; the review may have no nearby turn.
    pub(crate) fn marker_offsets_ms(&self) -> Vec<u64> {
        let start = self.audio_origin();
        if start == 0 {
            return Vec::new();
        }
        self.marker_host_ns
            .iter()
            .map(|host_ns| host_ns.saturating_sub(start) / 1_000_000)
            .filter(|offset| *offset <= meetings::MAX_CAPTURE_MS)
            .collect()
    }

    fn audio_origin(&self) -> u64 {
        self.tracks
            .iter()
            .map(|track| track.first_host_ns)
            .max()
            .unwrap_or(0)
    }

    pub fn track(&self, source: Source) -> TrackInfo {
        self.tracks
            .iter()
            .find(|track| track.source == source)
            .cloned()
            .unwrap_or_else(|| TrackInfo::empty(source))
    }

    pub fn set_track(&mut self, info: TrackInfo) {
        match self
            .tracks
            .iter_mut()
            .find(|track| track.source == info.source)
        {
            Some(slot) => *slot = info,
            None => self.tracks.push(info),
        }
    }

    /// The disk files begin at each source's first callback; turns use the later clock.
    pub fn align(&mut self) {
        let origin = self.audio_origin();
        for track in &mut self.tracks {
            if track.first_host_ns > 0 {
                track.trim_frames = meetings::frame_at((origin - track.first_host_ns) / 1_000_000)
                    .min(track.frames);
            }
        }
    }

    /// The shared timeline's length: the longer of the two tracks. A source that stopped early
    /// shows up as a gap and a warning for that track, never by shortening the other one.
    pub fn duration_frames(&self) -> u64 {
        Source::ALL
            .iter()
            .map(|source| self.track(*source).usable_frames())
            .max()
            .unwrap_or(0)
    }

    /// Whether any sound was kept.
    pub fn usable(&self) -> bool {
        self.duration_frames() > 0
    }
}

/// The scratch root. It exists only while the experiment is on; nothing here runs when it is off.
#[derive(Debug, Clone)]
pub struct Scratch {
    root: PathBuf,
}

impl Scratch {
    pub fn new(root: PathBuf) -> Scratch {
        Scratch { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Creates the root (0700) if it is not there yet. Only a capture or an enabled start does.
    fn ensure_root(&self) -> Result<(), ScratchError> {
        if !self.root.exists() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.root)?;
        }
        check_dir(&self.root)?;
        fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    /// Creates one draft's folder and writes its first manifest.
    pub fn create(&self, manifest: &Manifest) -> Result<(), ScratchError> {
        if !valid_id(&manifest.id) {
            return Err(ScratchError::Invalid);
        }
        self.ensure_root()?;
        let dir = self.root.join(&manifest.id);
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        self.write_manifest(manifest)
    }

    /// Replaces the manifest atomically: a reader sees the old file or the new one, never half.
    pub fn write_manifest(&self, manifest: &Manifest) -> Result<(), ScratchError> {
        if !valid_id(&manifest.id) {
            return Err(ScratchError::Invalid);
        }
        let dir = self.root.join(&manifest.id);
        check_dir(&self.root)?;
        check_dir(&dir)?;
        let body =
            serde_json::to_vec(manifest).map_err(|error| ScratchError::Io(error.to_string()))?;
        if body.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(ScratchError::Invalid);
        }
        let temporary = dir.join("manifest.json.tmp");
        {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&temporary)?;
            file.write_all(&body)?;
            file.sync_all()?;
        }
        fs::rename(&temporary, dir.join("manifest.json"))?;
        Ok(())
    }

    /// Reads one draft's manifest, refusing a folder name that is not a UUID.
    pub fn read(&self, id: &str) -> Result<Manifest, ScratchError> {
        if !valid_id(id) {
            return Err(ScratchError::Invalid);
        }
        let dir = self.root.join(id);
        check_dir(&self.root)?;
        check_dir(&dir)?;
        let path = dir.join("manifest.json");
        let file = open_regular(&path).map_err(|_| ScratchError::Manifest)?;
        let mut body = Vec::new();
        file.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut body)?;
        if body.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(ScratchError::Manifest);
        }
        let mut manifest: Manifest =
            serde_json::from_slice(&body).map_err(|_| ScratchError::Manifest)?;
        if manifest.schema_version > SCHEMA_VERSION
            || manifest.id != id
            || manifest.tracks.len() != Source::ALL.len()
            || Source::ALL
                .iter()
                .any(|source| !manifest.tracks.iter().any(|t| t.source == *source))
            || manifest.tracks.iter().any(|track| {
                track.trim_frames > track.frames
                    || track.frames > MAX_READ_FRAMES + meetings::frame_at(30_000)
            })
        {
            return Err(ScratchError::Manifest);
        }
        // Ignore excess numeric bookmark metadata rather than refusing otherwise usable audio.
        manifest.marker_host_ns.truncate(MAX_MARKERS);
        manifest.marker_host_ns.retain(|stamp| *stamp != 0);
        manifest.marker_host_ns.sort_unstable();
        manifest.marker_host_ns.dedup();
        Ok(manifest)
    }

    /// After a process exit there was no seal. Trust complete s16 frames, not the initial
    /// manifest's zero counters. Never recover the verification phase or invent missing samples.
    pub fn recover(&self, manifest: &mut Manifest) -> Result<(), ScratchError> {
        if manifest.state != DraftState::Recording || !valid_id(&manifest.id) {
            return Err(ScratchError::Invalid);
        }
        check_dir(&self.root)?;
        check_dir(&self.root.join(&manifest.id))?;
        for track in &mut manifest.tracks {
            track.frames = match open_regular(&self.track_path(&manifest.id, track.source)) {
                Ok(file) => (file.metadata()?.len() / 2).min(MAX_READ_FRAMES),
                Err(ScratchError::Missing) => 0,
                Err(error) => return Err(error),
            };
        }
        manifest.align();
        manifest.state = DraftState::Interrupted;
        manifest.stop_reason = Some(meetings::ErrorCode::Shutdown.code().into());
        manifest.ended_at_ms = manifest.started_at_ms.saturating_add(
            i64::try_from(meetings::ms_at_frame(manifest.duration_frames())).unwrap_or(0),
        );
        self.write_manifest(manifest)
    }

    /// The path of one track's file. The caller creates it through the track adapter.
    pub fn track_path(&self, id: &str, source: Source) -> PathBuf {
        self.root.join(id).join(source.file_name())
    }

    /// Every draft whose manifest is readable, newest first.
    pub fn drafts(&self) -> Vec<Manifest> {
        if check_dir(&self.root).is_err() {
            return Vec::new();
        }
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_id(&name) {
                continue;
            }
            if let Ok(manifest) = self.read(&name) {
                out.push(manifest);
            }
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.started_at_ms));
        out
    }

    /// Bytes the whole meetings folder holds, bookkeeping included.
    pub fn usage_bytes(&self) -> u64 {
        usage_of(&self.root, 0)
    }

    /// Removes one draft. Idempotent: a folder that is already gone is success.
    pub fn delete(&self, id: &str) -> Result<(), ScratchError> {
        if !valid_id(id) {
            return Err(ScratchError::Invalid);
        }
        match check_dir(&self.root) {
            Err(ScratchError::Missing) => return Ok(()),
            other => other?,
        }
        let dir = self.root.join(id);
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(ScratchError::Invalid);
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(ScratchError::Io(error.to_string())),
        }
        fs::remove_dir_all(&dir)?;
        Ok(())
    }

    /// Removes drafts older than `retention_ms` that are not in `keep`, and every folder without
    /// a readable manifest. Returns the ids it removed.
    pub fn cleanup(&self, now_ms: i64, retention_ms: u64) -> Vec<String> {
        if check_dir(&self.root).is_err() {
            return Vec::new();
        }
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut removed = Vec::new();
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_id(&name) {
                continue;
            }
            let keep = match self.read(&name) {
                Ok(manifest) => {
                    now_ms.saturating_sub(manifest.ended_at_ms)
                        <= i64::try_from(retention_ms).unwrap_or(i64::MAX)
                }
                // Unreadable manifest: a folder this app cannot account for is debris.
                Err(_) => false,
            };
            if !keep && self.delete(&name).is_ok() {
                removed.push(name);
            }
        }
        removed
    }

    /// Whether one of the draft's tracks still holds frames.
    pub fn audio_present(&self, id: &str) -> bool {
        match self.read(id) {
            Ok(_) => Source::ALL
                .iter()
                .any(|source| file_frames(&self.track_path(id, *source)) > 0),
            Err(_) => false,
        }
    }

    /// Reads `[from, to)` frames of one track as f32. The range is clamped to the file and to
    /// [`MAX_READ_FRAMES`], and a short file returns what it has.
    pub fn read_frames(
        &self,
        id: &str,
        source: Source,
        from: u64,
        to: u64,
    ) -> Result<Vec<f32>, ScratchError> {
        if !valid_id(id) {
            return Err(ScratchError::Invalid);
        }
        let path = self.track_path(id, source);
        check_dir(&self.root)?;
        check_dir(&self.root.join(id))?;
        let mut file = open_regular(&path)?;
        let bytes = file.metadata()?.len();
        let frames = bytes / 2;
        let from = from.min(frames);
        let to = to.min(frames).min(from.saturating_add(MAX_READ_FRAMES));
        let count = to.saturating_sub(from);
        if count == 0 {
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start(from.saturating_mul(2)))?;
        let mut raw = vec![0_u8; usize::try_from(count).unwrap_or(0) * 2];
        file.read_exact(&mut raw)?;
        Ok(raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| f32::from(i16::from_le_bytes(*pair)) / 32768.0)
            .collect())
    }
}

/// A folder name this app wrote: a UUID, nothing else (no separators, no `..`).
fn valid_id(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok() && id.len() == 36
}

fn map_missing(error: std::io::Error) -> ScratchError {
    if error.kind() == std::io::ErrorKind::NotFound {
        ScratchError::Missing
    } else {
        error.into()
    }
}

fn check_dir(path: &Path) -> Result<(), ScratchError> {
    if !fs::symlink_metadata(path).map_err(map_missing)?.is_dir() {
        return Err(ScratchError::Invalid);
    }
    Ok(())
}

fn open_regular(path: &Path) -> Result<fs::File, ScratchError> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(map_missing)?;
    if !file.metadata()?.is_file() {
        return Err(ScratchError::Invalid);
    }
    Ok(file)
}

/// Complete s16 frames of a regular file, or 0 when unavailable.
fn file_frames(path: &Path) -> u64 {
    open_regular(path)
        .ok()
        .and_then(|f| f.metadata().ok())
        .map(|meta| meta.len() / 2)
        .unwrap_or(0)
}

/// Bytes under `path`, following no symlink out of the tree, with a depth bound.
fn usage_of(path: &Path, depth: u32) -> u64 {
    if depth > 3 {
        return 0;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0_u64;
    for entry in entries.flatten() {
        total = total.saturating_add(usage_of(&entry.path(), depth + 1));
    }
    total
}

/// UTC epoch milliseconds, from the wall clock (metadata only; the capture uses the monotonic one).
pub fn wall_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("murmur-scratch-{name}-{unique}"));
        std::fs::create_dir_all(&dir).expect("the temp root is created");
        dir
    }

    fn draft(scratch: &Scratch) -> Manifest {
        let manifest = Manifest::new(
            uuid::Uuid::new_v4().to_string(),
            wall_now_ms(),
            Language::Ja,
            "test-model".to_owned(),
        );
        scratch.create(&manifest).expect("the draft is created");
        manifest
    }

    #[test]
    fn a_draft_round_trips_and_its_folder_is_private() {
        let root = temp_root("round-trip");
        let scratch = Scratch::new(root.join("meetings"));
        let mut manifest = draft(&scratch);
        manifest.set_track(TrackInfo {
            source: Source::Microphone,
            frames: 16_000,
            trim_frames: 160,
            first_host_ns: 1,
            last_host_ns: 2,
            drift_ms: -3,
            gaps: Vec::new(),
        });
        manifest.state = DraftState::Sealed;
        scratch
            .write_manifest(&manifest)
            .expect("the manifest writes");
        let read = scratch.read(&manifest.id).expect("the manifest reads");
        assert_eq!(read, manifest);
        assert_eq!(
            read.duration_frames(),
            15_840,
            "the longer track sets the timeline"
        );
        assert_eq!(read.track(Source::Microphone).usable_frames(), 15_840);
        let mode = fs::metadata(root.join("meetings").join(&manifest.id))
            .expect("the folder exists")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn only_a_uuid_names_a_folder() {
        let root = temp_root("ids");
        let scratch = Scratch::new(root.join("meetings"));
        assert!(scratch.read("../etc").is_err());
        assert!(scratch.read("ABCDEF").is_err());
        assert!(scratch.delete("..").is_err());
        let id = uuid::Uuid::new_v4().to_string();
        assert!(scratch.read(&id).is_err(), "a missing draft is an error");
        assert_eq!(
            scratch.delete(&id).ok(),
            Some(()),
            "deleting what is gone is success"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_symlinked_draft_is_refused() {
        let root = temp_root("symlink");
        let scratch = Scratch::new(root.join("meetings"));
        std::fs::create_dir_all(scratch.root()).expect("the root exists");
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).expect("the outside folder exists");
        let id = uuid::Uuid::new_v4().to_string();
        std::os::unix::fs::symlink(&outside, scratch.root().join(&id)).expect("the link is made");
        assert!(matches!(scratch.read(&id), Err(ScratchError::Invalid)));
        assert!(matches!(scratch.delete(&id), Err(ScratchError::Invalid)));
        assert!(outside.exists(), "nothing outside the root is touched");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn frames_read_back_at_the_requested_offset_and_bounded() {
        let root = temp_root("frames");
        let scratch = Scratch::new(root.join("meetings"));
        let manifest = draft(&scratch);
        let path = scratch.track_path(&manifest.id, Source::MacAudio);
        let mut bytes = Vec::new();
        for sample in 0..100_i16 {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        fs::write(&path, &bytes).expect("the track file is written");
        let read = scratch
            .read_frames(&manifest.id, Source::MacAudio, 10, 20)
            .expect("the range reads");
        assert_eq!(read.len(), 10);
        assert!((read[0] - 10.0 / 32768.0).abs() < 1e-6);
        // Past the end clamps; a reversed range reads nothing.
        assert_eq!(
            scratch
                .read_frames(&manifest.id, Source::MacAudio, 95, 200)
                .expect("the tail reads")
                .len(),
            5
        );
        assert!(
            scratch
                .read_frames(&manifest.id, Source::MacAudio, 20, 10)
                .expect("a reversed range reads nothing")
                .is_empty()
        );
        assert!(scratch.audio_present(&manifest.id));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cleanup_removes_expired_and_unreadable_drafts_only() {
        let root = temp_root("cleanup");
        let scratch = Scratch::new(root.join("meetings"));
        let mut old = draft(&scratch);
        old.ended_at_ms = 1_000;
        scratch
            .write_manifest(&old)
            .expect("the old manifest writes");
        let fresh = draft(&scratch);
        // A folder without a manifest is debris.
        let debris = uuid::Uuid::new_v4().to_string();
        fs::create_dir_all(scratch.root().join(&debris)).expect("the debris folder exists");
        let now = wall_now_ms();
        let removed = scratch.cleanup(now, murmur_core::meetings::AUDIO_RETENTION_MS);
        assert!(removed.contains(&old.id));
        assert!(removed.contains(&debris));
        assert!(!removed.contains(&fresh.id));
        assert!(scratch.read(&fresh.id).is_ok());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn usage_counts_every_file_and_ignores_links_out() {
        let root = temp_root("usage");
        let scratch = Scratch::new(root.join("meetings"));
        let manifest = draft(&scratch);
        let path = scratch.track_path(&manifest.id, Source::Microphone);
        fs::write(&path, vec![0_u8; 4_000]).expect("the track file is written");
        let usage = scratch.usage_bytes();
        assert!(usage >= 4_000, "{usage}");
        assert!(usage < 100_000, "{usage}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_manifest_with_a_future_schema_is_refused() {
        let root = temp_root("schema");
        let scratch = Scratch::new(root.join("meetings"));
        let mut manifest = draft(&scratch);
        manifest.schema_version = SCHEMA_VERSION + 1;
        let body = serde_json::to_vec(&manifest).expect("the manifest serializes");
        fs::write(
            scratch.root().join(&manifest.id).join("manifest.json"),
            body,
        )
        .expect("the manifest is written");
        assert!(matches!(
            scratch.read(&manifest.id),
            Err(ScratchError::Manifest)
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn recovery_rejects_substituted_audio_and_foreign_manifest_ids() {
        use std::os::unix::fs::symlink;
        let root = temp_root("foreign");
        let scratch = Scratch::new(root.join("meetings"));
        let mut a = draft(&scratch);
        let b = draft(&scratch);
        let foreign = root.join("foreign.pcm");
        fs::write(&foreign, [1_u8, 2]).unwrap();
        symlink(&foreign, scratch.track_path(&a.id, Source::Microphone)).unwrap();
        assert!(!scratch.audio_present(&a.id));
        assert!(
            scratch
                .read_frames(&a.id, Source::Microphone, 0, 1)
                .is_err()
        );
        assert!(scratch.recover(&mut a).is_err());
        fs::copy(
            scratch.root().join(&b.id).join("manifest.json"),
            scratch.root().join(&a.id).join("manifest.json"),
        )
        .unwrap();
        assert!(scratch.read(&a.id).is_err());
        let outside = root.join("outside");
        symlink(scratch.root(), &outside).unwrap();
        assert!(Scratch::new(outside).delete(&b.id).is_err());
        assert!(scratch.read(&b.id).is_ok());
        let _ = fs::remove_dir_all(&root);
    }
}
