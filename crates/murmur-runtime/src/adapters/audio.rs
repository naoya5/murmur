//! Adapter: audio.
//!
//! Microphone -> 16 kHz mono f32 PCM, level meter and a crash-safe spool file.
//!
//! Threads per recording:
//! - owner: opens the device and keeps the cpal stream alive (the stream is not `Send`). The cpal callback
//!   only converts the sample format and writes into a pre-allocated lock-free ring buffer.
//! - converter: drains the ring, downmixes, resamples, appends to the PCM buffer and the spool file, and
//!   emits level events at about 30 fps.
//!
//! Debug builds accept the device name `wav:<path>`: the owner thread then feeds that WAV file into the same
//! ring buffer in real time (then silence) instead of opening a microphone.

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig};
use murmur_core::ports::CancelToken;
use murmur_core::settings::BackupMicrophone;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler};
use serde::Serialize;

use crate::app::MicSelectionGeneration;
use crate::mic_lease::MicLease;

/// Output sample rate of every recording (what the speech engine expects).
const TARGET_RATE: u32 = 16_000;
/// Longest time `Recorder::start` may take.
const OPEN_TIMEOUT: Duration = Duration::from_secs(3);
/// Longest time `Recorder::stop` waits for the owner thread to drop the stream.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);
/// Ring buffer length in seconds of source audio. The converter drains every few ms, so this is slack.
const RING_SECONDS: usize = 4;
/// Spool flush interval: a crash loses at most this much audio.
const FLUSH_INTERVAL: Duration = Duration::from_millis(250);
/// Converter poll interval when the ring is empty.
const CONVERTER_POLL: Duration = Duration::from_millis(8);
/// Level events per second.
const LEVEL_RATE: u32 = 30;
/// Resampler input chunk (frames at the source rate).
const RESAMPLE_CHUNK: usize = 1024;
/// Level meter range in dBFS that maps to 0.0..=1.0.
const LEVEL_FLOOR_DB: f32 = -55.0;
const LEVEL_CEIL_DB: f32 = -5.0;

/// Receives the samples appended to the recording, on the converter thread.
pub type PcmTap = Box<dyn Fn(&[f32]) + Send + Sync>;
/// A borrowed tap, as the converter thread holds it.
type TapRef<'a> = Option<&'a (dyn Fn(&[f32]) + Send + Sync)>;

/// A recording-start snapshot plus a read-only check of current settings. The owner
/// rechecks immediately before play and while running; it never substitutes a new pair.
pub(crate) struct PinnedMics {
    pub pair: BackupMicrophone,
    pub generation: MicSelectionGeneration,
}

pub struct AudioConfig {
    pub device: Option<String>,
    pub spool_path: PathBuf,
    /// Called with exactly the 16 kHz samples appended to `CapturedAudio::pcm` (and the spool),
    /// in order, as they are appended; paused audio never reaches it. An offset in the stream of
    /// calls equals the same offset in the final buffer (S1 streaming transcription).
    pub tap: Option<PcmTap>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioEvent {
    /// 0.0..=1.0, about 30 per second.
    Level(f32),
    /// The device failed or went away while recording. Sent once.
    Disconnected,
}

pub struct CapturedAudio {
    pub pcm: Vec<f32>,
    pub spool_path: PathBuf,
    pub duration_ms: u64,
}

impl std::fmt::Debug for CapturedAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapturedAudio")
            .field("samples", &self.pcm.len())
            .field("spool_path", &self.spool_path)
            .field("duration_ms", &self.duration_ms)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct InputDevice {
    pub name: String,
    pub is_default: bool,
    /// None when two devices share this display name or the OS cannot identify it.
    #[serde(skip)]
    pub route_id: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("microphone permission is required")]
    PermissionDenied,
    #[error("no audio input device")]
    NoDevice,
    #[error("opening the audio device timed out")]
    OpenTimeout,
    #[error("audio device error: {0}")]
    Device(String),
    #[error("audio file error: {0}")]
    Io(String),
}

fn device_err(e: &cpal::Error) -> AudioError {
    match e.kind() {
        cpal::ErrorKind::DeviceNotAvailable => AudioError::NoDevice,
        _ => AudioError::Device(e.to_string()),
    }
}

/// State shared between the Recorder handle, the cpal callbacks and the threads.
struct Shared {
    pcm: Mutex<Option<Vec<f32>>>,
    paused: AtomicBool,
    stop_owner: AtomicBool,
    capture_cancel: CancelToken,
    strict_input: AtomicBool,
    stop_converter: AtomicBool,
    /// Set by the stream error callback (or never, for the WAV device).
    failed: AtomicBool,
    pinned: OnceLock<MicSelectionGeneration>,
    pin_checked_ms: AtomicU64,
    using_backup: AtomicBool,
    /// The PCM buffer was taken (`stop`, or a converter timeout): every later append is refused.
    /// Set under the `pcm` lock, so the converter reads it without locking.
    fenced: AtomicBool,
    /// Microseconds from `start` to the first callback; `u64::MAX` until it happens.
    first_callback_us: AtomicU64,
    /// Held only while the converter waits, so that setting `stop_converter` under it wakes the
    /// converter without a lost wake-up (a stop then costs no poll interval).
    converter_wake: Mutex<()>,
    converter_wake_cv: Condvar,
}

impl Shared {
    fn new() -> Shared {
        Shared {
            // 15 s: a typical dictation with no reallocation on the converter thread.
            pcm: Mutex::new(Some(Vec::with_capacity(TARGET_RATE as usize * 15))),
            paused: AtomicBool::new(false),
            stop_owner: AtomicBool::new(false),
            capture_cancel: CancelToken::new(),
            strict_input: AtomicBool::new(false),
            stop_converter: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            pinned: OnceLock::new(),
            pin_checked_ms: AtomicU64::new(0),
            using_backup: AtomicBool::new(false),
            fenced: AtomicBool::new(false),
            first_callback_us: AtomicU64::new(u64::MAX),
            converter_wake: Mutex::new(()),
            converter_wake_cv: Condvar::new(),
        }
    }

    fn owner_stopped(&self) -> bool {
        self.stop_owner.load(Ordering::Acquire) || self.capture_cancel.is_cancelled()
    }

    /// Lock-free and allocation-free: safe to call from the audio callback.
    fn mark_first_callback(&self, start: Instant) {
        if self.first_callback_us.load(Ordering::Relaxed) == u64::MAX {
            let us = start.elapsed().as_micros() as u64;
            self.first_callback_us.store(us, Ordering::Relaxed);
        }
    }
}

/// What the owner thread reports once the source is running.
struct Opened {
    cons: HeapCons<f32>,
    rate: u32,
    channels: usize,
}

/// Handle to a running recording. `Send + Sync`: the cpal stream lives on the owner thread.
pub struct Recorder {
    shared: Arc<Shared>,
    owner: Option<JoinHandle<()>>,
    owner_done: mpsc::Receiver<()>,
    converter_done: mpsc::Receiver<Result<(), AudioError>>,
    spool_path: PathBuf,
}

impl Recorder {
    /// Opens the selected device, or follows the system default only when selected.
    /// Returns within 3 s (`AudioError::OpenTimeout`). Does NOT check permissions (the controller does, G8).
    #[cfg(test)]
    fn start(
        cfg: AudioConfig,
        on_event: Box<dyn Fn(AudioEvent) + Send + Sync>,
    ) -> Result<Recorder, AudioError> {
        Self::start_inner(
            cfg,
            on_event,
            None,
            CancelToken::new(),
            OPEN_TIMEOUT,
            |name, shared, started, open| owner_main(name, None, None, shared, started, open),
        )
    }

    /// Production capture retains the same reservation as the controller until the
    /// physical stream owner exits, even if the caller times out or drops the recorder.
    pub(crate) fn start_with_lease(
        cfg: AudioConfig,
        on_event: Box<dyn Fn(AudioEvent) + Send + Sync>,
        lease: Arc<MicLease>,
        cancel: CancelToken,
        backup: Option<PinnedMics>,
        required_id: Option<String>,
    ) -> Result<Recorder, AudioError> {
        Self::start_inner(
            cfg,
            on_event,
            Some(lease),
            cancel,
            OPEN_TIMEOUT,
            move |name, shared, started, open| {
                // Defend the physical-open boundary even if a caller supplied both.
                let backup = backup.filter(|_| required_id.is_none());
                owner_main(
                    name,
                    backup.as_ref(),
                    required_id.as_deref(),
                    shared,
                    started,
                    open,
                );
            },
        )
    }

    fn start_inner(
        cfg: AudioConfig,
        on_event: Box<dyn Fn(AudioEvent) + Send + Sync>,
        lease: Option<Arc<MicLease>>,
        cancel: CancelToken,
        open_timeout: Duration,
        run_owner: impl FnOnce(
            Option<String>,
            &Arc<Shared>,
            Instant,
            &mpsc::Sender<Result<Opened, AudioError>>,
        ) + Send
        + 'static,
    ) -> Result<Recorder, AudioError> {
        if cancel.is_cancelled() {
            return Err(cancelled_open());
        }
        let started = Instant::now();
        let AudioConfig {
            device,
            spool_path,
            tap,
        } = cfg;
        if let Some(parent) = spool_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| AudioError::Io(e.to_string()))?;
        }
        let spool = File::create(&spool_path).map_err(|e| AudioError::Io(e.to_string()))?;

        let mut shared = Shared::new();
        shared.capture_cancel = cancel;
        let shared = Arc::new(shared);
        let (open_tx, open_rx) = mpsc::channel::<Result<Opened, AudioError>>();
        let (done_tx, done_rx) = mpsc::channel::<()>();

        let owner = {
            let shared = Arc::clone(&shared);
            let device = device.clone();
            thread::Builder::new()
                .name("murmur-audio-owner".into())
                .spawn(move || {
                    if shared.capture_cancel.is_cancelled() {
                        let _ = open_tx.send(Err(cancelled_open()));
                    } else {
                        run_owner(device, &shared, started, &open_tx);
                    }
                    // The CPAL stream is local to owner_main and has been dropped. The
                    // owner, not a controller timeout or converter, releases this share.
                    drop(lease);
                    let _ = done_tx.send(());
                })
                .map_err(|e| AudioError::Device(e.to_string()))?
        };

        let opened = match open_rx.recv_timeout(open_timeout) {
            Ok(Ok(opened)) => opened,
            Ok(Err(e)) => {
                let _ = std::fs::remove_file(&spool_path);
                return Err(e);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // The owner thread may still be inside the OS call. Tell it to quit when it returns.
                shared.stop_owner.store(true, Ordering::Release);
                owner.thread().unpark();
                let _ = std::fs::remove_file(&spool_path);
                return Err(AudioError::OpenTimeout);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = std::fs::remove_file(&spool_path);
                return Err(AudioError::Device("audio thread ended during open".into()));
            }
        };

        let (converter_tx, converter_done) = mpsc::channel();
        let converter = {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name("murmur-audio-converter".into())
                .spawn(move || {
                    let result =
                        converter_main(opened, &shared, spool, on_event.as_ref(), tap.as_deref());
                    let _ = converter_tx.send(result);
                })
        };
        if let Err(error) = converter {
            // The device is already open. Without a converter, the owner still needs
            // an explicit stop request; its lease will be released only when it exits.
            shared.stop_owner.store(true, Ordering::Release);
            owner.thread().unpark();
            let _ = std::fs::remove_file(&spool_path);
            return Err(AudioError::Device(error.to_string()));
        }

        Ok(Recorder {
            shared,
            owner: Some(owner),
            owner_done: done_rx,
            converter_done,
            spool_path,
        })
    }

    pub(crate) fn using_backup(&self) -> bool {
        self.shared.using_backup.load(Ordering::Acquire)
    }

    /// Paused audio is dropped (not in the PCM, not in the spool). The stream stays open.
    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Release);
    }

    /// Microseconds from `start` to the first audio callback, once it happened.
    pub fn first_callback_micros(&self) -> Option<u64> {
        match self.shared.first_callback_us.load(Ordering::Relaxed) {
            u64::MAX => None,
            us => Some(us),
        }
    }

    /// Closes the stream and flushes the spool. Returns what was captured, also after a disconnect.
    pub fn stop(self) -> Result<CapturedAudio, AudioError> {
        self.stop_inner(CLOSE_TIMEOUT).map(|(audio, _)| audio)
    }

    /// Captured samples may survive a disconnected device or a timed-out owner. Neither
    /// is sufficient evidence for automatically giving a microphone back to a meeting.
    pub(crate) fn stop_with_owner_ack(self) -> Result<(CapturedAudio, bool), AudioError> {
        self.stop_inner(CLOSE_TIMEOUT)
    }

    fn stop_inner(mut self, owner_timeout: Duration) -> Result<(CapturedAudio, bool), AudioError> {
        self.shared.stop_owner.store(true, Ordering::Release);
        let closed = self.owner.take().is_some_and(|owner| {
            owner.thread().unpark();
            self.owner_done.recv_timeout(owner_timeout).is_ok() && owner.join().is_ok()
        });
        // Everything the stream produced is in the ring now; the converter drains it and finishes.
        // Wake it at once: its poll interval would otherwise add up to `CONVERTER_POLL` to the
        // stop-to-paste latency.
        self.stop_converter();
        let (pcm, drained) = finish_converter(&self.shared, &self.converter_done, CLOSE_TIMEOUT)?;
        let duration_ms = pcm.len() as u64 * 1000 / u64::from(TARGET_RATE);
        let healthy = closed && drained && !self.shared.failed.load(Ordering::Acquire);
        Ok((
            CapturedAudio {
                pcm,
                spool_path: self.spool_path.clone(),
                duration_ms,
            },
            healthy,
        ))
    }

    /// Sets the converter's stop flag under its wake lock and notifies it. The lock closes the
    /// window between the converter's check and its wait, so a stop never waits a poll interval.
    fn stop_converter(&self) {
        {
            let _wake = self
                .shared
                .converter_wake
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.shared.stop_converter.store(true, Ordering::Release);
        }
        self.shared.converter_wake_cv.notify_all();
    }
}

