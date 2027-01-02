//! SOT: session-state-machine
//! What: the state of one dictation (record -> transcribe -> deliver) and every transition.
//! Why: Esc, timeouts, stale results and stale timers are decided in one pure place that
//!      unit tests cover completely (guardrails G5 and G9).
//! Where: `crates/murmur-runtime/src/controller.rs` feeds events into `Machine::step` and executes the
//!        returned effects. Tests live at the end of this file.
//!
//! Transition table (the code below implements exactly this):
//!
//! | State                      | Event                          | Next / effects                                   |
//! |----------------------------|--------------------------------|--------------------------------------------------|
//! | Idle                       | HotkeyDown                     | Recording; StartCapture, SetEscCapture(true), max timer |
//! | Recording                  | HotkeyDown (toggle) / HotkeyUp (push-to-talk) / PillClicked / max timer / MicDisconnected | Transcribing; StopCapture, Transcribe, timeout timer |
//! | Recording                  | Esc                            | CancelPending(from Recording); PauseCapture, 3 s timer |
//! | Recording / CancelPending(Rec) | CaptureFailed              | Idle + notice; DropAudio, SetEscCapture(false)   |
//! | Transcribing / CancelPending(Tx) | CaptureFailed            | Idle + notice; CancelTranscription, DropAudio, SetEscCapture(false) |
//! | CancelPending(Rec)         | Esc / PillClicked              | Recording; ResumeCapture, max timer re-armed with the time left |
//! | CancelPending(Rec)         | HotkeyDown                     | Transcribing (audio heard during the pause is dropped) |
//! | CancelPending(Rec)         | HotkeyUp                       | ignored: releasing a push-to-talk key after Esc is not a decision; the countdown or a press decides |
//! | CancelPending(Rec)         | MicDisconnected                | stays, marks the microphone lost; Esc / PillClicked then transcribe what was recorded |
//! | CancelPending(any)         | 3 s timer                      | Idle; audio and result discarded, nothing saved  |
//! | Transcribing               | Transcribed(Text)              | Delivering; SetEscCapture(false), Deliver, delivery timer |
//! | Transcribing               | Transcribed(NoSpeech)          | Idle + notice; DropAudio                         |
//! | Transcribing               | Transcribed(Failed) / timeout  | Idle + notice; SaveFailure (audio kept), engine cancelled on timeout |
//! | Transcribing               | Esc                            | CancelPending(from Transcribing); engine keeps running |
//! | Transcribing / CancelPending(Tx) | ModelLoading             | timeout re-armed with the 60 s model load budget |
//! | CancelPending(Tx)          | Transcribed / timeout          | stays; the outcome is held                       |
//! | CancelPending(Tx)          | Esc / PillClicked              | the held outcome is handled, or back to Transcribing |
//! | Delivering                 | Delivered / delivery timer     | Idle + notice; SaveSuccess (after the paste, G9) |
//! | Idle with notice           | notice timer                   | Idle (pill hides)                                |
//! | Idle with notice           | HotkeyDown                     | Recording (the notice is replaced by the pill)   |
//! | Transcribing / Delivering  | HotkeyDown / HotkeyUp          | ignored                                          |
//!
//! Every other (state, event) pair is ignored. In push-to-talk, `HotkeyDown` while recording is
//! key repeat and is ignored; after a resume with the key already up, press and release stops. A result or timer that carries an id other than
//! the current one is stale and ignored. Esc is captured exactly while the state is Recording,
//! CancelPending, Transcribing, Composing or Refining, so Esc reaches other apps the rest of the
//! time.
//!
//! Annotation sessions (experimental; `SessionKind::Annotation`) record the screen next to the
//! microphone and end with a composed bundle instead of plain text. Their rows:
//!
//! | State                      | Event                          | Next / effects                                   |
//! |----------------------------|--------------------------------|--------------------------------------------------|
//! | Idle                       | AnnotationsHotkey              | Recording(Annotation); StartCapture, StartScreen, ShowOverlay, SetEscCapture(true), 3 min timer |
//! | Idle                       | AnnotationsRefused             | Idle + notice; nothing is recorded               |
//! | Recording(Annotation)      | AnnotationsHotkey / PillClicked / max timer / MicDisconnected | Transcribing(Annotation); StopCapture, StopScreen, HideOverlay, PlanKeyframes, TranscribeSegments, timeout timer |
//! | Recording(Annotation)      | ScreenFailed                   | stays, marks the screen lost; the pictures so far are used at stop |
//! | Recording(Annotation)      | Esc                            | CancelPending; PauseCapture, PauseScreen, 3 s timer |
//! | Recording(Annotation)      | HotkeyDown / HotkeyUp          | ignored (one recording at a time)                |
//! | Recording(Dictation) / Transcribing / Composing / Delivering | AnnotationsHotkey | ignored                           |
//! | Recording(Annotation) / CancelPending(Rec) | CaptureFailed  | Idle + notice; StopScreen, HideOverlay, DropAll, SetEscCapture(false) |
//! | CancelPending(Rec, Annotation) | Esc / PillClicked          | Recording; ResumeCapture, ResumeScreen, max timer re-armed |
//! | CancelPending(Rec, Annotation) | AnnotationsHotkey          | Transcribing(Annotation), as a stop               |
//! | CancelPending(Rec, Annotation) | 3 s timer                  | Idle; StopCapture, StopScreen, HideOverlay, DropAll |
//! | Transcribing(Annotation)   | Planned                        | stays; remembers how many keyframes and marks there are |
//! | Transcribing(Annotation)   | Transcribed(Text)              | Composing; Compose(words), 5 s timer             |
//! | Transcribing(Annotation)   | Transcribed(NoSpeech)          | Composing without words when there is a mark (or the plan is unknown); else Idle + notice, DropAll |
//! | Transcribing(Annotation)   | Transcribed(Failed) / timeout  | Composing; Compose(failed words); the audio is kept |
//! | Transcribing(Annotation) / CancelPending(Tx) | CaptureFailed | Idle + notice; CancelTranscription, DropAll     |
//! | Composing                  | Composed(Bundle)               | Delivering; SetEscCapture(false), DeliverBundle, bundle delivery timer |
//! | Composing                  | Composed(WordsOnly)            | Delivering; SetEscCapture(false), DeliverText (no ink: the words as a dictation), delivery timer |
//! | Composing                  | Composed(Failed) / 5 s timer   | Delivering; SetEscCapture(false), DeliverText (the pictures were lost: words only), bundle delivery timer |
//! | Composing                  | Esc                            | CancelPending; the compose keeps running and its outcome is held |
//! | CancelPending(Compose)     | Esc / PillClicked              | the held outcome is handled, or back to Composing |
//! | CancelPending(Compose/Tx, Annotation) | 3 s timer           | Idle; DropAll                                    |
//! | Delivering(Annotation)     | Delivered / delivery timer     | Idle + notice; SaveAnnotation (after the paste, G9) |
//! | any annotation state but Delivering | AnnotationsDisabled    | Idle, no notice; the screen and the overlay are released, the engine cancelled, DropAll |
//!
//! Every dictation row above is unchanged by the annotation rows.
//!
//! Refine (experimental, `refine.rs`): a dictation may carry a refine kind, chosen at the
//! hotkey press and fixed for the recording like the language (`HotkeyDown { refine }`). Its
//! `RefinePlan` also carries the lists flag through warm-up and generation. Translation records
//! Japanese and always uses lists-on for its pre-clean. Its rows:
//!
//! | State                      | Event                          | Next / effects                                   |
//! |----------------------------|--------------------------------|--------------------------------------------------|
//! | Idle                       | HotkeyDown(refine: Some(k))    | Recording(refine k); StartCapture, SetEscCapture(true), max timer, WarmRefiner(k) |
//! | Recording / CancelPending(Rec) | HotkeyDown / HotkeyUp (any refine) | as without refine; the kind does not change  |
//! | Transcribing(Clean)        | Transcribed(Text) short or long (`refine::clean_gate`) | Delivering; Deliver(rule text), refine Skipped; long only: CleanupSkipped notice after delivery |
//! | Transcribing(Some(k))      | Transcribed(Text)              | Refining; Refine(k, rule text), refine timer (`refine::timeout_ms`) |
//! | Refining                   | Refined(Text)                  | Delivering; SetEscCapture(false), Deliver(refined), refine Ok |
//! | Refining(Clean)            | Refined(Failed / TimedOut) / refine timer | Delivering; Deliver(rule text), refine Failed / Timeout, then CleanupSkipped notice; the timer also CancelRefine |
//! | Refining(Translate)        | Refined(Failed / TimedOut) / refine timer | Delivering; Deliver(Japanese, copy only: RefineFailed), refine Failed / Timeout |
//! | Refining / CancelPending(Ref) | RefinerLoading              | the refine timer re-armed once with the 60 s load budget |
//! | Refining                   | Esc                            | CancelPending(from Refining); the refine keeps running |
//! | CancelPending(Ref)         | Refined / refine timer         | stays; the outcome is held (the timer also CancelRefine) |
//! | CancelPending(Ref)         | Esc / PillClicked              | the held outcome is handled, or back to Refining |
//! | CancelPending(Ref)         | 3 s timer                      | Idle; CancelRefine, DropAudio                    |
//! | Recording / CancelPending(Rec) of kind k | RefineDisabled(k) | Idle, no notice; capture stopped, DropAudio (as AnnotationsDisabled) |
//! | Transcribing / CancelPending(Tx) of kind k | RefineDisabled(k) | stays; the text then goes out as a failed refine (refine Failed) |
//! | Refining(k)                | RefineDisabled(k)              | Delivering as for Refined(Failed); CancelRefine  |
//! | CancelPending(Ref) of kind k | RefineDisabled(k)            | stays; the held outcome becomes Failed (CancelRefine while none is held) |
//! | Transcribing / Refining / Delivering | HotkeyDown            | ignored                                          |
//!
//! Leaving the refine phase always delivers or emits `CancelRefine`; the randomized test checks it.

use serde::{Deserialize, Serialize};

use crate::Millis;
use crate::refine::{self, CleanGate, RefineKind, RefinePlan, RefineStatus};
use crate::settings::RecordMode;

pub const CANCEL_WINDOW_MS: Millis = 3_000;
/// The longest recording. At this length the recording stops and is transcribed.
pub const MAX_RECORDING_MS: Millis = 10 * 60 * 1_000;
/// The longest annotation recording (screen pictures are costly to keep).
pub const MAX_ANNOTATION_RECORDING_MS: Millis = 3 * 60 * 1_000;
/// Budget for drawing the keyframes and the contact sheet. Past it, the words go out alone.
pub const COMPOSE_TIMEOUT_MS: Millis = 5_000;
/// Transcription timeout = base + factor x recorded length.
pub const TRANSCRIBE_TIMEOUT_BASE_MS: Millis = 15_000;
pub const TRANSCRIBE_TIMEOUT_PER_RECORDED_MS: f64 = 0.5;
/// Safety net if the output adapter never reports back (its own paste timeout is 1 s).
pub const DELIVERY_TIMEOUT_MS: Millis = 2_500;
/// A bundle paste brings the app back to the front and pastes up to `MAX_KEYFRAMES` pictures
/// before the words, so it may take longer than a text paste.
pub const BUNDLE_DELIVERY_TIMEOUT_MS: Millis = 5_000;
/// Extra budget when the model must be loaded before transcribing (model load 60 s).
pub const MODEL_LOAD_TIMEOUT_MS: Millis = 60_000;
/// How long the pill shows a result before it hides.
pub const NOTICE_OK_MS: Millis = 800;
pub const NOTICE_ERROR_MS: Millis = 2_800;

/// One recording, from hotkey to delivery. Results that carry another id are stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SessionId(pub u64);

/// A timer armed by `Effect::ArmTimer`. A fired timer whose id the state no longer holds is stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TimerId(pub u64);

/// Final text of a transcription. `Debug` never prints the content (guardrail G7).
#[derive(Clone, PartialEq, Eq)]
pub struct TranscriptText(pub String);

impl std::fmt::Debug for TranscriptText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<redacted {} chars>", self.0.chars().count())
    }
}

/// Why the microphone could not record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureError {
    PermissionDenied,
    NoDevice,
    OpenTimeout,
    DeviceError,
    /// Another capture (a meeting, a translation) holds the microphone.
    Busy,
}

/// Why a transcription failed. The audio is kept and the history shows a retry button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The engine did not finish within the transcription timeout.
    Timeout,
    /// Speech was detected but the model returned no text.
    EmptyResult,
    /// The model for the language is not downloaded.
    ModelMissing,
    /// The model file could not be loaded (corrupt, out of memory, device error).
    ModelLoadFailed,
    /// Any other engine error.
    Engine,
    /// The captured audio could not be read back.
    Audio,
}

/// What the engine produced for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscribeOutcome {
    Text(TranscriptText),
    /// Voice activity detection found no speech. Nothing is saved.
    NoSpeech,
    Failed(FailureKind),
}

/// Why the text was only copied and not pasted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyReason {
    AutoPasteOff,
    NoAccessibility,
    SecureInput,
    PasteFailed,
    /// The app the annotation was started in is not in front (it quit, or macOS refused to
    /// bring it back), so nothing was pasted anywhere else.
    TargetNotInFront,
    /// The translation failed: the Japanese is on the clipboard and nothing was pasted (C5).
    RefineFailed,
}

/// What the output adapter did with the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeliveryOutcome {
    Pasted,
    /// Original transcription offered in the local editor. Clipboard unchanged.
    Previewed,
    /// The local editor could not be opened. Clipboard unchanged.
    PreviewUnavailable,
    Copied {
        reason: CopyReason,
    },
    /// The output adapter did not answer in time. The text is most likely on the clipboard.
    Unconfirmed,
}

/// What a session records and delivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    /// Microphone only; the text is pasted.
    Dictation,
    /// Microphone and screen; a bundle of pictures and words is pasted (experimental).
    Annotation,
}

/// Why an annotation recording could not start. Decided by the controller before the event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationsRefusal {
    ScreenRecordingDenied,
    MicrophoneDenied,
}

/// What `Effect::Compose` writes as the words of the bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeWords {
    /// The transcribed segments held by the controller.
    Transcribed,
    /// Nothing was said; the bundle has pictures and marks only.
    None,
    /// The transcription failed; the summary says so in place of the words.
    Failed,
}

/// What the refiner produced for a session (`refine::run`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefineOutcome {
    Text(TranscriptText),
    /// The model failed, was unavailable, or its answer broke a validation rule.
    Failed,
    /// A step's own budget ran out before the machine's timer.
    TimedOut,
}

/// What the compose step produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeOutcome {
    /// Pictures and summary are ready. `images` is how many pictures were drawn.
    Bundle { images: u32 },
    /// Nothing was drawn, so no picture was wanted: the words go out as a dictation.
    WordsOnly,
    /// The pictures could not be made; only the words can be delivered.
    Failed,
}

/// What `Effect::PlanKeyframes` found, reported back with `Event::Planned`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlanCounts {
    pub keyframes: u32,
    pub marks: u32,
}

/// Short feedback the pill shows before it hides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Notice {
    Delivered {
        outcome: DeliveryOutcome,
    },
    /// Cleanup failed, timed out, or was too long; the rule text was delivered instead.
    CleanupSkipped {
        outcome: DeliveryOutcome,
    },
    NoSpeech,
    /// The audio is saved in the history and can be retried.
    Failed {
        failure: FailureKind,
    },
    CaptureFailed {
        error: CaptureError,
    },
    /// An annotation bundle went out. `images` is 0 when only the words were pasted.
    AnnotationDelivered {
        outcome: DeliveryOutcome,
        images: u32,
    },
    /// An annotation recording had neither speech nor marks; nothing is kept.
    AnnotationEmpty,
    /// An annotation recording could not start (a permission is missing).
    AnnotationsRefused {
        reason: AnnotationsRefusal,
    },
}

impl Notice {
    pub fn duration_ms(self) -> Millis {
        match self {
            Notice::Delivered {
                outcome: DeliveryOutcome::Pasted | DeliveryOutcome::Previewed,
            }
            | Notice::AnnotationDelivered {
                outcome: DeliveryOutcome::Pasted | DeliveryOutcome::Previewed,
                ..
            } => NOTICE_OK_MS,
            Notice::Delivered {
                outcome: DeliveryOutcome::Copied { .. },
            }
            | Notice::AnnotationDelivered {
                outcome: DeliveryOutcome::Copied { .. },
                ..
            } => NOTICE_ERROR_MS,
            Notice::Delivered {
                outcome: DeliveryOutcome::Unconfirmed | DeliveryOutcome::PreviewUnavailable,
            }
            | Notice::AnnotationDelivered {
                outcome: DeliveryOutcome::Unconfirmed | DeliveryOutcome::PreviewUnavailable,
                ..
            } => NOTICE_ERROR_MS,
            Notice::CleanupSkipped { .. } => NOTICE_OK_MS,
            Notice::NoSpeech | Notice::AnnotationEmpty => NOTICE_OK_MS * 2,
            Notice::Failed { .. }
            | Notice::CaptureFailed { .. }
            | Notice::AnnotationsRefused { .. } => NOTICE_ERROR_MS,
        }
    }
}

/// Inputs to the state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The main hotkey (or the alternate language or translation hotkey) went down. `mode` is
    /// read from settings at the moment of the press; `refine` includes the task and lists flag.
    /// Both are fixed for the recording it starts.
    HotkeyDown {
        mode: RecordMode,
        refine: Option<RefinePlan>,
    },
    /// The main hotkey went up (only push-to-talk uses it).
    HotkeyUp,
    PillClicked,
    Esc,
    TimerFired(TimerId),
    CaptureFailed {
        session: SessionId,
        error: CaptureError,
    },
    MicDisconnected {
        session: SessionId,
    },
    Transcribed {
        session: SessionId,
        outcome: TranscribeOutcome,
    },
    Delivered {
        session: SessionId,
        outcome: DeliveryOutcome,
    },
    /// The model for this session is still loading: the transcription timeout is re-armed once
    /// with the model load budget added, so a normal first load is not reported as a failure.
    ModelLoading {
        session: SessionId,
    },
    /// The annotations hotkey was pressed and the controller found the permissions in place.
    /// Press to start, press again to stop; there is no push-to-talk for annotations.
    AnnotationsHotkey,
    /// The annotations hotkey was pressed but a permission is missing.
    AnnotationsRefused {
        reason: AnnotationsRefusal,
    },
    /// The screen capture stopped working. The recording goes on without new pictures.
    ScreenFailed {
        session: SessionId,
    },
    /// `Effect::PlanKeyframes` is done.
    Planned {
        session: SessionId,
        counts: PlanCounts,
    },
    /// `Effect::Compose` is done.
    Composed {
        session: SessionId,
        outcome: ComposeOutcome,
    },
    /// The user switched the feature off: an annotation session in progress ends at once and
    /// keeps nothing. A delivery in flight finishes. Dictation sessions ignore it.
    AnnotationsDisabled,
    /// `Effect::Refine` is done (or gave up).
    Refined {
        session: SessionId,
        outcome: RefineOutcome,
    },
    /// The refiner has to start a sidecar or load a model first: the refine timer is re-armed
    /// once with the model load budget added, so a cold start is not reported as a failure.
    RefinerLoading {
        session: SessionId,
    },
    /// The user switched a refine feature off. A recording of that kind ends at once and keeps
    /// nothing; once the recording has ended, the words are kept and go out as a failed refine
    /// (a translation copies the Japanese). A delivery in flight finishes; other sessions ignore
    /// it.
    RefineDisabled {
        kind: RefineKind,
    },
}

/// Instructions for the controller. Executed in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Open the microphone and the spool file. Read language and device from settings now.
    StartCapture {
        session: SessionId,
        kind: SessionKind,
    },
    /// Keep the stream open but drop incoming audio (cancel countdown).
    PauseCapture {
        session: SessionId,
    },
    ResumeCapture {
        session: SessionId,
    },
    /// Close the microphone. The audio stays in memory and in the spool until a later effect.
    StopCapture {
        session: SessionId,
    },
    /// Run the engine on the session audio and report `Event::Transcribed`.
    Transcribe {
        session: SessionId,
    },
    /// Ask the engine to stop work for this session. Any late result is stale.
    CancelTranscription {
        session: SessionId,
    },
    /// Put the text on the clipboard and paste it, then report `Event::Delivered`. With
    /// `copy_only` the text only goes to the clipboard and the outcome is `Copied` with that
    /// reason.
    Deliver {
        session: SessionId,
        text: TranscriptText,
        copy_only: Option<CopyReason>,
    },
    /// After delivery: write history and daily stats, delete the spool file. `refine` is how the
    /// refine step ended (`None`: the session had none).
    SaveSuccess {
        session: SessionId,
        outcome: DeliveryOutcome,
        refine: Option<RefineStatus>,
    },
    /// Write a failed history row and keep the audio for a retry.
    SaveFailure {
        session: SessionId,
        failure: FailureKind,
    },
    /// Delete the audio and forget the session. Nothing goes to the history.
    DropAudio {
        session: SessionId,
    },
    /// Register (true) or unregister (false) the global Esc hotkey.
    SetEscCapture(bool),
    ArmTimer {
        id: TimerId,
        after_ms: Millis,
    },
    // --- annotation sessions ---
    /// Start taking pictures of the screen under the mouse; report `Event::ScreenFailed` on error.
    StartScreen {
        session: SessionId,
    },
    /// Keep the screen stream but drop its pictures (cancel countdown).
    PauseScreen {
        session: SessionId,
    },
    ResumeScreen {
        session: SessionId,
    },
    /// Stop taking pictures. The candidates stay on disk until a later effect.
    StopScreen {
        session: SessionId,
    },
    /// Bring the drawing layer to the front (the window exists already).
    ShowOverlay,
    HideOverlay,
    /// Choose the keyframes and assign the marks from the signals recorded so far, then report
    /// `Event::Planned`. Pure work in `annotations.rs`; runs after `StopScreen` is complete.
    PlanKeyframes {
        session: SessionId,
    },
    /// Cut the audio at the keyframe boundaries and run the engine on each segment, then report
    /// `Event::Transcribed` (text means at least one segment has words).
    TranscribeSegments {
        session: SessionId,
    },
    /// Draw the keyframes and the contact sheet and write the summary, then report
    /// `Event::Composed`. Must finish within `COMPOSE_TIMEOUT_MS`.
    Compose {
        session: SessionId,
        words: ComposeWords,
    },
    /// Paste the bundle (pictures, then the summary with the path), then report `Event::Delivered`.
    DeliverBundle {
        session: SessionId,
    },
    /// Paste the summary without a picture path (the compose failed), then report
    /// `Event::Delivered`.
    DeliverText {
        session: SessionId,
    },
    /// After delivery: write the annotation row, delete the unused candidates, run the retention
    /// cleanup.
    SaveAnnotation {
        session: SessionId,
        outcome: DeliveryOutcome,
    },
    /// Delete the audio, the pictures and the folder; forget the session. Nothing is saved.
    DropAll {
        session: SessionId,
    },
    // --- refine (experimental) ---
    /// Start the models this kind may need (`refine::warm_steps`) if they are not running, and
    /// cache their fixed prompts while the user speaks.
    WarmRefiner {
        session: SessionId,
        plan: RefinePlan,
    },
    /// Run `refine::run` on the rule-formatted text, then report `Event::Refined`, and
    /// `Event::RefinerLoading` first when a model must be started or loaded.
    Refine {
        session: SessionId,
        plan: RefinePlan,
        text: TranscriptText,
    },
    /// The session no longer wants a refine result: stop the work in flight (if any). A late
    /// result is stale.
    CancelRefine {
        session: SessionId,
    },
}

