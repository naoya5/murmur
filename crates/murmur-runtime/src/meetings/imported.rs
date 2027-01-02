//! Explicit local file import. A distinct task and storage origin, never a capture
//! session, with the same bounded local ASR window semantics as Meetings.

use super::*;
#[cfg(any(test, target_os = "macos"))]
use crate::adapters::store::MAX_IMPORT_TURNS;
use crate::adapters::store::{ImportDetail, ImportId, ImportSummary, ImportTurn, import_title};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

#[cfg(target_os = "macos")]
pub mod stdout;

/// Opaque identity pin returned after a user explicitly chooses a path. No
/// contents read; never persisted or logged. Consumed by confirmation.
pub struct ImportSelection {
    #[cfg(target_os = "macos")]
    selection: crate::adapters::import_audio::Selection,
}

#[cfg(target_os = "macos")]
fn decode_error(error: crate::adapters::import_audio::DecodeError) -> ImportError {
    use crate::adapters::import_audio::DecodeError;
    match error {
        DecodeError::HelperUnavailable => ImportError::Unsupported,
        DecodeError::Cancelled => ImportError::Cancelled,
        DecodeError::Timeout => ImportError::Timeout,
        DecodeError::Limit => ImportError::Limit,
        DecodeError::Changed => ImportError::Changed,
        DecodeError::Sink => ImportError::Storage,
        DecodeError::Io
        | DecodeError::Codec
        | DecodeError::InvalidFormat
        | DecodeError::InvalidLength
        | DecodeError::NotLocalFile => ImportError::InvalidFile,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportError {
    Busy,
    Unsupported,
    InvalidTitle,
    ModelMissing,
    DiskFull,
    Limit,
    InvalidFile,
    Changed,
    Cancelled,
    Timeout,
    Storage,
    Recognition,
    NoSpeech,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ImportStatus {
    #[default]
    Idle,
    Converting,
    Transcribing {
        done: u32,
        total: u32,
    },
    Cancelling,
    Completed(ImportId),
    Failed(ImportError),
}

impl ImportStatus {
    pub fn busy(&self) -> bool {
        matches!(
            self,
            Self::Converting | Self::Transcribing { .. } | Self::Cancelling
        )
    }
}

pub const IMPORT_PAGE_SIZE: u32 = 50;

#[derive(Debug, Clone)]
pub struct ImportView {
    pub epoch: u64,
    pub offset: u32,
    pub has_more: bool,
    pub records: Vec<ImportSummary>,
    pub detail: Option<ImportDetail>,
}

#[derive(Clone)]
struct Job {
    id: ImportId,
    decode_cancel: Arc<AtomicBool>,
    asr_cancel: CancelToken,
}

impl Job {
    fn new() -> Self {
        Self {
            id: ImportId::new(),
            decode_cancel: Arc::new(AtomicBool::new(false)),
            asr_cancel: CancelToken::new(),
        }
    }

    fn cancel(&self) {
        self.decode_cancel.store(true, Ordering::Release);
        self.asr_cancel.cancel();
    }

    fn cancelled(&self) -> bool {
        self.decode_cancel.load(Ordering::Acquire) || self.asr_cancel.is_cancelled()
    }
}

/// Keep the reservation until the worker actually exits (including asynchronous
/// disable/re-enable or a temporarily stalled native call). No detached old job
/// may publish to the new view or permit concurrent scratch allocation.
#[derive(Default)]
pub(super) struct State {
    job: Option<Job>,
    pub(super) status: ImportStatus,
    pub(super) epoch: u64,
}

impl State {
    pub(super) fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn accepts(&self, epoch: u64) -> bool {
        self.epoch == epoch && self.job.is_none()
    }

    pub(super) fn job_id(&self) -> Option<ImportId> {
        self.job.as_ref().map(|job| job.id.clone())
    }

    pub(super) fn disabled(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if let Some(job) = &self.job {
            job.cancel();
            self.status = ImportStatus::Cancelling;
        } else {
            self.status = ImportStatus::Idle;
        }
    }
}

// A metadata probe can itself stall in VFS (e.g. an unavailable external
// volume) despite O_NONBLOCK. Limit the whole app to one background pin;
// unlike an admitted import, this does not reserve the capture lane or PCM.
#[cfg(target_os = "macos")]
static PIN_ACTIVE: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "macos")]
const PIN_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(target_os = "macos")]
struct MetadataPin;
#[cfg(target_os = "macos")]
impl MetadataPin {
    fn try_acquire() -> Result<Self, ImportError> {
        PIN_ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Self)
            .map_err(|_| ImportError::Busy)
    }
    fn check_deadline(started: Instant) -> Result<(), ImportError> {
        if started.elapsed() >= PIN_TIMEOUT {
            Err(ImportError::Timeout)
        } else {
            Ok(())
        }
    }
}
#[cfg(target_os = "macos")]
impl Drop for MetadataPin {
    fn drop(&mut self) {
        PIN_ACTIVE.store(false, Ordering::Release);
    }
}

