//! The inference thread: one OS thread that owns the speech engine, the loaded model and the VAD.
//!
//! One inference thread: jobs arrive on a channel; one request at a time. The model stays
//! loaded between recordings (speed is the first principle). This file depends only on the core
//! ports, so any engine adapter plugs in through the two factory functions given to `spawn`.
//!
//! A transcription: VAD regions -> `core::pipeline::plan` -> the engine on each chunk (cancel is
//! checked between chunks and inside the engine) -> `pipeline::join_texts` -> hallucination filter.
//!
//! S1, streaming: while a recording runs, its audio is pushed here piece by piece (`stream_tap`).
//! The streaming VAD makes regions final as the silences arrive, `pipeline::IncrementalPlan` packs
//! them into the same chunks the offline plan would cut, and each closed chunk is transcribed at
//! once, between the pushes. At stop, `stream_finish` transcribes only the tail. A recording that
//! fits in one chunk (30 s) discards the partial work and transcribes the whole buffer at stop:
//! the same full context the offline path gives short dictations, without a second Silero pass
//! over the recording. Any streaming error falls back to the offline path.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use murmur_core::Language;
use murmur_core::catalog::Family;
use murmur_core::pipeline::{self, Finish, IncrementalPlan, Plan};
use murmur_core::ports::{
    CancelToken, EngineError, ModelSpec, RawTranscript, SpeechEngine, SpeechRegion,
    TranscribeOptions, VoiceDetector,
};
use murmur_core::settings::DictionaryEntry;
use murmur_core::text;
use tokio::sync::oneshot;

/// Creates an engine for a model family. Called on the inference thread.
pub type EngineFactory = fn(Family) -> Box<dyn SpeechEngine>;
/// Loads a voice detector from its model file. Called on the inference thread.
pub type VadFactory = fn(&ModelSpec) -> Result<Box<dyn VoiceDetector>, EngineError>;

pub struct TranscribeRequest {
    pub haas_offline: murmur_core::settings::HaasOffline,
    pub pcm: Arc<Vec<f32>>,
    pub language: Language,
    pub model: ModelSpec,
    pub vad: ModelSpec,
    pub vocabulary: Arc<[DictionaryEntry]>,
    pub cancel: CancelToken,
}

/// Voice activity over a finished recording (annotations: the plan needs the speech spans first).
pub struct RegionsRequest {
    pub pcm: Arc<Vec<f32>>,
    pub vad: ModelSpec,
    pub cancel: CancelToken,
}

/// Transcription of given sample ranges, one text each (annotations: one range per segment).
pub struct RangesRequest {
    pub pcm: Arc<Vec<f32>>,
    pub ranges: Vec<Range<usize>>,
    pub language: Language,
    pub model: ModelSpec,
    pub vocabulary: Arc<[DictionaryEntry]>,
    pub cancel: CancelToken,
}

/// One raw text per requested range (empty when the model heard nothing there).
#[derive(Debug)]
pub struct RangesOutput {
    pub texts: Vec<RawTranscript>,
    pub asr_ms: u64,
    pub model_id: &'static str,
    pub custom_vocabulary: bool,
}

/// One streaming transcription (S1); the controller uses the session id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StreamId(pub u64);

/// What a stream needs before the first push. The vocabulary is read once here and used for
/// every chunk of the recording, the tail included.
#[derive(Clone, Copy)]
pub struct HaasLiveOptions {
    pub method: murmur_core::settings::HaasLive,
    pub latency: murmur_core::settings::HaasLatency,
    pub offline: murmur_core::settings::HaasOffline,
}

pub struct StreamRequest {
    pub haas_live: Option<HaasLiveOptions>,
    pub language: Language,
    pub model: ModelSpec,
    pub vad: ModelSpec,
    pub vocabulary: Arc<[DictionaryEntry]>,
    pub cancel: CancelToken,
}

/// One bounded window of a sealed meeting track, transcribed on the background lane.
/// The window is already the audio one engine call carries (at most 15 s).
pub struct MeetingWindowRequest {
    pub pcm: Vec<f32>,
    pub language: Language,
    pub model: ModelSpec,
    pub vad: ModelSpec,
    pub vocabulary: Arc<[DictionaryEntry]>,
    pub cancel: CancelToken,
    /// How long the caller waits for the answer (a started engine call is not preemptible).
    pub deadline: Duration,
}

/// One transcribed meeting window: the text, and the frames of the window it came from.
pub struct MeetingWindowText {
    pub raw: RawTranscript,
    /// The voice activity span the engine read, or the whole window when the detector had nothing
    /// to say. A turn's interval comes from here, so a silent lead-in is not credited as speech.
    pub span: Range<usize>,
}

/// Samples appended to a recording, called on the audio converter thread.
pub type PcmTap = Box<dyn Fn(&[f32]) + Send + Sync>;

#[derive(Debug)]
pub struct InferenceOutput {
    /// True only when the exact Core ML stream completed, never on offline recovery.
    pub native_haas_live: bool,
    /// `None` when there was no speech (VAD found none, or the text was a known hallucination).
    pub raw: Option<RawTranscript>,
    /// Engine time the caller waited for: the whole transcription offline, the tail for a stream.
    pub asr_ms: u64,
    pub model_id: &'static str,
    /// The model applied the dictionary itself; the text rules then skip replacements.
    pub custom_vocabulary: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum InferenceError {
    #[error("the model for this language is not downloaded")]
    ModelMissing,
    #[error("model load failed: {0}")]
    ModelLoad(EngineError),
    #[error("engine failed: {0}")]
    Engine(EngineError),
    #[error("audio unavailable: {0}")]
    Audio(String),
    #[error("cancelled")]
    Cancelled,
    #[error("the inference thread has stopped")]
    Shutdown,
    #[error("the recognition window timed out")]
    Timeout,
}

type Reply = oneshot::Sender<Result<InferenceOutput, InferenceError>>;
type RegionsReply = oneshot::Sender<Result<Vec<SpeechRegion>, InferenceError>>;
type RangesReply = oneshot::Sender<Result<RangesOutput, InferenceError>>;

/// Audio that may wait while the worker is busy (an engine call, or a cold model load at the
/// start of a recording, which can take several seconds). 30 s is about 1.9 MB, so memory stays
/// bounded; beyond it the stream gives up and the stop uses the offline path.
const MAX_PENDING_SAMPLES: usize = murmur_core::SAMPLE_RATE_HZ as usize * 30;
const MAX_STREAM_SAMPLES: usize =
    murmur_core::SAMPLE_RATE_HZ as usize * murmur_core::session::MAX_RECORDING_MS as usize / 1000;

#[derive(Default)]
struct StreamBuffer {
    pcm: Vec<f32>,
    abandoned: bool,
}

impl StreamBuffer {
    fn append(&mut self, pcm: &[f32]) {
        if self.abandoned {
            return;
        }
        if pcm.len() > MAX_PENDING_SAMPLES.saturating_sub(self.pcm.len()) {
            self.abandoned = true;
            self.pcm = Vec::new();
        } else {
            self.pcm.extend_from_slice(pcm);
        }
    }
}

type SharedStreamBuffer = Arc<Mutex<StreamBuffer>>;

enum Job {
    Warm {
        model: ModelSpec,
        vad: ModelSpec,
    },
    Preload {
        model: ModelSpec,
        vad: ModelSpec,
    },
    Transcribe {
        req: TranscribeRequest,
        reply: Reply,
    },
    DetectRegions {
        req: RegionsRequest,
        reply: RegionsReply,
    },
    TranscribeRanges {
        req: RangesRequest,
        reply: RangesReply,
    },
    #[cfg(target_os = "macos")]
    EnrollHaas {
        model: ModelSpec,
        pcm: Vec<f32>,
        cancel: CancelToken,
        reply: oneshot::Sender<Result<crate::adapters::haas_profile::Voiceprint, EngineError>>,
    },
    #[cfg(target_os = "macos")]
    TranscribeHaasFocused {
        req: TranscribeRequest,
        voice: Arc<crate::adapters::haas_profile::Voiceprint>,
        reply: Reply,
    },
    StreamStart {
        id: StreamId,
        req: StreamRequest,
        buffer: SharedStreamBuffer,
    },
    /// The recording stopped: `req.pcm` is the complete audio, sample for sample what was pushed.
    StreamFinish {
        id: StreamId,
        req: TranscribeRequest,
        reply: Reply,
    },
    StreamCancel {
        id: StreamId,
    },
    /// A meeting window (background). Answers through a blocking channel: the caller is the
    /// meeting processing thread, not a tokio task.
    MeetingWindow {
        req: MeetingWindowRequest,
        // Limit preview audio even when an old caller has timed out or toggled captions off.
        preview: Option<tokio::sync::OwnedSemaphorePermit>,
        queued_at: Instant,
        reply: std::sync::mpsc::Sender<Result<Option<MeetingWindowText>, InferenceError>>,
    },
    /// Wakes the worker so it looks at the background lane, without taking the foreground lane.
    Wake,
    Unload,
    /// Answers once every job before it is done (tests and measurements).
    Sync(std::sync::mpsc::Sender<()>),
    /// Free everything and acknowledge (process exit: Metal aborts if a model is still loaded).
    Shutdown(std::sync::mpsc::Sender<()>),
}

#[derive(Clone, Copy)]
struct LoadedStatus {
    speaker_focus: bool,
    streaming: bool,
    id: &'static str,
    custom_vocabulary: bool,
}

/// Handle to the inference thread. Cheap to clone.
#[derive(Clone)]
pub struct Inference {
    tx: std::sync::mpsc::Sender<Job>,
    /// The background lane: meeting windows only. Never shares the foreground queue, so a
    /// meeting cannot push a dictation out of the way.
    background: std::sync::mpsc::Sender<Job>,
    preview: Arc<tokio::sync::Semaphore>,
    warm_pending: Arc<AtomicBool>,
    loaded: Arc<Mutex<Option<LoadedStatus>>>,
    /// When the worker last finished a job: the end of the model's latest use (S5).
    last_used: Arc<Mutex<Instant>>,
    stream_buffer: Arc<Mutex<Option<(StreamId, SharedStreamBuffer)>>>,
}

impl Inference {
    pub fn spawn(engines: EngineFactory, vads: VadFactory) -> Inference {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let (background, background_rx) = std::sync::mpsc::channel::<Job>();
        let loaded = Arc::new(Mutex::new(None));
        let worker_loaded = loaded.clone();
        let warm_pending = Arc::new(AtomicBool::new(false));
        let worker_warm_pending = warm_pending.clone();
        let last_used = Arc::new(Mutex::new(Instant::now()));
        let worker_last_used = last_used.clone();
        let spawned = thread::Builder::new()
            .name("inference".into())
            .spawn(move || {
                let mut worker = Worker {
                    engines,
                    vads,
                    engine: None,
                    vad: None,
                    stream: None,
                    #[cfg(target_os = "macos")]
                    haas_stream: None,
                    #[cfg(target_os = "macos")]
                    haas_idle: None,
                    loaded: worker_loaded,
                    warm_pending: worker_warm_pending,
                };
                let mut recheck = false;
                loop {
                    let job = if recheck {
                        Job::Wake
                    } else if worker.has_live_haas()
                        || worker.stream.as_ref().is_some_and(|s| !s.dead)
                    {
                        match rx.recv_timeout(Duration::from_millis(10)) {
                            Ok(job) => job,
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                                worker.poll_stream();
                                continue;
                            }
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    } else {
                        match rx.recv() {
                            Ok(job) => job,
                            Err(_) => break,
                        }
                    };
                    if let Job::Shutdown(ack) = job {
                        worker.unload_all();
                        let _ = ack.send(());
                        return;
                    }
                    // Even a wake must yield to foreground work already in the queue.
                    worker.handle(job);
                    // Foreground priority: every queued foreground job goes before the next
                    // background window.
                    while let Ok(queued) = rx.try_recv() {
                        if let Job::Shutdown(ack) = queued {
                            worker.unload_all();
                            let _ = ack.send(());
                            return;
                        }
                        if !matches!(queued, Job::Wake) {
                            worker.handle(queued);
                        }
                    }
                    // Multiple wakes may have coalesced. Recheck after every window, always
                    // draining the foreground again before serving the next one.
                    recheck = !worker.has_live_haas() && worker.serve_background(&background_rx);
                    worker.poll_stream();
                    if let Ok(mut at) = worker_last_used.lock() {
                        *at = Instant::now();
                    }
                }
                worker.unload_all();
            });
        if let Err(error) = spawned {
            // Without the thread every request fails with `Shutdown`; the app stays usable.
            tracing::error!(%error, "could not start the inference thread");
        }
        Inference {
            tx,
            background,
            preview: Arc::new(tokio::sync::Semaphore::new(1)),
            warm_pending,
            loaded,
            last_used,
            stream_buffer: Arc::new(Mutex::new(None)),
        }
    }

