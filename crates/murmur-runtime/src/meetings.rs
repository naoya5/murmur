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

use crate::adapters::audio::{MeetingMic, MeetingMicConfig, open_meeting_microphone};
use crate::adapters::store::{MeetingRow, Store, StoreError, TurnRow};
use crate::adapters::system_audio::{self, SystemAudio};
use crate::adapters::track::TrackStats;
use crate::app::App;
use crate::host::Host;
use crate::inference::{Inference, InferenceError, MeetingWindowRequest};
use crate::meeting_scratch::{DraftState, Manifest, Scratch, TrackInfo, wall_now_ms};
use crate::mic_lease::{Holder, MicLease};
use crate::platform::macos;
use crate::task;

/// Longest the microphone permission prompt may hold a start (the contract's current bound).
const PERMISSION_TIMEOUT: Duration = Duration::from_secs(120);
/// Longest the two streams may take to close and seal.
const SEAL_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest one source may take to open (the tap, the aggregate, the device start).
const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
/// Longest one recognition window may take on the inference thread.
const WINDOW_TIMEOUT: Duration = Duration::from_secs(30);
/// How often the live session republishes the clock and levels.
const TICK: Duration = Duration::from_millis(100);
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
            ErrorCode::Unsupported
            | ErrorCode::SystemAudioUnavailable
            | ErrorCode::SystemAudioDenied => Notice::SystemAudioUnavailable,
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

/// Everything the Meetings screen draws, read in one go from memory.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub supported: bool,
    pub enabled: bool,
    pub state: State,
    /// UTC epoch milliseconds of the live or last capture's start.
    pub started_at_epoch_ms: i64,
    /// Monotonic length of the live capture.
    pub elapsed_ms: u64,
    /// One level per [`Source::ALL`] entry.
    pub levels: [f32; 2],
    /// Completed recognition windows and the total for this run.
    pub progress: Option<(u32, u32)>,
    pub error: Option<ErrorCode>,
    pub warnings: Vec<Warning>,
    pub records: Vec<Summary>,
    pub selected: Option<String>,
    pub notice: Option<Notice>,
    /// Interrupted drafts the enabled startup scan found.
    pub interrupted: u32,
}

/// One record's turns, for the details pane. The only read that returns a transcript.
#[derive(Debug, Clone)]
pub struct Detail {
    pub summary: Summary,
    pub turns: Vec<TurnRow>,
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
    mac: Option<SystemAudio>,
    manifest: Manifest,
    /// Held while the capture is live: the microphone is not available to a dictation.
    lease: Option<MicLease>,
    started_at: Instant,
    ticking: Arc<AtomicBool>,
    ticker: Option<JoinHandle<()>>,
}

/// Published state. One mutex, short critical sections, no I/O inside.
struct Inner {
    enabled: bool,
    supported: bool,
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
    processing: Option<CancelToken>,
    worker: Option<JoinHandle<()>>,
}

