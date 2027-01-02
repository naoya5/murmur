//! Privacy-minimal state for recording controls displayed outside the main window.

use super::{Generation, Meetings, MicMode, PauseMode, Session, Source, State, meetings};

/// A click belongs to the capture and control cycle that drew it, not the next
/// capture or a later mute/pause cycle of the same capture. Clock ticks are not epochs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlStamp {
    pub generation: Generation,
    pub pause_epoch: u64,
    pub mic_segment: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordingControls {
    pub stamp: ControlStamp,
    pub elapsed_secs: u64,
    pub lost: Option<Source>,
    pub mic: MicMode,
    pub pause: PauseMode,
    pub mic_ready: bool,
    pub pause_ready: bool,
}

pub(super) enum Target<'a> {
    Id(&'a str),
    Edge(ControlStamp),
}

impl Target<'_> {
    pub(super) fn matches(&self, generation: Generation, session: &Session) -> bool {
        match self {
            Self::Id(id) => session.id == *id,
            Self::Edge(stamp) => *stamp == session.control_stamp(generation),
        }
    }
}

impl Session {
    fn control_stamp(&self, generation: Generation) -> ControlStamp {
        ControlStamp {
            generation,
            pause_epoch: self.pause.epoch,
            mic_segment: self.mic_control.index,
        }
    }
}

impl Meetings {
    /// No full snapshot, record IDs, library rows, levels, title, notes or transcript.
    pub fn recording_controls(&self) -> Option<RecordingControls> {
        let inner = self.lock();
        if !inner.enabled || !inner.supported || inner.machine.state() != State::Recording {
            return None;
        }
        let session = inner.session.as_ref()?;
        let lost = Source::ALL
            .into_iter()
            .find(|&source| inner.machine.source_state(source) == meetings::SourceState::Failed);
        Some(RecordingControls {
            stamp: session.control_stamp(inner.machine.generation()),
            elapsed_secs: session.started_at.elapsed().as_secs(),
            lost,
            mic: session.mic_control.mode,
            pause: session.pause.mode,
            mic_ready: lost.is_none() && session.mic_control_ready(),
            pause_ready: lost.is_none() && session.pause_ready(),
        })
    }

    /// Stamps are checked under the same lock that admits the physical action.
    pub fn set_edge_mic_muted(&self, stamp: ControlStamp, muted: bool) -> bool {
        self.request_mic_muted(Target::Edge(stamp), muted)
    }

    pub fn set_edge_paused(&self, stamp: ControlStamp, paused: bool) -> bool {
        self.request_paused(Target::Edge(stamp), stamp.pause_epoch, paused)
    }
}