/// A timed-out converter retains only its own file handle. Taking the buffer fences all later
/// appends and callbacks; it cannot publish into this recording or a subsequent session.
fn finish_converter(
    shared: &Shared,
    done: &mpsc::Receiver<Result<(), AudioError>>,
    timeout: Duration,
) -> Result<(Vec<f32>, bool), AudioError> {
    let drained = match done.recv_timeout(timeout) {
        Ok(result) => {
            result?;
            true
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            tracing::warn!("audio converter did not stop in time; using captured audio");
            false
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            return Err(AudioError::Device("audio converter thread ended".into()));
        }
    };
    let mut captured = shared
        .pcm
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let stopped = captured.take().unwrap_or_default();
    // Fenced while the lock is still held: a converter that already appended sees the flag right
    // after its own lock, and every later append finds the buffer gone.
    shared.fenced.store(true, Ordering::Release);
    drop(captured);
    Ok((stopped, drained))
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // Dropped without `stop`: let both threads wind down by themselves.
        self.shared.stop_owner.store(true, Ordering::Release);
        self.stop_converter();
        if let Some(owner) = &self.owner {
            owner.thread().unpark();
        }
    }
}

/// Lists input devices by name. Empty when the host cannot enumerate them.
pub fn input_devices() -> Vec<InputDevice> {
    let host = cpal::default_host();
    let default_name = host
        .default_input_device()
        .and_then(|d| d.description().ok().map(|d| d.name().to_owned()));
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    let mut out: Vec<InputDevice> = Vec::new();
    for device in devices {
        let Ok(desc) = device.description() else {
            continue;
        };
        let name = desc.name().to_owned();
        if let Some(other) = out.iter_mut().find(|d| d.name == name) {
            other.route_id = None;
            continue;
        }
        let is_default = default_name.as_deref() == Some(name.as_str());
        out.push(InputDevice {
            name,
            is_default,
            route_id: device.id().ok().map(|id| id.to_string()),
        });
    }
    out
}

/// Reads a spool file (headerless 16 kHz mono s16le) back into f32 samples.
pub fn read_spool(path: &Path) -> Result<Vec<f32>, AudioError> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|mut f| f.read_to_end(&mut bytes))
        .map_err(|e| AudioError::Io(e.to_string()))?;
    // Two bytes a sample: size the output once instead of growing it while converting.
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for b in bytes.as_chunks::<2>().0 {
        out.push(f32::from(i16::from_le_bytes(*b)) / 32768.0);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Owner thread: device or WAV source.
// ---------------------------------------------------------------------------------------------

fn cancelled_open() -> AudioError {
    AudioError::Device("capture cancelled before device open".to_owned())
}

fn owner_main(
    device: Option<String>,
    backup: Option<&PinnedMics>,
    required_id: Option<&str>,
    shared: &Arc<Shared>,
    started: Instant,
    open_tx: &mpsc::Sender<Result<Opened, AudioError>>,
) {
    shared
        .strict_input
        .store(required_id.is_some(), Ordering::Release);
    if shared.owner_stopped() {
        let _ = open_tx.send(Err(cancelled_open()));
        return;
    }
    #[cfg(debug_assertions)]
    if backup.is_none()
        && required_id.is_none()
        && let Some(path) = device.as_deref().and_then(|d| d.strip_prefix("wav:"))
    {
        wav_source_main(Path::new(path), shared, started, open_tx);
        return;
    }
    match open_device(device.as_deref(), backup, required_id, shared, started) {
        Ok((stream, opened)) => {
            if shared.owner_stopped() {
                let _ = open_tx.send(Err(cancelled_open()));
                return;
            }
            if open_tx.send(Ok(opened)).is_err() {
                return; // `start` gave up (timeout); drop the stream.
            }
            if let Some(pin) = backup {
                // Only an opted-in live capture polls permission. A long interruption (sleep
                // or suspension) closes this stream; it never opens another one on wake.
                while !shared.owner_stopped() && !shared.failed.load(Ordering::Acquire) {
                    thread::park_timeout(Duration::from_millis(250));
                    let now = wall_ms();
                    if !pin_is_fresh(shared.pin_checked_ms.load(Ordering::Acquire), now)
                        || !pin.generation.current()
                        || crate::platform::macos::microphone_permission()
                            != crate::platform::macos::Permission::Granted
                    {
                        shared.failed.store(true, Ordering::Release);
                        break;
                    }
                    shared.pin_checked_ms.store(now, Ordering::Release);
                }
            } else if required_id.is_some() {
                while !shared.owner_stopped() && !shared.failed.load(Ordering::Acquire) {
                    thread::park_timeout(Duration::from_millis(250));
                    if crate::platform::macos::microphone_permission()
                        != crate::platform::macos::Permission::Granted
                    {
                        shared.failed.store(true, Ordering::Release);
                    }
                }
            } else {
                park_until_stopped(shared);
            }
            drop(stream);
        }
        Err(e) => {
            let _ = open_tx.send(Err(e));
        }
    }
}

fn park_until_stopped(shared: &Shared) {
    while !shared.owner_stopped() {
        thread::park_timeout(Duration::from_millis(50));
    }
}

// Wall time advances during system sleep. Fence the callback as well as the owner:
// a callback can run first after wake. Reading time takes no allocation or lock.
fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn pin_is_fresh(last_checked: u64, now: u64) -> bool {
    last_checked != 0 && now.checked_sub(last_checked).is_some_and(|d| d < 5_000)
}

/// Resolve only the two identities from the same enumeration. An ambiguous ID,
/// incomplete enumeration or failed primary open is not proof the primary is absent.
fn pinned_input<T>(
    devices: impl Iterator<Item = Result<(String, T), AudioError>>,
    pair: &BackupMicrophone,
) -> Result<(T, bool), AudioError> {
    let (mut primary, mut backup) = (None, None);
    for entry in devices {
        let (id, device) = entry?;
        let slot = if id == pair.primary_id {
            &mut primary
        } else if id == pair.backup_id {
            &mut backup
        } else {
            continue;
        };
        if slot.replace(device).is_some() {
            return Err(AudioError::NoDevice);
        }
    }
    primary
        .map(|device| (device, false))
        .or_else(|| backup.map(|device| (device, true)))
        .ok_or(AudioError::NoDevice)
}

fn stream_error_invalidates_route(kind: cpal::ErrorKind, pinned: bool, strict: bool) -> bool {
    kind != cpal::ErrorKind::DeviceChanged || pinned || strict
}

/// An automatic loan must check the exact released input, not consult a fallback pair.
fn capture_input<T>(
    required_id: Option<&str>,
    pair: Option<&BackupMicrophone>,
    named: impl FnOnce() -> Result<T, AudioError>,
    uid: impl FnOnce(&T) -> Option<String>,
    pinned: impl FnOnce(&BackupMicrophone) -> Result<(T, bool), AudioError>,
) -> Result<(T, bool), AudioError> {
    if let Some(id) = required_id {
        let device = named()?;
        require_same_input(id, uid(&device).as_deref())?;
        Ok((device, false))
    } else if let Some(pair) = pair {
        pinned(pair)
    } else {
        Ok((named()?, false))
    }
}

fn open_device(
    name: Option<&str>,
    pin: Option<&PinnedMics>,
    required_id: Option<&str>,
    shared: &Arc<Shared>,
    started: Instant,
) -> Result<(Stream, Opened), AudioError> {
    if shared.owner_stopped() {
        return Err(cancelled_open());
    }
    if pin.is_some_and(|p| !p.generation.current()) {
        return Err(cancelled_open());
    }
    let pair = pin.map(|p| &p.pair);
    let host = cpal::default_host();
    let (device, using_backup) = capture_input(
        required_id,
        pair,
        || select_named_input(&host, name),
        |selected| selected.id().ok().map(|id| id.to_string()),
        |pair| {
            if !pair.valid_for(name) {
                return Err(AudioError::NoDevice);
            }
            // A present but busy primary is not an unplug. Select the identity before
            // probing its configuration and open exactly that device once.
            let devices = host.devices().map_err(|e| device_err(&e))?;
            pinned_input(
                devices.map(|d| {
                    d.id()
                        .map(|id| (id.to_string(), d))
                        .map_err(|e| device_err(&e))
                }),
                pair,
            )
        },
    )?;
    if let Some(pin) = pin {
        shared
            .pinned
            .set(pin.generation.clone())
            .map_err(|_| cancelled_open())?;
    }
    shared.using_backup.store(using_backup, Ordering::Release);
    let supported = device.default_input_config().map_err(|e| device_err(&e))?;
    let format = supported.sample_format();
    let rate = supported.sample_rate();
    let channels = usize::from(supported.channels());
    if channels == 0 || rate == 0 {
        return Err(AudioError::Device("device reports no channels".into()));
    }
    let config = supported.config();
    let (prod, cons) = HeapRb::<f32>::new(rate as usize * channels * RING_SECONDS).split();
    if shared.owner_stopped() {
        return Err(cancelled_open());
    }
    let callback_shared = Arc::clone(shared);
    let stream = match format {
        SampleFormat::F32 => {
            build_stream_f32(&device, config, prod, callback_shared, started, channels)
        }
        SampleFormat::I16 => {
            build_stream::<i16>(&device, config, prod, callback_shared, started, channels)
        }
        SampleFormat::I32 => {
            build_stream::<i32>(&device, config, prod, callback_shared, started, channels)
        }
        SampleFormat::U16 => {
            build_stream::<u16>(&device, config, prod, callback_shared, started, channels)
        }
        SampleFormat::I8 => {
            build_stream::<i8>(&device, config, prod, callback_shared, started, channels)
        }
        SampleFormat::U8 => {
            build_stream::<u8>(&device, config, prod, callback_shared, started, channels)
        }
        other => {
            return Err(AudioError::Device(format!(
                "unsupported sample format {other:?}"
            )));
        }
    }
    .map_err(|e| device_err(&e))?;
    if shared.owner_stopped() {
        return Err(cancelled_open());
    }
    if (pair.is_some() || required_id.is_some())
        && crate::platform::macos::microphone_permission()
            != crate::platform::macos::Permission::Granted
    {
        return Err(AudioError::PermissionDenied);
    }
    if pin.is_some_and(|p| !p.generation.current()) || shared.owner_stopped() {
        return Err(cancelled_open());
    }
    if pair.is_some() {
        shared.pin_checked_ms.store(wall_ms(), Ordering::Release);
    }
    stream.play().map_err(|e| device_err(&e))?;
    Ok((
        stream,
        Opened {
            cons,
            rate,
            channels,
        },
    ))
}

/// Builds the input stream: marks the first callback, honours the pause flag and hands the
/// samples to `on_data`. The error callback reports a lost device.
fn build_input<T, F>(
    device: &cpal::Device,
    config: StreamConfig,
    shared: Arc<Shared>,
    started: Instant,
    mut on_data: F,
) -> Result<Stream, cpal::Error>
where
    T: SizedSample + 'static,
    F: FnMut(&[T]) + Send + 'static,
{
    let err_shared = Arc::clone(&shared);
    device.build_input_stream(
        config,
        // Real-time callback: no locks, no allocation, no logging.
        move |data: &[T], _| {
            if shared.capture_cancel.is_cancelled() || shared.failed.load(Ordering::Acquire) {
                return;
            }
            if shared.pinned.get().is_some_and(|g| {
                !g.current()
                    || !pin_is_fresh(shared.pin_checked_ms.load(Ordering::Acquire), wall_ms())
            }) {
                shared.failed.store(true, Ordering::Release);
                return;
            }
            shared.mark_first_callback(started);
            if shared.paused.load(Ordering::Relaxed) {
                return;
            }
            on_data(data);
        },
        move |e: cpal::Error| {
            if stream_error_invalidates_route(
                e.kind(),
                err_shared.pinned.get().is_some(),
                err_shared.strict_input.load(Ordering::Acquire),
            ) {
                err_shared.failed.store(true, Ordering::Release);
            }
        },
        Some(Duration::from_secs(2)),
    )
}

/// The usual device format: aligned 32-bit float samples go straight into the ring, with no
/// intermediate copy on the real-time thread.
fn build_stream_f32(
    device: &cpal::Device,
    config: StreamConfig,
    mut prod: HeapProd<f32>,
    shared: Arc<Shared>,
    started: Instant,
    channels: usize,
) -> Result<Stream, cpal::Error> {
    build_input(device, config, shared, started, move |data: &[f32]| {
        push_frames(&mut prod, data, channels);
    })
}

/// Any other sample format: converted to f32 through the stack buffer, then pushed.
fn build_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut prod: HeapProd<f32>,
    shared: Arc<Shared>,
    started: Instant,
    channels: usize,
) -> Result<Stream, cpal::Error>
where
    T: SizedSample + 'static,
    f32: FromSample<T>,
{
    build_input(device, config, shared, started, move |data: &[T]| {
        push_converted(&mut prod, data, channels);
    })
}