/// The Meetings feature's single owner.
pub struct Meetings {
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
            inner: Mutex::new(Inner {
                enabled: false,
                supported,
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
                processing: None,
                worker: None,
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

    pub fn supported(&self) -> bool {
        self.lock().supported
    }

    /// Turns the experiment on or off. On: Idle, then a background scan offers the interrupted
    /// drafts and applies retention. Off: a live capture stops and keeps its usable audio as an
    /// interrupted draft, a processing run is cancelled, then nothing of the feature runs.
    pub fn set_enabled(&self, enabled: bool) {
        let (was_enabled, supported) = {
            let mut inner = self.lock();
            let was_enabled = inner.enabled;
            if was_enabled == enabled {
                return;
            }
            inner.enabled = enabled;
            (was_enabled, inner.supported)
        };
        let _ = was_enabled;
        if enabled {
            self.stop_everything();
            let mut inner = self.lock();
            inner.machine = if supported {
                Machine::new(State::Idle)
            } else {
                let mut machine = Machine::new(State::Off);
                machine.set_unsupported();
                machine
            };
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
        inner.machine = Machine::new(State::Off);
        inner.records.clear();
        inner.selected = None;
        inner.interrupted = 0;
        inner.levels = [0.0, 0.0];
        inner.progress = None;
        drop(inner);
        self.notify();
    }

    /// Stops a live capture (keeping usable audio as a draft) and cancels processing.
    /// Stops a live capture and cancels processing, waiting (bounded) for the seal.
    /// Called from a blocking context: a disable or a quit must keep the audio it captured.
    fn stop_everything(&self) {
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
        if !self.lock().enabled {
            return;
        }
        let store = Arc::clone(&self.store);
        let scratch = self.scratch.clone();
        let Some(arc) = self.arc() else {
            return;
        };
        let _job = task::spawn_blocking(move || {
            scan_drafts(&store, &scratch, wall_now_ms());
            arc.reload_records();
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
        let rows = self.store.list_meetings(LIST_LIMIT).unwrap_or_default();
        let interrupted = rows
            .iter()
            .filter(|row| row.state == RecordState::Interrupted)
            .count();
        let mut inner = self.lock();
        inner.records = rows;
        inner.interrupted = u32::try_from(interrupted).unwrap_or(u32::MAX);
        if let Some(selected) = inner.selected.clone()
            && !inner.records.iter().any(|row| row.id == selected)
        {
            inner.selected = None;
        }
    }

    /// Asks the screen which record is open. Details are read on demand, never in the snapshot.
    pub fn select(&self, id: Option<String>) {
        self.lock().selected = id;
    }

    pub fn take_notice(&self) -> Option<Notice> {
        self.lock().notice.take()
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
        let records = inner.records.iter().map(summary).collect();
        Snapshot {
            supported: inner.supported,
            enabled: inner.enabled,
            state,
            started_at_epoch_ms: inner.started_at_epoch_ms,
            elapsed_ms,
            levels: inner.levels,
            progress: inner.progress,
            error: inner.machine.error(),
            warnings: inner.machine.warnings().to_vec(),
            records,
            selected: inner.selected.clone(),
            notice: inner.notice,
            interrupted: inner.interrupted,
        }
    }

    /// One record's turns. The shell calls this on a blocking thread when the selection changes.
    pub fn detail(&self, id: &str) -> Result<Option<Detail>, StoreError> {
        let Some(row) = self.store.meeting(id)? else {
            return Ok(None);
        };
        let turns = self.store.meeting_turns(id)?;
        Ok(Some(Detail {
            summary: summary(&row),
            turns,
        }))
    }

    /// The Markdown the copy button puts on the clipboard.
    pub fn markdown(&self, id: &str, japanese: bool) -> Result<String, String> {
        let row = self
            .store
            .meeting(id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "no such meeting".to_owned())?;
        let rows = self
            .store
            .meeting_turns(id)
            .map_err(|error| error.to_string())?;
        let turns: Vec<Turn> = rows
            .into_iter()
            .enumerate()
            .map(|(index, row)| Turn {
                source: row.source,
                start_frame: row.start_frame,
                end_frame: row.end_frame,
                sequence: u32::try_from(index).unwrap_or(u32::MAX),
                text: row.text,
            })
            .collect();
        // The stored order is the commit order; the copied transcript follows the clock.
        let mut turns = turns;
        meetings::order_turns(&mut turns);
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
        if !app.settings().meetings_enabled {
            return;
        }
        let mut inner = self.lock();
        if !inner.supported {
            inner.notice = Some(Notice::SystemAudioUnavailable);
            drop(inner);
            self.notify();
            return;
        }
        if !inner.machine.state().accepts_start() {
            inner.notice = Some(Notice::Busy);
            drop(inner);
            self.notify();
            return;
        }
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
        // The microphone is shared with dictation, translation and annotations.
        let Some(lease) = app.mic_lease().try_acquire(Holder::Meeting) else {
            inner.notice = Some(Notice::Busy);
            drop(inner);
            self.notify();
            return;
        };
        let id = uuid::Uuid::new_v4().to_string();
        let started_at_ms = wall_now_ms();
        let mut manifest = Manifest::new(
            id.clone(),
            started_at_ms,
            settings.language,
            model.entry.id.to_owned(),
        );
        manifest.state = DraftState::Recording;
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
            let permission = tokio::time::timeout(PERMISSION_TIMEOUT, macos::request_microphone())
                .await
                .unwrap_or(macos::Permission::Denied);
            if permission != macos::Permission::Granted || !arc.is_starting(generation) {
                arc.fail_start(&id, generation, ErrorCode::MicrophoneDenied);
                return;
            }
            let mac_path = scratch.track_path(&id, Source::MacAudio);
            let check = Arc::clone(&arc);
            let mac = tokio::time::timeout(
                OPEN_TIMEOUT + Duration::from_secs(5),
                task::spawn_blocking(move || {
                    let tone_path = mac_path.with_file_name("output-check.wav");
                    let mac = SystemAudio::open(mac_path).ok()?;
                    mac.verify_output(&tone_path, || !check.is_starting(generation))
                        .then_some(mac)
                }),
            )
            .await;
            let Ok(Ok(Some(mac))) = mac else {
                arc.fail_start(&id, generation, ErrorCode::SystemAudioUnavailable);
                return;
            };
            if !arc.is_starting(generation) {
                drop(mac);
                arc.fail_start(&id, generation, ErrorCode::Shutdown);
                return;
            }
            let mic_path = scratch.track_path(&id, Source::Microphone);
            let open = task::spawn_blocking(move || {
                // Move the lease into the open job so a timeout cannot release it early.
                let mic = open_meeting_microphone(
                    MeetingMicConfig {
                        device,
                        path: mic_path,
                    },
                    Box::new(|_event| {}),
                );
                (mic, lease)
            });
            match tokio::time::timeout(OPEN_TIMEOUT, open).await {
                Ok(Ok((Ok(mic), lease))) => {
                    arc.sources_ready(id, mic, mac, manifest, generation, lease);
                }
                _ => {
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
        manifest: Manifest,
        generation: Generation,
        lease: MicLease,
    ) {
        let mut inner = self.lock();
        if !inner.enabled
            || inner.machine.state() != State::Starting
            || inner.machine.generation() != generation
        {
            drop(inner);
            let _ = mic.stop(SEAL_TIMEOUT);
            let _ = mac.stop();
            let _ = self.scratch.delete(&id);
            drop(lease);
            return;
        }
        mac.arm();
        for source in Source::ALL {
            let _ = inner
                .machine
                .step(generation, meetings::Event::SourceReady { source });
        }
        debug_assert_eq!(inner.machine.state(), State::Recording);
        let ticking = Arc::new(AtomicBool::new(false));
        let ticker = self.spawn_ticker(id.clone(), Arc::clone(&ticking));
        tracing::info!(
            meeting = %id,
            mic_hz = mic.source_rate(),
            mac_hz = mac.source_rate(),
            "both meeting sources are live"
        );
        inner.session = Some(Session {
            id,
            mic: Some(mic),
            mac: Some(mac),
            manifest,
            lease: Some(lease),
            started_at: Instant::now(),
            ticking,
            ticker,
        });
        inner.levels = [0.0, 0.0];
        inner.progress = None;
        drop(inner);
        self.notify();
    }

    /// The tick thread: republishes the clock and levels at 10 Hz, watches both sources once a
    /// second, and stops the capture at the cap.
    fn spawn_ticker(&self, id: String, ticking: Arc<AtomicBool>) -> Option<JoinHandle<()>> {
        let arc = self.arc()?;
        std::thread::Builder::new()
            .name("murmur-meeting-tick".into())
            .spawn(move || {
                let mut last_health = Instant::now();
                while !ticking.load(Ordering::Acquire) {
                    std::thread::sleep(TICK);
                    let state = arc.lock().machine.state();
                    if state != State::Recording {
                        break;
                    }
                    if last_health.elapsed() >= HEALTH_EVERY {
                        last_health = Instant::now();
                        let lost = {
                            let guard = arc.lock();
                            let Some(session) = guard.session.as_ref() else {
                                break;
                            };
                            (
                                session.mic.as_ref().is_some_and(MeetingMic::lost),
                                session.mac.as_ref().is_some_and(|mac| !mac.alive()),
                            )
                        };
                        if lost.0 {
                            arc.source_lost(Source::Microphone);
                        }
                        if lost.1 {
                            arc.source_lost(Source::MacAudio);
                        }
                    }
                    let elapsed_ms = {
                        let guard = arc.lock();
                        guard
                            .session
                            .as_ref()
                            .map(|session| {
                                u64::try_from(session.started_at.elapsed().as_millis())
                                    .unwrap_or(u64::MAX)
                            })
                            .unwrap_or(0)
                    };
                    if elapsed_ms >= meetings::MAX_CAPTURE_MS {
                        tracing::info!(meeting = %id, "the meeting reached the one hour cap");
                        arc.stop_at_limit();
                        break;
                    }
                    arc.notify();
                }
            })
            .ok()
    }

    /// Marks a source lost for the live capture: a warning, and the gap stays in the track.
    fn source_lost(&self, source: Source) {
        let mut inner = self.lock();
        if inner.machine.state() != State::Recording {
            return;
        }
        let generation = inner.machine.generation();
        let at_ms = inner
            .session
            .as_ref()
            .map(|session| u64::try_from(session.started_at.elapsed().as_millis()).unwrap_or(0))
            .unwrap_or(0);
        let _ = inner
            .machine
            .step(generation, meetings::Event::SourceLost { source, at_ms });
        inner.notice = Some(Notice::SourceLost(source));
        drop(inner);
        self.notify();
    }

    /// Stops the live capture (the Stop button, the tray). Idempotent.
    pub fn stop(&self) {
        self.stop_with(None, false);
    }

    /// Stops the capture. `reason` is `Some` when the run ends for a reason other than the
    /// button (a disable, a quit): the audio is still kept, as an interrupted draft. `inline`
    /// seals on this thread (a blocking context that must not return before the audio is safe).
    fn stop_with(&self, reason: Option<ErrorCode>, inline: bool) {
        let session = {
            let mut inner = self.lock();
            if matches!(inner.machine.state(), State::Starting | State::Recording) {
                let generation = inner.machine.generation();
                let _ = inner.machine.step(generation, meetings::Event::Stop);
            }
            inner.session.take()
        };
        let Some(session) = session else {
            return;
        };
        tracing::info!(
            meeting = %session.id,
            interrupted = reason.is_some(),
            "sealing the meeting capture"
        );
        if inline {
            let outcome = seal_session(&self.scratch, session, reason);
            self.apply_seal(outcome);
            return;
        }
        let scratch = self.scratch.clone();
        let arc = self.arc();
        let _job = task::spawn_blocking(move || {
            let outcome = seal_session(&scratch, session, reason);
            if let Some(meetings) = arc {
                meetings.apply_seal(outcome);
            }
        });
        self.notify();
    }

    /// The cap reached: stops like the button does, with an explanation.
    fn stop_at_limit(&self) {
        {
            let mut inner = self.lock();
            if inner.machine.state() != State::Recording {
                return;
            }
            inner.notice = Some(Notice::StoppedAtLimit);
            let generation = inner.machine.generation();
            let _ = inner.machine.step(
                generation,
                meetings::Event::SourceLost {
                    source: Source::MacAudio,
                    at_ms: meetings::MAX_CAPTURE_MS,
                },
            );
        }
        self.stop();
    }

    /// What a sealed capture becomes: a record to process, a draft, or nothing.
    fn apply_seal(&self, outcome: FinishOutcome) {
        match outcome {
            FinishOutcome::Sealed { manifest } => {
                let mut inner = self.lock();
                if inner.machine.state() != State::Stopping {
                    drop(inner);
                    return;
                }
                let generation = inner.machine.generation();
                let _ = inner.machine.step(generation, meetings::Event::Sealed);
                drop(inner);
                self.process_manifest(manifest, false);
            }
            FinishOutcome::Draft { manifest, code } => {
                {
                    let mut inner = self.lock();
                    if inner.machine.state() != State::Stopping {
                        drop(inner);
                        return;
                    }
                    let generation = inner.machine.generation();
                    let _ = inner
                        .machine
                        .step(generation, meetings::Event::Draft { error: code });
                    inner.notice = Some(Notice::Interrupted);
                    inner.levels = [0.0, 0.0];
                    inner.progress = None;
                }
                let row = draft_row(&manifest, Some(code));
                if let Err(error) = self.store.complete_meeting(&row, &[]) {
                    tracing::warn!(%error, "the interrupted record could not be stored");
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
                let generation = inner.machine.generation();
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

    /// The processing run of one sealed (or draft) manifest. Every result is fenced on the
    /// generation and the cancel token.
    fn process_manifest(&self, manifest: Manifest, retry: bool) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        if app.model_specs(manifest.language).is_none() {
            let mut inner = self.lock();
            inner.notice = Some(Notice::ModelMissing);
            drop(inner);
            self.notify();
            return;
        }
        let pipeline = match self.lock().pipeline.clone() {
            Some(pipeline) => pipeline,
            None => match pipeline_snapshot(&app, manifest.language) {
                Some(pipeline) => pipeline,
                None => {
                    let mut inner = self.lock();
                    inner.notice = Some(Notice::ModelMissing);
                    drop(inner);
                    self.notify();
                    return;
                }
            },
        };
        let cancel = CancelToken::new();
        let store = Arc::clone(&self.store);
        let scratch = self.scratch.clone();
        let inference = app.inference().clone();
        let generation = {
            let mut inner = self.lock();
            if retry && inner.machine.state() == State::Interrupted {
                let generation = inner.machine.generation();
                let _ = inner.machine.step(generation, meetings::Event::Retry);
            }
            inner.processing = Some(cancel.clone());
            inner.progress = Some((0, 1));
            inner.machine.generation()
        };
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
                match outcome {
                    ProcessOutcome::Turned(turns) => {
                        let warnings = manifest_warnings(&manifest);
                        let state = record_state(&warnings);
                        let row = finished_row(&manifest, state, &warnings, None);
                        let commit = if retry {
                            store.complete_meeting(&row, &turns)
                        } else {
                            store.insert_meeting(&row, &turns)
                        };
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
            })
            .ok();
        let mut inner = self.lock();
        inner.worker = worker;
    }

    /// A processing run committed: Idle with a toast, and the new record selected.
    fn committed(&self, id: &str, state: RecordState, generation: Generation) {
        let mut inner = self.lock();
        if inner.machine.generation() != generation {
            return;
        }
        let _ = inner.machine.step(generation, meetings::Event::Processed);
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
            if inner.machine.generation() != generation {
                return;
            }
            let _ = inner
                .machine
                .step(generation, meetings::Event::ProcessFailed { error: code });
            inner.processing = None;
            inner.progress = None;
            inner.levels = [0.0, 0.0];
            inner.notice = Some(Notice::from_code(code));
        }
        // Keep the draft row's reason current so the details pane can explain the retry.
        let row = draft_row(manifest, Some(code));
        if let Err(error) = self.store.complete_meeting(&row, &[]) {
            tracing::warn!(%error, "the interrupted record could not be updated");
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
                self.process_manifest(manifest, true);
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
    pub fn delete(&self, id: &str) {
        let deleted = self.store.delete_meeting(id);
        let scratch = self.scratch.delete(id);
        let mut inner = self.lock();
        if inner.selected.as_deref() == Some(id) {
            inner.selected = None;
        }
        let ok = deleted.is_ok() && scratch.is_ok();
        inner.notice = Some(if ok {
            Notice::Deleted
        } else {
            Notice::DeleteFailed
        });
        if let Err(error) = deleted {
            tracing::warn!(%error, "the meeting record could not be deleted");
        }
        if let Err(error) = scratch {
            tracing::warn!(%error, "the meeting audio could not be deleted");
        }
        drop(inner);
        self.reload_records();
        self.notify();
    }

    /// Quitting: stop a live capture, keep what is usable, and fence processing.
    pub fn shutdown(&self) {
        self.stop_everything();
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
    reason: Option<ErrorCode>,
) -> FinishOutcome {
    session.ticking.store(true, Ordering::Release);
    if let Some(ticker) = session.ticker.take() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = ticker.join();
            let _ = tx.send(());
        });
        let _ = rx.recv_timeout(SEAL_TIMEOUT);
    }
    let mic_stats = match session.mic.take() {
        Some(mic) => mic.stop(SEAL_TIMEOUT),
        None => TrackStats::empty(),
    };
    let mac_stats = match session.mac.take() {
        Some(mac) => mac.stop(),
        None => TrackStats::empty(),
    };
    // Both streams are down: the microphone lease goes with them.
    drop(session.lease.take());
    let mut manifest = session.manifest.clone();
    let origin = mic_stats.first_host_ns.max(mac_stats.first_host_ns);
    let mut tracks = Vec::new();
    for (source, stats) in [
        (Source::Microphone, mic_stats),
        (Source::MacAudio, mac_stats),
    ] {
        // Frames captured before both sources were live belong to neither track.
        let trim = if origin > stats.first_host_ns && stats.first_host_ns > 0 {
            meetings::frame_at((origin - stats.first_host_ns) / 1_000_000)
        } else {
            0
        };
        let gaps: Vec<(u64, u64)> = stats
            .gaps
            .iter()
            .filter_map(|(from, to)| {
                let from = from.saturating_sub(trim);
                let to = to.saturating_sub(trim);
                (to > from).then_some((from, to))
            })
            .collect();
        tracks.push(TrackInfo {
            source,
            frames: stats.frames,
            trim_frames: trim.min(stats.frames),
            first_host_ns: stats.first_host_ns,
            last_host_ns: stats.last_host_ns,
            drift_ms: stats.drift_ms,
            gaps,
        });
    }
    manifest.tracks = tracks;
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
    let duration = manifest.duration_frames();
    if duration == 0 {
        return ProcessOutcome::Unusable(ErrorCode::AsrFailed);
    }
    let nominal = meetings::frame_at(meetings::SPLIT_NOMINAL_MS);
    let search = meetings::frame_at(meetings::SPLIT_SEARCH_MS);
    let per_source = duration.div_ceil(nominal).max(1);
    let total = u32::try_from(per_source.saturating_mul(2))
        .unwrap_or(u32::MAX)
        .max(1);
    let mut done: u32 = 0;
    let mut turns: Vec<Turn> = Vec::new();
    for source in Source::ALL {
        let track = manifest.track(source);
        let mut cursor = track.trim_frames;
        let end = track.trim_frames.saturating_add(duration);
        let mut sequence = 0_u32;
        while cursor < end {
            if cancel.is_cancelled() {
                return ProcessOutcome::Unusable(ErrorCode::Shutdown);
            }
            let read_to = (cursor + nominal + search).min(end);
            let pcm = match scratch.read_frames(&manifest.id, source, cursor, read_to) {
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
            let request = MeetingWindowRequest {
                pcm: window.to_vec(),
                language: pipeline.language,
                model: pipeline.model.clone(),
                vad: pipeline.vad.clone(),
                vocabulary: Arc::clone(&pipeline.vocabulary),
                cancel: cancel.clone(),
                deadline: WINDOW_TIMEOUT,
            };
            match inference.meeting_window(request) {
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
                    if !formatted.trim().is_empty() {
                        // Disk offsets include pre-roll; displayed turns use the shared origin.
                        let session_cursor = cursor.saturating_sub(track.trim_frames);
                        let (start, end) = turn_interval(session_cursor, &window.span, take);
                        turns.push(Turn {
                            source,
                            start_frame: start,
                            end_frame: end,
                            sequence,
                            text: formatted,
                        });
                        sequence = sequence.saturating_add(1);
                    }
                }
                Ok(None) => {}
                Err(InferenceError::Cancelled) => {
                    return ProcessOutcome::Unusable(ErrorCode::Shutdown);
                }
                Err(InferenceError::ModelMissing) => {
                    return ProcessOutcome::Unusable(ErrorCode::ModelMissing);
                }
                Err(InferenceError::Audio(_)) | Err(InferenceError::Engine(_)) => {
                    return ProcessOutcome::Unusable(ErrorCode::AsrFailed);
                }
                Err(_) => return ProcessOutcome::Unusable(ErrorCode::AsrTimeout),
            }
            cursor = cursor.saturating_add(u64::try_from(take).unwrap_or(0));
            done = done.saturating_add(1);
            if let Some(meetings) = meetings {
                meetings.lock().progress = Some((done, total));
            }
        }
    }
    meetings::order_turns(&mut turns);
    let rows = turns
        .into_iter()
        .map(|turn| TurnRow {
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
    let mut warnings = Vec::new();
    for source in Source::ALL {
        let track = manifest.track(source);
        if track.usable_frames() == 0 {
            warnings.push(Warning::SourceMissing { source });
            continue;
        }
        for (from, to) in &track.gaps {
            warnings.push(Warning::Gap {
                source,
                from_ms: meetings::ms_at_frame(*from),
                to_ms: meetings::ms_at_frame(*to),
            });
        }
    }
    if manifest.duration_frames() >= meetings::frame_at(meetings::MAX_CAPTURE_MS) {
        warnings.push(Warning::CapReached);
    }
    warnings
}

/// The scan's work, on the caller's thread: retention first, then the drafts a crash left, then
/// the folders a committed record no longer needs. Idempotent: a second run changes nothing.
fn scan_drafts(store: &Store, scratch: &Scratch, now: i64) {
    // Expired or unreadable scratch first: such a draft cannot be retried anyway.
    let _ = scratch.cleanup(now, meetings::AUDIO_RETENTION_MS);
    let audio_cutoff = now - i64::try_from(meetings::AUDIO_RETENTION_MS).unwrap_or(0);
    let retained = store.meeting_ids().unwrap_or_default();
    for manifest in scratch.drafts() {
        if retained.contains(&manifest.id) {
            continue;
        }
        let row = draft_row(&manifest, Some(ErrorCode::Shutdown));
        if store.insert_meeting(&row, &[]).is_ok() {
            tracing::info!(meeting = %manifest.id, "a draft was kept as interrupted");
        }
    }
    if let Ok(rows) = store.interrupted_meetings() {
        for row in rows {
            if row.ended_at_ms < audio_cutoff {
                let _ = store.delete_meeting(&row.id);
                let _ = scratch.delete(&row.id);
            }
        }
    }
    // Transcript retention for meetings only: dictation history is untouched.
    let transcript_cutoff = now - i64::try_from(meetings::TRANSCRIPT_RETENTION_MS).unwrap_or(0);
    if let Ok(ids) = store.purge_meetings_before(transcript_cutoff) {
        for id in ids {
            let _ = scratch.delete(&id);
        }
    }
    // A committed record needs no audio: a folder left by a crash is debris.
    for manifest in scratch.drafts() {
        if let Ok(Some(row)) = store.meeting(&manifest.id)
            && row.state != RecordState::Interrupted
        {
            let _ = scratch.delete(&manifest.id);
        }
    }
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
