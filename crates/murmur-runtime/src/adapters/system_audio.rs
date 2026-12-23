//! Adapter: Mac playback through public Core Audio process taps.
//!
//! What: every sound the Mac plays, as one 16 kHz mono track, with
//! the same bounded transport as the microphone (`adapters/track.rs`). This is the only file that
//! uses the tap API; no CPAL here.
//!
//! Why: a meeting needs the other side of the call, and Murmur must capture it without a bot, a
//! browser integration, a virtual driver or a private TCC API. The public route is a global tap
//! (`AudioHardwareCreateProcessTap` + a private aggregate device) that is device independent, so
//! changing the output device (built-in to Bluetooth) does not change what is captured.
//!
//! CPAL 0.18.2's loopback was not enough for this scope: `cpal/src/host/coreaudio/macos/loopback.rs`
//! builds its tap with `initWithProcesses:andDeviceUID:withStream:` on the one output device's UID,
//! sets `exclusive(true)` over an empty process list, and offers no way to reach the tap format,
//! the aggregate's lifetime or its stream status. That is device specific and expresses an
//! exclusive filter over an empty set. Here the tap is a stereo global mixdown that excludes
//! nothing, the aggregate is private, and the IOProc reads the format the tap reports.
//!
//! Where: the session coordinator (`crates/murmur-runtime/src/meetings.rs`) opens one of these
//! while recording; the microphone is `adapters/audio.rs`. Permission is checked in
//! `platform/macos.rs` right before the tap is made (G8).
//!
//! Order of ownership, unwound in reverse on stop: tap description -> process tap -> private
//! aggregate device -> IOProc -> `AudioDeviceStart`; stop stops the device, destroys the IOProc,
//! destroys the aggregate, destroys the tap, and only then seals the track.
//!
//! The tap is only as good as its authorization, and a denied tap reads as a quiet room rather
//! than as an error. Two things are therefore not negotiable: the bundle carries
//! `NSAudioCaptureUsageDescription` (without it `tccd` refuses `kTCCServiceAudioCapture` for the
//! responsible process, and the aggregate delivers zeros), and this adapter never guesses that
//! silence means permission. Measured on macOS 26.5.2 arm64, inside an ad-hoc-signed bundle with
//! that key, playing `tests/fixtures/en.wav` through the default output: 39 424 frames (2.46 s) at
//! 16 kHz, peak 20 313, drift 11 ms. The same binary run outside a bundle gets 0-valued buffers.

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

mod probe;

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceStart, AudioDeviceStop,
    AudioHardwareCreateAggregateDevice, AudioHardwareCreateProcessTap,
    AudioHardwareDestroyAggregateDevice, AudioHardwareDestroyProcessTap,
    AudioObjectGetPropertyData, AudioObjectID, AudioObjectPropertyAddress,
    AudioObjectSetPropertyData, CATapDescription, CATapMuteBehavior,
    kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceIsStackedKey,
    kAudioAggregateDeviceNameKey, kAudioAggregateDeviceTapAutoStartKey,
    kAudioAggregateDeviceTapListKey, kAudioAggregateDeviceUIDKey, kAudioDevicePropertyStreamFormat,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioSubTapDriftCompensationKey, kAudioSubTapUIDKey,
    kAudioTapPropertyFormat, kAudioTapPropertyUID,
};
use objc2_core_audio_types::{
    AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp, AudioTimeStampFlags,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatFlagIsPacked,
    kAudioFormatLinearPCM,
};
use objc2_core_foundation::{
    CFArray, CFDictionary, CFMutableDictionary, CFRetained, CFString, kCFAllocatorDefault,
    kCFTypeArrayCallBacks, kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks,
};
use objc2_foundation::{NSArray, NSNumber, NSString, NSUUID};

use crate::adapters::track::{Producer, Track, TrackEvent, TrackStats, host_now_ns};

/// Longest a stop may wait for the converter to seal the track.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// A HAL call can block independently of the converter. A timeout is not an ACK.
const HAL_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
static TAP_BUSY: AtomicBool = AtomicBool::new(false);