/// Non-`f32` formats: converts to f32 through a stack buffer and pushes whole frames only. Drops
/// audio if the ring is full.
fn push_converted<T>(prod: &mut HeapProd<f32>, data: &[T], channels: usize)
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let mut buf = [0.0_f32; 1024];
    let step = (buf.len() / channels).max(1) * channels;
    if step > buf.len() {
        return; // More channels than the stack buffer holds; not a real device.
    }
    for chunk in data.chunks(step) {
        for (dst, src) in buf.iter_mut().zip(chunk) {
            *dst = f32::from_sample(*src);
        }
        push_frames(prod, &buf[..chunk.len()], channels);
    }
}

fn push_frames(prod: &mut HeapProd<f32>, data: &[f32], channels: usize) {
    let n = data.len().min(prod.vacant_len());
    let n = n - n % channels;
    if n > 0 {
        prod.push_slice(&data[..n]);
    }
}

/// Debug-only source: plays a WAV file into the ring in real time, then silence until stopped.
#[cfg(debug_assertions)]
fn wav_source_main(
    path: &Path,
    shared: &Arc<Shared>,
    started: Instant,
    open_tx: &mpsc::Sender<Result<Opened, AudioError>>,
) {
    wav_source_with_ticks(path, shared, started, open_tx, |clock, rate, _delivered| {
        thread::park_timeout(Duration::from_millis(10));
        Some((clock.elapsed().as_secs_f64() * f64::from(rate)) as usize)
    });
}

/// The debug source's real sample-delivery loop. A tick gives the cumulative frame count
/// due at this point (or None to finish). Tests can provide acknowledged frame boundaries
/// instead of wall-clock sleeps; the normal debug source still uses the real-time clock.
#[cfg(debug_assertions)]
fn wav_source_with_ticks(
    path: &Path,
    shared: &Arc<Shared>,
    started: Instant,
    open_tx: &mpsc::Sender<Result<Opened, AudioError>>,
    mut tick: impl FnMut(Instant, u32, usize) -> Option<usize>,
) {
    let (samples, rate, channels) = match read_wav(path) {
        Ok(wav) => wav,
        Err(e) => {
            let _ = open_tx.send(Err(e));
            return;
        }
    };
    let (mut prod, cons) = HeapRb::<f32>::new(rate as usize * channels * RING_SECONDS).split();
    if shared.owner_stopped() {
        let _ = open_tx.send(Err(cancelled_open()));
        return;
    }
    if open_tx
        .send(Ok(Opened {
            cons,
            rate,
            channels,
        }))
        .is_err()
    {
        return;
    }
    let total_frames = samples.len() / channels;
    let silence = vec![0.0_f32; rate as usize / 10 * channels];
    let clock = Instant::now();
    let mut delivered: usize = 0; // frames handed out so far (file, then silence)
    while !shared.owner_stopped() {
        let Some(due) = tick(clock, rate, delivered) else {
            return;
        };
        shared.mark_first_callback(started);
        while delivered < due {
            if shared.owner_stopped() {
                return;
            }
            let remaining = due - delivered;
            if delivered < total_frames {
                let n = remaining.min(total_frames - delivered);
                if !shared.paused.load(Ordering::Relaxed) {
                    push_frames(
                        &mut prod,
                        &samples[delivered * channels..(delivered + n) * channels],
                        channels,
                    );
                }
                delivered += n;
            } else {
                let n = remaining.min(silence.len() / channels);
                if !shared.paused.load(Ordering::Relaxed) {
                    push_frames(&mut prod, &silence[..n * channels], channels);
                }
                delivered += n;
            }
        }
    }
}

/// Reads a WAV of any rate / channel count / sample type as interleaved f32.
#[cfg(debug_assertions)]
fn read_wav(path: &Path) -> Result<(Vec<f32>, u32, usize), AudioError> {
    let io = |e: hound::Error| AudioError::Io(e.to_string());
    let mut reader = hound::WavReader::open(path).map_err(io)?;
    let spec = reader.spec();
    let channels = usize::from(spec.channels);
    if channels == 0 || spec.sample_rate == 0 {
        return Err(AudioError::Io("invalid WAV header".into()));
    }
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<_, _>>()
            .map_err(io)?,
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1_u64 << (spec.bits_per_sample.clamp(1, 32) - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()
                .map_err(io)?
        }
    };
    Ok((samples, spec.sample_rate, channels))
}

// ---------------------------------------------------------------------------------------------
// Converter thread.
// ---------------------------------------------------------------------------------------------

fn converter_main(
    opened: Opened,
    shared: &Shared,
    spool: File,
    on_event: &(dyn Fn(AudioEvent) + Send + Sync),
    tap: TapRef<'_>,
) -> Result<(), AudioError> {
    let Opened {
        mut cons,
        rate,
        channels,
    } = opened;
    let mut converter = Converter::new(rate, channels)?;
    let mut meter = LevelMeter::new();
    let mut spool = BufWriter::new(spool);
    let mut raw = vec![0.0_f32; 8192 - 8192 % channels];
    let mut converted: Vec<f32> = Vec::with_capacity(4096);
    // Reused for the s16le spool bytes, so a chunk does not allocate.
    let mut spool_bytes: Vec<u8> = Vec::with_capacity(8192);
    let mut last_flush = Instant::now();
    let mut disconnected_sent = false;
    let mut first_error: Option<AudioError> = None;

    loop {
        if shared.fenced.load(Ordering::Acquire) {
            return Ok(());
        }
        // Read the flag before draining: the owner is already gone when it is set, so one more drain is final.
        let stopping = shared.stop_converter.load(Ordering::Acquire);
        loop {
            let available = cons.occupied_len();
            let n = available.min(raw.len());
            let n = n - n % channels;
            if n == 0 {
                break;
            }
            let popped = cons.pop_slice(&mut raw[..n]);
            converted.clear();
            if let Err(e) = converter.push(&raw[..popped], &mut converted) {
                first_error.get_or_insert(e);
            }
            if !append(
                &converted,
                shared,
                &mut spool,
                &mut meter,
                on_event,
                tap,
                &mut first_error,
                &mut spool_bytes,
            ) {
                return Ok(());
            }
        }
        if shared.failed.load(Ordering::Acquire)
            && !disconnected_sent
            && !shared.fenced.load(Ordering::Acquire)
        {
            disconnected_sent = true;
            on_event(AudioEvent::Disconnected);
        }
        if last_flush.elapsed() >= FLUSH_INTERVAL {
            if let Err(e) = spool.flush() {
                first_error.get_or_insert(AudioError::Io(e.to_string()));
            }
            last_flush = Instant::now();
        }
        if stopping {
            break;
        }
        // Wait for the next poll, but wake at once when the recorder stops. The stop flag is set
        // under this lock, so the check and the wait cannot miss it.
        let wake = shared
            .converter_wake
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !shared.stop_converter.load(Ordering::Acquire) {
            let _ = shared.converter_wake_cv.wait_timeout(wake, CONVERTER_POLL);
        }
    }

    converted.clear();
    if let Err(e) = converter.finish(&mut converted) {
        first_error.get_or_insert(e);
    }
    append(
        &converted,
        shared,
        &mut spool,
        &mut meter,
        on_event,
        tap,
        &mut first_error,
        &mut spool_bytes,
    );
    if let Err(e) = spool.flush() {
        first_error.get_or_insert(AudioError::Io(e.to_string()));
    }
    let pcm = shared
        .pcm
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match first_error {
        // Keep the audio captured so far when only the spool failed; report hard errors otherwise.
        Some(e) if pcm.as_ref().is_none_or(Vec::is_empty) => Err(e),
        _ => Ok(()),
    }
}

/// Appends converted 16 kHz samples to the PCM buffer and the spool, feeds the level meter and
/// the tap. Returns `false` if the recording was already taken/aborted.
#[allow(clippy::too_many_arguments)]
fn append(
    converted: &[f32],
    shared: &Shared,
    spool: &mut impl Write,
    meter: &mut LevelMeter,
    on_event: &(dyn Fn(AudioEvent) + Send + Sync),
    tap: TapRef<'_>,
    first_error: &mut Option<AudioError>,
    bytes: &mut Vec<u8>,
) -> bool {
    if converted.is_empty() {
        return true;
    }
    {
        let mut captured = shared
            .pcm
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pcm) = captured.as_mut() else {
            return false;
        };
        pcm.extend_from_slice(converted);
    }
    if let Some(tap) = tap {
        tap(converted);
    }
    bytes.clear();
    bytes.reserve(converted.len() * 2);
    for &sample in converted {
        bytes.extend_from_slice(&to_s16(sample).to_le_bytes());
    }
    if let Err(e) = spool.write_all(bytes) {
        first_error.get_or_insert(AudioError::Io(e.to_string()));
    }
    // A converter timeout takes `pcm` and fences, so late level events stop here without a lock.
    if !shared.fenced.load(Ordering::Acquire) {
        meter.feed(converted, |level| on_event(AudioEvent::Level(level)));
        true
    } else {
        false
    }
}