impl Meetings {
    /// Called only for an explicit picker result. Metadata-only descriptor
    /// admission on a blocking worker, no decode until separate confirmation.
    pub fn inspect_import(
        &self,
        expected_epoch: u64,
        path: PathBuf,
    ) -> Result<ImportSelection, ImportError> {
        {
            let inner = self.lock();
            if !inner.enabled
                || !inner.supported
                || !inner.machine.state().accepts_start()
                || inner.scanning
                || !inner.imports.accepts(expected_epoch)
            {
                return Err(ImportError::Busy);
            }
        }
        #[cfg(target_os = "macos")]
        {
            let _pin = MetadataPin::try_acquire()?;
            let started = Instant::now();
            let result = crate::adapters::import_audio::inspect(&path).map_err(decode_error);
            MetadataPin::check_deadline(started)?;
            let selection = result?;
            let inner = self.lock();
            if !inner.enabled
                || !inner.supported
                || inner.scanning
                || !inner.machine.state().accepts_start()
                || !inner.imports.accepts(expected_epoch)
            {
                return Err(ImportError::Busy);
            }
            Ok(ImportSelection { selection })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = path;
            Err(ImportError::Unsupported)
        }
    }

    /// Called exclusively by the shell after the user chooses one file and
    /// explicitly confirms processing. The path exists only in the worker closure.
    pub fn start_import(
        self: &Arc<Self>,
        expected_epoch: u64,
        selection: ImportSelection,
        title: &str,
    ) -> Result<(), ImportError> {
        let title = import_title(title).ok_or(ImportError::InvalidTitle)?;
        let Some(app) = self.app.upgrade() else {
            return Err(ImportError::Unsupported);
        };
        let settings = app.settings();
        if !settings.meetings_enabled {
            return Err(ImportError::Unsupported);
        }
        let pipeline =
            pipeline_snapshot(&app, settings.language).ok_or(ImportError::ModelMissing)?;
        let needed = meetings::track_bytes(meetings::MAX_CAPTURE_MS);
        let job = {
            let mut inner = self.lock();
            if !cfg!(target_os = "macos") || !inner.enabled || !inner.supported {
                return Err(ImportError::Unsupported);
            }
            if !inner.imports.accepts(expected_epoch)
                || inner.scanning
                || inner.processing.is_some()
                || !inner.machine.state().accepts_start()
            {
                return Err(ImportError::Busy);
            }
            if self.scratch.usage_bytes().saturating_add(needed) > meetings::SCRATCH_CAP_BYTES {
                return Err(ImportError::Limit);
            }
            if !app.meetings_disk_room(needed) {
                return Err(ImportError::DiskFull);
            }
            let job = Job::new();
            inner.imports.job = Some(job.clone());
            inner.imports.status = ImportStatus::Converting;
            inner.imports.epoch = inner.imports.epoch.wrapping_add(1);
            inner.cancel_notes();
            job
        };
        let arc = Arc::clone(self);
        let worker_job = job.clone();
        let inference = app.inference().clone();
        let created_at_ms = wall_now_ms();
        let worker = std::thread::Builder::new()
            .name("murmur-audio-import".to_owned())
            .spawn(move || {
                let result = worker_result(|| {
                    run_import(
                        &arc.scratch,
                        &selection,
                        &worker_job,
                        &pipeline,
                        |progress| arc.import_progress(&worker_job, progress),
                        |request| inference.meeting_window(request),
                    )
                    .map(|(duration_frames, turns)| {
                        let summary = ImportSummary {
                            id: worker_job.id.clone(),
                            created_at_ms,
                            duration_frames,
                            title,
                            language: pipeline.language,
                            turns: turns.len() as u32,
                        };
                        ImportDetail { summary, turns }
                    })
                });
                // No path or PCM crosses this boundary; run_import dropped the anonymous FD.
                drop(selection);
                arc.finish_import(&worker_job, result);
            });
        if worker.is_err() {
            self.finish_import(&job, Err(ImportError::Storage));
        }
        self.notify();
        Ok(())
    }