/// A failed or timed-out teardown may still own I/O. No second tap in this
/// process until the first is acknowledged closed; failure quarantines it.
struct TapReservation<'a> {
    busy: &'a AtomicBool,
    release: bool,
}
impl<'a> TapReservation<'a> {
    fn acquire(busy: &'a AtomicBool) -> Option<Self> {
        busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self {
                busy,
                release: true,
            })
    }

    fn quarantine(&mut self) {
        self.release = false;
    }
}
impl Drop for TapReservation<'_> {
    fn drop(&mut self) {
        if self.release {
            self.busy.store(false, Ordering::Release);
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SystemAudioError {
    /// macOS is older than 15, or the tap symbols are unavailable: Meetings cannot capture
    /// playback here.
    #[error("system audio capture is not available on this macOS")]
    Unsupported,
    /// The tap could not be created, usually because the system audio recording permission was
    /// refused.
    #[error("the system audio tap could not be created")]
    Denied,
    #[error("the private aggregate device could not be created")]
    Aggregate,
    /// A property read or write failed (`kAudioHardwareIllegalOperationError` included).
    #[error("the tap format is unusable")]
    Format,
    #[error("the device did not start")]
    Start,
    #[error("a previous system audio tap has not closed")]
    Busy,
    #[error("system audio capture was cancelled")]
    Cancelled,
    #[error("the track file could not be created: {0}")]
    Io(String),
}

/// One open playback capture. Dropping it fences and closes it; the coordinator reads
/// the separate physical close acknowledgement and PCM seal result.
pub struct SystemAudio {
    #[cfg(test)]
    synthetic_closed: Option<bool>,
    hardware: Option<Hardware>,
    track: Option<Track>,
    rate: u32,
    channels: usize,
    gate: Arc<CaptureGate>,
}

pub(crate) struct SystemAudioStop {
    pub(crate) stats: TrackStats,
    pub(crate) closed: bool,
}

struct Hardware {
    aggregate: AudioObjectID,
    tap: AudioObjectID,
    io_proc: objc2_core_audio::AudioDeviceIOProcID,
    client: *mut ClientData,
    start_attempted: bool,
    /// The create call was made but returned no usable IOProc ID. No API proof
    /// exists that a callback registered by that failed call is gone.
    proc_uncertain: bool,
    reservation: TapReservation<'static>,
    gate: Arc<CaptureGate>,
}

/// SAFETY: HAL receives the stable Box pointer. Only acknowledged Stop
/// (if started) and IOProc destruction authorize reclamation; the worker is
/// the exclusive owner.
unsafe impl Send for Hardware {}

struct CaptureGate {
    checking: AtomicBool,
    heard_probe: AtomicBool,
    recording: AtomicBool,
    stopped: AtomicBool,
    opening_cancelled: Arc<AtomicBool>,
}

impl CaptureGate {
    fn new(opening_cancelled: Arc<AtomicBool>) -> Self {
        Self {
            checking: AtomicBool::new(false),
            heard_probe: AtomicBool::new(false),
            recording: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            opening_cancelled,
        }
    }

    fn fenced(&self) -> bool {
        self.stopped.load(Ordering::Acquire) || self.opening_cancelled.load(Ordering::Acquire)
    }

    fn fence(&self) {
        self.stopped.store(true, Ordering::Release);
    }
}

/// Keep I/O-stop and destruction results distinct: a converter seal is not
/// physical closure, and a failed IOProc destruction cannot free client data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseStep {
    Stop,
    DestroyProc,
    DestroyAggregate,
    DestroyTap,
}

fn ack_steps(
    started: bool,
    has_proc: bool,
    mut call: impl FnMut(CloseStep) -> i32,
) -> (bool, bool) {
    let stopped = !started || call(CloseStep::Stop) == 0;
    let proc_destroyed = !has_proc || call(CloseStep::DestroyProc) == 0;
    let callback_quiesced = stopped && proc_destroyed;
    let mut ack = callback_quiesced;
    ack &= call(CloseStep::DestroyAggregate) == 0;
    ack &= call(CloseStep::DestroyTap) == 0;
    (ack, callback_quiesced)
}

impl Hardware {
    fn close(self) -> bool {
        self.close_with(|hardware, step| {
            // SAFETY: these ids belong to this sole owner; the callback
            // context remains allocated until DestroyProc succeeds.
            unsafe {
                match step {
                    CloseStep::Stop => AudioDeviceStop(hardware.aggregate, hardware.io_proc),
                    CloseStep::DestroyProc => {
                        AudioDeviceDestroyIOProcID(hardware.aggregate, hardware.io_proc)
                    }
                    CloseStep::DestroyAggregate => {
                        AudioHardwareDestroyAggregateDevice(hardware.aggregate)
                    }
                    CloseStep::DestroyTap => AudioHardwareDestroyProcessTap(hardware.tap),
                }
            }
        })
    }

    fn close_with(mut self, mut call: impl FnMut(&Self, CloseStep) -> i32) -> bool {
        self.gate.fence();
        self.reservation.quarantine();
        let (ack, callback_quiesced) =
            ack_steps(self.start_attempted, self.io_proc.is_some(), |step| {
                let status = call(&self, step);
                if status != 0 {
                    tracing::warn!(?step, status, "system audio teardown not acknowledged");
                }
                status
            });
        if callback_quiesced && !self.proc_uncertain && !self.client.is_null() {
            // SAFETY: I/O stop and IOProc destruction both acknowledged (or
            // not acquired). On failure intentionally quarantine the one fenced
            // Box, rather than allow a late callback to use freed memory.
            unsafe { drop(Box::from_raw(self.client)) };
        }
        let acknowledged = ack && !self.proc_uncertain;
        self.reservation.release = acknowledged;
        acknowledged
    }
}

/// RUNNING/uncertain resource cleanup is detached from the coordinator's
/// bounded wait. If spawning fails, the reservation stays quarantined and
/// the fenced raw client pointer is intentionally not reclaimed.
fn wait_for_close(close: impl FnOnce() -> bool + Send + 'static, timeout: Duration) -> bool {
    let (tx, rx) = mpsc::channel();
    if std::thread::Builder::new()
        .name("murmur-system-audio-close".into())
        .spawn(move || {
            let _ = tx.send(close());
        })
        .is_err()
    {
        return false;
    }
    rx.recv_timeout(timeout).unwrap_or(false)
}

/// What the IOProc reads. Owned by the box the IOProc points at; reclaimed after the IOProc is
/// destroyed.
struct ClientData {
    producer: Producer,
    channels: usize,
    gate: Arc<CaptureGate>,
    detector: probe::Detector,
    /// Mach ticks to nanoseconds, read once: the callback cannot ask the kernel.
    numer: u64,
    denom: u64,
}

impl SystemAudio {
    pub(crate) fn enable_checkpoint(&self) {
        if let Some(track) = &self.track {
            track.enable_checkpoint();
        }
    }
    pub(crate) fn checkpoint(&self) -> Option<TrackStats> {
        self.track.as_ref().and_then(Track::checkpoint)
    }

    pub(crate) fn first_host_ns(&self) -> u64 {
        self.track.as_ref().map_or(0, |track| track.first_host_ns())
    }

    pub(crate) fn level(&self) -> f32 {
        self.track.as_ref().map_or(0.0, |track| track.level())
    }

    pub(crate) fn stop_input(&self) {
        self.gate.fence();
        if let Some(track) = &self.track {
            track.stop_input();
        }
    }

    pub(crate) fn stalled(&self, elapsed: Duration) -> bool {
        self.track
            .as_ref()
            .is_none_or(|track| track.stalled(elapsed))
    }

    /// Starts the device in check-only mode. It does not save any audio until armed.
    pub fn open(path: PathBuf) -> Result<SystemAudio, SystemAudioError> {
        Self::open_fenced(path, Arc::new(AtomicBool::new(false)))
    }

    pub(crate) fn open_fenced(
        path: PathBuf,
        cancelled: Arc<AtomicBool>,
    ) -> Result<SystemAudio, SystemAudioError> {
        let mut reservation = TapReservation::acquire(&TAP_BUSY).ok_or(SystemAudioError::Busy)?;
        let gate = Arc::new(CaptureGate::new(cancelled));
        let (numer, denom) = mach_timebase();
        let bytes_per_frame = 4_u32;
        if gate.fenced() {
            return Err(SystemAudioError::Cancelled);
        }
        let (tap, tap_uid, rate, channels) = unsafe { create_tap(&mut reservation)? };
        if gate.fenced() {
            destroy_open_tap(tap, &mut reservation);
            return Err(SystemAudioError::Cancelled);
        }
        let (aggregate, rate, channels) = match unsafe {
            create_aggregate(&tap_uid, rate, channels, bytes_per_frame, &mut reservation)
        } {
            Ok(aggregate) => aggregate,
            Err(error) => {
                destroy_open_tap(tap, &mut reservation);
                return Err(error);
            }
        };
        reservation.quarantine();
        let mut hardware = Hardware {
            tap,
            aggregate,
            io_proc: None,
            client: std::ptr::null_mut(),
            start_attempted: false,
            proc_uncertain: false,
            reservation,
            gate: Arc::clone(&gate),
        };
        if gate.fenced() {
            let _ = hardware.close();
            return Err(SystemAudioError::Cancelled);
        }
        let (producer, track) = match Track::open(
            path,
            rate,
            channels,
            Box::new(|event: TrackEvent| {
                if matches!(event, TrackEvent::Lost) {
                    tracing::warn!("system audio reported a stream error");
                }
            }),
        ) {
            Ok(pair) => pair,
            Err(error) => {
                let _ = hardware.close();
                return Err(SystemAudioError::Io(error.to_string()));
            }
        };
        if gate.fenced() {
            let _ = hardware.close();
            return Err(SystemAudioError::Cancelled);
        }
        hardware.client = Box::into_raw(Box::new(ClientData {
            producer,
            channels,
            gate: Arc::clone(&gate),
            detector: probe::Detector::new(rate, channels),
            numer,
            denom,
        }));
        let status = unsafe {
            AudioDeviceCreateIOProcID(
                aggregate,
                Some(io_proc_callback),
                hardware.client.cast(),
                NonNull::from(&mut hardware.io_proc),
            )
        };
        if status != 0 || hardware.io_proc.is_none() {
            hardware.proc_uncertain = hardware.io_proc.is_none();
            let _ = hardware.close();
            return Err(SystemAudioError::Start);
        }
        if gate.fenced() {
            let _ = hardware.close();
            return Err(SystemAudioError::Cancelled);
        }
        // A failed Start call is not proof it performed no partial work.
        // Require a Stop acknowledgement even in that failure path.
        hardware.start_attempted = true;
        let status = unsafe { AudioDeviceStart(aggregate, hardware.io_proc) };
        if status != 0 {
            let _ = hardware.close();
            return Err(SystemAudioError::Start);
        }
        if gate.fenced() {
            let _ = hardware.close();
            return Err(SystemAudioError::Cancelled);
        }
        tracing::info!(rate, channels, "system audio capture started");
        Ok(SystemAudio {
            #[cfg(test)]
            synthetic_closed: None,
            hardware: Some(hardware),
            track: Some(track),
            rate,
            channels,
            gate,
        })
    }

    /// Plays the known output and checks that the same tap sees it. This is not a TCC query.
    pub fn verify_output(&self, tone_path: &std::path::Path, cancelled: impl Fn() -> bool) -> bool {
        if self.gate.fenced() {
            return false;
        }
        self.gate.checking.store(true, Ordering::Release);
        let verified = probe::verify(tone_path, &self.gate.heard_probe, || {
            self.gate.fenced() || cancelled()
        });
        self.gate.checking.store(false, Ordering::Release);
        verified
    }

    /// Start writing only after the signal was heard and its playback has drained.
    pub fn arm(&self) {
        if !self.gate.fenced() {
            self.gate.recording.store(true, Ordering::Release);
        }
    }

    /// The rate the tap runs at before downsampling (diagnostics).
    pub fn source_rate(&self) -> u32 {
        self.rate
    }

    /// The tap's channel count before the downmix.
    pub fn source_channels(&self) -> usize {
        self.channels
    }

    /// Stops the device and unwinds ownership in reverse, then seals the track. Idempotent: a
    /// second call returns an empty result.
    pub fn stop(self) -> TrackStats {
        self.stop_with_ack().stats
    }

    pub(crate) fn stop_with_ack(mut self) -> SystemAudioStop {
        self.stop_inner()
    }

    fn stop_inner(&mut self) -> SystemAudioStop {
        self.stop_input();
        let Some(track) = self.track.take() else {
            return SystemAudioStop {
                stats: TrackStats::empty(),
                closed: self.hardware.is_none(),
            };
        };
        let closed = self
            .hardware
            .take()
            .is_some_and(|hardware| wait_for_close(move || hardware.close(), HAL_CLOSE_TIMEOUT));
        #[cfg(test)]
        let closed = self.synthetic_closed.unwrap_or(closed);
        let mut stats = track.stop(STOP_TIMEOUT);
        if !closed {
            tracing::warn!("system audio close was not acknowledged");
            if stats.error.is_none() {
                stats.error = Some("system audio close was not acknowledged".to_owned());
            }
        }
        SystemAudioStop { stats, closed }
    }
}

impl Drop for SystemAudio {
    fn drop(&mut self) {
        if self.track.is_some() {
            let _ = self.stop_inner();
        }
    }
}

#[cfg(test)]
pub(crate) struct SyntheticSystemInput {
    producer: Producer,
    gate: Arc<CaptureGate>,
}
#[cfg(test)]
impl SyntheticSystemInput {
    pub(crate) fn push(&mut self, data: &[f32], at: u64) {
        if !self.gate.fenced() && self.gate.recording.load(Ordering::Acquire) {
            self.producer.push(data, at);
        }
    }
}
#[cfg(test)]
pub(crate) fn synthetic_system_audio(
    path: PathBuf,
    fence: Arc<AtomicBool>,
    armed: bool,
    closed: bool,
) -> (SystemAudio, SyntheticSystemInput) {
    let (producer, track) =
        Track::open(path, 16_000, 1, Box::new(|_| {})).expect("synthetic system track");
    let gate = Arc::new(CaptureGate::new(fence));
    gate.recording.store(armed, Ordering::Release);
    (
        SystemAudio {
            synthetic_closed: Some(closed),
            hardware: None,
            track: Some(track),
            rate: 16_000,
            channels: 1,
            gate: Arc::clone(&gate),
        },
        SyntheticSystemInput { producer, gate },
    )
}
/// Mach ticks to nanoseconds. A failure (which the API does not document) leaves 1:1, and the
/// timestamps stay monotonic even if they are in the wrong unit.
#[allow(deprecated)] // `mach_timebase_info` has no safe wrapper in the dependency set.
fn mach_timebase() -> (u64, u64) {
    let mut info = libc::mach_timebase_info { numer: 1, denom: 1 };
    // SAFETY: `mach_timebase_info` only writes the two fields of a valid `mach_timebase_info`.
    let status = unsafe { libc::mach_timebase_info(&mut info) };
    if status != 0 || info.numer == 0 || info.denom == 0 {
        return (1, 1);
    }
    (u64::from(info.numer), u64::from(info.denom))
}

/// Builds the tap. Returns its object id, the UID the aggregate must name, the tap's sample rate
/// and its channel count.
unsafe fn create_tap(
    reservation: &mut TapReservation<'_>,
) -> Result<(AudioObjectID, Retained<NSString>, u32, usize), SystemAudioError> {
    // SAFETY: everything below is the documented tap sequence. `CATapDescription` methods only
    // touch the description; the statuses are checked before the ids are used.
    unsafe {
        let processes: Retained<NSArray<NSNumber>> = NSArray::new();
        let description = CATapDescription::initStereoGlobalTapButExcludeProcesses(
            CATapDescription::alloc(),
            &processes,
        );
        description.setName(&NSString::from_str("Murmur meeting"));
        // A UID of our own, so the aggregate names a tap that exists even if the system would
        // generate one. The one the tap reports below is authoritative either way.
        let uuid = NSUUID::new();
        description.setUUID(&uuid);
        // Unmuted: the meeting still plays through the speakers/headphones as it did before.
        description.setMuteBehavior(CATapMuteBehavior::Unmuted);
        description.setPrivate(true);
        // The tap is visible to this process alone: no device shows up in other apps' lists.
        let mut tap: AudioObjectID = 0;
        let status = AudioHardwareCreateProcessTap(Some(&description), &mut tap);
        if status != 0 || tap == 0 {
            if tap != 0 {
                destroy_open_tap(tap, reservation);
            } else if status == 0 {
                reservation.quarantine();
            }
            tracing::warn!(status, "the system audio tap was refused");
            return Err(
                if status == 0x6e6f7065
                /* kAudioHardwareIllegalOperationError */
                {
                    SystemAudioError::Unsupported
                } else {
                    SystemAudioError::Denied
                },
            );
        }
        // The tap reports the format it mixes down to; the aggregate must use the same rate.
        let mut format = AudioStreamBasicDescription {
            mSampleRate: 0.0,
            mFormatID: 0,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            mFramesPerPacket: 0,
            mBytesPerFrame: 0,
            mChannelsPerFrame: 0,
            mBitsPerChannel: 0,
            mReserved: 0,
        };
        let address = AudioObjectPropertyAddress {
            mSelector: kAudioTapPropertyFormat,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain,
        };
        let mut size =
            u32::try_from(std::mem::size_of::<AudioStreamBasicDescription>()).unwrap_or(40);
        let status = AudioObjectGetPropertyData(
            tap,
            NonNull::from(&address),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut format).cast(),
        );
        if status != 0
            || format.mFormatID != kAudioFormatLinearPCM
            || format.mSampleRate <= 0.0
            || format.mChannelsPerFrame == 0
            || format.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0
        {
            tracing::warn!(status, "the tap format is unusable");
            destroy_open_tap(tap, reservation);
            return Err(SystemAudioError::Format);
        }
        let rate = format.mSampleRate.round().max(1.0) as u32;
        let channels = format.mChannelsPerFrame as usize;
        // The UID the tap reports is the one the aggregate's sub-tap list must name. A tap named
        // with anything else is silently absent from the mix, which reads as a quiet track.
        let tap_uid = tap_uid(tap).unwrap_or_else(|| uuid.UUIDString());
        Ok((tap, tap_uid, rate, channels))
    }
}