pub(crate) fn to_s16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

// ---------------------------------------------------------------------------------------------
// Pure helpers (unit tested).
// ---------------------------------------------------------------------------------------------

/// Averages interleaved channels into mono and appends to `out`.
fn downmix_into(interleaved: &[f32], channels: usize, out: &mut Vec<f32>) {
    if channels == 1 {
        out.extend_from_slice(interleaved);
        return;
    }
    out.reserve(interleaved.len() / channels);
    if channels == 2 {
        // The usual input: average each pair. A trailing unpaired sample is dropped, as
        // `chunks_exact(2)` does.
        for frame in interleaved.as_chunks::<2>().0 {
            out.push((frame[0] + frame[1]) * 0.5);
        }
        return;
    }
    let inv = 1.0 / channels as f32;
    out.extend(
        interleaved
            .chunks_exact(channels)
            .map(|frame| frame.iter().sum::<f32>() * inv),
    );
}

/// Source rate / channels -> 16 kHz mono. Streaming: `push` any number of whole frames, then `finish`.
pub(crate) struct Converter {
    channels: usize,
    source_rate: u32,
    resampler: Option<Fft<f32>>,
    /// Mono samples at the source rate waiting for a full resampler chunk.
    pending: Vec<f32>,
    /// How much of `pending` is consumed: a cursor, so that a consume does not shift the rest.
    pending_offset: usize,
    out_buf: Vec<f32>,
    tail_buf: Vec<f32>,
    /// Output frames still to drop (the resampler's start-up delay).
    delay_left: usize,
    in_frames: u64,
    out_frames: u64,
}

impl Converter {
    pub(crate) fn new(source_rate: u32, channels: usize) -> Result<Converter, AudioError> {
        if channels == 0 || source_rate == 0 {
            return Err(AudioError::Device("invalid source format".into()));
        }
        let (resampler, out_buf, delay_left) = if source_rate == TARGET_RATE {
            (None, Vec::new(), 0)
        } else {
            let rs = Fft::<f32>::new(
                source_rate as usize,
                TARGET_RATE as usize,
                RESAMPLE_CHUNK,
                1,
                FixedSync::Input,
            )
            .map_err(|e| AudioError::Device(e.to_string()))?;
            let buf = vec![0.0_f32; rs.output_frames_max()];
            let delay = rs.output_delay();
            (Some(rs), buf, delay)
        };
        let pending = if resampler.is_some() {
            Vec::with_capacity(RESAMPLE_CHUNK * 4)
        } else {
            Vec::new()
        };
        Ok(Converter {
            channels,
            source_rate,
            resampler,
            pending,
            pending_offset: 0,
            out_buf,
            tail_buf: Vec::new(),
            delay_left,
            in_frames: 0,
            out_frames: 0,
        })
    }

    /// Forgets `n` consumed samples of `pending`, shifting the rest only when the cursor is worth
    /// a move. Associated rather than a method: the caller already borrows the resampler.
    fn consume(pending: &mut Vec<f32>, pending_offset: &mut usize, n: usize) {
        *pending_offset += n;
        if *pending_offset == pending.len() {
            pending.clear();
            *pending_offset = 0;
        } else if *pending_offset >= RESAMPLE_CHUNK * 4
            || (*pending_offset >= RESAMPLE_CHUNK && *pending_offset >= pending.len() / 2)
        {
            pending.drain(..*pending_offset);
            *pending_offset = 0;
        }
    }

    /// Takes interleaved source samples (whole frames) and appends finished 16 kHz mono samples to `out`.
    pub(crate) fn push(
        &mut self,
        interleaved: &[f32],
        out: &mut Vec<f32>,
    ) -> Result<(), AudioError> {
        let frames = interleaved.len() / self.channels;
        self.in_frames += frames as u64;
        let Some(rs) = self.resampler.as_mut() else {
            downmix_into(interleaved, self.channels, out);
            self.out_frames += frames as u64;
            return Ok(());
        };
        downmix_into(interleaved, self.channels, &mut self.pending);
        loop {
            let need = rs.input_frames_next();
            // Unconsumed samples at the cursor; only `pending` is borrowed, not the whole converter.
            let ready = &self.pending[self.pending_offset..];
            if ready.len() < need {
                return Ok(());
            }
            let input = InterleavedSlice::new(&ready[..need], 1, need)
                .map_err(|e| AudioError::Device(e.to_string()))?;
            let cap = self.out_buf.len();
            let mut output = InterleavedSlice::new_mut(&mut self.out_buf, 1, cap)
                .map_err(|e| AudioError::Device(e.to_string()))?;
            let (read, written) = rs
                .process_into_buffer(&input, &mut output, None)
                .map_err(|e| AudioError::Device(e.to_string()))?;
            emit(
                &self.out_buf[..written],
                &mut self.delay_left,
                &mut self.out_frames,
                out,
            );
            Self::consume(&mut self.pending, &mut self.pending_offset, read);
        }
    }

    /// Flushes the resampler tail so the output length matches the input duration.
    pub(crate) fn finish(&mut self, out: &mut Vec<f32>) -> Result<(), AudioError> {
        let Some(rs) = self.resampler.as_mut() else {
            return Ok(());
        };
        let expected = (self.in_frames * u64::from(TARGET_RATE) + u64::from(self.source_rate) / 2)
            / u64::from(self.source_rate);
        let limit = out.len() + expected.saturating_sub(self.out_frames) as usize;
        // Bounded: the tail is only a few chunks long.
        for _ in 0..8 {
            if self.out_frames >= expected {
                break;
            }
            let need = rs.input_frames_next();
            let partial = (self.pending.len() - self.pending_offset).min(need);
            self.tail_buf.clear();
            self.tail_buf.resize(need, 0.0);
            self.tail_buf[..partial]
                .copy_from_slice(&self.pending[self.pending_offset..self.pending_offset + partial]);
            let input = InterleavedSlice::new(&self.tail_buf, 1, need)
                .map_err(|e| AudioError::Device(e.to_string()))?;
            let cap = self.out_buf.len();
            let mut output = InterleavedSlice::new_mut(&mut self.out_buf, 1, cap)
                .map_err(|e| AudioError::Device(e.to_string()))?;
            let indexing = Indexing {
                partial_len: Some(partial),
                ..Indexing::default()
            };
            let (_, written) = rs
                .process_into_buffer(&input, &mut output, Some(&indexing))
                .map_err(|e| AudioError::Device(e.to_string()))?;
            emit(
                &self.out_buf[..written],
                &mut self.delay_left,
                &mut self.out_frames,
                out,
            );
            Self::consume(&mut self.pending, &mut self.pending_offset, partial);
        }
        out.truncate(limit);
        Ok(())
    }
}

/// Appends resampler output after dropping the start-up delay.
fn emit(produced: &[f32], delay_left: &mut usize, out_frames: &mut u64, out: &mut Vec<f32>) {
    let skip = (*delay_left).min(produced.len());
    *delay_left -= skip;
    let kept = &produced[skip..];
    out.extend_from_slice(kept);
    *out_frames += kept.len() as u64;
}

/// RMS level meter over windows of 1/30 s of 16 kHz audio.
pub(crate) struct LevelMeter {
    window: usize,
    sum_sq: f64,
    count: usize,
}

impl LevelMeter {
    fn new() -> LevelMeter {
        LevelMeter::with_rate(LEVEL_RATE)
    }

    /// A meter that emits `events_per_second` (a meeting track asks for ten, a dictation for
    /// thirty).
    pub(crate) fn with_rate(events_per_second: u32) -> LevelMeter {
        LevelMeter {
            window: (TARGET_RATE / events_per_second.max(1)) as usize,
            sum_sq: 0.0,
            count: 0,
        }
    }

    pub(crate) fn feed(&mut self, samples: &[f32], mut emit: impl FnMut(f32)) {
        for &s in samples {
            self.sum_sq += f64::from(s) * f64::from(s);
            self.count += 1;
            if self.count == self.window {
                let rms = (self.sum_sq / self.count as f64).sqrt() as f32;
                emit(level_from_rms(rms));
                self.sum_sq = 0.0;
                self.count = 0;
            }
        }
    }
}

/// Maps RMS to 0..=1 on a dB scale (perceptual): -55 dBFS or lower is 0, -5 dBFS or higher is 1.
fn level_from_rms(rms: f32) -> f32 {
    if rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db - LEVEL_FLOOR_DB) / (LEVEL_CEIL_DB - LEVEL_FLOOR_DB)).clamp(0.0, 1.0)
}

// ---------------------------------------------------------------------------------------------
// Meetings (experimental): the microphone as one bounded, streaming track.
// ---------------------------------------------------------------------------------------------

/// Longest opening a meeting microphone may take. The contract targets five seconds per source
/// after the permission, and the window never waits for it.
const MEETING_OPEN_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest a meeting stop may wait for the owner thread to drop the stream.
const MEETING_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Where a meeting's microphone track goes, and which device feeds it.
pub struct MeetingMicConfig {
    pub(crate) required_device_id: Option<String>,
    /// The configured microphone, or the system default.
    pub device: Option<String>,
    /// The raw s16le file the track writes (created by the caller's scratch folder).
    pub path: PathBuf,
}

/// Result of stopping one microphone segment. A sealed track is not proof the
/// hardware owner released its stream; the coordinator must distinguish the two.
pub(crate) struct MeetingMicStop {
    pub(crate) stats: crate::adapters::track::TrackStats,
    pub(crate) closed: bool,
}

/// One open meeting microphone. The cpal stream lives on the owner thread; `stop` seals the
/// track and reports whether the hardware owner acknowledged closure.
struct OpenedMeetingMic {
    track: crate::adapters::track::Track,
    rate: u32,
    channels: usize,
    device_id: Option<String>,
}

pub struct MeetingMic {
    stop_owner: Arc<AtomicBool>,
    armed: Arc<AtomicBool>,
    configured_device: Option<String>,
    pub(crate) device_id: Option<String>,
    lost: Arc<AtomicBool>,
    owner: Option<JoinHandle<()>>,
    owner_done: mpsc::Receiver<()>,
    track: Option<crate::adapters::track::Track>,
    rate: u32,
    channels: usize,
}

impl MeetingMic {
    pub(crate) fn first_host_ns(&self) -> u64 {
        self.track.as_ref().map_or(0, |track| track.first_host_ns())
    }

    pub(crate) fn level(&self) -> f32 {
        self.track.as_ref().map_or(0.0, |track| track.level())
    }

    /// Reopened input is disarmed until the coordinator accepts this exact
    /// operation and has durably reserved its file.
    pub(crate) fn arm(&self) {
        if !self.stop_owner.load(Ordering::Acquire) {
            if let Some(track) = &self.track {
                track.enable_checkpoint();
            }
            self.armed.store(true, Ordering::Release);
        }
    }

    pub(crate) fn configured_device(&self) -> Option<String> {
        self.configured_device.clone()
    }

    pub(crate) fn checkpoint(&self) -> Option<crate::adapters::track::TrackStats> {
        self.track.as_ref()?.checkpoint()
    }

    pub(crate) fn stop_input(&self) {
        self.stop_owner.store(true, Ordering::Release);
        if let Some(track) = &self.track {
            track.stop_input();
        }
    }

