//! A per-meeting, opt-in handoff for a single ordinary dictation gesture. No grant survives
//! the recording or authorizes another gesture. A clean, acknowledged dictation stop nominates
//! a return; the meeting ticker still has to validate the sources and arm the original input.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use murmur_core::ports::CancelToken;
use tokio::sync::oneshot;

use super::{Meetings, MicLease, MicMode, PauseMode, Source, State, meetings};

const WAITING: u8 = 0;
const RECORDING: u8 = 1;
const RETURN: u8 = 2;
const ABORT: u8 = 3;

struct Signal {
    state: AtomicU8,
    admission: CancelToken,
    return_fence: Arc<AtomicBool>,
}

impl Signal {
    fn abort(&self) {
        self.return_fence.store(true, Ordering::Release);
        if self.state.swap(ABORT, Ordering::AcqRel) == WAITING {
            // The original gesture or the meeting disappeared before the open was accepted.
            self.admission.cancel();
        }
    }
}

/// The controller owns this until an ordinary recording stop (not ASR completion).
pub(crate) struct ReturnGuard(Arc<Signal>);

impl ReturnGuard {
    pub(crate) fn abort(&self) {
        self.0.abort();
    }

    pub(crate) fn opened(&self) -> bool {
        self.0
            .state
            .compare_exchange(WAITING, RECORDING, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub(crate) fn finished(self, healthy_close: bool) {
        if healthy_close {
            let _ = self.0.state.compare_exchange(
                RECORDING,
                RETURN,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }
}

impl Drop for ReturnGuard {
    fn drop(&mut self) {
        if self.0.state.load(Ordering::Acquire) != RETURN {
            self.0.abort();
        }
    }
}

pub(crate) struct Grant {
    grant: oneshot::Receiver<Arc<MicLease>>,
    pub(crate) device_id: String,
}

impl Grant {
    pub(crate) async fn wait(self) -> Option<Arc<MicLease>> {
        // A slow close must not unexpectedly start recording long after a key press.
        tokio::time::timeout(Duration::from_secs(2), self.grant)
            .await
            .ok()?
            .ok()
    }
}

pub(super) struct Cycle {
    signal: Arc<Signal>,
    grant: Option<oneshot::Sender<Arc<MicLease>>>,
    pub(super) device_id: String,
    accepted_return: bool,
}

impl Cycle {
    fn new(admission: CancelToken, device_id: String) -> (Self, Grant, ReturnGuard) {
        let signal = Arc::new(Signal {
            state: AtomicU8::new(WAITING),
            admission,
            return_fence: Arc::new(AtomicBool::new(false)),
        });
        let (tx, rx) = oneshot::channel();
        (
            Self {
                signal: signal.clone(),
                grant: Some(tx),
                device_id: device_id.clone(),
                accepted_return: false,
            },
            Grant {
                grant: rx,
                device_id,
            },
            ReturnGuard(signal),
        )
    }

    pub(super) fn grant(&mut self, meeting: &MicLease) -> bool {
        self.signal.state.load(Ordering::Acquire) == WAITING
            && !self.signal.admission.is_cancelled()
            && self.grant.take().is_some_and(|tx| {
                !tx.is_closed()
                    && meeting
                        .lend_exclusively()
                        .is_some_and(|lease| tx.send(Arc::new(lease)).is_ok())
            })
    }

    pub(super) fn returned(&self) -> bool {
        self.signal.state.load(Ordering::Acquire) == RETURN
    }

    pub(super) fn fence(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.signal.return_fence)
    }

    pub(super) fn accept_return(&mut self) {
        self.accepted_return = true;
    }

    pub(super) fn aborted(&self) -> bool {
        self.signal.state.load(Ordering::Acquire) == ABORT
    }

    pub(super) fn abort(&self) {
        self.signal.abort();
    }
}

impl Drop for Cycle {
    fn drop(&mut self) {
        if !self.accepted_return {
            self.abort();
        }
    }
}

impl Meetings {
    /// Explicit local consent belongs to this live recording only. Turning it off withdraws
    /// a pending open or automatic return; an already-active dictation can finish normally.
    pub fn set_dictation_handoff(&self, id: &str, epoch: u64, enabled: bool) -> bool {
        let mut inner = self.lock();
        if !inner.enabled
            || inner.machine.state() != State::Recording
            || (enabled
                && Source::ALL
                    .iter()
                    .any(|s| inner.machine.source_state(*s) != meetings::SourceState::Ready))
        {
            return false;
        }
        let Some(s) = inner.session.as_mut().filter(|s| s.id == id) else {
            return false;
        };
        if s.mic_control.handoff_epoch != epoch || s.mic_control.handoff_enabled == enabled {
            return false;
        }
        if enabled && (s.pause.mode != PauseMode::Live || s.mic_control.mode != MicMode::Recording)
        {
            return false;
        }
        s.mic_control.handoff_epoch = epoch.wrapping_add(1);
        s.mic_control.handoff_enabled = enabled;
        if !enabled && let Some(cycle) = &s.mic_control.handoff {
            cycle.abort();
        }
        drop(inner);
        self.notify();
        true
    }

    pub(crate) fn begin_dictation_handoff(
        &self,
        admission: CancelToken,
    ) -> Option<(Grant, ReturnGuard)> {
        let mut inner = self.lock();
        if !inner.enabled
            || inner.machine.state() != State::Recording
            || Source::ALL
                .iter()
                .any(|s| inner.machine.source_state(*s) != meetings::SourceState::Ready)
        {
            return None;
        }
        let s = inner.session.as_mut()?;
        let mic = s.mic.as_ref()?;
        if !s.mic_control.handoff_enabled
            || s.mic_control.handoff.is_some()
            || !s.mic_control_ready()
            || !s.manifest.has_pair_capacity()
            || mic.lost()
            || mic.stalled(s.mic_control.started_at.elapsed())
            || !s.mac_healthy()
        {
            return None;
        }
        let id = mic.device_id.as_ref().filter(|id| !id.is_empty())?.clone();
        let (cycle, grant, guard) = Cycle::new(admission, id);
        if !s.start_mic_close() {
            return None;
        }
        s.mic_control.handoff = Some(cycle);
        inner.levels[0] = 0.0;
        drop(inner);
        self.notify();
        Some((grant, guard))
    }
}