fn destroy_open_tap(tap: AudioObjectID, reservation: &mut TapReservation<'_>) {
    // SAFETY: the opening worker owns this tap and has not installed an IOProc.
    let status = unsafe { AudioHardwareDestroyProcessTap(tap) };
    if status != 0 {
        reservation.quarantine();
        tracing::warn!(status, "system audio opening cleanup not acknowledged");
    }
}

/// The UID the tap object reports, as an `NSString` the aggregate dictionary can hold.
unsafe fn tap_uid(tap: AudioObjectID) -> Option<Retained<NSString>> {
    // SAFETY: the property is read into a pointer the HAL fills with a +1 CFString, which is
    // adopted by `CFRetained` and released with it.
    unsafe {
        let address = AudioObjectPropertyAddress {
            mSelector: kAudioTapPropertyUID,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain,
        };
        let mut out: *mut c_void = std::ptr::null_mut();
        let mut size = u32::try_from(std::mem::size_of::<*mut c_void>()).unwrap_or(8);
        let status = AudioObjectGetPropertyData(
            tap,
            NonNull::from(&address),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut out).cast(),
        );
        if status != 0 {
            tracing::warn!(status, "the tap did not report its UID");
            return None;
        }
        let pointer = NonNull::new(out.cast::<CFString>())?;
        let retained = CFRetained::from_raw(pointer);
        Some(NSString::from_str(&retained.to_string()))
    }
}

