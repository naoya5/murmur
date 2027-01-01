//! An explicit local preview, not another database, access grant or export format.
//! Share the notes classifier reservation so dictation, capture and navigation can cancel it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use murmur_core::meeting_chapters::{self, Chapter, Input};
use murmur_core::ports::{CancelToken, GenerateRequest, Generated, TextRefiner};
use murmur_core::refine::RefineKind;

use super::{Meetings, notes};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Busy,
    Changed,
    TooLong,
    Unverified,
    Model,
    Timeout,
}

pub struct Job {
    meetings: Arc<Meetings>,
    id: String,
    revision: u32,
    epoch: u64,
    cancel: CancelToken,
}

impl Meetings {
    pub fn begin_chapters(self: &Arc<Self>, id: &str, revision: u32, epoch: u64) -> Option<Job> {
        if self.content_epoch() != epoch {
            return None;
        }
        let cancel = self.reserve_model(id, notes::Purpose::Chapters)?;
        Some(Job {
            meetings: self.clone(),
            id: id.into(),
            revision,
            epoch,
            cancel,
        })
    }
}

impl Job {
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    fn available(&self) -> bool {
        !self.cancel.is_cancelled()
            && self.meetings.content_epoch() == self.epoch
            && self
                .meetings
                .publish(&self.id, self.revision, true, || ())
                .is_ok_and(|allowed| allowed.is_some())
    }

    pub fn run(self) -> Result<Vec<Chapter>, Error> {
        let app = self.meetings.app.upgrade();
        let mut model = app.as_ref().map(|a| a.refiner().handle());
        self.run_using(|request, cancel| {
            let app = app.as_ref().ok_or(Error::Model)?;
            if app.mic_lease().current().is_some() || app.pill_state().refine.is_some() {
                return Err(Error::Busy);
            }
            model
                .as_mut()
                .ok_or(Error::Model)?
                .generate(RefineKind::Clean, &request, cancel)
                .map_err(|err| match err {
                    murmur_core::ports::RefineError::Timeout => Error::Timeout,
                    _ => Error::Model,
                })
        })
    }

    pub(super) fn run_using(
        self,
        mut model: impl FnMut(GenerateRequest, &CancelToken) -> Result<Generated, Error>,
    ) -> Result<Vec<Chapter>, Error> {
        let result = (|| {
            if !self.available() {
                return Err(Error::Changed);
            }
            let row = self
                .meetings
                .store
                .meeting(&self.id)
                .map_err(|_| Error::Changed)?
                .ok_or(Error::Changed)?;
            if row.turns as usize > meeting_chapters::MAX_TURNS {
                return Err(Error::TooLong);
            }
            let turns = self
                .meetings
                .store
                .meeting_turns(&self.id)
                .map_err(|_| Error::Changed)?;
            let inputs = turns
                .iter()
                .map(|t| Input {
                    turn: t.ordinal,
                    start_frame: t.start_frame,
                    end_frame: t.end_frame,
                    text: &t.text,
                })
                .collect::<Vec<_>>();
            let started = Instant::now();
            let chapters = meeting_chapters::suggest(&inputs, row.duration_ms, |request| {
                if !self.available() {
                    return Err(Error::Changed);
                }
                if started.elapsed() >= Duration::from_secs(180) {
                    return Err(Error::Timeout);
                }
                let answer = model(request, &self.cancel)?;
                if started.elapsed() >= Duration::from_secs(180) {
                    Err(Error::Timeout)
                } else {
                    Ok(answer)
                }
            })
            .map_err(|err| match err {
                meeting_chapters::Error::Invalid => Error::Unverified,
                meeting_chapters::Error::TooLong => Error::TooLong,
                meeting_chapters::Error::Model(e) => e,
            })?;
            self.meetings
                .publish(&self.id, self.revision, true, || chapters)
                .map_err(|_| Error::Changed)?
                .ok_or(Error::Changed)
        })();
        let mut inner = self.meetings.lock();
        // A replacement cancels the old token first. Its delayed result must never
        // release somebody else's reservation or revive a cancelled private preview.
        if self.cancel.is_cancelled() {
            return Err(Error::Changed);
        }
        inner.notes = None;
        if self.meetings.content_epoch() != self.epoch {
            return Err(Error::Changed);
        }
        result
    }
}
