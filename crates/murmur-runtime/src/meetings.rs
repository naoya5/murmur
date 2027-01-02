//! Meetings (experimental): one session coordinator, from the consent notice to the transcript.
//!
//! What: the single owner of the Meetings feature's state. It holds the core state machine
//! (`murmur_core::meetings`), opens and seals the two capture sources, streams bounded windows of
//! the sealed tracks through the existing inference thread with foreground priority, commits the
//! record and its turns in one transaction, keeps an interrupted draft retryable, applies
//! retention, and publishes a snapshot the shell draws.
//!
//! Why: a meeting outlives a dictation by an hour and has two sources on one clock, so it cannot
//! borrow the controller's session machine. What it must not do is invent a second authority for
//! transitions (the core machine owns them), a second capture adapter (the microphone is
//! `adapters/audio.rs`, the Mac's playback `adapters/system_audio.rs`, both writing through
//! `adapters/track.rs`), a second ASR path (everything goes through `inference.rs`), or a second
//! permission check (G8: `platform/macos.rs`, right before use). While the experiment is off this
//! file creates no folder, opens no device, asks for nothing and runs no model work.
//!
//! Where: `App` owns one `Arc<Meetings>`; the shell calls `start`, `stop`, `retry`, `delete`,
//! `select` and reads `snapshot`/`detail`/`markdown` through it. Assembly is `app.rs`, the settings
//! arm is `settings_apply.rs`, the rows are `adapters/store.rs`, and the draft folder is
//! `meeting_scratch.rs`.

mod library;
pub use crate::adapters::store::RetentionPreview;
pub use crate::meeting_scratch::MAX_MARKERS;
pub use library::{ExportError, ExportFormat, MatchLocation, SearchHit};
pub mod chapters;
pub mod notes;

use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use murmur_core::Language;
use murmur_core::meetings::{
    self, ErrorCode, Generation, Machine, MarkdownLabels, MeetingId, RecordState, RetryCheck,
    Source, State, Summary, Turn, Warning, record_state,
};
use murmur_core::ports::{CancelToken, ModelSpec};
use murmur_core::text::FormatOptions;

use crate::adapters::audio::{
    MeetingMic, MeetingMicConfig, open_meeting_microphone, open_meeting_microphone_disarmed,
};
use crate::adapters::store::{MarkerRow, MeetingRow, Store, StoreError, TurnRow};
use crate::adapters::system_audio::{self, SystemAudio, SystemAudioStop};
use crate::adapters::track::{TrackStats, host_now_ns};
use crate::app::App;
use crate::host::Host;
use crate::inference::{Inference, InferenceError, MeetingWindowRequest, MeetingWindowText};
use crate::meeting_scratch::{DraftState, Manifest, Scratch, wall_now_ms};
use crate::mic_lease::{Holder, MicLease};
use crate::platform::macos;
use crate::task;

mod tags;
pub use tags::{TAG_PAGE_SIZE, TagAction};
mod controls;
use controls::Target;
pub use controls::{ControlStamp, RecordingControls};
mod pause_control;
pub use pause_control::PauseMode;
use pause_control::{PairJob, PairResult, PauseControl, record_mac_stop};
pub(crate) mod handoff;
mod mic_control;
pub use mic_control::MicMode;
use mic_control::{MicControl, MicJob, MicResult, record_mic_stop, track_info, trim_gaps};
mod imported;
#[cfg(target_os = "macos")]
pub use imported::stdout::FileTranscription;
pub use imported::{IMPORT_PAGE_SIZE, ImportError, ImportSelection, ImportStatus, ImportView};
mod preview;
pub use preview::{Caption, PreviewSnapshot};

/// Longest the microphone permission prompt may hold a start (the contract's current bound).
const PERMISSION_TIMEOUT: Duration = Duration::from_secs(120);
/// Longest the two streams may take to close and seal.
const SEAL_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest one source may take to open (the tap, the aggregate, the device start).
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
/// Longest one recognition window may take on the inference thread.
const WINDOW_TIMEOUT: Duration = Duration::from_secs(30);
/// How often the live session republishes the clock and levels.
const TICK: Duration = Duration::from_millis(125);
/// How often the live session checks that both sources are still alive.
const HEALTH_EVERY: Duration = Duration::from_secs(1);
/// How many records the list keeps in memory (newest first).
const LIST_LIMIT: u32 = 50;

/// A transient outcome the shell turns into a toast. Typed: no sentences here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    Saved,
    SavedPartial,
    Interrupted,
    Deleted,
    DeleteFailed,
    StoppedAtLimit,
    SourceLost(Source),
    Busy,
    ModelMissing,
    DiskFull,
    DiskLimit,
    MicrophoneDenied,
    MicrophoneUnavailable,
    SystemAudioDenied,
    SystemAudioUnavailable,
    AsrFailed,
    Storage,
}

impl Notice {
    /// The coarse notice a typed code stands for. The shell turns it into a sentence.
    pub fn from_code(code: ErrorCode) -> Notice {
        match code {
            ErrorCode::Unsupported | ErrorCode::SystemAudioUnavailable => {
                Notice::SystemAudioUnavailable
            }
            ErrorCode::SystemAudioDenied => Notice::SystemAudioDenied,
            ErrorCode::Busy => Notice::Busy,
            ErrorCode::MicrophoneUnavailable => Notice::MicrophoneUnavailable,
            ErrorCode::MicrophoneDenied => Notice::MicrophoneDenied,
            ErrorCode::ModelMissing => Notice::ModelMissing,
            ErrorCode::DiskFull => Notice::DiskFull,
            ErrorCode::DiskLimit => Notice::DiskLimit,
            ErrorCode::SourceLost => Notice::SourceLost(Source::MacAudio),
            ErrorCode::Shutdown => Notice::Interrupted,
            ErrorCode::Storage => Notice::Storage,
            ErrorCode::AsrTimeout | ErrorCode::AsrFailed => Notice::AsrFailed,
        }
    }
}

/// The status of ongoing work, without library rows, transcripts or a meeting title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Opening,
    Recording {
        generation: Generation,
        elapsed_secs: u64,
        lost: Option<Source>,
        pause: PauseMode,
    },
    Stopping,
    Processing,
}

/// Everything the Meetings screen draws, read in one go from memory.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub completed_retention: meetings::CompletedRetention,
    pub content_epoch: u64,
    pub supported: bool,
    pub enabled: bool,
    pub state: State,
    /// Opaque identity of the live capture; used to isolate live UI drafts.
    pub capture_id: Option<String>,
    /// UTC epoch milliseconds of the live or last capture's start.
    pub started_at_epoch_ms: i64,
    /// Monotonic length of the live capture.
    pub elapsed_ms: u64,
    /// Number of bookmarks in this recording. An idle snapshot has none.
    pub marker_count: usize,
    /// One level per [`Source::ALL`] entry.
    pub levels: [f32; 2],
    /// Authoritative local mic control state (Mac playback is independent).
    pub mic_mode: Option<MicMode>,
    pub mic_control_ready: bool,
    pub pause_mode: PauseMode,
    pub pause_ready: bool,
    pub pause_epoch: u64,
    /// Ordinary dictation holds the muted microphone reservation; resume is unavailable.
    pub mic_dictation_active: bool,
    pub dictation_handoff_enabled: bool,
    pub handoff_epoch: u64,
    pub auto_mic_return_pending: bool,
    pub preview_blocked: bool,
    /// Completed recognition windows and the total for this run.
    pub progress: Option<(u32, u32)>,
    pub error: Option<ErrorCode>,
    pub warnings: Vec<Warning>,
    pub records: Vec<Summary>,
    pub selected: Option<String>,
    pub notice: Option<Notice>,
    /// Interrupted drafts the enabled startup scan found.
    pub interrupted: u32,
    /// Imported file work is separate from the microphone state machine.
    pub import_status: ImportStatus,
    pub import_epoch: u64,
    pub import_job_id: Option<crate::adapters::store::ImportId>,
}

/// One record's final turns, for the details pane.
#[derive(Debug, Clone)]
pub struct Detail {
    pub summary: Summary,
    pub turns: Vec<TurnRow>,
    pub markers: Vec<MarkerRow>,
    pub notes: notes::Status,
}

/// The recognition pipeline a meeting took at its start: the language, the model and the
/// vocabulary are fixed for the whole meeting, as a dictation fixes them at the press.
#[derive(Clone)]
struct Pipeline {
    language: Language,
    model: ModelSpec,
    vad: ModelSpec,
    vocabulary: Arc<[murmur_core::settings::DictionaryEntry]>,
    /// The dictionary the text rules apply, and whether this model needs them to (a model that
    /// takes the dictionary as a custom vocabulary already heard the words).
    dictionary: Vec<murmur_core::settings::DictionaryEntry>,
    apply_dictionary: bool,
    remove_fillers: bool,
    final_punctuation: bool,
}

/// The live capture. The session owns the microphone lease, so it is held until both streams are
/// down and released by dropping the session at the end of the seal.
struct Session {
    id: String,
    mic: Option<MeetingMic>,
    mic_control: MicControl,
    pause: PauseControl,
    mac: Option<SystemAudio>,
    manifest: Manifest,
    /// The meeting reservation survives a mute; a checked, muted state permits a dictation loan.
    lease: Option<Arc<MicLease>>,
    started_at: Instant,
    ticking: Arc<AtomicBool>,
    ticker: Option<JoinHandle<()>>,
    preview: Option<preview::Preview>,
}

impl Session {
    fn mac_healthy(&self) -> bool {
        let age = self.pause.opened_at.unwrap_or(self.started_at).elapsed();
        self.mac.as_ref().is_some_and(|m| !m.stalled(age))
    }

    fn start_mic_close(&mut self) -> bool {
        if !self.prepare_mic_mute() {
            return false;
        }
        let Some(mic) = self.mic.take() else {
            return false;
        };
        mic.stop_input();
        let (tx, result) = std::sync::mpsc::channel();
        self.mic_control.mode = MicMode::Muting;
        self.mic_control.job = Some(MicJob::Closing {
            started: Instant::now(),
            result,
        });
        self.mic_control.preview_blocked = true;
        self.preview = None;
        let _job = task::spawn_blocking(move || {
            let _ = tx.send(mic.stop(SEAL_TIMEOUT));
        });
        true
    }

    fn mic_control_ready(&self) -> bool {
        if self.pause.mode != PauseMode::Live {
            return false;
        }
        match self.mic_control.mode {
            MicMode::Recording => {
                self.mic.is_some()
                    && (self.manifest.origin_ns() != 0
                        || (self
                            .mic
                            .as_ref()
                            .is_some_and(|mic| mic.first_host_ns() != 0)
                            && self
                                .mac
                                .as_ref()
                                .is_some_and(|mac| mac.first_host_ns() != 0)))
            }
            MicMode::Muted => {
                self.mic_control.handoff.is_none()
                    && self
                        .lease
                        .as_ref()
                        .is_some_and(|lease| !lease.dictation_active())
                    && self.manifest.can_reserve_mic()
            }
            MicMode::Muting | MicMode::Resuming => false,
        }
    }

    fn pause_ready(&self) -> bool {
        match self.pause.mode {
            PauseMode::Live => {
                self.mic_control.mode == MicMode::Recording
                    && self.mic_control_ready()
                    && self.mac.is_some()
                    && self.mic.is_some()
                    && self.manifest.has_pair_capacity()
            }
            PauseMode::Paused => self.manifest.can_reserve_pair() && self.lease.is_some(),
            _ => false,
        }
    }

    /// Establish the shared origin before closing the first mic handle.
    fn prepare_mic_mute(&mut self) -> bool {
        if self.manifest.origin_ns() != 0 {
            return true;
        }
        for (source, host) in [
            (
                Source::Microphone,
                self.mic.as_ref().map_or(0, MeetingMic::first_host_ns),
            ),
            (
                Source::MacAudio,
                self.mac.as_ref().map_or(0, SystemAudio::first_host_ns),
            ),
        ] {
            let mut track = self.manifest.track(source);
            if track.first_host_ns == 0 {
                track.first_host_ns = host;
                self.manifest.set_track(track);
            }
        }
        self.manifest.checkpoint_origin()
    }
}

/// Published state. One mutex, short critical sections, no I/O inside.
struct Inner {
    enabled: bool,
    supported: bool,
    scanning: bool,
    machine: Machine,
    pipeline: Option<Pipeline>,
    started_at_epoch_ms: i64,
    levels: [f32; 2],
    progress: Option<(u32, u32)>,
    records: Vec<MeetingRow>,
    selected: Option<String>,
    notice: Option<Notice>,
    interrupted: u32,
    session: Option<Session>,
    /// The current start's input-admission fence, shared with its eventual device owner.
    opening_mic: Option<(Generation, Arc<AtomicBool>)>,
    /// Separate from the mic fence: intentionally muting the mic must not stop Mac audio.
    opening_mac: Option<(Generation, Arc<AtomicBool>)>,
    processing: Option<CancelToken>,
    worker: Option<JoinHandle<()>>,
    notes: Option<notes::Attempt>,
    imports: imported::State,
}

/// The Meetings feature's single owner.
pub struct Meetings {
    content_epoch: std::sync::atomic::AtomicU64,
    inner: Mutex<Inner>,
    app: Weak<App>,
    scratch: Scratch,
    store: Arc<Store>,
}

impl Meetings {
    /// Builds the coordinator. The root folder is not created here: only an enabled start does.
    pub fn new(app: Weak<App>, root: PathBuf, store: Arc<Store>) -> Arc<Meetings> {
        let supported = macos::meetings_supported() && system_audio::supported();
        Meetings::with_support(app, root, store, supported)
    }