    fn import_progress(&self, job: &Job, status: ImportStatus) {
        let mut inner = self.lock();
        if inner.enabled
            && !job.cancelled()
            && inner.imports.job.as_ref().is_some_and(|j| j.id == job.id)
        {
            inner.imports.status = status;
            drop(inner);
            self.notify();
        }
    }

    /// The cancellation/disable flag and final publication are ordered by the
    /// same mutex, including the DB transaction. A late result cannot recreate
    /// a cancelled import; completed one-time IDs are never replaced.
    fn finish_import(&self, job: &Job, result: Result<ImportDetail, ImportError>) {
        let mut inner = self.lock();
        if !inner.imports.job.as_ref().is_some_and(|j| j.id == job.id) {
            return;
        }
        inner.imports.status = if !inner.enabled {
            ImportStatus::Idle
        } else if job.cancelled() {
            ImportStatus::Failed(ImportError::Cancelled)
        } else {
            match result {
                Ok(detail) if detail.summary.id == job.id => {
                    match self.store.insert_import(&detail.summary, &detail.turns) {
                        Ok(()) => ImportStatus::Completed(job.id.clone()),
                        Err(_) => ImportStatus::Failed(ImportError::Storage),
                    }
                }
                Ok(_) => ImportStatus::Failed(ImportError::Storage),
                Err(error) => ImportStatus::Failed(error),
            }
        };
        inner.imports.job = None;
        inner.imports.epoch = inner.imports.epoch.wrapping_add(1);
        drop(inner);
        self.notify();
        // If a re-enable was waiting on the old decoder's actual exit, ensure
        // retention/recovery now gets another opportunity.
        self.scan();
    }

    pub fn cancel_import(&self, expected: &ImportId) {
        let mut inner = self.lock();
        if let Some(job) = &inner.imports.job
            && &job.id == expected
        {
            job.cancel();
            inner.imports.status = ImportStatus::Cancelling;
            drop(inner);
            self.notify();
        }
    }

    /// Only the explicit import subview loads these rows. Never query or publish
    /// an import through an ordinary meeting identifier or excerpt API.
    pub fn import_view(&self, id: Option<&ImportId>) -> Result<Option<ImportView>, StoreError> {
        self.import_page(id, 0)
    }

    /// Bounded pages allow every retained import to be read/deleted without
    /// exposing the entire private library in one UI refresh.
    pub fn import_page(
        &self,
        id: Option<&ImportId>,
        offset: u32,
    ) -> Result<Option<ImportView>, StoreError> {
        let inner = self.lock();
        if !inner.enabled || !inner.supported {
            return Ok(None);
        }
        let cutoff = library::cutoff(wall_now_ms());
        let mut records = self
            .store
            .list_import_page(cutoff, IMPORT_PAGE_SIZE + 1, offset)?;
        let has_more = records.len() > IMPORT_PAGE_SIZE as usize;
        records.truncate(IMPORT_PAGE_SIZE as usize);
        let detail = id
            .filter(|id| records.iter().any(|r| &r.id == *id))
            .map(|id| self.store.import_detail(id, cutoff))
            .transpose()?
            .flatten();
        Ok(Some(ImportView {
            epoch: inner.imports.epoch,
            offset,
            has_more,
            records,
            detail,
        }))
    }

