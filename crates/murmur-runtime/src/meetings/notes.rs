//! Explicit, cancellable classification of one saved transcript. Uses the existing local
//! sidecar with a fresh conversation, never a warm-up on app launch or microphone start.

use std::sync::Arc;
use std::time::{Duration, Instant};

use murmur_core::meeting_notes::{Citation, batches};
use murmur_core::ports::{CancelToken, RefineError, TextRefiner};
use murmur_core::refine::RefineKind;

use super::{Inner, Meetings, RecordState, State, TurnRow};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Idle,
    Running,
    Failed(Failure),
    Ready(Vec<Citation>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Busy,
    MissingModel,
    Unavailable,
    Unverified,
    TimedOut,
    Storage,
}

impl From<RefineError> for Failure {
    fn from(error: RefineError) -> Self {
        match error {
            RefineError::ModelMissing => Self::MissingModel,
            RefineError::Timeout => Self::TimedOut,
            _ => Self::Unavailable,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Notes,
    Chapters,
}

pub(super) struct Attempt {
    purpose: Purpose,
    id: String,
    cancel: CancelToken,
    error: Option<Failure>,
}

impl Inner {
    pub(super) fn cancel_notes(&mut self) {
        if let Some(attempt) = self.notes.take() {
            attempt.cancel.cancel();
        }
    }
}

impl Meetings {
    pub fn cancel_notes(&self) {
        self.lock().cancel_notes();
    }

    pub(super) fn notes_status(&self, id: &str, turns: &[TurnRow]) -> Status {
        if let Some(attempt) = &self.lock().notes
            && attempt.id == id
            && attempt.purpose == Purpose::Notes
        {
            return attempt.error.map_or(Status::Running, Status::Failed);
        }
        match self.store.meeting_notes(id, turns) {
            Ok(Some(notes)) => Status::Ready(notes),
            Ok(None) => Status::Idle,
            Err(_) => Status::Failed(Failure::Storage),
        }
    }

    /// Reserve on the event thread before dispatching the blocking job. A double click
    /// can never start two classifiers; selecting another meeting cancels the first one.
    pub fn begin_notes(self: &Arc<Self>, id: &str) -> Option<Job> {
        let cancel = self.reserve_model(id, Purpose::Notes)?;
        Some(Job {
            meetings: self.clone(),
            id: id.to_owned(),
            cancel,
        })
    }

    pub(super) fn reserve_model(&self, id: &str, purpose: Purpose) -> Option<CancelToken> {
        let mut inner = self.lock();
        if !inner.enabled
            || (purpose == Purpose::Chapters && (inner.imports.busy() || inner.scanning))
            || !inner.supported
            || inner.selected.as_deref() != Some(id)
            || !matches!(inner.machine.state(), State::Idle | State::Interrupted)
            || inner
                .notes
                .as_ref()
                .is_some_and(|attempt| attempt.error.is_none() && !attempt.cancel.is_cancelled())
        {
            return None;
        }
        let cancel = CancelToken::new();
        inner.notes = Some(Attempt {
            purpose,
            id: id.to_owned(),
            cancel: cancel.clone(),
            error: None,
        });
        Some(cancel)
    }
}

pub struct Job {
    meetings: Arc<Meetings>,
    id: String,
    cancel: CancelToken,
}

impl Job {
    pub fn run(self) {
        let result = self
            .meetings
            .app
            .upgrade()
            .ok_or(Failure::Unavailable)
            .and_then(|app| self.classify(&mut app.refiner().handle()));
        let mut inner = self.meetings.lock();
        if self.cancel.is_cancelled() {
            return;
        }
        if let (Some(attempt), Err(error)) = (&mut inner.notes, result) {
            attempt.error = Some(error);
        } else {
            inner.notes = None;
        }
    }

    fn classify(&self, model: &mut dyn TextRefiner) -> Result<(), Failure> {
        let started = Instant::now();
        // Covers both recording and the interval after microphone release, while a
        // short dictation can still need the model. A new press cancels a running job.
        if let Some(app) = self.meetings.app.upgrade()
            && (app.mic_lease().current().is_some() || app.pill_state().refine.is_some())
        {
            return Err(Failure::Busy);
        }
        let store = &self.meetings.store;
        let row = store
            .meeting(&self.id)
            .map_err(|_| Failure::Storage)?
            .ok_or(Failure::Storage)?;
        if row.state == RecordState::Interrupted
            || row.started_at_ms < store.completed_retention().cutoff(super::wall_now_ms())
            || self.cancel.is_cancelled()
        {
            return Err(Failure::Unavailable);
        }
        let turns = store
            .meeting_turns(&self.id)
            .map_err(|_| Failure::Storage)?;
        match store.meeting_notes(&self.id, &turns) {
            Ok(Some(_)) => return Ok(()),
            // Invalid or incompatible references are never shown. A deliberate regeneration
            // can replace them, but a database failure still aborts.
            Ok(None) | Err(super::StoreError::BadValue(_)) => {}
            Err(_) => return Err(Failure::Storage),
        }
        let mut citations = Vec::new();
        for batch in batches(turns.iter().map(|turn| (turn.ordinal, turn.text.as_str()))) {
            if self.cancel.is_cancelled() || started.elapsed() > Duration::from_secs(180) {
                return Err(Failure::TimedOut);
            }
            let result = model.generate(RefineKind::Clean, &batch.request(), &self.cancel)?;
            citations.extend(batch.validate(result).ok_or(Failure::Unverified)?);
        }
        if citations.iter().any(|cite| {
            TurnRow::by_id(&turns, cite.turn).is_none_or(|turn| {
                murmur_core::meetings::ms_at_frame(turn.start_frame) > row.duration_ms
            })
        }) {
            return Err(Failure::Unverified);
        }
        if row.started_at_ms < store.completed_retention().cutoff(super::wall_now_ms()) {
            return Err(Failure::Unavailable);
        }
        store
            .save_notes(
                &self.id,
                row.content_revision,
                &turns,
                &citations,
                &self.cancel,
            )
            .map_err(|_| Failure::Storage)
    }
}