    /// The same, with the platform verdict decided by the caller. The tests use it so a machine
    /// without a tap can exercise the enabled states, and a machine with one never opens a device.
    fn with_support(
        app: Weak<App>,
        root: PathBuf,
        store: Arc<Store>,
        supported: bool,
    ) -> Arc<Meetings> {
        Arc::new(Meetings {
            content_epoch: std::sync::atomic::AtomicU64::new(0),
            inner: Mutex::new(Inner {
                enabled: false,
                supported,
                scanning: false,
                machine: Machine::new(State::Off),
                pipeline: None,
                started_at_epoch_ms: 0,
                levels: [0.0, 0.0],
                progress: None,
                records: Vec::new(),
                selected: None,
                notice: None,
                interrupted: 0,
                session: None,
                opening_mic: None,
                opening_mac: None,
                processing: None,
                worker: None,
                notes: None,
                imports: imported::State::default(),
            }),
            app,
            scratch: Scratch::new(root),
            store,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn host(&self) -> Option<Host> {
        self.app.upgrade().and_then(|app| app.host())
    }

    fn notify(&self) {
        if let Some(host) = self.host() {
            host.meetings_changed();
        }
    }

    /// The `Arc<Meetings>` this coordinator lives in, for a background job that needs it back.
    fn arc(&self) -> Option<Arc<Meetings>> {
        self.app.upgrade().and_then(|app| app.meetings().cloned())
    }

    /// Whether a capture is running right now (the tray's Stop item).
    pub fn live(&self) -> bool {
        self.lock().machine.state().is_live()
    }

    /// A compact clock for the menu bar. Only show a recording after both sources opened.
    pub fn activity(&self) -> Option<Activity> {
        let inner = self.lock();
        if !inner.enabled || !inner.supported {
            return None;
        }
        match inner.machine.state() {
            State::Starting => Some(Activity::Opening),
            State::Recording => Some(Activity::Recording {
                generation: inner.machine.generation(),
                pause: inner.session.as_ref()?.pause.mode,
                elapsed_secs: inner.session.as_ref()?.started_at.elapsed().as_secs(),
                lost: Source::ALL.into_iter().find(|&source| {
                    inner.machine.source_state(source) == meetings::SourceState::Failed
                }),
            }),
            State::Stopping => Some(Activity::Stopping),
            State::Processing => Some(Activity::Processing),
            State::Off | State::Idle | State::Interrupted => None,
        }
    }

    /// Read both reservations under one lock. Import workers keep their reservation
    /// while cancelling (even after Meetings is turned off); no transcript is read.
    pub fn audio_work_active(&self) -> bool {
        let inner = self.lock();
        inner.imports.busy()
            || matches!(
                inner.machine.state(),
                State::Starting | State::Recording | State::Stopping | State::Processing
            )
    }

    /// No transcript or recording list to clone on a focus check.
    pub fn can_suggest(&self) -> bool {
        let inner = self.lock();
        inner.enabled
            && inner.supported
            && inner.machine.state().accepts_start()
            && !inner.imports.busy()
    }

    pub fn supported(&self) -> bool {
        self.lock().supported
    }

    /// Turns the experiment on or off. On: Idle, then a background scan offers the interrupted
    /// drafts and applies retention. Off: a live capture stops and keeps its usable audio as an
    /// interrupted draft, a processing run is cancelled, then nothing of the feature runs.
    pub fn set_enabled(&self, enabled: bool) {
        let supported = {
            let mut inner = self.lock();
            if inner.enabled == enabled {
                return;
            }
            inner.enabled = enabled;
            if !enabled {
                inner.imports.disabled();
            }
            if !enabled && let Some((_, stop)) = inner.opening_mic.take() {
                stop.store(true, Ordering::Release);
            }
            if !enabled && let Some((_, stop)) = inner.opening_mac.take() {
                stop.store(true, Ordering::Release);
            }
            if !enabled && let Some(session) = inner.session.as_ref() {
                if let Some(lease) = &session.lease {
                    lease.revoke_dictation();
                }
                session.mic_control.cancel_pending();
                session.pause.cancel();
                if let Some(mic) = &session.mic {
                    mic.stop_input();
                }
                if let Some(mac) = &session.mac {
                    mac.stop_input();
                }
            }
            inner.supported
        };
        if enabled {
            self.stop_everything();
            let mut inner = self.lock();
            // Keep the generation counter across toggles. A delayed grant or worker from
            // before disable must never satisfy the fence of a later capture.
            if supported {
                inner.machine.set_enabled(true);
            } else {
                inner.machine.set_unsupported();
            }
            inner.notice = if supported {
                None
            } else {
                Some(Notice::SystemAudioUnavailable)
            };
            drop(inner);
            if supported {
                // Rows saved by an earlier run show at once; the scan then offers the drafts.
                self.reload_records();
                self.scan();
            }
            self.notify();
            return;
        }
        self.stop_everything();
        let mut inner = self.lock();
        let generation = inner.machine.generation();
        let _ = inner.machine.step(generation, meetings::Event::Disable);
        inner.pipeline = None;
        inner.processing = None;
        inner.notice = None;
        inner.records.clear();
        inner.selected = None;
        inner.interrupted = 0;
        inner.levels = [0.0, 0.0];
        inner.progress = None;
        drop(inner);
        self.notify();
    }

    /// Stops a live capture and cancels processing, waiting (bounded) for the seal.
    /// Called from a blocking context: a disable or a quit must keep the audio it captured.
    fn stop_everything(&self) {
        self.cancel_notes();
        self.stop_with(Some(ErrorCode::Shutdown), true);
        let cancel = self.lock().processing.clone();
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
        let worker = self.lock().worker.take();
        if let Some(worker) = worker {
            // The worker fences itself on its cancel token; never wait without a bound.
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = worker.join();
                let _ = tx.send(());
            });
            let _ = rx.recv_timeout(SEAL_TIMEOUT);
        }
    }

    /// The enabled startup scan: retention, interrupted drafts, orphan folders. Never processes a
    /// draft by itself.
    pub fn scan(&self) {
        let Some(arc) = self.arc() else {
            return;
        };
        {
            let mut inner = self.lock();
            if !inner.enabled
                || inner.scanning
                || !inner.machine.state().accepts_start()
                || inner.imports.busy()
            {
                return;
            }
            // Recovery must never mistake a just-created capture for a process exit.
            inner.scanning = true;
        }
        let store = Arc::clone(&self.store);
        let scratch = self.scratch.clone();
        let _job = task::spawn_blocking(move || {
            let import_changed = scan_drafts(&store, &scratch, wall_now_ms());
            if import_changed {
                let mut inner = arc.lock();
                inner.imports.epoch = inner.imports.epoch.wrapping_add(1);
            }
            if arc.lock().enabled {
                arc.reload_records();
            }
            arc.lock().scanning = false;
            arc.notify();
        });
    }

    /// Re-reads the list from the database (memory only for the shell after this). The shell calls
    /// it after enabling, and the tests use it to seed a list without opening a device.
    pub fn reload(&self) {
        self.reload_records();
    }

    /// Re-reads the list from the database (memory only for the shell after this).
    fn reload_records(&self) {
        let mut inner = self.lock();
        let rows = self.store.list_meetings(LIST_LIMIT).unwrap_or_default();
        let interrupted = rows
            .iter()
            .filter(|row| row.state == RecordState::Interrupted)
            .count();
        inner.records = rows;
        inner.interrupted = u32::try_from(interrupted).unwrap_or(u32::MAX);
        if let Some(selected) = inner.selected.clone()
            && !inner.records.iter().any(|row| row.id == selected)
        {
            inner.cancel_notes();
            inner.selected = None;
        }
    }

    /// Asks the screen which record is open. Details are read on demand, never in the snapshot.
    pub fn select(&self, id: Option<String>) {
        let mut inner = self.lock();
        if inner.selected != id {
            inner.cancel_notes();
            inner.selected = id;
        }
    }

    /// A slow detail read must still describe the current selection, even if no
    /// recording was edited and both reads therefore share a content epoch.
    pub fn is_current_view(&self, epoch: u64, selected: Option<&str>) -> bool {
        let inner = self.lock();
        self.content_epoch() == epoch && inner.selected.as_deref() == selected
    }

    /// Only consume the notice the screen actually saw. A stale refresh must not erase
    /// a newer error, and two identical refused starts must each explain themselves.
    pub fn take_notice_if(&self, shown: Notice) -> bool {
        self.lock()
            .notice
            .take_if(|notice| *notice == shown)
            .is_some()
    }

    /// Reads only the identity of the current recording, never library rows or text.
    pub fn recording_id(&self) -> Option<String> {
        let inner = self.lock();
        if inner.enabled && inner.machine.state() == State::Recording {
            inner.session.as_ref().map(|session| session.id.clone())
        } else {
            None
        }
    }

    /// Bind a Stop sheet to the exact recording drawn by the window. The generation
    /// is read under the same lock as the live ID to fence a delayed click.
    pub fn recording_generation_for(&self, id: &str) -> Option<Generation> {
        let inner = self.lock();
        (inner.enabled
            && inner.machine.state() == State::Recording
            && inner
                .session
                .as_ref()
                .is_some_and(|session| session.id == id))
        .then(|| inner.machine.generation())
    }

    pub fn snapshot(&self) -> Snapshot {
        let inner = self.lock();
        let state = inner.machine.state();
        let elapsed_ms = match &inner.session {
            Some(session) if matches!(state, State::Recording | State::Stopping) => {
                u64::try_from(session.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
            }
            _ => 0,
        };
        let now = wall_now_ms();
        let retention = self.completed_retention();
        let records = inner
            .records
            .iter()
            .filter(|row| retention.retains(row.state, row.started_at_ms, row.ended_at_ms, now))
            .map(summary)
            .collect();
        Snapshot {
            completed_retention: retention,
            content_epoch: self.content_epoch(),
            supported: inner.supported,
            enabled: inner.enabled,
            state,
            capture_id: inner.session.as_ref().map(|session| session.id.clone()),
            started_at_epoch_ms: inner.started_at_epoch_ms,
            elapsed_ms,
            marker_count: inner
                .session
                .as_ref()
                .filter(|_| state == State::Recording)
                .map_or(0, |session| session.manifest.marker_count()),
            levels: inner.levels,
            mic_mode: inner
                .session
                .as_ref()
                .map(|session| session.mic_control.mode),
            mic_control_ready: state == State::Recording
                && inner.enabled
                && inner.machine.source_state(Source::Microphone) != meetings::SourceState::Failed
                && inner.machine.source_state(Source::MacAudio) != meetings::SourceState::Failed
                && inner
                    .session
                    .as_ref()
                    .is_some_and(|session| session.mic_control_ready()),
            pause_mode: inner
                .session
                .as_ref()
                .map_or(PauseMode::Live, |s| s.pause.mode),
            pause_epoch: inner.session.as_ref().map_or(0, |s| s.pause.epoch),
            pause_ready: state == State::Recording
                && inner.enabled
                && Source::ALL.iter().all(|source| {
                    inner.machine.source_state(*source) != meetings::SourceState::Failed
                })
                && inner.session.as_ref().is_some_and(Session::pause_ready),
            handoff_epoch: inner
                .session
                .as_ref()
                .map_or(0, |s| s.mic_control.handoff_epoch),
            dictation_handoff_enabled: inner
                .session
                .as_ref()
                .is_some_and(|s| s.mic_control.handoff_enabled),
            auto_mic_return_pending: inner
                .session
                .as_ref()
                .is_some_and(|s| s.mic_control.handoff.as_ref().is_some_and(|h| !h.aborted())),
            mic_dictation_active: inner.session.as_ref().is_some_and(|session| {
                session.mic_control.mode == MicMode::Muted
                    && session
                        .lease
                        .as_ref()
                        .is_some_and(|lease| lease.dictation_active())
            }),
            preview_blocked: inner
                .session
                .as_ref()
                .is_some_and(|session| session.mic_control.preview_blocked),
            progress: inner.progress,
            error: inner.machine.error(),
            warnings: inner.machine.warnings().to_vec(),
            records,
            selected: inner.selected.clone(),
            notice: inner.notice,
            interrupted: inner.interrupted,
            import_status: inner.imports.status.clone(),
            import_epoch: inner.imports.epoch,
            import_job_id: inner.imports.job_id(),
        }
    }

    /// A deliberate share action must still target the selected, finished recording.
    /// This reads only the live selection and state, never meeting rows or text.
    pub fn permits_selected_excerpt(&self, id: &str) -> bool {
        let inner = self.lock();
        inner.enabled
            && inner.machine.state().accepts_start()
            && inner.selected.as_deref() == Some(id)
    }

    /// One record's turns. The shell calls this on a blocking thread when the selection changes.
    pub fn detail(&self, id: &str) -> Result<Option<Detail>, StoreError> {
        let Some(row) = self.store.meeting(id)? else {
            return Ok(None);
        };
        if !self.completed_retention().retains(
            row.state,
            row.started_at_ms,
            row.ended_at_ms,
            wall_now_ms(),
        ) {
            return Ok(None);
        }
        let turns = self.store.meeting_turns(id)?;
        let detail = Detail {
            summary: summary(&row),
            notes: self.notes_status(id, &turns),
            markers: self.store.meeting_markers(id)?,
            turns,
        };
        if self.store.meeting(id)?.is_none_or(|current| {
            current.content_revision != row.content_revision
                || !self.completed_retention().retains(
                    current.state,
                    current.started_at_ms,
                    current.ended_at_ms,
                    wall_now_ms(),
                )
        }) {
            return Ok(None);
        }
        Ok(Some(detail))
    }

    pub fn content_epoch(&self) -> u64 {
        self.content_epoch
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Explicit final-utterance mutation. The same-meeting gate never waits; once
    /// acquired the coordinator and database are locked only for the short DB mutation.
    pub fn remove_turns(
        &self,
        id: &str,
        revision: u32,
        ordinals: &[meetings::TurnId],
    ) -> Result<bool, StoreError> {
        let removed = self
            .store
            .try_meeting_gate(id, || {
                let mut inner = self.lock();
                if !inner.enabled
                    || !inner.machine.state().accepts_start()
                    || inner.scanning
                    || inner.selected.as_deref() != Some(id)
                {
                    return Ok(false);
                }
                let removed = self.store.remove_meeting_turns_under_gate(
                    id,
                    revision,
                    ordinals,
                    self.completed_retention().cutoff(wall_now_ms()),
                )?;
                if removed {
                    inner.cancel_notes();
                    self.content_epoch
                        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                    inner.records = self.store.list_meetings(LIST_LIMIT).unwrap_or_default();
                }
                Ok(removed)
            })?
            .unwrap_or(false);
        if removed {
            self.notify();
        }
        Ok(removed)
    }

    /// The final admission check is ordered against same-meeting deletion. External IO
    /// keeps only that meeting's gate; audio controls, other meetings and SQLite can proceed.
    pub(super) fn publish<T>(
        &self,
        id: &str,
        revision: u32,
        require_selected: bool,
        output: impl FnOnce() -> T,
    ) -> Result<Option<T>, StoreError> {
        self.store
            .try_meeting_gate(id, || {
                let inner = self.lock();
                let allowed = inner.enabled
                    && (!require_selected
                        || (inner.machine.state().accepts_start()
                            && inner.selected.as_deref() == Some(id)))
                    && self.store.can_publish_meeting(
                        id,
                        revision,
                        self.completed_retention().cutoff(wall_now_ms()),
                    )?;
                drop(inner);
                Ok(allowed.then(output))
            })
            .map(Option::flatten)
    }

    pub fn copy_at_revision(&self, id: &str, revision: u32, body: &str) -> Result<(), String> {
        self.publish(id, revision, true, || {
            crate::adapters::output::copy_text(body).map_err(|error| error.to_string())
        })
        .map_err(|_| "Meeting unavailable".to_owned())?
        .ok_or_else(|| "Meeting changed; review it again".to_owned())?
    }

    /// Edits a marker only when it still belongs to the selected saved meeting.
    pub fn name_marker(
        &self,
        id: &str,
        marker: &MarkerRow,
        input: &str,
    ) -> Result<bool, StoreError> {
        let Some(name) = meetings::marker_label(input) else {
            return Err(StoreError::BadValue("meeting_markers.label"));
        };
        let inner = self.lock();
        if !inner.enabled
            || !inner.machine.state().accepts_start()
            || inner.scanning
            || inner.selected.as_deref() != Some(id)
        {
            return Ok(false);
        }
        self.store.name_meeting_marker(
            id,
            marker,
            name,
            self.completed_retention().cutoff(wall_now_ms()),
        )
    }

    /// Bookmark the current moment; a delayed click from another recording is a no-op.
    pub fn mark_moment(&self, expected_id: &str) -> bool {
        let mut inner = self.lock();
        if !inner.enabled || inner.machine.state() != State::Recording {
            return false;
        }
        let Some(session) = inner
            .session
            .as_mut()
            .filter(|session| session.id == expected_id)
        else {
            return false;
        };
        if matches!(session.pause.mode, PauseMode::Pausing | PauseMode::Resuming) {
            return false;
        }
        let marked = session.manifest.mark(host_now_ns());
        drop(inner);
        if marked {
            self.notify();
        }
        marked
    }

    /// The Markdown the copy button puts on the clipboard.
    pub fn markdown(&self, id: &str, japanese: bool) -> Result<String, String> {
        let row = self
            .store
            .meeting(id)
            .map_err(|error| error.to_string())?
            .filter(|row| row.started_at_ms >= self.completed_retention().cutoff(wall_now_ms()))
            .ok_or_else(|| "no such meeting".to_owned())?;
        let turns = self.ordered_turns(id).map_err(|error| error.to_string())?;
        let labels = if japanese {
            MarkdownLabels::japanese()
        } else {
            MarkdownLabels::english()
        };
        let date = local_datetime(row.started_at_ms);
        let title = row
            .title
            .clone()
            .unwrap_or_else(|| meetings::default_title(&date));
        Ok(meetings::markdown(
            labels,
            &title,
            &date,
            row.duration_ms,
            &row.warnings,
            &turns,
        ))
    }

    fn ordered_turns(&self, id: &str) -> Result<Vec<Turn>, StoreError> {
        let rows = self.store.meeting_turns(id)?;
        let mut turns: Vec<Turn> = rows
            .into_iter()
            .map(|row| Turn {
                source: row.source,
                start_frame: row.start_frame,
                end_frame: row.end_frame,
                sequence: row.ordinal.0,
                text: row.text,
            })
            .collect();
        // The stored order is the commit order; every export follows the clock.
        meetings::order_turns(&mut turns);
        Ok(turns)
    }

    /// Whether a retry can work now (the shell explains which part fails).
    pub fn retry_check(&self, id: &str) -> RetryCheck {
        let Ok(Some(row)) = self.store.meeting(id) else {
            return RetryCheck::evaluate(RecordState::Interrupted, 0, 0, false, false);
        };
        let model = self
            .app
            .upgrade()
            .is_some_and(|app| app.model_specs(row.language).is_some());
        RetryCheck::evaluate(
            row.state,
            row.ended_at_ms,
            wall_now_ms(),
            self.scratch.audio_present(id),
            model,
        )
    }

    /// Starts a meeting only after checking playback and opening the microphone. Does nothing
    /// while the experiment is off.
    pub fn start(&self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let settings = app.settings();
        if !settings.meetings_enabled {
            return;
        }
        let mut inner = self.lock();
        if !inner.supported {
            inner.notice = Some(Notice::SystemAudioUnavailable);
            drop(inner);
            self.notify();
            return;
        }
        if !inner.enabled
            || inner.scanning
            || !inner.machine.state().accepts_start()
            || inner.imports.busy()
        {
            inner.notice = Some(Notice::Busy);
            drop(inner);
            self.notify();
            return;
        }
        // The microphone is shared with dictation, translation and annotations.
        let Some(lease) = app.mic_lease().try_acquire(Holder::Meeting) else {
            inner.notice = Some(Notice::Busy);
            drop(inner);
            self.notify();
            return;
        };
        let Some((model, vad)) = app.model_specs(settings.language) else {
            inner.notice = Some(Notice::ModelMissing);
            drop(inner);
            self.notify();
            return;
        };
        let used = self.scratch.usage_bytes();
        if !meetings::fits_budget(used, meetings::MAX_CAPTURE_MS) {
            inner.notice = Some(Notice::DiskLimit);
            drop(inner);
            self.notify();
            return;
        }
        if !app.meetings_disk_room(meetings::meeting_bytes(meetings::MAX_CAPTURE_MS)) {
            inner.notice = Some(Notice::DiskFull);
            drop(inner);
            self.notify();
            return;
        }
        inner.cancel_notes();
        let id = uuid::Uuid::new_v4().to_string();
        let started_at_ms = wall_now_ms();
        let mut manifest = Manifest::new(
            id.clone(),
            started_at_ms,
            settings.language,
            model.entry.id.to_owned(),
        );
        manifest.state = DraftState::Preparing;
        if let Err(error) = self.scratch.create(&manifest) {
            tracing::warn!(%error, "the meeting folder could not be created");
            inner.notice = Some(Notice::Storage);
            drop(inner);
            drop(lease);
            self.notify();
            return;
        }
        let generation = inner.machine.generation();
        let step = inner.machine.step(
            generation,
            meetings::Event::Start {
                id: MeetingId(generation.0.wrapping_add(1)),
                now_ms: u64::try_from(started_at_ms).unwrap_or(0),
            },
        );
        if step.is_err() {
            let _ = self.scratch.delete(&id);
            drop(inner);
            drop(lease);
            return;
        }
        let pipeline = Pipeline {
            language: settings.language,
            apply_dictionary: !model.entry.capabilities.custom_vocabulary,
            dictionary: settings.dictionary.clone(),
            model,
            vad,
            vocabulary: app.scoped_vocabulary(settings.language),
            remove_fillers: settings.remove_fillers,
            final_punctuation: settings.add_final_punctuation,
        };
        inner.pipeline = Some(pipeline);
        let generation = inner.machine.generation();
        let stop_owner = Arc::new(AtomicBool::new(false));
        inner.opening_mic = Some((generation, Arc::clone(&stop_owner)));
        let stop_tap = Arc::new(AtomicBool::new(false));
        inner.opening_mac = Some((generation, Arc::clone(&stop_tap)));
        inner.started_at_epoch_ms = started_at_ms;
        inner.levels = [0.0, 0.0];
        inner.progress = None;
        inner.notice = None;
        drop(inner);
        self.notify();

        let Some(arc) = self.arc() else {
            drop(lease);
            return;
        };
        let device = settings.microphone.clone();
        let scratch = self.scratch.clone();
        // Verify playback on the actual tap without saving samples. Only then can the mic open.
        task::spawn(async move {
            // A cancelled prompt may still be open in macOS. Drop the pending lease rather
            // than leaving dictation blocked until the user dismisses that prompt.
            let permission = tokio::select! {
                result = tokio::time::timeout(PERMISSION_TIMEOUT, macos::request_microphone()) =>
                    result.unwrap_or(macos::Permission::Denied),
                () = async {
                    while arc.is_starting(generation) {
                        tokio::time::sleep(TICK).await;
                    }
                } => {
                    arc.fail_start(&id, generation, ErrorCode::Shutdown);
                    return;
                }
            };
            if permission != macos::Permission::Granted || !arc.is_starting(generation) {
                arc.fail_start(&id, generation, ErrorCode::MicrophoneDenied);
                return;
            }
            let mac_path = scratch.track_path(&id, Source::MacAudio);
            let check = Arc::clone(&arc);
            let tap_fence = Arc::clone(&stop_tap);
            let mac = tokio::time::timeout(
                OPEN_TIMEOUT + Duration::from_secs(5),
                task::spawn_blocking(move || {
                    let tone_path = mac_path.with_file_name("output-check.wav");
                    let mac = SystemAudio::open_fenced(mac_path, tap_fence).ok()?;
                    mac.verify_output(&tone_path, || !check.is_starting(generation))
                        .then_some(mac)
                }),
            )
            .await;
            let Ok(Ok(Some(mac))) = mac else {
                stop_tap.store(true, Ordering::Release);
                arc.fail_start(&id, generation, ErrorCode::SystemAudioUnavailable);
                return;
            };
            if !arc.is_starting(generation) {
                drop(mac);
                arc.fail_start(&id, generation, ErrorCode::Shutdown);
                return;
            }
            if macos::microphone_permission() != macos::Permission::Granted {
                drop(mac);
                arc.fail_start(&id, generation, ErrorCode::MicrophoneDenied);
                return;
            }
            let mic_path = scratch.track_path(&id, Source::Microphone);
            let owner_fence = Arc::clone(&stop_owner);
            let open = task::spawn_blocking(move || {
                // The actual hardware owner holds a clone until its stream is down,
                // even when the blocking open/close job times out.
                let lease = Arc::new(lease);
                if owner_fence.load(Ordering::Acquire)
                    || macos::microphone_permission() != macos::Permission::Granted
                {
                    owner_fence.store(true, Ordering::Release);
                    return (Err(crate::adapters::audio::AudioError::OpenTimeout), lease);
                }
                let mic = open_meeting_microphone(
                    MeetingMicConfig {
                        required_device_id: None,
                        device,
                        path: mic_path,
                    },
                    Arc::clone(&lease),
                    owner_fence,
                    Box::new(|_event| {}),
                );
                (mic, lease)
            });
            match tokio::time::timeout(OPEN_TIMEOUT, open).await {
                Ok(Ok((Ok(mic), lease))) => {
                    arc.sources_ready(id, mic, mac, manifest, generation, lease);
                }
                _ => {
                    // The open job may not have started, or may still be in a device call.
                    stop_owner.store(true, Ordering::Release);
                    drop(mac);
                    arc.fail_start(&id, generation, ErrorCode::MicrophoneUnavailable);
                }
            }
        });
    }

    fn is_starting(&self, generation: Generation) -> bool {
        let inner = self.lock();
        inner.enabled
            && inner.machine.state() == State::Starting
            && inner.machine.generation() == generation
    }

    /// A failed or cancelled start never saves the uncommitted tracks.
    fn fail_start(&self, id: &str, generation: Generation, code: ErrorCode) {
        let mut inner = self.lock();
        if inner
            .opening_mic
            .as_ref()
            .is_some_and(|(attempt, _)| *attempt == generation)
            && let Some((_, stop)) = inner.opening_mic.take()
        {
            stop.store(true, Ordering::Release);
        }
        if inner
            .opening_mac
            .as_ref()
            .is_some_and(|(attempt, _)| *attempt == generation)
            && let Some((_, stop)) = inner.opening_mac.take()
        {
            stop.store(true, Ordering::Release);
        }
        drop(inner);
        let _ = self.scratch.delete(id);
        let mut inner = self.lock();
        if !inner.enabled
            || inner.machine.state() != State::Starting
            || inner.machine.generation() != generation
        {
            return;
        }
        let _ = inner.machine.step(
            generation,
            meetings::Event::SourceFailed {
                source: code.source().unwrap_or(Source::MacAudio),
                error: code,
            },
        );
        inner.notice = Some(Notice::from_code(code));
        inner.levels = [0.0, 0.0];
        inner.progress = None;
        drop(inner);
        self.notify();
    }

    /// Both sources are up: the capture is real, so publish Recording and start the ticker.
    fn sources_ready(
        &self,
        id: String,
        mic: MeetingMic,
        mac: SystemAudio,
        mut manifest: Manifest,
        generation: Generation,
        lease: Arc<MicLease>,
    ) {
        let mut inner = self.lock();
        if !inner.enabled
            || inner.machine.state() != State::Starting
            || inner.machine.generation() != generation
            || !inner.opening_mic.as_ref().is_some_and(|(attempt, stop)| {
                *attempt == generation && !stop.load(Ordering::Acquire)
            })
            || !inner.opening_mac.as_ref().is_some_and(|(attempt, stop)| {
                *attempt == generation && !stop.load(Ordering::Acquire)
            })
        {
            drop(inner);
            let _ = mic.stop(SEAL_TIMEOUT);
            let _ = mac.stop();
            let _ = self.scratch.delete(&id);
            drop(lease);
            return;
        }
        manifest.state = DraftState::Recording;
        manifest.started_at_ms = wall_now_ms();
        manifest.ended_at_ms = manifest.started_at_ms;
        let ticking = Arc::new(AtomicBool::new(false));
        let ticker = self.spawn_ticker(id.clone(), Arc::clone(&ticking));
        if ticker.is_none() || self.scratch.write_manifest(&manifest).is_err() {
            // Without the ticker there is no time cap or loss monitoring. Fail closed.
            ticking.store(true, Ordering::Release);
            drop(inner);
            let _ = mic.stop(SEAL_TIMEOUT);
            let _ = mac.stop();
            drop(lease);
            self.fail_start(&id, generation, ErrorCode::Storage);
            return;
        }
        inner.opening_mic = None;
        inner.opening_mac = None;
        inner.started_at_epoch_ms = manifest.started_at_ms;
        mac.arm();
        for source in Source::ALL {
            let _ = inner
                .machine
                .step(generation, meetings::Event::SourceReady { source });
        }
        debug_assert_eq!(inner.machine.state(), State::Recording);
        tracing::info!(
            meeting = %id,
            mic_hz = mic.source_rate(),
            mac_hz = mac.source_rate(),
            "both meeting sources are live"
        );
        inner.session = Some(Session {
            id,
            mic_control: MicControl::new(mic.configured_device()),
            pause: PauseControl::default(),
            mic: Some(mic),
            mac: Some(mac),
            manifest,
            lease: Some(lease),
            started_at: Instant::now(),
            ticking,
            ticker,
            preview: None,
        });
        inner.levels = [0.0, 0.0];
        inner.progress = None;
        drop(inner);
        self.notify();
    }

    /// The tick thread: republishes the clock and levels at 8 Hz, watches both sources once a
    /// second, and stops the capture at the cap.
    fn spawn_ticker(&self, id: String, ticking: Arc<AtomicBool>) -> Option<JoinHandle<()>> {
        let arc = self.arc()?;
        std::thread::Builder::new()
            .name("murmur-meeting-tick".into())
            .spawn(move || {
                let mut last_health = Instant::now();
                let mut markers_written = 0;
                while !ticking.load(Ordering::Acquire) {
                    std::thread::sleep(TICK);
                    let state = arc.lock().machine.state();
                    if state != State::Recording {
                        break;
                    }
                    if let Err(error) = arc
                        .poll_pause_control(&id)
                        .and_then(|()| arc.poll_mic_control(&id))
                    {
                        arc.stop_capture_error(&id, error);
                        break;
                    }
                    if last_health.elapsed() >= HEALTH_EVERY {
                        last_health = Instant::now();
                        match arc.check_sources(&id, &mut markers_written) {
                            Ok(false) => {}
                            Ok(true) => {
                                arc.stop_capture_error(&id, ErrorCode::SourceLost);
                                break;
                            }
                            Err(error) => {
                                arc.stop_capture_error(&id, error);
                                break;
                            }
                        }
                    }
                    let elapsed_ms = {
                        let mut guard = arc.lock();
                        let Some(session) = guard.session.as_ref().filter(|s| s.id == id) else {
                            break;
                        };
                        let elapsed_ms = u64::try_from(session.started_at.elapsed().as_millis())
                            .unwrap_or(u64::MAX);
                        let mut levels = [
                            session.mic.as_ref().map_or(0.0, MeetingMic::level),
                            session.mac.as_ref().map_or(0.0, SystemAudio::level),
                        ];
                        for (level, source) in levels.iter_mut().zip(Source::ALL) {
                            if guard.machine.source_state(source) == meetings::SourceState::Failed {
                                *level = 0.0;
                            }
                        }
                        guard.levels = levels;
                        elapsed_ms
                    };
                    if elapsed_ms >= meetings::MAX_CAPTURE_MS {
                        tracing::info!(meeting = %id, "the meeting reached the one hour cap");
                        arc.stop_at_limit(&id);
                        break;
                    }
                    arc.notify();
                }
            })
            .ok()
    }

    /// Only the explicit UI consent path may request a resume (known-signal playback).
    pub fn set_paused(&self, id: &str, epoch: u64, paused: bool) -> bool {
        self.request_paused(Target::Id(id), epoch, paused)
    }

    fn request_paused(&self, target: Target<'_>, epoch: u64, paused: bool) -> bool {
        let mut inner = self.lock();
        if !inner.enabled
            || inner.machine.state() != State::Recording
            || Source::ALL
                .iter()
                .any(|source| inner.machine.source_state(*source) == meetings::SourceState::Failed)
        {
            return false;
        }
        let generation = inner.machine.generation();
        let Some(session) = inner
            .session
            .as_mut()
            .filter(|session| target.matches(generation, session))
        else {
            return false;
        };
        if paused
            && session.pause.epoch == epoch
            && let Some(cycle) = &session.mic_control.handoff
        {
            cycle.abort();
        }
        if !session.pause_ready() || session.pause.epoch != epoch {
            return false;
        }
        // Whole-source transitions never lend the reserved microphone. A child lease
        // must not be active even if a stale view requested an all-source transition.
        if !session
            .lease
            .as_ref()
            .is_some_and(|lease| lease.try_block_dictation())
        {
            return false;
        }
        match (session.pause.mode, paused) {
            (PauseMode::Live, true) if session.prepare_mic_mute() => {
                let (Some(mic), Some(mac)) = (session.mic.take(), session.mac.take()) else {
                    return false;
                };
                mic.stop_input();
                mac.stop_input();
                session.preview = None;
                session.mic_control.preview_blocked = true;
                session.pause.epoch = session.pause.epoch.wrapping_add(1);
                session.pause.mode = PauseMode::Pausing;
                let (tx, result) = std::sync::mpsc::channel();
                session.pause.job = Some(PairJob::Closing {
                    started: Instant::now(),
                    result,
                });
                let _job = task::spawn_blocking(move || {
                    let mic = mic.stop(SEAL_TIMEOUT);
                    let mac = mac.stop_with_ack();
                    let _ = tx.send((mic, mac));
                });
                inner.levels = [0.0, 0.0];
            }
            (PauseMode::Paused, false) => session.pause.mode = PauseMode::Resuming,
            _ => return false,
        }
        drop(inner);
        self.notify();
        true
    }

    fn poll_pause_control(&self, id: &str) -> Result<(), ErrorCode> {
        self.poll_pause_control_with(
            id,
            |config, mac_path, mac_index, lease, mic_owner, mac_owner| {
                if mic_owner.load(Ordering::Acquire)
                    || mac_owner.load(Ordering::Acquire)
                    || macos::microphone_permission() != macos::Permission::Granted
                {
                    return Err(ErrorCode::MicrophoneDenied);
                }
                let tone_path = mac_path.with_file_name(format!("resume-check-{mac_index}.wav"));
                let mac = SystemAudio::open_fenced(mac_path, Arc::clone(&mac_owner))
                    .map_err(|_| ErrorCode::SystemAudioUnavailable)?;
                if !mac.verify_output(&tone_path, || {
                    mac_owner.load(Ordering::Acquire) || mic_owner.load(Ordering::Acquire)
                }) {
                    return Err(ErrorCode::SystemAudioUnavailable);
                }
                if mic_owner.load(Ordering::Acquire)
                    || mac_owner.load(Ordering::Acquire)
                    || macos::microphone_permission() != macos::Permission::Granted
                {
                    return Err(ErrorCode::MicrophoneDenied);
                }
                let mic =
                    open_meeting_microphone_disarmed(config, lease, mic_owner, Box::new(|_| {}))
                        .map_err(|_| ErrorCode::MicrophoneUnavailable)?;
                if mac_owner.load(Ordering::Acquire) {
                    return Err(ErrorCode::Shutdown);
                }
                Ok((mic, mac))
            },
        )
    }

    fn poll_pause_control_with(
        &self,
        id: &str,
        open: impl FnOnce(
            MeetingMicConfig,
            PathBuf,
            u16,
            Arc<MicLease>,
            Arc<AtomicBool>,
            Arc<AtomicBool>,
        ) -> Result<(MeetingMic, SystemAudio), ErrorCode>
        + Send
        + 'static,
    ) -> Result<(), ErrorCode> {
        let mut inner = self.lock();
        if !inner.enabled || inner.machine.state() != State::Recording {
            return Ok(());
        }
        let Some(session) = inner.session.as_mut().filter(|s| s.id == id) else {
            return Ok(());
        };
        if let Some(job) = &session.pause.job {
            let Some(result) = job.poll()? else {
                return Ok(());
            };
            session.pause.job = None;
            match result {
                PairResult::Closed(mic, mac) => {
                    let m = record_mic_stop(&mut session.manifest, session.mic_control.index, mic);
                    let a = record_mac_stop(&mut session.manifest, session.pause.mac_index, mac);
                    session.manifest.ended_at_ms = wall_now_ms();
                    let checkpoint = session.manifest.clone();
                    drop(inner);
                    self.scratch
                        .write_manifest(&checkpoint)
                        .map_err(|_| ErrorCode::Storage)?;
                    m.and(a)?;
                    let mut inner = self.lock();
                    if let Some(session) = inner
                        .session
                        .as_mut()
                        .filter(|s| s.id == id && s.pause.mode == PauseMode::Pausing)
                    {
                        session.pause.mode = PauseMode::Paused;
                    }
                    return Ok(());
                }
                PairResult::Opened(result) => {
                    let (mic, mac) = result?;
                    if session.pause.mode != PauseMode::Resuming {
                        return Err(ErrorCode::Shutdown);
                    }
                    mac.enable_checkpoint();
                    mic.arm();
                    mac.arm();
                    session.mic = Some(mic);
                    session.mac = Some(mac);
                    let now = Instant::now();
                    session.pause.opened_at = Some(now);
                    session.mic_control.started_at = now;
                    return Ok(());
                }
            }
        }
        if session.pause.mode != PauseMode::Resuming {
            return Ok(());
        }
        if let (Some(mic), Some(mac)) = (&session.mic, &session.mac) {
            let elapsed = session
                .pause
                .opened_at
                .map_or(Duration::ZERO, |t| t.elapsed());
            if mic.lost()
                || mic.stalled(elapsed)
                || mac.stalled(elapsed)
                || elapsed >= Duration::from_secs(8)
            {
                return Err(ErrorCode::SourceLost);
            }
            let (Some(mic), Some(mac)) = (mic.checkpoint(), mac.checkpoint()) else {
                return Ok(());
            };
            let mut candidate = session.manifest.clone();
            if !candidate.checkpoint_segment(
                session.mic_control.index,
                track_info(Source::Microphone, mic),
            ) || !candidate
                .checkpoint_segment(session.pause.mac_index, track_info(Source::MacAudio, mac))
            {
                return Err(ErrorCode::Storage);
            }
            candidate.ended_at_ms = wall_now_ms();
            // Commit the pair together, not either one independently.
            drop(inner);
            self.scratch
                .write_manifest(&candidate)
                .map_err(|_| ErrorCode::Storage)?;
            let mut inner = self.lock();
            if let Some(session) = inner
                .session
                .as_mut()
                .filter(|s| s.id == id && s.pause.mode == PauseMode::Resuming)
            {
                session.manifest = candidate;
                session.pause.mode = PauseMode::Live;
            }
            return Ok(());
        }
        let [mic_index, mac_index] = session.manifest.reserve_pair().ok_or(ErrorCode::Storage)?;
        session.mic_control.index = mic_index;
        session.pause.mac_index = mac_index;
        session.manifest.ended_at_ms = wall_now_ms();
        let checkpoint = session.manifest.clone();
        drop(inner);
        self.scratch
            .write_manifest(&checkpoint)
            .map_err(|_| ErrorCode::Storage)?;
        let mut inner = self.lock();
        if !inner.enabled || inner.machine.state() != State::Recording {
            return Ok(());
        }
        let Some(session) = inner
            .session
            .as_mut()
            .filter(|s| s.id == id && s.pause.mode == PauseMode::Resuming)
        else {
            return Ok(());
        };
        let lease = session.lease.clone().ok_or(ErrorCode::Busy)?;
        let mic_path = self
            .scratch
            .segment_path(id, Source::Microphone, mic_index)
            .map_err(|_| ErrorCode::Storage)?;
        let mac_path = self
            .scratch
            .segment_path(id, Source::MacAudio, mac_index)
            .map_err(|_| ErrorCode::Storage)?;
        let config = MeetingMicConfig {
            required_device_id: None,
            device: session.mic_control.device.clone(),
            path: mic_path,
        };
        let mic_fence = Arc::new(AtomicBool::new(false));
        let mac_fence = Arc::new(AtomicBool::new(false));
        let mic_owner = Arc::clone(&mic_fence);
        let mac_owner = Arc::clone(&mac_fence);
        let (tx, result) = std::sync::mpsc::channel();
        session.pause.job = Some(PairJob::Opening {
            started: Instant::now(),
            mic_fence,
            mac_fence,
            result,
        });
        let _job = task::spawn_blocking(move || {
            let _ = tx.send(open(
                config, mac_path, mac_index, lease, mic_owner, mac_owner,
            ));
        });
        Ok(())
    }

    /// Explicit local microphone action bound to this recording UUID. A second
    /// click during an in-flight operation has no effect. The session retains its primary
    /// reservation but may lend the closed microphone to ordinary dictation.
    pub fn set_mic_muted(&self, id: &str, muted: bool) -> bool {
        self.request_mic_muted(Target::Id(id), muted)
    }

    fn request_mic_muted(&self, target: Target<'_>, muted: bool) -> bool {
        let mut inner = self.lock();
        if !inner.enabled
            || inner.machine.state() != State::Recording
            || inner.machine.source_state(Source::Microphone) == meetings::SourceState::Failed
            || inner.machine.source_state(Source::MacAudio) == meetings::SourceState::Failed
        {
            return false;
        }
        let generation = inner.machine.generation();
        let Some(session) = inner
            .session
            .as_mut()
            .filter(|session| target.matches(generation, session))
        else {
            return false;
        };
        if muted && let Some(cycle) = &session.mic_control.handoff {
            // A manual mute while the microphone is lent wins over its automatic return.
            cycle.abort();
            drop(inner);
            self.notify();
            return true;
        }
        if !session.mic_control_ready() {
            drop(inner);
            self.notify();
            return false;
        }
        match (session.mic_control.mode, muted) {
            (MicMode::Recording, true) if session.start_mic_close() => {
                inner.levels[0] = 0.0;
            }
            (MicMode::Muted, false) => {
                // An exclusive atomic transition prevents dictation from racing the reopen.
                if !session
                    .lease
                    .as_ref()
                    .is_some_and(|lease| lease.try_block_dictation())
                {
                    drop(inner);
                    self.notify();
                    return false;
                }
                // The ticker writes the durable reservation before queuing an open.
                session.mic_control.mode = MicMode::Resuming;
            }
            _ => return false,
        }
        drop(inner);
        self.notify();
        true
    }

    fn stop_capture_error(&self, id: &str, error: ErrorCode) {
        if let Some(generation) = self.recording_generation_for(id) {
            self.stop_if(Some(error), false, Some(generation));
        }
    }

    fn poll_mic_control(&self, id: &str) -> Result<(), ErrorCode> {
        self.poll_mic_checked(
            id,
            || macos::microphone_permission() == macos::Permission::Granted,
            |config, lease, fence| {
                if fence.load(Ordering::Acquire)
                    || macos::microphone_permission() != macos::Permission::Granted
                {
                    return Err(ErrorCode::MicrophoneDenied);
                }
                open_meeting_microphone_disarmed(config, lease, fence, Box::new(|_| {}))
                    .map_err(|_| ErrorCode::MicrophoneUnavailable)
            },
        )
    }

    /// Only the ticker processes completed jobs and writes their checkpoints.
    /// The injected opener is used by tests with a private synthetic source.
    #[cfg(test)]
    fn poll_mic_control_with(
        &self,
        id: &str,
        open: impl FnOnce(
            MeetingMicConfig,
            Arc<MicLease>,
            Arc<AtomicBool>,
        ) -> Result<MeetingMic, ErrorCode>
        + Send
        + 'static,
    ) -> Result<(), ErrorCode> {
        self.poll_mic_checked(id, || true, open)
    }

    fn poll_mic_checked(
        &self,
        id: &str,
        permitted: impl Fn() -> bool,
        open: impl FnOnce(
            MeetingMicConfig,
            Arc<MicLease>,
            Arc<AtomicBool>,
        ) -> Result<MeetingMic, ErrorCode>
        + Send
        + 'static,
    ) -> Result<(), ErrorCode> {
        let mut inner = self.lock();
        if !inner.enabled || inner.machine.state() != State::Recording {
            return Ok(());
        }
        let healthy = Source::ALL
            .iter()
            .all(|s| inner.machine.source_state(*s) == meetings::SourceState::Ready);
        let Some(session) = inner.session.as_mut().filter(|session| session.id == id) else {
            return Ok(());
        };
        if session.pause.mode != PauseMode::Live {
            return Ok(());
        }
        let healthy = session.mic_control.handoff.is_some() && healthy && session.mac_healthy();
        if let Some(cycle) = &session.mic_control.handoff {
            if !healthy || !session.mic_control.handoff_enabled {
                cycle.abort();
            }
            if session.mic_control.mode == MicMode::Muted {
                let lease = session.lease.as_ref().ok_or(ErrorCode::Busy)?;
                if cycle.returned() {
                    if healthy
                        && session.manifest.can_reserve_mic()
                        && permitted()
                        && lease.try_block_dictation()
                    {
                        session.mic_control.mode = MicMode::Resuming;
                    } else {
                        cycle.abort();
                    }
                }
                if cycle.aborted() {
                    session.mic_control.handoff = None;
                    lease.allow_dictation();
                }
            }
        }
        if let Some(job) = &session.mic_control.job {
            let result = match job.poll() {
                Ok(None) => return Ok(()),
                Ok(Some(MicResult::Opened(Err(_)))) | Err(_)
                    if session.mic_control.mode == MicMode::Resuming
                        && session.mic_control.handoff.is_some() =>
                {
                    // We cannot prove that a stalled open released its owner. Quarantine the
                    // meeting mic, keep the Mac tap running and never lend or retry this input.
                    session.mic_control.cancel_pending();
                    session.mic_control.handoff = None;
                    session.mic_control.handoff_enabled = false;
                    session.mic_control.job = None;
                    session.mic_control.mode = MicMode::Muted;
                    let at_ms =
                        u64::try_from(session.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let generation = inner.machine.generation();
                    let source = Source::Microphone;
                    let _ = inner
                        .machine
                        .step(generation, meetings::Event::SourceLost { source, at_ms });
                    inner.notice = Some(Notice::SourceLost(source));
                    let warnings = inner.machine.warnings().to_vec();
                    let Some(session) = inner.session.as_mut() else {
                        return Ok(());
                    };
                    session.manifest.warnings = warnings;
                    session.manifest.ended_at_ms = wall_now_ms();
                    let checkpoint = session.manifest.clone();
                    drop(inner);
                    return self
                        .scratch
                        .write_manifest(&checkpoint)
                        .map_err(|_| ErrorCode::Storage);
                }
                Ok(Some(result)) => result,
                Err(error) => return Err(error),
            };
            session.mic_control.job = None;
            match result {
                MicResult::Closed(sealed) => {
                    let result =
                        record_mic_stop(&mut session.manifest, session.mic_control.index, sealed);
                    session.manifest.ended_at_ms = wall_now_ms();
                    let checkpoint = session.manifest.clone();
                    drop(inner);
                    self.scratch
                        .write_manifest(&checkpoint)
                        .map_err(|_| ErrorCode::Storage)?;
                    result?;
                    let mut inner = self.lock();
                    if inner.enabled
                        && inner.machine.state() == State::Recording
                        && inner.machine.source_state(Source::Microphone)
                            != meetings::SourceState::Failed
                        && inner.machine.source_state(Source::MacAudio)
                            != meetings::SourceState::Failed
                        && let Some(session) = inner.session.as_mut().filter(|s| {
                            s.id == id
                                && s.pause.mode == PauseMode::Live
                                && s.mic_control.mode == MicMode::Muting
                        })
                    {
                        // Only a confirmed microphone close and durable checkpoint may lend it.
                        let lease = session.lease.as_ref().ok_or(ErrorCode::Busy)?;
                        if !session
                            .mic_control
                            .handoff
                            .as_mut()
                            .is_some_and(|h| h.grant(lease))
                        {
                            session.mic_control.handoff = None;
                            if !lease.allow_dictation() {
                                return Err(ErrorCode::Busy);
                            }
                        }
                        session.mic_control.mode = MicMode::Muted;
                    }
                    return Ok(());
                }
                MicResult::Opened(opened) => {
                    let mic = opened?;
                    // Open returned disarmed. Only the still-current session may arm.
                    if session.mic_control.mode != MicMode::Resuming {
                        return Err(ErrorCode::Shutdown);
                    }
                    if let Some(cycle) = &session.mic_control.handoff
                        && (cycle.aborted()
                            || mic.lost()
                            || !healthy
                            || !permitted()
                            || mic.device_id.as_ref() != Some(&cycle.device_id))
                    {
                        // The returned stream is still disarmed. Fence and seal it through the
                        // normal close path before publishing even a manual dictation loan.
                        session.mic_control.handoff = None;
                        mic.stop_input();
                        let (tx, result) = std::sync::mpsc::channel();
                        session.mic_control.mode = MicMode::Muting;
                        session.mic_control.job = Some(MicJob::Closing {
                            started: Instant::now(),
                            result,
                        });
                        let path = self
                            .scratch
                            .segment_path(id, Source::Microphone, session.mic_control.index)
                            .map_err(|_| ErrorCode::Storage)?;
                        session
                            .manifest
                            .discard_unused_mic(session.mic_control.index)?;
                        let _job = task::spawn_blocking(move || {
                            let mut sealed = mic.stop(SEAL_TIMEOUT);
                            // A disarmed open created this empty exclusive file. Only recycle
                            // its index after a confirmed close; any accepted frame is an error.
                            if !sealed.closed
                                || sealed.stats.frames != 0
                                || std::fs::remove_file(path).is_err()
                            {
                                sealed.stats.error =
                                    Some("discarded microphone segment could not be sealed".into());
                            }
                            let _ = tx.send(sealed);
                        });
                        return Ok(());
                    }
                    if let Some(mut cycle) = session.mic_control.handoff.take() {
                        cycle.accept_return();
                        session.mic_control.automatic_warmup = true;
                    }
                    mic.arm();
                    session.mic = Some(mic);
                    session.mic_control.started_at = Instant::now();
                    return Ok(());
                }
            }
        }
        if session.mic_control.mode != MicMode::Resuming || session.mic.is_some() {
            return Ok(());
        }
        let index = session
            .manifest
            .reserve_mic_segment()
            .ok_or(ErrorCode::Storage)?;
        session.mic_control.index = index;
        session.manifest.ended_at_ms = wall_now_ms();
        let checkpoint = session.manifest.clone();
        let automatic = session
            .mic_control
            .handoff
            .as_ref()
            .map(handoff::Cycle::fence);
        drop(inner);
        // No device/file is opened without a persisted v2 reservation.
        self.scratch
            .write_manifest(&checkpoint)
            .map_err(|_| ErrorCode::Storage)?;
        self.enqueue_reserved_mic(id, index, automatic, permitted, open)
    }

    fn enqueue_reserved_mic(
        &self,
        id: &str,
        index: u16,
        automatic: Option<Arc<AtomicBool>>,
        permitted: impl Fn() -> bool,
        open: impl FnOnce(
            MeetingMicConfig,
            Arc<MicLease>,
            Arc<AtomicBool>,
        ) -> Result<MeetingMic, ErrorCode>
        + Send
        + 'static,
    ) -> Result<(), ErrorCode> {
        let mut inner = self.lock();
        if !inner.enabled || inner.machine.state() != State::Recording {
            return Ok(());
        }
        let ready = Source::ALL
            .iter()
            .all(|source| inner.machine.source_state(*source) == meetings::SourceState::Ready);
        let Some(session) = inner.session.as_mut().filter(|s| {
            s.id == id
                && s.mic_control.mode == MicMode::Resuming
                && s.mic_control.index == index
                && s.mic_control.job.is_none()
        }) else {
            return Ok(());
        };
        let lease = session.lease.clone().ok_or(ErrorCode::Busy)?;
        // Writing the reservation releases the meeting mutex. Revalidate the exact grant,
        // not merely its mode/index; an opt-out, pause, loss, or mute outranks the old return.
        if let Some(ref fence) = automatic
            && (!ready
                || session.pause.mode != PauseMode::Live
                || !session.mic_control.handoff_enabled
                || !session
                    .mic_control
                    .handoff
                    .as_ref()
                    .is_some_and(|h| h.returned() && Arc::ptr_eq(&h.fence(), fence))
                || fence.load(Ordering::Acquire)
                || !permitted()
                || !session.mac_healthy())
        {
            session.mic_control.handoff = None;
            session.mic_control.mode = MicMode::Muted;
            session.manifest.discard_unused_mic(index)?;
            if ready && !lease.allow_dictation() {
                return Err(ErrorCode::Busy);
            }
            let checkpoint = session.manifest.clone();
            drop(inner);
            return self
                .scratch
                .write_manifest(&checkpoint)
                .map_err(|_| ErrorCode::Storage);
        }
        let path = self
            .scratch
            .segment_path(id, Source::Microphone, index)
            .map_err(|_| ErrorCode::Storage)?;
        let config = MeetingMicConfig {
            required_device_id: session
                .mic_control
                .handoff
                .as_ref()
                .map(|h| h.device_id.clone()),
            device: session.mic_control.device.clone(),
            path,
        };
        let fence = automatic.unwrap_or_default();
        let owner_fence = Arc::clone(&fence);
        let (tx, result) = std::sync::mpsc::channel();
        session.mic_control.job = Some(MicJob::Opening {
            started: Instant::now(),
            fence,
            result,
        });
        let _job = task::spawn_blocking(move || {
            let result = if owner_fence.load(Ordering::Acquire) {
                Err(ErrorCode::Shutdown)
            } else {
                open(config, lease, owner_fence)
            };
            let _ = tx.send(result);
        });
        Ok(())
    }

    /// Record the common clock as soon as both callbacks have arrived, and persist the
    /// first loss of each source. Silence is not a failure; a stalled callback stream is.
    /// Returns true when both sources have failed.
    fn check_sources(&self, id: &str, markers_written: &mut usize) -> Result<bool, ErrorCode> {
        let (checkpoint, both_lost, resumed) = {
            let mut inner = self.lock();
            if inner.machine.state() != State::Recording {
                return Ok(false);
            }
            let Some(session) = inner.session.as_mut().filter(|s| s.id == id) else {
                return Ok(false);
            };
            if session.pause.mode != PauseMode::Live {
                if session.pause.mode == PauseMode::Paused
                    && *markers_written != session.manifest.marker_count()
                {
                    session.manifest.ended_at_ms = wall_now_ms();
                    let checkpoint = session.manifest.clone();
                    drop(inner);
                    self.scratch
                        .write_manifest(&checkpoint)
                        .map_err(|_| ErrorCode::Storage)?;
                    *markers_written = checkpoint.marker_count();
                }
                return Ok(false);
            }
            let elapsed = session.started_at.elapsed();
            let at_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
            let mic = session.mic.as_ref();
            let mac = session.mac.as_ref();
            let clocks = [
                if session.mic_control.index == 0 {
                    mic.map_or(0, MeetingMic::first_host_ns)
                } else {
                    0
                },
                if session.pause.mac_index == 0 {
                    mac.map_or(0, SystemAudio::first_host_ns)
                } else {
                    0
                },
            ];
            let mut lost = [
                mic.is_some_and(|m| {
                    m.lost() || m.stalled(session.mic_control.started_at.elapsed())
                }),
                // The aggregate device can report a transient error or a stale alive flag
                // while its tap still delivers valid buffers. The track is the authority:
                // a converter error is immediate, while missing buffers have a bounded grace.
                mac.is_some_and(|m| {
                    m.stalled(
                        session
                            .pause
                            .opened_at
                            .map_or(elapsed, |start| start.elapsed()),
                    )
                }),
            ];
            if session.mic_control.mode == MicMode::Resuming
                && let Some(warming_mic) = mic
            {
                let no_prefix = session.mic_control.started_at.elapsed() >= Duration::from_secs(8)
                    && warming_mic.checkpoint().is_none();
                if session.mic_control.automatic_warmup && (lost[0] || no_prefix) {
                    // The returned input failed before its first durable prefix. Fence the
                    // owner, preserve the handle for sealing, and keep the independent tap.
                    warming_mic.stop_input();
                    session.mic_control.automatic_warmup = false;
                    session.mic_control.handoff_enabled = false;
                    session.mic_control.mode = MicMode::Muted;
                    lost[0] = true;
                } else if lost[0] {
                    return Err(ErrorCode::SourceLost);
                } else if no_prefix {
                    return Err(ErrorCode::Storage);
                }
            }
            let mut changed = *markers_written != session.manifest.marker_count();
            for (source, first) in Source::ALL.into_iter().zip(clocks) {
                let mut track = session.manifest.track(source);
                if first != 0 && track.first_host_ns == 0 {
                    track.first_host_ns = first;
                    session.manifest.set_track(track);
                    changed = true;
                }
            }
            changed |= session.manifest.checkpoint_origin();
            let mut resumed = false;
            if session.mic_control.index > 0
                && let Some(stats) = session.mic.as_ref().and_then(MeetingMic::checkpoint)
            {
                let track = track_info(Source::Microphone, stats);
                let previous = session
                    .manifest
                    .segments(Source::Microphone)
                    .find(|segment| segment.index == session.mic_control.index)
                    .map_or(0, |segment| segment.track.frames);
                if track.frames > previous || session.mic_control.mode == MicMode::Resuming {
                    if !session
                        .manifest
                        .checkpoint_mic_segment(session.mic_control.index, track)
                    {
                        return Err(ErrorCode::Storage);
                    }
                    changed = true;
                    resumed = session.mic_control.mode == MicMode::Resuming;
                }
            }
            if session.pause.mac_index > 0
                && let Some(stats) = mac.and_then(SystemAudio::checkpoint)
            {
                let prior = session
                    .manifest
                    .segments(Source::MacAudio)
                    .find(|s| s.index == session.pause.mac_index)
                    .map_or(0, |s| s.track.frames);
                if stats.frames > prior {
                    if !session.manifest.checkpoint_segment(
                        session.pause.mac_index,
                        track_info(Source::MacAudio, stats),
                    ) {
                        return Err(ErrorCode::Storage);
                    }
                    changed = true;
                }
            }
            // With local mic intentionally closed, loss of the sole remaining
            // system source ends the session instead of pretending to record.
            let both_lost = lost == [true, true] || (lost[1] && session.mic.is_none());
            for (source, failed) in Source::ALL.into_iter().zip(lost) {
                if failed && inner.machine.source_state(source) != meetings::SourceState::Failed {
                    let generation = inner.machine.generation();
                    let _ = inner
                        .machine
                        .step(generation, meetings::Event::SourceLost { source, at_ms });
                    inner.notice = Some(Notice::SourceLost(source));
                    changed = true;
                }
            }
            if !changed {
                return Ok(both_lost);
            }
            let warnings = inner.machine.warnings().to_vec();
            let Some(session) = inner.session.as_mut() else {
                return Ok(false);
            };
            session.manifest.warnings = warnings;
            session.manifest.ended_at_ms = wall_now_ms();
            (session.manifest.clone(), both_lost, resumed)
        };
        if let Err(error) = self.scratch.write_manifest(&checkpoint) {
            tracing::warn!(%error, "the capture checkpoint could not be saved");
            if !checkpoint.later_segments.is_empty() || resumed {
                return Err(ErrorCode::Storage);
            }
        } else {
            *markers_written = checkpoint.marker_count();
            if resumed {
                let mut inner = self.lock();
                if let Some(session) = inner.session.as_mut().filter(|s| {
                    s.id == id && s.mic_control.mode == MicMode::Resuming && s.mic.is_some()
                }) {
                    session.mic_control.automatic_warmup = false;
                    session.mic_control.mode = MicMode::Recording;
                }
            }
        }
        Ok(both_lost)
    }

    /// Stops the live capture (the Stop button, the tray). Idempotent.
    pub fn stop(&self) {
        self.stop_with(None, false);
    }

    /// A menu may remain open across a stop and restart. Check its generation under
    /// the same lock that takes the session so a stale command cannot stop the next capture.
    pub fn stop_recording(&self, generation: Generation) {
        self.stop_if(None, false, Some(generation));
    }

    /// Stops the capture. `reason` is `Some` when the run ends for a reason other than the
    /// button (a disable, a quit): the audio is still kept, as an interrupted draft. `inline`
    /// seals on this thread (a blocking context that must not return before the audio is safe).
    fn stop_with(&self, reason: Option<ErrorCode>, inline: bool) {
        self.stop_if(reason, inline, None);
    }

    fn stop_if(&self, reason: Option<ErrorCode>, inline: bool, expected: Option<Generation>) {
        let (session, generation) = {
            let mut inner = self.lock();
            if let Some(expected) = expected
                && (!inner.enabled
                    || inner.machine.state() != State::Recording
                    || inner.machine.generation() != expected)
            {
                return;
            }
            if let Some((_, stop)) = inner.opening_mic.take() {
                stop.store(true, Ordering::Release);
            }
            if let Some((_, stop)) = inner.opening_mac.take() {
                stop.store(true, Ordering::Release);
            }
            if matches!(inner.machine.state(), State::Starting | State::Recording) {
                let generation = inner.machine.generation();
                let _ = inner.machine.step(generation, meetings::Event::Stop);
            }
            // Cancel before sealing, even if the blocking pool has not picked up the seal.
            if let Some(session) = inner.session.as_mut() {
                if let Some(lease) = &session.lease {
                    lease.revoke_dictation();
                }
                session.preview = None;
                session.mic_control.cancel_pending();
                session.pause.cancel();
                if let Some(mic) = &session.mic {
                    mic.stop_input();
                }
                if let Some(mac) = &session.mac {
                    mac.stop_input();
                }
                session.ticking.store(true, Ordering::Release);
            }
            (inner.session.take(), inner.machine.generation())
        };
        let Some(session) = session else {
            // A cancelled permission prompt has no session or ticker to send another push.
            self.notify();
            return;
        };
        if let Some(mic) = &session.mic {
            mic.stop_input();
        }
        if let Some(mac) = &session.mac {
            mac.stop_input();
        }
        tracing::info!(
            meeting = %session.id,
            interrupted = reason.is_some(),
            "sealing the meeting capture"
        );
        if inline {
            let outcome = seal_session(&self.scratch, session, reason);
            self.apply_seal(outcome, generation);
            return;
        }
        let scratch = self.scratch.clone();
        let arc = self.arc();
        let _job = task::spawn_blocking(move || {
            let outcome = seal_session(&scratch, session, reason);
            if let Some(meetings) = arc {
                meetings.apply_seal(outcome, generation);
            }
        });
        self.notify();
    }

    /// The cap reached: stops like the button does, with an explanation.
    fn stop_at_limit(&self, id: &str) {
        let generation = {
            let mut inner = self.lock();
            if inner.machine.state() != State::Recording
                || !inner
                    .session
                    .as_ref()
                    .is_some_and(|session| session.id == id)
            {
                return;
            }
            inner.notice = Some(Notice::StoppedAtLimit);
            if let Some(session) = inner.session.as_mut() {
                session.manifest.warnings.push(Warning::CapReached);
            }
            inner.machine.generation()
        };
        self.stop_if(None, false, Some(generation));
    }

    /// What a sealed capture becomes: a record to process, a draft, or nothing.
    fn apply_seal(&self, outcome: FinishOutcome, generation: Generation) {
        match outcome {
            FinishOutcome::Sealed { manifest } => {
                let mut inner = self.lock();
                if inner.machine.state() != State::Stopping {
                    drop(inner);
                    return;
                }
                if inner
                    .machine
                    .step(generation, meetings::Event::Sealed)
                    .is_err()
                {
                    return;
                }
                drop(inner);
                self.process_manifest(manifest, Some(generation));
            }
            FinishOutcome::Draft { manifest, code } => {
                {
                    let mut inner = self.lock();
                    if inner.machine.state() != State::Stopping {
                        drop(inner);
                        return;
                    }
                    if inner
                        .machine
                        .step(generation, meetings::Event::Draft { error: code })
                        .is_err()
                    {
                        return;
                    }
                    // Serialize the final write with delete. A failed retry must never recreate
                    // a record the user removed after seeing Interrupted.
                    let row = draft_row(&manifest, Some(code));
                    if let Err(error) =
                        self.store
                            .write_meeting(&row, &[], &manifest.marker_offsets_ms(), true)
                    {
                        tracing::warn!(%error, "the interrupted record could not be stored");
                    }
                    inner.notice = Some(Notice::Interrupted);
                    inner.levels = [0.0, 0.0];
                    inner.progress = None;
                }
                self.reload_records();
                self.notify();
            }
            FinishOutcome::Empty => {
                let mut inner = self.lock();
                if inner.machine.state() != State::Stopping {
                    drop(inner);
                    return;
                }
                if inner.machine.generation() != generation {
                    return;
                }
                let _ = inner.machine.step(
                    generation,
                    meetings::Event::SealFailed {
                        error: ErrorCode::MicrophoneUnavailable,
                    },
                );
                inner.notice = Some(Notice::MicrophoneUnavailable);
                inner.levels = [0.0, 0.0];
                inner.progress = None;
                drop(inner);
                self.notify();
            }
        }
    }

    /// Recheck under the coordinator lock at retry admission, not just before reading
    /// scratch. A user may have deleted the interrupted row during that earlier read.
    fn retry_target_current(&self, id: &str, now: i64) -> bool {
        self.store.meeting(id).ok().flatten().is_some_and(|row| {
            row.state == RecordState::Interrupted
                && row.content_revision == 0
                && now.saturating_sub(row.ended_at_ms) <= meetings::AUDIO_RETENTION_MS as i64
        })
    }

    /// The processing run of one sealed (or draft) manifest. Every result is fenced on the
    /// generation and the cancel token.
    fn process_manifest(&self, mut manifest: Manifest, sealed: Option<Generation>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let retry = sealed.is_none();
        let cancel = CancelToken::new();
        let store = Arc::clone(&self.store);
        let scratch = self.scratch.clone();
        let inference = app.inference().clone();
        let (generation, pipeline) = {
            let mut inner = self.lock();
            if !inner.enabled
                || inner.scanning
                || inner.processing.is_some()
                || inner.imports.busy()
            {
                return;
            }
            let generation = inner.machine.generation();
            if let Some(sealed) = sealed {
                if sealed != generation || inner.machine.state() != State::Processing {
                    return;
                }
            } else {
                if !self.retry_target_current(&manifest.id, wall_now_ms()) {
                    inner.notice = Some(Notice::Interrupted);
                    drop(inner);
                    self.notify();
                    return;
                }
                if inner
                    .machine
                    .step(generation, meetings::Event::Retry)
                    .is_err()
                {
                    inner.notice = Some(Notice::Busy);
                    drop(inner);
                    self.notify();
                    return;
                }
            }
            inner.cancel_notes();
            inner.processing = Some(cancel.clone());
            inner.progress = Some((0, 1));
            inner.notice = None;
            (inner.machine.generation(), inner.pipeline.take())
        };
        let pipeline = if retry {
            pipeline_snapshot(&app, manifest.language)
        } else {
            pipeline.filter(|_| app.model_specs(manifest.language).is_some())
        };
        let Some(pipeline) = pipeline else {
            self.failed_processing(ErrorCode::ModelMissing, &manifest, generation);
            return;
        };
        manifest.model_id = pipeline.model.entry.id.to_owned();
        self.notify();
        let fail_manifest = manifest.clone();
        let host = app.host();
        let arc = self.arc();
        let worker = std::thread::Builder::new()
            .name("murmur-meeting-process".into())
            .spawn(move || {
                let outcome = process(
                    &inference,
                    &scratch,
                    &manifest,
                    &pipeline,
                    &cancel,
                    arc.as_ref(),
                );
                let outcome = if cancel.is_cancelled() {
                    ProcessOutcome::Unusable(ErrorCode::Shutdown)
                } else {
                    outcome
                };
                match outcome {
                    ProcessOutcome::Turned(turns) => {
                        let warnings = manifest_warnings(&manifest);
                        let state = record_state(&warnings);
                        let row = finished_row(&manifest, state, &warnings, None);
                        let commit =
                            store.write_meeting(&row, &turns, &manifest.marker_offsets_ms(), retry);
                        match commit {
                            Ok(()) => {
                                // Only after the commit: the audio is no longer needed.
                                let _ = scratch.delete(&manifest.id);
                                if let Some(meetings) = &arc {
                                    meetings.committed(&manifest.id, state, generation);
                                }
                            }
                            Err(error) => {
                                tracing::warn!(%error, "the meeting could not be stored");
                                if let Some(meetings) = &arc {
                                    meetings.failed_processing(
                                        ErrorCode::Storage,
                                        &manifest,
                                        generation,
                                    );
                                }
                            }
                        }
                    }
                    ProcessOutcome::Unusable(code) => {
                        if let Some(meetings) = &arc {
                            meetings.failed_processing(code, &manifest, generation);
                        }
                    }
                }
                if let Some(host) = host {
                    host.meetings_changed();
                }
            });
        match worker {
            Ok(worker) => {
                let mut inner = self.lock();
                if inner.machine.generation() == generation && inner.processing.is_some() {
                    inner.worker = Some(worker);
                }
            }
            Err(_) => self.failed_processing(ErrorCode::AsrFailed, &fail_manifest, generation),
        }
    }

    /// A processing run committed: Idle with a toast, and the new record selected.
    fn committed(&self, id: &str, state: RecordState, generation: Generation) {
        let mut inner = self.lock();
        if inner
            .machine
            .step(generation, meetings::Event::Processed)
            .is_err()
        {
            return;
        }
        inner.processing = None;
        inner.progress = None;
        inner.levels = [0.0, 0.0];
        inner.notice = Some(match state {
            RecordState::Partial => Notice::SavedPartial,
            _ => Notice::Saved,
        });
        inner.selected = Some(id.to_owned());
        drop(inner);
        self.reload_records();
        self.notify();
    }

    /// A processing run failed: the audio stays retryable and the record says why.
    fn failed_processing(&self, code: ErrorCode, manifest: &Manifest, generation: Generation) {
        {
            let mut inner = self.lock();
            if inner.machine.generation() != generation
                || inner.machine.state() != State::Processing
            {
                return;
            }
            // Serialize the final write with delete. A failed retry must never recreate
            // a record the user removed after seeing Interrupted.
            // Keep the draft row's reason current so the details pane can explain the retry.
            let row = draft_row(manifest, Some(code));
            if let Err(error) =
                self.store
                    .write_meeting(&row, &[], &manifest.marker_offsets_ms(), true)
            {
                tracing::warn!(%error, "the interrupted record could not be updated");
            }
            let _ = inner
                .machine
                .step(generation, meetings::Event::ProcessFailed { error: code });
            inner.processing = None;
            inner.progress = None;
            inner.levels = [0.0, 0.0];
            inner.notice = Some(Notice::from_code(code));
        }
        self.reload_records();
        self.notify();
    }

    /// Cancels a processing run (the Cancel button, disable, quit). The draft stays retryable.
    pub fn cancel_processing(&self) {
        let cancel = self.lock().processing.clone();
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
    }

    /// Retries an interrupted record the user picked. Never starts a capture.
    pub fn retry(&self, id: &str) {
        let check = self.retry_check(id);
        if !check.retryable {
            let mut inner = self.lock();
            inner.notice = Some(if check.model_missing {
                Notice::ModelMissing
            } else {
                Notice::Interrupted
            });
            drop(inner);
            self.notify();
            return;
        }
        match self.scratch.read(id) {
            Ok(mut manifest) => {
                // A retry re-reads a sealed or interrupted draft.
                if manifest.state == DraftState::Recording {
                    manifest.state = DraftState::Interrupted;
                }
                self.process_manifest(manifest, None);
                self.notify();
            }
            Err(error) => {
                tracing::warn!(%error, "the draft could not be read");
                let mut inner = self.lock();
                inner.notice = Some(Notice::Storage);
                drop(inner);
                self.notify();
            }
        }
    }

    /// Deletes a record and its audio. A failed cleanup says so; it never claims success.
    pub fn delete(&self, id: &str) -> bool {
        // Deleting the active draft during Retry could otherwise resurrect it at commit.
        let mut inner = self.lock();
        if inner.machine.state() == State::Processing || inner.scanning {
            inner.notice = Some(Notice::DeleteFailed);
            drop(inner);
            self.notify();
            return false;
        }
        let deleted = self.store.delete_meeting(id);
        if let Err(error) = deleted {
            tracing::warn!(%error, "the meeting record could not be deleted");
            inner.notice = Some(Notice::DeleteFailed);
            drop(inner);
            self.notify();
            return false;
        }
        if matches!(deleted, Ok(true)) {
            self.content_epoch
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
        let scratch = self.scratch.delete(id);
        if inner.selected.as_deref() == Some(id) {
            inner.cancel_notes();
            inner.selected = None;
        }
        let ok = deleted.is_ok() && scratch.is_ok();
        inner.notice = Some(if ok {
            Notice::Deleted
        } else {
            Notice::DeleteFailed
        });
        if let Err(error) = scratch {
            tracing::warn!(%error, "the meeting audio could not be deleted");
        }
        drop(inner);
        self.reload_records();
        self.notify();
        ok
    }

    /// Quitting: stop a live capture, keep what is usable, and fence processing.
    pub fn shutdown(&self) {
        self.set_enabled(false);
    }
}

/// What a seal produced.
enum FinishOutcome {
    /// Both tracks sealed and hold usable sound.
    Sealed { manifest: Manifest },
    /// Usable sound remains but the run ended early (a failure, a cancel, a quit).
    Draft { manifest: Manifest, code: ErrorCode },
    /// Nothing usable was captured.
    Empty,
}

/// Closes both sources, seals the tracks and writes the manifest. Runs on a blocking thread.
fn seal_session(
    scratch: &Scratch,
    mut session: Session,
    mut reason: Option<ErrorCode>,
) -> FinishOutcome {
    session.ticking.store(true, Ordering::Release);
    session.mic_control.cancel_pending();
    session.pause.cancel();
    let mut ticker_closed = true;
    if let Some(ticker) = session.ticker.take() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = ticker.join();
            let _ = tx.send(());
        });
        ticker_closed = rx.recv_timeout(SEAL_TIMEOUT).is_ok();
    }
    let mut pair_mac = None;
    let mut pair_mic = None;
    if let Some(job) = session.pause.job.take() {
        match job.finish() {
            Ok(PairResult::Closed(mic, mac)) => {
                pair_mic = Some(mic);
                pair_mac = Some(mac);
            }
            Ok(PairResult::Opened(Ok((mic, mac)))) => {
                mic.stop_input();
                mac.stop_input();
                let m = mic.stop(SEAL_TIMEOUT);
                let a = mac.stop_with_ack();
                if !m.closed || !a.closed {
                    reason = reason.or(Some(ErrorCode::SourceLost));
                }
            }
            Ok(PairResult::Opened(Err(_))) | Err(_) => {
                reason = reason.or(Some(ErrorCode::SourceLost))
            }
        }
    }
    let mut mic = session
        .mic
        .take()
        .map(|mic| (session.mic_control.index, mic.stop(SEAL_TIMEOUT)));
    if let Some(job) = session.mic_control.job.take() {
        match job.finish() {
            Ok(MicResult::Closed(sealed)) => mic = Some((session.mic_control.index, sealed)),
            Ok(MicResult::Opened(Ok(disarmed))) => {
                let sealed = disarmed.stop(SEAL_TIMEOUT);
                if !sealed.closed {
                    reason = reason.or(Some(ErrorCode::SourceLost));
                }
                // A stopped reopening never armed, so this reserved file is not admitted.
            }
            Ok(MicResult::Opened(Err(_))) | Err(_) => {
                reason = reason.or(Some(ErrorCode::SourceLost));
            }
        }
    }
    if let Some(sealed) = pair_mic {
        mic = Some((session.mic_control.index, sealed));
    }
    let mac_sealed = pair_mac.or_else(|| session.mac.take().map(SystemAudio::stop_with_ack));
    // Unadmitted pair files are never promoted by Stop or interrupted Resume.
    let pair_admitted = session
        .manifest
        .segments(Source::MacAudio)
        .any(|s| s.index == session.pause.mac_index && s.index > 0);
    let mac_stats = if session.pause.mode == PauseMode::Resuming && !pair_admitted {
        if let Some((_, m)) = mic.take()
            && !m.closed
        {
            reason = reason.or(Some(ErrorCode::SourceLost));
        }
        if let Some(a) = mac_sealed
            && !a.closed
        {
            reason = reason.or(Some(ErrorCode::SourceLost));
        }
        None
    } else if session.pause.mac_index > 0 || session.pause.mode != PauseMode::Live {
        if let Some(mac) = mac_sealed
            && let Err(error) = record_mac_stop(&mut session.manifest, session.pause.mac_index, mac)
        {
            reason = reason.or(Some(error));
        }
        None
    } else {
        Some(mac_sealed.map_or_else(TrackStats::empty, |mac| mac_seal_stats(mac, &mut reason)))
    };
    drop(session.lease.take());
    if !ticker_closed {
        // A still-running checkpoint must not overwrite a newer final manifest.
        // Leave the last durable live checkpoint for the normal interrupted recovery.
        return FinishOutcome::Empty;
    }
    finish_session_tracks(scratch, session.manifest, mic, mac_stats, reason)
}

/// A usable PCM prefix does not imply that HAL released its capture. Keep
/// that prefix explicitly interrupted rather than publish a successful stop.
fn mac_seal_stats(mut sealed: SystemAudioStop, reason: &mut Option<ErrorCode>) -> TrackStats {
    if !sealed.closed {
        *reason = reason.or(Some(ErrorCode::SourceLost));
        if sealed.stats.error.is_none() {
            sealed.stats.error = Some("system audio close was not acknowledged".into());
        }
    }
    sealed.stats
}

#[cfg(test)]
fn finish_sealed_tracks(
    scratch: &Scratch,
    manifest: Manifest,
    mic: Option<crate::adapters::audio::MeetingMicStop>,
    mac_stats: TrackStats,
    reason: Option<ErrorCode>,
) -> FinishOutcome {
    finish_session_tracks(
        scratch,
        manifest,
        mic.map(|sealed| (0, sealed)),
        Some(mac_stats),
        reason,
    )
}

fn finish_session_tracks(
    scratch: &Scratch,
    mut manifest: Manifest,
    mic: Option<(u16, crate::adapters::audio::MeetingMicStop)>,
    mac_stats: Option<TrackStats>,
    mut reason: Option<ErrorCode>,
) -> FinishOutcome {
    let finalize_mac = mac_stats.is_some();
    if let Some(mac_stats) = mac_stats {
        if mac_stats.error.is_some()
            && !manifest.warnings.iter().any(|warning| {
                matches!(
                    warning,
                    Warning::SourceLost {
                        source: Source::MacAudio,
                        ..
                    }
                )
            })
        {
            manifest.warnings.push(Warning::SourceLost {
                source: Source::MacAudio,
                at_ms: mac_stats.duration_ms(),
            });
        }
        let mut mac = track_info(Source::MacAudio, mac_stats);
        if mac.first_host_ns == 0 {
            mac.first_host_ns = manifest.track(Source::MacAudio).first_host_ns;
        }
        manifest.set_track(mac);
    }
    if let Some((index, sealed)) = mic
        && let Err(error) = record_mic_stop(&mut manifest, index, sealed)
    {
        reason = reason.or(Some(error));
    }
    // If a close owner did not report before the deadline, recover both
    // unfinished initial files. Later reservations never authorize raw lengths.
    let recover_mic = !manifest.initial_count_final(Source::Microphone);
    let recover_mac = !finalize_mac && !manifest.initial_count_final(Source::MacAudio);
    if (recover_mic || recover_mac)
        && reason.is_some()
        && manifest.state == DraftState::Recording
        && let Ok(mut recovered) = scratch.read(&manifest.id)
        && scratch.recover(&mut recovered).is_ok()
    {
        for (source, recover) in [
            (Source::Microphone, recover_mic),
            (Source::MacAudio, recover_mac),
        ] {
            if recover {
                let mut track = recovered.track(source);
                if track.first_host_ns == 0 {
                    track.first_host_ns = manifest.track(source).first_host_ns;
                }
                manifest.set_track(track);
                manifest.finalize_initial_count(source);
            }
        }
        manifest.align();
    }
    // Finalize only the system track here; earlier mic segments have already
    // normalized their transport gaps and must not be trimmed a second time.
    if finalize_mac {
        manifest.align();
        let mut mac = manifest.track(Source::MacAudio);
        trim_gaps(&mut mac);
        manifest.set_track(mac);
        manifest.finalize_initial_count(Source::MacAudio);
    }
    manifest.clear_mic_reservation();
    // An unexpectedly shorter final segment is not allowed to regress a durable
    // checkpoint in normal capture. Explicit interrupted recovery may clamp it
    // against complete actual bytes before the draft is offered for retry.
    if matches!(reason, Some(ErrorCode::Storage | ErrorCode::SourceLost))
        && manifest.state == DraftState::Recording
        && !manifest.later_segments.is_empty()
    {
        let mut recovered = manifest.clone();
        if scratch.recover(&mut recovered).is_ok() {
            manifest = recovered;
        }
    }
    manifest.stop_reason = reason.map(|code| code.code().into());
    manifest.ended_at_ms = wall_now_ms();
    let usable = manifest.usable();
    manifest.state = if usable && reason.is_none() {
        DraftState::Sealed
    } else {
        DraftState::Interrupted
    };
    if !usable {
        manifest.state = DraftState::Interrupted;
        let _ = scratch.write_manifest(&manifest);
        return FinishOutcome::Empty;
    }
    if let Err(error) = scratch.write_manifest(&manifest) {
        tracing::warn!(%error, "the sealed manifest could not be written");
        return FinishOutcome::Empty;
    }
    match manifest.state {
        DraftState::Sealed => FinishOutcome::Sealed { manifest },
        _ => FinishOutcome::Draft {
            manifest,
            code: reason.unwrap_or(ErrorCode::Shutdown),
        },
    }
}

/// What one processing run produced.
enum ProcessOutcome {
    Turned(Vec<TurnRow>),
    /// Nothing usable: the reason a retry cannot work.
    Unusable(ErrorCode),
}

/// The half-open interval one window's text covers: the span the engine read, moved onto the
/// track's frame origin, clamped to the window, and never inverted. A turn therefore never claims
/// the window's silent lead-in as speech, and never points past the audio it came from.
fn turn_interval(cursor: u64, span: &Range<usize>, take: usize) -> (u64, u64) {
    let limit = cursor.saturating_add(u64::try_from(take).unwrap_or(0));
    let start = cursor
        .saturating_add(u64::try_from(span.start).unwrap_or(0))
        .min(limit);
    let end = cursor
        .saturating_add(u64::try_from(span.end).unwrap_or(0))
        .min(limit)
        .max(start);
    (start, end)
}

/// Reads the sealed tracks window by window and transcribes each one. Runs on its own thread.
fn process(
    inference: &Inference,
    scratch: &Scratch,
    manifest: &Manifest,
    pipeline: &Pipeline,
    cancel: &CancelToken,
    meetings: Option<&Arc<Meetings>>,
) -> ProcessOutcome {
    process_windows(scratch, manifest, pipeline, cancel, meetings, |request| {
        inference.meeting_window(request)
    })
}

/// One admitted window: live-meeting and imported-file recognition share the
/// exact local model/VAD request, dictionary, span, and formatting semantics.
fn recognize_window(
    window: &[f32],
    pipeline: &Pipeline,
    cancel: &CancelToken,
    recognize: &mut impl FnMut(
        MeetingWindowRequest,
    ) -> Result<Option<MeetingWindowText>, InferenceError>,
) -> Result<Option<(Range<usize>, String)>, ErrorCode> {
    let request = MeetingWindowRequest {
        pcm: window.to_vec(),
        language: pipeline.language,
        model: pipeline.model.clone(),
        vad: pipeline.vad.clone(),
        vocabulary: Arc::clone(&pipeline.vocabulary),
        cancel: cancel.clone(),
        deadline: WINDOW_TIMEOUT,
    };
    match recognize(request) {
        Ok(Some(window)) => {
            let opts = FormatOptions {
                remove_fillers: pipeline.remove_fillers,
                add_final_punctuation: pipeline.final_punctuation,
                apply_dictionary: pipeline.apply_dictionary,
            };
            let formatted = murmur_core::text::format(
                &window.raw.text,
                pipeline.language,
                &opts,
                &pipeline.dictionary,
            );
            Ok((!formatted.trim().is_empty()).then_some((window.span, formatted)))
        }
        Ok(None) => Ok(None),
        Err(InferenceError::Cancelled) => Err(ErrorCode::Shutdown),
        Err(InferenceError::ModelMissing) => Err(ErrorCode::ModelMissing),
        Err(InferenceError::Audio(_)) | Err(InferenceError::Engine(_)) => Err(ErrorCode::AsrFailed),
        Err(_) => Err(ErrorCode::AsrTimeout),
    }
}

/// One recognizer call never contains audio from two separate capture segments.
/// The injected recognizer is also used by synthetic tests of the exact PCM requests
/// and final timestamp/export path without opening a device or downloading models.
fn process_windows(
    scratch: &Scratch,
    manifest: &Manifest,
    pipeline: &Pipeline,
    cancel: &CancelToken,
    meetings: Option<&Arc<Meetings>>,
    mut recognize: impl FnMut(MeetingWindowRequest) -> Result<Option<MeetingWindowText>, InferenceError>,
) -> ProcessOutcome {
    let duration = manifest.duration_frames();
    if duration == 0 {
        return ProcessOutcome::Unusable(ErrorCode::AsrFailed);
    }
    let nominal = meetings::frame_at(meetings::SPLIT_NOMINAL_MS);
    let search = meetings::frame_at(meetings::SPLIT_SEARCH_MS);
    let estimated_windows = Source::ALL
        .iter()
        .flat_map(|source| manifest.segments(*source))
        .map(|segment| segment.track.usable_frames().div_ceil(nominal))
        .fold(0_u64, u64::saturating_add);
    let total = u32::try_from(estimated_windows).unwrap_or(u32::MAX).max(1);
    let mut done: u32 = 0;
    let mut turns: Vec<Turn> = Vec::new();
    for source in Source::ALL {
        let mut sequence = 0_u32;
        for segment in manifest.segments(source) {
            let mut cursor = segment.track.trim_frames;
            // A shorter or missing segment must never consume its healthy peer or
            // merge it with an intentional discontinuity.
            let end = segment.track.frames;
            while cursor < end {
                if cancel.is_cancelled() {
                    return ProcessOutcome::Unusable(ErrorCode::Shutdown);
                }
                let read_to = (cursor + nominal + search).min(end);
                let pcm = match scratch.read_segment_frames(&manifest.id, &segment, cursor, read_to)
                {
                    Ok(pcm) => pcm,
                    Err(error) => {
                        tracing::warn!(%error, "a meeting window could not be read");
                        return ProcessOutcome::Unusable(ErrorCode::Storage);
                    }
                };
                if pcm.is_empty() {
                    break;
                }
                let take = meetings::split_window(&pcm).clamp(1, pcm.len());
                let window = &pcm[..take];
                match recognize_window(window, pipeline, cancel, &mut recognize) {
                    Ok(Some((span, formatted))) => {
                        // Disk offsets include pre-roll; each segment maps onto
                        // the original shared clock rather than concatenation.
                        let session_cursor = segment.session_frame(cursor);
                        let (start, end) = turn_interval(session_cursor, &span, take);
                        turns.push(Turn {
                            source,
                            start_frame: start,
                            end_frame: end,
                            sequence,
                            text: formatted,
                        });
                        sequence = sequence.saturating_add(1);
                    }
                    Ok(None) => {}
                    Err(error) => return ProcessOutcome::Unusable(error),
                }
                cursor = cursor.saturating_add(u64::try_from(take).unwrap_or(0));
                done = done.saturating_add(1);
                if let Some(meetings) = meetings {
                    let mut inner = meetings.lock();
                    if cancel.is_cancelled() {
                        return ProcessOutcome::Unusable(ErrorCode::Shutdown);
                    }
                    inner.progress = Some((done, total.max(done)));
                    drop(inner);
                    meetings.notify();
                }
            }
        }
    }
    meetings::order_turns(&mut turns);
    let rows = turns
        .into_iter()
        .enumerate()
        .map(|(index, turn)| TurnRow {
            ordinal: meetings::TurnId(u32::try_from(index).unwrap_or(u32::MAX)),
            source: turn.source,
            start_frame: turn.start_frame,
            end_frame: turn.end_frame,
            text: turn.text,
        })
        .collect();
    ProcessOutcome::Turned(rows)
}

/// The typed warnings a sealed manifest implies: a source with no sound, and its gaps.
fn manifest_warnings(manifest: &Manifest) -> Vec<Warning> {
    let mut warnings = manifest.warnings.clone();
    for source in Source::ALL {
        if !manifest
            .segments(source)
            .any(|segment| segment.track.usable_frames() > 0)
        {
            warnings.push(Warning::SourceMissing { source });
            continue;
        }
        for segment in manifest.segments(source) {
            for (from, to) in &segment.track.gaps {
                warnings.push(Warning::Gap {
                    source,
                    from_ms: meetings::ms_at_frame(segment.offset_frames.saturating_add(*from)),
                    to_ms: meetings::ms_at_frame(segment.offset_frames.saturating_add(*to)),
                });
            }
        }
    }
    if manifest.duration_frames() >= meetings::frame_at(meetings::MAX_CAPTURE_MS)
        && !warnings.contains(&Warning::CapReached)
    {
        warnings.push(Warning::CapReached);
    }
    warnings
}

/// The scan's work, on the caller's thread: recover complete frames before checking the
/// audio's age (the opening manifest predates the end of the recording), then remove
/// the folders a committed record no longer needs. Idempotent: a second run changes nothing.
fn scan_drafts(store: &Store, scratch: &Scratch, now: i64) -> bool {
    let audio_cutoff = now - i64::try_from(meetings::AUDIO_RETENTION_MS).unwrap_or(0);
    let _ = store.clear_retired_scratch(scratch);
    let Ok(retained) = store.meeting_ids() else {
        return false;
    };
    for mut manifest in scratch.drafts() {
        if retained.contains(&manifest.id) {
            continue;
        }
        if manifest.state == DraftState::Recording && scratch.recover(&mut manifest).is_err() {
            // Do not drop a recording if recovery itself failed (e.g. low disk space).
            continue;
        }
        if manifest.state == DraftState::Preparing
            || !manifest.usable()
            || manifest.ended_at_ms < audio_cutoff
        {
            let _ = scratch.delete(&manifest.id);
            continue;
        }
        let row = draft_row(&manifest, Some(ErrorCode::Shutdown));
        if store
            .insert_meeting_with_markers(&row, &[], &manifest.marker_offsets_ms())
            .is_ok()
        {
            tracing::info!(meeting = %manifest.id, "a draft was kept as interrupted");
        }
    }
    let _ = scratch.cleanup(now, meetings::AUDIO_RETENTION_MS);
    if let Ok(rows) = store.interrupted_meetings() {
        for row in rows {
            if row.ended_at_ms < audio_cutoff {
                let _ = store.delete_meeting(&row.id);
                let _ = scratch.delete(&row.id);
            }
        }
    }
    // Transcript retention for meetings only: dictation history is untouched.
    let transcript_cutoff = library::cutoff(now);
    let import_changed = store
        .purge_imports_before(transcript_cutoff)
        .unwrap_or(false);
    let _ = store.purge_completed(now);
    let _ = store.clear_retired_scratch(scratch);
    // A committed record needs no audio: a folder left by a crash is debris.
    for manifest in scratch.drafts() {
        if let Ok(Some(row)) = store.meeting(&manifest.id)
            && row.state != RecordState::Interrupted
        {
            let _ = scratch.delete(&manifest.id);
        }
    }
    import_changed
}

/// The pipeline a retry or a recovered draft uses: the current settings for that record's
/// language, captured once so one run cannot straddle a settings change.
fn pipeline_snapshot(app: &App, language: Language) -> Option<Pipeline> {
    let settings = app.settings();
    let (model, vad) = app.model_specs(language)?;
    Some(Pipeline {
        language,
        apply_dictionary: !model.entry.capabilities.custom_vocabulary,
        dictionary: settings.dictionary.clone(),
        model,
        vad,
        vocabulary: app.scoped_vocabulary(language),
        remove_fillers: settings.remove_fillers,
        final_punctuation: settings.add_final_punctuation,
    })
}

/// The row a finished transcript becomes.
fn finished_row(
    manifest: &Manifest,
    state: RecordState,
    warnings: &[Warning],
    error: Option<ErrorCode>,
) -> MeetingRow {
    MeetingRow {
        id: manifest.id.clone(),
        schema_version: meetings::SCHEMA_VERSION,
        started_at_ms: manifest.started_at_ms,
        ended_at_ms: manifest.ended_at_ms,
        duration_ms: meetings::ms_at_frame(manifest.duration_frames()),
        title: None,
        state,
        language: manifest.language,
        model_id: manifest.model_id.clone(),
        warnings: warnings.to_vec(),
        error,
        // Read back from the turns subselect; the row the writer passes holds no count.
        turns: 0,
        content_revision: 0,
    }
}

fn draft_row(manifest: &Manifest, error: Option<ErrorCode>) -> MeetingRow {
    finished_row(
        manifest,
        RecordState::Interrupted,
        &manifest_warnings(manifest),
        error,
    )
}

/// The list's view of one row.
fn summary(row: &MeetingRow) -> Summary {
    Summary {
        id: row.id.clone(),
        started_at_ms: row.started_at_ms,
        ended_at_ms: row.ended_at_ms,
        duration_ms: row.duration_ms,
        title: row.title.clone(),
        state: row.state,
        language: row.language,
        model_id: row.model_id.clone(),
        turns: row.turns,
        content_revision: row.content_revision,
        warnings: row.warnings.clone(),
        error: row.error,
    }
}

/// A local date and time for the header and the default title.
fn local_datetime(epoch_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    match Local.timestamp_millis_opt(epoch_ms).single() {
        Some(time) => time.format("%Y-%m-%d %H:%M").to_string(),
        None => String::from("-"),
    }
}

#[cfg(test)]
mod tests;
