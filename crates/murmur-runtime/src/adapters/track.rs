//! Adapter: one meeting track, from an audio callback to a file on disk.
//!
//! A meeting runs for up to an hour, so its capture cannot use the dictation recorder's
//! `Vec<f32>` (that one is deliberately short lived). One track is:
//!
//! ```text
//! audio callback (real time)        converter thread                    disk
//!   convert to f32, push ring  ->  pop, downmix, resample to 16 kHz  ->  s16le blocks
//!   record host time                level meter (10 Hz), gaps, drift     flush <= 2 s
//! ```
//!
//! Rules this file keeps:
//! - the callback allocates nothing, locks nothing, logs nothing and does no I/O; it pushes into
//!   a pre-allocated lock-free ring and counts what did not fit;
//! - a block that did not fit is written as silence of the same length and recorded as a gap, so
//!   the frame index always equals elapsed capture time (nothing is compressed away);
//! - the host clock (monotonic uptime nanoseconds) is recorded for the first and last block, so
//!   two tracks can be put on one clock and their drift measured;
//! - a stop has a deadline; a converter that misses it is fenced from writing again.
//!
//! The microphone side is `adapters/audio.rs`; Mac playback is `adapters/system_audio.rs`.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use ringbuf::traits::{Consumer, Observer, Producer as _, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

use crate::adapters::audio::{Converter, LevelMeter, to_s16};

/// Seconds of source audio the ring holds. The converter drains every few milliseconds, so this
/// is slack for a stalled converter, not a buffer an hour of audio passes through.
const RING_SECONDS: usize = 4;
/// How long the converter sleeps when the ring is empty.
const POLL: Duration = Duration::from_millis(8);
/// Progress events per second (the UI draws two of these tracks; ten a second is plenty).
const LEVEL_RATE: u32 = 10;
/// Audio the writer may hold before a flush.
const FLUSH_AFTER: Duration = Duration::from_millis(murmur_core::meetings::FLUSH_TARGET_MS);
/// How often the drift between the frame clock and the host clock is measured.
const DRIFT_EVERY: Duration = Duration::from_secs(30);

/// Monotonic host time in nanoseconds, the one clock both sources and the session share.
/// `mach_absolute_time` does not advance while the machine sleeps, which is what a capture wants,
/// and it is the clock the tap's IOProc timestamps use.
#[allow(deprecated)] // `mach_absolute_time`/`mach_timebase_info` have no safe wrapper here.
pub fn host_now_ns() -> u64 {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: `mach_absolute_time` has no preconditions and cannot fail.
        let ticks = unsafe { libc::mach_absolute_time() };
        let (numer, denom) = timebase();
        ticks.saturating_mul(numer) / denom.max(1)
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Only the tests and the type checker reach this: capture is macOS only.
        static ORIGIN: OnceLock<std::time::Instant> = OnceLock::new();
        let origin = ORIGIN.get_or_init(std::time::Instant::now);
        u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

/// Mach ticks to nanoseconds. Read once; a failure leaves 1:1, which stays monotonic.
#[cfg(target_os = "macos")]
#[allow(deprecated)] // See `host_now_ns`.
fn timebase() -> (u64, u64) {
    static TIMEBASE: OnceLock<(u64, u64)> = OnceLock::new();
    *TIMEBASE.get_or_init(|| {
        let mut info = libc::mach_timebase_info { numer: 1, denom: 1 };
        // SAFETY: the call writes the two fields of a valid `mach_timebase_info`.
        let status = unsafe { libc::mach_timebase_info(&mut info) };
        if status != 0 || info.numer == 0 || info.denom == 0 {
            return (1, 1);
        }
        (u64::from(info.numer), u64::from(info.denom))
    })
}

/// What the running track reports while it records.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TrackEvent {
    /// 0.0..=1.0, at most ten a second.
    Level(f32),
    /// The source stream reported an error; the track keeps what it has.
    Lost,
}

/// What one sealed track holds: the numbers the manifest and the session need.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackStats {
    /// Frames written at 16 kHz, gaps included as silence.
    pub frames: u64,
    /// Source frames that never fit the ring, converted to output frames.
    pub dropped_frames: u64,
    /// Half-open `[from, to)` frame ranges that carry silence instead of sound.
    pub gaps: Vec<(u64, u64)>,
    /// Frames written minus what the host clock says the span should hold.
    pub drift_ms: i64,
    /// Host time of the first block (0 when nothing arrived).
    pub first_host_ns: u64,
    /// Host time of the last callback that carried audio.
    pub last_host_ns: u64,
    /// Why the track ended early, if it did (already worded for the log: no audio, no paths).
    pub error: Option<String>,
}