    pub(crate) fn stalled(&self, elapsed: Duration) -> bool {
        self.track
            .as_ref()
            .is_none_or(|track| track.stalled(elapsed))
    }

    /// The source rate before downsampling (diagnostics; a meeting stores 16 kHz mono).
    pub fn source_rate(&self) -> u32 {
        self.rate
    }

    pub fn source_channels(&self) -> usize {
        self.channels
    }

    /// Whether the device reported an error while recording (a lost device, a route change).
    pub fn lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// Fences input, waits for a hardware-owner acknowledgment, then seals the track.
    /// A timeout detaches the owner without freeing its microphone lease.
    pub(crate) fn stop(mut self, timeout: Duration) -> MeetingMicStop {
        self.stop_inner(timeout)
    }

    fn stop_inner(&mut self, timeout: Duration) -> MeetingMicStop {
        self.stop_input();
        self.stop_owner.store(true, Ordering::Release);
        let closed = self.owner.take().is_some_and(|owner| {
            wait_for_meeting_owner(owner, &self.owner_done, MEETING_CLOSE_TIMEOUT)
        });
        let mut stats = match self.track.take() {
            Some(track) => track.stop(timeout),
            None => crate::adapters::track::TrackStats::empty(),
        };
        if !closed {
            stats.error.get_or_insert_with(|| {
                "meeting microphone owner did not acknowledge closure".into()
            });
        }
        MeetingMicStop { stats, closed }
    }
}

impl Drop for MeetingMic {
    fn drop(&mut self) {
        if self.track.is_some() {
            let _ = self.stop_inner(MEETING_CLOSE_TIMEOUT);
        }
    }
}

/// Opens the microphone for a meeting. Does not check permissions (the coordinator does, G8).
pub(crate) fn open_meeting_microphone(
    cfg: MeetingMicConfig,
    lease: Arc<crate::mic_lease::MicLease>,
    stop_owner: Arc<AtomicBool>,
    on_event: Box<dyn Fn(crate::adapters::track::TrackEvent) + Send + Sync>,
) -> Result<MeetingMic, AudioError> {
    open_meeting_microphone_impl(cfg, lease, stop_owner, on_event, true)
}

pub(crate) fn open_meeting_microphone_disarmed(
    cfg: MeetingMicConfig,
    lease: Arc<crate::mic_lease::MicLease>,
    stop_owner: Arc<AtomicBool>,
    on_event: Box<dyn Fn(crate::adapters::track::TrackEvent) + Send + Sync>,
) -> Result<MeetingMic, AudioError> {
    open_meeting_microphone_impl(cfg, lease, stop_owner, on_event, false)
}

fn open_meeting_microphone_impl(
    cfg: MeetingMicConfig,
    lease: Arc<crate::mic_lease::MicLease>,
    stop_owner: Arc<AtomicBool>,
    on_event: Box<dyn Fn(crate::adapters::track::TrackEvent) + Send + Sync>,
    initially_armed: bool,
) -> Result<MeetingMic, AudioError> {
    if stop_owner.load(Ordering::Acquire) {
        return Err(AudioError::OpenTimeout);
    }
    let lost = Arc::new(AtomicBool::new(false));
    let armed = Arc::new(AtomicBool::new(initially_armed));
    let (open_tx, open_rx) = mpsc::channel::<Result<OpenedMeetingMic, AudioError>>();
    let (done_tx, done) = mpsc::channel::<()>();
    let owner = {
        let stop_owner = Arc::clone(&stop_owner);
        let lost = Arc::clone(&lost);
        let armed = Arc::clone(&armed);
        let device = cfg.device.clone();
        let required_id = cfg.required_device_id;
        let path = cfg.path.clone();
        thread::Builder::new()
            .name("murmur-meeting-mic".into())
            .spawn(move || {
                meeting_owner_with_lease(lease, done_tx, || {
                    meeting_mic_owner(
                        (device, required_id),
                        path,
                        &stop_owner,
                        &armed,
                        &lost,
                        &open_tx,
                        on_event,
                    );
                });
            })
            .map_err(|e| AudioError::Device(e.to_string()))?
    };
    match open_rx.recv_timeout(MEETING_OPEN_TIMEOUT) {
        Ok(Ok(OpenedMeetingMic {
            track,
            rate,
            channels,
            device_id,
        })) => Ok(MeetingMic {
            device_id,
            stop_owner,
            armed,
            configured_device: cfg.device,
            lost,
            owner: Some(owner),
            owner_done: done,
            track: Some(track),
            rate,
            channels,
        }),
        Ok(Err(error)) => {
            // The owner thread ends by itself: nothing was opened.
            stop_owner.store(true, Ordering::Release);
            owner.thread().unpark();
            Err(error)
        }
        Err(_) => {
            // The OS call may still be running; tell the owner to quit when it returns.
            stop_owner.store(true, Ordering::Release);
            owner.thread().unpark();
            Err(AudioError::OpenTimeout)
        }
    }
}

/// The owner itself holds the lease from before device open until the stream has
/// been dropped. Closing the controller or timing out the join cannot release it.
fn meeting_owner_with_lease(
    lease: Arc<crate::mic_lease::MicLease>,
    done: mpsc::Sender<()>,
    run: impl FnOnce(),
) {
    run();
    drop(lease);
    let _ = done.send(());
}

fn wait_for_meeting_owner(
    owner: JoinHandle<()>,
    done: &mpsc::Receiver<()>,
    timeout: Duration,
) -> bool {
    owner.thread().unpark();
    if done.recv_timeout(timeout).is_ok() {
        owner.join().is_ok()
    } else {
        // Dropping the handle does not terminate the owner. Its lease remains alive.
        false
    }
}

/// A named input must be present and unique. Only None follows the system default.
fn select_named_input(host: &cpal::Host, name: Option<&str>) -> Result<cpal::Device, AudioError> {
    let Some(name) = name else {
        return host.default_input_device().ok_or(AudioError::NoDevice);
    };
    let devices = host.input_devices().map_err(|_| AudioError::NoDevice)?;
    unique_meeting_input(
        devices.filter(|device| device.description().is_ok_and(|d| d.name() == name)),
    )
}

fn require_same_input(expected: &str, actual: Option<&str>) -> Result<(), AudioError> {
    if !expected.is_empty() && actual == Some(expected) {
        Ok(())
    } else {
        Err(AudioError::NoDevice)
    }
}

fn unique_meeting_input<T>(mut matching: impl Iterator<Item = T>) -> Result<T, AudioError> {
    let selected = matching.next().ok_or(AudioError::NoDevice)?;
    if matching.next().is_some() {
        return Err(AudioError::Device(
            "the configured microphone is ambiguous".into(),
        ));
    }
    Ok(selected)
}

/// The owner thread: open the device, create the track, run the stream, then drop it.
fn meeting_mic_owner(
    (device, required_id): (Option<String>, Option<String>),
    path: PathBuf,
    stop_owner: &Arc<AtomicBool>,
    armed: &Arc<AtomicBool>,
    lost: &Arc<AtomicBool>,
    open_tx: &mpsc::Sender<Result<OpenedMeetingMic, AudioError>>,
    on_event: Box<dyn Fn(crate::adapters::track::TrackEvent) + Send + Sync>,
) {
    use crate::adapters::track::Track;
    if stop_owner.load(Ordering::Acquire) {
        return;
    }
    let host = cpal::default_host();
    let selected = match select_named_input(&host, device.as_deref()) {
        Ok(device) => device,
        Err(error) => {
            let _ = open_tx.send(Err(error));
            return;
        }
    };
    if stop_owner.load(Ordering::Acquire) {
        return;
    }
    let device_id = selected.id().ok().map(|id| id.to_string());
    if required_id.is_some() && required_id != device_id {
        let _ = open_tx.send(Err(AudioError::NoDevice));
        return;
    }
    let supported = match selected.default_input_config() {
        Ok(supported) => supported,
        Err(error) => {
            let _ = open_tx.send(Err(device_err(&error)));
            return;
        }
    };
    let format = supported.sample_format();
    let rate = supported.sample_rate();
    let channels = usize::from(supported.channels());
    if channels == 0 || rate == 0 {
        let _ = open_tx.send(Err(AudioError::Device("device reports no channels".into())));
        return;
    }
    if stop_owner.load(Ordering::Acquire) {
        return;
    }
    let config = supported.config();
    // The track's events are forwarded through a channel-free closure: the level meter is the
    // only producer, on the converter thread.
    let (producer, track) = match Track::open(path, rate, channels, on_event) {
        Ok(pair) => pair,
        Err(error) => {
            let _ = open_tx.send(Err(AudioError::Io(error.to_string())));
            return;
        }
    };
    if stop_owner.load(Ordering::Acquire) {
        return;
    }
    let lost_flag = Arc::clone(lost);
    let stream = match build_meeting_stream(
        &selected,
        config,
        format,
        channels,
        producer,
        lost_flag,
        (Arc::clone(stop_owner), Arc::clone(armed)),
    ) {
        Ok(stream) => stream,
        Err(error) => {
            let _ = open_tx.send(Err(device_err(&error)));
            return;
        }
    };
    // Device calls can return after the caller's open timeout. Do not start a stream
    // when an already observed timeout cancelled its owner.
    if stop_owner.load(Ordering::Acquire) {
        return;
    }
    if required_id.is_some()
        && crate::platform::macos::microphone_permission()
            != crate::platform::macos::Permission::Granted
    {
        let _ = open_tx.send(Err(cancelled_open()));
        return;
    }
    if stop_owner.load(Ordering::Acquire) {
        return;
    }
    if let Err(error) = stream.play() {
        let _ = open_tx.send(Err(device_err(&error)));
        return;
    }
    if stop_owner.load(Ordering::Acquire) {
        return;
    }
    if open_tx
        .send(Ok(OpenedMeetingMic {
            track,
            rate,
            channels,
            device_id,
        }))
        .is_err()
    {
        return; // the caller gave up
    }
    // Keep the stream (and the track) alive until the coordinator stops the session.
    while !stop_owner.load(Ordering::Acquire) {
        thread::park_timeout(Duration::from_millis(50));
    }
    drop(stream);
}

/// Gate each callback block even if a device call returns after startup cancelled.
/// This is an admission fence, not proof that the OS stream itself has closed.
fn push_meeting_samples(
    producer: &mut crate::adapters::track::Producer,
    samples: &[f32],
    channels: usize,
    stop_owner: &AtomicBool,
    armed: &AtomicBool,
    host_ns: u64,
) {
    if stop_owner.load(Ordering::Acquire) || !armed.load(Ordering::Acquire) {
        return;
    }
    let frames = samples.len() / channels.max(1);
    if frames > 0 {
        producer.push(&samples[..frames * channels.max(1)], host_ns);
    }
}

