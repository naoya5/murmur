//! The local audio-file decoder. The import worker owns consent and publication.
//!
//! No device, permission request, process launch, original-file write, model or user data.
//! The caller owns an uncommitted, bounded scratch sink and may publish it only on Ok.
//! Native codec work is cooperatively cancelled; a native call that stalls cannot be
//! forcibly interrupted here. It runs only in the one-shot helper in production.

use murmur_core::meetings::{FRAME_HZ, MAX_CAPTURE_MS, frame_at};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioStreamBasicDescription as Asbd};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::mem::{MaybeUninit, size_of};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path};
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const MAX_INPUT_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_PAYLOAD_READ: usize = 8 * 1024 * 1024;
const CHUNK_FRAMES: usize = 8192;
const MAX_CONTAINER_CHUNKS: usize = 4096;
pub(crate) const MAX_TIME: Duration = Duration::from_secs(120);
const PCM: u32 = u32::from_be_bytes(*b"lpcm");
const WAVE: u32 = u32::from_be_bytes(*b"WAVE");
const M4A: u32 = u32::from_be_bytes(*b"m4af");
const AAC: u32 = u32::from_be_bytes(*b"aac ");
const ALAC: u32 = u32::from_be_bytes(*b"alac");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    HelperUnavailable,
    NotLocalFile,
    Changed,
    InvalidFormat,
    InvalidLength,
    Limit,
    Cancelled,
    Timeout,
    Io,
    Codec,
    Sink,
}

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    bytes: u64,
    frames: u64,
    time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            bytes: MAX_INPUT_BYTES,
            frames: frame_at(MAX_CAPTURE_MS),
            time: MAX_TIME,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    device: libc::dev_t,
    inode: libc::ino_t,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

// macOS SDK sys/stat.h SF_DATALESS, and sys/resource.h I/O policy selectors.
// Disable dataless materialization on this thread before *opening* the chosen path,
// not just when reading its contents. Do not change any process-wide setting.
const SF_DATALESS: u32 = 0x4000_0000;
const MATERIALIZE_DATALESS: i32 = 3;
const SCOPE_THREAD: i32 = 1;
const MATERIALIZE_OFF: i32 = 1;
const MATERIALIZE_BASIC_MASK: i32 = 3;

unsafe extern "C" {
    fn getiopolicy_np(kind: i32, scope: i32) -> i32;
    fn setiopolicy_np(kind: i32, scope: i32, policy: i32) -> i32;
}

struct NoMaterialization(i32);

impl NoMaterialization {
    fn enter() -> Result<Self, DecodeError> {
        // SAFETY: public C API, valid SDK selectors, scoped to the current thread.
        let old = unsafe { getiopolicy_np(MATERIALIZE_DATALESS, SCOPE_THREAD) };
        if old < 0 {
            return Err(DecodeError::NotLocalFile);
        }
        let old = old & MATERIALIZE_BASIC_MASK;
        // SAFETY: same selectors, documented policy.
        if unsafe { setiopolicy_np(MATERIALIZE_DATALESS, SCOPE_THREAD, MATERIALIZE_OFF) } != 0 {
            return Err(DecodeError::NotLocalFile);
        }
        Ok(Self(old))
    }
}

impl Drop for NoMaterialization {
    fn drop(&mut self) {
        // SAFETY: restore only our own thread's original policy, obtained above.
        let _ = unsafe { setiopolicy_np(MATERIALIZE_DATALESS, SCOPE_THREAD, self.0) };
    }
}