impl TrackStats {
    /// An empty track: nothing arrived, nothing was written.
    pub fn empty() -> TrackStats {
        TrackStats {
            frames: 0,
            dropped_frames: 0,
            gaps: Vec::new(),
            drift_ms: 0,
            first_host_ns: 0,
            last_host_ns: 0,
            error: None,
        }
    }

    /// Milliseconds of audio on disk.
    pub fn duration_ms(&self) -> u64 {
        murmur_core::meetings::ms_at_frame(self.frames)
    }

    /// Whether the track holds any sound at all.
    pub fn usable(&self) -> bool {
        self.frames > 0
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TrackError {
    #[error("the track file could not be created: {0}")]
    Io(String),
    #[error("the source format is invalid")]
    Format,
}

struct Shared {
    level_bits: AtomicU32,
    paused: AtomicBool,
    stop: AtomicBool,
    failed: AtomicBool,
    /// The converter took the file and the result: every later write is refused.
    fenced: AtomicBool,
    /// Source frames the ring refused.
    dropped: AtomicU64,
    /// Host time of the first block that carried audio.
    first_host_ns: AtomicU64,
    checkpoint_enabled: AtomicBool,
    /// Complete frames explicitly flushed and synced by the converter.
    durable_frames: AtomicU64,
    /// Host time of the last block that carried audio.
    last_host_ns: AtomicU64,
    wake: Mutex<()>,
    wake_cv: Condvar,
}

impl Shared {
    fn new() -> Shared {
        Shared {
            level_bits: AtomicU32::new(0),
            paused: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            fenced: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
            first_host_ns: AtomicU64::new(0),
            checkpoint_enabled: AtomicBool::new(false),
            durable_frames: AtomicU64::new(0),
            last_host_ns: AtomicU64::new(0),
            wake: Mutex::new(()),
            wake_cv: Condvar::new(),
        }
    }
}

/// The callback's end of one track. Real-time safe: no allocation, no lock, no I/O.
pub struct Producer {
    prod: HeapProd<f32>,
    shared: Arc<Shared>,
    channels: usize,
}

impl Producer {
    /// Pushes one interleaved block. Whole frames only; what does not fit is counted as a gap.
    pub fn push(&mut self, interleaved: &[f32], host_ns: u64) {
        if self.shared.paused.load(Ordering::Relaxed) {
            return;
        }
        let channels = self.channels;
        if channels == 0 {
            return;
        }
        let frames = interleaved.len() / channels;
        if frames == 0 {
            return;
        }
        let free = self.prod.vacant_len();
        let fit_frames = (free / channels).min(frames);
        if fit_frames > 0 {
            let len = fit_frames * channels;
            self.prod.push_slice(&interleaved[..len]);
            record_host_time(&self.shared, host_ns);
        }
        if fit_frames < frames {
            let lost = u64::try_from(frames - fit_frames).unwrap_or(u64::MAX);
            self.shared.dropped.fetch_add(lost, Ordering::Relaxed);
        }
    }

    /// Drops audio while paused (the session pauses nothing today, but a route change may).
    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Release);
    }

    /// The source failed: the track stops taking audio and reports `Lost` once.
    pub fn set_failed(&self) {
        self.shared.failed.store(true, Ordering::Release);
    }
}

fn record_host_time(shared: &Shared, host_ns: u64) {
    if shared.first_host_ns.load(Ordering::Relaxed) == 0 {
        shared
            .first_host_ns
            .store(host_ns.max(1), Ordering::Relaxed);
    }
    shared.last_host_ns.store(host_ns, Ordering::Relaxed);
}

/// One open track: the writer is on its own thread, this handle stops it.
pub struct Track {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    done: mpsc::Receiver<TrackStats>,
    path: PathBuf,
    rate: u32,
    channels: usize,
}