    /// Loads the model and the VAD in the background (no-op if already loaded).
    pub fn preload(&self, model: ModelSpec, vad: ModelSpec) {
        let _ = self.tx.send(Job::Preload { model, vad });
    }

    /// Touches the resident model and GPU while recording starts, without waiting. Coalesces
    /// queued and running warm-ups across handle clones; a later recording can warm again.
    pub fn warm(&self, model: ModelSpec, vad: ModelSpec) {
        if self
            .warm_pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        if self.tx.send(Job::Warm { model, vad }).is_err() {
            self.warm_pending.store(false, Ordering::Release);
        }
    }

    pub async fn transcribe(
        &self,
        req: TranscribeRequest,
    ) -> Result<InferenceOutput, InferenceError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Job::Transcribe { req, reply })
            .map_err(|_| InferenceError::Shutdown)?;
        rx.await.map_err(|_| InferenceError::Shutdown)?
    }

    /// The speech regions of a finished recording (annotations).
    pub async fn detect_regions(
        &self,
        req: RegionsRequest,
    ) -> Result<Vec<SpeechRegion>, InferenceError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Job::DetectRegions { req, reply })
            .map_err(|_| InferenceError::Shutdown)?;
        rx.await.map_err(|_| InferenceError::Shutdown)?
    }

    /// Transcribes each range on its own, in order (annotations: one per segment).
    pub async fn transcribe_ranges(
        &self,
        req: RangesRequest,
    ) -> Result<RangesOutput, InferenceError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Job::TranscribeRanges { req, reply })
            .map_err(|_| InferenceError::Shutdown)?;
        rx.await.map_err(|_| InferenceError::Shutdown)?
    }

    #[cfg(target_os = "macos")]
    pub(crate) async fn enroll_haas(
        &self,
        model: ModelSpec,
        pcm: Vec<f32>,
        cancel: CancelToken,
    ) -> Result<crate::adapters::haas_profile::Voiceprint, EngineError> {
        let (reply, result) = oneshot::channel();
        self.tx
            .send(Job::EnrollHaas {
                model,
                pcm,
                cancel,
                reply,
            })
            .map_err(|_| EngineError::Other("enrollment worker stopped".into()))?;
        result
            .await
            .map_err(|_| EngineError::Other("enrollment worker stopped".into()))?
    }

    #[cfg(target_os = "macos")]
    pub(crate) async fn transcribe_haas_focused(
        &self,
        req: TranscribeRequest,
        voice: Arc<crate::adapters::haas_profile::Voiceprint>,
    ) -> Result<InferenceOutput, InferenceError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Job::TranscribeHaasFocused { req, voice, reply })
            .map_err(|_| InferenceError::Shutdown)?;
        rx.await.map_err(|_| InferenceError::Shutdown)?
    }

    /// Starts a stream for a recording that is about to begin. Replaces an active stream.
    pub fn stream_start(&self, id: StreamId, req: StreamRequest) {
        let buffer = Arc::new(Mutex::new(StreamBuffer::default()));
        if let Ok(mut current) = self.stream_buffer.lock() {
            *current = Some((id, buffer.clone()));
        }
        let _ = self.tx.send(Job::StreamStart { id, req, buffer });
    }

    /// The tap to give the audio adapter: every call pushes the samples to the stream.
    pub fn stream_tap(&self, id: StreamId) -> PcmTap {
        let buffer = self.stream_buffer.lock().ok().and_then(|current| {
            current
                .as_ref()
                .filter(|(stream, _)| *stream == id)
                .map(|(_, buffer)| buffer.clone())
        });
        Box::new(move |pcm: &[f32]| {
            if let Some(buffer) = &buffer
                && let Ok(mut buffer) = buffer.lock()
            {
                buffer.append(pcm);
            }
        })
    }

    /// Ends the stream with the complete audio and returns the whole text. Every push made before
    /// this call is coalesced in the stream buffer. An unknown or broken stream goes through
    /// `transcribe` instead; a recording that fits in one chunk is transcribed whole here.
    pub async fn stream_finish(
        &self,
        id: StreamId,
        req: TranscribeRequest,
    ) -> Result<InferenceOutput, InferenceError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Job::StreamFinish { id, req, reply })
            .map_err(|_| InferenceError::Shutdown)?;
        rx.await.map_err(|_| InferenceError::Shutdown)?
    }

    /// Drops a stream and its partial work. A no-op for an unknown id.
    pub fn stream_cancel(&self, id: StreamId) {
        let _ = self.tx.send(Job::StreamCancel { id });
    }

    /// Frees the model memory (S5). The next request loads it again.
    pub fn unload(&self) {
        let _ = self.tx.send(Job::Unload);
    }

    /// Transcribes one bounded window of a sealed meeting track, on the background lane.
    ///
    /// Blocking: the caller is the meeting processing thread. The worker serves the foreground
    /// queue first, so a dictation that arrives while a meeting processes is delivered before the
    /// next window starts; a window already inside the engine is not preemptible, and the caller's
    /// `deadline` is the bound on that residual. One window is in flight at a time.
    pub fn meeting_window(
        &self,
        req: MeetingWindowRequest,
    ) -> Result<Option<MeetingWindowText>, InferenceError> {
        self.queue_window(req, None)
    }

    /// Preview has a single slot across sessions. Contention drops a provisional window;
    /// an authoritative pass always has its own lane into the queue.
    pub(crate) fn preview_window(
        &self,
        req: MeetingWindowRequest,
    ) -> Result<Option<MeetingWindowText>, InferenceError> {
        let Ok(permit) = Arc::clone(&self.preview).try_acquire_owned() else {
            return Ok(None);
        };
        self.queue_window(req, Some(permit))
    }

    fn queue_window(
        &self,
        req: MeetingWindowRequest,
        preview: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<Option<MeetingWindowText>, InferenceError> {
        let deadline = req.deadline;
        let preview_cancel = preview.as_ref().map(|_| req.cancel.clone());
        let (reply, rx) = std::sync::mpsc::channel();
        self.background
            .send(Job::MeetingWindow {
                req,
                reply,
                preview,
                queued_at: Instant::now(),
            })
            .map_err(|_| InferenceError::Shutdown)?;
        // Wake the worker without taking the foreground lane: it looks at the background queue
        // only when nothing foreground waits, so this cannot delay a dictation.
        let _ = self.tx.send(Job::Wake);
        match rx.recv_timeout(deadline) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // A final pass shares its token with the whole coordinator; a timeout
                // is not a user cancellation. Preview has its own disposable token.
                if let Some(cancel) = preview_cancel {
                    cancel.cancel();
                }
                Err(InferenceError::Timeout)
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(InferenceError::Shutdown),
        }
    }

    /// Waits until every foreground job sent before this call is done. False on timeout.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let (ack, done) = std::sync::mpsc::channel();
        self.tx.send(Job::Sync(ack)).is_ok() && done.recv_timeout(timeout).is_ok()
    }

    /// Frees the model and the VAD and waits (bounded) until they are gone. Call before exit.
    pub fn shutdown(&self, timeout: Duration) {
        let (ack, done) = std::sync::mpsc::channel();
        if self.tx.send(Job::Shutdown(ack)).is_ok() && done.recv_timeout(timeout).is_err() {
            tracing::warn!("the inference thread did not stop in time");
        }
    }

    pub fn loaded_model(&self) -> Option<&'static str> {
        self.loaded
            .lock()
            .ok()
            .and_then(|guard| guard.map(|status| status.id))
    }

    /// How long the model has gone unused: since the worker finished its latest job, such as a
    /// warm-up, a stream's tail or a transcription. Zero when the clock cannot be read.
    pub fn unused_for(&self) -> Duration {
        self.last_used
            .lock()
            .map(|at| at.elapsed())
            .unwrap_or_default()
    }

    /// True only when the exact loaded v1.5 helper has a speaker network.
    pub fn loaded_haas_speaker_focus(&self) -> bool {
        self.loaded.lock().ok().is_some_and(|guard| {
            guard.is_some_and(|status| {
                status.id == murmur_core::settings::HAAS_V15_COREML_ID && status.speaker_focus
            })
        })
    }

    /// True only for the exact loaded native v1.5 bridge.
    pub fn loaded_haas_live(&self) -> bool {
        self.loaded.lock().ok().is_some_and(|guard| {
            guard.is_some_and(|status| {
                status.id == murmur_core::settings::HAAS_V15_COREML_ID && status.streaming
            })
        })
    }

    /// True only when the exact loaded v1.5 bridge reports custom vocabulary.
    pub fn loaded_haas_vocabulary(&self) -> bool {
        self.loaded.lock().ok().is_some_and(|guard| {
            guard.is_some_and(|status| {
                status.id == murmur_core::settings::HAAS_V15_COREML_ID && status.custom_vocabulary
            })
        })
    }
}

struct LoadedEngine {
    haas_offline: murmur_core::settings::HaasOffline,
    id: &'static str,
    engine: Box<dyn SpeechEngine>,
    custom_vocabulary: bool,
    warmed: bool,
}

struct LoadedVad {
    id: &'static str,
    detector: Box<dyn VoiceDetector>,
}

