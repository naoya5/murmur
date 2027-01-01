//! Meeting scratch: one draft's private folder, its versioned manifest and its cleanup.
//!
//! Layout, under `<app data dir>/meetings/`:
//!
//! ```text
//! <uuid>/microphone.pcm   raw 16 kHz mono s16le, the frames that were captured
//! <uuid>/mac_audio.pcm    the same for the Mac's playback
//! <uuid>/microphone.1.pcm additional durable source segment (when present)
//! <uuid>/manifest.json    versioned segment metadata, fixed host origin, gaps, stop reason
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
use murmur_core::meetings::{self, Source, Warning};
use serde::{Deserialize, Serialize};

/// Maximum number of user-placed bookmarks in one capture.
pub const MAX_MARKERS: usize = 32;

/// Longest manifest this app writes or reads: a malformed or hostile file is refused, not parsed.
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
/// Longest a single read of stored frames may be (an hour of one track, clamped by the caller).
const MAX_READ_FRAMES: u64 = 60 * 60 * 16_000;
/// Scratch file schemas, independent of the SQLite/CLI record schema. Ordinary
/// captures retain v1 (additive fields old readers ignore); only resumed files
/// need v2, which prevents old readers from treating them as contiguous PCM.
const SCRATCH_SINGLE_SCHEMA_VERSION: u32 = 1;
pub(crate) const SCRATCH_SEGMENT_SCHEMA_VERSION: u32 = 2;
const MAX_LATER_SEGMENTS_PER_SOURCE: u16 = 32;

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
    #[error("the meeting uses a newer scratch schema")]
    UnsupportedVersion,
    #[error("the stored manifest exceeds this reader's size cap")]
    ManifestTooLarge,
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
    /// For finalized counts these are relative to the segment after trim.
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

/// The first file of each source is implicit segment zero for backward compatibility.
/// Later files use consecutive, bounded indices. Offsets live on the shared session
/// timeline, never on a concatenated sample clock. Their durable frame counts authorize
/// exactly the recorded prefix; extra bytes after a crash are not admitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SegmentInfo {
    pub(crate) index: u16,
    pub(crate) offset_frames: u64,
    pub(crate) track: TrackInfo,
}

impl SegmentInfo {
    pub(crate) fn end_frame(&self) -> u64 {
        self.offset_frames
            .saturating_add(self.track.usable_frames())
    }

