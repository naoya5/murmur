//! SOT: meetings
//!
//! What: the pure rules of the Meetings experiment (V1): the two capture sources and their frame
//! clock, the one-at-a-time session state machine and the events it accepts, the limits and
//! retention bounds, the typed warnings and error codes a snapshot carries, the deterministic turn
//! order and the Markdown and subtitles the user exports.
//! Why: a meeting is the first Murmur feature whose capture outlives a dictation (up to an hour,
//! two sources, a shared clock). The timing rules, the budget arithmetic and the text formatting
//! must be testable without a device, a database or a window, and the shell must hold no rule of
//! its own: the runtime owns the transitions, this file owns what they mean.
//! Where: the runtime coordinator is `crates/murmur-runtime/src/meetings.rs`; capture is
//! `adapters/audio.rs` (microphone) and `adapters/system_audio.rs` (Mac playback through public
//! Core Audio taps); the scratch folder and manifest are `crates/murmur-runtime/src/meeting_scratch.rs`;
//! rows are `meetings` / `meeting_turns` in `adapters/store.rs`; the screen is
//! `crates/murmur-app/src/views/meetings.rs`.

mod subtitles;
mod tags;
pub use subtitles::SubtitleFormat;
pub use tags::{MAX_MEETING_TAGS, MeetingTag};

use serde::{Deserialize, Serialize};

use crate::{Language, Millis};

/// Longest capture. A meeting stops normally at the cap, with an explanation.
pub const MAX_CAPTURE_MS: Millis = 60 * 60 * 1000;
/// Scratch cap across every draft, bookkeeping included (256 MiB).
pub const SCRATCH_CAP_BYTES: u64 = 256 * 1024 * 1024;
/// Free disk headroom a start needs, on top of the audio it will write.
pub const DISK_HEADROOM_BYTES: u64 = 1024 * 1024 * 1024;
/// Fixed retention of imported transcripts (and the historical seven-day capture default).
pub const TRANSCRIPT_RETENTION_MS: Millis = 7 * 24 * 60 * 60 * 1000;
/// Completed captured meetings only. Imports and interrupted audio retain their own lifetimes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum CompletedRetention {
    One = 1,
    Three = 3,
    #[default]
    Seven = 7,
    Thirty = 30,
}
impl CompletedRetention {
    pub const OPTIONS: [Self; 4] = [Self::One, Self::Three, Self::Seven, Self::Thirty];
    pub fn from_days(days: u8) -> Option<Self> {
        Self::OPTIONS.into_iter().find(|value| *value as u8 == days)
    }
    pub const fn duration_ms(self) -> u64 {
        self as u64 * 86_400_000
    }
    pub fn cutoff(self, now: i64) -> i64 {
        now.saturating_sub(self.duration_ms() as i64)
    }
    pub fn retains(self, state: RecordState, started: i64, ended: i64, now: i64) -> bool {
        if state == RecordState::Interrupted {
            ended >= now.saturating_sub(AUDIO_RETENTION_MS as i64)
        } else {
            started >= self.cutoff(now)
        }
    }
}
/// How long recoverable audio (an interrupted draft) is kept.
pub const AUDIO_RETENTION_MS: Millis = 24 * 60 * 60 * 1000;
/// Audio the writer may hold before a flush, when the disk keeps up.
pub const FLUSH_TARGET_MS: Millis = 2_000;
/// Longest audio one recognition job may carry.
pub const WINDOW_MAX_MS: Millis = 15_000;
/// Frames per second of a stored track (16 kHz mono, 2 bytes a frame).
pub const FRAME_HZ: u64 = crate::SAMPLE_RATE_HZ as u64;
/// Bytes one frame takes on disk (signed 16-bit little endian).
pub const BYTES_PER_FRAME: u64 = 2;
/// Format/access contract of a captured database row (independent of scratch manifests).
/// A v1 CLI/MCP helper only accepts row version 1 and cannot honor selectable retention.
pub const SCHEMA_VERSION: u32 = 2;
pub const LEGACY_CAPTURE_VERSION: u32 = 1;

/// A persisted utterance ordinal, scoped to the selected meeting. Never a vector index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TurnId(pub u32);

/// The ordinal of a user-placed moment, scoped to the selected meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MarkerId(pub u32);

/// Marker names are local user-entered metadata. An empty name clears the label.
pub fn marker_label(value: &str) -> Option<Option<&str>> {
    let trimmed = value.trim();
    if value.chars().any(|c| {
        c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) || trimmed.len() > 512 || trimmed.chars().count() > 80 {
        return None;
    }
    Some((!trimmed.is_empty()).then_some(trimmed))
}

#[cfg(test)]
#[test]
fn marker_names_are_bounded_single_line_user_metadata() {
    assert_eq!(
        marker_label("  次回の議題 📝  "),
        Some(Some("次回の議題 📝"))
    );
    assert_eq!(marker_label("  "), Some(None));
    assert!(marker_label("a\nb").is_none());
    assert!(marker_label("a\u{202e}b").is_none());
    assert!(marker_label(&"あ".repeat(81)).is_none());
    assert!(marker_label(&"🎉".repeat(80)).is_some());
}

/// The two sources of one meeting. The order is stable and is the tie break of the turn order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The configured microphone: the user's own voice.
    Microphone,
    /// Every sound the Mac plays: the other side, and whatever else is playing.
    MacAudio,
}

impl Source {
    pub const ALL: [Source; 2] = [Source::Microphone, Source::MacAudio];

    /// Stable order, also the tie break when two turns start on the same frame.
    pub fn order(self) -> u8 {
        match self {
            Source::Microphone => 0,
            Source::MacAudio => 1,
        }
    }

    /// The code the database and the scratch manifest store.
    pub fn code(self) -> &'static str {
        match self {
            Source::Microphone => "microphone",
            Source::MacAudio => "mac_audio",
        }
    }

    pub fn from_code(code: &str) -> Option<Source> {
        match code {
            "microphone" => Some(Source::Microphone),
            "mac_audio" => Some(Source::MacAudio),
            _ => None,
        }
    }

    /// Where that source's raw track lives inside the meeting's scratch folder.
    pub fn file_name(self) -> &'static str {
        match self {
            Source::Microphone => "microphone.pcm",
            Source::MacAudio => "mac_audio.pcm",
        }
    }
}

/// A running or finished capture's identity. Opaque: never a title or a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MeetingId(pub u64);

/// A fence: every effect and completion carries the generation it was started for, so a late
/// result after stop, delete or disable cannot resurrect a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Generation(pub u64);

/// The session's state. One owner (the runtime coordinator) moves it; the shell only reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The experiment is off, or the Mac is unsupported: no resources at all.
    Off,
    /// Enabled and supported: starting and the old records are the only things possible.
    Idle,
    /// One or both sources are opening. Both must be ready before any audio is kept.
    Starting,
    Recording,
    /// Sources closed, tracks being sealed.
    Stopping,
    /// Recognition runs on the sealed tracks, one bounded window at a time.
    Processing,
    /// Recognition failed or was cancelled and usable sound remains: the user may retry.
    Interrupted,
}