/// A recording being transcribed while it is still running.
struct Stream {
    id: StreamId,
    buffer: SharedStreamBuffer,
    model: ModelSpec,
    opts: TranscribeOptions,
    plan: IncrementalPlan,
    /// The audio pushed so far: the chunks are cut from it. Equals the recorder's buffer.
    pcm: Vec<f32>,
    texts: Vec<String>,
    languages: Vec<String>,
    /// Engine time spent while recording, for the log.
    ahead_ms: u64,
    /// Streaming failed; `finish` runs the offline path.
    dead: bool,
    /// A drained buffer kept for the next poll, so the tap does not allocate every time.
    scratch: Vec<f32>,
}

#[cfg(target_os = "macos")]
struct HaasStream {
    offline: murmur_core::settings::HaasOffline,
    id: StreamId,
    buffer: SharedStreamBuffer,
    model: ModelSpec,
    engine: crate::adapters::haas_engine::HaasCoreMlEngine,
    cancel: CancelToken,
    pcm: Vec<f32>,
    scratch: Vec<f32>,
}

#[cfg(target_os = "macos")]
struct HaasIdle {
    offline: murmur_core::settings::HaasOffline,
    model: ModelSpec,
    engine: crate::adapters::haas_engine::HaasCoreMlEngine,
}

struct Worker {
    engines: EngineFactory,
    vads: VadFactory,
    engine: Option<LoadedEngine>,
    vad: Option<LoadedVad>,
    stream: Option<Stream>,
    #[cfg(target_os = "macos")]
    haas_stream: Option<HaasStream>,
    #[cfg(target_os = "macos")]
    haas_idle: Option<HaasIdle>,
    loaded: Arc<Mutex<Option<LoadedStatus>>>,
    warm_pending: Arc<AtomicBool>,
}

impl Worker {
    fn handle(&mut self, job: Job) {
        match job {
            Job::Warm { model, vad } => {
                if !self.has_live_haas() {
                    self.warm(&model, &vad);
                }
                self.warm_pending.store(false, Ordering::Release);
            }
            Job::Preload { model, vad } => {
                if self.has_live_haas() {
                    return;
                }
                if let Err(error) = self.ensure_vad(&vad) {
                    tracing::warn!(%error, "VAD preload failed");
                }
                if let Err(error) = self.ensure_model(&model) {
                    tracing::warn!(%error, model = model.entry.id, "model preload failed");
                }
            }
            Job::Transcribe { req, reply } => {
                let result = self.transcribe(req);
                if self.engine.as_ref().is_some_and(|engine| {
                    engine.id == murmur_core::settings::HAAS_V15_COREML_ID
                        && engine.engine.loaded().is_none()
                }) {
                    self.set_loaded(None);
                }
                let _ = reply.send(result);
            }
            Job::DetectRegions { req, reply } => {
                let result = self.detect_regions(req);
                let _ = reply.send(result);
            }
            Job::TranscribeRanges { req, reply } => {
                let result = self.transcribe_ranges(req);
                let _ = reply.send(result);
            }
            #[cfg(target_os = "macos")]
            Job::EnrollHaas {
                model,
                pcm,
                cancel,
                reply,
            } => {
                let operation = (|| {
                    if cancel.is_cancelled()
                        || self.has_live_haas()
                        || model.entry.id != murmur_core::settings::HAAS_V15_COREML_ID
                    {
                        return Err(EngineError::Cancelled);
                    }
                    self.unload_all();
                    let mut engine = crate::adapters::haas_engine::HaasCoreMlEngine::bundled(
                        Default::default(),
                        cancel.clone(),
                    )?;
                    engine.load(&model)?;
                    engine.enroll(&pcm, &cancel)
                })();
                // No clip, file path, or embedding gets logged.
                let _ = reply.send(operation);
            }
            #[cfg(target_os = "macos")]
            Job::TranscribeHaasFocused { req, voice, reply } => {
                let operation = self.transcribe_haas_focused(req, voice);
                let _ = reply.send(operation);
            }
            Job::StreamStart { id, req, buffer } => self.stream_start(id, req, buffer),
            Job::StreamFinish { id, req, reply } => {
                let result = self.stream_finish(id, req);
                let _ = reply.send(result);
            }
            Job::StreamCancel { id } => {
                if self.stream.as_ref().is_some_and(|s| s.id == id) {
                    self.drop_stream();
                }
                #[cfg(target_os = "macos")]
                if self
                    .haas_stream
                    .as_ref()
                    .is_some_and(|stream| stream.id == id)
                {
                    self.drop_live_haas();
                }
            }
            Job::MeetingWindow {
                req,
                reply,
                preview,
                queued_at,
            } => {
                let result = if queued_at.elapsed() >= req.deadline {
                    Err(InferenceError::Timeout)
                } else {
                    self.meeting_window(req)
                };
                drop(preview);
                let _ = reply.send(result);
            }
            Job::Wake => {}
            Job::Unload => self.unload_all(),
            Job::Sync(ack) => {
                self.poll_stream();
                let _ = ack.send(());
            }
            Job::Shutdown(ack) => {
                self.unload_all();
                let _ = ack.send(());
            }
        }
    }

    /// One background window, if one is waiting: called only after the foreground lane is
    /// drained, which is what makes a dictation win at every job boundary.
    fn serve_background(&mut self, background: &std::sync::mpsc::Receiver<Job>) -> bool {
        let Ok(job) = background.try_recv() else {
            return false;
        };
        self.handle(job);
        true
    }

    /// One bounded window of a meeting track: VAD finds the speech span, the engine transcribes
    /// it once. `None` when the window holds no speech (or only a hallucination).
    fn meeting_window(
        &mut self,
        req: MeetingWindowRequest,
    ) -> Result<Option<MeetingWindowText>, InferenceError> {
        if req.model.entry.id == murmur_core::settings::HAAS_V15_COREML_ID {
            return Err(InferenceError::ModelLoad(EngineError::Unsupported(
                "Haas Core ML is not enabled for Meetings".into(),
            )));
        }
        if req.cancel.is_cancelled() {
            return Err(InferenceError::Cancelled);
        }
        self.ensure_model(&req.model)
            .map_err(InferenceError::ModelLoad)?;
        if req.cancel.is_cancelled() {
            return Err(InferenceError::Cancelled);
        }
        let regions = match self.ensure_vad(&req.vad) {
            Ok(()) => self
                .vad
                .as_mut()
                .and_then(|v| v.detector.regions(&req.pcm).ok()),
            Err(error) => {
                tracing::warn!(%error, "VAD unavailable; transcribing the whole window");
                None
            }
        };
        let span = match regions {
            Some(regions) if regions.is_empty() => return Ok(None),
            Some(regions) => {
                let start = regions.iter().map(|r| r.start).min().unwrap_or(0);
                let end = regions.iter().map(|r| r.end).max().unwrap_or(0);
                start.min(req.pcm.len())..end.min(req.pcm.len())
            }
            None => 0..req.pcm.len(),
        };
        let slice = req.pcm.get(span.clone()).unwrap_or(&[]);
        if slice.is_empty() {
            return Ok(None);
        }
        let Some(engine) = self.engine.as_mut() else {
            return Err(InferenceError::ModelLoad(EngineError::NotLoaded));
        };
        let opts = TranscribeOptions {
            language: req.language,
            vocabulary: req.vocabulary,
            cancel: req.cancel.clone(),
        };
        let raw = match engine.engine.transcribe(slice, &opts) {
            Ok(raw) => raw,
            Err(EngineError::Cancelled) => return Err(InferenceError::Cancelled),
            Err(error) => return Err(InferenceError::Engine(error)),
        };
        engine.warmed = true;
        if raw.text.trim().is_empty() || text::is_hallucination(&raw.text) {
            return Ok(None);
        }
        Ok(Some(MeetingWindowText { raw, span }))
    }

    fn set_loaded(&self, status: Option<LoadedStatus>) {
        if let Ok(mut guard) = self.loaded.lock() {
            *guard = status;
        }
    }

    fn warm(&mut self, model: &ModelSpec, vad: &ModelSpec) {
        if let Err(error) = self.ensure_vad(vad) {
            tracing::warn!(%error, "VAD warm-up load failed");
        }
        if let Err(error) = self.ensure_model(model) {
            tracing::warn!(%error, model = model.entry.id, "model warm-up load failed");
            return;
        }
        let Some(engine) = self.engine.as_mut() else {
            return;
        };
        if engine.warmed {
            return;
        }
        // Bypass VAD so silence reaches every encoder layer without touching S1's detector
        // state. Half a second also exceeds FastConformer's 20 ms minimum input length.
        let silence = [0.0; murmur_core::SAMPLE_RATE_HZ as usize / 2];
        let opts = TranscribeOptions {
            language: model
                .entry
                .languages
                .first()
                .copied()
                .unwrap_or(Language::Ja),
            vocabulary: Arc::from([]),
            cancel: CancelToken::new(),
        };
        match engine.engine.transcribe(&silence, &opts) {
            Ok(_) => engine.warmed = true,
            Err(error) => {
                tracing::warn!(%error, model = model.entry.id, "engine warm-up failed");
            }
        }
    }

    fn ensure_vad(&mut self, spec: &ModelSpec) -> Result<(), EngineError> {
        if self.vad.as_ref().is_some_and(|v| v.id == spec.entry.id) {
            return Ok(());
        }
        // A new detector cannot continue the old one's stream.
        self.drop_stream();
        self.vad = None;
        let detector = (self.vads)(spec)?;
        self.vad = Some(LoadedVad {
            id: spec.entry.id,
            detector,
        });
        Ok(())
    }

    fn ensure_model(&mut self, spec: &ModelSpec) -> Result<(), EngineError> {
        self.ensure_model_offline(spec, Default::default(), &CancelToken::new())
    }

    fn ensure_model_offline(
        &mut self,
        spec: &ModelSpec,
        haas_offline: murmur_core::settings::HaasOffline,
        load_cancel: &CancelToken,
    ) -> Result<(), EngineError> {
        if self.engine.as_ref().is_some_and(|e| {
            e.id == spec.entry.id
                && (e.id != murmur_core::settings::HAAS_V15_COREML_ID
                    || (e.haas_offline == haas_offline && e.engine.loaded() == Some(e.id)))
        }) {
            return Ok(());
        }
        // Free the old model before loading the new one (memory).
        #[cfg(target_os = "macos")]
        drop(self.haas_idle.take());
        if let Some(mut old) = self.engine.take() {
            old.engine.unload();
        }
        self.set_loaded(None);
        let started = Instant::now();
        #[cfg(target_os = "macos")]
        let mut engine: Box<dyn SpeechEngine> =
            if spec.entry.id == murmur_core::settings::HAAS_V15_COREML_ID {
                Box::new(crate::adapters::haas_engine::HaasCoreMlEngine::bundled(
                    haas_offline,
                    load_cancel.clone(),
                )?)
            } else {
                (self.engines)(spec.entry.family)
            };
        #[cfg(not(target_os = "macos"))]
        let mut engine = (self.engines)(spec.entry.family);
        engine.load(spec)?;
        let capabilities = engine.capabilities();
        let speaker_focus = engine.supports_speaker_focus();
        let custom_vocabulary = capabilities.custom_vocabulary;
        tracing::info!(
            model = spec.entry.id,
            load_ms = started.elapsed().as_millis() as u64,
            "model loaded"
        );
        self.engine = Some(LoadedEngine {
            haas_offline,
            id: spec.entry.id,
            engine,
            custom_vocabulary,
            warmed: false,
        });
        self.set_loaded(Some(LoadedStatus {
            speaker_focus,
            streaming: capabilities.streaming,
            id: spec.entry.id,
            custom_vocabulary,
        }));
        Ok(())
    }