/// Creates the private aggregate device that carries the tap, and asks for a float format it can
/// be read with. Returns its object id.
unsafe fn create_aggregate(
    tap_uid: &NSString,
    rate: u32,
    channels: usize,
    bytes_per_frame: u32,
    reservation: &mut TapReservation<'_>,
) -> Result<(AudioObjectID, u32, usize), SystemAudioError> {
    // SAFETY: the dictionary is built from immortal Core Foundation constants and owned strings;
    // the ids are checked before use.
    unsafe {
        let properties = aggregate_properties(tap_uid).ok_or(SystemAudioError::Aggregate)?;
        let mut aggregate: AudioObjectID = 0;
        let status =
            AudioHardwareCreateAggregateDevice(properties.as_ref(), NonNull::from(&mut aggregate));
        if status != 0 || aggregate == 0 {
            if aggregate != 0 {
                if AudioHardwareDestroyAggregateDevice(aggregate) != 0 {
                    reservation.quarantine();
                }
            } else if status == 0 {
                reservation.quarantine();
            }
            tracing::warn!(status, "the meeting aggregate device was refused");
            return Err(SystemAudioError::Aggregate);
        }
        // Read the aggregate's input format back: the tap dictates the rate, and the read must be
        // interleaved float so a callback never has to allocate.
        let mut format = AudioStreamBasicDescription {
            mSampleRate: f64::from(rate),
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            mBytesPerPacket: bytes_per_frame * u32::try_from(channels).unwrap_or(1),
            mFramesPerPacket: 1,
            mBytesPerFrame: bytes_per_frame * u32::try_from(channels).unwrap_or(1),
            mChannelsPerFrame: u32::try_from(channels).unwrap_or(1),
            mBitsPerChannel: 32,
            mReserved: 0,
        };
        let address = AudioObjectPropertyAddress {
            mSelector: kAudioDevicePropertyStreamFormat,
            mScope: kAudioObjectPropertyScopeInput,
            mElement: kAudioObjectPropertyElementMain,
        };
        let size = u32::try_from(std::mem::size_of::<AudioStreamBasicDescription>()).unwrap_or(40);
        let status = AudioObjectSetPropertyData(
            aggregate,
            NonNull::from(&address),
            0,
            std::ptr::null(),
            size,
            NonNull::from(&mut format).cast(),
        );
        if status != 0 {
            tracing::warn!(status, "the aggregate refused the float format");
        }
        // The HAL can refuse the requested format yet open another (notably 44.1 kHz).
        // Only the delivered stream format is valid for both the probe and the resampler.
        let mut actual_size = size;
        let status = AudioObjectGetPropertyData(
            aggregate,
            NonNull::from(&address),
            0,
            std::ptr::null(),
            NonNull::from(&mut actual_size),
            NonNull::from(&mut format).cast(),
        );
        if status != 0 || actual_size != size || !valid_format(&format) {
            let status = AudioHardwareDestroyAggregateDevice(aggregate);
            if status != 0 {
                reservation.quarantine();
                tracing::warn!(status, "system audio aggregate cleanup not acknowledged");
            }
            return Err(SystemAudioError::Format);
        }
        Ok((
            aggregate,
            format.mSampleRate.round() as u32,
            format.mChannelsPerFrame as usize,
        ))
    }
}