impl State {
    pub fn is_live(self) -> bool {
        matches!(self, State::Starting | State::Recording | State::Stopping)
    }

    /// Whether a start may begin now.
    pub fn accepts_start(self) -> bool {
        matches!(self, State::Idle | State::Interrupted)
    }
}

/// What one source has done so far while starting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceState {
    Pending,
    Ready,
    Failed,
}

/// Stable error codes a snapshot may carry. The shell localizes them; nothing else is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// macOS is older than 15, or the CPU is not Apple silicon.
    Unsupported,
    /// A dictation, a translation or an annotation holds the microphone.
    Busy,
    MicrophoneUnavailable,
    MicrophoneDenied,
    /// Playback capture is not available at all (the tap could not be made).
    SystemAudioUnavailable,
    /// The user refused the system audio recording permission.
    SystemAudioDenied,
    ModelMissing,
    DiskFull,
    DiskLimit,
    /// A source stopped while recording; the other one carried on.
    SourceLost,
    Shutdown,
    Storage,
    AsrTimeout,
    AsrFailed,
}

impl ErrorCode {
    /// The code the database stores.
    pub fn code(self) -> &'static str {
        match self {
            ErrorCode::Unsupported => "unsupported",
            ErrorCode::Busy => "busy",
            ErrorCode::MicrophoneUnavailable => "microphone_unavailable",
            ErrorCode::MicrophoneDenied => "microphone_denied",
            ErrorCode::SystemAudioUnavailable => "system_audio_unavailable",
            ErrorCode::SystemAudioDenied => "system_audio_denied",
            ErrorCode::ModelMissing => "model_missing",
            ErrorCode::DiskFull => "disk_full",
            ErrorCode::DiskLimit => "disk_limit",
            ErrorCode::SourceLost => "source_lost",
            ErrorCode::Shutdown => "shutdown",
            ErrorCode::Storage => "storage",
            ErrorCode::AsrTimeout => "asr_timeout",
            ErrorCode::AsrFailed => "asr_failed",
        }
    }

    pub fn from_code(code: &str) -> Option<ErrorCode> {
        Some(match code {
            "unsupported" => ErrorCode::Unsupported,
            "busy" => ErrorCode::Busy,
            "microphone_unavailable" => ErrorCode::MicrophoneUnavailable,
            "microphone_denied" => ErrorCode::MicrophoneDenied,
            "system_audio_unavailable" => ErrorCode::SystemAudioUnavailable,
            "system_audio_denied" => ErrorCode::SystemAudioDenied,
            "model_missing" => ErrorCode::ModelMissing,
            "disk_full" => ErrorCode::DiskFull,
            "disk_limit" => ErrorCode::DiskLimit,
            "source_lost" => ErrorCode::SourceLost,
            "shutdown" => ErrorCode::Shutdown,
            "storage" => ErrorCode::Storage,
            "asr_timeout" => ErrorCode::AsrTimeout,
            "asr_failed" => ErrorCode::AsrFailed,
            _ => return None,
        })
    }

    /// Which source the sentence should name, when it is about one.
    pub fn source(self) -> Option<Source> {
        match self {
            ErrorCode::MicrophoneUnavailable | ErrorCode::MicrophoneDenied => {
                Some(Source::Microphone)
            }
            ErrorCode::SystemAudioUnavailable | ErrorCode::SystemAudioDenied => {
                Some(Source::MacAudio)
            }
            _ => None,
        }
    }
}

/// A typed capture warning. Warnings make a record `Partial`; they never hide audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Warning {
    /// Nothing was written for this source during the whole meeting.
    SourceMissing { source: Source },
    /// The source failed at `at_ms` and the other one carried on.
    SourceLost { source: Source, at_ms: Millis },
    /// Frames that never reached the disk: `from_ms` to `to_ms` are silent in the track.
    Gap {
        source: Source,
        from_ms: Millis,
        to_ms: Millis,
    },
    /// The capture reached the one-hour cap and stopped normally.
    CapReached,
}

impl Warning {
    /// The source it concerns, when it concerns one.
    pub fn source(self) -> Option<Source> {
        match self {
            Warning::SourceMissing { source }
            | Warning::SourceLost { source, .. }
            | Warning::Gap { source, .. } => Some(source),
            Warning::CapReached => None,
        }
    }
}

/// One accepted utterance of one track, in the meeting's common clock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    pub source: Source,
    /// First frame of the window the text came from, at [`FRAME_HZ`].
    pub start_frame: u64,
    /// One past the last frame of that window.
    pub end_frame: u64,
    /// Where the text sits among its own source's turns: the tie break after the start frame.
    pub sequence: u32,
    pub text: String,
}

impl Turn {
    pub fn start_ms(&self) -> Millis {
        ms_at_frame(self.start_frame)
    }

    pub fn end_ms(&self) -> Millis {
        ms_at_frame(self.end_frame)
    }
}

/// How a stored record ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordState {
    /// Usable transcript, both sources kept their sound.
    Ready,
    /// Usable transcript, with at least one typed warning (a gap or a lost source).
    Partial,
    /// Recognition did not finish; the audio is recoverable for a while and a retry may work.
    Interrupted,
}

impl RecordState {
    pub fn code(self) -> &'static str {
        match self {
            RecordState::Ready => "ready",
            RecordState::Partial => "partial",
            RecordState::Interrupted => "interrupted",
        }
    }

    pub fn from_code(code: &str) -> Option<RecordState> {
        match code {
            "ready" => Some(RecordState::Ready),
            "partial" => Some(RecordState::Partial),
            "interrupted" => Some(RecordState::Interrupted),
            _ => None,
        }
    }
}

/// What the list shows for one record. No transcript text (G7 keeps words out of every log, and
/// the list never needs them).
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub id: String,
    /// UTC epoch milliseconds when the capture started.
    pub started_at_ms: i64,
    /// Local wall clock end, `started_at_ms` when it never wound down.
    pub ended_at_ms: i64,
    pub duration_ms: Millis,
    /// A stored title, or `None` and the shell words one from the date.
    pub title: Option<String>,
    pub state: RecordState,
    pub language: Language,
    pub model_id: String,
    pub turns: u32,
    pub content_revision: u32,
    pub warnings: Vec<Warning>,
    /// A safe, typed reason for an interruption.
    pub error: Option<ErrorCode>,
}

impl std::fmt::Debug for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Summary")
            .field("id", &self.id)
            .field("started_at_ms", &self.started_at_ms)
            .field("duration_ms", &self.duration_ms)
            .field("state", &self.state)
            .field("language", &self.language)
            .field("model_id", &self.model_id)
            .field("turns", &self.turns)
            .field("warnings", &self.warnings)
            .field("error", &self.error)
            .finish()
    }
}

/// Whether a retry can still work: an interrupted record, audio inside its window, and an
/// installed model. The shell disables the button and explains which part failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RetryCheck {
    pub retryable: bool,
    pub audio_present: bool,
    pub audio_expired: bool,
    pub model_missing: bool,
}

