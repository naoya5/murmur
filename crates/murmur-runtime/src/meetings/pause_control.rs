//! All-source capture transitions remain separate from mic-only mute.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use super::mic_control::{track_info, trim_gaps};
use crate::adapters::audio::{MeetingMic, MeetingMicStop};
use crate::adapters::system_audio::{SystemAudio, SystemAudioStop};
use crate::meeting_scratch::Manifest;
use murmur_core::meetings::{ErrorCode, Source, Warning};

pub(super) const PAIR_TIMEOUT: Duration = Duration::from_secs(40);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PauseMode {
    #[default]
    Live,
    Pausing,
    Paused,
    Resuming,
}

#[derive(Default)]
pub(super) struct PauseControl {
    pub mode: PauseMode,
    pub mac_index: u16,
    pub epoch: u64,
    pub job: Option<PairJob>,
    pub opened_at: Option<Instant>,
}

impl PauseControl {
    pub fn cancel(&self) {
        if let Some(PairJob::Opening {
            mic_fence,
            mac_fence,
            ..
        }) = &self.job
        {
            mic_fence.store(true, Ordering::Release);
            mac_fence.store(true, Ordering::Release);
        }
    }
}

pub(super) enum PairJob {
    Closing {
        started: Instant,
        result: mpsc::Receiver<(MeetingMicStop, SystemAudioStop)>,
    },
    Opening {
        started: Instant,
        mic_fence: Arc<AtomicBool>,
        mac_fence: Arc<AtomicBool>,
        result: mpsc::Receiver<Result<(MeetingMic, SystemAudio), ErrorCode>>,
    },
}

pub(super) enum PairResult {
    Closed(MeetingMicStop, SystemAudioStop),
    Opened(Result<(MeetingMic, SystemAudio), ErrorCode>),
}

impl PairJob {
    pub fn poll(&self) -> Result<Option<PairResult>, ErrorCode> {
        let (started, result) = match self {
            Self::Closing { started, result } => (
                *started,
                result
                    .try_recv()
                    .map(|(mic, mac)| PairResult::Closed(mic, mac)),
            ),
            Self::Opening {
                started, result, ..
            } => (*started, result.try_recv().map(PairResult::Opened)),
        };
        match result {
            Ok(r) => Ok(Some(r)),
            Err(mpsc::TryRecvError::Empty) if started.elapsed() < PAIR_TIMEOUT => Ok(None),
            Err(_) => Err(ErrorCode::SourceLost),
        }
    }

    pub fn finish(self) -> Result<PairResult, ErrorCode> {
        match self {
            Self::Closing { result, .. } => result
                .recv_timeout(PAIR_TIMEOUT)
                .map(|(mic, mac)| PairResult::Closed(mic, mac))
                .map_err(|_| ErrorCode::SourceLost),
            Self::Opening {
                mic_fence,
                mac_fence,
                result,
                ..
            } => {
                mic_fence.store(true, Ordering::Release);
                mac_fence.store(true, Ordering::Release);
                result
                    .recv_timeout(PAIR_TIMEOUT)
                    .map(PairResult::Opened)
                    .map_err(|_| ErrorCode::SourceLost)
            }
        }
    }
}

pub(super) fn record_mac_stop(
    manifest: &mut Manifest,
    index: u16,
    sealed: SystemAudioStop,
) -> Result<(), ErrorCode> {
    let bad = !sealed.closed || sealed.stats.error.is_some();
    let duration_ms = sealed.stats.duration_ms();
    let mut track = track_info(Source::MacAudio, sealed.stats);
    if index == 0 {
        if track.first_host_ns == 0 {
            track.first_host_ns = manifest.track(Source::MacAudio).first_host_ns;
        }
        manifest.set_track(track);
        manifest.align();
        let mut track = manifest.track(Source::MacAudio);
        trim_gaps(&mut track);
        manifest.set_track(track);
        manifest.finalize_initial_count(Source::MacAudio);
    } else if track.frames > 0 {
        if !manifest.checkpoint_segment(index, track) {
            return Err(ErrorCode::Storage);
        }
    } else if manifest
        .segments(Source::MacAudio)
        .any(|segment| segment.index == index && segment.track.frames > 0)
    {
        return Err(ErrorCode::SourceLost);
    }
    if bad {
        if !manifest.warnings.iter().any(|w| {
            matches!(
                w,
                Warning::SourceLost {
                    source: Source::MacAudio,
                    ..
                }
            )
        }) {
            manifest.warnings.push(Warning::SourceLost {
                source: Source::MacAudio,
                at_ms: if index == 0 {
                    duration_ms
                } else {
                    murmur_core::meetings::ms_at_frame(manifest.duration_frames())
                },
            });
        }
        return Err(ErrorCode::SourceLost);
    }
    Ok(())
}