/// The stream whose callback pushes into the meeting track.
fn build_meeting_stream(
    device: &cpal::Device,
    config: StreamConfig,
    format: SampleFormat,
    channels: usize,
    mut producer: crate::adapters::track::Producer,
    lost: Arc<AtomicBool>,
    gates: (Arc<AtomicBool>, Arc<AtomicBool>),
) -> Result<Stream, cpal::Error> {
    let (stop_owner, armed) = gates;
    use crate::adapters::track::host_now_ns;
    let error_fence = Arc::clone(&stop_owner);
    let error_callback = move |_e: cpal::Error| {
        error_fence.store(true, Ordering::Release);
        lost.store(true, Ordering::Release);
    };
    // Real-time callback: one host clock read, one lock-free push.
    let cancelled = Arc::clone(&stop_owner);
    let admission = Arc::clone(&armed);
    let push = move |producer: &mut crate::adapters::track::Producer, samples: &[f32]| {
        push_meeting_samples(
            producer,
            samples,
            channels,
            &cancelled,
            &admission,
            host_now_ns(),
        );
    };
    match format {
        SampleFormat::F32 => device.build_input_stream(
            config,
            move |data: &[f32], _: &cpal::InputCallbackInfo| push(&mut producer, data),
            error_callback,
            Some(Duration::from_secs(2)),
        ),
        SampleFormat::I16 => {
            device.build_input_stream(
                config,
                move |data: &[i16], _: &cpal::InputCallbackInfo| {
                    // A stack buffer, as the dictation recorder does: no allocation here.
                    let mut buffer = [0.0_f32; 1024];
                    for chunk in data.chunks(buffer.len()) {
                        if stop_owner.load(Ordering::Acquire) || !armed.load(Ordering::Acquire) {
                            return;
                        }
                        for (dst, src) in buffer.iter_mut().zip(chunk) {
                            *dst = f32::from(*src);
                        }
                        push(&mut producer, &buffer[..chunk.len()]);
                    }
                },
                error_callback,
                Some(Duration::from_secs(2)),
            )
        }
        other => Err(cpal::Error::with_message(
            cpal::ErrorKind::DeviceNotAvailable,
            format!("unsupported sample format {other:?}"),
        )),
    }
}

/// Synthetic device owner using the same gated producer, track writer and close
/// acknowledgment as a live capture, without opening any OS audio device.
#[cfg(test)]
pub(crate) struct SyntheticMeetingInput {
    pub(crate) lost: Arc<AtomicBool>,
    producer: crate::adapters::track::Producer,
    stop_owner: Arc<AtomicBool>,
    armed: Arc<AtomicBool>,
}

#[cfg(test)]
impl SyntheticMeetingInput {
    pub(crate) fn push(&mut self, pcm: &[f32], host_ns: u64) {
        push_meeting_samples(
            &mut self.producer,
            pcm,
            1,
            &self.stop_owner,
            &self.armed,
            host_ns,
        );
    }
}