impl RetryCheck {
    pub fn evaluate(
        state: RecordState,
        ended_at_ms: i64,
        now_ms: i64,
        audio_present: bool,
        model_installed: bool,
    ) -> RetryCheck {
        let audio_expired = now_ms.saturating_sub(ended_at_ms) > AUDIO_RETENTION_MS as i64;
        let retryable =
            state == RecordState::Interrupted && audio_present && !audio_expired && model_installed;
        RetryCheck {
            retryable,
            audio_present,
            audio_expired,
            model_missing: !model_installed,
        }
    }
}

/// Frames at `ms`, rounded down (checked: never a panic).
pub fn frame_at(ms: Millis) -> u64 {
    (ms.saturating_mul(FRAME_HZ)) / 1000
}

/// Milliseconds at `frame`, rounded down.
pub fn ms_at_frame(frame: u64) -> Millis {
    (frame.saturating_mul(1000)) / FRAME_HZ
}

/// Bytes one track of `ms` audio takes on disk.
pub fn track_bytes(ms: Millis) -> u64 {
    frame_at(ms).saturating_mul(BYTES_PER_FRAME)
}

/// Bytes both tracks of `ms` audio take on disk.
pub fn meeting_bytes(ms: Millis) -> u64 {
    track_bytes(ms).saturating_mul(Source::ALL.len() as u64)
}

/// Whether a capture of `ms` fits the scratch budget once `used` bytes are already there.
pub fn fits_budget(used: u64, ms: Millis) -> bool {
    used.saturating_add(meeting_bytes(ms)) <= SCRATCH_CAP_BYTES
}

/// The longest capture the remaining budget allows, cut to the cap.
pub fn capture_limit_ms(used: u64) -> Millis {
    if used >= SCRATCH_CAP_BYTES {
        return 0;
    }
    let per_ms = meeting_bytes(1000) / 1000;
    if per_ms == 0 {
        return MAX_CAPTURE_MS;
    }
    let room_ms = (SCRATCH_CAP_BYTES - used) / per_ms;
    room_ms.min(MAX_CAPTURE_MS)
}

/// Orders turns by `(start_frame, source order, sequence)`: the same input always gives the same
/// order, so a rebuilt transcript never reorders a retry.
pub fn order_turns(turns: &mut [Turn]) {
    turns.sort_by(|a, b| {
        a.start_frame
            .cmp(&b.start_frame)
            .then_with(|| a.source.order().cmp(&b.source.order()))
            .then_with(|| a.sequence.cmp(&b.sequence))
    });
}

/// A clock for the transcript: `m:ss`, and `h:mm:ss` past an hour.
pub fn clock(ms: Millis) -> String {
    let total = ms / 1000;
    let (hours, minutes, seconds) = (total / 3600, (total % 3600) / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// The words of a copied transcript. Kept beside the formatter because the labels are part of the
/// stored text's meaning; the screens' own strings live in `crates/murmur-app/src/i18n.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarkdownLabels {
    pub title: &'static str,
    pub date: &'static str,
    pub duration: &'static str,
    pub coverage: &'static str,
    pub microphone: &'static str,
    pub mac_audio: &'static str,
    pub no_gaps: &'static str,
    pub source_missing: &'static str,
    pub source_lost: &'static str,
    pub gap: &'static str,
    pub cap_reached: &'static str,
    pub empty: &'static str,
}

impl MarkdownLabels {
    pub fn english() -> MarkdownLabels {
        MarkdownLabels {
            title: "Meeting",
            date: "Date",
            duration: "Duration",
            coverage: "Coverage",
            microphone: "You / Microphone",
            mac_audio: "Other side / Mac audio",
            no_gaps: "no gaps",
            source_missing: "no audio was kept",
            source_lost: "the source stopped part way",
            gap: "audio missing",
            cap_reached: "stopped at the one hour limit",
            empty: "No speech was recognized in this recording.",
        }
    }

    pub fn japanese() -> MarkdownLabels {
        MarkdownLabels {
            title: "会議",
            date: "日時",
            duration: "長さ",
            coverage: "収録",
            microphone: "自分 / マイク",
            mac_audio: "相手側 / Mac の出力音",
            no_gaps: "欠落なし",
            source_missing: "音声が残っていません",
            source_lost: "途中で止まりました",
            gap: "音声が欠けています",
            cap_reached: "1時間の上限で停止しました",
            empty: "この録音からは発話が認識できませんでした。",
        }
    }

    pub fn for_language(language: Language) -> MarkdownLabels {
        match language {
            Language::Ja => MarkdownLabels::japanese(),
            Language::En => MarkdownLabels::english(),
        }
    }

    pub fn source(self, source: Source) -> &'static str {
        match source {
            Source::Microphone => self.microphone,
            Source::MacAudio => self.mac_audio,
        }
    }
}

/// The transcript the user copies: title, date, duration, coverage, then the turns in order.
///
/// Every turn is a list item whose text lines are indented by two spaces, so a transcript line
/// that starts with `#`, `-` or `1.` stays a line of that turn instead of becoming a heading or a
/// new item of the copied document.
pub fn markdown(
    labels: MarkdownLabels,
    title: &str,
    started_at_local: &str,
    duration_ms: Millis,
    warnings: &[Warning],
    turns: &[Turn],
) -> String {
    let mut out = String::with_capacity(256 + turns.len() * 96);
    out.push_str("# ");
    markdown_literal(&mut out, &one_line(title));
    out.push('\n');
    out.push('\n');
    out.push_str(&format!(
        "- {}: {}\n",
        labels.date,
        one_line(started_at_local)
    ));
    out.push_str(&format!("- {}: {}\n", labels.duration, clock(duration_ms)));
    for source in Source::ALL {
        out.push_str(&format!(
            "- {} ({}): {}\n",
            labels.coverage,
            labels.source(source),
            coverage(labels, warnings, source, duration_ms)
        ));
    }
    out.push('\n');
    if turns.is_empty() {
        out.push_str(labels.empty);
        out.push('\n');
        return out;
    }
    for turn in turns {
        out.push_str(&format!(
            "- [{}] {}\n",
            clock(turn.start_ms()),
            labels.source(turn.source)
        ));
        for line in turn.text.lines() {
            let line = line.trim_end();
            if line.is_empty() {
                out.push('\n');
            } else {
                out.push_str("  ");
                markdown_literal(&mut out, line);
                out.push('\n');
            }
        }
    }
    out
}

