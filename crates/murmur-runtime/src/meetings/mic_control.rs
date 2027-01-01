//! Per-meeting microphone operations. Only an acknowledged close and durable
//! checkpoint may publish Muted; an explicitly admitted reopened segment may
//! publish Recording. The Mac playback handle is independent.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use murmur_core::meetings::{ErrorCode, Source, Warning, ms_at_frame};

use crate::adapters::audio::{MeetingMic, MeetingMicStop};
use crate::adapters::track::TrackStats;
use crate::meeting_scratch::{Manifest, TrackInfo};

/// A close has two bounded waits (owner and track); leave additional queue
/// slack. A timeout is a failure, never a successful mute or reopen.
pub(super) const MIC_JOB_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicMode {
    Recording,
    Muting,
    Muted,
    Resuming,
}

pub(super) struct MicControl {
    pub(super) mode: MicMode,
    /// Until the first durable prefix after an automatic return. Losing just this
    /// input must not tear down the still-healthy call audio.
    pub(super) automatic_warmup: bool,
    pub(super) handoff_enabled: bool,
    pub(super) handoff_epoch: u64,
    pub(super) handoff: Option<super::handoff::Cycle>,
    pub(super) index: u16,
    pub(super) device: Option<String>,
    pub(super) started_at: Instant,
    pub(super) preview_blocked: bool,
    pub(super) job: Option<MicJob>,
}

impl MicControl {
    pub(super) fn new(device: Option<String>) -> Self {
        Self {
            mode: MicMode::Recording,
            automatic_warmup: false,
            handoff_enabled: false,
            handoff_epoch: 0,
            handoff: None,
            index: 0,
            device,
            started_at: Instant::now(),
            preview_blocked: false,
            job: None,
        }
    }

    pub(super) fn cancel_pending(&self) {
        if let Some(cycle) = &self.handoff {
            cycle.abort();
        }
        if let Some(MicJob::Opening { fence, .. }) = &self.job {
            fence.store(true, Ordering::Release);
        }
    }
}

impl Default for MicControl {
    fn default() -> Self {
        Self::new(None)
    }
}

pub(super) enum MicJob {
    Closing {
        started: Instant,
        result: mpsc::Receiver<MeetingMicStop>,
    },
    Opening {
        started: Instant,
        fence: Arc<AtomicBool>,
        result: mpsc::Receiver<Result<MeetingMic, ErrorCode>>,
    },
}

pub(super) enum MicResult {
    Closed(MeetingMicStop),
    Opened(Result<MeetingMic, ErrorCode>),
}

impl MicJob {
    pub(super) fn poll(&self) -> Result<Option<MicResult>, ErrorCode> {
        let (started, result) = match self {
            Self::Closing { started, result } => {
                (*started, result.try_recv().map(MicResult::Closed))
            }
            Self::Opening {
                started, result, ..
            } => (*started, result.try_recv().map(MicResult::Opened)),
        };
        match result {
            Ok(result) => Ok(Some(result)),
            Err(mpsc::TryRecvError::Empty) if started.elapsed() < MIC_JOB_TIMEOUT => Ok(None),
            Err(_) => Err(ErrorCode::SourceLost),
        }
    }

    /// Stop owns the pending operation when the session is removed. Never wait
    /// for an unbounded hardware operation and never allow a late open to arm.
    pub(super) fn finish(self) -> Result<MicResult, ErrorCode> {
        match self {
            Self::Closing { result, .. } => result
                .recv_timeout(MIC_JOB_TIMEOUT)
                .map(MicResult::Closed)
                .map_err(|_| ErrorCode::SourceLost),
            Self::Opening { fence, result, .. } => {
                fence.store(true, Ordering::Release);
                result
                    .recv_timeout(MIC_JOB_TIMEOUT)
                    .map(MicResult::Opened)
                    .map_err(|_| ErrorCode::SourceLost)
            }
        }
    }
}

pub(super) fn track_info(source: Source, stats: TrackStats) -> TrackInfo {
    TrackInfo {
        source,
        frames: stats.frames,
        trim_frames: 0,
        first_host_ns: stats.first_host_ns,
        last_host_ns: stats.last_host_ns,
        drift_ms: stats.drift_ms,
        gaps: stats.gaps,
    }
}

/// Segment zero is finalized only once. Preserve its established first callback
/// if the owner could not return a usable clock. Later indexed segments use
/// their own host-relative offsets and never overwrite the first source file.
pub(super) fn record_mic_stop(
    manifest: &mut Manifest,
    index: u16,
    sealed: MeetingMicStop,
) -> Result<(), ErrorCode> {
    let bad = !sealed.closed || sealed.stats.error.is_some();
    let duration_ms = sealed.stats.duration_ms();
    let track = track_info(Source::Microphone, sealed.stats);
    if index == 0 {
        let mut track = track;
        if track.first_host_ns == 0 {
            track.first_host_ns = manifest.track(Source::Microphone).first_host_ns;
        }
        manifest.set_track(track);
        manifest.align();
        let mut track = manifest.track(Source::Microphone);
        trim_gaps(&mut track);
        manifest.set_track(track);
        manifest.finalize_initial_count(Source::Microphone);
    } else if track.frames > 0 {
        if !manifest.checkpoint_mic_segment(index, track) {
            return Err(ErrorCode::Storage);
        }
    } else if manifest
        .segments(Source::Microphone)
        .any(|segment| segment.index == index && segment.track.frames > 0)
    {
        return Err(ErrorCode::SourceLost);
    }
    if bad {
        let at_ms = if index == 0 {
            duration_ms
        } else {
            ms_at_frame(manifest.duration_frames())
        };
        if !manifest.warnings.iter().any(|warning| {
            matches!(
                warning,
                Warning::SourceLost {
                    source: Source::Microphone,
                    ..
                }
            )
        }) {
            manifest.warnings.push(Warning::SourceLost {
                source: Source::Microphone,
                at_ms,
            });
        }
        return Err(ErrorCode::SourceLost);
    }
    Ok(())
}

pub(super) fn trim_gaps(track: &mut TrackInfo) {
    let trim = track.trim_frames;
    let usable = track.usable_frames();
    track.gaps.retain_mut(|(from, to)| {
        *from = from.saturating_sub(trim);
        *to = to.saturating_sub(trim).min(usable);
        *to > *from
    });
}