impl Track {
    /// Creates the file and starts the converter thread. Returns the callback's `Producer` and
    /// the handle to stop. `path` is created 0600 by the caller's folder rules.
    pub fn open(
        path: PathBuf,
        rate: u32,
        channels: usize,
        on_event: Box<dyn Fn(TrackEvent) + Send + Sync>,
    ) -> Result<(Producer, Track), TrackError> {
        if rate == 0 || channels == 0 {
            return Err(TrackError::Format);
        }
        let file = File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| TrackError::Io(e.to_string()))?;
        let shared = Arc::new(Shared::new());
        let (prod, cons) = HeapRb::<f32>::new(rate as usize * channels * RING_SECONDS).split();
        let (done_tx, done) = mpsc::channel();
        let worker = {
            let shared = Arc::clone(&shared);
            let name = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("track")
                .to_owned();
            thread::Builder::new()
                .name(format!("murmur-meeting-{name}"))
                .spawn(move || {
                    let report = |event| {
                        if let TrackEvent::Level(level) = event {
                            shared.level_bits.store(level.to_bits(), Ordering::Relaxed);
                        }
                        on_event(event);
                    };
                    let stats = convert(cons, &shared, file, rate, channels, &report);
                    let _ = done_tx.send(stats);
                })
                .map_err(|e| TrackError::Io(e.to_string()))?
        };
        Ok((
            Producer {
                prod,
                shared: Arc::clone(&shared),
                channels,
            },
            Track {
                shared,
                worker: Some(worker),
                done,
                path,
                rate,
                channels,
            },
        ))
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Stop accepting input at the user's Stop action, before waiting for either device.
    pub(crate) fn stop_input(&self) {
        self.shared.paused.store(true, Ordering::Release);
    }

    /// Read by the coordinator, not on the real-time thread. A zero-level callback is healthy.
    pub(crate) fn level(&self) -> f32 {
        f32::from_bits(self.shared.level_bits.load(Ordering::Relaxed))
    }

    pub(crate) fn stalled(&self, elapsed: Duration) -> bool {
        self.stalled_at(elapsed, host_now_ns())
    }

    fn stalled_at(&self, elapsed: Duration, now_ns: u64) -> bool {
        const TIMEOUT: Duration = Duration::from_secs(3);
        let last = self.shared.last_host_ns.load(Ordering::Relaxed);
        self.shared.failed.load(Ordering::Acquire)
            || (elapsed >= TIMEOUT
                && (last == 0 || Duration::from_nanos(now_ns.saturating_sub(last)) >= TIMEOUT))
    }

    pub(crate) fn first_host_ns(&self) -> u64 {
        self.shared.first_host_ns.load(Ordering::Relaxed)
    }

    /// Only resumed segments need periodic crash-safe counts. Initial capture
    /// retains its existing flush cadence and final sync.
    pub(crate) fn enable_checkpoint(&self) {
        self.shared
            .checkpoint_enabled
            .store(true, Ordering::Release);
    }

    /// Atomic read of the converter's flushed-and-synced prefix, no disk I/O
    /// under the session mutex. Final sealing supplies complete gap metadata.
    pub(crate) fn checkpoint(&self) -> Option<TrackStats> {
        let frames = self.shared.durable_frames.load(Ordering::Acquire);
        let first_host_ns = self.first_host_ns();
        if first_host_ns == 0 || frames == 0 {
            return None;
        }
        Some(TrackStats {
            frames,
            first_host_ns,
            last_host_ns: self.shared.last_host_ns.load(Ordering::Acquire),
            ..TrackStats::empty()
        })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Stops the converter within `timeout` and returns what reached the disk. The file is
    /// flushed and closed before this returns; a converter that misses the deadline is fenced.
    pub fn stop(mut self, timeout: Duration) -> TrackStats {
        {
            let _wake = self
                .shared
                .wake
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.shared.stop.store(true, Ordering::Release);
        }
        self.shared.wake_cv.notify_all();
        match self.done.recv_timeout(timeout) {
            Ok(stats) => {
                if let Some(worker) = self.worker.take() {
                    let _ = worker.join();
                }
                stats
            }
            Err(_) => {
                // The converter is stuck (a full disk, a slow flush). Fence it: it cannot write
                // again, and the caller keeps what the file holds.
                self.shared.fenced.store(true, Ordering::Release);
                tracing::warn!("meeting track did not stop in time");
                let frames = self
                    .path
                    .symlink_metadata()
                    .ok()
                    .filter(|meta| meta.is_file())
                    .map_or(0, |meta| meta.len() / 2);
                TrackStats {
                    frames,
                    first_host_ns: self.first_host_ns(),
                    last_host_ns: self.shared.last_host_ns.load(Ordering::Relaxed),
                    error: Some("the track did not stop in time".to_owned()),
                    ..TrackStats::empty()
                }
            }
        }
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        {
            let _wake = self
                .shared
                .wake
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.shared.stop.store(true, Ordering::Release);
        }
        self.shared.wake_cv.notify_all();
        if let Some(worker) = self.worker.take() {
            // Never wait without a bound, even while dropping.
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let _ = worker.join();
                let _ = tx.send(());
            });
            let _ = rx.recv_timeout(Duration::from_secs(2));
        }
    }
}