/// Recognition and user-edited titles are not markup. Escape the start of every link/image
/// and HTML tag, including reference-style images and wiki embeds. Entities remain readable
/// when rendered, and control characters cannot insert a new Markdown block.
fn markdown_literal(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '[' => out.push_str("&#91;"),
            ']' => out.push_str("&#93;"),
            '\\' => out.push_str("&#92;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
}

/// The coverage sentence of one source.
fn coverage(
    labels: MarkdownLabels,
    warnings: &[Warning],
    source: Source,
    duration_ms: Millis,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let missing = warnings.iter().any(|w| match *w {
        Warning::SourceMissing { source: s } => s == source,
        _ => false,
    });
    if missing {
        parts.push(labels.source_missing.to_owned());
    }
    for warning in warnings {
        match *warning {
            Warning::SourceLost { source: s, at_ms } if s == source => {
                parts.push(format!("{} ({})", labels.source_lost, clock(at_ms)));
            }
            Warning::Gap {
                source: s,
                from_ms,
                to_ms,
            } if s == source => {
                parts.push(format!(
                    "{} {} - {}",
                    labels.gap,
                    clock(from_ms),
                    clock(to_ms)
                ));
            }
            Warning::CapReached => parts.push(labels.cap_reached.to_owned()),
            _ => {}
        }
    }
    if parts.is_empty() {
        format!("{} ({})", labels.no_gaps, clock(duration_ms))
    } else {
        parts.join(", ")
    }
}

/// Collapses a value to one line: a title or a date can never open a Markdown block.
fn one_line(value: &str) -> String {
    let flat: Vec<&str> = value.split_whitespace().collect();
    if flat.is_empty() {
        return "-".to_owned();
    }
    flat.join(" ")
}

/// Where to cut one recognition window out of `samples` (16 kHz mono).
///
/// The last window takes whatever is left. Otherwise the cut lands in the quietest
/// [`SPLIT_SEARCH_MS`] of the tail, at least [`SPLIT_MIN_MS`] into the buffer, so speech that
/// crosses a window boundary is cut at a silence when the recording has one. Nothing is dropped:
/// the next window starts exactly at this cut, and the caller keeps both texts. The answer is
/// deterministic (the first quietest run wins) and never longer than `samples`.
pub fn split_window(samples: &[f32]) -> usize {
    let len = samples.len();
    let nominal = frame_at(SPLIT_NOMINAL_MS) as usize;
    if len <= nominal {
        return len;
    }
    let quiet = frame_at(SPLIT_QUIET_MS) as usize;
    let floor = frame_at(SPLIT_MIN_MS) as usize;
    let search_from = nominal.saturating_sub(quiet).min(len.saturating_sub(quiet));
    let search_to = len.saturating_sub(quiet);
    if search_to <= search_from || quiet == 0 {
        return nominal.min(len);
    }
    let mut best = search_from;
    let mut best_energy = f64::MAX;
    for start in search_from..=search_to {
        let Some(window) = samples.get(start..start + quiet) else {
            break;
        };
        let energy: f64 = window
            .iter()
            .map(|sample| f64::from(*sample) * f64::from(*sample))
            .sum();
        if energy < best_energy {
            best_energy = energy;
            best = start;
        }
    }
    // Cut at the middle of that quiet run, so neither side loses half a syllable.
    let cut = best + quiet / 2;
    cut.clamp(floor.min(len), len)
}

/// Length of the audio one recognition job carries, before the tail search.
pub const SPLIT_NOMINAL_MS: Millis = 12_000;
/// How far past the nominal length the cut may move to find silence.
pub const SPLIT_SEARCH_MS: Millis = 2_000;
/// The quietest run the cut looks for.
pub const SPLIT_QUIET_MS: Millis = 300;
/// Shortest window the cut may leave behind.
pub const SPLIT_MIN_MS: Millis = 8_000;

// ---------------------------------------------------------------------------------------------
// The session state machine.
// ---------------------------------------------------------------------------------------------

/// What the coordinator tells the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The user pressed Start after reading the consent notice.
    Start { id: MeetingId, now_ms: Millis },
    /// One source opened.
    SourceReady { source: Source },
    /// One source could not open. Both are closed; audio is discarded.
    SourceFailed { source: Source, error: ErrorCode },
    /// A source stopped while recording. The other one carries on.
    SourceLost { source: Source, at_ms: Millis },
    /// The user pressed Stop, or the cap was reached.
    Stop,
    /// Both tracks are sealed and a usable prefix exists.
    Sealed,
    /// Both tracks failed to seal and nothing usable is left.
    SealFailed { error: ErrorCode },
    /// Both tracks sealed, usable sound remains, but the run ended early: keep it retryable.
    Draft { error: ErrorCode },
    /// The coordinator began reading the sealed tracks.
    ProcessingStarted,
    /// Recognition finished; results may be committed (possibly an empty transcript).
    Processed,
    /// Recognition failed or was cancelled.
    ProcessFailed { error: ErrorCode },
    /// A record from an earlier run was found and kept as interrupted.
    Recovered,
    /// The user pressed Retry on an interrupted record.
    Retry,
    /// The user deleted the record (or its audio expired).
    Deleted,
    /// The experiment was turned off.
    Disable,
    /// The app is quitting: stop and keep whatever is recoverable.
    Shutdown,
}

/// What the coordinator must do next. `Publish` ends every accepted step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Ask for both sources. The runtime acquires the microphone lease before any permission
    /// prompt, then opens the microphone and the tap.
    OpenSources,
    /// Close both sources and discard what was not committed.
    CloseSources,
    /// Seal both tracks (flush, clamp to whole samples, publish lengths).
    SealTracks,
    /// Release the microphone lease, after both streams are down or fenced.
    ReleaseMicrophone,
    /// Read the sealed tracks and transcribe them, one bounded window at a time.
    StartProcessing,
    /// Commit the meeting and its turns in one transaction, then delete the scratch folder.
    Commit,
    /// Keep the audio and store an interrupted record with a retryable state.
    SaveDraft { error: ErrorCode },
    /// Delete the record and its audio.
    DeleteRecord,
    /// Tell the shell the state moved.
    Publish,
}

/// Why a step changed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    /// The event carries a generation that is not the current one (a late result).
    Stale,
    /// The state does not accept this event.
    NotAllowed,
}

/// The session. One owner; the shell reads [`State`] and never moves it.
#[derive(Debug, Clone)]
pub struct Machine {
    state: State,
    generation: Generation,
    id: Option<MeetingId>,
    started_at_ms: Millis,
    /// What each source has done during the current start.
    sources: [(Source, SourceState); 2],
    warnings: Vec<Warning>,
    /// The one error a snapshot shows, if any.
    error: Option<ErrorCode>,
    /// The longest this capture may run: the cap, or less when the disk budget is tight.
    limit_ms: Millis,
    /// Whether a usable prefix of audio exists.
    audio_usable: bool,
}