#[cfg(test)]
pub(crate) fn synthetic_meeting_mic(
    path: PathBuf,
    lease: Arc<crate::mic_lease::MicLease>,
    stop_owner: Arc<AtomicBool>,
    initially_armed: bool,
) -> (MeetingMic, SyntheticMeetingInput) {
    let (producer, track) =
        crate::adapters::track::Track::open(path, 16_000, 1, Box::new(|_| {})).unwrap();
    let armed = Arc::new(AtomicBool::new(initially_armed));
    let owner_fence = Arc::clone(&stop_owner);
    let (done_tx, owner_done) = mpsc::channel();
    let owner = thread::spawn(move || {
        meeting_owner_with_lease(lease, done_tx, || {
            while !owner_fence.load(Ordering::Acquire) {
                thread::park_timeout(Duration::from_millis(5));
            }
        })
    });
    let lost = Arc::new(AtomicBool::new(false));
    let mic = MeetingMic {
        stop_owner: Arc::clone(&stop_owner),
        armed: Arc::clone(&armed),
        configured_device: None,
        device_id: Some("synthetic-input".into()),
        lost: Arc::clone(&lost),
        owner: Some(owner),
        owner_done,
        track: Some(track),
        rate: 16_000,
        channels: 1,
    };
    (
        mic,
        SyntheticMeetingInput {
            lost,
            producer,
            stop_owner,
            armed,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loaned_input_identity_is_not_a_name_or_default_substitute() {
        assert!(require_same_input("uid-A", Some("uid-A")).is_ok());
        for changed in [Some("uid-B"), Some(""), None] {
            assert!(matches!(
                require_same_input("uid-A", changed),
                Err(AudioError::NoDevice)
            ));
        }
        assert!(require_same_input("", Some("")).is_err());
    }
    #[cfg(debug_assertions)]
    use std::sync::Mutex;

    #[test]
    fn pinned_routes_ignore_system_default_and_do_not_reuse_a_name_after_unplug() {
        let pair = BackupMicrophone {
            primary_name: "USB mic".into(),
            primary_id: "usb-1".into(),
            backup_name: "Built-in".into(),
            backup_id: "built-in".into(),
        };
        let select = |ids: &[&str]| {
            pinned_input(
                ids.iter()
                    .map(|id| Ok(((*id).to_owned(), (*id).to_owned()))),
                &pair,
            )
        };
        assert_eq!(
            select(&["built-in", "other", "usb-1"]).unwrap(),
            ("usb-1".into(), false)
        );
        assert_eq!(
            select(&["replacement-with-same-label", "built-in"]).unwrap(),
            ("built-in".into(), true)
        );
        assert!(select(&["other"]).is_err());
        assert!(select(&["usb-1", "usb-1", "built-in"]).is_err());
        assert!(select(&["built-in", "built-in"]).is_err());
        assert!(
            pinned_input(
                [Ok(("built-in".into(), ())), Err(AudioError::NoDevice)].into_iter(),
                &pair
            )
            .is_err()
        );
        // Reconnection changes the result of a *new* resolution, not an existing stream.
        assert_eq!(
            select(&["usb-1", "built-in"]).unwrap(),
            ("usb-1".into(), false)
        );
    }

    #[test]
    fn device_change_invalidates_pinned_capture_and_meeting_loan() {
        let changed = cpal::ErrorKind::DeviceChanged;
        assert!(!stream_error_invalidates_route(changed, false, false));
        assert!(stream_error_invalidates_route(changed, true, false));
        assert!(stream_error_invalidates_route(changed, false, true));
        assert!(stream_error_invalidates_route(changed, true, true));
    }

    #[test]
    fn meeting_loan_never_consults_an_enabled_backup_pair() {
        let pair = BackupMicrophone {
            primary_id: "original".into(),
            backup_id: "other".into(),
            primary_name: "Primary".into(),
            backup_name: "Backup".into(),
        };
        for actual in [Some("original"), Some("other"), None] {
            let opened = capture_input(
                Some("original"),
                Some(&pair),
                || actual.ok_or(AudioError::NoDevice),
                |uid| Some(uid.to_string()),
                |_| panic!("a meeting loan must not open a backup"),
            );
            if actual == Some("original") {
                assert!(matches!(opened, Ok(("original", false))));
            } else {
                assert!(matches!(opened, Err(AudioError::NoDevice)));
            }
        }
        // The same configured pair is still usable by an independent ordinary dictation.
        assert!(matches!(
            capture_input(
                None,
                Some(&pair),
                || panic!("pinned capture must not consult the default"),
                |_| None,
                |_| Ok(("other", true))
            ),
            Ok(("other", true))
        ));
    }

    #[test]
    fn suspended_or_rewound_clock_expires_the_callback_fence() {
        assert!(pin_is_fresh(15, 5_014));
        assert!(!pin_is_fresh(15, 5_015));
        assert!(!pin_is_fresh(15, 14));
        assert!(!pin_is_fresh(0, 0));
    }

    // No physical input is opened. The owner closure is deliberately delayed behind a channel
    // so the tests can expire the caller's wait independently of physical closure.
    fn assert_owner_released(arbiter: &crate::mic_lease::MicArbiter) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(next) = arbiter.try_acquire(crate::mic_lease::Holder::Dictation) {
                // Once a new owner can acquire, no delayed release from the old owner can
                // make another acquisition succeed: the previous owner dropped its last
                // share before this slot was available.
                assert_eq!(arbiter.current(), Some(crate::mic_lease::Holder::Dictation));
                assert!(
                    arbiter
                        .try_acquire(crate::mic_lease::Holder::Meeting)
                        .is_none()
                );
                drop(next);
                return;
            }
            assert!(Instant::now() < deadline, "owner did not release lease");
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn open_timeout_retains_owner_lease_after_context_cancel() {
        use crate::mic_lease::{Holder, MicArbiter};
        let arbiter = MicArbiter::new();
        let context_lease = Arc::new(arbiter.try_acquire(Holder::Dictation).unwrap());
        let owner_lease = Arc::clone(&context_lease);
        let cancel = CancelToken::new();
        let dir = temp_dir("lease-open-timeout");
        let (closed_tx, closed) = mpsc::channel();
        let (entered_tx, entered) = mpsc::channel();
        let result = Recorder::start_inner(
            AudioConfig {
                device: None,
                spool_path: dir.join("rec.pcm"),
                tap: None,
            },
            Box::new(|_| {}),
            Some(owner_lease),
            cancel.clone(),
            Duration::ZERO,
            move |_, _, _, _| {
                let _ = entered_tx.send(());
                let _ = closed.recv();
            },
        );
        assert!(matches!(result, Err(AudioError::OpenTimeout)));
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        cancel.cancel();
        drop(context_lease);
        assert_eq!(arbiter.current(), Some(Holder::Dictation));
        assert!(arbiter.try_acquire(Holder::Meeting).is_none());
        assert!(arbiter.try_acquire(Holder::Dictation).is_none());
        closed_tx.send(()).unwrap();
        assert_owner_released(&arbiter);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cancelled_open_never_calls_device_owner() {
        use crate::mic_lease::{Holder, MicArbiter};
        let arbiter = MicArbiter::new();
        let lease = Arc::new(arbiter.try_acquire(Holder::Dictation).unwrap());
        let cancel = CancelToken::new();
        cancel.cancel();
        let dir = temp_dir("cancelled-open");
        let result = Recorder::start_inner(
            AudioConfig {
                device: None,
                spool_path: dir.join("rec.pcm"),
                tap: None,
            },
            Box::new(|_| {}),
            Some(lease),
            cancel,
            Duration::from_secs(5),
            |_, _, _, _| panic!("cancelled admission opened a device"),
        );
        assert!(matches!(result, Err(AudioError::Device(_))));
        assert!(!dir.join("rec.pcm").exists());
        assert!(arbiter.try_acquire(Holder::Meeting).is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn close_timeout_retains_owner_lease_after_context_cancel() {
        use crate::mic_lease::{Holder, MicArbiter};
        let arbiter = MicArbiter::new();
        let context_lease = Arc::new(arbiter.try_acquire(Holder::Dictation).unwrap());
        let dir = temp_dir("lease-close-timeout");
        let cancel = CancelToken::new();
        let (closed_tx, closed) = mpsc::channel();
        let recorder = Recorder::start_inner(
            AudioConfig {
                device: None,
                spool_path: dir.join("rec.pcm"),
                tap: None,
            },
            Box::new(|_| {}),
            Some(Arc::clone(&context_lease)),
            cancel.clone(),
            Duration::from_secs(5),
            move |_, _, _, opened| {
                let (_prod, cons) = HeapRb::<f32>::new(16_000).split();
                assert!(
                    opened
                        .send(Ok(Opened {
                            cons,
                            rate: 16_000,
                            channels: 1,
                        }))
                        .is_ok()
                );
                let _ = closed.recv();
            },
        )
        .unwrap();
        // The controller can remove a session before the blocking stop job begins.
        cancel.cancel();
        drop(context_lease);
        assert!(arbiter.try_acquire(Holder::Meeting).is_none());
        // Converter completion cannot prove physical closure; even a bounded stop returning
        // leaves the owner quarantined until the thread actually drops its stream.
        let _ = recorder.stop_inner(Duration::ZERO);
        assert_eq!(arbiter.current(), Some(Holder::Dictation));
        assert!(arbiter.try_acquire(Holder::Meeting).is_none());
        assert!(arbiter.try_acquire(Holder::Dictation).is_none());
        closed_tx.send(()).unwrap();
        assert_owner_released(&arbiter);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn sine(rate: u32, hz: f32, secs: f32, amp: f32) -> Vec<f32> {
        let n = (rate as f32 * secs) as usize;
        (0..n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32).sin())
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// Frequency from upward zero crossings.
    fn estimate_hz(x: &[f32], rate: u32) -> f32 {
        let crossings = x.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        crossings as f32 * rate as f32 / x.len() as f32
    }

    fn convert_all(rate: u32, channels: usize, input: &[f32], block: usize) -> Vec<f32> {
        let mut c = Converter::new(rate, channels).unwrap();
        let mut out = Vec::new();
        for chunk in input.chunks(block * channels) {
            c.push(chunk, &mut out).unwrap();
        }
        c.finish(&mut out).unwrap();
        out
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("murmur-audio-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn converter_timeout_returns_snapshot_and_fences_late_appends() {
        struct StalledWriter {
            file: File,
            entered: mpsc::Sender<()>,
            release: mpsc::Receiver<()>,
        }
        impl Write for StalledWriter {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.entered.send(()).unwrap();
                self.release.recv_timeout(Duration::from_secs(3)).unwrap();
                self.file.write(bytes)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.file.flush()
            }
        }
        let shared = Arc::new(Shared::new());
        let (done_tx, done) = mpsc::channel();
        let (release_tx, release) = mpsc::channel();
        let (entered_tx, entered) = mpsc::channel();
        let (late_tx, late) = mpsc::channel();
        let worker_shared = shared.clone();
        let path = temp_dir("converter-timeout").join("rec.pcm");
        let mut spool = StalledWriter {
            file: File::create(&path).unwrap(),
            entered: entered_tx,
            release,
        };
        let worker = thread::spawn(move || {
            let mut meter = LevelMeter::new();
            let mut error = None;
            let mut bytes = Vec::new();
            append(
                &[0.25; 1600],
                &worker_shared,
                &mut spool,
                &mut meter,
                &|_| late_tx.send(()).unwrap(),
                None,
                &mut error,
                &mut bytes,
            );
            append(
                &[0.5; 1600],
                &worker_shared,
                &mut spool,
                &mut meter,
                &|_| late_tx.send(()).unwrap(),
                Some(&|_| panic!("late tap")),
                &mut error,
                &mut bytes,
            );
            spool.flush().unwrap();
            done_tx.send(Ok(())).unwrap();
        });
        entered.recv_timeout(Duration::from_secs(3)).unwrap();
        let started = Instant::now();
        let (pcm, drained) = finish_converter(&shared, &done, Duration::from_millis(20)).unwrap();
        assert!(!drained);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(pcm, vec![0.25; 1600]);
        assert!(shared.pcm.lock().unwrap().is_none());
        // Cleanup can unlink the old spool safely even if the detached write returns later.
        std::fs::remove_file(&path).unwrap();
        release_tx.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
        worker.join().unwrap();
        assert!(late.try_recv().is_err());
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn resample_keeps_frequency_and_energy() {
        for rate in [48_000_u32, 44_100] {
            let input = sine(rate, 1000.0, 2.0, 0.5);
            let out = convert_all(rate, 1, &input, 480);
            assert_eq!(out.len(), 32_000, "rate {rate}");
            let mid = &out[2000..out.len() - 2000];
            let hz = estimate_hz(mid, TARGET_RATE);
            assert!((hz - 1000.0).abs() < 10.0, "rate {rate}: {hz} Hz");
            let expected = 0.5 / 2.0_f32.sqrt();
            assert!(
                (rms(mid) - expected).abs() < expected * 0.03,
                "rate {rate}: rms {}",
                rms(mid)
            );
        }
    }

    #[test]
    fn resample_output_is_aligned_with_input() {
        // A sine keeps its phase: the first output samples must not be the resampler's start-up silence.
        let input = sine(48_000, 500.0, 0.5, 0.8);
        let out = convert_all(48_000, 1, &input, 1000);
        let expected = sine(16_000, 500.0, 0.5, 0.8);
        let n = expected.len().min(out.len());
        let err = rms(&out[200..n - 200]
            .iter()
            .zip(&expected[200..n - 200])
            .map(|(a, b)| a - b)
            .collect::<Vec<_>>());
        assert!(err < 0.02, "alignment error {err}");
    }

    #[test]
    fn resample_is_independent_of_block_size() {
        let input = sine(48_000, 700.0, 1.0, 0.4);
        let a = convert_all(48_000, 1, &input, 480);
        let b = convert_all(48_000, 1, &input, 777);
        assert_eq!(a.len(), b.len());
        let diff = a
            .iter()
            .zip(&b)
            .map(|(x, y)| (x - y).abs())
            .fold(0.0, f32::max);
        assert!(diff < 1e-4, "max diff {diff}");
    }

    #[test]
    fn downmix_averages_channels() {
        let mut out = Vec::new();
        downmix_into(&[1.0, -1.0, 0.5, 0.5, 0.2, 0.4], 2, &mut out);
        assert_eq!(out, vec![0.0, 0.5, 0.3]);
        let stereo16k = convert_all(16_000, 2, &[0.5, 0.1, -0.5, -0.1], 2);
        assert_eq!(stereo16k.len(), 2);
        assert!((stereo16k[0] - 0.3).abs() < 1e-6 && (stereo16k[1] + 0.3).abs() < 1e-6);
        let six = convert_all(16_000, 6, &[1.0; 12], 2);
        assert_eq!(six, vec![1.0, 1.0]);
    }

    #[test]
    fn downmix_stereo_averages_pairs_and_drops_a_stray_sample() {
        let frames = [(0.8_f32, 0.4_f32), (-0.6, 0.1), (0.25, -1.0), (0.0, 0.0)];
        let mut interleaved = Vec::new();
        for (left, right) in frames {
            interleaved.extend_from_slice(&[left, right]);
        }
        // An unpaired last sample has no frame: dropped, as `chunks_exact(2)` does.
        interleaved.push(0.9);
        let mut out = Vec::new();
        downmix_into(&interleaved, 2, &mut out);
        let expected: Vec<f32> = frames.iter().map(|(l, r)| (l + r) * 0.5).collect();
        assert_eq!(out, expected);
    }

    #[test]
    fn converter_cursor_matches_one_large_block_and_drains() {
        // 3 s of 48 kHz stereo, fed in small irregular blocks: the cursor must give exactly the
        // samples one large block gives.
        let rate = 48_000_u32;
        let frames = 3 * rate as usize;
        let source: Vec<f32> = (0..frames)
            .flat_map(|i| {
                let s = 0.5 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin();
                [s, s]
            })
            .collect();
        let blocks = [37_usize, 256, 1500];
        let mut converter = Converter::new(rate, 2).unwrap();
        let mut out = Vec::new();
        let mut at = 0;
        let mut block = 0;
        while at < frames {
            let n = blocks[block % blocks.len()].min(frames - at);
            converter
                .push(&source[at * 2..(at + n) * 2], &mut out)
                .unwrap();
            at += n;
            block += 1;
        }
        converter.finish(&mut out).unwrap();
        assert!(
            converter.pending.is_empty() && converter.pending_offset == 0,
            "cursor not drained: {} samples at offset {}",
            converter.pending.len(),
            converter.pending_offset
        );

        let whole = convert_all(rate, 2, &source, frames);
        assert_eq!(out.len(), whole.len());
        let diff = out
            .iter()
            .zip(&whole)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(diff < 1e-6, "max diff {diff}");
    }

    #[test]
    fn level_curve() {
        assert_eq!(level_from_rms(0.0), 0.0);
        assert_eq!(level_from_rms(1e-5), 0.0);
        assert_eq!(level_from_rms(1.0), 1.0);
        let speech = level_from_rms(0.03); // about -30 dBFS
        assert!(speech > 0.3 && speech < 0.7, "{speech}");
        let mut meter = LevelMeter::new();
        let mut levels = Vec::new();
        meter.feed(&vec![0.5; 16_000], |l| levels.push(l));
        assert_eq!(levels.len(), 30);
    }

    #[test]
    fn spool_round_trip() {
        let dir = temp_dir("spool");
        let path = dir.join("a.pcm");
        let samples = sine(16_000, 300.0, 0.3, 0.7);
        let mut w = BufWriter::new(File::create(&path).unwrap());
        for &s in &samples {
            w.write_all(&to_s16(s).to_le_bytes()).unwrap();
        }
        w.flush().unwrap();
        let back = read_spool(&path).unwrap();
        assert_eq!(back.len(), samples.len());
        assert!(
            samples
                .iter()
                .zip(&back)
                .all(|(a, b)| (a - b).abs() < 1.0 / 16_384.0)
        );
        assert!(matches!(
            read_spool(&dir.join("missing.pcm")),
            Err(AudioError::Io(_))
        ));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn input_devices_does_not_panic() {
        let devices = input_devices();
        assert!(devices.iter().filter(|d| d.is_default).count() <= 1);
    }

    #[cfg(debug_assertions)]
    fn write_wav(path: &Path, rate: u32, channels: u16, samples: &[f32]) {
        let spec = hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        for &s in samples {
            w.write_sample(to_s16(s)).unwrap();
        }
        w.finalize().unwrap();
    }

    #[cfg(debug_assertions)]
    fn record_wav(wav: &Path, spool: &Path, run: Duration) -> (CapturedAudio, Vec<AudioEvent>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let rec = Recorder::start(
            AudioConfig {
                device: Some(format!("wav:{}", wav.display())),
                spool_path: spool.to_path_buf(),
                tap: None,
            },
            Box::new(move |e| sink.lock().unwrap().push(e)),
        )
        .unwrap();
        thread::sleep(run);
        let audio = rec.stop().unwrap();
        let events = events.lock().unwrap().clone();
        (audio, events)
    }

    /// Runs the debug WAV producer at explicit cumulative frame positions. An ack confirms
    /// that a complete tick was offered to the real recorder ring. The wall timeout merely
    /// bounds a broken test; it does not decide how many samples are produced.
    #[cfg(debug_assertions)]
    struct WavTicks {
        ticks: mpsc::Sender<usize>,
        acks: mpsc::Receiver<usize>,
    }

    #[cfg(debug_assertions)]
    impl WavTicks {
        const WATCHDOG: Duration = Duration::from_secs(10);

        fn start(
            wav: &Path,
            cfg: AudioConfig,
            on_event: Box<dyn Fn(AudioEvent) + Send + Sync>,
        ) -> (Recorder, Self) {
            let wav = wav.to_owned();
            let (ticks, tick_rx) = mpsc::channel::<usize>();
            let (ack_tx, acks) = mpsc::channel::<usize>();
            let rec = Recorder::start_inner(
                cfg,
                on_event,
                None,
                CancelToken::new(),
                OPEN_TIMEOUT,
                move |_device, shared, started, open_tx| {
                    wav_source_with_ticks(&wav, shared, started, open_tx, |_, _, delivered| {
                        ack_tx.send(delivered).ok()?;
                        tick_rx.recv_timeout(Self::WATCHDOG).ok()
                    });
                },
            )
            .unwrap();
            assert_eq!(acks.recv_timeout(Self::WATCHDOG).unwrap(), 0);
            (rec, Self { ticks, acks })
        }

        fn advance(&self, due: usize) {
            self.ticks.send(due).unwrap();
            assert_eq!(self.acks.recv_timeout(Self::WATCHDOG).unwrap(), due);
        }
    }

    #[cfg(debug_assertions)]
    #[test]
    fn wav_device_end_to_end_stereo_48k() {
        let dir = temp_dir("wav48");
        let wav = dir.join("in.wav");
        let tone = sine(48_000, 1000.0, 1.0, 0.5);
        let stereo: Vec<f32> = tone.iter().flat_map(|&s| [s, s]).collect();
        write_wav(&wav, 48_000, 2, &stereo);

        let spool = dir.join("spool").join("rec.pcm");
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let (rec, ticks) = WavTicks::start(
            &wav,
            AudioConfig {
                device: None,
                spool_path: spool.clone(),
                tap: None,
            },
            Box::new(move |event| sink.lock().unwrap().push(event)),
        );
        // One second from the WAV followed by exactly 500 ms of the source's silence.
        // Both ticks together fit in the 4-second ring even if the converter is descheduled.
        ticks.advance(48_000);
        ticks.advance(72_000);
        drop(ticks);
        let audio = rec.stop().unwrap();
        let events = events.lock().unwrap();
        assert_eq!(audio.duration_ms, 1_500);
        assert_eq!(audio.pcm.len(), 24_000);
        assert_eq!(audio.spool_path, spool);
        // The first second holds the tone, the rest is silence.
        let tone_part = &audio.pcm[1600..14_400];
        let expected = 0.5 / 2.0_f32.sqrt();
        assert!(
            (rms(tone_part) - expected).abs() < expected * 0.05,
            "rms {}",
            rms(tone_part)
        );
        assert!((estimate_hz(tone_part, TARGET_RATE) - 1000.0).abs() < 15.0);
        assert!(rms(&audio.pcm[17_000..]) < 0.01, "tail is not silent");
        // Spool equals the PCM within s16 quantisation.
        let spooled = read_spool(&spool).unwrap();
        assert_eq!(spooled.len(), audio.pcm.len());
        assert!(
            spooled
                .iter()
                .zip(&audio.pcm)
                .all(|(a, b)| (a - b).abs() < 1.0 / 16_384.0)
        );
        // About 30 level events per second, loud while the tone plays.
        let levels: Vec<f32> = events
            .iter()
            .filter_map(|e| {
                if let AudioEvent::Level(l) = e {
                    Some(*l)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(levels.len(), 45);
        assert!(levels.iter().all(|l| (0.0..=1.0).contains(l)));
        assert!(levels.iter().copied().fold(0.0, f32::max) > 0.5);
        assert!(!events.contains(&AudioEvent::Disconnected));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn wav_device_16k_mono_is_passed_through_exactly() {
        let dir = temp_dir("wav16");
        let wav = dir.join("in.wav");
        let tone = sine(16_000, 440.0, 0.5, 0.6);
        write_wav(&wav, 16_000, 1, &tone);
        let (audio, _) = record_wav(&wav, &dir.join("rec.pcm"), Duration::from_millis(800));
        assert!(audio.pcm.len() >= tone.len());
        // The WAV is 16-bit, so the source itself is quantised; the converter must not change it further.
        let quantised: Vec<f32> = tone
            .iter()
            .map(|&s| f32::from(to_s16(s)) / 32768.0)
            .collect();
        assert!(
            quantised
                .iter()
                .zip(&audio.pcm)
                .all(|(a, b)| (a - b).abs() < 1.0 / 16_384.0)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn paused_audio_is_dropped() {
        let dir = temp_dir("pause");
        let wav = dir.join("in.wav");
        // Exactly representable, distinct markers before, during and after pause. The three
        // phases are 300 / 600 / 300 ms of samples, regardless of thread scheduling.
        let before = vec![0.125; 4_800];
        let excluded = vec![0.5; 9_600];
        let resumed = vec![-0.25; 4_800];
        let samples = [before.as_slice(), excluded.as_slice(), resumed.as_slice()].concat();
        write_wav(&wav, TARGET_RATE, 1, &samples);

        let tapped = Arc::new(Mutex::new(Vec::new()));
        let tap = Arc::clone(&tapped);
        let (rec, ticks) = WavTicks::start(
            &wav,
            AudioConfig {
                device: None,
                spool_path: dir.join("rec.pcm"),
                tap: Some(Box::new(move |pcm| {
                    tap.lock().unwrap().extend_from_slice(pcm)
                })),
            },
            Box::new(|_| {}),
        );

        ticks.advance(before.len());
        rec.set_paused(true);
        ticks.advance(before.len() + excluded.len());
        rec.set_paused(false);
        ticks.advance(samples.len());
        // Finish the synthetic source; stop joins the owner and drains the real converter.
        drop(ticks);
        let audio = rec.stop().unwrap();
        let expected = [before, resumed].concat();
        assert_eq!(audio.duration_ms, 600);
        assert_eq!(audio.pcm.len(), expected.len());
        assert!(audio.pcm == expected, "paused samples must not enter PCM");
        let spool = read_spool(&audio.spool_path).unwrap();
        assert!(spool == expected, "paused samples must not enter spool");
        assert!(
            *tapped.lock().unwrap() == expected,
            "paused samples must not enter tap"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// S1: the tap receives exactly the samples of the final buffer, paused audio excluded.
    #[cfg(debug_assertions)]
    #[test]
    fn tap_sees_exactly_the_final_pcm() {
        let dir = temp_dir("tap");
        let wav = dir.join("in.wav");
        write_wav(&wav, 16_000, 1, &sine(16_000, 440.0, 2.0, 0.6));
        let tapped: Arc<std::sync::Mutex<Vec<f32>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&tapped);
        let rec = Recorder::start(
            AudioConfig {
                device: Some(format!("wav:{}", wav.display())),
                spool_path: dir.join("rec.pcm"),
                tap: Some(Box::new(move |pcm| {
                    sink.lock().unwrap().extend_from_slice(pcm)
                })),
            },
            Box::new(|_| {}),
        )
        .unwrap();
        thread::sleep(Duration::from_millis(300));
        rec.set_paused(true);
        thread::sleep(Duration::from_millis(400));
        rec.set_paused(false);
        thread::sleep(Duration::from_millis(300));
        let audio = rec.stop().unwrap();
        let tapped = tapped.lock().unwrap();
        assert!(!audio.pcm.is_empty());
        assert_eq!(*tapped, audio.pcm, "tap and buffer differ");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn unreadable_wav_is_an_io_error() {
        let dir = temp_dir("badwav");
        let result = Recorder::start(
            AudioConfig {
                device: Some("wav:/nonexistent/file.wav".into()),
                spool_path: dir.join("rec.pcm"),
                tap: None,
            },
            Box::new(|_| {}),
        );
        assert!(matches!(result, Err(AudioError::Io(_))));
        assert!(!dir.join("rec.pcm").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn meeting_named_microphone_requires_an_unambiguous_exact_match() {
        let candidates = ["Built-in", "USB", "USB"];
        let matching = |name| {
            candidates
                .into_iter()
                .filter(move |candidate| *candidate == name)
        };
        assert_eq!(
            unique_meeting_input(matching("Built-in")).unwrap(),
            "Built-in"
        );
        assert!(matches!(
            unique_meeting_input(matching("Missing")),
            Err(AudioError::NoDevice)
        ));
        assert!(matches!(
            unique_meeting_input(matching("USB")),
            Err(AudioError::Device(_))
        ));
    }

    #[test]
    fn cancelled_meeting_callback_does_not_admit_any_more_pcm() {
        use crate::adapters::track::Track;
        let dir = temp_dir("meeting-cancelled-callback");
        let path = dir.join("mic.pcm");
        let (mut producer, track) = Track::open(path.clone(), 16_000, 1, Box::new(|_| {})).unwrap();
        let fence = AtomicBool::new(false);
        let armed = AtomicBool::new(true);
        push_meeting_samples(
            &mut producer,
            &[0.25; 160],
            1,
            &fence,
            &armed,
            1_000_000_000,
        );
        fence.store(true, Ordering::Release);
        push_meeting_samples(
            &mut producer,
            &[-0.75; 160],
            1,
            &fence,
            &armed,
            1_010_000_000,
        );
        let stats = track.stop(Duration::from_secs(5));
        assert_eq!(stats.frames, 160);
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(bytes.len(), 320);
        assert!(
            bytes
                .as_chunks::<2>()
                .0
                .iter()
                .all(|pair| i16::from_le_bytes(*pair) > 0)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cancelled_meeting_open_does_not_create_track_or_hold_lease() {
        use crate::mic_lease::{Holder, MicArbiter};
        let arbiter = MicArbiter::new();
        let lease = Arc::new(arbiter.try_acquire(Holder::Meeting).unwrap());
        let dir = temp_dir("meeting-cancelled-open");
        let path = dir.join("mic.pcm");
        let result = open_meeting_microphone(
            MeetingMicConfig {
                required_device_id: None,
                device: None,
                path: path.clone(),
            },
            lease,
            Arc::new(AtomicBool::new(true)),
            Box::new(|_| {}),
        );
        assert!(matches!(result, Err(AudioError::OpenTimeout)));
        assert!(!path.exists());
        assert_eq!(arbiter.current(), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn meeting_owner_timeout_keeps_microphone_reserved_until_actual_exit() {
        use crate::mic_lease::{Holder, MicArbiter};
        let arbiter = MicArbiter::new();
        let lease = Arc::new(arbiter.try_acquire(Holder::Meeting).unwrap());
        let held = Arc::clone(&lease);
        let (started_tx, started) = mpsc::channel();
        let (release_tx, release) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        let owner = thread::spawn(move || {
            meeting_owner_with_lease(held, done_tx, || {
                started_tx.send(()).unwrap();
                release.recv_timeout(Duration::from_secs(5)).unwrap();
            });
        });
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        // The coordinator's stop has expired and its session is gone.
        assert!(!wait_for_meeting_owner(owner, &done, Duration::ZERO));
        drop(lease);
        assert_eq!(arbiter.current(), Some(Holder::Meeting));
        assert!(arbiter.try_acquire(Holder::Dictation).is_none());
        release_tx.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(arbiter.try_acquire(Holder::Dictation).is_some());
    }

    #[test]
    fn meeting_owner_acknowledges_exit_after_releasing_its_lease() {
        use crate::mic_lease::{Holder, MicArbiter};
        let arbiter = MicArbiter::new();
        let lease = Arc::new(arbiter.try_acquire(Holder::Meeting).unwrap());
        let (done_tx, done) = mpsc::channel();
        let owner = thread::spawn(move || meeting_owner_with_lease(lease, done_tx, || {}));
        assert!(wait_for_meeting_owner(owner, &done, Duration::from_secs(5)));
        assert_eq!(arbiter.current(), None);
    }

    #[test]
    fn meeting_stop_seals_admitted_audio_but_reports_missing_ack() {
        use crate::adapters::track::Track;
        let dir = temp_dir("meeting-close");
        let (mut producer, track) =
            Track::open(dir.join("mic.pcm"), 16_000, 1, Box::new(|_| {})).unwrap();
        producer.push(&[0.25; 160], 1_000_000_000);
        let (done_tx, owner_done) = mpsc::channel();
        // Model an owner failure that disconnects without acknowledging closure.
        let owner = thread::spawn(move || drop(done_tx));
        let mic = MeetingMic {
            stop_owner: Arc::default(),
            armed: Arc::new(AtomicBool::new(true)),
            configured_device: None,
            device_id: Some("synthetic-input".into()),
            lost: Arc::default(),
            owner: Some(owner),
            owner_done,
            track: Some(track),
            rate: 16_000,
            channels: 1,
        };
        let sealed = mic.stop(Duration::from_secs(5));
        assert!(!sealed.closed);
        assert_eq!(sealed.stats.frames, 160);
        assert!(sealed.stats.error.is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Needs microphone permission for the terminal. Prints the start -> first callback time.
    #[test]
    #[ignore = "needs a real microphone and permission"]
    fn real_microphone() {
        let dir = temp_dir("mic");
        for attempt in 0..3 {
            let t0 = Instant::now();
            let rec = Recorder::start(
                AudioConfig {
                    device: None,
                    spool_path: dir.join("mic.pcm"),
                    tap: None,
                },
                Box::new(|_| {}),
            )
            .unwrap();
            let open = t0.elapsed();
            thread::sleep(Duration::from_millis(600));
            let first = rec.first_callback_micros();
            let audio = rec.stop().unwrap();
            println!(
                "attempt {attempt}: start() returned in {open:?}, first callback at {first:?} us, {} ms captured",
                audio.duration_ms
            );
            assert!(first.is_some(), "no audio callback arrived");
            assert!(audio.duration_ms > 300);
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