pub(crate) fn stamp(file: &File) -> Result<Stamp, DecodeError> {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: this File owns a valid descriptor; fstat writes the result on success.
    if unsafe { libc::fstat(file.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(DecodeError::Io);
    }
    // SAFETY: fstat succeeded.
    let s = unsafe { stat.assume_init() };
    if s.st_mode & libc::S_IFMT != libc::S_IFREG || s.st_flags & SF_DATALESS != 0 {
        return Err(DecodeError::NotLocalFile);
    }
    Ok(Stamp {
        device: s.st_dev,
        inode: s.st_ino,
        size: u64::try_from(s.st_size).map_err(|_| DecodeError::InvalidLength)?,
        modified: (s.st_mtime, s.st_mtime_nsec),
        changed: (s.st_ctime, s.st_ctime_nsec),
    })
}

fn require_local_mount(file: &File) -> Result<(), DecodeError> {
    let mut fs = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: valid descriptor; fstatfs initializes on success.
    if unsafe { libc::fstatfs(file.as_raw_fd(), fs.as_mut_ptr()) } != 0 {
        return Err(DecodeError::NotLocalFile);
    }
    // SAFETY: fstatfs succeeded.
    if unsafe { fs.assume_init() }.f_flags & libc::MNT_LOCAL as u32 == 0 {
        return Err(DecodeError::NotLocalFile);
    }
    Ok(())
}

/// Metadata-only identity pin made by an explicitly chosen local-file URL,
/// before the user's processing confirmation. Keeping the event FD alive
/// prevents reuse of the inode. No source bytes are read here.
pub struct Selection {
    path: std::path::PathBuf,
    event: File,
    before: Stamp,
}

pub fn inspect(path: &Path) -> Result<Selection, DecodeError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|component| component == Component::ParentDir)
    {
        return Err(DecodeError::NotLocalFile);
    }
    let _policy = NoMaterialization::enter()?;
    let flags = libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let event = OpenOptions::new()
        .read(true)
        .custom_flags(flags | libc::O_EVTONLY)
        .open(path)
        .map_err(|_| DecodeError::NotLocalFile)?;
    let before = stamp(&event)?;
    require_local_mount(&event)?;
    if before.size == 0 {
        return Err(DecodeError::InvalidLength);
    }
    if before.size > MAX_INPUT_BYTES {
        return Err(DecodeError::Limit);
    }
    Ok(Selection {
        path: path.to_owned(),
        event,
        before,
    })
}

fn open_selected(selection: &Selection, max_bytes: u64) -> Result<(File, Stamp), DecodeError> {
    let before = selection.before;
    if before.size > max_bytes.min(MAX_INPUT_BYTES) {
        return Err(DecodeError::Limit);
    }
    if stamp(&selection.event)? != before {
        return Err(DecodeError::Changed);
    }
    // A user-selected path may have been replaced while the confirmation
    // was visible. Open read-only and prove the descriptor is the same
    // unchanged object BEFORE handing bytes to native callbacks.
    let flags = libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(&selection.path)
        .map_err(|_| DecodeError::NotLocalFile)?;
    require_local_mount(&file)?;
    if stamp(&file)? != before {
        return Err(DecodeError::Changed);
    }
    Ok((file, before))
}

#[cfg(test)]
fn open_local(path: &Path, max_bytes: u64) -> Result<(File, Stamp), DecodeError> {
    open_selected(&inspect(path)?, max_bytes)
}

struct Input<'a> {
    file: File,
    before: Stamp,
    cancelled: &'a AtomicBool,
    started: Instant,
    time: Duration,
    bytes_read: Mutex<u64>,
    // First callback failure is sticky: the native parser cannot conceal it by
    // recovering/returning a generic error or treating it as end of file.
    failed: Mutex<Option<DecodeError>>,
}