    pub(crate) fn session_frame(&self, disk_frame: u64) -> u64 {
        self.offset_frames
            .saturating_add(disk_frame.saturating_sub(self.track.trim_frames))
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
    /// The later initial callback, fixed for every segment and bookmark.
    /// Zero for legacy or not-yet-checkpointed captures.
    #[serde(default, skip_serializing_if = "is_zero")]
    audio_origin_ns: u64,
    /// A true entry means the initial file's stored count is final; recovery must
    /// not reinterpret bytes appended beyond that admitted prefix.
    #[serde(default, skip_serializing_if = "neither_final")]
    initial_counts_final: [bool; 2],
    /// Optional additional files: the existing per-source tracks remain segment zero.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) later_segments: Vec<SegmentInfo>,
    /// Durable intent for a replacement microphone file. It is not admitted audio
    /// until its first callback clock and a complete frame count are checkpointed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reserved_mic_index: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reserved_mac_index: Option<u16>,
    /// User-placed bookmarks on the same host clock as the two tracks. No text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    marker_host_ns: Vec<u64>,
}

impl Manifest {
    pub fn new(id: String, started_at_ms: i64, language: Language, model_id: String) -> Manifest {
        Manifest {
            schema_version: SCRATCH_SINGLE_SCHEMA_VERSION,
            id,
            started_at_ms,
            ended_at_ms: started_at_ms,
            language,
            model_id,
            state: DraftState::Recording,
            stop_reason: None,
            warnings: Vec::new(),
            tracks: Source::ALL.iter().map(|s| TrackInfo::empty(*s)).collect(),
            audio_origin_ns: 0,
            initial_counts_final: [false; 2],
            later_segments: Vec::new(),
            reserved_mic_index: None,
            reserved_mac_index: None,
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
        if self.audio_origin_ns != 0 {
            return self.audio_origin_ns;
        }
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

    /// Persist the original shared clock as soon as both sources have delivered.
    /// A subsequent segment or later seal must not move this established origin.
    pub(crate) fn checkpoint_origin(&mut self) -> bool {
        if self.audio_origin_ns == 0
            && Source::ALL.iter().all(|source| {
                self.tracks
                    .iter()
                    .any(|track| track.source == *source && track.first_host_ns != 0)
            })
        {
            self.audio_origin_ns = self.audio_origin();
            return true;
        }
        false
    }

    /// Segment zero keeps its historical trim rule. A one-source capture may
    /// finalize the origin at seal/recovery if the second never delivered.
    pub fn align(&mut self) {
        let origin = self.audio_origin();
        self.audio_origin_ns = origin;
        for track in &mut self.tracks {
            if track.first_host_ns > 0 {
                track.trim_frames =
                    meetings::frame_at(origin.saturating_sub(track.first_host_ns) / 1_000_000)
                        .min(track.frames);
            }
        }
    }

    pub(crate) fn finalize_initial_count(&mut self, source: Source) {
        self.initial_counts_final[usize::from(source.order())] = true;
    }

    fn initial_segment(&self, source: Source) -> SegmentInfo {
        let track = self.track(source);
        let offset_frames =
            meetings::frame_at(track.first_host_ns.saturating_sub(self.audio_origin()) / 1_000_000);
        SegmentInfo {
            index: 0,
            offset_frames,
            track,
        }
    }

    /// All files for a source, in capture order. Never synthesize a file for a
    /// missing interval or concatenate samples across two file boundaries.
    pub(crate) fn segments(&self, source: Source) -> impl Iterator<Item = SegmentInfo> + '_ {
        std::iter::once(self.initial_segment(source)).chain(
            self.later_segments
                .iter()
                .filter(move |segment| segment.track.source == source)
                .cloned(),
        )
    }

    pub(crate) fn origin_ns(&self) -> u64 {
        self.audio_origin_ns
    }

    pub(crate) fn initial_count_final(&self, source: Source) -> bool {
        self.initial_counts_final[usize::from(source.order())]
    }

    fn reservation(&self, source: Source) -> Option<u16> {
        match source {
            Source::Microphone => self.reserved_mic_index,
            Source::MacAudio => self.reserved_mac_index,
        }
    }

    fn set_reservation(&mut self, source: Source, index: Option<u16>) {
        match source {
            Source::Microphone => self.reserved_mic_index = index,
            Source::MacAudio => self.reserved_mac_index = index,
        }
    }

    fn can_reserve(&self, source: Source) -> bool {
        self.state == DraftState::Recording
            && self.audio_origin_ns != 0
            && self.initial_count_final(source)
            && self.reservation(source).is_none()
            && self
                .later_segments
                .iter()
                .filter(|s| s.track.source == source)
                .count()
                < usize::from(MAX_LATER_SEGMENTS_PER_SOURCE)
    }

    pub(crate) fn can_reserve_mic(&self) -> bool {
        self.can_reserve(Source::Microphone)
    }

    fn reserve_segment(&mut self, source: Source) -> Option<u16> {
        if !self.can_reserve(source) {
            return None;
        }
        let index = self
            .later_segments
            .iter()
            .filter(|s| s.track.source == source)
            .map(|s| s.index)
            .max()
            .unwrap_or(0)
            + 1;
        self.schema_version = SCRATCH_SEGMENT_SCHEMA_VERSION;
        self.set_reservation(source, Some(index));
        Some(index)
    }

    pub(crate) fn reserve_mic_segment(&mut self) -> Option<u16> {
        self.reserve_segment(Source::Microphone)
    }

    pub(crate) fn has_pair_capacity(&self) -> bool {
        Source::ALL.iter().all(|source| {
            self.reservation(*source).is_none()
                && self
                    .later_segments
                    .iter()
                    .filter(|s| s.track.source == *source)
                    .count()
                    < usize::from(MAX_LATER_SEGMENTS_PER_SOURCE)
        })
    }

    pub(crate) fn can_reserve_pair(&self) -> bool {
        Source::ALL.iter().all(|source| self.can_reserve(*source))
    }

    pub(crate) fn reserve_pair(&mut self) -> Option<[u16; 2]> {
        let mut candidate = self.clone();
        let mic = candidate.reserve_segment(Source::Microphone)?;
        let mac = candidate.reserve_segment(Source::MacAudio)?;
        *self = candidate;
        Some([mic, mac])
    }

    /// A cancelled handoff has no admitted samples. Leave independent playback metadata alone.
    pub(crate) fn discard_unused_mic(&mut self, index: u16) -> Result<(), meetings::ErrorCode> {
        if self.reserved_mic_index != Some(index) {
            return Err(meetings::ErrorCode::Storage);
        }
        self.reserved_mic_index = None;
        if self.reserved_mac_index.is_none() && self.later_segments.is_empty() {
            self.schema_version = SCRATCH_SINGLE_SCHEMA_VERSION;
        }
        Ok(())
    }

    pub(crate) fn clear_mic_reservation(&mut self) {
        self.reserved_mic_index = None;
        self.reserved_mac_index = None;
        if self.later_segments.is_empty() {
            self.schema_version = SCRATCH_SINGLE_SCHEMA_VERSION;
        }
    }

    /// Add/update only the reserved/current last microphone segment. The offset
    /// remains tied to its first accepted callback, never to appended file bytes.
    /// Validate transactionally before replacing admitted metadata.
    pub(crate) fn checkpoint_mic_segment(&mut self, index: u16, track: TrackInfo) -> bool {
        track.source == Source::Microphone && self.checkpoint_segment(index, track)
    }

    pub(crate) fn checkpoint_segment(&mut self, index: u16, mut track: TrackInfo) -> bool {
        let source = track.source;
        if track.first_host_ns < self.audio_origin_ns
            || self.audio_origin_ns == 0
            || track.frames == 0
            || index == 0
        {
            return false;
        }
        let offset_frames =
            meetings::frame_at((track.first_host_ns - self.audio_origin_ns) / 1_000_000);
        let limit = MAX_READ_FRAMES.saturating_sub(offset_frames);
        track.frames = track.frames.min(limit);
        if track.frames == 0 {
            return false;
        }
        track.trim_frames = 0;
        track.last_host_ns = track.last_host_ns.min(
            self.audio_origin_ns
                .saturating_add(meetings::MAX_CAPTURE_MS.saturating_mul(1_000_000)),
        );
        track.gaps.retain_mut(|(from, to)| {
            *to = (*to).min(track.frames);
            *from < *to
        });
        let mut candidate = self.clone();
        let entry = SegmentInfo {
            index,
            offset_frames,
            track,
        };
        if candidate.reservation(source) == Some(index) {
            candidate.later_segments.push(entry);
            candidate.set_reservation(source, None);
        } else if let Some(last) = candidate
            .later_segments
            .iter_mut()
            .rev()
            .find(|segment| segment.track.source == source)
        {
            if last.index != index
                || last.track.first_host_ns != entry.track.first_host_ns
                || entry.track.frames < last.track.frames
            {
                return false;
            }
            *last = entry;
        } else {
            return false;
        }
        if !candidate.valid_metadata() {
            return false;
        }
        *self = candidate;
        true
    }

    fn valid_metadata(&self) -> bool {
        self.schema_version <= SCRATCH_SEGMENT_SCHEMA_VERSION
            && self.tracks.len() == Source::ALL.len()
            && Source::ALL
                .iter()
                .all(|source| self.tracks.iter().any(|track| track.source == *source))
            && self.tracks.iter().all(|track| {
                track.trim_frames <= track.frames
                    && track.frames <= MAX_READ_FRAMES + meetings::frame_at(30_000)
            })
            && self.valid_segments()
    }

    /// Additional metadata is deliberately strict. No paths come from the manifest,
    /// no overlapping coordinates, and an uncheckpointed segment cannot be inferred
    /// from stray files. Legacy segment-zero metadata retains its old validation.
    fn valid_segments(&self) -> bool {
        if self.audio_origin_ns != 0 {
            let newest = self
                .tracks
                .iter()
                .map(|track| track.first_host_ns)
                .max()
                .unwrap_or(0);
            if newest > self.audio_origin_ns
                || (self.tracks.iter().all(|track| track.first_host_ns != 0)
                    && newest != self.audio_origin_ns)
            {
                return false;
            }
        }
        if self.audio_origin_ns != 0
            && self.tracks.iter().any(|track| {
                self.initial_counts_final[usize::from(track.source.order())]
                    && track.first_host_ns != 0
                    && track.trim_frames
                        != meetings::frame_at(
                            self.audio_origin_ns.saturating_sub(track.first_host_ns) / 1_000_000,
                        )
                        .min(track.frames)
            })
        {
            return false;
        }
        if Source::ALL.iter().any(|source| {
            self.reservation(*source).is_some_and(|index| {
                self.schema_version != SCRATCH_SEGMENT_SCHEMA_VERSION
                    || self.audio_origin_ns == 0
                    || !self.initial_count_final(*source)
                    || index
                        != self
                            .later_segments
                            .iter()
                            .filter(|s| s.track.source == *source)
                            .map(|s| s.index)
                            .max()
                            .unwrap_or(0)
                            .saturating_add(1)
                    || index == 0
                    || index > MAX_LATER_SEGMENTS_PER_SOURCE
            })
        }) {
            return false;
        }
        if self.later_segments.is_empty() {
            return true;
        }
        if self.schema_version != SCRATCH_SEGMENT_SCHEMA_VERSION
            || self.audio_origin_ns == 0
            || self.later_segments.len()
                > usize::from(MAX_LATER_SEGMENTS_PER_SOURCE) * Source::ALL.len()
        {
            return false;
        }
        for source in Source::ALL {
            let mut previous_end = self.initial_segment(source).end_frame();
            for (expected, segment) in (1_u16..).zip(
                self.later_segments
                    .iter()
                    .filter(|segment| segment.track.source == source),
            ) {
                let track = &segment.track;
                let offset = meetings::frame_at(
                    track.first_host_ns.saturating_sub(self.audio_origin_ns) / 1_000_000,
                );
                if !self.initial_counts_final[usize::from(source.order())]
                    || segment.index != expected
                    || segment.index > MAX_LATER_SEGMENTS_PER_SOURCE
                    || track.first_host_ns < self.audio_origin_ns
                    || track.last_host_ns < track.first_host_ns
                    || track.last_host_ns.saturating_sub(self.audio_origin_ns) / 1_000_000
                        > meetings::MAX_CAPTURE_MS
                    || track.trim_frames != 0
                    || segment.offset_frames != offset
                    || segment.offset_frames < previous_end
                    || segment
                        .offset_frames
                        .checked_add(track.frames)
                        .is_none_or(|end| end > MAX_READ_FRAMES)
                    || track
                        .gaps
                        .iter()
                        .any(|(from, to)| from >= to || *to > track.frames)
                    || track
                        .gaps
                        .windows(2)
                        .any(|ranges| ranges[1].0 < ranges[0].1)
                {
                    return false;
                }
                previous_end = segment.end_frame();
            }
        }
        true
    }

    /// The latest admitted sample on the absolute shared timeline. An intentional
    /// gap before a later segment extends time without inventing samples.
    pub fn duration_frames(&self) -> u64 {
        Source::ALL
            .iter()
            .flat_map(|source| self.segments(*source))
            .filter(|segment| segment.track.usable_frames() > 0)
            .map(|segment| segment.end_frame())
            .max()
            .unwrap_or(0)
    }

    /// Whether any sound was kept.
    pub fn usable(&self) -> bool {
        self.duration_frames() > 0
    }
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn neither_final(value: &[bool; 2]) -> bool {
    !value[0] && !value[1]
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

    /// A private anonymous PCM sink for one explicitly authorized file import.
    /// It is unlinked before any audio is written; crash, cancel and normal drop
    /// all release the bytes. The coordinator reserves the scratch budget and
    /// excludes overlapping capture/import before admission.
    #[cfg(target_os = "macos")]
    pub(crate) fn import_file(&self) -> Result<fs::File, ScratchError> {
        self.ensure_root()?;
        let path = self
            .root
            .join(format!("import-{}.pcm", uuid::Uuid::new_v4()));
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_CLOEXEC)
            .mode(0o600)
            .open(&path)?;
        // On unlink failure drop the empty file, never write named audio.
        fs::remove_file(&path)?;
        Ok(file)
    }

    /// Creates one draft's folder and writes its first manifest.
    pub fn create(&self, manifest: &Manifest) -> Result<(), ScratchError> {
        if !valid_id(&manifest.id) || !manifest.valid_metadata() {
            return Err(ScratchError::Invalid);
        }
        self.ensure_root()?;
        let dir = self.root.join(&manifest.id);
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        self.write_manifest(manifest)
    }

    /// Replaces the manifest atomically: a reader sees the old file or the new one, never half.
    pub fn write_manifest(&self, manifest: &Manifest) -> Result<(), ScratchError> {
        if !valid_id(&manifest.id) || !manifest.valid_metadata() {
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
        // The count authorizes audio after interruption. Sync the directory entry
        // as well as the contents before treating this checkpoint as durable.
        fs::File::open(&dir)?.sync_all()?;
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
            return Err(ScratchError::ManifestTooLarge);
        }
        let decoded = serde_json::from_slice::<Manifest>(&body);
        let mut manifest = match decoded {
            Ok(manifest) => manifest,
            Err(_) => {
                // A later schema may add a state our full decoder does not know.
                // Parse only the bounded envelope to distinguish it from corrupt
                // current metadata; never auto-delete its private audio.
                #[derive(Deserialize)]
                struct Header {
                    schema_version: u32,
                    id: String,
                }
                if serde_json::from_slice::<Header>(&body).is_ok_and(|header| {
                    header.id == id && header.schema_version > SCRATCH_SEGMENT_SCHEMA_VERSION
                }) {
                    return Err(ScratchError::UnsupportedVersion);
                }
                return Err(ScratchError::Manifest);
            }
        };
        if manifest.id == id && manifest.schema_version > SCRATCH_SEGMENT_SCHEMA_VERSION {
            return Err(ScratchError::UnsupportedVersion);
        }
        if manifest.id != id || !manifest.valid_metadata() {
            return Err(ScratchError::Manifest);
        }
        // Ignore excess numeric bookmark metadata rather than refusing otherwise usable audio.
        manifest.marker_host_ns.truncate(MAX_MARKERS);
        manifest.marker_host_ns.retain(|stamp| *stamp != 0);
        manifest.marker_host_ns.sort_unstable();
        manifest.marker_host_ns.dedup();
        Ok(manifest)
    }

    /// After a process exit, recover complete s16 frames from any still-running initial
    /// file as before; finalized files and later segments are capped to the durable admitted
    /// counts. Never recover the verification phase or invent missing samples.
    pub fn recover(&self, manifest: &mut Manifest) -> Result<(), ScratchError> {
        if manifest.state != DraftState::Recording
            || !valid_id(&manifest.id)
            || !manifest.valid_metadata()
        {
            return Err(ScratchError::Invalid);
        }
        check_dir(&self.root)?;
        check_dir(&self.root.join(&manifest.id))?;
        for track in &mut manifest.tracks {
            let actual = match open_regular(&self.track_path(&manifest.id, track.source)) {
                Ok(file) => (file.metadata()?.len() / 2).min(MAX_READ_FRAMES),
                Err(ScratchError::Missing) => 0,
                Err(error) => return Err(error),
            };
            if manifest.initial_counts_final[usize::from(track.source.order())] {
                let admitted = track.usable_frames();
                track.frames = track.frames.min(actual);
                track.trim_frames = track.trim_frames.min(track.frames);
                let recovered = track.usable_frames();
                if recovered < admitted {
                    manifest.warnings.push(Warning::Gap {
                        source: track.source,
                        from_ms: meetings::ms_at_frame(recovered),
                        to_ms: meetings::ms_at_frame(admitted),
                    });
                }
                track.gaps.retain_mut(|(from, to)| {
                    *to = (*to).min(recovered);
                    *from < *to
                });
            } else {
                // Legacy or still-running segment zero: recover complete frames as
                // before. Extra segments of this source require a finalized zero.
                track.frames = actual;
            }
        }
        manifest.align();
        manifest.initial_counts_final = [true; 2];
        for segment in &mut manifest.later_segments {
            let path = self.segment_path(&manifest.id, segment.track.source, segment.index)?;
            let actual = match open_regular(&path) {
                Ok(file) => file.metadata()?.len() / 2,
                Err(ScratchError::Missing) => 0,
                Err(error) => return Err(error),
            };
            // Only durable admitted metadata can authorize a resumed file's bytes.
            // Never infer an excluded interval, or a stray file, from length alone.
            let intended = segment.track.frames;
            segment.track.frames = actual.min(intended);
            if segment.track.frames < intended {
                manifest.warnings.push(Warning::Gap {
                    source: segment.track.source,
                    from_ms: meetings::ms_at_frame(segment.end_frame()),
                    to_ms: meetings::ms_at_frame(segment.offset_frames.saturating_add(intended)),
                });
            }
            segment.track.gaps.retain_mut(|(from, to)| {
                *to = (*to).min(segment.track.frames);
                *from < *to
            });
        }
        manifest.clear_mic_reservation();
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

    /// Additional names are derived entirely from the validated UUID, source and index.
    pub(crate) fn segment_path(
        &self,
        id: &str,
        source: Source,
        index: u16,
    ) -> Result<PathBuf, ScratchError> {
        if !valid_id(id) || index > MAX_LATER_SEGMENTS_PER_SOURCE {
            return Err(ScratchError::Invalid);
        }
        if index == 0 {
            return Ok(self.track_path(id, source));
        }
        let stem = match source {
            Source::Microphone => "microphone",
            Source::MacAudio => "mac_audio",
        };
        Ok(self.root.join(id).join(format!("{stem}.{index}.pcm")))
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

    /// Removes expired known drafts and corrupt debris. Unsupported or oversized
    /// metadata cannot establish age/ownership of the files; leave it for a compatible
    /// reader or explicit removal rather than destroying private recovery audio.
    /// Returns the ids it removed.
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
                Err(
                    error @ (ScratchError::UnsupportedVersion | ScratchError::ManifestTooLarge),
                ) => {
                    tracing::warn!(%error, "preserving meeting scratch that this reader cannot recover");
                    true
                }
                // Invalid known metadata or missing manifest: debris, as before.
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
            Ok(manifest) => Source::ALL.iter().any(|source| {
                manifest.segments(*source).any(|segment| {
                    self.segment_path(id, *source, segment.index)
                        .is_ok_and(|path| {
                            let actual = file_frames(&path);
                            if segment.index == 0
                                && !manifest.initial_counts_final[usize::from(source.order())]
                            {
                                actual > 0
                            } else {
                                actual.min(segment.track.frames) > 0
                            }
                        })
                })
            }),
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
        self.read_file_frames(id, source, 0, from, to)
    }

    /// Read a bounded sealed segment. The durable count is authoritative even if the
    /// underlying file has uncheckpointed trailing bytes. Calls cannot span segments.
    pub(crate) fn read_segment_frames(
        &self,
        id: &str,
        segment: &SegmentInfo,
        from: u64,
        to: u64,
    ) -> Result<Vec<f32>, ScratchError> {
        let from = from
            .max(segment.track.trim_frames)
            .min(segment.track.frames);
        let to = to.min(segment.track.frames);
        let pcm = self.read_file_frames(id, segment.track.source, segment.index, from, to)?;
        // Unlike the live tail reader, a durable sealed count must exist on disk.
        // Do not finish a successful transcript after silently losing a suffix.
        if pcm.len() as u64 != to.saturating_sub(from) {
            return Err(ScratchError::Invalid);
        }
        Ok(pcm)
    }

    fn read_file_frames(
        &self,
        id: &str,
        source: Source,
        index: u16,
        from: u64,
        to: u64,
    ) -> Result<Vec<f32>, ScratchError> {
        let path = self.segment_path(id, source, index)?;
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
    fn ordinary_capture_checkpoint_still_decodes_as_v1_for_older_readers() {
        #[derive(Deserialize)]
        struct V1View {
            schema_version: u32,
            tracks: Vec<TrackInfo>,
            state: DraftState,
        }
        let root = temp_root("v1-compatible");
        let scratch = Scratch::new(root.join("meetings"));
        let mut manifest = draft(&scratch);
        manifest.tracks[0].first_host_ns = 1_000_000_000;
        manifest.tracks[1].first_host_ns = 1_100_000_000;
        assert!(manifest.checkpoint_origin());
        scratch.write_manifest(&manifest).unwrap();
        let path = scratch.root().join(&manifest.id).join("manifest.json");
        let old_view: V1View = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(old_view.schema_version, 1);
        assert_eq!(old_view.state, DraftState::Recording);
        assert_eq!(old_view.tracks, manifest.tracks);
        fs::write(
            scratch.track_path(&manifest.id, Source::Microphone),
            vec![0_u8; 6_400],
        )
        .unwrap();
        fs::write(
            scratch.track_path(&manifest.id, Source::MacAudio),
            vec![0_u8; 3_200],
        )
        .unwrap();
        scratch.recover(&mut manifest).unwrap();
        let old_view: V1View = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(old_view.schema_version, 1);
        assert_eq!(old_view.state, DraftState::Interrupted);
        assert_eq!(old_view.tracks, manifest.tracks);
        assert_eq!(old_view.tracks[0].trim_frames, 1_600);
        assert_eq!(manifest.duration_frames(), 1_600);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_manifest_recovers_without_new_fields_and_preserves_origin() {
        let root = temp_root("legacy-segment-zero");
        let scratch = Scratch::new(root.join("meetings"));
        let mut manifest = draft(&scratch);
        manifest.schema_version = 1;
        manifest.tracks[0].first_host_ns = 1_000_000_000;
        manifest.tracks[1].first_host_ns = 1_100_000_000;
        assert!(manifest.mark(1_400_000_000));
        scratch.write_manifest(&manifest).unwrap();
        let body =
            fs::read_to_string(scratch.root().join(&manifest.id).join("manifest.json")).unwrap();
        assert!(!body.contains("audio_origin_ns"));
        assert!(!body.contains("later_segments"));
        assert!(!body.contains("initial_counts_final"));
        fs::write(
            scratch.track_path(&manifest.id, Source::Microphone),
            vec![0_u8; 6_400],
        )
        .unwrap();
        fs::write(
            scratch.track_path(&manifest.id, Source::MacAudio),
            vec![0_u8; 3_200],
        )
        .unwrap();
        let mut recovered = scratch.read(&manifest.id).unwrap();
        scratch.recover(&mut recovered).unwrap();
        assert_eq!(recovered.state, DraftState::Interrupted);
        assert_eq!(recovered.schema_version, SCRATCH_SINGLE_SCHEMA_VERSION);
        assert_eq!(recovered.track(Source::Microphone).trim_frames, 1_600);
        assert_eq!(recovered.duration_frames(), 1_600);
        assert_eq!(recovered.marker_offsets_ms(), [300]);
        assert_eq!(recovered.segments(Source::Microphone).count(), 1);
        assert_eq!(scratch.read(&manifest.id).unwrap(), recovered);
        let _ = fs::remove_dir_all(root);
    }

    fn later_manifest(scratch: &Scratch) -> Manifest {
        let mut manifest = draft(scratch);
        manifest.set_track(TrackInfo {
            source: Source::Microphone,
            frames: 160,
            trim_frames: 0,
            first_host_ns: 1_000_000_000,
            last_host_ns: 1_010_000_000,
            drift_ms: 0,
            gaps: Vec::new(),
        });
        manifest.set_track(TrackInfo {
            source: Source::MacAudio,
            frames: 160,
            trim_frames: 0,
            first_host_ns: 1_000_000_000,
            last_host_ns: 1_010_000_000,
            drift_ms: 0,
            gaps: Vec::new(),
        });
        assert!(manifest.checkpoint_origin());
        manifest.finalize_initial_count(Source::Microphone);
        manifest.schema_version = SCRATCH_SEGMENT_SCHEMA_VERSION;
        manifest.later_segments.push(SegmentInfo {
            index: 1,
            offset_frames: 32_000,
            track: TrackInfo {
                source: Source::Microphone,
                frames: 160,
                trim_frames: 0,
                first_host_ns: 3_000_000_000,
                last_host_ns: 3_010_000_000,
                drift_ms: 0,
                gaps: vec![(40, 160)],
            },
        });
        scratch.write_manifest(&manifest).unwrap();
        manifest
    }

    #[test]
    fn a_reserved_but_unadmitted_mic_file_is_not_recovered_as_speech() {
        let root = temp_root("reservation-crash");
        let scratch = Scratch::new(root.join("meetings"));
        let mut manifest = draft(&scratch);
        for source in Source::ALL {
            let mut track = TrackInfo::empty(source);
            track.first_host_ns = 1_000_000_000;
            manifest.set_track(track);
        }
        assert!(manifest.checkpoint_origin());
        let mut mic = manifest.track(Source::Microphone);
        mic.frames = 160;
        mic.last_host_ns = 1_010_000_000;
        manifest.set_track(mic);
        manifest.finalize_initial_count(Source::Microphone);
        let index = manifest.reserve_mic_segment().unwrap();
        assert_eq!(index, 1);
        scratch.write_manifest(&manifest).unwrap();
        fs::write(
            scratch.track_path(&manifest.id, Source::Microphone),
            vec![0_u8; 320],
        )
        .unwrap();
        fs::write(
            scratch
                .segment_path(&manifest.id, Source::Microphone, index)
                .unwrap(),
            vec![0xff_u8; 32_000],
        )
        .unwrap();
        let pending_path = scratch
            .segment_path(&manifest.id, Source::Microphone, index)
            .unwrap();
        assert!(
            crate::adapters::track::Track::open(pending_path.clone(), 16_000, 1, Box::new(|_| {}))
                .is_err()
        );
        assert_eq!(fs::read(pending_path).unwrap(), vec![0xff_u8; 32_000]);
        let mut recovered = scratch.read(&manifest.id).unwrap();
        scratch.recover(&mut recovered).unwrap();
        assert_eq!(recovered.state, DraftState::Interrupted);
        assert!(recovered.later_segments.is_empty());
        assert!(!recovered.can_reserve_mic());
        assert_eq!(recovered.duration_frames(), 160);
        assert_eq!(recovered.segments(Source::Microphone).count(), 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn resumed_recovery_only_admits_checkpointed_bytes_and_keeps_absolute_offsets() {
        let root = temp_root("resume-crash");
        let scratch = Scratch::new(root.join("meetings"));
        let mut manifest = later_manifest(&scratch);
        let first = scratch.track_path(&manifest.id, Source::Microphone);
        let resumed = scratch
            .segment_path(&manifest.id, Source::Microphone, 1)
            .unwrap();
        // Bytes beyond the durable initial count are not admitted; the later file
        // contains an odd/truncated tail. A stray unlisted file is never read.
        fs::write(first, vec![0_u8; 640]).unwrap();
        fs::write(&resumed, vec![0_u8; 161]).unwrap();
        let mut lower = manifest.later_segments[0].track.clone();
        lower.frames = 80;
        lower.gaps.clear();
        assert!(!manifest.checkpoint_mic_segment(1, lower));
        assert_eq!(manifest.later_segments[0].track.frames, 160);
        assert!(
            scratch
                .read_segment_frames(&manifest.id, &manifest.later_segments[0], 0, 160)
                .is_err()
        );
        fs::write(
            scratch
                .segment_path(&manifest.id, Source::Microphone, 2)
                .unwrap(),
            vec![0xff_u8; 1000],
        )
        .unwrap();
        scratch.recover(&mut manifest).unwrap();
        let saved = scratch.read(&manifest.id).unwrap();
        assert_eq!(saved.track(Source::Microphone).frames, 160);
        assert_eq!(saved.later_segments[0].track.frames, 80);
        assert_eq!(saved.later_segments[0].track.gaps, [(40, 80)]);
        assert_eq!(saved.duration_frames(), 32_080);
        assert!(saved.warnings.contains(&Warning::Gap {
            source: Source::Microphone,
            from_ms: 2_005,
            to_ms: 2_010,
        }));
        assert_eq!(saved.segments(Source::Microphone).count(), 2);
        assert!(scratch.audio_present(&manifest.id));
        assert_eq!(
            scratch
                .read_segment_frames(&manifest.id, &saved.later_segments[0], 0, 999)
                .unwrap()
                .len(),
            80
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn malformed_or_overlapping_segments_are_rejected_on_write_and_read() {
        let root = temp_root("bad-segments");
        let scratch = Scratch::new(root.join("meetings"));
        let manifest = later_manifest(&scratch);
        let mut bad = Vec::new();
        let mut duplicate = manifest.clone();
        duplicate
            .later_segments
            .push(duplicate.later_segments[0].clone());
        bad.push(duplicate);
        let mut overlap = manifest.clone();
        overlap.later_segments[0].offset_frames = 80;
        overlap.later_segments[0].track.first_host_ns = 1_005_000_000;
        bad.push(overlap);
        let mut forged_offset = manifest.clone();
        forged_offset.later_segments[0].offset_frames += 160;
        bad.push(forged_offset);
        let mut over_cap = manifest.clone();
        over_cap.later_segments[0].track.frames = u64::MAX;
        bad.push(over_cap);
        let mut unfinalized = manifest.clone();
        unfinalized.initial_counts_final[0] = false;
        bad.push(unfinalized);
        let mut bad_gap = manifest.clone();
        bad_gap.later_segments[0].track.gaps = vec![(0, 161)];
        bad.push(bad_gap);
        let mut bad_index = manifest.clone();
        bad_index.later_segments[0].index = 2;
        bad.push(bad_index);
        let mut bad_origin = manifest.clone();
        bad_origin.audio_origin_ns = 1;
        bad.push(bad_origin);
        let mut bad_trim = manifest.clone();
        bad_trim.tracks[0].trim_frames = 80;
        bad.push(bad_trim);
        let mut legacy_with_segments = manifest.clone();
        legacy_with_segments.schema_version = 1;
        bad.push(legacy_with_segments);
        for invalid in bad {
            assert!(scratch.write_manifest(&invalid).is_err());
            fs::write(
                scratch.root().join(&manifest.id).join("manifest.json"),
                serde_json::to_vec(&invalid).unwrap(),
            )
            .unwrap();
            assert!(matches!(
                scratch.read(&manifest.id),
                Err(ScratchError::Manifest)
            ));
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn later_segment_symlink_and_unlisted_audio_are_not_admitted() {
        let root = temp_root("later-segment-symlink");
        let scratch = Scratch::new(root.join("meetings"));
        let mut manifest = later_manifest(&scratch);
        let outside = root.join("different.pcm");
        fs::write(&outside, [1_u8, 2]).unwrap();
        let path = scratch
            .segment_path(&manifest.id, Source::Microphone, 1)
            .unwrap();
        std::os::unix::fs::symlink(&outside, path).unwrap();
        fs::write(
            scratch
                .segment_path(&manifest.id, Source::Microphone, 2)
                .unwrap(),
            [1_u8, 2],
        )
        .unwrap();
        assert!(!scratch.audio_present(&manifest.id));
        assert!(
            scratch
                .read_segment_frames(&manifest.id, &manifest.later_segments[0], 0, 1)
                .is_err()
        );
        assert!(scratch.recover(&mut manifest).is_err());
        assert!(
            scratch
                .segment_path(&manifest.id, Source::Microphone, u16::MAX)
                .is_err()
        );
        assert!(
            scratch
                .segment_path("../outside", Source::Microphone, 1)
                .is_err()
        );
        let _ = fs::remove_dir_all(root);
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
        manifest.schema_version = SCRATCH_SEGMENT_SCHEMA_VERSION + 1;
        let body = serde_json::to_vec(&manifest).expect("the manifest serializes");
        fs::write(
            scratch.root().join(&manifest.id).join("manifest.json"),
            body,
        )
        .expect("the manifest is written");
        assert!(matches!(
            scratch.read(&manifest.id),
            Err(ScratchError::UnsupportedVersion)
        ));
        assert!(!scratch.cleanup(wall_now_ms(), 0).contains(&manifest.id));
        assert!(scratch.root().join(&manifest.id).exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cleanup_preserves_future_unknown_state_and_over_cap_manifests() {
        let root = temp_root("unreadable-recovery");
        let scratch = Scratch::new(root.join("meetings"));
        let future = draft(&scratch);
        let oversized = draft(&scratch);
        let future_path = scratch.root().join(&future.id).join("manifest.json");
        let mut body = serde_json::to_value(&future).unwrap();
        body["schema_version"] = (SCRATCH_SEGMENT_SCHEMA_VERSION + 1).into();
        body["state"] = "future_capture_state".into();
        fs::write(future_path, serde_json::to_vec(&body).unwrap()).unwrap();
        fs::write(
            scratch.track_path(&future.id, Source::Microphone),
            [1_u8, 2],
        )
        .unwrap();
        fs::write(
            scratch.root().join(&oversized.id).join("manifest.json"),
            vec![b' '; MAX_MANIFEST_BYTES as usize + 1],
        )
        .unwrap();
        fs::write(
            scratch.track_path(&oversized.id, Source::MacAudio),
            [1_u8, 2],
        )
        .unwrap();
        assert!(matches!(
            scratch.read(&future.id),
            Err(ScratchError::UnsupportedVersion)
        ));
        assert!(matches!(
            scratch.read(&oversized.id),
            Err(ScratchError::ManifestTooLarge)
        ));
        let removed = scratch.cleanup(wall_now_ms(), 0);
        assert!(!removed.contains(&future.id));
        assert!(!removed.contains(&oversized.id));
        assert!(scratch.track_path(&future.id, Source::Microphone).exists());
        assert!(scratch.track_path(&oversized.id, Source::MacAudio).exists());
        // Explicit user deletion remains available; we do not just hide the files.
        scratch.delete(&future.id).unwrap();
        scratch.delete(&oversized.id).unwrap();
        let _ = fs::remove_dir_all(root);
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