    pub fn import_epoch(&self) -> u64 {
        self.lock().imports.epoch
    }

    /// Small, current state for import UI. No capture records or text.
    pub fn import_state(&self) -> (u64, ImportStatus, Option<ImportId>) {
        let inner = self.lock();
        (
            inner.imports.epoch,
            inner.imports.status.clone(),
            inner.imports.job_id(),
        )
    }

    pub fn delete_import(&self, id: &ImportId, epoch: u64) -> Result<bool, StoreError> {
        let gate = format!("import:{}", id.as_str());
        let deleted = self
            .store
            .try_meeting_gate(&gate, || {
                let mut inner = self.lock();
                if !inner.enabled
                    || inner.scanning
                    || inner.imports.epoch != epoch
                    || !inner.machine.state().accepts_start()
                {
                    return Ok(false);
                }
                let deleted = self.store.delete_import(id)?;
                if deleted {
                    if inner.imports.status == ImportStatus::Completed(id.clone()) {
                        inner.imports.status = ImportStatus::Idle;
                    }
                    inner.imports.epoch = inner.imports.epoch.wrapping_add(1);
                }
                Ok(deleted)
            })?
            .unwrap_or(false);
        if deleted {
            self.notify();
        }
        Ok(deleted)
    }

    /// Explicit clipboard action only. Re-read current stored mixed transcript
    /// at admission; origin-namespaced publication gate excludes same-record
    /// deletion without holding the global audio-state lock across clipboard IO.
    pub fn copy_import(
        &self,
        id: &ImportId,
        epoch: u64,
        japanese: bool,
    ) -> Result<bool, StoreError> {
        let gate = format!("import:{}", id.as_str());
        self.store
            .try_meeting_gate(&gate, || {
                let inner = self.lock();
                if !inner.enabled
                    || inner.scanning
                    || inner.imports.epoch != epoch
                    || !inner.machine.state().accepts_start()
                {
                    return Ok(false);
                }
                let Some(detail) = self
                    .store
                    .import_detail(id, library::cutoff(wall_now_ms()))?
                else {
                    return Ok(false);
                };
                let body = import_text(&detail, japanese);
                drop(inner);
                crate::adapters::output::copy_text(&body)
                    .map_err(|_| StoreError::Io("clipboard unavailable".into()))?;
                Ok(true)
            })
            .map(|result| result.unwrap_or(false))
    }
}

/// Debug/unwind builds must not strand an admission reservation on a
/// worker panic. Release panic=abort exits the app and the unlinked PCM
/// descriptor is closed by the OS; no half-committed row can remain.
fn worker_result(
    work: impl FnOnce() -> Result<ImportDetail, ImportError>,
) -> Result<ImportDetail, ImportError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or(Err(ImportError::Storage))
}

fn import_text(detail: &ImportDetail, japanese: bool) -> String {
    use std::fmt::Write;
    let mut body = if japanese {
        "取り込み音声（混合・話者区別なし）\n".to_owned()
    } else {
        "Imported audio (mixed, speakers not identified)\n".to_owned()
    };
    for turn in &detail.turns {
        let _ = writeln!(
            body,
            "[{}] {}",
            meetings::clock(meetings::ms_at_frame(turn.start_frame)),
            turn.text
        );
    }
    body
}