impl Machine {
    /// A machine in `state` (usually `Off` or `Idle`).
    pub fn new(state: State) -> Machine {
        Machine {
            state,
            generation: Generation(0),
            id: None,
            started_at_ms: 0,
            sources: [
                (Source::Microphone, SourceState::Pending),
                (Source::MacAudio, SourceState::Pending),
            ],
            warnings: Vec::new(),
            error: None,
            limit_ms: MAX_CAPTURE_MS,
            audio_usable: false,
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn generation(&self) -> Generation {
        self.generation
    }

    pub fn id(&self) -> Option<MeetingId> {
        self.id
    }

    pub fn started_at_ms(&self) -> Millis {
        self.started_at_ms
    }

    pub fn warnings(&self) -> &[Warning] {
        &self.warnings
    }

    pub fn error(&self) -> Option<ErrorCode> {
        self.error
    }

    pub fn limit_ms(&self) -> Millis {
        self.limit_ms
    }

    pub fn source_state(&self, source: Source) -> SourceState {
        match self.sources.iter().find(|(s, _)| *s == source) {
            Some((_, state)) => *state,
            None => SourceState::Pending,
        }
    }

    /// Turns the experiment on or off. Off drops everything live; the audio of a live capture is
    /// discarded (the contract keeps only already-committed or already-sealed material).
    pub fn set_enabled(&mut self, enabled: bool) -> Vec<Effect> {
        if !enabled {
            let effects = self.abort();
            self.state = State::Off;
            let mut effects = effects;
            effects.push(Effect::Publish);
            return effects;
        }
        if self.state == State::Off {
            self.state = State::Idle;
            self.generation = self.next_generation();
            return vec![Effect::Publish];
        }
        Vec::new()
    }

    /// Marks the platform unsupported: the state stops accepting anything but a settings change.
    pub fn set_unsupported(&mut self) -> Vec<Effect> {
        let mut effects = self.abort();
        self.state = State::Off;
        effects.push(Effect::Publish);
        effects
    }

    fn next_generation(&mut self) -> Generation {
        self.generation = Generation(self.generation.0.wrapping_add(1));
        self.generation
    }

    /// Everything a stop of the current session costs, whatever the reason.
    fn abort(&mut self) -> Vec<Effect> {
        match self.state {
            State::Starting | State::Recording => {
                self.audio_usable = false;
                vec![Effect::CloseSources, Effect::ReleaseMicrophone]
            }
            State::Stopping => vec![Effect::ReleaseMicrophone],
            State::Processing | State::Interrupted => {
                self.audio_usable = false;
                vec![Effect::CloseSources, Effect::ReleaseMicrophone]
            }
            State::Off | State::Idle => Vec::new(),
        }
    }

    /// Feeds one event in. `generation` is the fence the caller holds; a stale one is rejected.
    pub fn step(&mut self, generation: Generation, event: Event) -> Result<Vec<Effect>, Rejection> {
        // Disable and shutdown are always allowed, whatever the fence: they are about the whole
        // feature rather than about one session.
        match event {
            Event::Disable => {
                let effects = self.abort();
                self.state = State::Off;
                self.id = None;
                self.warnings.clear();
                self.error = None;
                let mut effects = effects;
                effects.push(Effect::Publish);
                return Ok(effects);
            }
            Event::Shutdown => {
                let effects = self.abort();
                self.state = State::Off;
                let mut effects = effects;
                effects.push(Effect::Publish);
                return Ok(effects);
            }
            _ if generation != self.generation => return Err(Rejection::Stale),
            _ => {}
        }
        let effects = match (self.state, event) {
            (State::Idle | State::Interrupted, Event::Start { id, now_ms }) => {
                let generation = self.next_generation();
                self.id = Some(id);
                self.started_at_ms = now_ms;
                self.warnings.clear();
                self.error = None;
                self.audio_usable = false;
                for (_, state) in self.sources.iter_mut() {
                    *state = SourceState::Pending;
                }
                self.state = State::Starting;
                let _ = generation;
                vec![Effect::OpenSources]
            }
            (State::Starting, Event::SourceReady { source }) => {
                self.set_source(source, SourceState::Ready);
                if self.both_sources_ready() {
                    // Both streams are live: from here audio is kept on both tracks.
                    self.state = State::Recording;
                }
                vec![Effect::Publish]
            }
            (State::Starting, Event::SourceFailed { source, error }) => {
                self.set_source(source, SourceState::Failed);
                self.error = Some(error);
                self.id = None;
                self.state = State::Idle;
                // Never a quiet microphone-only session.
                vec![
                    Effect::CloseSources,
                    Effect::ReleaseMicrophone,
                    Effect::Publish,
                ]
            }
            (State::Recording, Event::SourceLost { source, at_ms }) => {
                if self.source_state(source) == SourceState::Failed {
                    return Ok(Vec::new());
                }
                self.set_source(source, SourceState::Failed);
                push_warning(&mut self.warnings, Warning::SourceLost { source, at_ms });
                vec![Effect::Publish]
            }
            (State::Recording, Event::Stop) => {
                self.state = State::Stopping;
                vec![Effect::SealTracks, Effect::Publish]
            }
            (State::Starting, Event::Stop) => {
                // Stopped before both sources were up: nothing usable was kept.
                self.id = None;
                self.state = State::Idle;
                vec![
                    Effect::CloseSources,
                    Effect::ReleaseMicrophone,
                    Effect::Publish,
                ]
            }
            (State::Stopping, Event::Sealed) => {
                self.audio_usable = true;
                self.state = State::Processing;
                vec![
                    Effect::ReleaseMicrophone,
                    Effect::StartProcessing,
                    Effect::Publish,
                ]
            }
            (State::Stopping, Event::SealFailed { error }) => {
                self.error = Some(error);
                self.audio_usable = false;
                self.id = None;
                self.state = State::Idle;
                vec![Effect::ReleaseMicrophone, Effect::Publish]
            }
            (State::Stopping, Event::Draft { error }) => {
                self.error = Some(error);
                self.audio_usable = true;
                self.state = State::Interrupted;
                vec![
                    Effect::ReleaseMicrophone,
                    Effect::SaveDraft { error },
                    Effect::Publish,
                ]
            }
            (State::Processing, Event::ProcessingStarted) => Vec::new(),
            (State::Processing, Event::Processed) => {
                self.state = State::Idle;
                self.id = None;
                vec![Effect::Commit, Effect::Publish]
            }
            (State::Processing, Event::ProcessFailed { error }) => {
                if self.audio_usable {
                    self.error = Some(error);
                    self.state = State::Interrupted;
                    vec![Effect::SaveDraft { error }, Effect::Publish]
                } else {
                    self.error = Some(error);
                    self.state = State::Idle;
                    self.id = None;
                    vec![Effect::Publish]
                }
            }
            (State::Idle | State::Interrupted, Event::Retry) => {
                // A recovered row can be retried before the first new capture. Each attempt
                // owns a fresh fence, including retries of another language's older meeting.
                self.next_generation();
                self.audio_usable = true;
                self.warnings.clear();
                self.state = State::Processing;
                self.error = None;
                vec![Effect::StartProcessing, Effect::Publish]
            }
            (State::Interrupted, Event::Deleted) => {
                self.state = State::Idle;
                self.id = None;
                self.audio_usable = false;
                vec![Effect::DeleteRecord, Effect::Publish]
            }
            (State::Idle, Event::Recovered) => {
                // An interrupted record from an earlier run stays a record; the live machine
                // only reports it.
                vec![Effect::Publish]
            }
            (State::Idle, Event::Deleted) => vec![Effect::DeleteRecord, Effect::Publish],
            _ => return Err(Rejection::NotAllowed),
        };
        Ok(effects)
    }

    fn set_source(&mut self, source: Source, state: SourceState) {
        for (candidate, current) in self.sources.iter_mut() {
            if *candidate == source {
                *current = state;
            }
        }
    }

    fn both_sources_ready(&self) -> bool {
        self.sources
            .iter()
            .all(|(_, state)| *state == SourceState::Ready)
    }

    /// Records that the budget allowed only `limit_ms`. A start uses it to cap the capture.
    pub fn set_limit(&mut self, limit_ms: Millis) {
        self.limit_ms = limit_ms.min(MAX_CAPTURE_MS);
    }
}

/// Adds a warning once: a source that failed twice reports the first failure only.
fn push_warning(warnings: &mut Vec<Warning>, warning: Warning) {
    if warnings.contains(&warning) {
        return;
    }
    warnings.push(warning);
}

/// Whether a record with these warnings is `Partial`.
pub fn partial(warnings: &[Warning]) -> bool {
    !warnings.is_empty()
}

/// The state a committed record gets.
pub fn record_state(warnings: &[Warning]) -> RecordState {
    if partial(warnings) {
        RecordState::Partial
    } else {
        RecordState::Ready
    }
}

/// The default title, from the local date and time of the start. The shell localizes it; this is
/// the stable English form used by tests and by the stored copy when a reader has no locale.
pub fn default_title(started_at_local: &str) -> String {
    format!("Meeting {}", started_at_local.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(machine: &mut Machine, now_ms: u64) -> Generation {
        let generation = machine.generation();
        let effects = machine
            .step(
                generation,
                Event::Start {
                    id: MeetingId(7),
                    now_ms,
                },
            )
            .expect("a start from idle is allowed");
        assert!(effects.contains(&Effect::OpenSources));
        machine.generation()
    }

    fn recording(machine: &mut Machine) -> Generation {
        let generation = started(machine, 1_000);
        for source in Source::ALL {
            machine
                .step(generation, Event::SourceReady { source })
                .expect("a source may come up while starting");
        }
        assert_eq!(machine.state(), State::Recording);
        machine.generation()
    }

    #[test]
    fn off_is_the_default_and_holds_no_session() {
        let mut machine = Machine::new(State::Off);
        assert_eq!(machine.state(), State::Off);
        let generation = machine.generation();
        assert_eq!(
            machine.step(
                generation,
                Event::Start {
                    id: MeetingId(1),
                    now_ms: 0
                }
            ),
            Err(Rejection::NotAllowed)
        );
        let effects = machine.set_enabled(true);
        assert_eq!(effects, vec![Effect::Publish]);
        assert_eq!(machine.state(), State::Idle);
    }

    #[test]
    fn both_sources_are_required_before_recording() {
        let mut machine = Machine::new(State::Idle);
        let generation = started(&mut machine, 0);
        machine
            .step(
                generation,
                Event::SourceReady {
                    source: Source::Microphone,
                },
            )
            .expect("the microphone may come up first");
        assert_eq!(
            machine.state(),
            State::Starting,
            "one source is not a recording"
        );
        machine
            .step(
                generation,
                Event::SourceReady {
                    source: Source::MacAudio,
                },
            )
            .expect("the tap may come up second");
        assert_eq!(machine.state(), State::Recording);
    }

    #[test]
    fn a_failed_source_closes_both_and_discards_the_audio() {
        let mut machine = Machine::new(State::Idle);
        let generation = started(&mut machine, 0);
        machine
            .step(
                generation,
                Event::SourceReady {
                    source: Source::Microphone,
                },
            )
            .expect("the microphone came up");
        let effects = machine
            .step(
                generation,
                Event::SourceFailed {
                    source: Source::MacAudio,
                    error: ErrorCode::SystemAudioUnavailable,
                },
            )
            .expect("a failure while starting is allowed");
        assert_eq!(machine.state(), State::Idle);
        assert_eq!(machine.error(), Some(ErrorCode::SystemAudioUnavailable));
        assert!(effects.contains(&Effect::CloseSources));
        assert!(effects.contains(&Effect::ReleaseMicrophone));
        assert_eq!(machine.id(), None);
    }

    #[test]
    fn losing_one_source_warns_and_keeps_the_other() {
        let mut machine = Machine::new(State::Idle);
        let generation = recording(&mut machine);
        machine
            .step(
                generation,
                Event::SourceLost {
                    source: Source::MacAudio,
                    at_ms: 4_000,
                },
            )
            .expect("a loss while recording is allowed");
        assert_eq!(machine.state(), State::Recording);
        assert_eq!(
            machine.warnings(),
            &[Warning::SourceLost {
                source: Source::MacAudio,
                at_ms: 4_000
            }]
        );
        assert!(record_state(machine.warnings()) == RecordState::Partial);
    }

    #[test]
    fn stop_is_idempotent_and_stale_events_do_nothing() {
        let mut machine = Machine::new(State::Idle);
        let generation = recording(&mut machine);
        let effects = machine
            .step(generation, Event::Stop)
            .expect("stop while recording");
        assert!(effects.contains(&Effect::SealTracks));
        assert_eq!(machine.state(), State::Stopping);
        assert_eq!(
            machine.step(generation, Event::Stop),
            Err(Rejection::NotAllowed),
            "a second stop changes nothing"
        );
        // A completion from an earlier generation is stale.
        let stale = Generation(generation.0.wrapping_sub(1));
        assert_eq!(machine.step(stale, Event::Sealed), Err(Rejection::Stale));
        assert_eq!(machine.state(), State::Stopping);
    }

    #[test]
    fn a_failed_processing_keeps_a_retryable_draft() {
        let mut machine = Machine::new(State::Idle);
        let generation = recording(&mut machine);
        machine.step(generation, Event::Stop).expect("stop");
        machine.step(generation, Event::Sealed).expect("sealed");
        assert_eq!(machine.state(), State::Processing);
        let effects = machine
            .step(
                generation,
                Event::ProcessFailed {
                    error: ErrorCode::AsrFailed,
                },
            )
            .expect("a failed processing is allowed");
        assert!(effects.contains(&Effect::SaveDraft {
            error: ErrorCode::AsrFailed
        }));
        assert_eq!(machine.state(), State::Interrupted);
        machine
            .step(generation, Event::Retry)
            .expect("a retry takes the draft back to processing");
        assert_eq!(machine.state(), State::Processing);
    }

    #[test]
    fn a_committed_meeting_returns_to_idle_and_keeps_its_generation() {
        let mut machine = Machine::new(State::Idle);
        let generation = recording(&mut machine);
        machine.step(generation, Event::Stop).expect("stop");
        machine.step(generation, Event::Sealed).expect("sealed");
        let effects = machine
            .step(generation, Event::Processed)
            .expect("a finished processing commits");
        assert!(effects.contains(&Effect::Commit));
        assert_eq!(machine.state(), State::Idle);
        assert_eq!(machine.generation(), generation);
    }

    #[test]
    fn a_sealed_capture_releases_the_microphone_before_processing() {
        let mut machine = Machine::new(State::Idle);
        let generation = recording(&mut machine);
        machine.step(generation, Event::Stop).expect("stop");
        let effects = machine.step(generation, Event::Sealed).expect("sealed");
        let release = effects
            .iter()
            .position(|effect| *effect == Effect::ReleaseMicrophone)
            .expect("the lease is released");
        let process = effects
            .iter()
            .position(|effect| *effect == Effect::StartProcessing)
            .expect("processing starts");
        assert!(release < process, "the lease goes before the next job");
    }

    #[test]
    fn disabling_drops_a_live_capture_and_stops_accepting_events() {
        let mut machine = Machine::new(State::Idle);
        let generation = recording(&mut machine);
        let effects = machine
            .step(generation, Event::Disable)
            .expect("disable is always allowed");
        assert!(effects.contains(&Effect::CloseSources));
        assert_eq!(machine.state(), State::Off);
        let next = machine.generation();
        assert_eq!(
            machine.step(
                next,
                Event::Start {
                    id: MeetingId(2),
                    now_ms: 0
                }
            ),
            Err(Rejection::NotAllowed)
        );
    }

    #[test]
    fn the_frame_clock_round_trips_and_never_overflows() {
        assert_eq!(frame_at(1_000), 16_000);
        assert_eq!(ms_at_frame(16_000), 1_000);
        assert_eq!(frame_at(MAX_CAPTURE_MS), 57_600_000);
        assert_eq!(ms_at_frame(frame_at(59_999)), 59_999);
        // Both conversions saturate instead of overflowing.
        assert_eq!(frame_at(Millis::MAX), Millis::MAX / 1000);
        assert!(ms_at_frame(u64::MAX) > 0);
    }

    #[test]
    fn the_budget_allows_a_full_hour_and_then_some() {
        // Two raw mono s16 tracks at 16 kHz: about 220 MiB for an hour.
        let hour = meeting_bytes(MAX_CAPTURE_MS);
        assert!((230_000_000..=232_000_000).contains(&hour), "{hour}");
        assert!(fits_budget(0, MAX_CAPTURE_MS));
        assert!(!fits_budget(SCRATCH_CAP_BYTES - 1, MAX_CAPTURE_MS));
        assert_eq!(capture_limit_ms(0), MAX_CAPTURE_MS);
        assert_eq!(capture_limit_ms(SCRATCH_CAP_BYTES), 0);
        let tight = capture_limit_ms(SCRATCH_CAP_BYTES - meeting_bytes(10 * 60 * 1000));
        assert!(tight <= 10 * 60 * 1000 + 1, "{tight}");
    }

    #[test]
    fn turns_order_by_start_then_source_then_sequence() {
        let mut turns = vec![
            Turn {
                source: Source::MacAudio,
                start_frame: 32_000,
                end_frame: 48_000,
                sequence: 0,
                text: "other".into(),
            },
            Turn {
                source: Source::Microphone,
                start_frame: 16_000,
                end_frame: 32_000,
                sequence: 1,
                text: "second mic".into(),
            },
            Turn {
                source: Source::Microphone,
                start_frame: 16_000,
                end_frame: 32_000,
                sequence: 0,
                text: "first mic".into(),
            },
        ];
        order_turns(&mut turns);
        let texts: Vec<&str> = turns.iter().map(|turn| turn.text.as_str()).collect();
        assert_eq!(texts, ["first mic", "second mic", "other"]);
        // Ordering is stable across a rebuild.
        let before: Vec<String> = turns.iter().map(|t| t.text.clone()).collect();
        order_turns(&mut turns);
        let after: Vec<String> = turns.iter().map(|t| t.text.clone()).collect();
        assert_eq!(before, after);
    }

    #[test]
    fn a_window_cuts_at_the_quietest_point_of_its_tail() {
        let rate = FRAME_HZ as usize;
        // 14 s of loud speech with a quiet 300 ms run at 12.5 s (inside the search).
        let mut samples = vec![0.5_f32; rate * 14];
        let quiet_at = rate * 12 + rate / 2;
        for sample in &mut samples[quiet_at..quiet_at + rate * 3 / 10] {
            *sample = 0.0;
        }
        let cut = split_window(&samples);
        assert!(
            (quiet_at..=quiet_at + rate * 3 / 10).contains(&cut),
            "{cut} is not in the quiet run at {quiet_at}"
        );
        assert!(cut <= samples.len());
        // Deterministic: the same input gives the same cut.
        assert_eq!(cut, split_window(&samples));
    }

    #[test]
    fn a_short_tail_is_taken_whole_and_a_long_one_never_exceeds_itself() {
        let rate = FRAME_HZ as usize;
        let short = vec![0.1_f32; rate * 5];
        assert_eq!(split_window(&short), short.len());
        let long = vec![0.1_f32; rate * 20];
        let cut = split_window(&long);
        assert!(cut >= frame_at(SPLIT_MIN_MS) as usize, "{cut}");
        assert!(cut <= long.len(), "{cut}");
        // A window never carries more than the nominal length plus the tail search.
        assert!(cut <= frame_at(SPLIT_NOMINAL_MS + SPLIT_SEARCH_MS) as usize + 1);
        assert!(split_window(&[]) == 0);
    }

    #[test]
    fn overlapping_turns_are_kept_independently() {
        let mut turns = vec![
            Turn {
                source: Source::Microphone,
                start_frame: 0,
                end_frame: 16_000,
                sequence: 0,
                text: "hello".into(),
            },
            Turn {
                source: Source::MacAudio,
                start_frame: 0,
                end_frame: 16_000,
                sequence: 0,
                text: "hi there".into(),
            },
        ];
        order_turns(&mut turns);
        assert_eq!(turns.len(), 2, "similar text on two tracks is not merged");
    }

    #[test]
    fn the_clock_handles_minutes_and_hours() {
        assert_eq!(clock(0), "0:00");
        assert_eq!(clock(7_000), "0:07");
        assert_eq!(clock(59_999), "0:59");
        assert_eq!(clock(60_000), "1:00");
        assert_eq!(clock(3_599_000), "59:59");
        assert_eq!(clock(3_600_000), "1:00:00");
        assert_eq!(clock(MAX_CAPTURE_MS), "1:00:00");
    }

    #[test]
    fn markdown_keeps_transcript_lines_out_of_the_structure() {
        let turns = vec![
            Turn {
                source: Source::Microphone,
                start_frame: 0,
                end_frame: 16_000,
                sequence: 0,
                text: "# not a heading\n- not an item\n1. not a list".into(),
            },
            Turn {
                source: Source::MacAudio,
                start_frame: 24_000,
                end_frame: 40_000,
                sequence: 0,
                text: "reply".into(),
            },
        ];
        let text = markdown(
            MarkdownLabels::english(),
            "Release check",
            "2026-05-04 10:12",
            90_000,
            &[],
            &turns,
        );
        assert!(text.starts_with("# Release check\n"));
        assert!(text.contains("- Date: 2026-05-04 10:12"));
        assert!(text.contains("- Duration: 1:30"));
        assert!(text.contains("- [0:00] You / Microphone\n  # not a heading\n"));
        assert!(text.contains("  - not an item"));
        assert!(
            text.contains("  \u{31}. not a list"),
            "digits stay indented"
        );
        assert!(text.contains("- [0:01] Other side / Mac audio\n  reply"));
        // Only the title line and the turn labels start a block.
        let headings: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("# ") || line.starts_with("## "))
            .collect();
        assert_eq!(headings, ["# Release check"]);
    }

    #[test]
    fn markdown_keeps_untrusted_titles_and_turns_from_loading_remote_images() {
        let turns = [Turn {
            source: Source::Microphone, start_frame: 0, end_frame: 16_000, sequence: 0,
            text: "予定 ![badge](https://example.invalid/b)\r<img src='//example.invalid/x'>\n![[private]]".into(),
        }];
        let doc = markdown(
            MarkdownLabels::english(),
            "<img src=x> ![a][b]",
            "2026-01-01",
            1000,
            &[],
            &turns,
        );
        assert!(!doc.contains("!["));
        assert!(!doc.contains("<img"));
        assert!(!doc.contains('\r'));
        assert!(doc.contains("予定 !&#91;badge&#93;"));
        assert!(doc.contains("&lt;img"));
    }

    #[test]
    fn markdown_localizes_and_reports_coverage() {
        let warnings = [
            Warning::SourceLost {
                source: Source::MacAudio,
                at_ms: 61_000,
            },
            Warning::Gap {
                source: Source::Microphone,
                from_ms: 2_000,
                to_ms: 3_500,
            },
            Warning::CapReached,
        ];
        let text = markdown(
            MarkdownLabels::japanese(),
            "定例",
            "2026-05-04 10:12",
            MAX_CAPTURE_MS,
            &warnings,
            &[],
        );
        assert!(text.starts_with("# 定例\n"));
        assert!(text.contains("- 日時: 2026-05-04 10:12"));
        assert!(text.contains("- 長さ: 1:00:00"));
        assert!(text.contains("- 収録 (自分 / マイク): 音声が欠けています 0:02 - 0:03"));
        assert!(text.contains("途中で止まりました (1:01)"));
        assert!(text.contains("1時間の上限で停止しました"));
        assert!(text.contains("この録音からは発話が認識できませんでした。"));
    }

    #[test]
    fn a_missing_source_says_so_and_a_clean_one_says_no_gaps() {
        let warnings = [Warning::SourceMissing {
            source: Source::Microphone,
        }];
        let text = markdown(
            MarkdownLabels::english(),
            "Call",
            "2026-05-04 10:12",
            10_000,
            &warnings,
            &[],
        );
        assert!(text.contains("You / Microphone): no audio was kept"));
        assert!(text.contains("Other side / Mac audio): no gaps (0:10)"));
    }

    #[test]
    fn a_title_with_a_newline_cannot_open_a_block() {
        let text = markdown(
            MarkdownLabels::english(),
            "line one\n# injected",
            "2026-05-04 10:12",
            1_000,
            &[],
            &[],
        );
        assert!(text.starts_with("# line one # injected\n"));
    }

    #[test]
    fn a_retry_needs_a_draft_inside_the_audio_window_and_a_model() {
        let now = 10 * AUDIO_RETENTION_MS as i64;
        assert!(
            !RetryCheck::evaluate(RecordState::Ready, now, now, true, true).retryable,
            "a finished record has nothing to retry"
        );
        assert!(RetryCheck::evaluate(RecordState::Interrupted, now, now, true, true).retryable);
        let expired = RetryCheck::evaluate(
            RecordState::Interrupted,
            now - AUDIO_RETENTION_MS as i64 - 1,
            now,
            true,
            true,
        );
        assert!(expired.audio_expired);
        assert!(!expired.retryable);
        let model = RetryCheck::evaluate(RecordState::Interrupted, now, now, true, false);
        assert!(model.model_missing);
        assert!(!model.retryable);
        let gone = RetryCheck::evaluate(RecordState::Interrupted, now, now, false, true);
        assert!(!gone.audio_present);
        assert!(!gone.retryable);
    }

    #[test]
    fn a_warning_is_recorded_once() {
        let mut warnings = Vec::new();
        let lost = Warning::SourceLost {
            source: Source::Microphone,
            at_ms: 1_000,
        };
        push_warning(&mut warnings, lost);
        push_warning(&mut warnings, lost);
        assert_eq!(warnings.len(), 1);
        assert!(partial(&warnings));
        assert_eq!(record_state(&warnings), RecordState::Partial);
        assert_eq!(record_state(&[]), RecordState::Ready);
    }

    #[test]
    fn error_codes_round_trip_and_name_their_source() {
        for code in [
            ErrorCode::Unsupported,
            ErrorCode::Busy,
            ErrorCode::MicrophoneDenied,
            ErrorCode::SystemAudioUnavailable,
            ErrorCode::DiskLimit,
            ErrorCode::AsrTimeout,
        ] {
            assert_eq!(ErrorCode::from_code(code.code()), Some(code));
        }
        assert_eq!(
            ErrorCode::MicrophoneDenied.source(),
            Some(Source::Microphone)
        );
        assert_eq!(
            ErrorCode::SystemAudioDenied.source(),
            Some(Source::MacAudio)
        );
        assert_eq!(ErrorCode::Busy.source(), None);
        for source in Source::ALL {
            assert_eq!(Source::from_code(source.code()), Some(source));
            assert!(source.file_name().ends_with(".pcm"));
        }
        for state in [
            RecordState::Ready,
            RecordState::Partial,
            RecordState::Interrupted,
        ] {
            assert_eq!(RecordState::from_code(state.code()), Some(state));
        }
    }

    #[test]
    fn the_default_title_carries_the_date() {
        assert_eq!(
            default_title("2026-05-04 10:12"),
            "Meeting 2026-05-04 10:12"
        );
    }

    #[test]
    fn recovered_retry_owns_the_lane_without_blocking_future_recordings() {
        let mut machine = Machine::new(State::Idle);
        let initial = machine.generation();
        machine.step(initial, Event::Retry).unwrap();
        let attempt = machine.generation();
        assert_ne!(attempt, initial);
        assert_eq!(machine.state(), State::Processing);
        assert!(machine.step(attempt, Event::Retry).is_err());
        machine
            .step(
                attempt,
                Event::ProcessFailed {
                    error: ErrorCode::AsrFailed,
                },
            )
            .unwrap();
        assert_eq!(machine.state(), State::Interrupted);
        assert!(machine.state().accepts_start());
        let live = recording(&mut machine);
        assert_ne!(attempt, live);
        assert_eq!(
            machine.step(attempt, Event::Processed),
            Err(Rejection::Stale)
        );
        let source = Source::Microphone;
        for at_ms in [1_000, 2_000, 3_000] {
            machine
                .step(live, Event::SourceLost { source, at_ms })
                .unwrap();
        }
        assert_eq!(
            machine.warnings(),
            &[Warning::SourceLost {
                source,
                at_ms: 1_000
            }]
        );
    }
}