/// The converter thread: ring -> 16 kHz mono s16le, with levels, gaps and drift.
fn convert(
    mut cons: HeapCons<f32>,
    shared: &Arc<Shared>,
    file: File,
    rate: u32,
    channels: usize,
    on_event: &(dyn Fn(TrackEvent) + Send + Sync),
) -> TrackStats {
    let mut writer = BufWriter::with_capacity(64 * 1024, file);
    let mut converter = match Converter::new(rate, channels) {
        Ok(converter) => converter,
        Err(_) => {
            return TrackStats {
                error: Some("the source format is unsupported".to_owned()),
                ..TrackStats::empty()
            };
        }
    };
    // Ten level events a second whatever the block size: the meter window grows with the rate.
    let mut meter = LevelMeter::with_rate(LEVEL_RATE);
    let mut raw = vec![0.0_f32; 8192 - 8192 % channels.max(1)];
    let mut converted: Vec<f32> = Vec::with_capacity(8192);
    let mut bytes: Vec<u8> = Vec::with_capacity(16384);
    let mut frames: u64 = 0;
    let mut gaps: Vec<(u64, u64)> = Vec::new();
    let mut dropped_seen: u64 = 0;
    let mut dropped_out: u64 = 0;
    let mut last_flush = std::time::Instant::now();
    let mut last_drift = last_flush;
    let mut drift_ms: i64 = 0;
    let mut error: Option<String> = None;
    let mut lost_sent = false;
    let to_output = |source_frames: u64| -> u64 {
        if rate == 16_000 {
            source_frames
        } else {
            source_frames.saturating_mul(16_000) / u64::from(rate)
        }
    };

    loop {
        if shared.fenced.load(Ordering::Acquire) {
            return TrackStats {
                frames,
                dropped_frames: dropped_out,
                gaps,
                drift_ms,
                first_host_ns: shared.first_host_ns.load(Ordering::Relaxed),
                last_host_ns: shared.last_host_ns.load(Ordering::Relaxed),
                error: Some("the track was fenced".to_owned()),
            };
        }
        let stopping = shared.stop.load(Ordering::Acquire);
        loop {
            let available = cons.occupied_len();
            let n = available.min(raw.len());
            let n = n - n % channels.max(1);
            if n == 0 {
                break;
            }
            let popped = cons.pop_slice(&mut raw[..n]);
            converted.clear();
            if converter.push(&raw[..popped], &mut converted).is_err() {
                error.get_or_insert_with(|| "resampling failed".to_owned());
            }
            if !write_samples(
                &mut writer,
                &converted,
                &mut bytes,
                &mut frames,
                &mut meter,
                on_event,
                &mut error,
            ) {
                return finish(
                    &mut writer,
                    frames,
                    dropped_out,
                    gaps,
                    drift_ms,
                    shared,
                    error,
                    "the track was fenced",
                );
            }
        }
        // What the ring refused since the last drain is silence of the same length, written
        // after the audio that was ahead of it: the frame index stays capture order.
        let dropped_now = shared.dropped.load(Ordering::Relaxed);
        if dropped_now > dropped_seen {
            let lost = to_output(dropped_now - dropped_seen);
            dropped_seen = dropped_now;
            if lost > 0 {
                let from = frames;
                write_silence(&mut writer, lost, &mut bytes, &mut error);
                frames = frames.saturating_add(lost);
                dropped_out = dropped_out.saturating_add(lost);
                gaps.push((from, frames));
            }
        }
        if shared.failed.load(Ordering::Acquire) && !lost_sent {
            lost_sent = true;
            on_event(TrackEvent::Lost);
        }
        if last_drift.elapsed() >= DRIFT_EVERY {
            drift_ms = measure_drift(frames, shared);
            last_drift = std::time::Instant::now();
        }
        if last_flush.elapsed() >= FLUSH_AFTER {
            if let Err(e) = writer.flush() {
                error.get_or_insert_with(|| format!("flush failed: {e}"));
            }
            if error.is_none() && shared.checkpoint_enabled.load(Ordering::Acquire) {
                if let Err(e) = writer.get_ref().sync_data() {
                    error.get_or_insert_with(|| format!("checkpoint sync failed: {e}"));
                } else {
                    shared.durable_frames.store(frames, Ordering::Release);
                }
            }
            last_flush = std::time::Instant::now();
        }
        if error.is_some() {
            shared.failed.store(true, Ordering::Release);
            break;
        }
        if stopping {
            break;
        }
        let wake = shared
            .wake
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !shared.stop.load(Ordering::Acquire) {
            let _ = shared.wake_cv.wait_timeout(wake, POLL);
        }
    }

    converted.clear();
    if converter.finish(&mut converted).is_err() {
        error.get_or_insert_with(|| "resampling failed".to_owned());
    }
    write_samples(
        &mut writer,
        &converted,
        &mut bytes,
        &mut frames,
        &mut meter,
        on_event,
        &mut error,
    );
    drift_ms = measure_drift(frames, shared);
    finish(
        &mut writer,
        frames,
        dropped_out,
        gaps,
        drift_ms,
        shared,
        error,
        "the track was fenced",
    )
}