impl Input<'_> {
    fn check(&self) -> Result<(), DecodeError> {
        if let Some(error) = *self.failed.lock().map_err(|_| DecodeError::Codec)? {
            return Err(error);
        }
        if self.cancelled.load(Ordering::Acquire) {
            return Err(DecodeError::Cancelled);
        }
        if self.started.elapsed() >= self.time {
            return Err(DecodeError::Timeout);
        }
        if stamp(&self.file)? != self.before {
            return Err(DecodeError::Changed);
        }
        Ok(())
    }

    fn fail(&self, error: DecodeError) {
        if let Ok(mut first) = self.failed.lock()
            && first.is_none()
        {
            *first = Some(error);
        }
    }

    /// The OS read target is supplied either by our own fixed probe buffer or
    /// by AudioFile Services. No Rust slice is formed from native memory.
    unsafe fn read(
        &self,
        offset: u64,
        count: usize,
        buffer: *mut c_void,
    ) -> Result<usize, DecodeError> {
        self.check()?;
        // Also prevent materialization if invoked on a codec-owned thread.
        let _policy = NoMaterialization::enter()?;
        if count > MAX_PAYLOAD_READ || offset > self.before.size {
            return Err(DecodeError::Limit);
        }
        let count = count.min((self.before.size - offset) as usize);
        if count == 0 {
            return Ok(0);
        }
        // Include all probes/metadata re-reads, not only successful decode bytes.
        let budget = self
            .before
            .size
            .saturating_mul(4)
            .saturating_add(1024 * 1024);
        {
            let mut used = self.bytes_read.lock().map_err(|_| DecodeError::Codec)?;
            *used = used
                .checked_add(count as u64)
                .filter(|&n| n <= budget)
                .ok_or(DecodeError::Limit)?;
        }
        // SAFETY: caller supplies at least count writable bytes; offsets and count
        // above are bounded by a 1 GiB regular file; descriptor stays live.
        let got = unsafe { libc::pread(self.file.as_raw_fd(), buffer, count, offset as i64) };
        if got < 0 {
            return Err(DecodeError::Io);
        }
        if got as usize != count {
            // For the bounded local regular file a short read means the input
            // vanished/changed; do not let native code interpret truncated data as EOF.
            return Err(DecodeError::Changed);
        }
        self.check()?;
        Ok(got as usize)
    }

    fn probe<const N: usize>(&self, offset: u64) -> Result<[u8; N], DecodeError> {
        let mut buf = [0; N];
        // SAFETY: fixed buffer is writable for N bytes.
        if unsafe { self.read(offset, N, buf.as_mut_ptr().cast()) }? != N {
            return Err(DecodeError::InvalidLength);
        }
        Ok(buf)
    }
}

// A small top-level size check before giving the file to the native decoder.
// Native codecs may tolerate trailing truncation; don't report partial audio as
// a successful import. This is not a replacement for full codec validation.
struct Container {
    kind: u32,
    wav_data_bytes: Option<u64>,
}

fn container(input: &Input<'_>) -> Result<Container, DecodeError> {
    let head = input.probe::<12>(0)?;
    let len = input.before.size;
    if &head[..4] == b"RIFF" && &head[8..] == b"WAVE" {
        if u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]])) + 8 != len {
            return Err(DecodeError::InvalidLength);
        }
        let mut offset = 12;
        let (mut fmt, mut data) = (false, None);
        for _ in 0..MAX_CONTAINER_CHUNKS {
            if offset == len && fmt && data.is_some() {
                return Ok(Container {
                    kind: WAVE,
                    wav_data_bytes: data,
                });
            }
            let h = input.probe::<8>(offset)?;
            let size = u64::from(u32::from_le_bytes([h[4], h[5], h[6], h[7]]));
            match &h[..4] {
                b"fmt " if !fmt && size >= 16 => fmt = true,
                b"data" if data.is_none() && size > 0 => data = Some(size),
                b"fmt " | b"data" => return Err(DecodeError::InvalidFormat),
                _ => {}
            }
            offset += 8 + size + size % 2;
            if offset > len {
                return Err(DecodeError::InvalidLength);
            }
        }
        return Err(DecodeError::Limit);
    }
    if &head[4..8] != b"ftyp" {
        return Err(DecodeError::InvalidFormat);
    }
    let mut offset = 0;
    let (mut moov, mut mdat) = (false, false);
    for _ in 0..MAX_CONTAINER_CHUNKS {
        if offset == len && moov && mdat {
            return Ok(Container {
                kind: M4A,
                wav_data_bytes: None,
            });
        }
        let h = input.probe::<8>(offset)?;
        let small = u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        let (size, header) = match small {
            0 => (len - offset, 8),
            1 => (u64::from_be_bytes(input.probe::<8>(offset + 8)?), 16),
            n => (n, 8),
        };
        if size < header || size > len - offset {
            return Err(DecodeError::InvalidLength);
        }
        match &h[4..] {
            b"moov" if !moov && size > header => moov = true,
            b"mdat" if size > header => mdat = true,
            b"moov" | b"mdat" => return Err(DecodeError::InvalidFormat),
            _ => {}
        }
        offset += size;
    }
    Err(DecodeError::Limit)
}

type Handle = *mut c_void;
type ReadProc = unsafe extern "C" fn(Handle, i64, u32, Handle, *mut u32) -> i32;
type SizeProc = unsafe extern "C" fn(Handle) -> i64;
type WriteProc = unsafe extern "C" fn(Handle, i64, u32, *const c_void, *mut u32) -> i32;
type SetSizeProc = unsafe extern "C" fn(Handle, i64) -> i32;