fn valid_format(format: &AudioStreamBasicDescription) -> bool {
    format.mFormatID == kAudioFormatLinearPCM
        && (8_000.0..=384_000.0).contains(&format.mSampleRate)
        && (1..=2).contains(&format.mChannelsPerFrame)
        && format.mFormatFlags & kAudioFormatFlagIsFloat != 0
        && format.mFormatFlags & kAudioFormatFlagIsNonInterleaved == 0
        && format.mBitsPerChannel == 32
        && format.mBytesPerFrame == format.mChannelsPerFrame * 4
}

/// The aggregate device's description: private, named, carrying the tap with drift compensation.
fn aggregate_properties(tap_uid: &NSString) -> Option<CFRetained<CFDictionary>> {
    // SAFETY: CFMutableDictionary and CFArray are built with the standard callbacks and only
    // hold Core Foundation values created here; the casts follow cpal's working sequence.
    unsafe {
        let tap_entry = CFMutableDictionary::new(
            kCFAllocatorDefault,
            2,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )?;
        let uid_key = CFString::from_str(&kAudioSubTapUIDKey.to_string_lossy());
        let drift_key = CFString::from_str(&kAudioSubTapDriftCompensationKey.to_string_lossy());
        CFMutableDictionary::set_value(
            Some(tap_entry.as_ref()),
            &*uid_key as *const _ as *const c_void,
            tap_uid as *const NSString as *const c_void,
        );
        let yes = NSNumber::new_bool(true);
        CFMutableDictionary::set_value(
            Some(tap_entry.as_ref()),
            &*drift_key as *const _ as *const c_void,
            &*yes as *const _ as *const c_void,
        );
        let one = [tap_entry];
        let taps = CFArray::new(
            kCFAllocatorDefault,
            one.as_ptr() as *mut *const c_void,
            isize::try_from(one.len()).unwrap_or(1),
            &kCFTypeArrayCallBacks,
        )?;

        let properties = CFMutableDictionary::new(
            kCFAllocatorDefault,
            5,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )?;
        let name_key = CFString::from_str(&kAudioAggregateDeviceNameKey.to_string_lossy());
        let name = CFString::from_str("Murmur meeting");
        let uid_key = CFString::from_str(&kAudioAggregateDeviceUIDKey.to_string_lossy());
        let uid = CFString::from_str(&format!(
            "io.github.naoya5.murmur.aggregate.{}",
            uuid::Uuid::new_v4()
        ));
        let taps_key = CFString::from_str(&kAudioAggregateDeviceTapListKey.to_string_lossy());
        let private_key = CFString::from_str(&kAudioAggregateDeviceIsPrivateKey.to_string_lossy());
        // A tap-only aggregate: name the sub-taps, let the device start them with itself, and keep
        // it flat, since there is one tap and no sub-devices to stack.
        let auto_start_key =
            CFString::from_str(&kAudioAggregateDeviceTapAutoStartKey.to_string_lossy());
        let stacked_key = CFString::from_str(&kAudioAggregateDeviceIsStackedKey.to_string_lossy());
        let yes = NSNumber::new_bool(true);
        let no = NSNumber::new_bool(false);
        CFMutableDictionary::set_value(
            Some(properties.as_ref()),
            &*name_key as *const _ as *const c_void,
            &*name as *const _ as *const c_void,
        );
        CFMutableDictionary::set_value(
            Some(properties.as_ref()),
            &*uid_key as *const _ as *const c_void,
            &*uid as *const _ as *const c_void,
        );
        CFMutableDictionary::set_value(
            Some(properties.as_ref()),
            &*taps_key as *const _ as *const c_void,
            &*taps as *const _ as *const c_void,
        );
        CFMutableDictionary::set_value(
            Some(properties.as_ref()),
            &*private_key as *const _ as *const c_void,
            &*yes as *const _ as *const c_void,
        );
        CFMutableDictionary::set_value(
            Some(properties.as_ref()),
            &*auto_start_key as *const _ as *const c_void,
            &*yes as *const _ as *const c_void,
        );
        CFMutableDictionary::set_value(
            Some(properties.as_ref()),
            &*stacked_key as *const _ as *const c_void,
            &*no as *const _ as *const c_void,
        );
        Some(CFRetained::cast_unchecked::<CFDictionary>(properties))
    }
}