#[allow(clippy::too_many_arguments)]
fn finish(
    writer: &mut BufWriter<File>,
    frames: u64,
    dropped_frames: u64,
    gaps: Vec<(u64, u64)>,
    drift_ms: i64,
    shared: &Arc<Shared>,
    error: Option<String>,
    fenced_reason: &str,
) -> TrackStats {
    let mut error = error;
    // The length is published only after the bytes are on their way: a reader never sees a
    // frame count its file does not hold.
    if let Err(e) = writer.flush() {
        error.get_or_insert_with(|| format!("flush failed: {e}"));
    }
    let file = writer.get_ref();
    if let Err(e) = file.sync_data() {
        error.get_or_insert_with(|| format!("sync failed: {e}"));
    }
    if shared.fenced.load(Ordering::Acquire) {
        error.get_or_insert_with(|| fenced_reason.to_owned());
    }
    if error.is_some() {
        shared.failed.store(true, Ordering::Release);
    }
    // A failed flush can leave fewer complete samples than the converter counted.
    let frames = file
        .metadata()
        .map_or(frames, |meta| frames.min(meta.len() / 2));
    TrackStats {
        frames,
        dropped_frames,
        gaps,
        drift_ms,
        first_host_ns: shared.first_host_ns.load(Ordering::Relaxed),
        last_host_ns: shared.last_host_ns.load(Ordering::Relaxed),
        error,
    }
}

/// Appends 16 kHz samples as s16le. Returns false when the track was fenced mid-write.
#[allow(clippy::too_many_arguments)]
fn write_samples(
    writer: &mut BufWriter<File>,
    samples: &[f32],
    bytes: &mut Vec<u8>,
    frames: &mut u64,
    meter: &mut LevelMeter,
    on_event: &(dyn Fn(TrackEvent) + Send + Sync),
    error: &mut Option<String>,
) -> bool {
    if samples.is_empty() {
        return true;
    }
    bytes.clear();
    bytes.reserve(samples.len() * 2);
    for &sample in samples {
        bytes.extend_from_slice(&to_s16(sample).to_le_bytes());
    }
    if let Err(e) = writer.write_all(bytes) {
        error.get_or_insert_with(|| format!("write failed: {e}"));
        return false;
    }
    *frames = frames.saturating_add(samples.len() as u64);
    meter.feed(samples, |level| on_event(TrackEvent::Level(level)));
    true
}

fn write_silence(
    writer: &mut BufWriter<File>,
    samples: u64,
    bytes: &mut Vec<u8>,
    error: &mut Option<String>,
) {
    const CHUNK: u64 = 4096;
    let mut left = samples;
    bytes.clear();
    bytes.resize(usize::try_from(CHUNK * 2).unwrap_or(8192), 0);
    while left > 0 {
        let take = left.min(CHUNK);
        let len = usize::try_from(take * 2).unwrap_or(bytes.len());
        if let Err(e) = writer.write_all(&bytes[..len]) {
            error.get_or_insert_with(|| format!("write failed: {e}"));
            return;
        }
        left -= take;
    }
}

