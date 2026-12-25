//! Opt-in live captions are a disposable view, never the source of a saved turn.
//! One reader tails the existing flushed files, never the audio callbacks. A slow model
//! skips old windows rather than building a backlog. The sealed pass reads every frame.

use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use murmur_core::meetings::{self, Source, State};
use murmur_core::ports::{CancelToken, RawTranscript};

use super::{MeetingWindowRequest, Meetings, Pipeline, Scratch, turn_interval};
use crate::adapters::track::host_now_ns;
use crate::inference::{Inference, InferenceError, MeetingWindowText};

const WINDOW: u64 = 2 * meetings::FRAME_HZ;
// A revision always starts at the same audio anchor. There are no ASR token timestamps to
// safely splice two differently worded hypotheses, especially in unspaced Japanese.
const MAX_CONTEXT: u64 = 4 * WINDOW;
const PAUSE: u64 = meetings::FRAME_HZ * 640 / 1_000;
const SENTENCE_PAUSE: u64 = meetings::FRAME_HZ * 240 / 1_000;
const MAX_ROWS: usize = 12;
const POLL: Duration = Duration::from_millis(400);
const DEADLINE: Duration = Duration::from_secs(8);

/// Like the final turn's timestamp this excludes pre-roll and silent lead-in. RawTranscript
/// redacts its text in Debug; cloning the snapshot for the clock never copies the text.
#[derive(Debug, Clone)]
pub struct Caption {
    pub source: Source,
    /// Identity in this preview activation: (source, anchor_frame). Never shared or stored.
    pub anchor_frame: u64,
    pub start_frame: u64,
    pub updating: bool,
    pub raw: Arc<RawTranscript>,
}

#[derive(Debug, Clone, Default)]
pub struct PreviewSnapshot {
    /// Newest first so an idle scroll pane always shows new speech.
    pub rows: Vec<Caption>,
    pub unavailable: bool,
}

impl PreviewSnapshot {
    fn publish(&mut self, row: Caption) {
        // A revised model result covers the whole pending range. Replace that hypothesis;
        // never deduplicate matching words (real speech can repeat them intentionally).
        self.rows
            .retain(|old| old.source != row.source || old.anchor_frame != row.anchor_frame);
        self.rows.push(row);
        self.rows
            .sort_by_key(|row| (std::cmp::Reverse(row.start_frame), row.source.order()));
        self.rows.truncate(MAX_ROWS);
    }

    fn settle(&mut self, source: Source) {
        for row in self.rows.iter_mut().filter(|row| row.source == source) {
            row.updating = false;
        }
    }
}