/// The callback: reads the interleaved float input and pushes it. No allocation, no lock, no I/O.
unsafe extern "C-unwind" fn io_proc_callback(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    input_time: NonNull<AudioTimeStamp>,
    _output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    if client.is_null() {
        return 0;
    }
    // SAFETY: the coordinator owns this box until the IOProc is destroyed, and the HAL calls this
    // function on one thread at a time for a given proc id.
    unsafe {
        let client = &mut *client.cast::<ClientData>();
        if client.gate.fenced() {
            return 0;
        }
        let buffers = &*input.as_ptr();
        if buffers.mNumberBuffers == 0 {
            return 0;
        }
        let buffer = &buffers.mBuffers[0];
        if buffer.mData.is_null() || buffer.mNumberChannels == 0 {
            return 0;
        }
        if buffers.mNumberBuffers != 1
            || buffer.mNumberChannels as usize != client.channels
            || !buffer.mData.cast::<f32>().is_aligned()
            || !(buffer.mDataByteSize as usize).is_multiple_of(client.channels * size_of::<f32>())
        {
            client.producer.set_failed();
            return 0;
        }
        let samples = buffer.mDataByteSize as usize / std::mem::size_of::<f32>();
        let data = std::slice::from_raw_parts(buffer.mData.cast::<f32>(), samples);
        if !client.gate.recording.load(Ordering::Acquire) {
            if client.gate.checking.load(Ordering::Acquire)
                && !client.gate.heard_probe.load(Ordering::Relaxed)
                && client.detector.push(data)
            {
                client.gate.heard_probe.store(true, Ordering::Release);
            }
            return 0;
        }
        let time = &*input_time.as_ptr();
        let host_ns = if time.mFlags.contains(AudioTimeStampFlags::HostTimeValid) {
            mach_to_nanos(time.mHostTime, client.numer, client.denom)
        } else {
            host_now_ns()
        };
        if !client.gate.fenced() {
            client.producer.push(data, host_ns);
        }
    }
    0
}