#[cfg(target_os = "macos")]
fn run_import(
    scratch: &Scratch,
    selection: &ImportSelection,
    job: &Job,
    pipeline: &Pipeline,
    mut progress: impl FnMut(ImportStatus),
    recognize: impl FnMut(MeetingWindowRequest) -> Result<Option<MeetingWindowText>, InferenceError>,
) -> Result<(u64, Vec<ImportTurn>), ImportError> {
    use crate::adapters::import_audio::{DecodeError, decode_isolated};
    use std::io::Write;

    let mut file = scratch.import_file().map_err(|_| ImportError::Storage)?;
    let frames = decode_isolated(&selection.selection, &job.decode_cancel, |pcm| {
        for chunk in pcm.chunks(8192) {
            let mut bytes = [0_u8; 8192 * 2];
            for (sample, dest) in chunk.iter().zip(bytes.as_chunks_mut::<2>().0) {
                *dest = sample.to_le_bytes();
            }
            file.write_all(&bytes[..chunk.len() * 2])
                .map_err(|_| DecodeError::Sink)?;
        }
        Ok(())
    })
    .map_err(decode_error)?;
    if job.cancelled() {
        return Err(ImportError::Cancelled);
    }
    let length = file.metadata().map_err(|_| ImportError::Storage)?.len();
    if length != frames * meetings::BYTES_PER_FRAME {
        return Err(ImportError::Storage);
    }
    let result = transcribe_pcm(
        frames,
        pipeline,
        job,
        |cursor, end| {
            use std::os::unix::fs::FileExt;
            let count = (end - cursor) as usize;
            let mut bytes = vec![0; count * 2];
            file.read_exact_at(&mut bytes, cursor * 2)
                .map_err(|_| ImportError::Storage)?;
            Ok(bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|sample| f32::from(i16::from_le_bytes(*sample)) / 32768.0)
                .collect())
        },
        &mut progress,
        recognize,
    )?;
    Ok((frames, result))
}

#[cfg(not(target_os = "macos"))]
fn run_import(
    _scratch: &Scratch,
    _selection: &ImportSelection,
    _job: &Job,
    _pipeline: &Pipeline,
    _progress: impl FnMut(ImportStatus),
    _recognize: impl FnMut(MeetingWindowRequest) -> Result<Option<MeetingWindowText>, InferenceError>,
) -> Result<(u64, Vec<ImportTurn>), ImportError> {
    Err(ImportError::Unsupported)
}

#[cfg(any(test, target_os = "macos"))]
fn transcribe_pcm(
    frames: u64,
    pipeline: &Pipeline,
    job: &Job,
    mut read: impl FnMut(u64, u64) -> Result<Vec<f32>, ImportError>,
    progress: &mut impl FnMut(ImportStatus),
    mut recognize: impl FnMut(MeetingWindowRequest) -> Result<Option<MeetingWindowText>, InferenceError>,
) -> Result<Vec<ImportTurn>, ImportError> {
    use murmur_core::meetings::TurnId;
    let nominal = meetings::frame_at(meetings::SPLIT_NOMINAL_MS);
    let search = meetings::frame_at(meetings::SPLIT_SEARCH_MS);
    // Decoded frames are authoritative; a silence-adjusted cut can change the
    // number of windows, so a window-count estimate can falsely reach 100%.
    let total = frames as u32;
    progress(ImportStatus::Transcribing { done: 0, total });
    let mut cursor = 0;
    let mut turns = Vec::new();
    while cursor < frames {
        if job.cancelled() {
            return Err(ImportError::Cancelled);
        }
        let end = (cursor + nominal + search).min(frames);
        let pcm = read(cursor, end)?;
        if pcm.len() as u64 != end - cursor {
            return Err(ImportError::Storage);
        }
        let take = meetings::split_window(&pcm).clamp(1, pcm.len());
        if let Some((span, text)) =
            recognize_window(&pcm[..take], pipeline, &job.asr_cancel, &mut recognize).map_err(
                |error| match error {
                    ErrorCode::Shutdown => ImportError::Cancelled,
                    ErrorCode::ModelMissing => ImportError::ModelMissing,
                    ErrorCode::AsrTimeout => ImportError::Timeout,
                    _ => ImportError::Recognition,
                },
            )?
        {
            let (start_frame, end_frame) = turn_interval(cursor, &span, take);
            if start_frame >= end_frame || turns.len() >= MAX_IMPORT_TURNS || text.len() > 64 * 1024
            {
                return Err(ImportError::Recognition);
            }
            turns.push(ImportTurn {
                ordinal: TurnId(turns.len() as u32),
                start_frame,
                end_frame,
                text,
            });
        }
        cursor += take as u64;
        progress(ImportStatus::Transcribing {
            done: cursor as u32,
            total,
        });
    }
    if job.cancelled() {
        return Err(ImportError::Cancelled);
    }
    if turns.is_empty() {
        return Err(ImportError::NoSpeech);
    }
    Ok(turns)
}

#[cfg(test)]
mod tests;