    fn unload_all(&mut self) {
        self.drop_stream();
        #[cfg(target_os = "macos")]
        drop(self.haas_idle.take());
        if let Some(mut old) = self.engine.take() {
            old.engine.unload();
        }
        self.vad = None;
        self.set_loaded(None);
    }

    /// Forgets the stream and its partial text; the detector drops its state.
    fn drop_stream(&mut self) {
        #[cfg(target_os = "macos")]
        self.drop_live_haas();
        if self.stream.take().is_some()
            && let Some(vad) = self.vad.as_mut()
        {
            vad.detector.stream_cancel();
        }
    }

    /// Transcribes the chunks of `pcm` in order. Texts and the languages heard, deduplicated.
    fn transcribe_chunks(
        engine: &mut LoadedEngine,
        pcm: &[f32],
        chunks: &[Range<usize>],
        opts: &TranscribeOptions,
        texts: &mut Vec<String>,
        languages: &mut Vec<String>,
    ) -> Result<(), InferenceError> {
        for range in chunks {
            if opts.cancel.is_cancelled() {
                return Err(InferenceError::Cancelled);
            }
            let Some(slice) = pcm.get(range.clone()) else {
                continue;
            };
            match engine.engine.transcribe(slice, opts) {
                Ok(raw) => {
                    engine.warmed = true;
                    texts.push(raw.text);
                    for lang in raw.languages {
                        if !languages.contains(&lang) {
                            languages.push(lang);
                        }
                    }
                }
                Err(EngineError::Cancelled) => return Err(InferenceError::Cancelled),
                Err(error) => return Err(InferenceError::Engine(error)),
            }
        }
        Ok(())
    }

    /// VAD found nothing: the model is not needed, loaded or not.
    fn no_speech(&self, model: &ModelSpec, asr_ms: u64) -> InferenceOutput {
        InferenceOutput {
            native_haas_live: false,
            raw: None,
            asr_ms,
            model_id: model.entry.id,
            custom_vocabulary: self.engine.as_ref().is_some_and(|e| e.custom_vocabulary),
        }
    }

    fn output(
        engine: &LoadedEngine,
        texts: &[String],
        languages: Vec<String>,
        asr_ms: u64,
    ) -> InferenceOutput {
        let joined = pipeline::join_texts(texts);
        let raw = if text::is_hallucination(&joined) {
            None
        } else {
            Some(RawTranscript {
                text: joined,
                languages,
            })
        };
        InferenceOutput {
            native_haas_live: false,
            raw,
            asr_ms,
            model_id: engine.id,
            custom_vocabulary: engine.custom_vocabulary,
        }
    }

    fn transcribe(&mut self, req: TranscribeRequest) -> Result<InferenceOutput, InferenceError> {
        if req.cancel.is_cancelled() {
            return Err(InferenceError::Cancelled);
        }
        self.ensure_model_offline(&req.model, req.haas_offline, &req.cancel)
            .map_err(InferenceError::ModelLoad)?;
        if req.cancel.is_cancelled() {
            return Err(InferenceError::Cancelled);
        }
        let started = Instant::now();
        let pcm: &[f32] = &req.pcm;

        // Without a working VAD, transcribe everything; the hallucination filter still applies.
        let regions = match self.ensure_vad(&req.vad) {
            Ok(()) => match self.vad.as_mut().map(|v| v.detector.regions(pcm)) {
                Some(Ok(regions)) => Some(regions),
                Some(Err(error)) => {
                    tracing::warn!(%error, "VAD failed; transcribing the whole recording");
                    None
                }
                None => None,
            },
            Err(error) => {
                tracing::warn!(%error, "VAD unavailable; transcribing the whole recording");
                None
            }
        };
        let plan = match regions {
            Some(regions) => pipeline::plan(pcm.len(), &regions),
            None if pcm.is_empty() => Plan::NoSpeech,
            None => pipeline::plan(
                pcm.len(),
                &[murmur_core::ports::SpeechRegion {
                    start: 0,
                    end: pcm.len(),
                }],
            ),
        };

        let chunks = match plan {
            Plan::NoSpeech => {
                return Ok(self.no_speech(&req.model, started.elapsed().as_millis() as u64));
            }
            Plan::Chunks(chunks) => chunks,
        };
        let Some(engine) = self.engine.as_mut() else {
            return Err(InferenceError::ModelLoad(EngineError::NotLoaded));
        };
        let opts = TranscribeOptions {
            language: req.language,
            vocabulary: req.vocabulary,
            cancel: req.cancel.clone(),
        };
        let mut texts = Vec::with_capacity(chunks.len());
        let mut languages = Vec::new();
        Self::transcribe_chunks(engine, pcm, &chunks, &opts, &mut texts, &mut languages)?;
        Ok(Self::output(
            engine,
            &texts,
            languages,
            started.elapsed().as_millis() as u64,
        ))
    }

    #[cfg(target_os = "macos")]
    fn transcribe_haas_focused(
        &mut self,
        req: TranscribeRequest,
        voice: Arc<crate::adapters::haas_profile::Voiceprint>,
    ) -> Result<InferenceOutput, InferenceError> {
        if req.cancel.is_cancelled() {
            return Err(InferenceError::Cancelled);
        }
        if req.model.entry.id != murmur_core::settings::HAAS_V15_COREML_ID
            || req.language != Language::Ja
            || self.has_live_haas()
        {
            return Err(InferenceError::ModelLoad(EngineError::Unsupported(
                "Haas speaker focus is only for Japanese v1.5 offline dictation".into(),
            )));
        }
        self.unload_all();
        let mut engine = crate::adapters::haas_engine::HaasCoreMlEngine::bundled(
            req.haas_offline,
            req.cancel.clone(),
        )
        .map_err(InferenceError::ModelLoad)?;
        engine.load(&req.model).map_err(InferenceError::ModelLoad)?;
        engine
            .use_voice_focus(voice)
            .map_err(InferenceError::ModelLoad)?;
        self.engine = Some(LoadedEngine {
            haas_offline: req.haas_offline,
            id: req.model.entry.id,
            custom_vocabulary: engine.capabilities().custom_vocabulary,
            engine: Box::new(engine),
            warmed: false,
        });
        let cancel = req.cancel.clone();
        let result = self.transcribe(req);
        // Never retain or reuse a focused helper for another request or Meetings.
        self.unload_all();
        if cancel.is_cancelled() {
            Err(InferenceError::Cancelled)
        } else {
            result
        }
    }

    // --- annotations ---

    fn detect_regions(&mut self, req: RegionsRequest) -> Result<Vec<SpeechRegion>, InferenceError> {
        if req.cancel.is_cancelled() {
            return Err(InferenceError::Cancelled);
        }
        self.ensure_vad(&req.vad).map_err(InferenceError::Engine)?;
        let Some(vad) = self.vad.as_mut() else {
            return Err(InferenceError::Engine(EngineError::NotLoaded));
        };
        vad.detector
            .regions(&req.pcm)
            .map_err(InferenceError::Engine)
    }

    fn transcribe_ranges(&mut self, req: RangesRequest) -> Result<RangesOutput, InferenceError> {
        if req.cancel.is_cancelled() {
            return Err(InferenceError::Cancelled);
        }
        self.ensure_model(&req.model)
            .map_err(InferenceError::ModelLoad)?;
        let Some(engine) = self.engine.as_mut() else {
            return Err(InferenceError::ModelLoad(EngineError::NotLoaded));
        };
        let started = Instant::now();
        let opts = TranscribeOptions {
            language: req.language,
            vocabulary: req.vocabulary,
            cancel: req.cancel.clone(),
        };
        let mut texts = Vec::with_capacity(req.ranges.len());
        for range in &req.ranges {
            if opts.cancel.is_cancelled() {
                return Err(InferenceError::Cancelled);
            }
            let text = match req.pcm.get(range.clone()) {
                Some(slice) if !slice.is_empty() => {
                    let raw = engine
                        .engine
                        .transcribe(slice, &opts)
                        .map_err(|e| match e {
                            EngineError::Cancelled => InferenceError::Cancelled,
                            other => InferenceError::Engine(other),
                        })?;
                    engine.warmed = true;
                    if text::is_hallucination(&raw.text) {
                        RawTranscript {
                            text: String::new(),
                            languages: raw.languages,
                        }
                    } else {
                        raw
                    }
                }
                _ => RawTranscript {
                    text: String::new(),
                    languages: Vec::new(),
                },
            };
            texts.push(text);
        }
        Ok(RangesOutput {
            texts,
            asr_ms: started.elapsed().as_millis() as u64,
            model_id: engine.id,
            custom_vocabulary: engine.custom_vocabulary,
        })
    }