/// What the pill shows. Derived from the state; the controller emits it after every step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PillView {
    Hidden,
    Recording {
        elapsed_ms: Millis,
        mode: RecordMode,
    },
    CancelPending {
        remaining_ms: Millis,
        from_recording: bool,
    },
    Transcribing,
    /// A model is cleaning or translating the text.
    Refining {
        task: RefineKind,
    },
    Delivering,
    Notice {
        notice: Notice,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recording {
    pub session: SessionId,
    pub kind: SessionKind,
    pub mode: RecordMode,
    /// Chosen at the hotkey press, including the lists flag; always `None` for an annotation.
    pub refine: Option<RefinePlan>,
    /// Recorded time before the last resume.
    pub active_before_ms: Millis,
    pub resumed_at: Millis,
    pub max_timer: TimerId,
    /// The microphone went away during the cancel countdown; resuming transcribes instead.
    pub mic_lost: bool,
    /// Annotation only: the screen capture failed; the recording goes on without new pictures.
    pub screen_failed: bool,
}

impl Recording {
    fn recorded_ms(&self, now: Millis) -> Millis {
        self.active_before_ms + now.saturating_sub(self.resumed_at)
    }
}

/// The longest recording for a kind of session.
pub fn max_recording_ms(kind: SessionKind) -> Millis {
    match kind {
        SessionKind::Dictation => MAX_RECORDING_MS,
        SessionKind::Annotation => MAX_ANNOTATION_RECORDING_MS,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcribing {
    pub session: SessionId,
    pub kind: SessionKind,
    pub refine: Option<RefinePlan>,
    /// The refine kind's feature was switched off after the recording ended: the text goes out
    /// as a failed refine (a translation copies the Japanese), never through a model.
    pub refine_off: bool,
    pub recorded_ms: Millis,
    pub timeout_timer: TimerId,
    /// Annotation only: what `PlanKeyframes` found, once `Event::Planned` arrived.
    pub plan: Option<PlanCounts>,
}

/// A dictation whose rule-formatted text is with the refiner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refining {
    pub session: SessionId,
    pub kind: RefineKind,
    /// The rule-formatted text: the fallback when the refine fails.
    pub text: TranscriptText,
    /// `refine::timeout_ms` for the text; a model load adds `MODEL_LOAD_TIMEOUT_MS` once.
    pub budget_ms: Millis,
    pub timeout_timer: TimerId,
    pub load_extended: bool,
}

/// An annotation session whose pictures and summary are being drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Composing {
    pub session: SessionId,
    pub timeout_timer: TimerId,
}

/// What `Delivering` hands over, and which save follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// A dictation. `refine` is its refine kind and how that step ended, when it had one.
    Text {
        refine: Option<(RefineKind, RefineStatus)>,
    },
    /// A failed/timed-out or long-skipped cleanup, with its true history status.
    CleanFallback { status: RefineStatus },
    /// An annotation without ink: the words alone, shown like a dictation, saved as a bundle.
    Words,
    /// `images` is 0 when the compose failed and only the words go out.
    Bundle { images: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Paused {
    /// `rec.active_before_ms` already holds the time recorded until the pause.
    Recording(Recording),
    Transcribing {
        tx: Transcribing,
        held: Option<TranscribeOutcome>,
    },
    Composing {
        composing: Composing,
        held: Option<ComposeOutcome>,
    },
    Refining {
        refining: Refining,
        held: Option<RefineOutcome>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Idle {
        notice: Option<(Notice, TimerId)>,
    },
    Recording(Recording),
    CancelPending {
        session: SessionId,
        timer: TimerId,
        deadline: Millis,
        paused: Paused,
    },
    Transcribing(Transcribing),
    Composing(Composing),
    Refining(Refining),
    Delivering {
        session: SessionId,
        timer: TimerId,
        delivery: Delivery,
    },
}

/// The session state machine. Deterministic: same events and times give same effects.
#[derive(Debug, Clone)]
pub struct Machine {
    state: State,
    next_session: u64,
    next_timer: u64,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

impl Machine {
    pub fn new() -> Self {
        Self {
            state: State::Idle { notice: None },
            next_session: 1,
            next_timer: 1,
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// The session that owns the microphone or the engine now, if any.
    pub fn active_session(&self) -> Option<SessionId> {
        match &self.state {
            State::Idle { .. } => None,
            State::Recording(rec) => Some(rec.session),
            State::CancelPending { session, .. } | State::Delivering { session, .. } => {
                Some(*session)
            }
            State::Transcribing(tx) => Some(tx.session),
            State::Composing(composing) => Some(composing.session),
            State::Refining(refining) => Some(refining.session),
        }
    }

    /// The kind of the active session, if any.
    pub fn active_kind(&self) -> Option<SessionKind> {
        match &self.state {
            State::Idle { .. } => None,
            State::Recording(rec) => Some(rec.kind),
            State::Transcribing(tx) => Some(tx.kind),
            State::Composing(_) => Some(SessionKind::Annotation),
            State::Refining(_) => Some(SessionKind::Dictation),
            State::Delivering { delivery, .. } => Some(match delivery {
                Delivery::Text { .. } | Delivery::CleanFallback { .. } => SessionKind::Dictation,
                Delivery::Words | Delivery::Bundle { .. } => SessionKind::Annotation,
            }),
            State::CancelPending { paused, .. } => Some(paused_kind(paused)),
        }
    }

    /// The refine kind of the active session, through its delivery (the pill shows "JA -> EN"
    /// for a translation from the hotkey press until the notice). `None` once the kind's feature
    /// was switched off under it.
    pub fn active_refine(&self) -> Option<RefineKind> {
        match &self.state {
            State::Recording(rec) => rec.refine.map(|plan| plan.kind),
            State::Transcribing(tx) => tx.refine.filter(|_| !tx.refine_off).map(|plan| plan.kind),
            State::Refining(refining) => Some(refining.kind),
            State::CancelPending { paused, .. } => paused_refine(paused),
            State::Delivering {
                delivery:
                    Delivery::Text {
                        refine: Some((kind, _)),
                    },
                ..
            } => Some(*kind),
            State::Delivering {
                delivery: Delivery::CleanFallback { .. },
                ..
            } => Some(RefineKind::Clean),
            State::Idle { .. } | State::Composing(_) | State::Delivering { .. } => None,
        }
    }

    /// Whether the active annotation recording lost its screen capture (`Event::ScreenFailed`).
    pub fn screen_lost(&self) -> bool {
        match &self.state {
            State::Recording(rec) => rec.screen_failed,
            State::CancelPending {
                paused: Paused::Recording(rec),
                ..
            } => rec.screen_failed,
            _ => false,
        }
    }

    /// Whether the global Esc hotkey must be registered in the current state.
    pub fn wants_esc(&self) -> bool {
        matches!(
            self.state,
            State::Recording(_)
                | State::CancelPending { .. }
                | State::Transcribing(_)
                | State::Composing(_)
                | State::Refining(_)
        )
    }

    pub fn view(&self, now: Millis) -> PillView {
        match &self.state {
            State::Idle { notice: None } => PillView::Hidden,
            State::Idle {
                notice: Some((notice, _)),
            } => PillView::Notice { notice: *notice },
            State::Recording(rec) => PillView::Recording {
                elapsed_ms: rec.recorded_ms(now),
                mode: rec.mode,
            },
            State::CancelPending {
                deadline, paused, ..
            } => PillView::CancelPending {
                remaining_ms: deadline.saturating_sub(now),
                from_recording: matches!(paused, Paused::Recording(_)),
            },
            // The compose step shows the same busy animation as the transcription.
            State::Transcribing(_) | State::Composing(_) => PillView::Transcribing,
            State::Refining(refining) => PillView::Refining {
                task: refining.kind,
            },
            State::Delivering { .. } => PillView::Delivering,
        }
    }

    pub fn step(&mut self, event: Event, now: Millis) -> Vec<Effect> {
        let mut fx = Vec::new();
        let current = std::mem::replace(&mut self.state, State::Idle { notice: None });
        self.state = self.transition(current, event, now, &mut fx);
        fx
    }

    fn timer(&mut self, after_ms: Millis, fx: &mut Vec<Effect>) -> TimerId {
        let id = TimerId(self.next_timer);
        self.next_timer += 1;
        fx.push(Effect::ArmTimer { id, after_ms });
        id
    }

    fn idle_with(&mut self, notice: Option<Notice>, fx: &mut Vec<Effect>) -> State {
        match notice {
            None => State::Idle { notice: None },
            Some(n) => {
                let timer = self.timer(n.duration_ms(), fx);
                State::Idle {
                    notice: Some((n, timer)),
                }
            }
        }
    }

    fn start_recording(
        &mut self,
        kind: SessionKind,
        mode: RecordMode,
        refine: Option<RefinePlan>,
        now: Millis,
        fx: &mut Vec<Effect>,
    ) -> State {
        let session = SessionId(self.next_session);
        self.next_session += 1;
        fx.push(Effect::StartCapture { session, kind });
        if kind == SessionKind::Annotation {
            fx.push(Effect::StartScreen { session });
            fx.push(Effect::ShowOverlay);
        }
        fx.push(Effect::SetEscCapture(true));
        let max_timer = self.timer(max_recording_ms(kind), fx);
        if let Some(plan) = refine {
            fx.push(Effect::WarmRefiner { session, plan });
        }
        State::Recording(Recording {
            session,
            kind,
            mode,
            refine,
            active_before_ms: 0,
            resumed_at: now,
            max_timer,
            mic_lost: false,
            screen_failed: false,
        })
    }

    fn stop_and_transcribe(
        &mut self,
        session: SessionId,
        kind: SessionKind,
        refine: Option<RefinePlan>,
        recorded_ms: Millis,
        fx: &mut Vec<Effect>,
    ) -> State {
        fx.push(Effect::StopCapture { session });
        match kind {
            SessionKind::Dictation => fx.push(Effect::Transcribe { session }),
            SessionKind::Annotation => {
                fx.push(Effect::StopScreen { session });
                fx.push(Effect::HideOverlay);
                fx.push(Effect::PlanKeyframes { session });
                fx.push(Effect::TranscribeSegments { session });
            }
        }
        let timeout = TRANSCRIBE_TIMEOUT_BASE_MS
            + (recorded_ms as f64 * TRANSCRIBE_TIMEOUT_PER_RECORDED_MS) as Millis;
        let timeout_timer = self.timer(timeout, fx);
        State::Transcribing(Transcribing {
            session,
            kind,
            refine,
            refine_off: false,
            recorded_ms,
            timeout_timer,
            plan: None,
        })
    }

    /// Replaces the transcription timer with one that also covers a model load.
    fn extend_for_model_load(&mut self, tx: Transcribing, fx: &mut Vec<Effect>) -> Transcribing {
        let timeout = MODEL_LOAD_TIMEOUT_MS
            + TRANSCRIBE_TIMEOUT_BASE_MS
            + (tx.recorded_ms as f64 * TRANSCRIBE_TIMEOUT_PER_RECORDED_MS) as Millis;
        let timeout_timer = self.timer(timeout, fx);
        Transcribing {
            timeout_timer,
            ..tx
        }
    }

    fn pause(
        &mut self,
        session: SessionId,
        paused: Paused,
        now: Millis,
        fx: &mut Vec<Effect>,
    ) -> State {
        let timer = self.timer(CANCEL_WINDOW_MS, fx);
        State::CancelPending {
            session,
            timer,
            deadline: now + CANCEL_WINDOW_MS,
            paused,
        }
    }

    /// Ends a paused session without saving anything (countdown expiry, feature switched off).
    fn abandon_paused(session: SessionId, paused: Paused, fx: &mut Vec<Effect>) -> State {
        let kind = paused_kind(&paused);
        match paused {
            Paused::Recording(_) => {
                fx.push(Effect::StopCapture { session });
                Self::release_screen(session, kind, fx);
            }
            Paused::Transcribing { held: None, .. } => {
                fx.push(Effect::CancelTranscription { session })
            }
            Paused::Transcribing { held: Some(_), .. } | Paused::Composing { .. } => {}
            // Also when the outcome is held: the refiner forgets the session either way.
            Paused::Refining { .. } => fx.push(Effect::CancelRefine { session }),
        }
        fx.push(Effect::SetEscCapture(false));
        Self::drop_session(session, kind, fx);
        State::Idle { notice: None }
    }

    /// Ends a session without saving anything: the audio for a dictation, everything for an
    /// annotation.
    fn drop_session(session: SessionId, kind: SessionKind, fx: &mut Vec<Effect>) {
        match kind {
            SessionKind::Dictation => fx.push(Effect::DropAudio { session }),
            SessionKind::Annotation => fx.push(Effect::DropAll { session }),
        }
    }

    /// Releases the screen and the drawing layer of an annotation recording that ends early.
    fn release_screen(session: SessionId, kind: SessionKind, fx: &mut Vec<Effect>) {
        if kind == SessionKind::Annotation {
            fx.push(Effect::StopScreen { session });
            fx.push(Effect::HideOverlay);
        }
    }

    /// Handles a transcription outcome while transcribing (or when a held one is released).
    fn finish_transcription(
        &mut self,
        tx: &Transcribing,
        outcome: TranscribeOutcome,
        fx: &mut Vec<Effect>,
    ) -> State {
        let (session, plan) = (tx.session, tx.plan);
        match tx.kind {
            SessionKind::Dictation => match outcome {
                TranscribeOutcome::Text(text) => match tx.refine {
                    None => {
                        self.deliver_text(session, text, None, Delivery::Text { refine: None }, fx)
                    }
                    Some(plan) if tx.refine_off => {
                        self.deliver_unrefined(session, plan.kind, text, RefineStatus::Failed, fx)
                    }
                    Some(
                        plan @ RefinePlan {
                            kind: RefineKind::Clean,
                            ..
                        },
                    ) => match refine::clean_gate(&text.0) {
                        CleanGate::Run => self.start_refining(session, plan, text, fx),
                        CleanGate::SkipShort => self.deliver_text(
                            session,
                            text,
                            None,
                            Delivery::Text {
                                refine: Some((RefineKind::Clean, RefineStatus::Skipped)),
                            },
                            fx,
                        ),
                        CleanGate::SkipLong => self.deliver_text(
                            session,
                            text,
                            None,
                            Delivery::CleanFallback {
                                status: RefineStatus::Skipped,
                            },
                            fx,
                        ),
                    },
                    Some(plan) => self.start_refining(session, plan, text, fx),
                },
                TranscribeOutcome::NoSpeech => {
                    fx.push(Effect::SetEscCapture(false));
                    fx.push(Effect::DropAudio { session });
                    self.idle_with(Some(Notice::NoSpeech), fx)
                }
                TranscribeOutcome::Failed(failure) => {
                    fx.push(Effect::SetEscCapture(false));
                    fx.push(Effect::SaveFailure { session, failure });
                    self.idle_with(Some(Notice::Failed { failure }), fx)
                }
            },
            SessionKind::Annotation => match outcome {
                TranscribeOutcome::Text(_) => self.compose(session, ComposeWords::Transcribed, fx),
                // Without words the pictures still carry the marks. When the plan has not been
                // reported yet the marks are unknown, and keeping them wins over dropping them.
                TranscribeOutcome::NoSpeech if plan.is_none_or(|p| p.marks > 0) => {
                    self.compose(session, ComposeWords::None, fx)
                }
                TranscribeOutcome::NoSpeech => {
                    fx.push(Effect::SetEscCapture(false));
                    fx.push(Effect::DropAll { session });
                    self.idle_with(Some(Notice::AnnotationEmpty), fx)
                }
                // The pictures go out with a note in place of the words; the audio is kept.
                TranscribeOutcome::Failed(_) => self.compose(session, ComposeWords::Failed, fx),
            },
        }
    }

    /// Hands a dictation's text to the output adapter.
    fn deliver_text(
        &mut self,
        session: SessionId,
        text: TranscriptText,
        copy_only: Option<CopyReason>,
        delivery: Delivery,
        fx: &mut Vec<Effect>,
    ) -> State {
        fx.push(Effect::SetEscCapture(false));
        fx.push(Effect::Deliver {
            session,
            text,
            copy_only,
        });
        let timer = self.timer(DELIVERY_TIMEOUT_MS, fx);
        State::Delivering {
            session,
            timer,
            delivery,
        }
    }

    /// Sends the rule-formatted text to the refiner. Esc stays captured.
    fn start_refining(
        &mut self,
        session: SessionId,
        plan: RefinePlan,
        text: TranscriptText,
        fx: &mut Vec<Effect>,
    ) -> State {
        let budget_ms = refine::timeout_ms(plan.kind, &text.0);
        fx.push(Effect::Refine {
            session,
            plan,
            text: text.clone(),
        });
        let timeout_timer = self.timer(budget_ms, fx);
        State::Refining(Refining {
            session,
            kind: plan.kind,
            text,
            budget_ms,
            timeout_timer,
            load_extended: false,
        })
    }

    /// Re-arms the refine timer once with the model load budget added.
    fn extend_for_refiner_load(&mut self, refining: Refining, fx: &mut Vec<Effect>) -> Refining {
        if refining.load_extended {
            return refining;
        }
        let timeout_timer = self.timer(refine::REFINER_LOAD_TIMEOUT_MS + refining.budget_ms, fx);
        Refining {
            timeout_timer,
            load_extended: true,
            ..refining
        }
    }

    /// Handles a refine outcome while refining (or when a held one is released). A failed
    /// cleanup delivers the rule text; a failed translation copies the Japanese without pasting
    /// it (C5).
    fn finish_refining(
        &mut self,
        refining: Refining,
        outcome: RefineOutcome,
        fx: &mut Vec<Effect>,
    ) -> State {
        let session = refining.session;
        let status = match outcome {
            RefineOutcome::Text(text) => {
                return self.deliver_text(
                    session,
                    text,
                    None,
                    Delivery::Text {
                        refine: Some((refining.kind, RefineStatus::Ok)),
                    },
                    fx,
                );
            }
            RefineOutcome::Failed => RefineStatus::Failed,
            RefineOutcome::TimedOut => RefineStatus::Timeout,
        };
        self.deliver_unrefined(session, refining.kind, refining.text, status, fx)
    }

    /// Delivers the rule-formatted text of a refine that did not happen or failed: a cleanup
    /// pastes it; a translation only copies the Japanese and says so (C5).
    fn deliver_unrefined(
        &mut self,
        session: SessionId,
        kind: RefineKind,
        text: TranscriptText,
        status: RefineStatus,
        fx: &mut Vec<Effect>,
    ) -> State {
        let (copy_only, delivery) = match kind {
            RefineKind::Clean => (None, Delivery::CleanFallback { status }),
            RefineKind::Translate => (
                Some(CopyReason::RefineFailed),
                Delivery::Text {
                    refine: Some((kind, status)),
                },
            ),
        };
        self.deliver_text(session, text, copy_only, delivery, fx)
    }

    fn compose(&mut self, session: SessionId, words: ComposeWords, fx: &mut Vec<Effect>) -> State {
        fx.push(Effect::Compose { session, words });
        let timeout_timer = self.timer(COMPOSE_TIMEOUT_MS, fx);
        State::Composing(Composing {
            session,
            timeout_timer,
        })
    }

    /// Handles a compose outcome while composing (or when a held one is released).
    fn finish_compose(
        &mut self,
        session: SessionId,
        outcome: ComposeOutcome,
        fx: &mut Vec<Effect>,
    ) -> State {
        fx.push(Effect::SetEscCapture(false));
        let (delivery, timeout_ms) = match outcome {
            ComposeOutcome::Bundle { images } => {
                fx.push(Effect::DeliverBundle { session });
                (Delivery::Bundle { images }, BUNDLE_DELIVERY_TIMEOUT_MS)
            }
            ComposeOutcome::WordsOnly => {
                fx.push(Effect::DeliverText { session });
                (Delivery::Words, DELIVERY_TIMEOUT_MS)
            }
            ComposeOutcome::Failed => {
                fx.push(Effect::DeliverText { session });
                (Delivery::Bundle { images: 0 }, BUNDLE_DELIVERY_TIMEOUT_MS)
            }
        };
        let timer = self.timer(timeout_ms, fx);
        State::Delivering {
            session,
            timer,
            delivery,
        }
    }

    fn finish_delivery(
        &mut self,
        session: SessionId,
        delivery: Delivery,
        outcome: DeliveryOutcome,
        fx: &mut Vec<Effect>,
    ) -> State {
        match delivery {
            Delivery::CleanFallback { status } => {
                fx.push(Effect::SaveSuccess {
                    session,
                    outcome,
                    refine: Some(status),
                });
                self.idle_with(Some(Notice::CleanupSkipped { outcome }), fx)
            }
            Delivery::Text { refine } => {
                fx.push(Effect::SaveSuccess {
                    session,
                    outcome,
                    refine: refine.map(|(_, status)| status),
                });
                self.idle_with(Some(Notice::Delivered { outcome }), fx)
            }
            Delivery::Words => {
                fx.push(Effect::SaveAnnotation { session, outcome });
                let notice = if outcome == DeliveryOutcome::Previewed {
                    Notice::AnnotationDelivered { outcome, images: 0 }
                } else {
                    Notice::Delivered { outcome }
                };
                self.idle_with(Some(notice), fx)
            }
            Delivery::Bundle { images } => {
                fx.push(Effect::SaveAnnotation { session, outcome });
                self.idle_with(Some(Notice::AnnotationDelivered { outcome, images }), fx)
            }
        }
    }

    fn transition(
        &mut self,
        state: State,
        event: Event,
        now: Millis,
        fx: &mut Vec<Effect>,
    ) -> State {
        match state {
            State::Idle { notice } => match event {
                Event::HotkeyDown { mode, refine } => {
                    self.start_recording(SessionKind::Dictation, mode, refine, now, fx)
                }
                Event::AnnotationsHotkey => {
                    self.start_recording(SessionKind::Annotation, RecordMode::Toggle, None, now, fx)
                }
                Event::AnnotationsRefused { reason } => {
                    self.idle_with(Some(Notice::AnnotationsRefused { reason }), fx)
                }
                Event::TimerFired(id) if notice.is_some_and(|(_, t)| t == id) => {
                    State::Idle { notice: None }
                }
                _ => State::Idle { notice },
            },

            State::Recording(rec) => match event {
                Event::HotkeyDown { .. }
                    if rec.kind == SessionKind::Dictation && rec.mode == RecordMode::Toggle =>
                {
                    self.stop_and_transcribe(
                        rec.session,
                        rec.kind,
                        rec.refine,
                        rec.recorded_ms(now),
                        fx,
                    )
                }
                Event::HotkeyUp
                    if rec.kind == SessionKind::Dictation && rec.mode == RecordMode::PushToTalk =>
                {
                    self.stop_and_transcribe(
                        rec.session,
                        rec.kind,
                        rec.refine,
                        rec.recorded_ms(now),
                        fx,
                    )
                }
                Event::AnnotationsHotkey if rec.kind == SessionKind::Annotation => self
                    .stop_and_transcribe(
                        rec.session,
                        rec.kind,
                        rec.refine,
                        rec.recorded_ms(now),
                        fx,
                    ),
                Event::PillClicked => self.stop_and_transcribe(
                    rec.session,
                    rec.kind,
                    rec.refine,
                    rec.recorded_ms(now),
                    fx,
                ),
                Event::TimerFired(id) if id == rec.max_timer => self.stop_and_transcribe(
                    rec.session,
                    rec.kind,
                    rec.refine,
                    rec.recorded_ms(now),
                    fx,
                ),
                Event::MicDisconnected { session } if session == rec.session => self
                    .stop_and_transcribe(
                        rec.session,
                        rec.kind,
                        rec.refine,
                        rec.recorded_ms(now),
                        fx,
                    ),
                Event::ScreenFailed { session }
                    if session == rec.session && rec.kind == SessionKind::Annotation =>
                {
                    State::Recording(Recording {
                        screen_failed: true,
                        ..rec
                    })
                }
                Event::Esc => {
                    fx.push(Effect::PauseCapture {
                        session: rec.session,
                    });
                    if rec.kind == SessionKind::Annotation {
                        fx.push(Effect::PauseScreen {
                            session: rec.session,
                        });
                    }
                    let session = rec.session;
                    let frozen = Recording {
                        active_before_ms: rec.recorded_ms(now),
                        resumed_at: now,
                        ..rec
                    };
                    self.pause(session, Paused::Recording(frozen), now, fx)
                }
                Event::CaptureFailed { session, error } if session == rec.session => {
                    fx.push(Effect::SetEscCapture(false));
                    Self::release_screen(session, rec.kind, fx);
                    Self::drop_session(session, rec.kind, fx);
                    self.idle_with(Some(Notice::CaptureFailed { error }), fx)
                }
                Event::AnnotationsDisabled if rec.kind == SessionKind::Annotation => {
                    Self::abandon_paused(rec.session, Paused::Recording(rec), fx)
                }
                Event::RefineDisabled { kind }
                    if rec.refine.map(|plan| plan.kind) == Some(kind) =>
                {
                    Self::abandon_paused(rec.session, Paused::Recording(rec), fx)
                }
                _ => State::Recording(rec),
            },

            State::CancelPending {
                session,
                timer,
                deadline,
                paused,
            } => self.on_cancel_pending(session, timer, deadline, paused, event, now, fx),

            State::Transcribing(tx) => match event {
                Event::CaptureFailed { session, error } if session == tx.session => {
                    fx.push(Effect::CancelTranscription { session });
                    fx.push(Effect::SetEscCapture(false));
                    Self::drop_session(session, tx.kind, fx);
                    self.idle_with(Some(Notice::CaptureFailed { error }), fx)
                }
                Event::Transcribed { session, outcome } if session == tx.session => {
                    self.finish_transcription(&tx, outcome, fx)
                }
                Event::TimerFired(id) if id == tx.timeout_timer => {
                    fx.push(Effect::CancelTranscription {
                        session: tx.session,
                    });
                    self.finish_transcription(
                        &tx,
                        TranscribeOutcome::Failed(FailureKind::Timeout),
                        fx,
                    )
                }
                Event::Esc => {
                    let session = tx.session;
                    self.pause(session, Paused::Transcribing { tx, held: None }, now, fx)
                }
                Event::ModelLoading { session } if session == tx.session => {
                    State::Transcribing(self.extend_for_model_load(tx, fx))
                }
                Event::Planned { session, counts }
                    if session == tx.session && tx.kind == SessionKind::Annotation =>
                {
                    State::Transcribing(Transcribing {
                        plan: Some(counts),
                        ..tx
                    })
                }
                Event::AnnotationsDisabled if tx.kind == SessionKind::Annotation => {
                    Self::abandon_paused(tx.session, Paused::Transcribing { tx, held: None }, fx)
                }
                // The recording has ended: the words are kept and go out unrefined.
                Event::RefineDisabled { kind } if tx.refine.map(|plan| plan.kind) == Some(kind) => {
                    State::Transcribing(Transcribing {
                        refine_off: true,
                        ..tx
                    })
                }
                _ => State::Transcribing(tx),
            },

            State::Refining(refining) => match event {
                Event::Refined { session, outcome } if session == refining.session => {
                    self.finish_refining(refining, outcome, fx)
                }
                Event::TimerFired(id) if id == refining.timeout_timer => {
                    fx.push(Effect::CancelRefine {
                        session: refining.session,
                    });
                    self.finish_refining(refining, RefineOutcome::TimedOut, fx)
                }
                Event::RefinerLoading { session } if session == refining.session => {
                    State::Refining(self.extend_for_refiner_load(refining, fx))
                }
                Event::Esc => {
                    let session = refining.session;
                    self.pause(
                        session,
                        Paused::Refining {
                            refining,
                            held: None,
                        },
                        now,
                        fx,
                    )
                }
                Event::RefineDisabled { kind } if kind == refining.kind => {
                    fx.push(Effect::CancelRefine {
                        session: refining.session,
                    });
                    self.finish_refining(refining, RefineOutcome::Failed, fx)
                }
                _ => State::Refining(refining),
            },

            State::Composing(composing) => match event {
                Event::Composed { session, outcome } if session == composing.session => {
                    self.finish_compose(session, outcome, fx)
                }
                Event::TimerFired(id) if id == composing.timeout_timer => {
                    self.finish_compose(composing.session, ComposeOutcome::Failed, fx)
                }
                Event::Esc => {
                    let session = composing.session;
                    self.pause(
                        session,
                        Paused::Composing {
                            composing,
                            held: None,
                        },
                        now,
                        fx,
                    )
                }
                Event::AnnotationsDisabled => Self::abandon_paused(
                    composing.session,
                    Paused::Composing {
                        composing,
                        held: None,
                    },
                    fx,
                ),
                _ => State::Composing(composing),
            },

            State::Delivering {
                session,
                timer,
                delivery,
            } => match event {
                Event::Delivered {
                    session: s,
                    outcome,
                } if s == session => self.finish_delivery(session, delivery, outcome, fx),
                Event::TimerFired(id) if id == timer => {
                    self.finish_delivery(session, delivery, DeliveryOutcome::Unconfirmed, fx)
                }
                _ => State::Delivering {
                    session,
                    timer,
                    delivery,
                },
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_cancel_pending(
        &mut self,
        session: SessionId,
        timer: TimerId,
        deadline: Millis,
        paused: Paused,
        event: Event,
        now: Millis,
        fx: &mut Vec<Effect>,
    ) -> State {
        let same = |s: SessionId| s == session;
        match (paused, event) {
            // The countdown ran out: discard everything, save nothing.
            (paused, Event::TimerFired(id)) if id == timer => {
                Self::abandon_paused(session, paused, fx)
            }
            // The feature was switched off under a paused annotation session: the same.
            (paused, Event::AnnotationsDisabled)
                if paused_kind(&paused) == SessionKind::Annotation =>
            {
                Self::abandon_paused(session, paused, fx)
            }
            // The refine feature was switched off under a paused session. A recording is
            // dropped; once the recording has ended the words are kept, and the undo delivers
            // them unrefined (a translation copies the Japanese). The countdown still discards.
            (paused, Event::RefineDisabled { kind }) if paused_refine(&paused) == Some(kind) => {
                let paused = match paused {
                    Paused::Recording(_) => return Self::abandon_paused(session, paused, fx),
                    Paused::Transcribing { tx, held } => Paused::Transcribing {
                        tx: Transcribing {
                            refine_off: true,
                            ..tx
                        },
                        held,
                    },
                    Paused::Refining { refining, held } => {
                        if held.is_none() {
                            fx.push(Effect::CancelRefine { session });
                        }
                        Paused::Refining {
                            refining,
                            held: Some(RefineOutcome::Failed),
                        }
                    }
                    Paused::Composing { .. } => paused,
                };
                State::CancelPending {
                    session,
                    timer,
                    deadline,
                    paused,
                }
            }

            // Undo while recording: resume, or transcribe if the microphone went away.
            (Paused::Recording(rec), Event::Esc | Event::PillClicked) => {
                if rec.mic_lost {
                    return self.stop_and_transcribe(
                        session,
                        rec.kind,
                        rec.refine,
                        rec.active_before_ms,
                        fx,
                    );
                }
                fx.push(Effect::ResumeCapture { session });
                if rec.kind == SessionKind::Annotation {
                    fx.push(Effect::ResumeScreen { session });
                }
                let left = max_recording_ms(rec.kind).saturating_sub(rec.active_before_ms);
                let max_timer = self.timer(left, fx);
                State::Recording(Recording {
                    resumed_at: now,
                    max_timer,
                    ..rec
                })
            }
            (Paused::Recording(rec), Event::HotkeyDown { .. })
                if rec.kind == SessionKind::Dictation =>
            {
                self.stop_and_transcribe(session, rec.kind, rec.refine, rec.active_before_ms, fx)
            }
            (Paused::Recording(rec), Event::AnnotationsHotkey)
                if rec.kind == SessionKind::Annotation =>
            {
                self.stop_and_transcribe(session, rec.kind, rec.refine, rec.active_before_ms, fx)
            }
            (Paused::Recording(rec), Event::MicDisconnected { session: s }) if same(s) => {
                State::CancelPending {
                    session,
                    timer,
                    deadline,
                    paused: Paused::Recording(Recording {
                        mic_lost: true,
                        ..rec
                    }),
                }
            }
            (Paused::Recording(rec), Event::ScreenFailed { session: s })
                if same(s) && rec.kind == SessionKind::Annotation =>
            {
                State::CancelPending {
                    session,
                    timer,
                    deadline,
                    paused: Paused::Recording(Recording {
                        screen_failed: true,
                        ..rec
                    }),
                }
            }
            (Paused::Recording(rec), Event::CaptureFailed { session: s, error }) if same(s) => {
                fx.push(Effect::SetEscCapture(false));
                Self::release_screen(session, rec.kind, fx);
                Self::drop_session(session, rec.kind, fx);
                self.idle_with(Some(Notice::CaptureFailed { error }), fx)
            }

            (Paused::Transcribing { tx, .. }, Event::CaptureFailed { session: s, error })
                if same(s) =>
            {
                fx.push(Effect::CancelTranscription { session });
                fx.push(Effect::SetEscCapture(false));
                Self::drop_session(session, tx.kind, fx);
                self.idle_with(Some(Notice::CaptureFailed { error }), fx)
            }

            // While transcribing: hold the outcome until the countdown ends or is undone.
            (
                Paused::Transcribing { tx, held: None },
                Event::Transcribed {
                    session: s,
                    outcome,
                },
            ) if same(s) => State::CancelPending {
                session,
                timer,
                deadline,
                paused: Paused::Transcribing {
                    tx,
                    held: Some(outcome),
                },
            },
            (Paused::Transcribing { tx, held: None }, Event::TimerFired(id))
                if id == tx.timeout_timer =>
            {
                fx.push(Effect::CancelTranscription { session });
                State::CancelPending {
                    session,
                    timer,
                    deadline,
                    paused: Paused::Transcribing {
                        tx,
                        held: Some(TranscribeOutcome::Failed(FailureKind::Timeout)),
                    },
                }
            }
            (Paused::Transcribing { tx, held: None }, Event::ModelLoading { session: s })
                if same(s) =>
            {
                let tx = self.extend_for_model_load(tx, fx);
                State::CancelPending {
                    session,
                    timer,
                    deadline,
                    paused: Paused::Transcribing { tx, held: None },
                }
            }
            (Paused::Transcribing { tx, held }, Event::Planned { session: s, counts })
                if same(s) && tx.kind == SessionKind::Annotation =>
            {
                State::CancelPending {
                    session,
                    timer,
                    deadline,
                    paused: Paused::Transcribing {
                        tx: Transcribing {
                            plan: Some(counts),
                            ..tx
                        },
                        held,
                    },
                }
            }
            (Paused::Transcribing { tx, held }, Event::Esc | Event::PillClicked) => match held {
                Some(outcome) => self.finish_transcription(&tx, outcome, fx),
                None => State::Transcribing(tx),
            },

            // While composing: the same, with the compose outcome held.
            (
                Paused::Composing {
                    composing,
                    held: None,
                },
                Event::Composed {
                    session: s,
                    outcome,
                },
            ) if same(s) => State::CancelPending {
                session,
                timer,
                deadline,
                paused: Paused::Composing {
                    composing,
                    held: Some(outcome),
                },
            },
            (
                Paused::Composing {
                    composing,
                    held: None,
                },
                Event::TimerFired(id),
            ) if id == composing.timeout_timer => State::CancelPending {
                session,
                timer,
                deadline,
                paused: Paused::Composing {
                    composing,
                    held: Some(ComposeOutcome::Failed),
                },
            },
            (Paused::Composing { composing, held }, Event::Esc | Event::PillClicked) => {
                match held {
                    Some(outcome) => self.finish_compose(session, outcome, fx),
                    None => State::Composing(composing),
                }
            }

            // While refining: the same, with the refine outcome held.
            (
                Paused::Refining {
                    refining,
                    held: None,
                },
                Event::Refined {
                    session: s,
                    outcome,
                },
            ) if same(s) => State::CancelPending {
                session,
                timer,
                deadline,
                paused: Paused::Refining {
                    refining,
                    held: Some(outcome),
                },
            },
            (
                Paused::Refining {
                    refining,
                    held: None,
                },
                Event::TimerFired(id),
            ) if id == refining.timeout_timer => {
                fx.push(Effect::CancelRefine { session });
                State::CancelPending {
                    session,
                    timer,
                    deadline,
                    paused: Paused::Refining {
                        refining,
                        held: Some(RefineOutcome::TimedOut),
                    },
                }
            }
            (
                Paused::Refining {
                    refining,
                    held: None,
                },
                Event::RefinerLoading { session: s },
            ) if same(s) => State::CancelPending {
                session,
                timer,
                deadline,
                paused: Paused::Refining {
                    refining: self.extend_for_refiner_load(refining, fx),
                    held: None,
                },
            },
            (Paused::Refining { refining, held }, Event::Esc | Event::PillClicked) => match held {
                Some(outcome) => self.finish_refining(refining, outcome, fx),
                None => State::Refining(refining),
            },

            (paused, _) => State::CancelPending {
                session,
                timer,
                deadline,
                paused,
            },
        }
    }
}

fn paused_kind(paused: &Paused) -> SessionKind {
    match paused {
        Paused::Recording(rec) => rec.kind,
        Paused::Transcribing { tx, .. } => tx.kind,
        Paused::Composing { .. } => SessionKind::Annotation,
        Paused::Refining { .. } => SessionKind::Dictation,
    }
}

/// The refine kind that a `RefineDisabled` still changes for a paused session.
fn paused_refine(paused: &Paused) -> Option<RefineKind> {
    match paused {
        Paused::Recording(rec) => rec.refine.map(|plan| plan.kind),
        Paused::Transcribing { tx, .. } => {
            tx.refine.filter(|_| !tx.refine_off).map(|plan| plan.kind)
        }
        Paused::Composing { .. } => None,
        // Already a failure: nothing left to change.
        Paused::Refining {
            held: Some(RefineOutcome::Failed | RefineOutcome::TimedOut),
            ..
        } => None,
        Paused::Refining { refining, .. } => Some(refining.kind),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;

    const S1: SessionId = SessionId(1);
    const S2: SessionId = SessionId(2);
    const STALE_SESSION: SessionId = SessionId(9_999);
    const STALE_TIMER: TimerId = TimerId(9_999);
    const TOGGLE: Event = Event::HotkeyDown {
        mode: RecordMode::Toggle,
        refine: None,
    };
    const PTT: Event = Event::HotkeyDown {
        mode: RecordMode::PushToTalk,
        refine: None,
    };

    fn text(s: &str) -> TranscriptText {
        TranscriptText(s.to_owned())
    }

    fn transcribed(session: SessionId, outcome: TranscribeOutcome) -> Event {
        Event::Transcribed { session, outcome }
    }

    fn delivered(session: SessionId, outcome: DeliveryOutcome) -> Event {
        Event::Delivered { session, outcome }
    }

    fn arm(id: TimerId, after_ms: Millis) -> Effect {
        Effect::ArmTimer { id, after_ms }
    }

    /// The timers armed by a batch of effects.
    fn armed(fx: &[Effect]) -> Vec<(TimerId, Millis)> {
        fx.iter()
            .filter_map(|f| match f {
                Effect::ArmTimer { id, after_ms } => Some((*id, *after_ms)),
                _ => None,
            })
            .collect()
    }

    /// The single timer armed by a batch, asserting its duration.
    fn timer_for(fx: &[Effect], after_ms: Millis) -> TimerId {
        let timers = armed(fx);
        assert_eq!(timers.len(), 1, "expected one timer in {fx:?}");
        assert_eq!(timers[0].1, after_ms, "timer duration in {fx:?}");
        timers[0].0
    }

    /// A fake clock plus the timer bookkeeping that the controller will do.
    struct Harness {
        m: Machine,
        now: Millis,
        /// Armed timers with their due time; fired ones are removed.
        timers: Vec<(TimerId, Millis)>,
        fired: Vec<TimerId>,
    }

    impl Harness {
        fn new() -> Self {
            Self {
                m: Machine::new(),
                now: 1_000_000,
                timers: Vec::new(),
                fired: Vec::new(),
            }
        }

        fn step(&mut self, event: Event) -> Vec<Effect> {
            let fx = self.m.step(event, self.now);
            for (id, after_ms) in armed(&fx) {
                self.timers.push((id, self.now + after_ms));
            }
            fx
        }

        fn advance(&mut self, ms: Millis) {
            self.now += ms;
        }

        /// Fires one armed timer by id, moving the clock to its due time if it is earlier.
        fn fire(&mut self, id: TimerId) -> Vec<Effect> {
            let i = self
                .timers
                .iter()
                .position(|(t, _)| *t == id)
                .unwrap_or_else(|| panic!("{id:?} is not armed"));
            let (_, due) = self.timers.remove(i);
            self.now = self.now.max(due);
            self.fired.push(id);
            self.step(Event::TimerFired(id))
        }

        /// Fires the earliest armed timer.
        fn fire_next(&mut self) -> Vec<Effect> {
            let id = self
                .timers
                .iter()
                .min_by_key(|(_, due)| *due)
                .map(|(id, _)| *id)
                .expect("an armed timer");
            self.fire(id)
        }

        fn state(&self) -> &State {
            self.m.state()
        }

        fn view(&self) -> PillView {
            self.m.view(self.now)
        }
    }

    // --- state builders ---

    fn recording(mode: RecordMode) -> Harness {
        let mut h = Harness::new();
        let fx = h.step(Event::HotkeyDown { mode, refine: None });
        assert!(matches!(h.state(), State::Recording(_)), "{fx:?}");
        h
    }

    /// Recording for `recorded_ms`, then Esc.
    fn cancel_rec(mode: RecordMode, recorded_ms: Millis) -> Harness {
        let mut h = recording(mode);
        h.advance(recorded_ms);
        h.step(Event::Esc);
        assert!(matches!(
            h.state(),
            State::CancelPending {
                paused: Paused::Recording(_),
                ..
            }
        ));
        h
    }

    fn transcribing(recorded_ms: Millis) -> Harness {
        let mut h = recording(RecordMode::Toggle);
        h.advance(recorded_ms);
        h.step(TOGGLE);
        assert!(matches!(h.state(), State::Transcribing(_)));
        h
    }

    fn cancel_tx() -> Harness {
        let mut h = transcribing(5_000);
        h.advance(300);
        h.step(Event::Esc);
        assert!(matches!(
            h.state(),
            State::CancelPending {
                paused: Paused::Transcribing { held: None, .. },
                ..
            }
        ));
        h
    }

    fn delivering() -> Harness {
        let mut h = transcribing(5_000);
        h.advance(700);
        h.step(transcribed(S1, TranscribeOutcome::Text(text("hello"))));
        assert!(matches!(h.state(), State::Delivering { .. }));
        h
    }

    fn idle_with_notice() -> Harness {
        let mut h = delivering();
        h.advance(100);
        h.step(delivered(S1, DeliveryOutcome::Pasted));
        assert!(matches!(h.state(), State::Idle { notice: Some(_) }));
        h
    }

    fn timeout_for(recorded_ms: Millis) -> Millis {
        TRANSCRIBE_TIMEOUT_BASE_MS
            + (recorded_ms as f64 * TRANSCRIBE_TIMEOUT_PER_RECORDED_MS) as Millis
    }

    // --- Model loading ---

    #[test]
    fn model_loading_extends_the_transcription_timeout_once() {
        let mut h = transcribing(5_000);
        let State::Transcribing(before) = h.state().clone() else {
            panic!()
        };
        let fx = h.step(Event::ModelLoading { session: S1 });
        let extended = MODEL_LOAD_TIMEOUT_MS + timeout_for(5_000);
        let id = timer_for(&fx, extended);
        let State::Transcribing(after) = h.state().clone() else {
            panic!()
        };
        assert_eq!(after.timeout_timer, id);
        // The old timer is stale now; firing it changes nothing.
        let fx = h.step(Event::TimerFired(before.timeout_timer));
        assert!(fx.is_empty());
        assert!(matches!(h.state(), State::Transcribing(_)));
        // The new timer still times out with a saved failure.
        let fx = h.fire(id);
        assert!(fx.contains(&Effect::SaveFailure {
            session: S1,
            failure: FailureKind::Timeout
        }));
    }

    #[test]
    fn model_loading_for_another_session_is_ignored() {
        let mut h = transcribing(5_000);
        let fx = h.step(Event::ModelLoading {
            session: SessionId(99),
        });
        assert!(fx.is_empty());
    }

    #[test]
    fn model_loading_during_the_countdown_extends_the_held_transcription() {
        let mut h = cancel_tx();
        let fx = h.step(Event::ModelLoading { session: S1 });
        let id = timer_for(&fx, MODEL_LOAD_TIMEOUT_MS + timeout_for(5_000));
        let State::CancelPending {
            paused: Paused::Transcribing { tx, held: None },
            ..
        } = h.state().clone()
        else {
            panic!()
        };
        assert_eq!(tx.timeout_timer, id);
    }

    // --- Idle ---

    #[test]
    fn new_machine_is_hidden_and_wants_no_esc() {
        let h = Harness::new();
        assert_eq!(h.state(), &State::Idle { notice: None });
        assert_eq!(h.view(), PillView::Hidden);
        assert!(!h.m.wants_esc());
        assert_eq!(h.m.active_session(), None);
        assert_eq!(Machine::default().state(), &State::Idle { notice: None });
    }

    #[test]
    fn idle_hotkey_starts_recording() {
        let mut h = Harness::new();
        let fx = h.step(TOGGLE);
        let max = timer_for(&fx, MAX_RECORDING_MS);
        assert_eq!(
            fx,
            vec![
                Effect::StartCapture {
                    session: S1,
                    kind: SessionKind::Dictation,
                },
                Effect::SetEscCapture(true),
                arm(max, MAX_RECORDING_MS),
            ]
        );
        assert!(h.m.wants_esc());
        assert_eq!(h.m.active_session(), Some(S1));
        assert_eq!(
            h.view(),
            PillView::Recording {
                elapsed_ms: 0,
                mode: RecordMode::Toggle
            }
        );
        h.advance(1_234);
        assert_eq!(
            h.view(),
            PillView::Recording {
                elapsed_ms: 1_234,
                mode: RecordMode::Toggle
            }
        );
    }

    #[test]
    fn idle_ignores_everything_but_the_hotkey() {
        let mut h = Harness::new();
        for e in [
            Event::HotkeyUp,
            Event::Esc,
            Event::PillClicked,
            Event::TimerFired(STALE_TIMER),
            Event::CaptureFailed {
                session: S1,
                error: CaptureError::NoDevice,
            },
            Event::MicDisconnected { session: S1 },
            transcribed(S1, TranscribeOutcome::NoSpeech),
            delivered(S1, DeliveryOutcome::Pasted),
        ] {
            assert!(h.step(e.clone()).is_empty(), "{e:?}");
            assert_eq!(h.state(), &State::Idle { notice: None });
        }
    }

    #[test]
    fn session_ids_increase_per_recording() {
        let mut h = Harness::new();
        h.step(TOGGLE);
        h.step(TOGGLE);
        let fx = h.step(transcribed(S1, TranscribeOutcome::NoSpeech));
        assert!(fx.contains(&Effect::DropAudio { session: S1 }));
        let fx = h.step(TOGGLE);
        assert!(fx.contains(&Effect::StartCapture {
            session: S2,
            kind: SessionKind::Dictation,
        }));
        assert_eq!(h.m.active_session(), Some(S2));
    }

    // --- Recording ---

    #[test]
    fn recording_toggle_hotkey_down_transcribes() {
        let mut h = recording(RecordMode::Toggle);
        h.advance(10_000);
        let fx = h.step(TOGGLE);
        let timeout = timer_for(&fx, 20_000);
        assert_eq!(
            fx,
            vec![
                Effect::StopCapture { session: S1 },
                Effect::Transcribe { session: S1 },
                arm(timeout, 20_000),
            ]
        );
        assert_eq!(
            h.state(),
            &State::Transcribing(Transcribing {
                session: S1,
                kind: SessionKind::Dictation,
                refine: None,
                refine_off: false,
                recorded_ms: 10_000,
                timeout_timer: timeout,
                plan: None,
            })
        );
        assert_eq!(h.view(), PillView::Transcribing);
        assert!(h.m.wants_esc(), "Esc still cancels while transcribing");
    }

    #[test]
    fn transcription_timeout_grows_with_the_recording() {
        for recorded in [0, 1_000, 60_000, MAX_RECORDING_MS] {
            let mut h = recording(RecordMode::Toggle);
            h.advance(recorded);
            let fx = h.step(Event::PillClicked);
            timer_for(&fx, timeout_for(recorded));
        }
        assert_eq!(timeout_for(MAX_RECORDING_MS), 315_000);
    }

    #[test]
    fn recording_toggle_ignores_hotkey_up() {
        let mut h = recording(RecordMode::Toggle);
        assert!(h.step(Event::HotkeyUp).is_empty());
        assert!(matches!(h.state(), State::Recording(_)));
    }

    #[test]
    fn recording_push_to_talk_hotkey_up_transcribes() {
        let mut h = recording(RecordMode::PushToTalk);
        assert_eq!(
            h.view(),
            PillView::Recording {
                elapsed_ms: 0,
                mode: RecordMode::PushToTalk
            }
        );
        h.advance(3_000);
        let fx = h.step(Event::HotkeyUp);
        assert_eq!(fx[0], Effect::StopCapture { session: S1 });
        assert_eq!(fx[1], Effect::Transcribe { session: S1 });
        timer_for(&fx, timeout_for(3_000));
    }

    #[test]
    fn recording_push_to_talk_ignores_key_repeat() {
        let mut h = recording(RecordMode::PushToTalk);
        h.advance(500);
        for _ in 0..3 {
            assert!(h.step(PTT).is_empty());
            // The mode in the event does not matter: the recording keeps its own.
            assert!(h.step(TOGGLE).is_empty());
        }
        assert!(matches!(h.state(), State::Recording(_)));
        assert_eq!(h.m.active_session(), Some(S1));
    }

    #[test]
    fn recording_stops_on_pill_click_max_timer_and_mic_loss() {
        let stop = |h: &mut Harness, fx: Vec<Effect>| {
            assert_eq!(fx[0], Effect::StopCapture { session: S1 });
            assert_eq!(fx[1], Effect::Transcribe { session: S1 });
            assert_eq!(armed(&fx).len(), 1);
            assert!(matches!(h.state(), State::Transcribing(_)));
        };

        let mut h = recording(RecordMode::Toggle);
        let fx = h.step(Event::PillClicked);
        stop(&mut h, fx);

        let mut h = recording(RecordMode::PushToTalk);
        let max = h.timers[0].0;
        let fx = h.fire(max);
        assert_eq!(h.now, 1_000_000 + MAX_RECORDING_MS);
        stop(&mut h, fx);
        let State::Transcribing(tx) = h.state() else {
            panic!()
        };
        assert_eq!(tx.recorded_ms, MAX_RECORDING_MS);

        let mut h = recording(RecordMode::Toggle);
        h.advance(2_000);
        let fx = h.step(Event::MicDisconnected { session: S1 });
        stop(&mut h, fx);
    }

    #[test]
    fn recording_esc_pauses_with_a_countdown() {
        let mut h = recording(RecordMode::Toggle);
        h.advance(4_000);
        let fx = h.step(Event::Esc);
        let timer = timer_for(&fx, CANCEL_WINDOW_MS);
        assert_eq!(
            fx,
            vec![
                Effect::PauseCapture { session: S1 },
                arm(timer, CANCEL_WINDOW_MS)
            ]
        );
        assert_eq!(
            h.view(),
            PillView::CancelPending {
                remaining_ms: 3_000,
                from_recording: true
            }
        );
        h.advance(1_000);
        assert_eq!(
            h.view(),
            PillView::CancelPending {
                remaining_ms: 2_000,
                from_recording: true
            }
        );
        h.advance(5_000);
        assert_eq!(
            h.view(),
            PillView::CancelPending {
                remaining_ms: 0,
                from_recording: true
            }
        );
        assert!(h.m.wants_esc());
        assert_eq!(h.m.active_session(), Some(S1));
    }

    #[test]
    fn capture_failure_while_recording_drops_the_audio() {
        let mut h = recording(RecordMode::Toggle);
        let fx = h.step(Event::CaptureFailed {
            session: S1,
            error: CaptureError::PermissionDenied,
        });
        let notice = timer_for(&fx, NOTICE_ERROR_MS);
        assert_eq!(
            fx,
            vec![
                Effect::SetEscCapture(false),
                Effect::DropAudio { session: S1 },
                arm(notice, NOTICE_ERROR_MS),
            ]
        );
        assert_eq!(
            h.view(),
            PillView::Notice {
                notice: Notice::CaptureFailed {
                    error: CaptureError::PermissionDenied
                }
            }
        );
        assert!(!h.m.wants_esc());
        assert_eq!(h.m.active_session(), None);
    }

    #[test]
    fn capture_failure_during_the_countdown_drops_the_audio() {
        let mut h = cancel_rec(RecordMode::Toggle, 2_000);
        let fx = h.step(Event::CaptureFailed {
            session: S1,
            error: CaptureError::DeviceError,
        });
        assert_eq!(fx[0], Effect::SetEscCapture(false));
        assert_eq!(fx[1], Effect::DropAudio { session: S1 });
        timer_for(&fx, NOTICE_ERROR_MS);
        assert!(matches!(h.state(), State::Idle { notice: Some(_) }));
    }

    // --- CancelPending from Recording ---

    #[test]
    fn esc_twice_resumes_and_keeps_the_elapsed_time() {
        let mut h = cancel_rec(RecordMode::Toggle, 5_000);
        let old_max = h.timers[0].0;
        h.advance(2_000);
        let fx = h.step(Event::Esc);
        let new_max = timer_for(&fx, MAX_RECORDING_MS - 5_000);
        assert_eq!(
            fx,
            vec![
                Effect::ResumeCapture { session: S1 },
                arm(new_max, MAX_RECORDING_MS - 5_000),
            ]
        );
        assert_ne!(old_max, new_max);
        // The pause did not count.
        assert_eq!(
            h.view(),
            PillView::Recording {
                elapsed_ms: 5_000,
                mode: RecordMode::Toggle
            }
        );
        h.advance(1_000);
        assert_eq!(
            h.view(),
            PillView::Recording {
                elapsed_ms: 6_000,
                mode: RecordMode::Toggle
            }
        );
        // The old max timer is stale now.
        assert!(h.fire(old_max).is_empty());
        assert!(matches!(h.state(), State::Recording(_)));
        // The new one stops the recording at exactly the maximum.
        let fx = h.fire(new_max);
        assert_eq!(fx[0], Effect::StopCapture { session: S1 });
        let State::Transcribing(tx) = h.state() else {
            panic!()
        };
        assert_eq!(tx.recorded_ms, MAX_RECORDING_MS);
    }

    #[test]
    fn pill_click_during_the_countdown_resumes_too() {
        let mut h = cancel_rec(RecordMode::PushToTalk, 1_000);
        let fx = h.step(Event::PillClicked);
        assert_eq!(fx[0], Effect::ResumeCapture { session: S1 });
        assert!(matches!(h.state(), State::Recording(_)));
    }

    #[test]
    fn pause_resume_twice_accumulates_only_recorded_time() {
        let mut h = cancel_rec(RecordMode::Toggle, 3_000);
        h.advance(2_500);
        h.step(Event::Esc); // resume at 3 s recorded
        h.advance(4_000); // 7 s recorded
        h.step(Event::Esc);
        h.advance(1_000);
        let fx = h.step(Event::Esc);
        timer_for(&fx, MAX_RECORDING_MS - 7_000);
        assert_eq!(
            h.view(),
            PillView::Recording {
                elapsed_ms: 7_000,
                mode: RecordMode::Toggle
            }
        );
        h.step(TOGGLE);
        let State::Transcribing(tx) = h.state() else {
            panic!()
        };
        assert_eq!(tx.recorded_ms, 7_000);
    }

    #[test]
    fn hotkey_during_the_countdown_transcribes_what_was_recorded() {
        let mut h = cancel_rec(RecordMode::Toggle, 6_000);
        h.advance(1_500);
        let fx = h.step(TOGGLE);
        let timeout = timer_for(&fx, timeout_for(6_000));
        assert_eq!(
            fx,
            vec![
                Effect::StopCapture { session: S1 },
                Effect::Transcribe { session: S1 },
                arm(timeout, timeout_for(6_000)),
            ]
        );
        let State::Transcribing(tx) = h.state() else {
            panic!()
        };
        assert_eq!(tx.recorded_ms, 6_000, "the pause is not recorded time");
    }

    #[test]
    fn push_to_talk_release_during_the_countdown_is_ignored() {
        let mut h = cancel_rec(RecordMode::PushToTalk, 2_000);
        assert!(h.step(Event::HotkeyUp).is_empty());
        assert!(matches!(h.state(), State::CancelPending { .. }));
        // A new press decides.
        let fx = h.step(PTT);
        assert_eq!(fx[0], Effect::StopCapture { session: S1 });
        assert!(matches!(h.state(), State::Transcribing(_)));
    }

    #[test]
    fn countdown_expiry_while_recording_discards_everything() {
        let mut h = cancel_rec(RecordMode::Toggle, 2_000);
        let cancel = h.timers[1].0;
        let fx = h.fire(cancel);
        assert_eq!(
            fx,
            vec![
                Effect::StopCapture { session: S1 },
                Effect::SetEscCapture(false),
                Effect::DropAudio { session: S1 },
            ]
        );
        assert_eq!(h.state(), &State::Idle { notice: None });
        assert_eq!(h.view(), PillView::Hidden);
        assert!(!h.m.wants_esc());
    }

    #[test]
    fn mic_lost_during_the_countdown_transcribes_on_undo() {
        let mut h = cancel_rec(RecordMode::Toggle, 4_000);
        assert!(h.step(Event::MicDisconnected { session: S1 }).is_empty());
        let State::CancelPending {
            paused: Paused::Recording(rec),
            ..
        } = h.state()
        else {
            panic!()
        };
        assert!(rec.mic_lost);
        let fx = h.step(Event::Esc);
        assert_eq!(fx[0], Effect::StopCapture { session: S1 });
        assert_eq!(fx[1], Effect::Transcribe { session: S1 });
        timer_for(&fx, timeout_for(4_000));
        assert!(matches!(h.state(), State::Transcribing(_)));
    }

    #[test]
    fn mic_lost_during_the_countdown_still_expires_quietly() {
        let mut h = cancel_rec(RecordMode::Toggle, 4_000);
        h.step(Event::MicDisconnected { session: S1 });
        let fx = h.fire_next();
        assert!(fx.contains(&Effect::DropAudio { session: S1 }));
        assert_eq!(h.state(), &State::Idle { notice: None });
    }

    // --- Transcribing ---

    #[test]
    fn transcribed_text_is_delivered() {
        let mut h = transcribing(5_000);
        let fx = h.step(transcribed(S1, TranscribeOutcome::Text(text("hello"))));
        let delivery = timer_for(&fx, DELIVERY_TIMEOUT_MS);
        assert_eq!(
            fx,
            vec![
                Effect::SetEscCapture(false),
                Effect::Deliver {
                    session: S1,
                    text: text("hello"),
                    copy_only: None,
                },
                arm(delivery, DELIVERY_TIMEOUT_MS),
            ]
        );
        assert_eq!(
            h.state(),
            &State::Delivering {
                session: S1,
                timer: delivery,
                delivery: Delivery::Text { refine: None },
            }
        );
        assert_eq!(h.view(), PillView::Delivering);
        assert!(
            !h.m.wants_esc(),
            "Esc goes back to other apps while pasting"
        );
        assert_eq!(h.m.active_session(), Some(S1));
    }

    #[test]
    fn transcribed_no_speech_drops_the_audio() {
        let mut h = transcribing(5_000);
        let fx = h.step(transcribed(S1, TranscribeOutcome::NoSpeech));
        let notice = timer_for(&fx, NOTICE_OK_MS * 2);
        assert_eq!(
            fx,
            vec![
                Effect::SetEscCapture(false),
                Effect::DropAudio { session: S1 },
                arm(notice, NOTICE_OK_MS * 2),
            ]
        );
        assert_eq!(
            h.view(),
            PillView::Notice {
                notice: Notice::NoSpeech
            }
        );
    }

    #[test]
    fn transcribed_failure_is_saved_for_retry() {
        for failure in [
            FailureKind::EmptyResult,
            FailureKind::ModelMissing,
            FailureKind::ModelLoadFailed,
            FailureKind::Engine,
            FailureKind::Audio,
        ] {
            let mut h = transcribing(5_000);
            let fx = h.step(transcribed(S1, TranscribeOutcome::Failed(failure)));
            let notice = timer_for(&fx, NOTICE_ERROR_MS);
            assert_eq!(
                fx,
                vec![
                    Effect::SetEscCapture(false),
                    Effect::SaveFailure {
                        session: S1,
                        failure
                    },
                    arm(notice, NOTICE_ERROR_MS),
                ]
            );
            assert_eq!(
                h.view(),
                PillView::Notice {
                    notice: Notice::Failed { failure }
                }
            );
        }
    }

    #[test]
    fn transcription_timeout_cancels_the_engine_and_saves_a_failure() {
        let mut h = transcribing(10_000);
        let timeout = h.timers[1].0;
        let fx = h.fire(timeout);
        assert_eq!(h.now, 1_000_000 + 10_000 + 20_000);
        let notice = timer_for(&fx, NOTICE_ERROR_MS);
        assert_eq!(
            fx,
            vec![
                Effect::CancelTranscription { session: S1 },
                Effect::SetEscCapture(false),
                Effect::SaveFailure {
                    session: S1,
                    failure: FailureKind::Timeout
                },
                arm(notice, NOTICE_ERROR_MS),
            ]
        );
        // A late result from the cancelled engine is stale.
        assert!(
            h.step(transcribed(S1, TranscribeOutcome::Text(text("late"))))
                .is_empty()
        );
        assert!(matches!(h.state(), State::Idle { notice: Some(_) }));
    }

    #[test]
    fn capture_failure_after_stop_preserves_cause_without_saving_history() {
        for paused in [false, true] {
            let mut h = transcribing(0);
            if paused {
                h.step(Event::Esc);
            }
            let fx = h.step(Event::CaptureFailed {
                session: S1,
                error: CaptureError::PermissionDenied,
            });
            assert_eq!(
                h.view(),
                PillView::Notice {
                    notice: Notice::CaptureFailed {
                        error: CaptureError::PermissionDenied
                    }
                }
            );
            assert!(fx.contains(&Effect::CancelTranscription { session: S1 }));
            assert!(fx.contains(&Effect::DropAudio { session: S1 }));
            assert!(
                !fx.iter()
                    .any(|effect| matches!(effect, Effect::SaveFailure { .. }))
            );
            assert!(
                h.step(transcribed(
                    S1,
                    TranscribeOutcome::Failed(FailureKind::Audio)
                ))
                .is_empty()
            );
        }
    }

    #[test]
    fn transcribing_ignores_hotkeys_mic_and_delivery() {
        let mut h = transcribing(5_000);
        for e in [
            TOGGLE,
            PTT,
            Event::HotkeyUp,
            Event::MicDisconnected { session: S1 },
            delivered(S1, DeliveryOutcome::Pasted),
        ] {
            assert!(h.step(e.clone()).is_empty(), "{e:?}");
            assert!(matches!(h.state(), State::Transcribing(_)));
        }
    }

    #[test]
    fn transcribing_esc_starts_a_countdown_and_keeps_the_engine_running() {
        let mut h = transcribing(5_000);
        let fx = h.step(Event::Esc);
        let timer = timer_for(&fx, CANCEL_WINDOW_MS);
        assert_eq!(fx, vec![arm(timer, CANCEL_WINDOW_MS)]);
        assert_eq!(
            h.view(),
            PillView::CancelPending {
                remaining_ms: 3_000,
                from_recording: false
            }
        );
        assert!(h.m.wants_esc());
    }

    // --- CancelPending from Transcribing ---

    #[test]
    fn held_result_is_delivered_on_undo() {
        let mut h = cancel_tx();
        assert!(
            h.step(transcribed(S1, TranscribeOutcome::Text(text("kept"))))
                .is_empty()
        );
        assert!(matches!(
            h.state(),
            State::CancelPending {
                paused: Paused::Transcribing {
                    held: Some(TranscribeOutcome::Text(_)),
                    ..
                },
                ..
            }
        ));
        assert_eq!(
            h.view(),
            PillView::CancelPending {
                remaining_ms: 3_000,
                from_recording: false
            }
        );
        let fx = h.step(Event::Esc);
        let delivery = timer_for(&fx, DELIVERY_TIMEOUT_MS);
        assert_eq!(
            fx,
            vec![
                Effect::SetEscCapture(false),
                Effect::Deliver {
                    session: S1,
                    text: text("kept"),
                    copy_only: None,
                },
                arm(delivery, DELIVERY_TIMEOUT_MS),
            ]
        );
    }

    #[test]
    fn held_failure_is_saved_on_undo() {
        let mut h = cancel_tx();
        h.step(transcribed(
            S1,
            TranscribeOutcome::Failed(FailureKind::Engine),
        ));
        let fx = h.step(Event::PillClicked);
        assert_eq!(fx[0], Effect::SetEscCapture(false));
        assert_eq!(
            fx[1],
            Effect::SaveFailure {
                session: S1,
                failure: FailureKind::Engine
            }
        );
        timer_for(&fx, NOTICE_ERROR_MS);
    }

    #[test]
    fn held_no_speech_is_dropped_on_undo() {
        let mut h = cancel_tx();
        h.step(transcribed(S1, TranscribeOutcome::NoSpeech));
        let fx = h.step(Event::Esc);
        assert_eq!(fx[0], Effect::SetEscCapture(false));
        assert_eq!(fx[1], Effect::DropAudio { session: S1 });
        assert_eq!(
            h.view(),
            PillView::Notice {
                notice: Notice::NoSpeech
            }
        );
    }

    #[test]
    fn timeout_during_the_countdown_cancels_the_engine_once_and_holds_the_failure() {
        let mut h = cancel_tx();
        let timeout = h.timers[1].0;
        h.advance(100);
        let fx = h.step(Event::TimerFired(timeout));
        assert_eq!(fx, vec![Effect::CancelTranscription { session: S1 }]);
        assert!(matches!(
            h.state(),
            State::CancelPending {
                paused: Paused::Transcribing {
                    held: Some(TranscribeOutcome::Failed(FailureKind::Timeout)),
                    ..
                },
                ..
            }
        ));
        // A result that arrives after the timeout is ignored; the failure stays held.
        assert!(
            h.step(transcribed(S1, TranscribeOutcome::Text(text("late"))))
                .is_empty()
        );
        let fx = h.step(Event::Esc);
        assert_eq!(
            fx[..2],
            [
                Effect::SetEscCapture(false),
                Effect::SaveFailure {
                    session: S1,
                    failure: FailureKind::Timeout
                },
            ]
        );
        assert!(!fx.contains(&Effect::CancelTranscription { session: S1 }));
    }

    #[test]
    fn countdown_expiry_while_transcribing_cancels_the_engine() {
        let mut h = cancel_tx();
        let cancel = h.timers[2].0;
        let fx = h.fire(cancel);
        assert_eq!(
            fx,
            vec![
                Effect::CancelTranscription { session: S1 },
                Effect::SetEscCapture(false),
                Effect::DropAudio { session: S1 },
            ]
        );
        assert_eq!(h.state(), &State::Idle { notice: None });
        // The engine may still answer; the answer is stale.
        assert!(
            h.step(transcribed(S1, TranscribeOutcome::Text(text("late"))))
                .is_empty()
        );
    }

    #[test]
    fn countdown_expiry_with_a_held_result_only_discards() {
        for held in [
            TranscribeOutcome::Text(text("kept")),
            TranscribeOutcome::Failed(FailureKind::Engine),
            TranscribeOutcome::NoSpeech,
        ] {
            let mut h = cancel_tx();
            h.step(transcribed(S1, held));
            let cancel = h.timers[2].0;
            let fx = h.fire(cancel);
            assert_eq!(
                fx,
                vec![
                    Effect::SetEscCapture(false),
                    Effect::DropAudio { session: S1 }
                ],
                "nothing is saved and the engine is already done"
            );
            assert_eq!(h.state(), &State::Idle { notice: None });
        }
    }

    #[test]
    fn undo_without_a_result_returns_to_transcribing() {
        let mut h = cancel_tx();
        let timeout = h.timers[1].0;
        h.advance(1_000);
        assert!(h.step(Event::Esc).is_empty());
        assert_eq!(
            h.state(),
            &State::Transcribing(Transcribing {
                session: S1,
                kind: SessionKind::Dictation,
                refine: None,
                refine_off: false,
                recorded_ms: 5_000,
                timeout_timer: timeout,
                plan: None,
            })
        );
        // The original timeout timer still works after the detour.
        let fx = h.fire(timeout);
        assert_eq!(fx[0], Effect::CancelTranscription { session: S1 });
        assert!(matches!(h.state(), State::Idle { notice: Some(_) }));
    }

    #[test]
    fn countdown_from_transcribing_ignores_hotkeys_and_mic_events() {
        let mut h = cancel_tx();
        for e in [
            TOGGLE,
            PTT,
            Event::HotkeyUp,
            Event::MicDisconnected { session: S1 },
            delivered(S1, DeliveryOutcome::Pasted),
        ] {
            assert!(h.step(e.clone()).is_empty(), "{e:?}");
            assert!(matches!(
                h.state(),
                State::CancelPending {
                    paused: Paused::Transcribing { held: None, .. },
                    ..
                }
            ));
        }
    }

    // --- Delivering ---

    #[test]
    fn delivered_saves_after_the_paste() {
        let cases = [
            (DeliveryOutcome::Pasted, NOTICE_OK_MS),
            (
                DeliveryOutcome::Copied {
                    reason: CopyReason::SecureInput,
                },
                NOTICE_ERROR_MS,
            ),
            (
                DeliveryOutcome::Copied {
                    reason: CopyReason::AutoPasteOff,
                },
                NOTICE_ERROR_MS,
            ),
            (DeliveryOutcome::Unconfirmed, NOTICE_ERROR_MS),
        ];
        for (outcome, notice_ms) in cases {
            let mut h = delivering();
            let fx = h.step(delivered(S1, outcome));
            let notice = timer_for(&fx, notice_ms);
            assert_eq!(
                fx,
                vec![
                    Effect::SaveSuccess {
                        session: S1,
                        outcome,
                        refine: None,
                    },
                    arm(notice, notice_ms),
                ],
                "{outcome:?}"
            );
            assert_eq!(
                h.view(),
                PillView::Notice {
                    notice: Notice::Delivered { outcome }
                }
            );
            assert_eq!(h.m.active_session(), None);
        }
    }

    #[test]
    fn delivery_timeout_saves_as_unconfirmed() {
        let mut h = delivering();
        let delivery = h.timers[2].0;
        let fx = h.fire(delivery);
        assert_eq!(
            fx[0],
            Effect::SaveSuccess {
                session: S1,
                outcome: DeliveryOutcome::Unconfirmed,
                refine: None,
            }
        );
        timer_for(&fx, NOTICE_ERROR_MS);
        // The late confirmation is stale.
        assert!(h.step(delivered(S1, DeliveryOutcome::Pasted)).is_empty());
    }

    #[test]
    fn delivering_ignores_user_input_and_engine_events() {
        let mut h = delivering();
        for e in [
            TOGGLE,
            Event::HotkeyUp,
            Event::Esc,
            Event::PillClicked,
            Event::MicDisconnected { session: S1 },
            transcribed(S1, TranscribeOutcome::Text(text("again"))),
        ] {
            assert!(h.step(e.clone()).is_empty(), "{e:?}");
            assert!(matches!(h.state(), State::Delivering { .. }));
        }
    }

    // --- Idle with notice ---

    #[test]
    fn notice_hides_when_its_timer_fires() {
        let mut h = idle_with_notice();
        assert!(matches!(h.view(), PillView::Notice { .. }));
        let notice = h.timers.last().expect("notice timer").0;
        assert!(h.fire(notice).is_empty());
        assert_eq!(h.state(), &State::Idle { notice: None });
        assert_eq!(h.view(), PillView::Hidden);
    }

    #[test]
    fn notice_durations() {
        assert_eq!(
            Notice::Delivered {
                outcome: DeliveryOutcome::Pasted
            }
            .duration_ms(),
            800
        );
        assert_eq!(Notice::NoSpeech.duration_ms(), 1_600);
        assert_eq!(
            Notice::Failed {
                failure: FailureKind::Engine
            }
            .duration_ms(),
            2_800
        );
        assert_eq!(
            Notice::CaptureFailed {
                error: CaptureError::NoDevice
            }
            .duration_ms(),
            2_800
        );
    }

    #[test]
    fn hotkey_during_a_notice_starts_a_new_recording() {
        let mut h = idle_with_notice();
        let notice = h.timers.last().expect("notice timer").0;
        let fx = h.step(TOGGLE);
        assert_eq!(
            fx[0],
            Effect::StartCapture {
                session: S2,
                kind: SessionKind::Dictation,
            }
        );
        assert_eq!(
            h.view(),
            PillView::Recording {
                elapsed_ms: 0,
                mode: RecordMode::Toggle
            }
        );
        // The old notice timer is stale now.
        assert!(h.fire(notice).is_empty());
        assert!(matches!(h.state(), State::Recording(_)));
    }

    #[test]
    fn notice_ignores_other_input() {
        let mut h = idle_with_notice();
        for e in [
            Event::HotkeyUp,
            Event::Esc,
            Event::PillClicked,
            Event::TimerFired(STALE_TIMER),
            delivered(S1, DeliveryOutcome::Pasted),
        ] {
            assert!(h.step(e.clone()).is_empty(), "{e:?}");
            assert!(matches!(h.state(), State::Idle { notice: Some(_) }));
        }
    }

    // --- stale events in every state ---

    fn stale_events() -> Vec<Event> {
        vec![
            Event::TimerFired(STALE_TIMER),
            Event::TimerFired(TimerId(0)),
            Event::CaptureFailed {
                session: STALE_SESSION,
                error: CaptureError::DeviceError,
            },
            Event::MicDisconnected {
                session: STALE_SESSION,
            },
            transcribed(STALE_SESSION, TranscribeOutcome::Text(text("stale"))),
            transcribed(STALE_SESSION, TranscribeOutcome::NoSpeech),
            transcribed(
                STALE_SESSION,
                TranscribeOutcome::Failed(FailureKind::Engine),
            ),
            delivered(STALE_SESSION, DeliveryOutcome::Pasted),
            Event::ScreenFailed {
                session: STALE_SESSION,
            },
            Event::Planned {
                session: STALE_SESSION,
                counts: PlanCounts {
                    keyframes: 2,
                    marks: 1,
                },
            },
            Event::Composed {
                session: STALE_SESSION,
                outcome: ComposeOutcome::Bundle { images: 2 },
            },
            Event::Composed {
                session: STALE_SESSION,
                outcome: ComposeOutcome::Failed,
            },
        ]
    }

    type Builder = (&'static str, fn() -> Harness);

    #[test]
    fn stale_timers_and_sessions_are_ignored_in_every_state() {
        let builders: Vec<Builder> = vec![
            ("idle", Harness::new),
            ("recording", || recording(RecordMode::Toggle)),
            ("cancel from recording", || {
                cancel_rec(RecordMode::Toggle, 1_000)
            }),
            ("transcribing", || transcribing(1_000)),
            ("cancel from transcribing", cancel_tx),
            ("cancel with held result", || {
                let mut h = cancel_tx();
                h.step(transcribed(S1, TranscribeOutcome::Text(text("kept"))));
                h
            }),
            ("delivering", delivering),
            ("idle with notice", idle_with_notice),
            ("annotation recording", recording_annotation),
            ("annotation cancel from recording", || {
                cancel_rec_annotation(1_000)
            }),
            ("annotation transcribing", || transcribing_annotation(1_000)),
            ("annotation cancel from transcribing", cancel_tx_annotation),
            ("composing", composing),
            ("cancel from composing", cancel_compose),
            ("cancel with held bundle", || {
                let mut h = cancel_compose();
                h.step(composed(S1, ComposeOutcome::Bundle { images: 2 }));
                h
            }),
            ("delivering bundle", || delivering_bundle(2)),
        ];
        for (name, build) in builders {
            let mut h = build();
            let before = h.state().clone();
            let view = h.view();
            for e in stale_events() {
                assert!(h.step(e.clone()).is_empty(), "{name}: {e:?}");
                assert_eq!(h.state(), &before, "{name}: {e:?}");
                assert_eq!(h.view(), view, "{name}: {e:?}");
            }
        }
    }

    #[test]
    fn previous_session_events_are_stale_in_the_next_session() {
        let mut h = idle_with_notice();
        h.step(TOGGLE); // session 2
        for e in [
            transcribed(S1, TranscribeOutcome::Text(text("old"))),
            delivered(S1, DeliveryOutcome::Pasted),
            Event::MicDisconnected { session: S1 },
            Event::CaptureFailed {
                session: S1,
                error: CaptureError::DeviceError,
            },
        ] {
            assert!(h.step(e.clone()).is_empty(), "{e:?}");
        }
        assert!(matches!(h.state(), State::Recording(_)));
    }

    // --- full scenarios ---

    #[test]
    fn happy_path_toggle() {
        let mut h = Harness::new();
        h.step(TOGGLE);
        h.advance(3_000);
        h.step(TOGGLE);
        h.advance(600);
        h.step(transcribed(
            S1,
            TranscribeOutcome::Text(text("今日は晴れです。")),
        ));
        h.advance(80);
        let fx = h.step(delivered(S1, DeliveryOutcome::Pasted));
        assert!(matches!(fx[0], Effect::SaveSuccess { session: S1, .. }));
        assert!(matches!(h.view(), PillView::Notice { .. }));
        h.fire_next();
        assert_eq!(h.view(), PillView::Hidden);
        assert!(
            h.timers
                .iter()
                .all(|(id, _)| h.fired.iter().all(|f| f != id))
        );
    }

    #[test]
    fn esc_then_nothing_cancels_without_a_trace() {
        let mut h = cancel_rec(RecordMode::Toggle, 2_000);
        let fx = h.fire_next();
        assert!(
            !fx.iter()
                .any(|f| matches!(f, Effect::SaveSuccess { .. } | Effect::SaveFailure { .. }))
        );
        assert!(fx.contains(&Effect::DropAudio { session: S1 }));
        assert_eq!(h.view(), PillView::Hidden);
    }

    // --- annotation sessions ---

    fn composed(session: SessionId, outcome: ComposeOutcome) -> Event {
        Event::Composed { session, outcome }
    }

    fn planned(session: SessionId, keyframes: u32, marks: u32) -> Event {
        Event::Planned {
            session,
            counts: PlanCounts { keyframes, marks },
        }
    }

    fn recording_annotation() -> Harness {
        let mut h = Harness::new();
        let fx = h.step(Event::AnnotationsHotkey);
        assert!(
            matches!(
                h.state(),
                State::Recording(Recording {
                    kind: SessionKind::Annotation,
                    ..
                })
            ),
            "{fx:?}"
        );
        h
    }

    fn cancel_rec_annotation(recorded_ms: Millis) -> Harness {
        let mut h = recording_annotation();
        h.advance(recorded_ms);
        h.step(Event::Esc);
        assert!(matches!(
            h.state(),
            State::CancelPending {
                paused: Paused::Recording(Recording {
                    kind: SessionKind::Annotation,
                    ..
                }),
                ..
            }
        ));
        h
    }

    fn transcribing_annotation(recorded_ms: Millis) -> Harness {
        let mut h = recording_annotation();
        h.advance(recorded_ms);
        h.step(Event::AnnotationsHotkey);
        assert!(matches!(
            h.state(),
            State::Transcribing(Transcribing {
                kind: SessionKind::Annotation,
                ..
            })
        ));
        h
    }

    fn cancel_tx_annotation() -> Harness {
        let mut h = transcribing_annotation(5_000);
        h.advance(300);
        h.step(Event::Esc);
        assert!(matches!(
            h.state(),
            State::CancelPending {
                paused: Paused::Transcribing { held: None, .. },
                ..
            }
        ));
        h
    }

    /// Transcribing with a plan of 2 keyframes and 1 mark, then text: Composing.
    fn composing() -> Harness {
        let mut h = transcribing_annotation(5_000);
        h.step(planned(S1, 2, 1));
        h.advance(400);
        h.step(transcribed(S1, TranscribeOutcome::Text(text("hello"))));
        assert!(matches!(h.state(), State::Composing(_)));
        h
    }

    fn cancel_compose() -> Harness {
        let mut h = composing();
        h.advance(200);
        h.step(Event::Esc);
        assert!(matches!(
            h.state(),
            State::CancelPending {
                paused: Paused::Composing { held: None, .. },
                ..
            }
        ));
        h
    }

    fn delivering_bundle(images: u32) -> Harness {
        let mut h = composing();
        h.advance(900);
        h.step(composed(S1, ComposeOutcome::Bundle { images }));
        assert!(matches!(
            h.state(),
            State::Delivering {
                delivery: Delivery::Bundle { .. },
                ..
            }
        ));
        h
    }

    fn stop_fx(session: SessionId, timeout: TimerId, recorded_ms: Millis) -> Vec<Effect> {
        vec![
            Effect::StopCapture { session },
            Effect::StopScreen { session },
            Effect::HideOverlay,
            Effect::PlanKeyframes { session },
            Effect::TranscribeSegments { session },
            arm(timeout, timeout_for(recorded_ms)),
        ]
    }

    #[test]
    fn annotation_constants() {
        assert_eq!(MAX_ANNOTATION_RECORDING_MS, 180_000);
        assert_eq!(COMPOSE_TIMEOUT_MS, 5_000);
        assert_eq!(max_recording_ms(SessionKind::Dictation), MAX_RECORDING_MS);
        assert_eq!(
            max_recording_ms(SessionKind::Annotation),
            MAX_ANNOTATION_RECORDING_MS
        );
    }

    #[test]
    fn annotations_hotkey_starts_screen_microphone_and_overlay() {
        let mut h = Harness::new();
        let fx = h.step(Event::AnnotationsHotkey);
        let max = timer_for(&fx, MAX_ANNOTATION_RECORDING_MS);
        assert_eq!(
            fx,
            vec![
                Effect::StartCapture {
                    session: S1,
                    kind: SessionKind::Annotation,
                },
                Effect::StartScreen { session: S1 },
                Effect::ShowOverlay,
                Effect::SetEscCapture(true),
                arm(max, MAX_ANNOTATION_RECORDING_MS),
            ]
        );
        assert_eq!(h.m.active_session(), Some(S1));
        assert_eq!(h.m.active_kind(), Some(SessionKind::Annotation));
        assert!(h.m.wants_esc());
        h.advance(1_500);
        assert_eq!(
            h.view(),
            PillView::Recording {
                elapsed_ms: 1_500,
                mode: RecordMode::Toggle
            }
        );
        // A notice is replaced by the recording, as for dictation.
        let mut h = idle_with_notice();
        let fx = h.step(Event::AnnotationsHotkey);
        assert!(fx.contains(&Effect::StartScreen { session: S2 }));
    }

    #[test]
    fn annotations_refused_shows_a_notice_and_records_nothing() {
        let mut h = Harness::new();
        let reason = AnnotationsRefusal::ScreenRecordingDenied;
        let fx = h.step(Event::AnnotationsRefused { reason });
        let t = timer_for(&fx, NOTICE_ERROR_MS);
        assert_eq!(fx, vec![arm(t, NOTICE_ERROR_MS)]);
        assert_eq!(
            h.view(),
            PillView::Notice {
                notice: Notice::AnnotationsRefused { reason }
            }
        );
        assert_eq!(h.m.active_session(), None);
        assert!(!h.m.wants_esc());
        assert!(h.fire(t).is_empty());
        assert_eq!(h.view(), PillView::Hidden);
        // While another notice shows, the refusal replaces it; the old timer is stale.
        let mut h = idle_with_notice();
        let State::Idle {
            notice: Some((_, old)),
        } = h.state().clone()
        else {
            panic!()
        };
        let fx = h.step(Event::AnnotationsRefused {
            reason: AnnotationsRefusal::MicrophoneDenied,
        });
        let t = timer_for(&fx, NOTICE_ERROR_MS);
        assert!(h.step(Event::TimerFired(old)).is_empty());
        assert!(matches!(h.state(), State::Idle { notice: Some(_) }));
        h.fire(t);
        assert_eq!(h.view(), PillView::Hidden);
        // The refusal is ignored outside Idle.
        let mut h = recording_annotation();
        assert!(h.step(Event::AnnotationsRefused { reason }).is_empty());
    }

    #[test]
    fn annotation_recording_stops_on_hotkey_pill_max_timer_and_mic_loss() {
        let stops: Vec<(&str, Event)> = vec![
            ("hotkey", Event::AnnotationsHotkey),
            ("pill", Event::PillClicked),
            ("mic", Event::MicDisconnected { session: S1 }),
        ];
        for (name, event) in stops {
            let mut h = recording_annotation();
            h.advance(10_000);
            let fx = h.step(event);
            let timeout = timer_for(&fx, timeout_for(10_000));
            assert_eq!(fx, stop_fx(S1, timeout, 10_000), "{name}");
            assert_eq!(
                h.state(),
                &State::Transcribing(Transcribing {
                    session: S1,
                    kind: SessionKind::Annotation,
                    refine: None,
                    refine_off: false,
                    recorded_ms: 10_000,
                    timeout_timer: timeout,
                    plan: None,
                }),
                "{name}"
            );
            assert_eq!(h.view(), PillView::Transcribing);
            assert!(h.m.wants_esc());
        }
        // The 3 minute limit stops it too.
        let mut h = recording_annotation();
        let fx = h.fire_next();
        let timeout = timer_for(&fx, timeout_for(MAX_ANNOTATION_RECORDING_MS));
        assert_eq!(fx, stop_fx(S1, timeout, MAX_ANNOTATION_RECORDING_MS));
    }

    #[test]
    fn annotation_recording_ignores_the_dictation_hotkeys_and_vice_versa() {
        let mut h = recording_annotation();
        for e in [TOGGLE, PTT, Event::HotkeyUp] {
            assert!(h.step(e.clone()).is_empty(), "{e:?}");
            assert!(matches!(h.state(), State::Recording(_)));
        }
        for mode in [RecordMode::Toggle, RecordMode::PushToTalk] {
            let mut h = recording(mode);
            assert!(h.step(Event::AnnotationsHotkey).is_empty());
            assert!(matches!(h.state(), State::Recording(_)));
            assert!(h.step(Event::ScreenFailed { session: S1 }).is_empty());
        }
        // Busy states ignore the annotations hotkey as they ignore the dictation hotkey.
        let builders: Vec<Builder> = vec![
            ("transcribing", || transcribing(1_000)),
            ("annotation transcribing", || transcribing_annotation(1_000)),
            ("composing", composing),
            ("delivering", delivering),
            ("delivering bundle", || delivering_bundle(1)),
            ("cancel from transcribing", cancel_tx),
            ("cancel from composing", cancel_compose),
            ("cancel from dictation recording", || {
                cancel_rec(RecordMode::Toggle, 1_000)
            }),
        ];
        for (name, build) in builders {
            let mut h = build();
            let before = h.state().clone();
            assert!(h.step(Event::AnnotationsHotkey).is_empty(), "{name}");
            assert_eq!(h.state(), &before, "{name}");
        }
    }

    #[test]
    fn screen_failure_marks_the_recording_and_the_stop_is_unchanged() {
        let mut h = recording_annotation();
        assert!(h.step(Event::ScreenFailed { session: S1 }).is_empty());
        let State::Recording(rec) = h.state().clone() else {
            panic!()
        };
        assert!(rec.screen_failed);
        assert!(h.m.screen_lost());
        assert_eq!(h.m.active_kind(), Some(SessionKind::Annotation));
        h.advance(2_000);
        let fx = h.step(Event::AnnotationsHotkey);
        let timeout = timer_for(&fx, timeout_for(2_000));
        assert_eq!(fx, stop_fx(S1, timeout, 2_000));
        // During the countdown the flag is kept too.
        let mut h = cancel_rec_annotation(1_000);
        assert!(h.step(Event::ScreenFailed { session: S1 }).is_empty());
        let State::CancelPending {
            paused: Paused::Recording(rec),
            ..
        } = h.state().clone()
        else {
            panic!()
        };
        assert!(rec.screen_failed);
        assert!(h.m.screen_lost());
        // Any other state reports no loss.
        assert!(!recording_annotation().m.screen_lost());
        assert!(!transcribing_annotation(1_000).m.screen_lost());
        assert!(!Harness::new().m.screen_lost());
    }

    #[test]
    fn annotation_esc_pauses_screen_and_microphone() {
        let mut h = recording_annotation();
        h.advance(4_000);
        let fx = h.step(Event::Esc);
        let t = timer_for(&fx, CANCEL_WINDOW_MS);
        assert_eq!(
            fx,
            vec![
                Effect::PauseCapture { session: S1 },
                Effect::PauseScreen { session: S1 },
                arm(t, CANCEL_WINDOW_MS),
            ]
        );
        assert_eq!(
            h.view(),
            PillView::CancelPending {
                remaining_ms: CANCEL_WINDOW_MS,
                from_recording: true
            }
        );
        assert!(h.m.wants_esc());
        assert_eq!(h.m.active_kind(), Some(SessionKind::Annotation));
    }

    #[test]
    fn annotation_countdown_undo_resumes_screen_and_microphone() {
        for undo in [Event::Esc, Event::PillClicked] {
            let mut h = cancel_rec_annotation(4_000);
            h.advance(1_000);
            let fx = h.step(undo.clone());
            let left = MAX_ANNOTATION_RECORDING_MS - 4_000;
            let max = timer_for(&fx, left);
            assert_eq!(
                fx,
                vec![
                    Effect::ResumeCapture { session: S1 },
                    Effect::ResumeScreen { session: S1 },
                    arm(max, left),
                ],
                "{undo:?}"
            );
            // The paused second is not counted.
            assert_eq!(
                h.view(),
                PillView::Recording {
                    elapsed_ms: 4_000,
                    mode: RecordMode::Toggle
                }
            );
            // The new limit fires at 3 minutes of recorded time.
            let fx = h.fire(max);
            assert!(fx.contains(&Effect::StopScreen { session: S1 }));
            let State::Transcribing(tx) = h.state() else {
                panic!()
            };
            assert_eq!(tx.recorded_ms, MAX_ANNOTATION_RECORDING_MS);
        }
    }

    #[test]
    fn annotation_countdown_hotkey_stops_while_the_dictation_hotkey_is_ignored() {
        let mut h = cancel_rec_annotation(4_000);
        assert!(h.step(TOGGLE).is_empty());
        assert!(h.step(Event::HotkeyUp).is_empty());
        assert!(matches!(h.state(), State::CancelPending { .. }));
        h.advance(1_000);
        let fx = h.step(Event::AnnotationsHotkey);
        let timeout = timer_for(&fx, timeout_for(4_000));
        assert_eq!(fx, stop_fx(S1, timeout, 4_000));
        // The dictation countdown ignores the annotations hotkey (tested above) and the
        // dictation hotkey still stops it.
        let mut h = cancel_rec(RecordMode::Toggle, 4_000);
        let fx = h.step(TOGGLE);
        assert!(fx.contains(&Effect::Transcribe { session: S1 }));
    }

    #[test]
    fn annotation_countdown_expiry_drops_everything() {
        let mut h = cancel_rec_annotation(4_000);
        let fx = h.fire_next();
        assert_eq!(
            fx,
            vec![
                Effect::StopCapture { session: S1 },
                Effect::StopScreen { session: S1 },
                Effect::HideOverlay,
                Effect::SetEscCapture(false),
                Effect::DropAll { session: S1 },
            ]
        );
        assert_eq!(h.state(), &State::Idle { notice: None });
        assert_eq!(h.view(), PillView::Hidden);
        assert!(!h.m.wants_esc());
    }

    #[test]
    fn annotation_mic_lost_during_the_countdown_transcribes_on_undo() {
        let mut h = cancel_rec_annotation(4_000);
        assert!(h.step(Event::MicDisconnected { session: S1 }).is_empty());
        h.advance(500);
        let fx = h.step(Event::Esc);
        let timeout = timer_for(&fx, timeout_for(4_000));
        assert_eq!(fx, stop_fx(S1, timeout, 4_000));
    }

    #[test]
    fn annotation_capture_failure_releases_the_screen_everywhere() {
        let error = CaptureError::DeviceError;
        let failed = Event::CaptureFailed { session: S1, error };
        let notice = Notice::CaptureFailed { error };

        let mut h = recording_annotation();
        let fx = h.step(failed.clone());
        let t = timer_for(&fx, notice.duration_ms());
        assert_eq!(
            fx,
            vec![
                Effect::SetEscCapture(false),
                Effect::StopScreen { session: S1 },
                Effect::HideOverlay,
                Effect::DropAll { session: S1 },
                arm(t, notice.duration_ms()),
            ]
        );
        assert_eq!(h.view(), PillView::Notice { notice });

        let mut h = cancel_rec_annotation(1_000);
        let fx = h.step(failed.clone());
        let t = timer_for(&fx, notice.duration_ms());
        assert_eq!(
            fx,
            vec![
                Effect::SetEscCapture(false),
                Effect::StopScreen { session: S1 },
                Effect::HideOverlay,
                Effect::DropAll { session: S1 },
                arm(t, notice.duration_ms()),
            ]
        );

        // After the stop the screen is already released: only the engine is cancelled.
        for build in [transcribing_annotation as fn(Millis) -> Harness, |ms| {
            let mut h = transcribing_annotation(ms);
            h.step(Event::Esc);
            h
        }] {
            let mut h = build(1_000);
            let fx = h.step(failed.clone());
            let t = timer_for(&fx, notice.duration_ms());
            assert_eq!(
                fx,
                vec![
                    Effect::CancelTranscription { session: S1 },
                    Effect::SetEscCapture(false),
                    Effect::DropAll { session: S1 },
                    arm(t, notice.duration_ms()),
                ]
            );
        }
        // Composing and delivering ignore it (the microphone is long closed).
        for build in [composing as fn() -> Harness, || delivering_bundle(1)] {
            let mut h = build();
            let before = h.state().clone();
            assert!(h.step(failed.clone()).is_empty());
            assert_eq!(h.state(), &before);
        }
    }

    #[test]
    fn planned_is_remembered_for_annotations_only() {
        let mut h = transcribing_annotation(1_000);
        assert!(h.step(planned(S1, 3, 2)).is_empty());
        let State::Transcribing(tx) = h.state() else {
            panic!()
        };
        assert_eq!(
            tx.plan,
            Some(PlanCounts {
                keyframes: 3,
                marks: 2
            })
        );
        // Also during the countdown, with or without a held result.
        let mut h = cancel_tx_annotation();
        assert!(h.step(planned(S1, 1, 0)).is_empty());
        h.step(transcribed(S1, TranscribeOutcome::NoSpeech));
        assert!(h.step(planned(S1, 1, 0)).is_empty());
        let State::CancelPending {
            paused: Paused::Transcribing { tx, held },
            ..
        } = h.state().clone()
        else {
            panic!()
        };
        assert_eq!(tx.plan.map(|p| p.marks), Some(0));
        assert_eq!(held, Some(TranscribeOutcome::NoSpeech));
        // A dictation transcription ignores it.
        let mut h = transcribing(1_000);
        let before = h.state().clone();
        assert!(h.step(planned(S1, 3, 2)).is_empty());
        assert_eq!(h.state(), &before);
    }

    #[test]
    fn annotation_text_goes_to_composing() {
        let mut h = transcribing_annotation(5_000);
        h.step(planned(S1, 2, 1));
        h.advance(400);
        let fx = h.step(transcribed(S1, TranscribeOutcome::Text(text("hello"))));
        let t = timer_for(&fx, COMPOSE_TIMEOUT_MS);
        assert_eq!(
            fx,
            vec![
                Effect::Compose {
                    session: S1,
                    words: ComposeWords::Transcribed
                },
                arm(t, COMPOSE_TIMEOUT_MS),
            ]
        );
        assert_eq!(
            h.state(),
            &State::Composing(Composing {
                session: S1,
                timeout_timer: t
            })
        );
        assert_eq!(h.view(), PillView::Transcribing);
        assert!(h.m.wants_esc(), "Esc still cancels while composing");
        assert_eq!(h.m.active_session(), Some(S1));
        assert_eq!(h.m.active_kind(), Some(SessionKind::Annotation));
        // The transcription timer is stale now.
        let fx = h.step(Event::TimerFired(TimerId(2)));
        assert!(fx.is_empty());
    }

    #[test]
    fn annotation_no_speech_composes_with_marks_and_drops_without() {
        // Marks: pictures and marks go out without words.
        let mut h = transcribing_annotation(5_000);
        h.step(planned(S1, 2, 1));
        let fx = h.step(transcribed(S1, TranscribeOutcome::NoSpeech));
        let t = timer_for(&fx, COMPOSE_TIMEOUT_MS);
        assert_eq!(
            fx,
            vec![
                Effect::Compose {
                    session: S1,
                    words: ComposeWords::None
                },
                arm(t, COMPOSE_TIMEOUT_MS),
            ]
        );
        // No marks: nothing to show.
        let mut h = transcribing_annotation(5_000);
        h.step(planned(S1, 2, 0));
        let fx = h.step(transcribed(S1, TranscribeOutcome::NoSpeech));
        let t = timer_for(&fx, Notice::AnnotationEmpty.duration_ms());
        assert_eq!(
            fx,
            vec![
                Effect::SetEscCapture(false),
                Effect::DropAll { session: S1 },
                arm(t, NOTICE_OK_MS * 2),
            ]
        );
        assert_eq!(
            h.view(),
            PillView::Notice {
                notice: Notice::AnnotationEmpty
            }
        );
        assert!(!h.m.wants_esc());
        // Plan not reported yet: the marks are unknown, so they are kept.
        let mut h = transcribing_annotation(5_000);
        let fx = h.step(transcribed(S1, TranscribeOutcome::NoSpeech));
        assert!(fx.contains(&Effect::Compose {
            session: S1,
            words: ComposeWords::None
        }));
    }

    #[test]
    fn annotation_failure_and_timeout_compose_with_a_note_and_keep_the_audio() {
        let mut h = transcribing_annotation(5_000);
        h.step(planned(S1, 2, 0));
        let fx = h.step(transcribed(
            S1,
            TranscribeOutcome::Failed(FailureKind::Engine),
        ));
        let t = timer_for(&fx, COMPOSE_TIMEOUT_MS);
        assert_eq!(
            fx,
            vec![
                Effect::Compose {
                    session: S1,
                    words: ComposeWords::Failed
                },
                arm(t, COMPOSE_TIMEOUT_MS),
            ]
        );
        assert!(!fx.iter().any(|f| matches!(f, Effect::SaveFailure { .. })));

        let mut h = transcribing_annotation(5_000);
        let State::Transcribing(tx) = h.state().clone() else {
            panic!()
        };
        let fx = h.fire(tx.timeout_timer);
        let t = timer_for(&fx, COMPOSE_TIMEOUT_MS);
        assert_eq!(
            fx,
            vec![
                Effect::CancelTranscription { session: S1 },
                Effect::Compose {
                    session: S1,
                    words: ComposeWords::Failed
                },
                arm(t, COMPOSE_TIMEOUT_MS),
            ]
        );
        // The model load budget applies to annotations too.
        let mut h = transcribing_annotation(5_000);
        let fx = h.step(Event::ModelLoading { session: S1 });
        timer_for(&fx, MODEL_LOAD_TIMEOUT_MS + timeout_for(5_000));
    }

    #[test]
    fn composed_bundle_is_delivered_then_saved_after_the_paste() {
        let mut h = composing();
        h.advance(900);
        let fx = h.step(composed(S1, ComposeOutcome::Bundle { images: 3 }));
        let delivery = timer_for(&fx, BUNDLE_DELIVERY_TIMEOUT_MS);
        assert_eq!(
            fx,
            vec![
                Effect::SetEscCapture(false),
                Effect::DeliverBundle { session: S1 },
                arm(delivery, BUNDLE_DELIVERY_TIMEOUT_MS),
            ]
        );
        assert_eq!(
            h.state(),
            &State::Delivering {
                session: S1,
                timer: delivery,
                delivery: Delivery::Bundle { images: 3 },
            }
        );
        assert_eq!(h.view(), PillView::Delivering);
        assert!(!h.m.wants_esc());
        assert_eq!(h.m.active_kind(), Some(SessionKind::Annotation));
        // The compose timer is stale now.
        assert!(h.step(Event::TimerFired(TimerId(3))).is_empty());

        h.advance(100);
        let outcome = DeliveryOutcome::Pasted;
        let fx = h.step(delivered(S1, outcome));
        let notice = Notice::AnnotationDelivered { outcome, images: 3 };
        let t = timer_for(&fx, NOTICE_OK_MS);
        assert_eq!(
            fx,
            vec![
                Effect::SaveAnnotation {
                    session: S1,
                    outcome
                },
                arm(t, NOTICE_OK_MS),
            ]
        );
        assert_eq!(h.view(), PillView::Notice { notice });
        assert_eq!(h.m.active_session(), None);
        h.fire(t);
        assert_eq!(h.view(), PillView::Hidden);
    }

    #[test]
    fn compose_failure_or_timeout_delivers_the_words_alone() {
        let mut h = composing();
        let fx = h.step(composed(S1, ComposeOutcome::Failed));
        let delivery = timer_for(&fx, BUNDLE_DELIVERY_TIMEOUT_MS);
        assert_eq!(
            fx,
            vec![
                Effect::SetEscCapture(false),
                Effect::DeliverText { session: S1 },
                arm(delivery, BUNDLE_DELIVERY_TIMEOUT_MS),
            ]
        );
        let outcome = DeliveryOutcome::Copied {
            reason: CopyReason::PasteFailed,
        };
        let fx = h.step(delivered(S1, outcome));
        assert!(fx.contains(&Effect::SaveAnnotation {
            session: S1,
            outcome
        }));
        assert_eq!(
            h.view(),
            PillView::Notice {
                notice: Notice::AnnotationDelivered { outcome, images: 0 }
            }
        );

        let mut h = composing();
        let fx = h.fire_next();
        assert_eq!(fx[0], Effect::SetEscCapture(false));
        assert_eq!(fx[1], Effect::DeliverText { session: S1 });
        assert!(matches!(
            h.state(),
            State::Delivering {
                delivery: Delivery::Bundle { images: 0 },
                ..
            }
        ));
    }

    #[test]
    fn without_ink_the_words_go_out_as_a_dictation_and_save_as_a_bundle() {
        let mut h = composing();
        let fx = h.step(composed(S1, ComposeOutcome::WordsOnly));
        let delivery = timer_for(&fx, DELIVERY_TIMEOUT_MS);
        assert_eq!(
            fx,
            vec![
                Effect::SetEscCapture(false),
                Effect::DeliverText { session: S1 },
                arm(delivery, DELIVERY_TIMEOUT_MS),
            ]
        );
        assert!(matches!(
            h.state(),
            State::Delivering {
                delivery: Delivery::Words,
                ..
            }
        ));
        assert_eq!(h.m.active_kind(), Some(SessionKind::Annotation));
        let outcome = DeliveryOutcome::Pasted;
        let fx = h.step(delivered(S1, outcome));
        assert!(fx.contains(&Effect::SaveAnnotation {
            session: S1,
            outcome
        }));
        assert!(!fx.iter().any(|e| matches!(e, Effect::SaveSuccess { .. })));
        assert_eq!(
            h.view(),
            PillView::Notice {
                notice: Notice::Delivered { outcome }
            }
        );
    }

    #[test]
    fn bundle_delivery_timeout_saves_as_unconfirmed() {
        let mut h = composing();
        h.advance(900);
        let fx = h.step(composed(S1, ComposeOutcome::Bundle { images: 2 }));
        let delivery = timer_for(&fx, BUNDLE_DELIVERY_TIMEOUT_MS);
        let fx = h.fire(delivery);
        let outcome = DeliveryOutcome::Unconfirmed;
        assert_eq!(
            fx[0],
            Effect::SaveAnnotation {
                session: S1,
                outcome
            }
        );
        assert_eq!(
            h.view(),
            PillView::Notice {
                notice: Notice::AnnotationDelivered { outcome, images: 2 }
            }
        );
        // A late delivery report is stale.
        assert!(h.step(delivered(S1, DeliveryOutcome::Pasted)).is_empty());
    }

    #[test]
    fn composing_ignores_input_and_old_results() {
        let mut h = composing();
        let before = h.state().clone();
        for e in [
            TOGGLE,
            Event::HotkeyUp,
            Event::PillClicked,
            Event::AnnotationsHotkey,
            Event::MicDisconnected { session: S1 },
            Event::ModelLoading { session: S1 },
            planned(S1, 1, 1),
            transcribed(S1, TranscribeOutcome::Text(text("late"))),
            delivered(S1, DeliveryOutcome::Pasted),
            Event::ScreenFailed { session: S1 },
        ] {
            assert!(h.step(e.clone()).is_empty(), "{e:?}");
            assert_eq!(h.state(), &before, "{e:?}");
        }
    }

    #[test]
    fn composing_esc_holds_the_outcome_until_undo() {
        let mut h = composing();
        h.advance(200);
        let fx = h.step(Event::Esc);
        let countdown = timer_for(&fx, CANCEL_WINDOW_MS);
        assert_eq!(fx, vec![arm(countdown, CANCEL_WINDOW_MS)]);
        assert_eq!(
            h.view(),
            PillView::CancelPending {
                remaining_ms: CANCEL_WINDOW_MS,
                from_recording: false
            }
        );
        assert!(h.m.wants_esc());
        // The compose finishes meanwhile: held, nothing happens.
        assert!(
            h.step(composed(S1, ComposeOutcome::Bundle { images: 2 }))
                .is_empty()
        );
        // Undo: the held bundle is delivered.
        h.advance(500);
        let fx = h.step(Event::Esc);
        let delivery = timer_for(&fx, BUNDLE_DELIVERY_TIMEOUT_MS);
        assert_eq!(
            fx,
            vec![
                Effect::SetEscCapture(false),
                Effect::DeliverBundle { session: S1 },
                arm(delivery, BUNDLE_DELIVERY_TIMEOUT_MS),
            ]
        );
        // The countdown timer is stale.
        assert!(h.step(Event::TimerFired(countdown)).is_empty());
        assert!(matches!(h.state(), State::Delivering { .. }));
    }

    #[test]
    fn compose_timeout_during_the_countdown_is_held_as_a_failure() {
        let mut h = cancel_compose();
        let State::CancelPending {
            paused: Paused::Composing { composing, .. },
            ..
        } = h.state().clone()
        else {
            panic!()
        };
        assert!(h.fire(composing.timeout_timer).is_empty());
        let fx = h.step(Event::PillClicked);
        assert_eq!(fx[1], Effect::DeliverText { session: S1 });
        assert!(matches!(
            h.state(),
            State::Delivering {
                delivery: Delivery::Bundle { images: 0 },
                ..
            }
        ));
    }

    #[test]
    fn undo_without_a_compose_result_returns_to_composing() {
        let mut h = cancel_compose();
        let State::CancelPending {
            paused: Paused::Composing { composing, .. },
            ..
        } = h.state().clone()
        else {
            panic!()
        };
        h.advance(1_000);
        assert!(h.step(Event::Esc).is_empty());
        assert_eq!(h.state(), &State::Composing(composing.clone()));
        // The original compose timer still works after the detour.
        let fx = h.fire(composing.timeout_timer);
        assert_eq!(fx[1], Effect::DeliverText { session: S1 });
    }

    #[test]
    fn compose_countdown_expiry_drops_everything() {
        for held in [false, true] {
            let mut h = cancel_compose();
            if held {
                h.step(composed(S1, ComposeOutcome::Bundle { images: 1 }));
            }
            let fx = h.fire_next();
            assert_eq!(
                fx,
                vec![
                    Effect::SetEscCapture(false),
                    Effect::DropAll { session: S1 }
                ],
                "held {held}"
            );
            assert_eq!(h.state(), &State::Idle { notice: None });
            assert_eq!(h.m.active_session(), None);
        }
    }

    #[test]
    fn annotation_transcribing_countdown_expiry_drops_everything() {
        let mut h = cancel_tx_annotation();
        let fx = h.fire_next();
        assert_eq!(
            fx,
            vec![
                Effect::CancelTranscription { session: S1 },
                Effect::SetEscCapture(false),
                Effect::DropAll { session: S1 },
            ]
        );
        assert_eq!(h.state(), &State::Idle { notice: None });
        // With a held result the engine needs no cancel.
        let mut h = cancel_tx_annotation();
        h.step(transcribed(S1, TranscribeOutcome::Text(text("held"))));
        let fx = h.fire_next();
        assert_eq!(
            fx,
            vec![
                Effect::SetEscCapture(false),
                Effect::DropAll { session: S1 }
            ]
        );
    }

    #[test]
    fn held_annotation_result_composes_on_undo() {
        let mut h = cancel_tx_annotation();
        h.step(planned(S1, 2, 0));
        assert!(
            h.step(transcribed(S1, TranscribeOutcome::Text(text("held"))))
                .is_empty()
        );
        let fx = h.step(Event::Esc);
        let t = timer_for(&fx, COMPOSE_TIMEOUT_MS);
        assert_eq!(
            fx,
            vec![
                Effect::Compose {
                    session: S1,
                    words: ComposeWords::Transcribed
                },
                arm(t, COMPOSE_TIMEOUT_MS),
            ]
        );
        // A held no-speech result without marks ends quietly with a notice.
        let mut h = cancel_tx_annotation();
        h.step(planned(S1, 2, 0));
        h.step(transcribed(S1, TranscribeOutcome::NoSpeech));
        let fx = h.step(Event::PillClicked);
        assert!(fx.contains(&Effect::DropAll { session: S1 }));
        assert_eq!(
            h.view(),
            PillView::Notice {
                notice: Notice::AnnotationEmpty
            }
        );
    }

    #[test]
    fn disabling_the_feature_ends_an_annotation_session_at_once() {
        let drop_all = [
            Effect::SetEscCapture(false),
            Effect::DropAll { session: S1 },
        ];
        type Case = (&'static str, fn() -> Harness, Vec<Effect>);
        let cases: Vec<Case> = vec![
            (
                "recording",
                recording_annotation,
                vec![
                    Effect::StopCapture { session: S1 },
                    Effect::StopScreen { session: S1 },
                    Effect::HideOverlay,
                    Effect::SetEscCapture(false),
                    Effect::DropAll { session: S1 },
                ],
            ),
            (
                "cancel from recording",
                || cancel_rec_annotation(1_000),
                vec![
                    Effect::StopCapture { session: S1 },
                    Effect::StopScreen { session: S1 },
                    Effect::HideOverlay,
                    Effect::SetEscCapture(false),
                    Effect::DropAll { session: S1 },
                ],
            ),
            (
                "transcribing",
                || transcribing_annotation(1_000),
                vec![
                    Effect::CancelTranscription { session: S1 },
                    Effect::SetEscCapture(false),
                    Effect::DropAll { session: S1 },
                ],
            ),
            (
                "cancel from transcribing",
                cancel_tx_annotation,
                vec![
                    Effect::CancelTranscription { session: S1 },
                    Effect::SetEscCapture(false),
                    Effect::DropAll { session: S1 },
                ],
            ),
            (
                "cancel with held result",
                || {
                    let mut h = cancel_tx_annotation();
                    h.step(transcribed(S1, TranscribeOutcome::Text(text("held"))));
                    h
                },
                drop_all.to_vec(),
            ),
            ("composing", composing, drop_all.to_vec()),
            ("cancel from composing", cancel_compose, drop_all.to_vec()),
            (
                "cancel with held bundle",
                || {
                    let mut h = cancel_compose();
                    h.step(composed(S1, ComposeOutcome::Bundle { images: 1 }));
                    h
                },
                drop_all.to_vec(),
            ),
        ];
        for (name, build, expected) in cases {
            let mut h = build();
            let fx = h.step(Event::AnnotationsDisabled);
            assert_eq!(fx, expected, "{name}");
            assert_eq!(h.state(), &State::Idle { notice: None }, "{name}");
            assert!(!h.m.wants_esc(), "{name}");
        }
        // A paste in flight finishes; dictation sessions and idle ignore it.
        let builders: Vec<Builder> = vec![
            ("delivering bundle", || delivering_bundle(1)),
            ("idle", Harness::new),
            ("idle with notice", idle_with_notice),
            ("recording", || recording(RecordMode::Toggle)),
            ("cancel from recording", || {
                cancel_rec(RecordMode::Toggle, 1_000)
            }),
            ("transcribing", || transcribing(1_000)),
            ("cancel from transcribing", cancel_tx),
            ("delivering", delivering),
        ];
        for (name, build) in builders {
            let mut h = build();
            let before = h.state().clone();
            assert!(h.step(Event::AnnotationsDisabled).is_empty(), "{name}");
            assert_eq!(h.state(), &before, "{name}");
        }
    }

    #[test]
    fn annotation_notice_durations() {
        for outcome in [
            DeliveryOutcome::Pasted,
            DeliveryOutcome::Copied {
                reason: CopyReason::SecureInput,
            },
            DeliveryOutcome::Unconfirmed,
        ] {
            assert_eq!(
                Notice::AnnotationDelivered { outcome, images: 2 }.duration_ms(),
                Notice::Delivered { outcome }.duration_ms()
            );
        }
        assert_eq!(
            Notice::AnnotationEmpty.duration_ms(),
            Notice::NoSpeech.duration_ms()
        );
        assert_eq!(
            Notice::AnnotationsRefused {
                reason: AnnotationsRefusal::MicrophoneDenied
            }
            .duration_ms(),
            NOTICE_ERROR_MS
        );
    }

    #[test]
    fn happy_path_annotation() {
        let mut h = Harness::new();
        let mut all = h.step(Event::AnnotationsHotkey);
        h.advance(30_000);
        all.extend(h.step(Event::AnnotationsHotkey));
        all.extend(h.step(planned(S1, 4, 3)));
        h.advance(900);
        all.extend(h.step(transcribed(S1, TranscribeOutcome::Text(text("words")))));
        h.advance(600);
        all.extend(h.step(composed(S1, ComposeOutcome::Bundle { images: 4 })));
        h.advance(200);
        all.extend(h.step(delivered(S1, DeliveryOutcome::Pasted)));
        let names: Vec<String> = all
            .iter()
            .filter(|f| !matches!(f, Effect::ArmTimer { .. }))
            .map(|f| format!("{f:?}"))
            .map(|s| s.split([' ', '(']).next().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                "StartCapture",
                "StartScreen",
                "ShowOverlay",
                "SetEscCapture",
                "StopCapture",
                "StopScreen",
                "HideOverlay",
                "PlanKeyframes",
                "TranscribeSegments",
                "Compose",
                "SetEscCapture",
                "DeliverBundle",
                "SaveAnnotation",
            ]
        );
        assert_eq!(h.m.active_session(), None);
        // The next session is a fresh id, whatever its kind.
        let fx = h.step(TOGGLE);
        assert!(fx.contains(&Effect::StartCapture {
            session: S2,
            kind: SessionKind::Dictation,
        }));
    }

    // --- refine (experimental) ---

    const MARKED: &str = "あの、明日の打ち合わせは三時からです。";

    fn hotkey(mode: RecordMode, refine: Option<RefineKind>) -> Event {
        Event::HotkeyDown {
            mode,
            refine: refine.map(|kind| RefinePlan::new(kind, true)),
        }
    }

    fn refined(session: SessionId, outcome: RefineOutcome) -> Event {
        Event::Refined { session, outcome }
    }

    /// Recording with a refine kind (toggle).
    fn recording_refine(kind: RefineKind) -> Harness {
        let mut h = Harness::new();
        h.step(hotkey(RecordMode::Toggle, Some(kind)));
        h
    }

    /// Transcribed `said` in a session of `kind`; returns the effects of the transcription.
    fn transcribed_refine(kind: RefineKind, said: &str) -> (Harness, Vec<Effect>) {
        let mut h = recording_refine(kind);
        h.advance(4_000);
        h.step(TOGGLE);
        h.advance(150);
        let fx = h.step(transcribed(S1, TranscribeOutcome::Text(text(said))));
        (h, fx)
    }

    fn refining(kind: RefineKind, said: &str) -> Harness {
        let (h, _) = transcribed_refine(kind, said);
        assert!(matches!(h.state(), State::Refining(_)), "{:?}", h.state());
        h
    }

    fn refine_timer(h: &Harness) -> TimerId {
        match h.state() {
            State::Refining(r) => r.timeout_timer,
            State::CancelPending {
                paused: Paused::Refining { refining, .. },
                ..
            } => refining.timeout_timer,
            other => panic!("not refining: {other:?}"),
        }
    }

    fn deliver(said: &str, copy_only: Option<CopyReason>) -> Effect {
        Effect::Deliver {
            session: S1,
            text: text(said),
            copy_only,
        }
    }

    #[test]
    fn a_refine_hotkey_records_and_warms_the_refiner() {
        let mut h = Harness::new();
        let fx = h.step(hotkey(RecordMode::Toggle, Some(RefineKind::Translate)));
        let max = timer_for(&fx, MAX_RECORDING_MS);
        assert_eq!(
            fx,
            vec![
                Effect::StartCapture {
                    session: S1,
                    kind: SessionKind::Dictation,
                },
                Effect::SetEscCapture(true),
                arm(max, MAX_RECORDING_MS),
                Effect::WarmRefiner {
                    session: S1,
                    plan: RefinePlan::new(RefineKind::Translate, true),
                },
            ]
        );
        assert!(matches!(
            h.state(),
            State::Recording(Recording {
                refine: Some(RefinePlan {
                    kind: RefineKind::Translate,
                    ..
                }),
                ..
            })
        ));
        assert_eq!(h.m.active_refine(), Some(RefineKind::Translate));
        // A plain dictation warms nothing.
        let mut h = Harness::new();
        let fx = h.step(TOGGLE);
        assert!(!fx.iter().any(|f| matches!(f, Effect::WarmRefiner { .. })));
        assert_eq!(h.m.active_refine(), None);
    }

    #[test]
    fn any_hotkey_stops_a_refine_recording_and_the_kind_stays() {
        // Toggle: a press of another key (no refine, or another kind) stops it.
        for press in [
            hotkey(RecordMode::Toggle, None),
            hotkey(RecordMode::Toggle, Some(RefineKind::Clean)),
            hotkey(RecordMode::Toggle, Some(RefineKind::Translate)),
        ] {
            let mut h = recording_refine(RefineKind::Translate);
            h.advance(2_000);
            let fx = h.step(press);
            assert!(fx.contains(&Effect::Transcribe { session: S1 }), "{fx:?}");
            assert!(matches!(
                h.state(),
                State::Transcribing(Transcribing {
                    refine: Some(RefinePlan {
                        kind: RefineKind::Translate,
                        ..
                    }),
                    ..
                })
            ));
        }
        // Push-to-talk: key repeat is ignored, the release stops.
        let mut h = Harness::new();
        h.step(hotkey(RecordMode::PushToTalk, Some(RefineKind::Translate)));
        assert_eq!(
            h.step(hotkey(RecordMode::PushToTalk, Some(RefineKind::Translate))),
            vec![]
        );
        h.advance(1_000);
        let fx = h.step(Event::HotkeyUp);
        assert!(fx.contains(&Effect::Transcribe { session: S1 }));
        assert_eq!(h.m.active_refine(), Some(RefineKind::Translate));
    }

    #[test]
    fn a_hotkey_after_esc_while_recording_keeps_the_kind() {
        let mut h = recording_refine(RefineKind::Translate);
        h.advance(2_000);
        h.step(Event::Esc);
        assert_eq!(h.m.active_refine(), Some(RefineKind::Translate));
        let fx = h.step(TOGGLE);
        assert!(fx.contains(&Effect::Transcribe { session: S1 }));
        assert!(matches!(
            h.state(),
            State::Transcribing(Transcribing {
                refine: Some(RefinePlan {
                    kind: RefineKind::Translate,
                    ..
                }),
                ..
            })
        ));
    }

    #[test]
    fn a_short_or_long_cleanup_skips_the_model() {
        let long = "長".repeat(refine::CLEAN_MAX_CHARS + 1);
        for said in ["了解です。", long.as_str()] {
            let (mut h, fx) = transcribed_refine(RefineKind::Clean, said);
            let delivery = timer_for(&fx, DELIVERY_TIMEOUT_MS);
            assert_eq!(
                fx,
                vec![
                    Effect::SetEscCapture(false),
                    deliver(said, None),
                    arm(delivery, DELIVERY_TIMEOUT_MS),
                ]
            );
            let fx = h.step(delivered(S1, DeliveryOutcome::Pasted));
            assert_eq!(
                fx[0],
                Effect::SaveSuccess {
                    session: S1,
                    outcome: DeliveryOutcome::Pasted,
                    refine: Some(RefineStatus::Skipped),
                }
            );
            let expected = if said == long {
                Notice::CleanupSkipped {
                    outcome: DeliveryOutcome::Pasted,
                }
            } else {
                Notice::Delivered {
                    outcome: DeliveryOutcome::Pasted,
                }
            };
            assert!(matches!(h.view(), PillView::Notice { notice } if notice == expected));
            assert_eq!(expected.duration_ms(), NOTICE_OK_MS);
        }
    }

    #[test]
    fn clean_gate_boundaries_preserve_refining_and_notice_kinds() {
        let short_edge = "あ".repeat(refine::SHORT_MAX_CHARS);
        let run_low = "あ".repeat(refine::SHORT_MAX_CHARS + 1);
        let run_high = "あ".repeat(refine::CLEAN_MAX_CHARS);
        let long_edge = format!("あの{}", "あ".repeat(refine::CLEAN_MAX_CHARS - 1));
        assert_eq!(long_edge.chars().count(), refine::CLEAN_MAX_CHARS + 1);

        // At SHORT_MAX_CHARS (20) without a marker: SkipShort -> Delivered notice.
        let (mut h, fx) = transcribed_refine(RefineKind::Clean, &short_edge);
        assert!(!fx.iter().any(|f| matches!(f, Effect::Refine { .. })));
        assert!(matches!(
            h.state(),
            State::Delivering {
                delivery: Delivery::Text {
                    refine: Some((RefineKind::Clean, RefineStatus::Skipped)),
                },
                ..
            }
        ));
        h.step(delivered(S1, DeliveryOutcome::Pasted));
        assert_eq!(
            h.view(),
            PillView::Notice {
                notice: Notice::Delivered {
                    outcome: DeliveryOutcome::Pasted,
                },
            }
        );

        // At SHORT_MAX_CHARS + 1 (21) and CLEAN_MAX_CHARS (150): Run -> Refining.
        for said in [run_low, run_high] {
            let (h, fx) = transcribed_refine(RefineKind::Clean, &said);
            assert!(fx.iter().any(|f| matches!(f, Effect::Refine { .. })));
            assert!(matches!(h.state(), State::Refining(_)));
        }

        // At CLEAN_MAX_CHARS + 1 (151) even with a marker: SkipLong -> CleanupSkipped notice.
        let (mut h, fx) = transcribed_refine(RefineKind::Clean, &long_edge);
        assert!(!fx.iter().any(|f| matches!(f, Effect::Refine { .. })));
        assert!(matches!(
            h.state(),
            State::Delivering {
                delivery: Delivery::CleanFallback {
                    status: RefineStatus::Skipped,
                },
                ..
            }
        ));
        h.step(delivered(S1, DeliveryOutcome::Pasted));
        assert_eq!(
            h.view(),
            PillView::Notice {
                notice: Notice::CleanupSkipped {
                    outcome: DeliveryOutcome::Pasted,
                },
            }
        );
    }

    #[test]
    fn a_marked_cleanup_and_every_translation_go_to_the_refiner() {
        for (kind, said) in [
            (RefineKind::Clean, MARKED),
            (RefineKind::Translate, MARKED),
            (RefineKind::Translate, "了解です。"),
        ] {
            let (h, fx) = transcribed_refine(kind, said);
            let budget = refine::timeout_ms(kind, said);
            let timer = timer_for(&fx, budget);
            assert_eq!(
                fx,
                vec![
                    Effect::Refine {
                        session: S1,
                        plan: RefinePlan::new(kind, true),
                        text: text(said),
                    },
                    arm(timer, budget),
                ],
                "{kind:?}"
            );
            assert_eq!(
                h.state(),
                &State::Refining(Refining {
                    session: S1,
                    kind,
                    text: text(said),
                    budget_ms: budget,
                    timeout_timer: timer,
                    load_extended: false,
                })
            );
            assert_eq!(h.view(), PillView::Refining { task: kind });
            assert!(h.m.wants_esc(), "Esc stays captured while refining");
            assert_eq!(h.m.active_session(), Some(S1));
            assert_eq!(h.m.active_kind(), Some(SessionKind::Dictation));
        }
    }

    #[test]
    fn no_speech_and_failures_of_a_refine_session_behave_like_dictation() {
        let mut h = recording_refine(RefineKind::Translate);
        h.step(TOGGLE);
        let fx = h.step(transcribed(S1, TranscribeOutcome::NoSpeech));
        assert!(fx.contains(&Effect::DropAudio { session: S1 }));
        let mut h = recording_refine(RefineKind::Translate);
        h.step(TOGGLE);
        let fx = h.step(transcribed(
            S1,
            TranscribeOutcome::Failed(FailureKind::Engine),
        ));
        assert!(fx.contains(&Effect::SaveFailure {
            session: S1,
            failure: FailureKind::Engine,
        }));
        assert!(!fx.iter().any(|f| matches!(f, Effect::Refine { .. })));
    }

    #[test]
    fn a_refined_text_is_delivered_and_saved_as_ok() {
        for kind in [RefineKind::Clean, RefineKind::Translate] {
            let mut h = refining(kind, MARKED);
            let fx = h.step(refined(S1, RefineOutcome::Text(text("refined"))));
            let delivery = timer_for(&fx, DELIVERY_TIMEOUT_MS);
            assert_eq!(
                fx,
                vec![
                    Effect::SetEscCapture(false),
                    deliver("refined", None),
                    arm(delivery, DELIVERY_TIMEOUT_MS),
                ]
            );
            let fx = h.step(delivered(S1, DeliveryOutcome::Pasted));
            assert_eq!(
                fx[0],
                Effect::SaveSuccess {
                    session: S1,
                    outcome: DeliveryOutcome::Pasted,
                    refine: Some(RefineStatus::Ok),
                }
            );
        }
    }

    #[test]
    fn a_failed_cleanup_delivers_the_rule_text() {
        for (outcome, status) in [
            (RefineOutcome::Failed, RefineStatus::Failed),
            (RefineOutcome::TimedOut, RefineStatus::Timeout),
        ] {
            let mut h = refining(RefineKind::Clean, MARKED);
            let fx = h.step(refined(S1, outcome));
            assert_eq!(
                fx[..2],
                [Effect::SetEscCapture(false), deliver(MARKED, None)]
            );
            assert_eq!(
                h.state(),
                &State::Delivering {
                    session: S1,
                    timer: timer_for(&fx, DELIVERY_TIMEOUT_MS),
                    delivery: Delivery::CleanFallback { status },
                }
            );
            let fx = h.step(delivered(S1, DeliveryOutcome::Pasted));
            assert!(fx.contains(&Effect::SaveSuccess {
                session: S1,
                outcome: DeliveryOutcome::Pasted,
                refine: Some(status)
            }));
            assert_eq!(
                h.view(),
                PillView::Notice {
                    notice: Notice::CleanupSkipped {
                        outcome: DeliveryOutcome::Pasted
                    }
                }
            );
        }
    }

    #[test]
    fn a_failed_translation_copies_the_japanese_and_says_so() {
        let mut h = refining(RefineKind::Translate, MARKED);
        let fx = h.step(refined(S1, RefineOutcome::Failed));
        assert_eq!(
            fx[..2],
            [
                Effect::SetEscCapture(false),
                deliver(MARKED, Some(CopyReason::RefineFailed)),
            ]
        );
        let outcome = DeliveryOutcome::Copied {
            reason: CopyReason::RefineFailed,
        };
        let fx = h.step(delivered(S1, outcome));
        assert_eq!(
            fx[0],
            Effect::SaveSuccess {
                session: S1,
                outcome,
                refine: Some(RefineStatus::Failed),
            }
        );
        // The long notice (C5).
        timer_for(&fx, NOTICE_ERROR_MS);
        assert_eq!(
            h.view(),
            PillView::Notice {
                notice: Notice::Delivered { outcome }
            }
        );
    }

    #[test]
    fn the_refine_timer_cancels_and_falls_back() {
        let mut h = refining(RefineKind::Translate, MARKED);
        let timer = refine_timer(&h);
        let fx = h.fire(timer);
        assert_eq!(
            fx[..3],
            [
                Effect::CancelRefine { session: S1 },
                Effect::SetEscCapture(false),
                deliver(MARKED, Some(CopyReason::RefineFailed)),
            ]
        );
        assert!(matches!(
            h.state(),
            State::Delivering {
                delivery: Delivery::Text {
                    refine: Some((_, RefineStatus::Timeout))
                },
                ..
            }
        ));
        // The late result is stale.
        let before = h.state().clone();
        assert_eq!(
            h.step(refined(S1, RefineOutcome::Text(text("late")))),
            vec![]
        );
        assert_eq!(h.state(), &before);
    }

    #[test]
    fn a_model_load_extends_the_refine_timer_once() {
        let mut h = refining(RefineKind::Translate, MARKED);
        let budget = refine::timeout_ms(RefineKind::Translate, MARKED);
        let old = refine_timer(&h);
        let fx = h.step(Event::RefinerLoading { session: S1 });
        let new = timer_for(&fx, MODEL_LOAD_TIMEOUT_MS + budget);
        assert_ne!(new, old);
        // Only once; another session's load is stale.
        assert_eq!(h.step(Event::RefinerLoading { session: S1 }), vec![]);
        assert_eq!(h.step(Event::RefinerLoading { session: S2 }), vec![]);
        // The old timer is stale.
        assert_eq!(h.step(Event::TimerFired(old)), vec![]);
        assert!(matches!(h.state(), State::Refining(_)));
        let fx = h.fire(new);
        assert!(fx.contains(&Effect::CancelRefine { session: S1 }));
    }

    #[test]
    fn esc_while_refining_holds_the_result_until_undone() {
        let mut h = refining(RefineKind::Translate, MARKED);
        let fx = h.step(Event::Esc);
        timer_for(&fx, CANCEL_WINDOW_MS);
        assert_eq!(
            h.view(),
            PillView::CancelPending {
                remaining_ms: CANCEL_WINDOW_MS,
                from_recording: false,
            }
        );
        assert_eq!(h.m.active_refine(), Some(RefineKind::Translate));
        // The result arrives during the countdown and is held.
        assert_eq!(
            h.step(refined(S1, RefineOutcome::Text(text("refined")))),
            vec![]
        );
        // Undo: the held result goes out.
        let fx = h.step(Event::PillClicked);
        assert_eq!(
            fx[..2],
            [Effect::SetEscCapture(false), deliver("refined", None)]
        );
    }

    #[test]
    fn undo_before_the_result_goes_back_to_refining() {
        let mut h = refining(RefineKind::Translate, MARKED);
        let before = h.state().clone();
        h.step(Event::Esc);
        h.advance(500);
        assert_eq!(h.step(Event::Esc), vec![]);
        assert_eq!(h.state(), &before);
    }

    #[test]
    fn the_countdown_while_refining_discards_everything() {
        for held in [false, true] {
            let mut h = refining(RefineKind::Translate, MARKED);
            let fx = h.step(Event::Esc);
            let countdown = timer_for(&fx, CANCEL_WINDOW_MS);
            if held {
                h.step(refined(S1, RefineOutcome::Text(text("refined"))));
            }
            let fx = h.fire(countdown);
            assert_eq!(
                fx,
                vec![
                    Effect::CancelRefine { session: S1 },
                    Effect::SetEscCapture(false),
                    Effect::DropAudio { session: S1 },
                ],
                "held {held}"
            );
            assert_eq!(h.state(), &State::Idle { notice: None });
        }
    }

    #[test]
    fn the_refine_timer_during_the_countdown_is_held_as_a_timeout() {
        let mut h = refining(RefineKind::Clean, MARKED);
        let timer = refine_timer(&h);
        h.step(Event::Esc);
        let fx = h.fire(timer);
        assert_eq!(fx, vec![Effect::CancelRefine { session: S1 }]);
        // A model load during the countdown can no longer help.
        assert_eq!(h.step(Event::RefinerLoading { session: S1 }), vec![]);
        let fx = h.step(Event::Esc);
        assert_eq!(
            fx[..2],
            [Effect::SetEscCapture(false), deliver(MARKED, None)]
        );
        assert!(matches!(
            h.state(),
            State::Delivering {
                delivery: Delivery::CleanFallback {
                    status: RefineStatus::Timeout
                },
                ..
            }
        ));
    }

    #[test]
    fn a_model_load_during_the_countdown_extends_the_refine_timer() {
        let mut h = refining(RefineKind::Translate, MARKED);
        h.step(Event::Esc);
        let budget = refine::timeout_ms(RefineKind::Translate, MARKED);
        let fx = h.step(Event::RefinerLoading { session: S1 });
        timer_for(&fx, MODEL_LOAD_TIMEOUT_MS + budget);
    }

    #[test]
    fn switching_a_refine_feature_off_drops_a_recording_but_keeps_the_words() {
        let off = |kind| Event::RefineDisabled { kind };
        let failed = deliver(MARKED, Some(CopyReason::RefineFailed));
        // Recording: dropped, like the annotations switch.
        let mut h = recording_refine(RefineKind::Translate);
        assert_eq!(h.step(off(RefineKind::Clean)), vec![]);
        assert_eq!(
            h.step(off(RefineKind::Translate)),
            vec![
                Effect::StopCapture { session: S1 },
                Effect::SetEscCapture(false),
                Effect::DropAudio { session: S1 },
            ]
        );
        assert_eq!(h.state(), &State::Idle { notice: None });
        // Paused while recording: dropped too.
        let mut h = recording_refine(RefineKind::Translate);
        h.step(Event::Esc);
        let fx = h.step(off(RefineKind::Translate));
        assert!(fx.contains(&Effect::DropAudio { session: S1 }), "{fx:?}");
        assert_eq!(h.state(), &State::Idle { notice: None });

        // Transcribing: the transcription goes on, and its text is copied without a model.
        let mut h = recording_refine(RefineKind::Translate);
        h.step(TOGGLE);
        assert_eq!(h.step(off(RefineKind::Translate)), vec![]);
        assert_eq!(h.step(off(RefineKind::Translate)), vec![], "idempotent");
        let fx = h.step(transcribed(S1, TranscribeOutcome::Text(text(MARKED))));
        assert!(fx.contains(&failed), "{fx:?}");
        assert!(
            !fx.iter().any(|e| matches!(e, Effect::Refine { .. })),
            "{fx:?}"
        );
        assert!(matches!(
            h.state(),
            State::Delivering {
                delivery: Delivery::Text {
                    refine: Some((RefineKind::Translate, RefineStatus::Failed))
                },
                ..
            }
        ));
        // Paused while transcribing: the undo delivers the held text the same way; the
        // countdown still discards it.
        let mut h = recording_refine(RefineKind::Translate);
        h.step(TOGGLE);
        h.step(Event::Esc);
        assert_eq!(h.step(off(RefineKind::Translate)), vec![]);
        h.step(transcribed(S1, TranscribeOutcome::Text(text(MARKED))));
        let fx = h.step(Event::Esc);
        assert!(fx.contains(&failed), "{fx:?}");

        // Refining: the refine is cancelled and the Japanese is copied.
        let mut h = refining(RefineKind::Translate, MARKED);
        let fx = h.step(off(RefineKind::Translate));
        assert_eq!(fx[0], Effect::CancelRefine { session: S1 });
        assert!(fx.contains(&failed), "{fx:?}");
        // A late result changes nothing.
        assert_eq!(
            h.step(refined(S1, RefineOutcome::Text(text("late")))),
            vec![]
        );

        // Paused while refining: cancelled once, the held outcome is a failure; neither a late
        // result nor the refine timer replaces it or cancels again; the undo copies.
        let mut h = refining(RefineKind::Translate, MARKED);
        let timer = refine_timer(&h);
        h.step(Event::Esc);
        assert_eq!(
            h.step(off(RefineKind::Translate)),
            vec![Effect::CancelRefine { session: S1 }]
        );
        assert_eq!(h.step(off(RefineKind::Translate)), vec![]);
        assert_eq!(
            h.step(refined(S1, RefineOutcome::Text(text("late")))),
            vec![]
        );
        assert_eq!(h.step(Event::TimerFired(timer)), vec![]);
        let fx = h.step(Event::PillClicked);
        assert!(fx.contains(&failed), "{fx:?}");
        // A result held before the switch becomes a failure too, without a cancel.
        let mut h = refining(RefineKind::Translate, MARKED);
        h.step(Event::Esc);
        h.step(refined(S1, RefineOutcome::Text(text("held"))));
        assert_eq!(h.step(off(RefineKind::Translate)), vec![]);
        let fx = h.step(Event::Esc);
        assert!(fx.contains(&failed), "{fx:?}");

        // A delivery in flight finishes; plain dictation ignores it.
        let mut h = refining(RefineKind::Translate, MARKED);
        h.step(refined(S1, RefineOutcome::Text(text("refined"))));
        // The pill keeps the translation mark through the delivery.
        assert_eq!(h.m.active_refine(), Some(RefineKind::Translate));
        assert_eq!(h.step(off(RefineKind::Translate)), vec![]);
        assert!(matches!(h.state(), State::Delivering { .. }));
        let mut h = recording(RecordMode::Toggle);
        assert_eq!(h.step(off(RefineKind::Translate)), vec![]);
        assert!(matches!(h.state(), State::Recording(_)));
    }

    #[test]
    fn hotkeys_and_stale_results_are_ignored_while_refining() {
        let mut h = refining(RefineKind::Translate, MARKED);
        let before = h.state().clone();
        for event in [
            TOGGLE,
            PTT,
            hotkey(RecordMode::Toggle, Some(RefineKind::Translate)),
            Event::HotkeyUp,
            Event::AnnotationsHotkey,
            Event::AnnotationsDisabled,
            refined(S2, RefineOutcome::Failed),
            Event::TimerFired(STALE_TIMER),
            transcribed(S1, TranscribeOutcome::Text(text("again"))),
            Event::CaptureFailed {
                session: S1,
                error: CaptureError::DeviceError,
            },
        ] {
            assert_eq!(h.step(event.clone()), vec![], "{event:?}");
            assert_eq!(h.state(), &before, "{event:?}");
        }
        // A result before the refine phase is ignored too.
        let mut h = recording_refine(RefineKind::Translate);
        h.step(TOGGLE);
        assert_eq!(h.step(refined(S1, RefineOutcome::Failed)), vec![]);
        assert_eq!(h.step(Event::RefinerLoading { session: S1 }), vec![]);
    }

    #[test]
    fn japanese_dictation_selects_cleanup_in_both_record_modes() {
        use crate::Language;
        use crate::settings::Settings;

        for enabled in [false, true] {
            for lists in [false, true] {
                for language in [Language::Ja, Language::En] {
                    for mode in [RecordMode::Toggle, RecordMode::PushToTalk] {
                        let settings = Settings {
                            refine_enabled: enabled,
                            refine_lists: lists,
                            language,
                            record_mode: mode,
                            ..Settings::default()
                        };
                        let plan = settings.dictation_refine(language);
                        let mut h = Harness::new();
                        let fx = h.step(Event::HotkeyDown { mode, refine: plan });
                        assert_eq!(h.m.active_refine(), plan.map(|plan| plan.kind));
                        assert_eq!(
                            fx.contains(&Effect::WarmRefiner {
                                session: S1,
                                plan: RefinePlan::new(RefineKind::Clean, lists)
                            }),
                            plan.is_some()
                        );
                        h.advance(2_000);
                        // A later setting/language change cannot replace the recording's plan.
                        let stop = match mode {
                            RecordMode::Toggle => Event::HotkeyDown {
                                mode,
                                refine: settings.dictation_refine(match language {
                                    Language::Ja => Language::En,
                                    Language::En => Language::Ja,
                                }),
                            },
                            RecordMode::PushToTalk => Event::HotkeyUp,
                        };
                        h.step(stop);
                        assert_eq!(h.m.active_refine(), plan.map(|plan| plan.kind));
                        let fx = h.step(transcribed(S1, TranscribeOutcome::Text(text(MARKED))));
                        assert_eq!(
                            fx.iter().any(|f| matches!(f, Effect::Refine { .. })),
                            plan.is_some()
                        );
                        assert_eq!(fx.contains(&deliver(MARKED, None)), plan.is_none());
                    }
                }
            }
        }
        let settings = Settings {
            refine_enabled: true,
            ..Settings::default()
        };
        let mut h = Harness::new();
        h.step(Event::AnnotationsHotkey);
        assert_eq!(h.m.active_refine(), None);
        assert_eq!(settings.dictation_refine(Language::En), None);
    }

    #[test]
    fn the_recording_keeps_its_lists_prompt_and_the_next_one_uses_the_new_setting() {
        use crate::{Language, settings::Settings};
        for initial in [false, true] {
            let mut settings = Settings {
                refine_enabled: true,
                refine_lists: initial,
                ..Settings::default()
            };
            let mut h = Harness::new();
            let start = settings.dictation_refine(Language::Ja);
            let fx = h.step(Event::HotkeyDown {
                mode: RecordMode::Toggle,
                refine: start,
            });
            let warm_plan = fx
                .iter()
                .find_map(|effect| match effect {
                    Effect::WarmRefiner { plan, .. } => Some(*plan),
                    _ => None,
                })
                .expect("warm plan");
            settings.refine_lists = !initial;
            // The second press carries today's setting but only stops the existing recording.
            h.step(Event::HotkeyDown {
                mode: RecordMode::Toggle,
                refine: settings.dictation_refine(Language::Ja),
            });
            let fx = h.step(transcribed(S1, TranscribeOutcome::Text(text(MARKED))));
            let run_plan = fx
                .iter()
                .find_map(|effect| match effect {
                    Effect::Refine { plan, .. } => Some(*plan),
                    _ => None,
                })
                .expect("run plan");
            assert_eq!(warm_plan, run_plan);
            assert_eq!(run_plan.lists, initial);
            let glossary = refine::Glossary::default();
            let prefix = refine::prefix(warm_plan.kind, &glossary, warm_plan.lists);
            let (_, call) = refine::Run::start(run_plan.kind, MARKED, glossary, run_plan.lists);
            assert_eq!(call.request.messages[..prefix.len()], prefix);
            h.step(refined(S1, RefineOutcome::Text(text(MARKED))));
            h.step(delivered(S1, DeliveryOutcome::Pasted));
            let fx = h.step(Event::HotkeyDown {
                mode: RecordMode::Toggle,
                refine: settings.dictation_refine(Language::Ja),
            });
            assert!(fx.contains(&Effect::WarmRefiner {
                session: S2,
                plan: RefinePlan::new(RefineKind::Clean, !initial)
            }));
        }
    }

    #[test]
    fn cleanup_loading_timeout_and_late_results_keep_the_rule_text() {
        let mut h = refining(RefineKind::Clean, MARKED);
        let old = refine_timer(&h);
        let fx = h.step(Event::RefinerLoading { session: S1 });
        let new = timer_for(
            &fx,
            MODEL_LOAD_TIMEOUT_MS + refine::timeout_ms(RefineKind::Clean, MARKED),
        );
        assert_ne!(new, old);
        assert!(h.step(Event::RefinerLoading { session: S1 }).is_empty());
        assert!(h.fire(old).is_empty());
        let fx = h.fire(new);
        assert!(fx.contains(&Effect::CancelRefine { session: S1 }));
        assert!(fx.contains(&deliver(MARKED, None)));
        assert!(
            h.step(refined(S1, RefineOutcome::Text(text("late"))))
                .is_empty()
        );
        let fx = h.step(delivered(S1, DeliveryOutcome::Pasted));
        assert!(fx.contains(&Effect::SaveSuccess {
            session: S1,
            outcome: DeliveryOutcome::Pasted,
            refine: Some(RefineStatus::Timeout)
        }));
    }

    #[test]
    fn cleanup_esc_holds_success_failure_and_timeout_or_discards_them() {
        for outcome in [
            RefineOutcome::Text(text("cleaned")),
            RefineOutcome::Failed,
            RefineOutcome::TimedOut,
        ] {
            for undo in [false, true] {
                let mut h = refining(RefineKind::Clean, MARKED);
                let fx = h.step(Event::Esc);
                let countdown = timer_for(&fx, CANCEL_WINDOW_MS);
                assert!(h.step(refined(S1, outcome.clone())).is_empty());
                if undo {
                    let (said, status) = match outcome {
                        RefineOutcome::Text(_) => ("cleaned", RefineStatus::Ok),
                        RefineOutcome::Failed => (MARKED, RefineStatus::Failed),
                        RefineOutcome::TimedOut => (MARKED, RefineStatus::Timeout),
                    };
                    let fx = h.step(Event::Esc);
                    assert!(fx.contains(&deliver(said, None)));
                    let fx = h.step(delivered(S1, DeliveryOutcome::Pasted));
                    assert!(fx.contains(&Effect::SaveSuccess {
                        session: S1,
                        outcome: DeliveryOutcome::Pasted,
                        refine: Some(status)
                    }));
                } else {
                    let fx = h.fire(countdown);
                    assert!(fx.contains(&Effect::CancelRefine { session: S1 }));
                    assert!(fx.contains(&Effect::DropAudio { session: S1 }));
                    assert!(
                        !fx.iter().any(|f| matches!(
                            f,
                            Effect::Deliver { .. } | Effect::SaveSuccess { .. }
                        ))
                    );
                    assert_eq!(h.state(), &State::Idle { notice: None });
                }
            }
        }
        let mut h = refining(RefineKind::Clean, MARKED);
        let before = h.state().clone();
        h.step(Event::Esc);
        h.advance(500);
        assert!(h.step(Event::PillClicked).is_empty());
        assert_eq!(h.state(), &before);
    }

    #[test]
    fn disabling_cleanup_keeps_transcribed_words_and_overrides_held_results() {
        let off = Event::RefineDisabled {
            kind: RefineKind::Clean,
        };
        for paused in [false, true] {
            let mut h = recording_refine(RefineKind::Clean);
            h.step(TOGGLE);
            if paused {
                h.step(Event::Esc);
            }
            assert!(h.step(off.clone()).is_empty());
            let mut fx = h.step(transcribed(S1, TranscribeOutcome::Text(text(MARKED))));
            if paused {
                assert!(fx.is_empty());
                fx = h.step(Event::Esc);
            }
            assert!(fx.contains(&deliver(MARKED, None)));
            assert!(!fx.iter().any(|f| matches!(f, Effect::Refine { .. })));
        }
        for paused in [false, true] {
            for held in [false, true] {
                if held && !paused {
                    continue;
                }
                let mut h = refining(RefineKind::Clean, MARKED);
                assert!(
                    h.step(Event::RefineDisabled {
                        kind: RefineKind::Translate
                    })
                    .is_empty()
                );
                if paused {
                    h.step(Event::Esc);
                }
                if held {
                    h.step(refined(S1, RefineOutcome::Text(text("held"))));
                }
                let fx = h.step(off.clone());
                assert_eq!(fx.contains(&Effect::CancelRefine { session: S1 }), !held);
                assert!(
                    h.step(refined(S1, RefineOutcome::Text(text("late"))))
                        .is_empty()
                );
                if paused {
                    assert!(!fx.contains(&deliver(MARKED, None)));
                    assert!(h.step(Event::PillClicked).contains(&deliver(MARKED, None)));
                } else {
                    assert!(fx.contains(&deliver(MARKED, None)));
                }
                let fx = h.step(delivered(S1, DeliveryOutcome::Pasted));
                assert!(fx.contains(&Effect::SaveSuccess {
                    session: S1,
                    outcome: DeliveryOutcome::Pasted,
                    refine: Some(RefineStatus::Failed)
                }));
            }
        }
    }

    // --- invariants over random event sequences ---

    /// xorshift64*: small, deterministic, no dependency.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        fn pick<T: Clone>(&mut self, items: &[T]) -> T {
            items[self.below(items.len() as u64) as usize].clone()
        }
    }

    /// What the controller would have done so far, checked against the machine.
    #[derive(Default)]
    struct Ledger {
        esc_registered: bool,
        overlay_shown: bool,
        started: BTreeSet<u64>,
        /// Annotation sessions: the screen stream was started / stopped.
        screen_started: BTreeSet<u64>,
        screen_stopped: BTreeSet<u64>,
        planned: BTreeSet<u64>,
        transcribe_count: BTreeMap<u64, u32>,
        composed: BTreeSet<u64>,
        delivered: BTreeSet<u64>,
        terminals: BTreeMap<u64, Vec<String>>,
        /// Refine sessions: the kind they warmed at the start.
        warmed: BTreeMap<u64, RefineKind>,
        /// Sessions whose text went to the refiner, and those whose refine is still running
        /// (no `Refined` consumed and no `CancelRefine` yet).
        refine_sent: BTreeSet<u64>,
        refine_open: BTreeSet<u64>,
        /// Coverage: deliveries after a refine, refine cancels, copy-only translation failures.
        refined_deliveries: u32,
        refine_cancels: u32,
        failed_translations: u32,
    }

    impl Ledger {
        fn record(&mut self, fx: &[Effect]) {
            for f in fx {
                match f {
                    Effect::StartCapture { session, .. } => {
                        assert!(self.started.insert(session.0), "{session:?} started twice");
                    }
                    Effect::StartScreen { session } => {
                        assert!(
                            self.started.contains(&session.0),
                            "{f:?} before StartCapture"
                        );
                        assert!(
                            self.screen_started.insert(session.0),
                            "{session:?} screen started twice"
                        );
                    }
                    Effect::StopScreen { session } => {
                        assert!(
                            self.screen_started.contains(&session.0),
                            "{f:?} never started"
                        );
                        assert!(
                            self.screen_stopped.insert(session.0),
                            "{session:?} screen stopped twice"
                        );
                    }
                    Effect::PauseScreen { session } | Effect::ResumeScreen { session } => {
                        assert!(
                            self.screen_started.contains(&session.0),
                            "{f:?} never started"
                        );
                        assert!(
                            !self.screen_stopped.contains(&session.0),
                            "{f:?} after StopScreen"
                        );
                    }
                    Effect::ShowOverlay => {
                        assert!(!self.overlay_shown, "overlay shown twice");
                        self.overlay_shown = true;
                    }
                    Effect::HideOverlay => {
                        assert!(self.overlay_shown, "overlay hidden while hidden");
                        self.overlay_shown = false;
                    }
                    Effect::PlanKeyframes { session } => {
                        assert!(
                            self.screen_stopped.contains(&session.0),
                            "{f:?} before StopScreen"
                        );
                        assert!(self.planned.insert(session.0), "{session:?} planned twice");
                    }
                    Effect::Transcribe { session } | Effect::TranscribeSegments { session } => {
                        assert!(self.started.contains(&session.0));
                        if matches!(f, Effect::TranscribeSegments { .. }) {
                            assert!(self.planned.contains(&session.0), "{f:?} before the plan");
                        }
                        let n = self.transcribe_count.entry(session.0).or_default();
                        *n += 1;
                        assert_eq!(*n, 1, "{session:?} transcribed twice");
                    }
                    Effect::Compose { session, .. } => {
                        assert_eq!(self.transcribe_count.get(&session.0), Some(&1));
                        assert!(
                            self.composed.insert(session.0),
                            "{session:?} composed twice"
                        );
                    }
                    Effect::Deliver {
                        session, copy_only, ..
                    } => {
                        assert_eq!(self.transcribe_count.get(&session.0), Some(&1));
                        assert!(
                            self.delivered.insert(session.0),
                            "{session:?} delivered twice"
                        );
                        if self.refine_sent.contains(&session.0) {
                            assert!(
                                !self.refine_open.contains(&session.0),
                                "{session:?} delivered while its refine runs"
                            );
                            self.refined_deliveries += 1;
                        }
                        let warmed = self.warmed.get(&session.0).copied();
                        // A translation never pastes unrefined Japanese: without the refiner
                        // (switched off after the recording) it is copied as a failure.
                        if warmed == Some(RefineKind::Translate)
                            && !self.refine_sent.contains(&session.0)
                        {
                            assert_eq!(
                                *copy_only,
                                Some(CopyReason::RefineFailed),
                                "a translation pasted without the refiner"
                            );
                        }
                        if *copy_only == Some(CopyReason::RefineFailed) {
                            assert_eq!(warmed, Some(RefineKind::Translate));
                            self.failed_translations += 1;
                        }
                    }
                    Effect::WarmRefiner { session, plan } => {
                        let kind = &plan.kind;
                        assert!(
                            self.started.contains(&session.0),
                            "{f:?} before StartCapture"
                        );
                        assert!(
                            self.warmed.insert(session.0, *kind).is_none(),
                            "{session:?} warmed twice"
                        );
                    }
                    Effect::Refine { session, plan, .. } => {
                        let kind = &plan.kind;
                        assert_eq!(self.transcribe_count.get(&session.0), Some(&1));
                        assert_eq!(self.warmed.get(&session.0), Some(kind), "{f:?}");
                        assert!(
                            self.refine_sent.insert(session.0),
                            "{session:?} refined twice"
                        );
                        self.refine_open.insert(session.0);
                    }
                    Effect::CancelRefine { session } => {
                        assert!(
                            self.refine_sent.contains(&session.0),
                            "{f:?} without Refine"
                        );
                        assert!(
                            !self.terminals.contains_key(&session.0),
                            "{f:?} after the session ended"
                        );
                        self.refine_open.remove(&session.0);
                        self.refine_cancels += 1;
                    }
                    Effect::DeliverBundle { session } | Effect::DeliverText { session } => {
                        assert!(self.composed.contains(&session.0), "{f:?} before Compose");
                        assert!(
                            self.delivered.insert(session.0),
                            "{session:?} delivered twice"
                        );
                    }
                    Effect::SaveSuccess { session, .. } => {
                        assert!(
                            self.delivered.contains(&session.0),
                            "SaveSuccess before Deliver for {session:?}"
                        );
                        self.terminal(*session, "SaveSuccess");
                    }
                    Effect::SaveAnnotation { session, .. } => {
                        assert!(
                            self.delivered.contains(&session.0),
                            "SaveAnnotation before a delivery for {session:?}"
                        );
                        self.terminal(*session, "SaveAnnotation");
                    }
                    Effect::SaveFailure { session, .. } => self.terminal(*session, "SaveFailure"),
                    Effect::DropAudio { session } => self.terminal(*session, "DropAudio"),
                    Effect::DropAll { session } => self.terminal(*session, "DropAll"),
                    Effect::PauseCapture { session }
                    | Effect::ResumeCapture { session }
                    | Effect::StopCapture { session }
                    | Effect::CancelTranscription { session } => {
                        assert!(
                            self.started.contains(&session.0),
                            "{f:?} for unknown session"
                        );
                        assert!(
                            !self.terminals.contains_key(&session.0),
                            "{f:?} after the session ended"
                        );
                    }
                    Effect::SetEscCapture(on) => self.esc_registered = *on,
                    Effect::ArmTimer { .. } => {}
                }
            }
        }

        fn terminal(&mut self, session: SessionId, what: &str) {
            assert!(
                self.started.contains(&session.0),
                "{what} for unknown {session:?}"
            );
            assert!(
                !self.refine_open.contains(&session.0),
                "{what} for {session:?} while its refine runs"
            );
            // An annotation session must have released the screen before it ends.
            if self.screen_started.contains(&session.0) {
                assert!(
                    self.screen_stopped.contains(&session.0),
                    "{what} for {session:?} while its screen stream is open"
                );
                assert!(
                    !self.overlay_shown,
                    "{what} for {session:?} with the overlay up"
                );
            }
            let list = self.terminals.entry(session.0).or_default();
            list.push(what.to_owned());
            assert_eq!(list.len(), 1, "{session:?} ended twice: {list:?}");
        }

        fn assert_all_sessions_ended(&self) {
            for s in &self.started {
                assert_eq!(
                    self.terminals.get(s).map(Vec::len),
                    Some(1),
                    "session {s} did not end exactly once: {:?}",
                    self.terminals.get(s)
                );
            }
            assert_eq!(
                self.screen_started, self.screen_stopped,
                "screen streams left open"
            );
            assert!(!self.overlay_shown, "overlay left up");
        }
    }

    fn random_event(rng: &mut Rng, h: &Harness) -> Option<Event> {
        let active = h.m.active_session();
        let session = |rng: &mut Rng| {
            if rng.below(100) < 80 {
                active.unwrap_or(STALE_SESSION)
            } else {
                SessionId(rng.below(6))
            }
        };
        let event = match rng.below(22) {
            0 => Event::HotkeyDown {
                mode: rng.pick(&[RecordMode::Toggle, RecordMode::PushToTalk]),
                refine: rng.pick(&[
                    None,
                    Some(RefinePlan::new(RefineKind::Clean, false)),
                    Some(RefinePlan::new(RefineKind::Clean, true)),
                    Some(RefinePlan::new(RefineKind::Translate, true)),
                ]),
            },
            18 | 19 => Event::Refined {
                session: session(rng),
                outcome: match rng.below(4) {
                    0 => RefineOutcome::Failed,
                    1 => RefineOutcome::TimedOut,
                    _ => RefineOutcome::Text(text("refined")),
                },
            },
            20 => Event::RefinerLoading {
                session: session(rng),
            },
            21 => Event::RefineDisabled {
                kind: rng.pick(&[RefineKind::Clean, RefineKind::Translate]),
            },
            1 => Event::HotkeyUp,
            2 | 3 => Event::Esc,
            4 => Event::PillClicked,
            12 | 13 => Event::AnnotationsHotkey,
            14 => match rng.below(4) {
                0 => Event::AnnotationsRefused {
                    reason: AnnotationsRefusal::ScreenRecordingDenied,
                },
                _ => Event::ScreenFailed {
                    session: session(rng),
                },
            },
            15 => Event::Planned {
                session: session(rng),
                counts: PlanCounts {
                    keyframes: rng.below(7) as u32,
                    marks: rng.below(3) as u32,
                },
            },
            16 => Event::Composed {
                session: session(rng),
                outcome: match rng.below(5) {
                    0 => ComposeOutcome::Failed,
                    1 => ComposeOutcome::WordsOnly,
                    _ => ComposeOutcome::Bundle {
                        images: 1 + rng.below(6) as u32,
                    },
                },
            },
            17 => Event::AnnotationsDisabled,
            5 | 6 => {
                // The earliest armed timer, fired at its due time.
                let (id, _) = *h.timers.iter().min_by_key(|(_, due)| *due)?;
                Event::TimerFired(id)
            }
            7 => {
                // A stale timer: already fired, or never armed.
                if h.fired.is_empty() || rng.below(2) == 0 {
                    Event::TimerFired(TimerId(1_000_000 + rng.below(50)))
                } else {
                    Event::TimerFired(rng.pick(&h.fired))
                }
            }
            8 | 9 => {
                let outcome = match rng.below(5) {
                    0 => TranscribeOutcome::NoSpeech,
                    1 => TranscribeOutcome::Failed(rng.pick(&[
                        FailureKind::Engine,
                        FailureKind::EmptyResult,
                        FailureKind::ModelMissing,
                    ])),
                    // Short (a cleanup skips it), marked, and too long for a cleanup.
                    _ => TranscribeOutcome::Text(text(&rng.pick(&[
                        "random".to_owned(),
                        "あの、明日の打ち合わせは三時からです。".to_owned(),
                        "長".repeat(refine::CLEAN_MAX_CHARS + 1),
                    ]))),
                };
                transcribed(session(rng), outcome)
            }
            10 => delivered(
                session(rng),
                rng.pick(&[
                    DeliveryOutcome::Pasted,
                    DeliveryOutcome::Copied {
                        reason: CopyReason::PasteFailed,
                    },
                ]),
            ),
            _ => {
                if rng.below(2) == 0 {
                    Event::MicDisconnected {
                        session: session(rng),
                    }
                } else {
                    Event::CaptureFailed {
                        session: session(rng),
                        error: CaptureError::DeviceError,
                    }
                }
            }
        };
        Some(event)
    }

    /// The session in the refine phase (refining, or paused while refining), if any.
    fn refining_session(state: &State) -> Option<SessionId> {
        match state {
            State::Refining(r) => Some(r.session),
            State::CancelPending {
                paused: Paused::Refining { refining, .. },
                ..
            } => Some(refining.session),
            _ => None,
        }
    }

    #[test]
    fn invariants_hold_over_random_event_sequences() {
        let mut endings: BTreeMap<String, u32> = BTreeMap::new();
        for seed in 1..=1_000u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut h = Harness::new();
            let mut ledger = Ledger::default();
            let mut trace: Vec<Event> = Vec::new();

            for _ in 0..80 {
                h.advance(rng.below(4_000));
                let Some(event) = random_event(&mut rng, &h) else {
                    continue;
                };
                trace.push(event.clone());
                let refining_before = refining_session(h.state());
                // A result that the machine consumes ends the refine work of its session.
                let consumed = match &event {
                    Event::Refined { session, .. } if refining_before == Some(*session) => {
                        !matches!(
                            h.state(),
                            State::CancelPending {
                                paused: Paused::Refining { held: Some(_), .. },
                                ..
                            }
                        )
                    }
                    _ => false,
                };
                let fx = match &event {
                    Event::TimerFired(id) if h.timers.iter().any(|(t, _)| t == id) => h.fire(*id),
                    _ => h.step(event.clone()),
                };
                if consumed && let Some(s) = refining_before {
                    ledger.refine_open.remove(&s.0);
                }
                // Leaving the refine phase always delivers or cancels the refine.
                if let Some(s) = refining_before
                    && refining_session(h.state()) != Some(s)
                {
                    assert!(
                        fx.iter().any(|f| matches!(
                            f,
                            Effect::Deliver { session, .. } | Effect::CancelRefine { session }
                                if *session == s
                        )),
                        "seed {seed}: left Refining without Deliver or CancelRefine: {fx:?}"
                    );
                }
                ledger.record(&fx);
                assert_eq!(
                    ledger.esc_registered,
                    h.m.wants_esc(),
                    "seed {seed}: Esc registration drifted after {trace:?}\nstate {:?}",
                    h.state()
                );
                if matches!(h.state(), State::Idle { .. }) {
                    assert_eq!(h.m.active_session(), None);
                    ledger.assert_all_sessions_ended();
                } else {
                    let active =
                        h.m.active_session()
                            .expect("a non-idle state has a session");
                    assert!(ledger.started.contains(&active.0));
                    assert!(
                        !ledger.terminals.contains_key(&active.0),
                        "seed {seed}: active session already ended"
                    );
                }
            }

            // Drain: firing every armed timer must bring the machine to rest.
            let mut rounds = 0;
            while !h.timers.is_empty() {
                let refining_before = refining_session(h.state());
                let fx = h.fire_next();
                if let Some(s) = refining_before
                    && refining_session(h.state()) != Some(s)
                {
                    assert!(
                        fx.iter().any(|f| matches!(
                            f,
                            Effect::Deliver { session, .. } | Effect::CancelRefine { session }
                                if *session == s
                        )),
                        "seed {seed}: left Refining without Deliver or CancelRefine: {fx:?}"
                    );
                }
                ledger.record(&fx);
                assert_eq!(ledger.esc_registered, h.m.wants_esc(), "seed {seed}");
                rounds += 1;
                assert!(rounds < 1_000, "seed {seed}: the drain does not converge");
            }
            assert_eq!(
                h.state(),
                &State::Idle { notice: None },
                "seed {seed}: not at rest after {trace:?}"
            );
            assert!(!ledger.esc_registered);
            ledger.assert_all_sessions_ended();
            for what in ledger.terminals.values().flatten() {
                *endings.entry(what.clone()).or_default() += 1;
            }
            *endings.entry("refined delivery".to_owned()).or_default() += ledger.refined_deliveries;
            *endings.entry("CancelRefine".to_owned()).or_default() += ledger.refine_cancels;
            *endings.entry("failed translation".to_owned()).or_default() +=
                ledger.failed_translations;
        }
        // The generator reached every kind of ending many times (a failed translation needs a
        // translation hotkey, a long text or a failure, and no Esc on the way: rarer).
        for (what, floor) in [
            ("SaveSuccess", 50),
            ("SaveFailure", 50),
            ("DropAudio", 50),
            ("SaveAnnotation", 50),
            ("DropAll", 50),
            ("refined delivery", 50),
            ("CancelRefine", 50),
            ("failed translation", 30),
        ] {
            assert!(
                endings.get(what).is_some_and(|n| *n >= floor),
                "{what} was rarely reached: {endings:?}"
            );
        }
    }
}