/// Mach ticks to uptime nanoseconds, without dividing by zero.
fn mach_to_nanos(ticks: u64, numer: u64, denom: u64) -> u64 {
    if denom == 0 {
        return ticks;
    }
    // Split the multiplication so an hour of ticks (about 2.4e14 at 24 MHz) stays in range.
    ticks.saturating_mul(numer).saturating_div(denom.max(1))
}

/// The tap API exists from macOS 14.2; Meetings starts at 15, so this is only a guard for the
/// rest of the app, which keeps its 14.0 floor.
pub fn supported() -> bool {
    crate::platform::macos::meetings_supported()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_ack_requires_every_hal_status_in_order() {
        let order = [
            CloseStep::Stop,
            CloseStep::DestroyProc,
            CloseStep::DestroyAggregate,
            CloseStep::DestroyTap,
        ];
        for failure in [
            None,
            Some(CloseStep::Stop),
            Some(CloseStep::DestroyProc),
            Some(CloseStep::DestroyAggregate),
            Some(CloseStep::DestroyTap),
        ] {
            let mut calls = Vec::new();
            let (ack, callback_safe_to_reclaim) = ack_steps(true, true, |step| {
                calls.push(step);
                if Some(step) == failure { -1 } else { 0 }
            });
            assert_eq!(calls, order);
            assert_eq!(ack, failure.is_none());
            assert_eq!(
                callback_safe_to_reclaim,
                !matches!(failure, Some(CloseStep::Stop | CloseStep::DestroyProc))
            );
        }
        let mut calls = Vec::new();
        assert_eq!(
            ack_steps(false, false, |step| {
                calls.push(step);
                0
            }),
            (true, true)
        );
        assert_eq!(calls, [CloseStep::DestroyAggregate, CloseStep::DestroyTap]);
        let mut calls = Vec::new();
        assert_eq!(
            ack_steps(false, true, |step| {
                calls.push(step);
                0
            }),
            (true, true)
        );
        assert_eq!(
            calls,
            [
                CloseStep::DestroyProc,
                CloseStep::DestroyAggregate,
                CloseStep::DestroyTap
            ]
        );
    }

    #[test]
    fn failed_close_quarantines_resource_and_prevents_second_tap() {
        let busy = AtomicBool::new(false);
        let mut reservation = TapReservation::acquire(&busy).expect("first reservation");
        assert!(TapReservation::acquire(&busy).is_none());
        reservation.quarantine();
        drop(reservation);
        assert!(TapReservation::acquire(&busy).is_none());
        let clean = AtomicBool::new(false);
        drop(TapReservation::acquire(&clean));
        assert!(TapReservation::acquire(&clean).is_some());
    }

    #[test]
    fn timeout_is_not_a_close_ack_and_owner_holds_reservation_until_late_success() {
        static BUSY: AtomicBool = AtomicBool::new(false);
        let mut reservation = TapReservation::acquire(&BUSY).expect("first reservation");
        reservation.quarantine();
        let (release, blocked) = mpsc::channel::<()>();
        let (done, completion) = mpsc::channel::<()>();
        let ack = wait_for_close(
            move || {
                blocked.recv().expect("release the mock HAL");
                reservation.release = true;
                drop(reservation);
                done.send(()).expect("test still waiting");
                true
            },
            Duration::ZERO,
        );
        assert!(!ack);
        assert!(TapReservation::acquire(&BUSY).is_none());
        release.send(()).expect("mock HAL still owns reservation");
        completion
            .recv_timeout(Duration::from_secs(1))
            .expect("late close completes");
        assert!(TapReservation::acquire(&BUSY).is_some());
    }

    #[test]
    fn failed_destroy_keeps_the_real_callback_box_fenced_and_reserved() {
        static BUSY: AtomicBool = AtomicBool::new(false);
        let path =
            std::env::temp_dir().join(format!("murmur-test-tap-{}.pcm", uuid::Uuid::new_v4()));
        let (producer, track) =
            Track::open(path.clone(), 16_000, 1, Box::new(|_| {})).expect("synthetic track");
        let gate = Arc::new(CaptureGate::new(Arc::new(AtomicBool::new(false))));
        gate.recording.store(true, Ordering::Release);
        let client = Box::into_raw(Box::new(ClientData {
            producer,
            channels: 1,
            gate: Arc::clone(&gate),
            detector: probe::Detector::new(16_000, 1),
            numer: 1,
            denom: 1,
        }));
        let hardware = Hardware {
            tap: 1,
            aggregate: 2,
            io_proc: Some(io_proc_callback),
            client,
            start_attempted: true,
            proc_uncertain: false,
            reservation: TapReservation::acquire(&BUSY).expect("fake owner"),
            gate: Arc::clone(&gate),
        };
        assert!(!hardware.close_with(|owner, step| {
            assert!(owner.gate.fenced(), "fence before any HAL call");
            if step == CloseStep::DestroyProc {
                -1
            } else {
                0
            }
        }));
        assert_eq!(Arc::strong_count(&gate), 2, "the callback box is retained");
        assert!(TapReservation::acquire(&BUSY).is_none());
        // SAFETY: the mock owns no real HAL resources; a late mock callback
        // after the failure sees the fence before it can read any buffers.
        unsafe {
            assert_eq!(
                io_proc_callback(
                    2,
                    NonNull::dangling(),
                    NonNull::dangling(),
                    NonNull::dangling(),
                    NonNull::dangling(),
                    NonNull::dangling(),
                    client.cast()
                ),
                0
            );
            // Only the test can reclaim: no real callback was registered.
            drop(Box::from_raw(client));
        }
        assert_eq!(track.stop(STOP_TIMEOUT).frames, 0);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn gate_fences_later_callbacks_without_affecting_independent_source() {
        let mac_cancel = Arc::new(AtomicBool::new(false));
        let mic_cancel = AtomicBool::new(false);
        let gate = CaptureGate::new(Arc::clone(&mac_cancel));
        gate.recording.store(true, Ordering::Release);
        mic_cancel.store(true, Ordering::Release);
        assert!(!gate.fenced());
        mac_cancel.store(true, Ordering::Release);
        assert!(gate.fenced());
        let gate = CaptureGate::new(Arc::new(AtomicBool::new(false)));
        gate.fence();
        assert!(gate.fenced());
    }

    #[test]
    fn the_timebase_conversion_is_monotonic_and_bounded() {
        assert_eq!(mach_to_nanos(1_000, 125, 3), 41_666);
        assert_eq!(mach_to_nanos(0, 125, 3), 0);
        assert_eq!(mach_to_nanos(1_000, 1, 0), 1_000, "no division by zero");
        assert!(mach_to_nanos(u64::MAX, 125, 3) >= mach_to_nanos(u64::MAX / 2, 125, 3));
    }

    #[test]
    fn the_timebase_reads_a_usable_ratio() {
        let (numer, denom) = mach_timebase();
        assert!(numer > 0 && denom > 0);
    }

    /// The real tap, against this Mac's own output: it plays a fixture through `afplay` and reads
    /// the capture back. It needs the Audio Capture permission, so it is opt-in:
    /// `MURMUR_TAP_PROBE=1 cargo test -p murmur-runtime --lib a_real_tap -- --ignored --nocapture`.
    ///
    /// `tccd` attributes the request to the *responsible* process, so a bare `cargo test` run asks
    /// for the permission on behalf of the terminal (which has no `NSAudioCaptureUsageDescription`)
    /// and is refused; the tap then still opens and the buffers read as silence. To see real
    /// audio, run the same test binary inside a throwaway bundle that carries the key:
    /// `cp target/debug/deps/murmur_runtime-<hash> Foo.app/Contents/MacOS/Foo`, an `Info.plist`
    /// with `NSAudioCaptureUsageDescription`, `codesign --force --sign - Foo.app`, then
    /// `open -W Foo.app --args a_real_tap --ignored --nocapture` with `MURMUR_TAP_PROBE=1`.
    #[test]
    #[ignore = "opens a real system audio tap; needs the Audio Capture permission"]
    fn a_real_tap_captures_the_macs_playback() {
        if std::env::var_os("MURMUR_TAP_PROBE").is_none() {
            eprintln!("set MURMUR_TAP_PROBE=1 to run this probe");
            return;
        }
        assert!(supported(), "this macOS can create a tap");
        let dir = std::env::temp_dir().join(format!("murmur-tap-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("the scratch folder is created");
        let path = dir.join("mac_audio.pcm");
        let capture = SystemAudio::open(path.clone()).expect("the tap opens");
        assert!(capture.verify_output(&dir.join("output-check.wav"), || false));
        assert_eq!(std::fs::metadata(&path).expect("track exists").len(), 0);
        capture.arm();
        // The mixer in `tests/fixtures/en.wav`, played through this Mac's default output.
        let playing = std::process::Command::new("afplay")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/en.wav"
            ))
            .spawn()
            .expect("afplay starts");
        std::thread::sleep(Duration::from_millis(1_800));
        let stats = capture.stop();
        let mut playing = playing;
        let _ = playing.wait();
        assert!(stats.first_host_ns > 0, "{stats:?}");
        assert!(stats.frames > 0, "the tap wrote frames: {stats:?}");
        let bytes = std::fs::read(&path).expect("the track file is readable");
        let samples: Vec<i16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair))
            .collect();
        let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        eprintln!(
            "tap probe: {} frames, {:.3} s, peak {peak}, drift {} ms",
            stats.frames,
            stats.frames as f64 / 16_000.0,
            stats.drift_ms
        );
        assert!(
            peak > 1_000,
            "the playback reached the track (peak {peak}); a silent capture means the Audio \
             Capture permission was refused for the responsible process, see this test's doc \
             comment"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