    fn has_live_haas(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.haas_stream.is_some()
        }
        #[cfg(not(target_os = "macos"))]
        false
    }

    #[cfg(target_os = "macos")]
    fn begin_live_haas(
        &mut self,
        id: StreamId,
        req: StreamRequest,
        options: HaasLiveOptions,
        buffer: SharedStreamBuffer,
    ) -> Result<(), EngineError> {
        if req.cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        // Only one resident ASR: release the old model before loading Core ML.
        if let Some(mut old) = self.engine.take() {
            old.engine.unload();
        }
        self.set_loaded(None);
        let mut engine = match self.haas_idle.take() {
            Some(idle)
                if idle.offline == options.offline
                    && idle.model.entry.id == req.model.entry.id
                    && idle.model.path == req.model.path =>
            {
                idle.engine
            }
            other => {
                drop(other);
                let mut engine = crate::adapters::haas_engine::HaasCoreMlEngine::bundled(
                    options.offline,
                    req.cancel.clone(),
                )?;
                engine.load(&req.model)?;
                engine
            }
        };
        engine.begin_live(
            options.method,
            options.latency,
            &TranscribeOptions {
                language: req.language,
                vocabulary: req.vocabulary,
                cancel: req.cancel.clone(),
            },
        )?;
        self.set_loaded(Some(LoadedStatus {
            speaker_focus: engine.supports_speaker_focus(),
            streaming: engine.capabilities().streaming,
            id: req.model.entry.id,
            custom_vocabulary: engine.capabilities().custom_vocabulary,
        }));
        self.haas_stream = Some(HaasStream {
            offline: options.offline,
            id,
            buffer,
            model: req.model,
            engine,
            cancel: req.cancel,
            pcm: Vec::new(),
            scratch: Vec::new(),
        });
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn drop_live_haas(&mut self) {
        if let Some(mut stream) = self.haas_stream.take() {
            if !stream.cancel.is_cancelled() {
                stream.engine.cancel_live();
            }
            // Drop kills/reaps the owned child even if the IPC cancellation failed.
            self.set_loaded(None);
        }
    }

    #[cfg(target_os = "macos")]
    fn poll_live_haas(&mut self) {
        let Some(mut stream) = self.haas_stream.take() else {
            return;
        };
        let mut pending = std::mem::take(&mut stream.scratch);
        let abandoned = match stream.buffer.lock() {
            Ok(mut guard) if !guard.abandoned => {
                std::mem::swap(&mut guard.pcm, &mut pending);
                false
            }
            _ => true,
        };
        if abandoned
            || stream.cancel.is_cancelled()
            || pending.len() > MAX_STREAM_SAMPLES.saturating_sub(stream.pcm.len())
        {
            self.set_loaded(None);
            return;
        }
        // Modest blocks avoid a slow device keeping the worker busy on a long backlog.
        for block in pending.chunks(murmur_core::SAMPLE_RATE_HZ as usize / 4) {
            if stream.engine.push_live(block, &stream.cancel).is_err() {
                self.set_loaded(None);
                return;
            }
        }
        stream.pcm.extend_from_slice(&pending);
        pending.clear();
        stream.scratch = pending;
        self.haas_stream = Some(stream);
    }

    #[cfg(target_os = "macos")]
    fn finish_live_haas(
        &mut self,
        mut stream: HaasStream,
        req: TranscribeRequest,
    ) -> Result<InferenceOutput, InferenceError> {
        self.set_loaded(None);
        if req.cancel.is_cancelled() || stream.cancel.is_cancelled() {
            return Err(InferenceError::Cancelled);
        }
        if stream.model.entry.id != req.model.entry.id
            || stream.pcm.len() != req.pcm.len()
            || !stream
                .pcm
                .iter()
                .zip(req.pcm.iter())
                .all(|(left, right)| left.to_bits() == right.to_bits())
        {
            // If the tap missed or changed any PCM, replay the sealed capture
            // through the exact same v1.5 offline route, never the legacy model.
            drop(stream);
            return self.transcribe(req);
        }
        if req.pcm.is_empty() {
            return Ok(self.no_speech(&stream.model, 0));
        }
        let started = Instant::now();
        let custom_vocabulary = stream.engine.capabilities().custom_vocabulary;
        let raw = match stream.engine.finish_live(&req.cancel) {
            Ok(raw) => raw,
            Err(EngineError::Cancelled) => return Err(InferenceError::Cancelled),
            Err(_) => {
                drop(stream);
                return self.transcribe(req);
            }
        };
        let raw =
            (!raw.text.trim().is_empty() && !text::is_hallucination(&raw.text)).then_some(raw);
        let model_id = stream.model.entry.id;
        let streaming = stream.engine.capabilities().streaming;
        let speaker_focus = stream.engine.supports_speaker_focus();
        self.haas_idle = Some(HaasIdle {
            offline: stream.offline,
            model: stream.model,
            engine: stream.engine,
        });
        self.set_loaded(Some(LoadedStatus {
            speaker_focus,
            streaming,
            id: model_id,
            custom_vocabulary,
        }));
        Ok(InferenceOutput {
            native_haas_live: true,
            raw,
            asr_ms: started.elapsed().as_millis() as u64,
            model_id,
            custom_vocabulary,
        })
    }

    // --- streaming (S1) ---

    fn stream_start(&mut self, id: StreamId, req: StreamRequest, buffer: SharedStreamBuffer) {
        self.drop_stream();
        if req.model.entry.id == murmur_core::settings::HAAS_V15_COREML_ID {
            #[cfg(target_os = "macos")]
            if let Some(options) = req.haas_live
                && let Err(error) = self.begin_live_haas(id, req, options, buffer)
            {
                tracing::warn!(stream = id.0, %error, "native Haas live unavailable");
            }
            return;
        }
        let started = match self.ensure_vad(&req.vad) {
            Ok(()) => self
                .vad
                .as_mut()
                .map_or(Err(EngineError::NotLoaded), |v| v.detector.stream_start()),
            Err(error) => Err(error),
        };
        if let Err(error) = started {
            // No stream: the recording is transcribed offline at stop, as before.
            tracing::warn!(stream = id.0, %error, "streaming detection unavailable");
            return;
        }
        self.stream = Some(Stream {
            id,
            buffer,
            model: req.model,
            opts: TranscribeOptions {
                language: req.language,
                vocabulary: req.vocabulary,
                cancel: req.cancel,
            },
            plan: IncrementalPlan::new(),
            // 15 s: a typical dictation with no reallocation, and 8x less upfront memory than the
            // recording limit.
            pcm: Vec::with_capacity(murmur_core::SAMPLE_RATE_HZ as usize * 15),
            texts: Vec::new(),
            languages: Vec::new(),
            ahead_ms: 0,
            dead: false,
            scratch: Vec::new(),
        });
    }

    fn poll_stream(&mut self) {
        #[cfg(target_os = "macos")]
        self.poll_live_haas();
        let Some(mut stream) = self.stream.take() else {
            return;
        };
        if stream.dead {
            self.stream = Some(stream);
            return;
        }
        // Swap the tap's buffer with the scratch Vec: the tap keeps a buffer with capacity, and
        // the drained samples are reused instead of dropped.
        let mut pending = std::mem::take(&mut stream.scratch);
        let abandoned = match stream.buffer.lock() {
            Ok(mut buffer) if !buffer.abandoned => {
                std::mem::swap(&mut buffer.pcm, &mut pending);
                false
            }
            _ => true,
        };
        if abandoned {
            stream.dead = true;
            stream.pcm = Vec::new();
            stream.texts.clear();
            stream.languages.clear();
            self.drop_stream_detector();
        } else if !pending.is_empty() {
            let alive = self.push_into(&mut stream, &pending);
            // Keep the capacity, not the samples: the next swap must hand the tap an empty buffer.
            pending.clear();
            stream.scratch = pending;
            if !alive {
                self.drop_stream_detector();
                return;
            }
        } else {
            stream.scratch = pending;
        }
        self.stream = Some(stream);
    }

    /// Feeds the samples and transcribes the chunks that closed. False once the stream is
    /// cancelled; an error only marks it dead (offline at stop).
    fn push_into(&mut self, stream: &mut Stream, pcm: &[f32]) -> bool {
        if stream.dead {
            return true;
        }
        if stream.opts.cancel.is_cancelled() {
            return false;
        }
        if pcm.len() > MAX_STREAM_SAMPLES.saturating_sub(stream.pcm.len()) {
            stream.dead = true;
            stream.pcm = Vec::new();
            return true;
        }
        stream.pcm.extend_from_slice(pcm);
        let regions = match self.vad.as_mut() {
            Some(vad) => vad.detector.stream_push(pcm),
            None => Err(EngineError::NotLoaded),
        };
        let regions = match regions {
            Ok(regions) => regions,
            Err(error) => {
                tracing::warn!(stream = stream.id.0, %error, "streaming detection failed; offline at stop");
                stream.dead = true;
                return true;
            }
        };
        for region in regions {
            stream.plan.push(region);
        }
        let ready = stream.plan.take_ready(stream.pcm.len());
        if ready.is_empty() {
            return true;
        }
        // The first chunk may load the model: that happens while the user still speaks.
        if let Err(error) = self.ensure_model(&stream.model) {
            tracing::warn!(stream = stream.id.0, %error, "model unavailable for the stream; offline at stop");
            stream.dead = true;
            return true;
        }
        let Some(engine) = self.engine.as_mut() else {
            stream.dead = true;
            return true;
        };
        let started = Instant::now();
        let result = Self::transcribe_chunks(
            engine,
            &stream.pcm,
            &ready,
            &stream.opts,
            &mut stream.texts,
            &mut stream.languages,
        );
        stream.ahead_ms += started.elapsed().as_millis() as u64;
        match result {
            Ok(()) => true,
            Err(InferenceError::Cancelled) => false,
            Err(error) => {
                tracing::warn!(stream = stream.id.0, %error, "chunk transcription failed; offline at stop");
                stream.dead = true;
                true
            }
        }
    }

    fn stream_finish(
        &mut self,
        id: StreamId,
        req: TranscribeRequest,
    ) -> Result<InferenceOutput, InferenceError> {
        self.poll_stream();
        #[cfg(target_os = "macos")]
        if let Some(stream) = self.haas_stream.take_if(|s| s.id == id) {
            return self.finish_live_haas(stream, req);
        }
        let Some(stream) = self.stream.take_if(|s| s.id == id) else {
            return self.transcribe(req);
        };
        if stream.dead {
            self.drop_stream_detector();
            return self.transcribe(req);
        }
        let tail = match self.vad.as_mut() {
            Some(vad) => vad.detector.stream_finish(),
            None => Err(EngineError::NotLoaded),
        };
        let tail = match tail {
            Ok(tail) => tail,
            Err(error) => {
                tracing::warn!(stream = id.0, %error, "ending the detection failed; offline");
                return self.transcribe(req);
            }
        };
        if stream.pcm.len() != req.pcm.len() {
            // The stream did not see exactly the recording: trust the recording.
            tracing::warn!(
                stream = id.0,
                pushed = stream.pcm.len(),
                recorded = req.pcm.len(),
                "stream and recording differ; offline"
            );
            return self.transcribe(req);
        }
        if req.cancel.is_cancelled() {
            return Err(InferenceError::Cancelled);
        }
        let started = Instant::now();
        let total = req.pcm.len();
        let chunks = match stream.plan.finish(total, &tail) {
            Finish::WholeBuffer => {
                // Short recording: full context in one piece. The plan proved speech and the
                // recording fits in one chunk, so the offline plan can only be the whole buffer
                // too: transcribe it here instead of running Silero over the whole recording
                // again (`transcribe` would), which costs as much as the recognition itself.
                if total == 0 {
                    return Ok(self.no_speech(&stream.model, 0));
                }
                self.ensure_model(&stream.model)
                    .map_err(InferenceError::ModelLoad)?;
                let Some(engine) = self.engine.as_mut() else {
                    return Err(InferenceError::ModelLoad(EngineError::NotLoaded));
                };
                let ahead_ms = stream.ahead_ms;
                // Whatever closed before the stop is not the whole context: its text is dropped
                // with the stream.
                let discarded = stream.texts.len();
                let mut texts = Vec::with_capacity(1);
                let mut languages = Vec::new();
                let opts = TranscribeOptions {
                    language: req.language,
                    vocabulary: req.vocabulary,
                    cancel: req.cancel,
                };
                let whole = Range {
                    start: 0,
                    end: total,
                };
                Self::transcribe_chunks(
                    engine,
                    &req.pcm,
                    &[whole],
                    &opts,
                    &mut texts,
                    &mut languages,
                )?;
                let tail_ms = started.elapsed().as_millis() as u64;
                tracing::info!(
                    stream = id.0,
                    chunks_discarded = discarded,
                    ahead_ms,
                    tail_ms,
                    samples = total,
                    "stream finished on the whole buffer"
                );
                return Ok(Self::output(engine, &texts, languages, tail_ms));
            }
            Finish::NoSpeech => return Ok(self.no_speech(&stream.model, 0)),
            Finish::Tail(chunks) => chunks,
        };
        self.ensure_model(&stream.model)
            .map_err(InferenceError::ModelLoad)?;
        let Some(engine) = self.engine.as_mut() else {
            return Err(InferenceError::ModelLoad(EngineError::NotLoaded));
        };
        let Stream {
            opts,
            mut texts,
            mut languages,
            ahead_ms,
            ..
        } = stream;
        let ahead = texts.len();
        Self::transcribe_chunks(engine, &req.pcm, &chunks, &opts, &mut texts, &mut languages)?;
        let tail_ms = started.elapsed().as_millis() as u64;
        tracing::info!(
            stream = id.0,
            chunks_ahead = ahead,
            chunks_tail = chunks.len(),
            ahead_ms,
            tail_ms,
            "stream finished"
        );
        Ok(Self::output(engine, &texts, languages, tail_ms))
    }

    /// Drops the detector's stream state when the worker's own stream is already gone.
    fn drop_stream_detector(&mut self) {
        if let Some(vad) = self.vad.as_mut() {
            vad.detector.stream_cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::catalog;
    use murmur_core::ports::{EngineCapabilities, SpeechRegion};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static LOADS: AtomicUsize = AtomicUsize::new(0);
    static UNLOADS: AtomicUsize = AtomicUsize::new(0);
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static VAD_LOADS: AtomicUsize = AtomicUsize::new(0);
    /// Whole-recording `regions` calls: the streaming path must not re-run it at stop.
    static VAD_REGIONS_CALLS: AtomicUsize = AtomicUsize::new(0);
    static SILENT_CALLS: AtomicUsize = AtomicUsize::new(0);
    static SILENT_SAMPLES: AtomicUsize = AtomicUsize::new(0);
    type EngineGate = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);
    static ENGINE_GATE: Mutex<Option<EngineGate>> = Mutex::new(None);
    /// The counters are global, so every test of this module runs alone.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes "w<len>" for each chunk, so tests can see the chunking.
    struct FakeEngine {
        loaded: Option<&'static str>,
    }

    impl SpeechEngine for FakeEngine {
        fn capabilities(&self) -> EngineCapabilities {
            EngineCapabilities {
                custom_vocabulary: false,
                prompt_vocabulary: false,
                streaming: false,
            }
        }
        fn loaded(&self) -> Option<&'static str> {
            self.loaded
        }
        fn load(&mut self, model: &ModelSpec) -> Result<(), EngineError> {
            LOADS.fetch_add(1, Ordering::SeqCst);
            self.loaded = Some(model.entry.id);
            Ok(())
        }
        fn unload(&mut self) {
            UNLOADS.fetch_add(1, Ordering::SeqCst);
            self.loaded = None;
        }
        fn transcribe(
            &mut self,
            pcm: &[f32],
            opts: &TranscribeOptions,
        ) -> Result<RawTranscript, EngineError> {
            let gate = ENGINE_GATE.lock().unwrap().take();
            if let Some((entered, release)) = gate {
                entered.send(()).unwrap();
                release.recv_timeout(Duration::from_secs(10)).unwrap();
            }
            CALLS.fetch_add(1, Ordering::SeqCst);
            if !pcm.is_empty() && pcm.iter().all(|sample| *sample == 0.0) {
                SILENT_CALLS.fetch_add(1, Ordering::SeqCst);
                SILENT_SAMPLES.store(pcm.len(), Ordering::SeqCst);
                assert!(opts.vocabulary.is_empty());
                assert!(
                    catalog::find(self.loaded.unwrap())
                        .unwrap()
                        .languages
                        .contains(&opts.language)
                );
            }
            if opts.cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            if pcm.first().is_some_and(|s| *s > 0.9) {
                return Ok(RawTranscript {
                    text: "Thank you for watching.".into(),
                    languages: vec![],
                });
            }
            Ok(RawTranscript {
                text: format!("w{}", pcm.len()),
                languages: vec![],
            })
        }
    }

    /// Speech wherever the absolute sample value is above 0.1.
    fn detect(pcm: &[f32]) -> Vec<SpeechRegion> {
        let mut out = Vec::new();
        let mut start = None;
        for (i, s) in pcm.iter().enumerate() {
            match (s.abs() > 0.1, start) {
                (true, None) => start = Some(i),
                (false, Some(st)) => {
                    out.push(SpeechRegion { start: st, end: i });
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(st) = start {
            out.push(SpeechRegion {
                start: st,
                end: pcm.len(),
            });
        }
        out
    }

    /// Streaming: a region is final once a silent sample ended it.
    #[derive(Default)]
    struct FakeVad {
        buf: Vec<f32>,
        given: usize,
        active: bool,
    }

    impl VoiceDetector for FakeVad {
        fn regions(&mut self, pcm: &[f32]) -> Result<Vec<SpeechRegion>, EngineError> {
            VAD_REGIONS_CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(detect(pcm))
        }
        fn stream_start(&mut self) -> Result<(), EngineError> {
            self.buf.clear();
            self.given = 0;
            self.active = true;
            Ok(())
        }
        fn stream_push(&mut self, pcm: &[f32]) -> Result<Vec<SpeechRegion>, EngineError> {
            if !self.active {
                return Err(EngineError::Other("no stream".into()));
            }
            self.buf.extend_from_slice(pcm);
            let all = detect(&self.buf);
            let closed = all.iter().take_while(|r| r.end < self.buf.len()).count();
            let fresh = all[self.given.min(closed)..closed].to_vec();
            self.given = closed;
            Ok(fresh)
        }
        fn stream_finish(&mut self) -> Result<Vec<SpeechRegion>, EngineError> {
            if !self.active {
                return Err(EngineError::Other("no stream".into()));
            }
            let all = detect(&self.buf);
            let rest = all[self.given.min(all.len())..].to_vec();
            self.stream_cancel();
            Ok(rest)
        }
        fn stream_cancel(&mut self) {
            self.active = false;
            self.buf = Vec::new();
            self.given = 0;
        }
    }

    fn engines(_: Family) -> Box<dyn SpeechEngine> {
        Box::new(FakeEngine { loaded: None })
    }

    fn vads(_: &ModelSpec) -> Result<Box<dyn VoiceDetector>, EngineError> {
        VAD_LOADS.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeVad::default()))
    }

    fn spec(id: &str) -> ModelSpec {
        ModelSpec {
            entry: catalog::find(id).unwrap(),
            path: PathBuf::from("/dev/null"),
        }
    }

    fn request(pcm: Vec<f32>, model: &str) -> TranscribeRequest {
        TranscribeRequest {
            haas_offline: Default::default(),
            pcm: Arc::new(pcm),
            language: Language::Ja,
            model: spec(model),
            vad: spec(catalog::VAD_MODEL),
            vocabulary: Arc::from([]),
            cancel: CancelToken::new(),
        }
    }

    fn stream_request(model: &str, cancel: CancelToken) -> StreamRequest {
        StreamRequest {
            haas_live: None,
            language: Language::Ja,
            model: spec(model),
            vad: spec(catalog::VAD_MODEL),
            vocabulary: Arc::from([]),
            cancel,
        }
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// 70 s: speech at 1-20, 25-45 and 50-65 s.
    fn long_pcm() -> Vec<f32> {
        let rate = 16_000;
        let mut pcm = vec![0.0; 70 * rate];
        pcm[rate..20 * rate].fill(0.5);
        pcm[25 * rate..45 * rate].fill(0.5);
        pcm[50 * rate..65 * rate].fill(0.5);
        pcm
    }

    fn push_all(inference: &Inference, id: StreamId, pcm: &[f32]) {
        let tap = inference.stream_tap(id);
        for (i, piece) in pcm.chunks(4_000).enumerate() {
            tap(piece);
            if i % 4 == 3 {
                assert!(inference.wait_idle(Duration::from_secs(10)));
            }
        }
        assert!(inference.wait_idle(Duration::from_secs(10)));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn haas_exact_worker_route_refuses_unbundled_helper_without_using_legacy_engine() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let loads = LOADS.load(Ordering::SeqCst);
        let mut req = request(vec![0.5; 16_000], catalog::DEFAULT_JA_MODEL);
        req.model = ModelSpec {
            entry: &crate::adapters::haas_engine::EXPERIMENTAL_MODEL,
            path: PathBuf::from("/nonexistent-haas-weights"),
        };
        let result = rt().block_on(inference.transcribe(req));
        assert!(matches!(result, Err(InferenceError::ModelLoad(_))));
        assert_eq!(LOADS.load(Ordering::SeqCst), loads);
        assert_eq!(inference.loaded_model(), None);
        let normal = request(vec![0.5; 16_000], catalog::DEFAULT_JA_MODEL);
        let normal = rt().block_on(inference.transcribe(normal)).unwrap();
        assert_eq!(normal.model_id, catalog::DEFAULT_JA_MODEL);
        assert_eq!(LOADS.load(Ordering::SeqCst), loads + 1);
    }

    #[test]
    fn warm_loads_model_and_vad_and_recognizes_short_silence() {
        let _serial = serial();
        for model in [catalog::DEFAULT_JA_MODEL, catalog::DEFAULT_EN_MODEL] {
            let inference = Inference::spawn(engines, vads);
            let loads = LOADS.load(Ordering::SeqCst);
            let vads = VAD_LOADS.load(Ordering::SeqCst);
            let calls = CALLS.load(Ordering::SeqCst);
            let silent = SILENT_CALLS.load(Ordering::SeqCst);
            inference.warm(spec(model), spec(catalog::VAD_MODEL));
            assert!(inference.wait_idle(Duration::from_secs(10)));
            assert_eq!(inference.loaded_model(), Some(model));
            assert_eq!(LOADS.load(Ordering::SeqCst) - loads, 1);
            assert_eq!(VAD_LOADS.load(Ordering::SeqCst) - vads, 1);
            assert_eq!(CALLS.load(Ordering::SeqCst) - calls, 1);
            assert_eq!(SILENT_CALLS.load(Ordering::SeqCst) - silent, 1);
            assert_eq!(SILENT_SAMPLES.load(Ordering::SeqCst), 8_000);
            // A later recording skips the redundant silent inference once the resident model is warmed.
            inference.warm(spec(model), spec(catalog::VAD_MODEL));
            assert!(inference.wait_idle(Duration::from_secs(10)));
            assert_eq!(LOADS.load(Ordering::SeqCst) - loads, 1);
            assert_eq!(VAD_LOADS.load(Ordering::SeqCst) - vads, 1);
            assert_eq!(CALLS.load(Ordering::SeqCst) - calls, 1);
            assert_eq!(SILENT_CALLS.load(Ordering::SeqCst) - silent, 1);
            inference.shutdown(Duration::from_secs(10));
        }
    }

    #[test]
    fn warm_resets_after_model_switch_and_unload() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let loads = LOADS.load(Ordering::SeqCst);
        let silent = SILENT_CALLS.load(Ordering::SeqCst);

        inference.warm(spec(catalog::DEFAULT_JA_MODEL), spec(catalog::VAD_MODEL));
        assert!(inference.wait_idle(Duration::from_secs(10)));
        assert_eq!(LOADS.load(Ordering::SeqCst) - loads, 1);
        assert_eq!(SILENT_CALLS.load(Ordering::SeqCst) - silent, 1);

        // Same resident model stays warmed.
        inference.warm(spec(catalog::DEFAULT_JA_MODEL), spec(catalog::VAD_MODEL));
        assert!(inference.wait_idle(Duration::from_secs(10)));
        assert_eq!(LOADS.load(Ordering::SeqCst) - loads, 1);
        assert_eq!(SILENT_CALLS.load(Ordering::SeqCst) - silent, 1);

        // Switching to another model resets warmed so the new model warms once.
        inference.warm(spec(catalog::DEFAULT_EN_MODEL), spec(catalog::VAD_MODEL));
        assert!(inference.wait_idle(Duration::from_secs(10)));
        assert_eq!(LOADS.load(Ordering::SeqCst) - loads, 2);
        assert_eq!(SILENT_CALLS.load(Ordering::SeqCst) - silent, 2);

        inference.warm(spec(catalog::DEFAULT_EN_MODEL), spec(catalog::VAD_MODEL));
        assert!(inference.wait_idle(Duration::from_secs(10)));
        assert_eq!(SILENT_CALLS.load(Ordering::SeqCst) - silent, 2);

        // Unloading also resets warmed.
        inference.unload();
        assert!(inference.wait_idle(Duration::from_secs(10)));
        assert_eq!(inference.loaded_model(), None);
        inference.warm(spec(catalog::DEFAULT_EN_MODEL), spec(catalog::VAD_MODEL));
        assert!(inference.wait_idle(Duration::from_secs(10)));
        assert_eq!(LOADS.load(Ordering::SeqCst) - loads, 3);
        assert_eq!(SILENT_CALLS.load(Ordering::SeqCst) - silent, 3);
        inference.shutdown(Duration::from_secs(10));
    }

    #[test]
    fn real_inference_marks_engine_warmed_and_skips_later_warm() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let rt = rt();
        let calls = CALLS.load(Ordering::SeqCst);
        let silent = SILENT_CALLS.load(Ordering::SeqCst);

        // Real transcription warms the loaded engine without needing a silent pass afterward.
        rt.block_on(inference.transcribe(request(vec![0.5; 16_000], catalog::DEFAULT_JA_MODEL)))
            .unwrap();
        assert_eq!(CALLS.load(Ordering::SeqCst) - calls, 1);
        assert_eq!(SILENT_CALLS.load(Ordering::SeqCst) - silent, 0);

        inference.warm(spec(catalog::DEFAULT_JA_MODEL), spec(catalog::VAD_MODEL));
        assert!(inference.wait_idle(Duration::from_secs(10)));
        assert_eq!(CALLS.load(Ordering::SeqCst) - calls, 1);
        assert_eq!(SILENT_CALLS.load(Ordering::SeqCst) - silent, 0);

        // Range transcription also marks the engine warmed after unload.
        inference.unload();
        assert!(inference.wait_idle(Duration::from_secs(10)));
        let ranges = RangesRequest {
            pcm: Arc::new(vec![0.5; 16_000]),
            ranges: std::iter::once(0..16_000).collect(),
            language: Language::Ja,
            model: spec(catalog::DEFAULT_JA_MODEL),
            vocabulary: Arc::from([]),
            cancel: CancelToken::new(),
        };
        rt.block_on(inference.transcribe_ranges(ranges)).unwrap();
        assert_eq!(CALLS.load(Ordering::SeqCst) - calls, 2);

        inference.warm(spec(catalog::DEFAULT_JA_MODEL), spec(catalog::VAD_MODEL));
        assert!(inference.wait_idle(Duration::from_secs(10)));
        assert_eq!(CALLS.load(Ordering::SeqCst) - calls, 2);
        assert_eq!(SILENT_CALLS.load(Ordering::SeqCst) - silent, 0);
        inference.shutdown(Duration::from_secs(10));
    }

    #[test]
    fn every_job_restarts_the_unused_time() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        inference.warm(spec(catalog::DEFAULT_JA_MODEL), spec(catalog::VAD_MODEL));
        assert!(inference.wait_idle(Duration::from_secs(10)));
        thread::sleep(Duration::from_millis(300));
        assert!(inference.unused_for() >= Duration::from_millis(300));
        // A short dictation counts as a use, whenever the app's idle check runs.
        let text = rt()
            .block_on(inference.transcribe(request(vec![0.0; 16_000], catalog::DEFAULT_JA_MODEL)));
        assert!(text.is_ok());
        assert!(inference.unused_for() < Duration::from_millis(300));
        inference.shutdown(Duration::from_secs(10));
    }

    #[test]
    fn timed_out_preview_keeps_one_slot_and_yields_to_dictation_and_final_windows() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        *ENGINE_GATE.lock().unwrap() = Some((entered_tx, release));
        inference.warm(spec(catalog::DEFAULT_JA_MODEL), spec(catalog::VAD_MODEL));
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        let window = |cancel| MeetingWindowRequest {
            pcm: vec![0.5; 32_000],
            language: Language::Ja,
            model: spec(catalog::DEFAULT_JA_MODEL),
            vad: spec(catalog::VAD_MODEL),
            vocabulary: Arc::from([]),
            cancel,
            deadline: Duration::from_millis(5),
        };
        let cancel = CancelToken::new();
        assert!(matches!(
            inference.preview_window(window(cancel.clone())),
            Err(InferenceError::Timeout)
        ));
        assert!(cancel.is_cancelled());
        assert!(
            inference
                .preview_window(window(CancelToken::new()))
                .unwrap()
                .is_none()
        );
        // Model a stop with both wakes coalesced behind a foreground job.
        let (reply, final_window) = std::sync::mpsc::channel();
        inference
            .background
            .send(Job::MeetingWindow {
                req: MeetingWindowRequest {
                    deadline: Duration::from_secs(10),
                    ..window(CancelToken::new())
                },
                reply,
                preview: None,
                queued_at: Instant::now(),
            })
            .unwrap();
        inference.tx.send(Job::Wake).unwrap();
        let (reply, mut dictation) = oneshot::channel();
        inference
            .tx
            .send(Job::Transcribe {
                req: request(vec![0.5; 16_000], catalog::DEFAULT_JA_MODEL),
                reply,
            })
            .unwrap();
        release_tx.send(()).unwrap();
        let result = final_window
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert!(result.is_some());
        assert!(dictation.try_recv().unwrap().is_ok());
        assert_eq!(inference.preview.available_permits(), 1);
        inference.shutdown(Duration::from_secs(10));
    }

    #[test]
    fn queued_warm_calls_coalesce_across_clones() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        *ENGINE_GATE.lock().unwrap() = Some((entered_tx, release));
        let (reply, mut done) = oneshot::channel();
        inference
            .tx
            .send(Job::Transcribe {
                req: request(vec![0.5; 16_000], catalog::DEFAULT_JA_MODEL),
                reply,
            })
            .unwrap();
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        let calls = CALLS.load(Ordering::SeqCst);
        for i in 0..20 {
            let model = if i == 0 {
                catalog::DEFAULT_EN_MODEL
            } else {
                catalog::DEFAULT_JA_MODEL
            };
            inference
                .clone()
                .warm(spec(model), spec(catalog::VAD_MODEL));
        }
        release_tx.send(()).unwrap();
        assert!(inference.wait_idle(Duration::from_secs(10)));
        assert_eq!(CALLS.load(Ordering::SeqCst) - calls, 2);
        assert_eq!(inference.loaded_model(), Some(catalog::DEFAULT_EN_MODEL));
        assert!(done.try_recv().unwrap().is_ok());
        inference.shutdown(Duration::from_secs(10));
    }

    #[test]
    fn running_warm_coalesces_and_stop_queued_behind_it_gets_only_real_text() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        *ENGINE_GATE.lock().unwrap() = Some((entered_tx, release));
        let calls = CALLS.load(Ordering::SeqCst);
        inference.warm(spec(catalog::DEFAULT_JA_MODEL), spec(catalog::VAD_MODEL));
        // warm returned while recognition is still blocked inside the engine.
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        for _ in 0..20 {
            inference.warm(spec(catalog::DEFAULT_JA_MODEL), spec(catalog::VAD_MODEL));
        }
        let out = rt().block_on(async {
            // Poll the public transcription API to queue stop before releasing warm-up.
            let stop = inference.transcribe(request(vec![0.5; 32_000], catalog::DEFAULT_JA_MODEL));
            tokio::pin!(stop);
            tokio::select! {
                biased;
                _ = &mut stop => panic!("stop must wait for warm-up"),
                _ = std::future::ready(()) => {}
            }
            release_tx.send(()).unwrap();
            tokio::time::timeout(Duration::from_secs(10), stop)
                .await
                .unwrap()
                .unwrap()
        });
        assert_eq!(out.raw.unwrap().text, "w32000");
        assert_eq!(CALLS.load(Ordering::SeqCst) - calls, 2);
        inference.shutdown(Duration::from_secs(10));
    }

    #[test]
    fn warm_and_stream_start_in_either_order_preserve_offline_text_and_work_ahead() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let rt = rt();
        let pcm = long_pcm();
        let offline = rt
            .block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(10),
                    inference.transcribe(request(pcm.clone(), catalog::DEFAULT_JA_MODEL)),
                )
                .await
                .unwrap()
                .unwrap()
            })
            .raw
            .unwrap()
            .text;
        for warm_first in [true, false] {
            inference.unload();
            assert!(inference.wait_idle(Duration::from_secs(10)));
            let id = StreamId(80);
            let calls = CALLS.load(Ordering::SeqCst);
            if warm_first {
                inference.warm(spec(catalog::DEFAULT_JA_MODEL), spec(catalog::VAD_MODEL));
            }
            inference.stream_start(
                id,
                stream_request(catalog::DEFAULT_JA_MODEL, CancelToken::new()),
            );
            if !warm_first {
                inference.warm(spec(catalog::DEFAULT_JA_MODEL), spec(catalog::VAD_MODEL));
            }
            push_all(&inference, id, &pcm);
            // Warm-up plus two streamed chunks, proving S1 did not fall back to offline.
            assert_eq!(CALLS.load(Ordering::SeqCst) - calls, 3);
            let out = rt.block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(10),
                    inference.stream_finish(id, request(pcm.clone(), catalog::DEFAULT_JA_MODEL)),
                )
                .await
                .unwrap()
                .unwrap()
            });
            assert_eq!(out.raw.unwrap().text, offline);
            assert_eq!(CALLS.load(Ordering::SeqCst) - calls, 4);
        }
        inference.shutdown(Duration::from_secs(10));
    }

    #[test]
    fn silence_is_no_speech() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let out = rt()
            .block_on(inference.transcribe(request(vec![0.0; 16_000], catalog::DEFAULT_JA_MODEL)))
            .unwrap();
        assert!(out.raw.is_none());
        assert_eq!(out.model_id, catalog::DEFAULT_JA_MODEL);
    }

    #[test]
    fn short_speech_is_one_chunk_over_the_whole_buffer() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let mut pcm = vec![0.0; 32_000];
        pcm[8_000..16_000].fill(0.5);
        let out = rt()
            .block_on(inference.transcribe(request(pcm, catalog::DEFAULT_JA_MODEL)))
            .unwrap();
        assert_eq!(out.raw.unwrap().text, "w32000");
    }

    #[test]
    fn long_speech_is_chunked_and_joined() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let out = rt()
            .block_on(inference.transcribe(request(long_pcm(), catalog::DEFAULT_JA_MODEL)))
            .unwrap();
        let text = out.raw.unwrap().text;
        assert!(
            text.split(' ').count() >= 2,
            "expected several chunks, got {text}"
        );
    }

    #[test]
    fn hallucination_becomes_no_speech() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let out = rt()
            .block_on(inference.transcribe(request(vec![0.95; 16_000], catalog::DEFAULT_EN_MODEL)))
            .unwrap();
        assert!(out.raw.is_none());
    }

    #[test]
    fn cancelled_request_returns_cancelled() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let req = request(vec![0.5; 16_000], catalog::DEFAULT_JA_MODEL);
        req.cancel.cancel();
        let result = rt().block_on(inference.transcribe(req));
        assert!(matches!(result, Err(InferenceError::Cancelled)));
    }

    #[test]
    fn switching_models_unloads_the_old_one_first() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let rt = rt();
        let before_unloads = UNLOADS.load(Ordering::SeqCst);
        rt.block_on(inference.transcribe(request(vec![0.5; 16_000], catalog::DEFAULT_JA_MODEL)))
            .unwrap();
        assert_eq!(inference.loaded_model(), Some(catalog::DEFAULT_JA_MODEL));
        rt.block_on(inference.transcribe(request(vec![0.5; 16_000], catalog::DEFAULT_EN_MODEL)))
            .unwrap();
        assert_eq!(inference.loaded_model(), Some(catalog::DEFAULT_EN_MODEL));
        assert!(UNLOADS.load(Ordering::SeqCst) > before_unloads);
        assert!(LOADS.load(Ordering::SeqCst) >= 2);
    }

    // --- streaming ---

    #[test]
    fn ten_minute_backlog_is_bounded_and_finish_uses_offline_text() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let rt = rt();
        let mut pcm = long_pcm();
        pcm.resize(600 * 16000, 0.0);
        let offline = rt
            .block_on(inference.transcribe(request(pcm.clone(), catalog::DEFAULT_JA_MODEL)))
            .unwrap();
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        *ENGINE_GATE.lock().unwrap() = Some((entered_tx, release));
        let (reply, reply_rx) = oneshot::channel();
        inference
            .tx
            .send(Job::Transcribe {
                req: request(vec![0.5; 16000], catalog::DEFAULT_JA_MODEL),
                reply,
            })
            .unwrap();
        entered.recv_timeout(Duration::from_secs(3)).unwrap();
        let id = StreamId(77);
        inference.stream_start(
            id,
            stream_request(catalog::DEFAULT_JA_MODEL, CancelToken::new()),
        );
        let tap = inference.stream_tap(id);
        let buffer = inference
            .stream_buffer
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .1
            .clone();
        // No inference work can run while ten minutes of audio arrive through the real tap.
        for piece in pcm.chunks(4000) {
            tap(piece);
            assert!(buffer.lock().unwrap().pcm.len() <= MAX_PENDING_SAMPLES);
        }
        assert!(buffer.lock().unwrap().abandoned);
        assert!(buffer.lock().unwrap().pcm.is_empty());
        release_tx.send(()).unwrap();
        let out = rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), async {
                reply_rx.await.unwrap().unwrap();
                inference
                    .stream_finish(id, request(pcm, catalog::DEFAULT_JA_MODEL))
                    .await
                    .unwrap()
            })
            .await
            .unwrap()
        });
        assert_eq!(out.raw.unwrap().text, offline.raw.unwrap().text);
    }

    #[test]
    fn stream_gives_the_offline_text_and_works_ahead() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let rt = rt();
        let pcm = long_pcm();
        let offline = rt
            .block_on(inference.transcribe(request(pcm.clone(), catalog::DEFAULT_JA_MODEL)))
            .unwrap();
        let offline_text = offline.raw.unwrap().text;
        assert_eq!(offline_text.split(' ').count(), 3, "{offline_text}");

        let id = StreamId(7);
        inference.stream_start(
            id,
            stream_request(catalog::DEFAULT_JA_MODEL, CancelToken::new()),
        );
        let calls_before = CALLS.load(Ordering::SeqCst);
        push_all(&inference, id, &pcm);
        let ahead = CALLS.load(Ordering::SeqCst) - calls_before;
        assert_eq!(
            ahead, 2,
            "two chunks close while recording, the third is the tail"
        );

        let out = rt
            .block_on(inference.stream_finish(id, request(pcm, catalog::DEFAULT_JA_MODEL)))
            .unwrap();
        assert_eq!(out.raw.unwrap().text, offline_text);
        assert_eq!(CALLS.load(Ordering::SeqCst) - calls_before, 3);
    }

    #[test]
    fn stream_short_recording_discards_partials_and_runs_whole() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let rate = 16_000;
        let mut pcm = vec![0.0; 20 * rate];
        pcm[rate..5 * rate].fill(0.5);
        pcm[8 * rate..19 * rate].fill(0.5);
        let id = StreamId(8);
        inference.stream_start(
            id,
            stream_request(catalog::DEFAULT_JA_MODEL, CancelToken::new()),
        );
        push_all(&inference, id, &pcm);
        let out = rt()
            .block_on(inference.stream_finish(id, request(pcm, catalog::DEFAULT_JA_MODEL)))
            .unwrap();
        assert_eq!(out.raw.unwrap().text, "w320000");
    }

    /// Wave 1: a short recording never re-runs the whole-buffer Silero pass at stop. The stream's
    /// own detection proved speech and the plan fits one chunk, so the stop is the recognition
    /// alone.
    #[test]
    fn short_stream_finish_does_not_rerun_the_offline_vad() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let rate = 16_000;
        let mut pcm = vec![0.0; 20 * rate];
        pcm[rate..5 * rate].fill(0.5);
        pcm[8 * rate..19 * rate].fill(0.5);
        let id = StreamId(20);
        let before = VAD_REGIONS_CALLS.load(Ordering::SeqCst);
        inference.stream_start(
            id,
            stream_request(catalog::DEFAULT_JA_MODEL, CancelToken::new()),
        );
        push_all(&inference, id, &pcm);
        let out = rt()
            .block_on(inference.stream_finish(id, request(pcm, catalog::DEFAULT_JA_MODEL)))
            .unwrap();
        // Still the whole buffer in one piece, as the offline path would transcribe it.
        assert_eq!(out.raw.unwrap().text, "w320000");
        assert_eq!(
            VAD_REGIONS_CALLS.load(Ordering::SeqCst) - before,
            0,
            "the offline whole-recording VAD must not run again at stop"
        );
        inference.shutdown(Duration::from_secs(10));
    }

    #[test]
    fn stream_without_speech_is_no_speech() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let pcm = vec![0.0; 70 * 16_000];
        let id = StreamId(9);
        inference.stream_start(
            id,
            stream_request(catalog::DEFAULT_JA_MODEL, CancelToken::new()),
        );
        push_all(&inference, id, &pcm);
        let out = rt()
            .block_on(inference.stream_finish(id, request(pcm, catalog::DEFAULT_JA_MODEL)))
            .unwrap();
        assert!(out.raw.is_none());
    }

    #[test]
    fn stream_cancelled_token_is_cancelled() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let pcm = long_pcm();
        let cancel = CancelToken::new();
        let id = StreamId(10);
        inference.stream_start(
            id,
            stream_request(catalog::DEFAULT_JA_MODEL, cancel.clone()),
        );
        push_all(&inference, id, &pcm);
        cancel.cancel();
        let mut req = request(pcm, catalog::DEFAULT_JA_MODEL);
        req.cancel = cancel;
        let result = rt().block_on(inference.stream_finish(id, req));
        assert!(
            matches!(result, Err(InferenceError::Cancelled)),
            "{result:?}"
        );
    }

    #[test]
    fn stream_cancel_and_unknown_id_fall_back_to_offline() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let rt = rt();
        let pcm = long_pcm();
        let offline = rt
            .block_on(inference.transcribe(request(pcm.clone(), catalog::DEFAULT_JA_MODEL)))
            .unwrap()
            .raw
            .unwrap()
            .text;

        let id = StreamId(11);
        inference.stream_start(
            id,
            stream_request(catalog::DEFAULT_JA_MODEL, CancelToken::new()),
        );
        push_all(&inference, id, &pcm[..pcm.len() / 2]);
        inference.stream_cancel(id);
        let out = rt
            .block_on(inference.stream_finish(id, request(pcm.clone(), catalog::DEFAULT_JA_MODEL)))
            .unwrap();
        assert_eq!(out.raw.unwrap().text, offline);

        let out = rt
            .block_on(
                inference.stream_finish(StreamId(99), request(pcm, catalog::DEFAULT_JA_MODEL)),
            )
            .unwrap();
        assert_eq!(out.raw.unwrap().text, offline);
    }

    #[test]
    fn stream_length_mismatch_falls_back_to_offline() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let rt = rt();
        let pcm = long_pcm();
        let id = StreamId(12);
        inference.stream_start(
            id,
            stream_request(catalog::DEFAULT_JA_MODEL, CancelToken::new()),
        );
        push_all(&inference, id, &pcm);
        // The recorder reports one sample less than was pushed: the recording wins.
        let shorter = pcm[..pcm.len() - 1].to_vec();
        let offline = rt
            .block_on(inference.transcribe(request(shorter.clone(), catalog::DEFAULT_JA_MODEL)))
            .unwrap()
            .raw
            .unwrap()
            .text;
        let out = rt
            .block_on(inference.stream_finish(id, request(shorter, catalog::DEFAULT_JA_MODEL)))
            .unwrap();
        assert_eq!(out.raw.unwrap().text, offline);
    }

    #[test]
    fn a_new_stream_replaces_the_old_one() {
        let _serial = serial();
        let inference = Inference::spawn(engines, vads);
        let pcm = long_pcm();
        inference.stream_start(
            StreamId(13),
            stream_request(catalog::DEFAULT_JA_MODEL, CancelToken::new()),
        );
        push_all(&inference, StreamId(13), &pcm[..pcm.len() / 2]);
        inference.stream_start(
            StreamId(14),
            stream_request(catalog::DEFAULT_JA_MODEL, CancelToken::new()),
        );
        push_all(&inference, StreamId(14), &pcm);
        // Pushes for the replaced stream are ignored.
        push_all(&inference, StreamId(13), &pcm);
        let out = rt()
            .block_on(
                inference.stream_finish(StreamId(14), request(pcm, catalog::DEFAULT_JA_MODEL)),
            )
            .unwrap();
        assert_eq!(out.raw.unwrap().text.split(' ').count(), 3);
    }
}