/// Frames written against the host clock's span: a source whose clock runs fast or slow shows
/// here instead of as a drifting timeline. `0` until a block has arrived.
fn measure_drift(frames: u64, shared: &Shared) -> i64 {
    let first = shared.first_host_ns.load(Ordering::Relaxed);
    let last = shared.last_host_ns.load(Ordering::Relaxed);
    if first == 0 || last < first {
        return 0;
    }
    let captured_ms = i64::try_from(murmur_core::meetings::ms_at_frame(frames)).unwrap_or(0);
    let host_ms = i64::try_from((last - first) / 1_000_000).unwrap_or(i64::MAX);
    captured_ms - host_ms
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Instant;

    fn temp_dir(name: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("murmur-track-{name}-{unique}"));
        std::fs::create_dir_all(&dir).expect("the scratch folder is created");
        dir
    }

    fn read_i16(path: &Path) -> Vec<i16> {
        let bytes = std::fs::read(path).expect("the track file is readable");
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair))
            .collect()
    }

    #[test]
    fn admitted_silent_callbacks_keep_the_track_healthy_until_the_stall_deadline() {
        let dir = temp_dir("capture-health");
        let path = dir.join("mac_audio.pcm");
        let (mut producer, track) =
            Track::open(path, 16_000, 1, Box::new(|_| {})).expect("the track opens");
        let one_second = 1_000_000_000;
        assert!(!track.stalled_at(Duration::from_secs(2), 3 * one_second));
        assert!(track.stalled_at(Duration::from_secs(3), 4 * one_second));

        // Only frames admitted after the start count. Quiet PCM is still real data.
        producer.push(&[0.0; 160], 4 * one_second);
        assert!(!track.stalled_at(Duration::from_secs(3), 4 * one_second));
        assert!(!track.stalled_at(Duration::from_secs(5), 7 * one_second - 1));
        assert!(track.stalled_at(Duration::from_secs(6), 7 * one_second));
        producer.push(&[0.0; 160], 7 * one_second);
        assert!(!track.stalled_at(Duration::from_secs(6), 7 * one_second));

        // A track/converter failure is not hidden behind the grace period.
        producer.set_failed();
        assert!(track.stalled_at(Duration::from_millis(1), 7 * one_second));
        let stats = track.stop(Duration::from_secs(5));
        assert_eq!(stats.frames, 320);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_pushed_block_lands_on_disk_at_sixteen_kilohertz() {
        let dir = temp_dir("basic");
        let path = dir.join("microphone.pcm");
        let (mut producer, track) =
            Track::open(path.clone(), 48_000, 2, Box::new(|_| {})).expect("the track opens");
        let start = host_now_ns();
        let mut input = Vec::new();
        for frame in 0..4_800_u32 {
            let value = (frame as f32 / 4_800.0) * 0.5;
            input.push(value);
            input.push(value);
        }
        producer.push(&input, start);
        let stats = track.stop(Duration::from_secs(5));
        assert_eq!(stats.frames, 1_600, "48 kHz stereo down to 16 kHz mono");
        assert!(stats.error.is_none(), "{stats:?}");
        assert_eq!(stats.first_host_ns, start);
        let samples = read_i16(&path);
        assert_eq!(samples.len(), 1_600);
        assert!(samples.iter().any(|sample| *sample != 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_block_that_does_not_fit_is_silence_of_the_same_length() {
        let dir = temp_dir("overflow");
        let path = dir.join("mac_audio.pcm");
        let (mut producer, track) =
            Track::open(path.clone(), 16_000, 1, Box::new(|_| {})).expect("the track opens");
        // The ring holds four seconds; push ten at once.
        let input = vec![0.25_f32; 16_000 * 10];
        producer.push(&input, host_now_ns());
        let stats = track.stop(Duration::from_secs(5));
        assert!(
            stats.dropped_frames > 0,
            "the ring refused part of the block: {stats:?}"
        );
        assert_eq!(
            stats.frames,
            16_000 * 10,
            "nothing is compressed away: the drop is silence of the same length"
        );
        assert_eq!(stats.gaps.len(), 1, "one gap is recorded: {stats:?}");
        let (from, to) = stats.gaps[0];
        assert!(from > 0, "the audio that fits comes first: {from}");
        assert_eq!(to - from, stats.dropped_frames);
        assert_eq!(to, stats.frames);
        assert_eq!(
            read_i16(&path).len() as u64,
            stats.frames,
            "the file length matches the published frame count"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frames_are_published_only_after_they_are_written() {
        let dir = temp_dir("length");
        let path = dir.join("microphone.pcm");
        let (mut producer, track) =
            Track::open(path.clone(), 16_000, 1, Box::new(|_| {})).expect("the track opens");
        for block in 0..20 {
            // A 20 ms block at a time, then wait for the converter to keep up.
            producer.push(&vec![0.1_f32; 320], host_now_ns());
            let mut spins = 0;
            while read_i16(&path).len() < (block + 1) * 320 && spins < 500 {
                thread::sleep(Duration::from_millis(2));
                spins += 1;
            }
            let written = read_i16(&path).len();
            assert!(
                written >= block * 320,
                "the file never trails the published length: {written}"
            );
        }
        let stats = track.stop(Duration::from_secs(5));
        assert_eq!(read_i16(&path).len() as u64, stats.frames);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn levels_arrive_at_ten_a_second_at_most() {
        let dir = temp_dir("level");
        let path = dir.join("microphone.pcm");
        let levels = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&levels);
        let events = Box::new(move |event: TrackEvent| {
            if matches!(event, TrackEvent::Level(_)) {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        });
        let (mut producer, track) = Track::open(path, 16_000, 1, events).expect("the track opens");
        // A second of audio in 10 ms blocks.
        let start = Instant::now();
        for _ in 0..100 {
            producer.push(&vec![0.5_f32; 160], host_now_ns());
            thread::sleep(Duration::from_millis(1));
        }
        let elapsed = start.elapsed();
        let stats = track.stop(Duration::from_secs(5));
        let count = levels.load(Ordering::Relaxed);
        // The meter's window is in audio frames, not wall time: ten events per second of sound.
        let bound = stats.frames / 1_600 + 1;
        assert!(stats.frames > 0);
        assert!(count <= bound, "{count} level events for {elapsed:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drift_is_measured_against_the_host_clock() {
        let dir = temp_dir("drift");
        let path = dir.join("microphone.pcm");
        let (mut producer, track) =
            Track::open(path, 16_000, 1, Box::new(|_| {})).expect("the track opens");
        let start = host_now_ns();
        producer.push(&vec![0.0_f32; 16_000], start);
        let stats = track.stop(Duration::from_secs(5));
        // The same instant for the first and last block: the frames claim a second the host
        // clock does not show, so the drift reports it.
        assert_eq!(stats.drift_ms, 1_000, "{stats:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stopped_track_refuses_later_writes() {
        let dir = temp_dir("fence");
        let path = dir.join("mac_audio.pcm");
        let (mut producer, track) =
            Track::open(path.clone(), 16_000, 1, Box::new(|_| {})).expect("the track opens");
        producer.push(&vec![0.2_f32; 1_600], host_now_ns());
        let stats = track.stop(Duration::from_secs(5));
        let before = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        producer.push(&vec![0.2_f32; 1_600], host_now_ns());
        thread::sleep(Duration::from_millis(30));
        let after = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        assert_eq!(before, after, "a late block cannot grow a sealed track");
        assert!(stats.frames > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_host_clock_moves_forward() {
        let first = host_now_ns();
        thread::sleep(Duration::from_millis(2));
        assert!(host_now_ns() > first);
    }

    #[test]
    fn the_meter_distinguishes_a_quiet_stream_from_no_callbacks_and_pcm_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir("health");
        let path = root.join("meter.pcm");
        let (mut producer, track) = Track::open(path.clone(), 16_000, 1, Box::new(|_| {})).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(track.stalled(Duration::from_secs(4)));
        producer.push(&[0.0; 1600], host_now_ns());
        assert!(!track.stalled(Duration::from_secs(4)));
        assert_eq!(track.level(), 0.0);
        producer.push(&[0.7; 1600], host_now_ns());
        let until = std::time::Instant::now() + Duration::from_secs(1);
        while track.level() == 0.0 && std::time::Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(track.level() > 0.0);
        producer.set_failed();
        assert!(track.stalled(Duration::from_secs(4)));
        let _ = track.stop(Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&root);
    }
}