/// Each activation has a new token and its own destination. Even a non-cooperative
/// engine returning after Stop cannot publish into another activation or recording.
#[derive(Default)]
pub(super) struct Preview {
    cancel: CancelToken,
    display: Arc<Mutex<PreviewSnapshot>>,
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Meetings {
    /// Live text never rides along on an asynchronous recording-library snapshot.
    pub fn preview(&self, id: &str) -> Option<PreviewSnapshot> {
        let inner = self.lock();
        if !inner.enabled || inner.machine.state() != State::Recording {
            return None;
        }
        let session = inner.session.as_ref().filter(|session| session.id == id)?;
        if session.mic_control.preview_blocked || !session.manifest.later_segments.is_empty() {
            return None;
        }
        let preview = session.preview.as_ref()?;
        Some(
            preview
                .display
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        )
    }

    /// The screen alone opts in for this capture. Turning captions off neither pauses
    /// recording nor switches off the post-stop transcription.
    pub fn set_preview(self: &Arc<Self>, id: &str, enabled: bool) {
        let mut inner = self.lock();
        if !inner.enabled || inner.machine.state() != State::Recording {
            return;
        }
        let Some(session) = inner.session.as_mut().filter(|session| session.id == id) else {
            return;
        };
        if !enabled {
            session.preview = None;
            drop(inner);
            self.notify();
            return;
        }
        // The live reader understands only continuous segment zero. Do not
        // transcribe from its old offsets if a later capture segment exists.
        if session.preview.is_some()
            || (session.mic_control.preview_blocked || !session.manifest.later_segments.is_empty())
        {
            return;
        }
        let preview = Preview::default();
        let reader = Reader {
            owner: Arc::downgrade(self),
            id: session.id.clone(),
            activated: host_now_ns(),
            cancel: preview.cancel.clone(),
            display: Arc::clone(&preview.display),
        };
        session.preview = Some(preview);
        let pipeline = inner.pipeline.clone();
        drop(inner);
        self.notify();
        reader.start(
            pipeline,
            self.app.upgrade().map(|app| app.inference().clone()),
        );
    }

    fn preview_starts(&self, id: &str, cancel: &CancelToken) -> Option<[u64; 2]> {
        let inner = self.lock();
        let session = inner.session.as_ref()?;
        if cancel.is_cancelled()
            || !inner.enabled
            || inner.machine.state() != State::Recording
            || session.id != id
            || (session.mic_control.preview_blocked || !session.manifest.later_segments.is_empty())
        {
            return None;
        }
        Some([
            session.mic.as_ref()?.first_host_ns(),
            session.mac.as_ref()?.first_host_ns(),
        ])
    }
}

struct Reader {
    owner: Weak<Meetings>,
    id: String,
    activated: u64,
    cancel: CancelToken,
    display: Arc<Mutex<PreviewSnapshot>>,
}

impl Reader {
    fn start(self, pipeline: Option<Pipeline>, inference: Option<Inference>) {
        let display = Arc::clone(&self.display);
        let (Some(pipeline), Some(inference)) = (pipeline, inference) else {
            unavailable(&display);
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("murmur-meeting-preview".into())
            .spawn(move || {
                if self.run(&pipeline, &inference).is_err() {
                    self.cancel.cancel();
                    unavailable(&self.display);
                }
            });
        if spawned.is_err() {
            unavailable(&display);
        }
    }

    fn run(&self, pipeline: &Pipeline, inference: &Inference) -> Result<(), ()> {
        let mut tail = Tail::default();
        while !self.cancel.is_cancelled() {
            std::thread::sleep(POLL);
            let Some(owner) = self.owner.upgrade() else {
                break;
            };
            let Some(first) = owner.preview_starts(&self.id, &self.cancel) else {
                break;
            };
            if first.contains(&0) {
                if Duration::from_nanos(host_now_ns().saturating_sub(self.activated)) > DEADLINE {
                    return Err(());
                }
                continue;
            }
            self.poll(&mut tail, &owner.scratch, first, pipeline, |req| {
                inference.preview_window(req)
            })?;
        }
        Ok(())
    }

    fn poll(
        &self,
        tail: &mut Tail,
        scratch: &Scratch,
        first: [u64; 2],
        pipeline: &Pipeline,
        mut recognize: impl FnMut(
            MeetingWindowRequest,
        ) -> Result<Option<MeetingWindowText>, InferenceError>,
    ) -> Result<(), ()> {
        let origin = first[0].max(first[1]);
        let floor = meetings::frame_at(self.activated.saturating_sub(origin) / 1_000_000);
        for source in Source::ALL {
            if self.cancel.is_cancelled() {
                break;
            }
            let trim =
                meetings::frame_at((origin - first[usize::from(source.order())]) / 1_000_000);
            let Some(window) = tail.next(scratch, &self.id, source, trim, floor)? else {
                continue;
            };
            let index = usize::from(source.order());
            let anchor = window.start;
            // If ASR/VAD returns no text (e.g. a clipped syllable at turn onset), the
            // next contiguous hop can still recover it. Retain at most ONE unpublished
            // hop, never a previously displayed word or a range before activation.
            let recover = window.recovery_anchor();
            let row = window.recognize(pipeline, &self.cancel, &mut recognize)?;
            if self.cancel.is_cancelled() {
                break;
            }
            let mut display = self.display.lock().unwrap_or_else(PoisonError::into_inner);
            display.settle(source);
            tail.open[index] = recover;
            if let Some(row) = row {
                tail.open[index] = row.updating.then_some(anchor);
                display.publish(row);
            }
        }
        Ok(())
    }
}

fn unavailable(display: &Mutex<PreviewSnapshot>) {
    let mut snapshot = display.lock().unwrap_or_else(PoisonError::into_inner);
    snapshot.rows.clear();
    snapshot.unavailable = true;
}

#[derive(Default)]
struct Tail {
    cursors: [u64; 2],
    open: [Option<u64>; 2],
}

struct Window {
    source: Source,
    start: u64,
    pcm: Vec<f32>,
}

impl Tail {
    /// Last complete window per source since activation, on the same origin as seal_session.
    fn next(
        &mut self,
        scratch: &Scratch,
        id: &str,
        source: Source,
        trim: u64,
        floor: u64,
    ) -> Result<Option<Window>, ()> {
        let meta = std::fs::symlink_metadata(scratch.track_path(id, source)).map_err(|_| ())?;
        if !meta.is_file() {
            return Err(());
        }
        let frames = (meta.len() / meetings::BYTES_PER_FRAME).saturating_sub(trim);
        let end = floor + (frames.saturating_sub(floor) / WINDOW) * WINDOW;
        let cursor = &mut self.cursors[usize::from(source.order())];
        if end < (*cursor).max(floor).saturating_add(WINDOW) {
            return Ok(None);
        }
        // If we fell behind, go to the most recent complete hop; never replay a backlog
        // or imply continuity across an interval we did not preview.
        let last_hop = end - WINDOW;
        let start = self.open[usize::from(source.order())]
            .filter(|&anchor| last_hop == *cursor && end - anchor <= MAX_CONTEXT)
            .unwrap_or(last_hop);
        let pcm = scratch
            .read_frames(id, source, trim + start, trim + end)
            .map_err(|_| ())?;
        if pcm.len() as u64 != end - start {
            return Err(());
        }
        *cursor = end;
        Ok(Some(Window { source, start, pcm }))
    }
}

impl Window {
    fn recovery_anchor(&self) -> Option<u64> {
        let hop = WINDOW as usize;
        let offset = self.pcm.len().checked_sub(hop)?;
        self.pcm[offset..]
            .iter()
            .any(|&sample| sample != 0.0)
            .then_some(self.start + offset as u64)
    }