// Public AudioFile.h / ExtendedAudioFile.h declarations from the macOS SDK.
// Boolean on this API is UInt8; AudioStreamBasicDescription and AudioBufferList
// come from the workspace's existing generated CoreAudioTypes bindings.
#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioFileOpenWithCallbacks(
        context: Handle,
        read: ReadProc,
        write: Option<WriteProc>,
        size: SizeProc,
        set_size: Option<SetSizeProc>,
        hint: u32,
        file: *mut Handle,
    ) -> i32;
    fn AudioFileClose(file: Handle) -> i32;
    fn AudioFileGetProperty(file: Handle, property: u32, size: *mut u32, value: Handle) -> i32;
    fn ExtAudioFileWrapAudioFileID(file: Handle, writing: u8, extended: *mut Handle) -> i32;
    fn ExtAudioFileDispose(file: Handle) -> i32;
    fn ExtAudioFileGetProperty(file: Handle, property: u32, size: *mut u32, value: Handle) -> i32;
    fn ExtAudioFileSetProperty(file: Handle, property: u32, size: u32, value: *const c_void)
    -> i32;
    fn ExtAudioFileRead(file: Handle, frames: *mut u32, data: *mut AudioBufferList) -> i32;
}

struct AudioFile(Handle);
impl Drop for AudioFile {
    fn drop(&mut self) {
        // SAFETY: successful AudioFileOpen returned this live, uniquely owned handle.
        let _ = unsafe { AudioFileClose(self.0) };
    }
}
struct ExtendedFile(Handle);
impl Drop for ExtendedFile {
    fn drop(&mut self) {
        // SAFETY: successful wrapping returned this live handle. Dispose before
        // dropping AudioFile (which continues to own the underlying file).
        let _ = unsafe { ExtAudioFileDispose(self.0) };
    }
}