    fn recognize(
        self,
        pipeline: &Pipeline,
        cancel: &CancelToken,
        recognize: impl FnOnce(
            MeetingWindowRequest,
        ) -> Result<Option<MeetingWindowText>, InferenceError>,
    ) -> Result<Option<Caption>, ()> {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let take = self.pcm.len();
        let Some(window) = recognize(MeetingWindowRequest {
            pcm: self.pcm,
            language: pipeline.language,
            model: pipeline.model.clone(),
            vad: pipeline.vad.clone(),
            vocabulary: pipeline.vocabulary.clone(),
            cancel: cancel.clone(),
            deadline: DEADLINE,
        })
        .map_err(|_| ())?
        else {
            return Ok(None);
        };
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let (start_frame, speech_end) = turn_interval(self.start, &window.span, take);
        let tail_silence = (self.start + take as u64).saturating_sub(speech_end);
        // Some ASRs add a full stop to every clipped slice. It is not, on its own,
        // evidence of an acoustic boundary. The hard cap bounds repeated model work.
        let settled = take as u64 >= MAX_CONTEXT
            || tail_silence >= PAUSE
            || (tail_silence >= SENTENCE_PAUSE && sentence_end(&window.raw.text));
        Ok(Some(Caption {
            source: self.source,
            anchor_frame: self.start,
            start_frame,
            updating: !settled,
            raw: Arc::new(window.raw),
        }))
    }
}

fn sentence_end(text: &str) -> bool {
    text.trim_end()
        .trim_end_matches(['」', '』', '）', ')', '”', '"', '’'])
        .ends_with(['。', '！', '？', '.', '!', '?'])
}

#[cfg(test)]
mod tests;