unsafe extern "C" fn read_callback(
    context: Handle,
    position: i64,
    count: u32,
    buffer: Handle,
    actual: *mut u32,
) -> i32 {
    if context.is_null() || actual.is_null() || (count != 0 && buffer.is_null()) {
        return -50;
    }
    // SAFETY: context remains live until both native handles are closed. Input
    // only exposes synchronized shared state; AudioFile owns the output pointers.
    let input = unsafe { &*context.cast::<Input<'_>>() };
    unsafe { *actual = 0 };
    let result = u64::try_from(position)
        .map_err(|_| DecodeError::InvalidLength)
        // SAFETY: the AudioFile callback contract supplies count writable bytes.
        .and_then(|offset| unsafe { input.read(offset, count as usize, buffer) });
    match result {
        Ok(n) => {
            // SAFETY: checked non-null, the callback contract supplies one UInt32.
            unsafe { *actual = n as u32 };
            0
        }
        Err(error) => {
            input.fail(error);
            -50
        }
    }
}

unsafe extern "C" fn size_callback(context: Handle) -> i64 {
    if context.is_null() {
        return 0;
    }
    // SAFETY: same live shared context as read_callback.
    let input = unsafe { &*context.cast::<Input<'_>>() };
    match input.check() {
        Ok(()) => input.before.size as i64,
        Err(error) => {
            input.fail(error);
            0
        }
    }
}

fn check_status(input: &Input<'_>, status: i32) -> Result<(), DecodeError> {
    input.check()?;
    if status == 0 {
        Ok(())
    } else {
        Err(DecodeError::Codec)
    }
}

/// Synchronously deliver bounded chunks of mixed mono signed PCM, 16 kHz.
/// On *any* Err the caller must discard the whole uncommitted sink.
/// No native output or source metadata/path survives this call.
#[cfg(test)]
fn decode_selected(
    selection: &Selection,
    limits: Limits,
    cancelled: &AtomicBool,
    sink: impl FnMut(&[i16]) -> Result<(), DecodeError>,
) -> Result<u64, DecodeError> {
    let (file, _) = selection.open_input()?;
    decode_file(file, limits, cancelled, sink)
}

impl Selection {
    pub(crate) fn open_input(&self) -> Result<(File, Stamp), DecodeError> {
        let _policy = NoMaterialization::enter()?;
        open_selected(self, MAX_INPUT_BYTES)
    }
}

pub(crate) fn decode_file(
    file: File,
    limits: Limits,
    cancelled: &AtomicBool,
    mut sink: impl FnMut(&[i16]) -> Result<(), DecodeError>,
) -> Result<u64, DecodeError> {
    let started = Instant::now();
    if cancelled.load(Ordering::Acquire) {
        return Err(DecodeError::Cancelled);
    }
    let time = limits.time.min(MAX_TIME);
    if time.is_zero() {
        return Err(DecodeError::Timeout);
    }
    let max_frames = limits.frames.min(frame_at(MAX_CAPTURE_MS));
    if max_frames == 0 {
        return Err(DecodeError::Limit);
    }
    let _policy = NoMaterialization::enter()?;
    require_local_mount(&file)?;
    let before = stamp(&file)?;
    if before.size == 0 {
        return Err(DecodeError::InvalidLength);
    }
    if before.size > limits.bytes.min(MAX_INPUT_BYTES) {
        return Err(DecodeError::Limit);
    }
    let input = Input {
        file,
        before,
        cancelled,
        started,
        time,
        bytes_read: Mutex::new(0),
        failed: Mutex::new(None),
    };
    let Container {
        kind,
        wav_data_bytes,
    } = container(&input)?;
    // Input is immobile for the duration of the native handles and outlives both.
    let context = ptr::from_ref(&input).cast_mut().cast();
    let mut raw = ptr::null_mut();
    // SAFETY: valid callback signatures, live context, no write or set-size
    // callbacks, output pointer for the handle.
    let status = unsafe {
        AudioFileOpenWithCallbacks(
            context,
            read_callback,
            None,
            size_callback,
            None,
            kind,
            &mut raw,
        )
    };
    if status != 0 || raw.is_null() {
        input.check()?;
        return Err(DecodeError::InvalidFormat);
    }
    let native = AudioFile(raw);
    check_status(&input, status)?;
    let mut detected = 0_u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: live native handle and initialized property/output storage.
    let status = unsafe {
        AudioFileGetProperty(
            native.0,
            u32::from_be_bytes(*b"ffmt"),
            &mut size,
            ptr::from_mut(&mut detected).cast(),
        )
    };
    check_status(&input, status)?;
    if size != size_of::<u32>() as u32 || detected != kind {
        return Err(DecodeError::InvalidFormat);
    }

    let mut extended = ptr::null_mut();
    // SAFETY: wraps a live file, writing=false (Boolean), unique output.
    let status = unsafe { ExtAudioFileWrapAudioFileID(native.0, 0, &mut extended) };
    if status != 0 || extended.is_null() {
        input.check()?;
        return Err(DecodeError::Codec);
    }
    let ext = ExtendedFile(extended);
    check_status(&input, status)?;
    let mut format = MaybeUninit::<Asbd>::uninit();
    let mut size = size_of::<Asbd>() as u32;
    // SAFETY: live extent, correct property buffer size.
    let status = unsafe {
        ExtAudioFileGetProperty(
            ext.0,
            u32::from_be_bytes(*b"ffmt"),
            &mut size,
            format.as_mut_ptr().cast(),
        )
    };
    check_status(&input, status)?;
    if size != size_of::<Asbd>() as u32 {
        return Err(DecodeError::Codec);
    }
    // SAFETY: successful exact-size property read.
    let format = unsafe { format.assume_init() };
    if !matches!((kind, format.mFormatID), (WAVE, PCM) | (M4A, AAC | ALAC))
        || !format.mSampleRate.is_finite()
        || !(8_000.0..=192_000.0).contains(&format.mSampleRate)
        || !matches!(format.mChannelsPerFrame, 1 | 2)
    {
        return Err(DecodeError::InvalidFormat);
    }
    let mut native_frames = 0_i64;
    let mut size = size_of::<i64>() as u32;
    // SAFETY: live extent and correctly sized SInt64 result.
    let status = unsafe {
        ExtAudioFileGetProperty(
            ext.0,
            u32::from_be_bytes(*b"#frm"),
            &mut size,
            ptr::from_mut(&mut native_frames).cast(),
        )
    };
    check_status(&input, status)?;
    if size != size_of::<i64>() as u32 || native_frames <= 0 {
        return Err(DecodeError::InvalidLength);
    }
    // Some native WAV readers silently round a partial PCM frame down.
    // Check the original data chunk length against the validated stream format.
    if let Some(bytes) = wav_data_bytes {
        let bpf = u64::from(format.mBytesPerFrame);
        if bpf == 0 || bytes % bpf != 0 || bytes / bpf != native_frames as u64 {
            return Err(DecodeError::InvalidLength);
        }
    }
    let expected = native_frames as f64 * FRAME_HZ as f64 / format.mSampleRate;
    if expected > max_frames as f64 {
        return Err(DecodeError::Limit);
    }

    // Do not ask the system converter for a mono downmix: some PCM stereo
    // files without a channel layout select only the left channel. Preserve
    // the source channels through resampling, then mix both explicitly.
    let channels = format.mChannelsPerFrame;
    let client = Asbd {
        mSampleRate: FRAME_HZ as f64,
        mFormatID: PCM,
        mFormatFlags: (1 << 2) | (1 << 3), // signed integer, packed, little-endian
        mBytesPerPacket: 2 * channels,
        mFramesPerPacket: 1,
        mBytesPerFrame: 2 * channels,
        mChannelsPerFrame: channels,
        mBitsPerChannel: 16,
        mReserved: 0,
    };
    // SAFETY: client ASBD describes the exact buffer layout below.
    let status = unsafe {
        ExtAudioFileSetProperty(
            ext.0,
            u32::from_be_bytes(*b"cfmt"),
            size_of::<Asbd>() as u32,
            ptr::from_ref(&client).cast(),
        )
    };
    check_status(&input, status)?;
    let mut data = [0_i16; CHUNK_FRAMES * 2];
    let mut mixed = [0_i16; CHUNK_FRAMES];
    let mut total = 0_u64;
    loop {
        input.check()?;
        // Request at most one more frame than the remaining budget so a file that
        // exceeds it cannot appear to finish normally at the cap.
        let mut frames = CHUNK_FRAMES.min((max_frames - total + 1) as usize) as u32;
        let requested = frames;
        let mut buffers = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: channels,
                mDataByteSize: frames * 2 * channels,
                mData: data.as_mut_ptr().cast(),
            }],
        };
        // SAFETY: one interleaved buffer, storage for requested frames with the client ASBD;
        // this ExtAudioFile instance is used only on this worker/thread.
        let status = unsafe { ExtAudioFileRead(ext.0, &mut frames, &mut buffers) };
        check_status(&input, status)?;
        if frames > requested {
            return Err(DecodeError::Codec);
        }
        if frames == 0 {
            break;
        }
        if buffers.mNumberBuffers != 1
            || buffers.mBuffers[0].mData != data.as_mut_ptr().cast()
            || buffers.mBuffers[0].mNumberChannels != channels
            || buffers.mBuffers[0].mDataByteSize != frames * 2 * channels
        {
            return Err(DecodeError::Codec);
        }
        total += u64::from(frames);
        if total > max_frames {
            return Err(DecodeError::Limit);
        }
        let n = frames as usize;
        if channels == 2 {
            for (stereo, mono) in data[..2 * n].as_chunks::<2>().0.iter().zip(&mut mixed[..n]) {
                *mono = ((i32::from(stereo[0]) + i32::from(stereo[1])) / 2) as i16;
            }
            sink(&mixed[..n])?;
        } else {
            sink(&data[..n])?;
        }
    }
    // Native rate conversion can round by a sample; do not silently accept missing
    // packets or a fabricated container duration. No text/PCM publication on error.
    if total == 0 || (total as f64 - expected).abs() > 2.0 {
        return Err(DecodeError::InvalidLength);
    }
    drop(ext);
    drop(native);
    input.check()?;
    Ok(total)
}

#[cfg(test)]
fn decode(
    path: &Path,
    limits: Limits,
    cancelled: &AtomicBool,
    sink: impl FnMut(&[i16]) -> Result<(), DecodeError>,
) -> Result<u64, DecodeError> {
    // A test-only explicit path selection, without the UI.
    if cancelled.load(Ordering::Acquire) {
        return Err(DecodeError::Cancelled);
    }
    decode_selected(&inspect(path)?, limits, cancelled, sink)
}

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;
