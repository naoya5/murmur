//! The recording pill: what Murmur shows while it listens, thinks and delivers.
//!
//! A port of `src/pill/Pill.tsx` to Rune. The window is a non-activating panel over the desktop
//! (see [`configured`]); inside it the capsule springs between widths as the content changes, and
//! nothing but the capsule takes a click. The states are [`PillView`]'s, the labels are the pill's
//! part of `src/i18n.ts`, and the clock and the countdown follow `src/pill/countdown.ts`.
//!
//! The pill never holds state the runtime owns: [`Pill`] is a copy of the last [`PillSnapshot`]
//! pushed through `RuntimeHost::pill_state`, plus the input levels the waveform draws and the
//! clock the breathing wave and the countdown read. A click goes back to the controller as
//! `Event::PillClicked`, exactly as the Tauri page's `pillClicked` command does.
//!
//! The look is CSS's: a warm-white capsule over native Liquid Glass, ember accents, a lit hairline
//! rim and a pulsing red dot. Murmur pins its windows to the dark appearance, so there is one
//! palette and `cx.system_dark()` is not consulted.

use murmur_core::Language;
use murmur_core::refine::RefineKind;
use murmur_core::session::{
    AnnotationsRefusal, CaptureError, CopyReason, DeliveryOutcome, FailureKind, Notice, PillView,
};
use murmur_core::settings::UiLanguage;
use murmur_runtime::host::{AnnotationPill, PillSnapshot};
use rune::{Color, Cx, El, Shadow, Spring, SystemMaterial, TextStyle, col, el, row, text};

/// The overlay window in points: room for the widest capsule plus the glow, on every side. The
/// window never changes size (only the capsule inside it does), so showing the pill costs nothing
/// but a panel.
pub const WINDOW: (f32, f32) = (560.0, 96.0);
/// Capsule height in points; the corner radius is half of it.
pub const CAPSULE_HEIGHT: f32 = 40.0;
/// Gap between the capsule and the bottom of the visible screen area, in points.
pub const MARGIN: f32 = 20.0;
/// Waveform bars while recording, as `BAR_COUNT` in `Pill.tsx`.
pub const BAR_COUNT: usize = 16;
/// Waveform bars while a step runs: the wave takes the dot's and clock's place (28 in the page).
const BREATHE_BARS: usize = 28;
/// The wave's width: live levels, or the swelling one.
const WAVE_WIDTH: f32 = 70.0;
const BREATHE_WIDTH: f32 = 138.0;
/// Shortest and tallest bar in points: `3 + level * 17` in the page.
const BAR_MIN: f32 = 3.0;
const BAR_MAX: f32 = 17.0;
/// Fast attack, slow decay: the wave follows a loud syllable at once and lets go softly
/// (`smoothLevel`'s default decay in `src/pill/countdown.ts`).
const SMOOTH_DECAY: f32 = 0.78;
/// The cancel countdown: three seconds, and how long the annotation hint shows at its start.
pub const CANCEL_TOTAL_MS: u64 = 3_000;
const HINT_MS: u64 = 3_000;
/// The breathing wave's period, as `pill-breathe`'s 1.2 s, and one bar's lag behind its left
/// neighbour (the page's `--i * 45ms`).
const BREATHE_PERIOD_S: f32 = 1.2;
const BREATHE_STEP_S: f32 = 0.045;
/// How far the capsule's content may run before it wraps: the window's width less the margins.
const CONTENT_MAX_WIDTH: f32 = WINDOW.0 - 2.0 * MARGIN - 2.0 * 10.0;

/// The pill's palette: the dark appearance values of `src/styles.css`, in sRGB.
#[derive(Clone, Copy)]
struct Palette {
    ink: Color,
    ink2: Color,
    ink3: Color,
    well: Color,
    hairline: Color,
    red: Color,
    yellow: Color,
    green: Color,
    accent: Color,
    accent_hi: Color,
    accent_lo: Color,
    accent_soft: Color,
    accent_line: Color,
    accent_glow: Color,
    glass_top: Color,
    glass_bottom: Color,
    shadow: Color,
}

impl Palette {
    const fn dark() -> Palette {
        Palette {
            ink: rgb(255, 247, 238, 0.96),
            ink2: rgb(244, 230, 214, 0.75),
            ink3: rgb(244, 230, 214, 0.54),
            well: rgb(5, 4, 3, 0.46),
            hairline: rgb(255, 238, 220, 0.09),
            red: rgb(255, 95, 82, 1.0),
            yellow: rgb(255, 216, 74, 1.0),
            green: rgb(74, 222, 128, 1.0),
            accent: rgb(255, 157, 77, 1.0),
            accent_hi: rgb(255, 196, 138, 1.0),
            accent_lo: rgb(255, 125, 46, 1.0),
            accent_soft: rgb(255, 157, 77, 0.15),
            accent_line: rgb(255, 157, 77, 0.42),
            accent_glow: rgb(255, 128, 40, 0.55),
            glass_top: rgb(23, 19, 16, 0.5),
            glass_bottom: rgb(10, 8, 7, 0.62),
            shadow: rgb(0, 0, 0, 0.55),
        }
    }
}

/// An sRGB colour from the tokens' `rgba()` values (`srgb_blend` is on for both windows, so the
/// alphas read as CSS writes them).
const fn rgb(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

/// What a capsule click does. The shell installs one that sends `Event::PillClicked` to the
/// controller; a test installs one that counts.
pub type ClickHandler = std::sync::Arc<dyn Fn() + Send + Sync>;

/// The pill's state: the runtime's last snapshot, the levels and the clock.
pub struct Pill {
    using_backup: bool,
    mic_interrupted: bool,
    /// What to show. `Hidden` draws nothing and the panel is not on screen.
    pub view: PillView,
    waiting_for_meeting_mic: bool,
    /// The recording language, for the round mark (`あ` or `A`).
    pub language: Language,
    /// The model step planned for this session, if any (a translation shows `JA -> EN`).
    pub refine: Option<RefineKind>,
    /// The annotation part: the picture count and whether the capture stopped.
    pub annotation: Option<AnnotationPill>,
    /// The pill's UI language, which decides the label language (not the dictation language).
    pub ui_ja: bool,
    /// Smoothed input levels, oldest first, [`BAR_COUNT`] of them.
    pub bars: Vec<f32>,
    /// Seconds since the pill's first frame: the breathing wave's phase.
    pub clock: f32,
    /// Full-precision frame clock in seconds, used for the recording clock and cancel countdown.
    clock_s: f64,
    /// Frame-clock timestamp (seconds) that corresponds to `elapsed_ms == 0` for the current
    /// `PillView::Recording` snapshot, anchored on the first `poll` after `apply`.
    recording_start_s: Option<f64>,
    /// Frame-clock deadline (seconds) for the current `PillView::CancelPending` snapshot,
    /// anchored on the first `poll` after `apply`.
    cancel_deadline_s: Option<f64>,
    /// Capsule clicks so far. The controller consumes the event; the count is for the tests.
    pub clicks: u32,
    /// What a click does, when the shell installed a handler.
    pub on_click: Option<ClickHandler>,
}

impl Pill {
    /// A pill with nothing to show.
    pub fn new(ui_ja: bool) -> Pill {
        Pill {
            using_backup: false,
            mic_interrupted: false,
            view: PillView::Hidden,
            waiting_for_meeting_mic: false,
            language: Language::Ja,
            refine: None,
            annotation: None,
            ui_ja,
            bars: vec![0.0; BAR_COUNT],
            clock: 0.0,
            clock_s: 0.0,
            recording_start_s: None,
            cancel_deadline_s: None,
            clicks: 0,
            on_click: None,
        }
    }

    /// Takes a snapshot the runtime pushed. A view that is not a recording starts the wave flat,
    /// so the next recording never begins with the last one's levels.
    pub fn apply(&mut self, snapshot: &PillSnapshot) {
        self.using_backup = snapshot.using_backup;
        self.mic_interrupted = snapshot.mic_interrupted;
        self.view = snapshot.view;
        self.waiting_for_meeting_mic = snapshot.waiting_for_meeting_mic;
        self.language = snapshot.language;
        self.refine = snapshot.refine;
        self.annotation = snapshot.annotation;
        self.recording_start_s = None;
        self.cancel_deadline_s = None;
        if !matches!(snapshot.view, PillView::Recording { .. }) {
            self.bars.iter_mut().for_each(|bar| *bar = 0.0);
        }
    }

    /// Adds one input level, about thirty times a second while recording. The wave keeps the
    /// newest [`BAR_COUNT`] smoothed levels, as `useWaveform` does.
    pub fn level(&mut self, level: f32) {
        if !matches!(self.view, PillView::Recording { .. }) {
            return;
        }
        let smoothed = smooth_level(
            self.bars.last().copied().unwrap_or(0.0),
            level,
            SMOOTH_DECAY,
        );
        // Shifted in place: a remove and a push would move every bar, thirty times a second.
        if !self.bars.is_empty() {
            self.bars.copy_within(1.., 0);
            if let Some(last) = self.bars.last_mut() {
                *last = smoothed;
            }
        }
    }

    /// A capsule click: hand it to the controller, if the shell installed a handler.
    pub fn click(&mut self) {
        self.clicks = self.clicks.saturating_add(1);
        if let Some(on_click) = &self.on_click {
            on_click();
        }
    }

    /// Whether the pill is on screen at all.
    pub fn is_visible(&self) -> bool {
        !matches!(self.view, PillView::Hidden)
    }

    /// Live recording elapsed time in milliseconds, advancing on the frame clock from the
    /// snapshot's initial `elapsed_ms`.
    pub fn elapsed_ms(&self) -> u64 {
        let PillView::Recording { elapsed_ms, .. } = self.view else {
            return 0;
        };
        match self.recording_start_s {
            Some(start_s) => ((self.clock_s - start_s).max(0.0) * 1_000.0).round() as u64,
            None => elapsed_ms,
        }
    }

    /// Live cancel countdown remaining time in milliseconds, draining on the frame clock from the
    /// snapshot's initial `remaining_ms`.
    pub fn remaining_ms(&self) -> u64 {
        let PillView::CancelPending { remaining_ms, .. } = self.view else {
            return 0;
        };
        match self.cancel_deadline_s {
            Some(deadline_s) => ((deadline_s - self.clock_s).max(0.0) * 1_000.0).round() as u64,
            None => remaining_ms,
        }
    }

    /// Whether the view animates, so the frame keeps painting: a live wave, the breathing one, or
    /// the draining cancel countdown.
    pub fn is_animating(&self) -> bool {
        match &self.view {
            PillView::Recording { .. }
            | PillView::Transcribing
            | PillView::Refining { .. }
            | PillView::Delivering => true,
            PillView::CancelPending { .. } => self.remaining_ms() > 0,
            PillView::Hidden | PillView::Notice { .. } => false,
        }
    }

    /// The labels this pill draws.
    pub fn strings(&self) -> Strings {
        Strings::of(self.ui_ja)
    }

    /// What the capsule says, for the accessibility label and for the tests: the same choice the
    /// page makes in its `aria-label`.
    pub fn spoken(&self) -> String {
        let t = self.strings();
        match &self.view {
            PillView::Hidden => String::new(),
            PillView::Recording { .. } if self.waiting_for_meeting_mic => {
                self.strings().waiting_meeting_mic.to_owned()
            }
            PillView::Recording { .. } => {
                format!(
                    "{} {}",
                    if self.using_backup {
                        t.backup_mic
                    } else {
                        t.recording
                    },
                    format_clock(self.elapsed_ms())
                )
            }
            PillView::CancelPending { .. } => t.esc_to_undo.to_owned(),
            PillView::Transcribing if self.mic_interrupted => t.mic_interrupted.to_owned(),
            PillView::Transcribing => t.transcribing.to_owned(),
            PillView::Refining { task } => t.refining(*task).to_owned(),
            PillView::Delivering => t.transcribing.to_owned(),
            PillView::Notice { notice } => self.notice(*notice).text,
        }
    }

    /// The notice the pill shows, as `noticeContent` in the page decides it.
    pub fn notice(&self, notice: Notice) -> NoticeText {
        let t = self.strings();
        notice_text(notice, &t)
    }
}

/// The frame callback: advances the clock, anchors the recording/countdown timers on their first
/// frame, and keeps painting while the view animates.
pub fn poll(pill: &mut Pill, seconds: f64, _tx: &mut rune::Tx) -> bool {
    let now_s = if seconds.is_finite() {
        seconds.max(0.0)
    } else {
        0.0
    };
    pill.clock_s = now_s;
    pill.clock = now_s as f32;
    match pill.view {
        PillView::Recording { elapsed_ms, .. } if pill.recording_start_s.is_none() => {
            pill.recording_start_s = Some(now_s - (elapsed_ms as f64 / 1_000.0));
        }
        PillView::CancelPending { remaining_ms, .. } if pill.cancel_deadline_s.is_none() => {
            pill.cancel_deadline_s = Some(now_s + (remaining_ms as f64 / 1_000.0));
        }
        _ => {}
    }
    pill.is_animating()
}

/// The capsule's view. The root has no fill: whatever it leaves clear stays transparent.
pub fn view(pill: &Pill, _cx: &mut Cx<Pill>) -> El {
    let theme = Palette::dark();
    let mut root = col().key("pill-root").w_full().h_full().center();
    if !pill.is_visible() {
        return root;
    }
    let busy = is_busy(&pill.view);
    root = root.child(capsule(pill, &theme, busy));
    root
}

fn is_busy(view: &PillView) -> bool {
    matches!(
        view,
        PillView::Transcribing | PillView::Refining { .. } | PillView::Delivering
    )
}

fn is_recording(view: &PillView) -> bool {
    matches!(view, PillView::Recording { .. })
}

/// The capsule: native glass cut to one rounded element, the fill and the shadow the page adds,
/// and only this element takes a click (`El::hit`, with the overlay on `OverlayInput::Regions`).
fn capsule(pill: &Pill, theme: &Palette, busy: bool) -> El {
    let springs = Spring::new(0.3, 0.12);
    let mut capsule = row()
        .key("capsule")
        .h(CAPSULE_HEIGHT)
        .w_fit()
        .radius(CAPSULE_HEIGHT / 2.0)
        .px(16.0)
        .items_center()
        .gap(10.0)
        .continuous_corners()
        .gradient(theme.glass_top, theme.glass_bottom)
        .border(1.0, theme.hairline)
        .box_shadow(Shadow::core_animation(0.0, 8.0, 9.0, theme.shadow))
        .system_material(SystemMaterial::Glass)
        .motion(springs)
        .hit()
        .on_press(|pill: &mut Pill| pill.click());
    if busy {
        // The page circles an ember light round the capsule; here the capsule itself carries it:
        // a warm rim over the glass and a glow outside it. Both stay inside the window's margin.
        capsule = capsule
            .border_gradient(1.5, theme.accent_line, theme.accent_soft)
            .box_shadow(Shadow::core_animation(0.0, 0.0, 8.0, theme.accent_glow))
            .box_shadow(Shadow::core_animation(0.0, 8.0, 9.0, theme.shadow));
    }
    match &pill.view {
        PillView::Hidden => capsule,
        PillView::Recording { .. } if pill.waiting_for_meeting_mic => capsule.child(
            text(pill.strings().waiting_meeting_mic)
                .key("waiting-meeting-mic")
                .color(theme.ink),
        ),
        PillView::Recording { .. } => recording_body(pill, theme, capsule, pill.elapsed_ms()),
        PillView::CancelPending { .. } => undo_body(pill, theme, capsule, pill.remaining_ms()),
        PillView::Transcribing | PillView::Refining { .. } | PillView::Delivering => {
            busy_body(pill, theme, capsule)
        }
        PillView::Notice { notice } => notice_body(pill, theme, capsule, *notice),
    }
}

/// Recording: the pulsing dot and the live wave in a well, the picture count, the clock, the
/// language mark, and the hints (the drawing hint at the start of an annotation, or the warning
/// once the screen capture stopped).
fn recording_body(pill: &Pill, theme: &Palette, capsule: El, elapsed_ms: u64) -> El {
    let t = pill.strings();
    let mut body = capsule.child(
        row()
            .key("well")
            .h(28.0)
            .px(10.0)
            .radius(14.0)
            .items_center()
            .gap(8.0)
            .fill(theme.well)
            .child(el().key("dot").size(8.0, 8.0).radius(4.0).fill(theme.red))
            .child(wave(pill, theme, WAVE_WIDTH, BAR_COUNT)),
    );
    if pill.using_backup {
        body = body.child(
            text(t.backup_mic)
                .key("backup-mic")
                .font(TextStyle::new(12.0, 500.0))
                .color(theme.yellow),
        );
    }
    if let Some(annotation) = pill.annotation {
        body = body.child(shot_mark(theme, annotation));
    }
    body = body.child(
        text(format_clock(elapsed_ms))
            .key("time")
            .font(TextStyle::new(13.0, 600.0).features("'tnum' 1"))
            .color(theme.ink),
    );
    if let Some(mark) = language_mark(pill, theme) {
        body = body.child(mark);
    }
    if let Some(annotation) = pill.annotation
        && annotation.screen_lost
    {
        body = body.child(
            text(t.annotation_screen_lost)
                .key("hint-warn")
                .font(TextStyle::new(12.0, 400.0))
                .color(theme.yellow),
        );
    } else if pill.annotation.is_some() && elapsed_ms < HINT_MS {
        body = body.child(
            text(t.annotation_hint)
                .key("hint")
                .font(TextStyle::new(12.0, 400.0))
                .color(theme.ink2),
        );
    }
    body
}

/// A step is running: the wave breathes in place of the dot and the clock, and the refining hint
/// names the step.
fn busy_body(pill: &Pill, theme: &Palette, capsule: El) -> El {
    let t = pill.strings();
    let mut body = capsule.child(
        row()
            .key("well")
            .h(28.0)
            .px(10.0)
            .radius(14.0)
            .items_center()
            .fill(theme.well)
            .child(wave(pill, theme, BREATHE_WIDTH, BREATHE_BARS)),
    );
    if let Some(annotation) = pill.annotation {
        body = body.child(shot_mark(theme, annotation));
    }
    if let Some(mark) = language_mark(pill, theme) {
        body = body.child(mark);
    }
    if pill.mic_interrupted {
        body = body.child(
            text(t.mic_interrupted)
                .key("mic-interrupted")
                .font(TextStyle::new(12.0, 500.0))
                .color(theme.yellow),
        );
    } else if let PillView::Refining { task } = &pill.view {
        body = body.child(
            text(t.refining(*task))
                .key("hint")
                .font(TextStyle::new(12.0, 400.0))
                .color(theme.ink2),
        );
    }
    body
}

/// The cancel countdown: a bar draining with the three seconds, the whole seconds left and what
/// Esc does. The page draws a ring; a bar reads the same at this size and needs no arc geometry.
fn undo_body(pill: &Pill, theme: &Palette, capsule: El, remaining_ms: u64) -> El {
    let t = pill.strings();
    let left = fraction_left(remaining_ms, CANCEL_TOTAL_MS);
    capsule
        .child(
            row()
                .key("countdown")
                .w(46.0)
                .h(4.0)
                .radius(2.0)
                .items_center()
                .fill(theme.ink3.alpha(0.2))
                .child(
                    el().key("countdown-left")
                        .h(4.0)
                        .w((46.0 * left).max(0.0))
                        .radius(2.0)
                        .fill(theme.accent)
                        .gradient(theme.accent, theme.accent_lo),
                ),
        )
        .child(
            text(seconds_left(remaining_ms).to_string())
                .key("countdown-seconds")
                .font(TextStyle::new(12.0, 600.0).features("'tnum' 1"))
                .color(theme.accent_hi),
        )
        .child(
            text(t.esc_to_undo)
                .key("undo")
                .font(TextStyle::new(13.0, 500.0))
                .color(theme.ink),
        )
}

/// A delivery result: a tone dot in the well, the short message and, when it has one, the second
/// line in a quieter ink.
fn notice_body(pill: &Pill, theme: &Palette, capsule: El, notice: Notice) -> El {
    let content = pill.notice(notice);
    let tone = match content.tone {
        Tone::Ok => theme.green,
        Tone::Warn => theme.yellow,
        Tone::Info => theme.ink2,
    };
    let mut line = row().key("text").items_center().gap(7.0).child(
        text(content.text)
            .key("text-main")
            .font(TextStyle::new(13.0, 500.0))
            .color(theme.ink)
            .max_w(CONTENT_MAX_WIDTH),
    );
    if let Some(sub) = &content.sub {
        line = line
            .child(
                text("·")
                    .key("sep")
                    .font(TextStyle::new(13.0, 400.0))
                    .color(theme.ink3),
            )
            .child(
                text(sub.clone())
                    .key("text-sub")
                    .font(TextStyle::new(13.0, 400.0))
                    .color(theme.ink2)
                    .max_w(CONTENT_MAX_WIDTH),
            );
    }
    capsule
        .px(10.0)
        .child(
            row()
                .key("well")
                .size(28.0, 28.0)
                .radius(14.0)
                .center()
                .fill(theme.well)
                .child(el().key("tone").size(8.0, 8.0).radius(4.0).fill(tone)),
        )
        .child(line)
}

/// The waveform: while recording the newest levels, while a step runs a swell that travels left
/// to right, one bar a step behind its left neighbour.
fn wave(pill: &Pill, theme: &Palette, width: f32, bars: usize) -> El {
    let mut wave = row().key("wave").w(width).h(20.0).items_center().gap(2.0);
    for index in 0..bars {
        let height = if is_recording(&pill.view) {
            let level = pill
                .bars
                .get(pill.bars.len().saturating_sub(bars) + index)
                .copied()
                .unwrap_or(0.0);
            BAR_MIN + level.clamp(0.0, 1.0) * BAR_MAX
        } else {
            breathe_height(pill.clock, index)
        };
        wave = wave.child(
            el().size(2.0, height.max(1.0))
                .radius(1.0)
                .gradient(rgb(255, 244, 230, 1.0), theme.accent_hi),
        );
    }
    wave
}

/// The breathing scale of one bar at `clock`: `pill-breathe`'s 0.3 to 1.0, 1.2 s long, each bar
/// 45 ms behind its left neighbour.
fn breathe_height(clock: f32, index: usize) -> f32 {
    let phase = clock / BREATHE_PERIOD_S - index as f32 * (BREATHE_STEP_S / BREATHE_PERIOD_S);
    let sine = (phase * std::f32::consts::TAU).sin();
    let scale = 0.65 + 0.35 * sine;
    (18.0 * scale.clamp(0.3, 1.0)).max(1.0)
}

/// The language mark: only shown for translation sessions (`JA -> EN`). Regular dictation keeps
/// the capsule uncluttered without an `あ` / `A` badge.
fn language_mark(pill: &Pill, theme: &Palette) -> Option<El> {
    if pill.refine == Some(RefineKind::Translate) {
        return Some(
            text("JA → EN")
                .key("lang-pair")
                .font(TextStyle::new(10.0, 600.0).tracking(0.3))
                .color(theme.ink)
                .h(22.0)
                .px(7.0)
                .radius(10.0)
                .fill(rgb(255, 240, 225, 0.12)),
        );
    }
    None
}

/// The screen mark of an annotation recording: a bead and the pictures kept so far, yellow once
/// the capture stopped.
fn shot_mark(theme: &Palette, annotation: AnnotationPill) -> El {
    let (bead, colour) = if annotation.screen_lost {
        (theme.yellow, theme.yellow)
    } else {
        (theme.accent_hi, theme.accent_hi)
    };
    let background = if annotation.screen_lost {
        rgb(255, 216, 74, 0.12)
    } else {
        theme.accent_soft
    };
    row()
        .key("shot")
        .h(22.0)
        .px(8.0)
        .radius(11.0)
        .items_center()
        .gap(5.0)
        .fill(background)
        .child(el().size(6.0, 6.0).radius(3.0).fill(bead))
        .child(
            text(annotation.images.to_string())
                .key("shot-count")
                .font(TextStyle::new(12.0, 600.0).features("'tnum' 1"))
                .color(colour),
        )
}

/// The pill's labels, English and Japanese, from `src/i18n.ts`'s `pill` group.
#[derive(Clone, Copy)]
pub struct Strings {
    /// Whether these are the Japanese labels (the pill's UI language, not the dictation one).
    ja: bool,
    pub recording: &'static str,
    backup_mic: &'static str,
    mic_interrupted: &'static str,
    pub transcribing: &'static str,
    pub waiting_meeting_mic: &'static str,
    pub translating: &'static str,
    pub cleaning: &'static str,
    pub esc_to_undo: &'static str,
    pub pasted: &'static str,
    pub cleanup_skipped: &'static str,
    pub unconfirmed: &'static str,
    pub no_speech: &'static str,
    pub saved_to_history: &'static str,
    pub annotation_hint: &'static str,
    pub annotation_screen_lost: &'static str,
    pub annotation_images_in_folder: &'static str,
    pub annotation_press_paste: &'static str,
    pub annotation_secure_field: &'static str,
    pub annotation_app_not_in_front: &'static str,
    pub annotation_empty: &'static str,
    pub annotation_screen_recording_denied: &'static str,
    pub annotation_microphone_denied: &'static str,
    /// `copiedReason`, by index of [`CopyReason`].
    copied: [&'static str; 6],
    /// `failure`, by index of [`FailureKind`].
    failure: [&'static str; 6],
    /// `capture`, by index of [`CaptureError`].
    capture: [&'static str; 5],
}

impl Strings {
    pub const fn of(ui_ja: bool) -> Strings {
        if ui_ja { JA } else { EN }
    }

    /// The label of a running model step.
    pub const fn refining(&self, kind: RefineKind) -> &'static str {
        match kind {
            RefineKind::Translate => self.translating,
            RefineKind::Clean => self.cleaning,
        }
    }

    /// Why the text is on the clipboard instead of pasted.
    pub fn copied_reason(&self, reason: CopyReason) -> &'static str {
        self.copied[copy_reason_index(reason)]
    }

    pub fn failure(&self, failure: FailureKind) -> &'static str {
        self.failure[failure_index(failure)]
    }

    pub fn capture(&self, error: CaptureError) -> &'static str {
        self.capture[capture_index(error)]
    }

    /// `pastedWithImages` / `copiedWithImages`: one picture reads "1 image".
    pub fn with_images(&self, copied: bool, images: u32) -> String {
        match (self.ja, copied, images) {
            (false, false, 1) => "Pasted 1 image and your words".to_owned(),
            (false, false, n) => format!("Pasted {n} images and your words"),
            (false, true, 1) => "Copied 1 image and your words".to_owned(),
            (false, true, n) => format!("Copied {n} images and your words"),
            (true, false, n) => format!("画像 {n} 枚と説明を貼り付けました"),
            (true, true, n) => format!("画像 {n} 枚と説明をコピーしました"),
        }
    }

    /// Whether these are the Japanese labels.
    pub const fn is_ja(&self) -> bool {
        self.ja
    }
}

const EN: Strings = Strings {
    ja: false,
    recording: "Recording",
    backup_mic: "Backup mic",
    mic_interrupted: "Mic stopped",
    transcribing: "Transcribing",
    waiting_meeting_mic: "Switching microphone…",
    translating: "Translating",
    cleaning: "Cleaning up",
    esc_to_undo: "Esc to undo",
    pasted: "Pasted",
    cleanup_skipped: "Cleanup skipped",
    unconfirmed: "Probably copied",
    no_speech: "No speech",
    saved_to_history: "Saved to history",
    annotation_hint: "Hold ⇧ and drag to draw",
    annotation_screen_lost: "Screen capture stopped",
    annotation_images_in_folder: "Images are in the history folder",
    annotation_press_paste: "Press ⌘V",
    annotation_secure_field: "Secure field",
    annotation_app_not_in_front: "The app you started in is not in front",
    annotation_empty: "Nothing was recorded",
    annotation_screen_recording_denied: "Screen Recording permission needed",
    annotation_microphone_denied: "Allow the microphone in Settings",
    copied: [
        "Copied, press ⌘V",
        "Copied, press ⌘V",
        "Copied, secure field",
        "Copied, press ⌘V",
        "Copied, the app is not in front",
        "Could not translate. The Japanese is copied",
    ],
    failure: [
        "Took too long",
        "No text",
        "Model missing",
        "Model failed to load",
        "Engine error",
        "Audio unreadable",
    ],
    capture: [
        "Allow the microphone in Settings",
        "No microphone found",
        "Microphone did not respond",
        "Microphone error",
        "Microphone is in use",
    ],
};

const JA: Strings = Strings {
    ja: true,
    recording: "録音中",
    backup_mic: "予備マイク",
    mic_interrupted: "マイク入力が停止",
    transcribing: "文字起こし中",
    waiting_meeting_mic: "マイクを切替中…",
    translating: "翻訳中",
    cleaning: "整形中",
    esc_to_undo: "Esc で元に戻す",
    pasted: "貼り付けました",
    cleanup_skipped: "整形を省略しました",
    unconfirmed: "たぶんコピーしました",
    no_speech: "話し声がありません",
    saved_to_history: "履歴に保存しました",
    annotation_hint: "⇧ を押しながらドラッグで描けます",
    annotation_screen_lost: "画面の取得が止まりました",
    annotation_images_in_folder: "画像は履歴のフォルダにあります",
    annotation_press_paste: "⌘V で貼り付け",
    annotation_secure_field: "保護された入力欄",
    annotation_app_not_in_front: "開始したアプリが前面にありません",
    annotation_empty: "記録されたものがありません",
    annotation_screen_recording_denied: "画面収録の許可が必要です",
    annotation_microphone_denied: "設定でマイクを許可してください",
    copied: [
        "コピーしました、⌘V で貼り付け",
        "コピーしました、⌘V で貼り付け",
        "コピーしました、保護された入力欄",
        "コピーしました、⌘V で貼り付け",
        "コピーしました、元のアプリが前面にありません",
        "翻訳できませんでした。日本語をコピーしました",
    ],
    failure: [
        "時間がかかりすぎました",
        "文字になりませんでした",
        "モデルがありません",
        "モデルを読み込めません",
        "エンジンのエラー",
        "音声を読めません",
    ],
    capture: [
        "設定でマイクを許可してください",
        "マイクが見つかりません",
        "マイクが応答しません",
        "マイクのエラー",
        "マイクが使用中です",
    ],
};

/// What a notice says: a tone for the dot, the message, and a second line when there is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoticeText {
    pub tone: Tone,
    pub text: String,
    pub sub: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Info,
}

/// `noticeContent` in the page: one arm per notice, and one per delivery outcome inside.
pub fn notice_text(notice: Notice, t: &Strings) -> NoticeText {
    let notice = match notice {
        Notice::CleanupSkipped { outcome } => {
            let delivered = notice_text(Notice::Delivered { outcome }, t);
            return NoticeText {
                tone: Tone::Warn,
                text: t.cleanup_skipped.to_owned(),
                sub: Some(delivered.text),
            };
        }
        other => other,
    };
    match notice {
        Notice::Delivered { outcome } => delivered_text(outcome, t),
        Notice::CleanupSkipped { .. } => NoticeText {
            tone: Tone::Warn,
            text: t.cleanup_skipped.to_owned(),
            sub: None,
        },
        Notice::NoSpeech => NoticeText {
            tone: Tone::Info,
            text: t.no_speech.to_owned(),
            sub: None,
        },
        Notice::Failed { failure } => NoticeText {
            tone: Tone::Warn,
            text: t.failure(failure).to_owned(),
            sub: Some(t.saved_to_history.to_owned()),
        },
        Notice::CaptureFailed { error } => NoticeText {
            tone: Tone::Warn,
            text: t.capture(error).to_owned(),
            sub: None,
        },
        Notice::AnnotationDelivered { outcome, images } => annotation_text(outcome, images, t),
        Notice::AnnotationEmpty => NoticeText {
            tone: Tone::Info,
            text: t.annotation_empty.to_owned(),
            sub: None,
        },
        Notice::AnnotationsRefused { reason } => NoticeText {
            tone: Tone::Warn,
            text: match reason {
                AnnotationsRefusal::ScreenRecordingDenied => {
                    t.annotation_screen_recording_denied.to_owned()
                }
                AnnotationsRefusal::MicrophoneDenied => t.annotation_microphone_denied.to_owned(),
            },
            sub: None,
        },
    }
}

fn delivered_text(outcome: DeliveryOutcome, t: &Strings) -> NoticeText {
    match outcome {
        DeliveryOutcome::Pasted => NoticeText {
            tone: Tone::Ok,
            text: t.pasted.to_owned(),
            sub: None,
        },
        DeliveryOutcome::Copied { reason } => NoticeText {
            // A failed translation is a failure, even though the Japanese is on the clipboard.
            tone: if reason == CopyReason::RefineFailed {
                Tone::Warn
            } else {
                Tone::Ok
            },
            text: t.copied_reason(reason).to_owned(),
            sub: None,
        },
        DeliveryOutcome::Previewed => NoticeText {
            tone: Tone::Ok,
            text: if t.is_ja() {
                "開発プロンプトを確認"
            } else {
                "Review development prompt"
            }
            .to_owned(),
            sub: None,
        },
        DeliveryOutcome::PreviewUnavailable => NoticeText {
            tone: Tone::Warn,
            text: if t.is_ja() {
                "プレビューを開けませんでした"
            } else {
                "Could not open preview"
            }
            .to_owned(),
            sub: None,
        },
        DeliveryOutcome::Unconfirmed => NoticeText {
            tone: Tone::Info,
            text: t.unconfirmed.to_owned(),
            sub: None,
        },
    }
}

/// `annotationDelivered`: the words alone are a warning, the pictures and words a success.
fn annotation_text(outcome: DeliveryOutcome, images: u32, t: &Strings) -> NoticeText {
    let words_only = images == 0;
    if outcome == DeliveryOutcome::Previewed {
        return NoticeText {
            tone: Tone::Ok,
            text: if t.is_ja() {
                "注釈を確認"
            } else {
                "Review annotations"
            }
            .to_owned(),
            sub: None,
        };
    }
    if outcome == DeliveryOutcome::PreviewUnavailable {
        return delivered_text(outcome, t);
    }
    if outcome == DeliveryOutcome::Unconfirmed {
        return NoticeText {
            tone: Tone::Info,
            text: t.unconfirmed.to_owned(),
            sub: None,
        };
    }
    let pasted = matches!(outcome, DeliveryOutcome::Pasted);
    let text = if words_only {
        if pasted {
            if t.is_ja() {
                "説明だけ貼り付けました".to_owned()
            } else {
                "Pasted your words only".to_owned()
            }
        } else if t.is_ja() {
            "説明だけコピーしました".to_owned()
        } else {
            "Copied your words only".to_owned()
        }
    } else {
        t.with_images(!pasted, images)
    };
    let sub = if words_only {
        Some(t.annotation_images_in_folder.to_owned())
    } else {
        match outcome {
            DeliveryOutcome::Copied { reason } => Some(
                match reason {
                    CopyReason::SecureInput => t.annotation_secure_field,
                    CopyReason::TargetNotInFront => t.annotation_app_not_in_front,
                    CopyReason::AutoPasteOff
                    | CopyReason::NoAccessibility
                    | CopyReason::PasteFailed
                    | CopyReason::RefineFailed => t.annotation_press_paste,
                }
                .to_owned(),
            ),
            DeliveryOutcome::Pasted
            | DeliveryOutcome::Unconfirmed
            | DeliveryOutcome::Previewed
            | DeliveryOutcome::PreviewUnavailable => None,
        }
    };
    NoticeText {
        tone: if words_only { Tone::Warn } else { Tone::Ok },
        text,
        sub,
    }
}

const fn copy_reason_index(reason: CopyReason) -> usize {
    match reason {
        CopyReason::AutoPasteOff => 0,
        CopyReason::NoAccessibility => 1,
        CopyReason::SecureInput => 2,
        CopyReason::PasteFailed => 3,
        CopyReason::TargetNotInFront => 4,
        CopyReason::RefineFailed => 5,
    }
}

const fn failure_index(failure: FailureKind) -> usize {
    match failure {
        FailureKind::Timeout => 0,
        FailureKind::EmptyResult => 1,
        FailureKind::ModelMissing => 2,
        FailureKind::ModelLoadFailed => 3,
        FailureKind::Engine => 4,
        FailureKind::Audio => 5,
    }
}

const fn capture_index(error: CaptureError) -> usize {
    match error {
        CaptureError::PermissionDenied => 0,
        CaptureError::NoDevice => 1,
        CaptureError::OpenTimeout => 2,
        CaptureError::DeviceError => 3,
        CaptureError::Busy => 4,
    }
}

/// The clock the recording shows: `mm:ss`, as `formatClock` in `src/lib/format.ts`.
pub fn format_clock(elapsed_ms: u64) -> String {
    let total_sec = elapsed_ms / 1_000;
    format!("{:02}:{:02}", total_sec / 60, total_sec % 60)
}

/// The share of the countdown still left, 0 to 1, as `fractionLeft` gives it.
pub fn fraction_left(remaining_ms: u64, total_ms: u64) -> f32 {
    if total_ms == 0 {
        return 0.0;
    }
    (remaining_ms.min(total_ms) as f32) / (total_ms as f32)
}

/// Whole seconds left, rounded up so "3" shows until the first second has fully passed.
pub fn seconds_left(remaining_ms: u64) -> u64 {
    remaining_ms.div_ceil(1_000)
}

/// Fast attack, slow decay, as `smoothLevel` in `src/pill/countdown.ts`.
pub fn smooth_level(previous: f32, level: f32, decay: f32) -> f32 {
    let clamped = level.clamp(0.0, 1.0);
    if clamped >= previous {
        clamped
    } else {
        previous * decay + clamped * (1.0 - decay)
    }
}

/// The UI language a settings snapshot asks for, with the system locale standing in for `System`.
pub fn wants_japanese(ui_language: UiLanguage) -> bool {
    match ui_language {
        UiLanguage::Ja => true,
        UiLanguage::En => false,
        UiLanguage::System => {
            sys_locale::get_locale().is_some_and(|locale| locale.starts_with("ja"))
        }
    }
}

/// The overlay's configuration: the pill's window requirements in one place.
///
/// - `OverlaySpec` bottom edge, centred, 20 points above the screen: a non-activating panel at
///   status level on every Space.
/// - `input: OverlayInput::Regions`: only `El::hit()` elements (the capsule) take clicks.
/// - `keys: KeyPolicy::None`: showing the pill never takes focus from the app the user types in.
/// - `exclude_from_capture: true`: the pill stays out of its own screen recordings.
/// - `prewarm: true`: the native host is built at start, so the first press shows no blank frame.
pub fn configured() -> rune::ConfiguredOverlay<Pill> {
    use rune::{
        Align, DisplayTarget, KeyPolicy, OverlayInput, OverlayOptions, OverlaySpec, ScreenEdge,
    };
    let spec = OverlaySpec {
        name: "murmur-pill",
        size: WINDOW,
        edge: ScreenEdge::Bottom,
        margin: MARGIN,
        align: Align::Center,
        inset: 0.0,
        interactive: false,
        view,
    };
    spec.options(OverlayOptions {
        display: DisplayTarget::Primary,
        input: OverlayInput::Regions,
        keys: KeyPolicy::None,
        exclude_from_capture: true,
        prewarm: true,
        ..Default::default()
    })
    // The wave and the glow are animations: the overlay keeps painting while a session animates
    // and rests as soon as it does not ([`poll`] answers that per frame).
    .poll(poll)
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::settings::RecordMode;
    use rune::{Env, Runtime};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn snapshot(view: PillView) -> PillSnapshot {
        PillSnapshot {
            using_backup: false,
            mic_interrupted: false,
            view,
            waiting_for_meeting_mic: false,
            language: Language::Ja,
            refine: None,
            annotation: None,
        }
    }

    #[test]
    fn switching_meeting_mic_does_not_claim_we_are_recording() {
        for japanese in [false, true] {
            let mut pill = Pill::new(japanese);
            let mut snap = snapshot(recording(0));
            snap.waiting_for_meeting_mic = true;
            pill.apply(&snap);
            let waiting = pill.spoken();
            let rt = render(pill);
            assert_eq!(
                text_of(&rt, "waiting-meeting-mic").as_deref(),
                Some(waiting.as_str())
            );
            assert!(text_of(&rt, "time").is_none());
            let mut pill = Pill::new(japanese);
            snap.waiting_for_meeting_mic = false;
            pill.apply(&snap);
            assert_ne!(pill.spoken(), waiting);
            assert!(text_of(&render(pill), "time").is_some());
        }
    }

    fn render(pill: Pill) -> Runtime<Pill> {
        let mut rt = Runtime::new(pill, view, WINDOW, Env::new(true, 2.0));
        rt.poll = Some(poll);
        rt.frame(0.0);
        rt
    }

    fn text_of(rt: &Runtime<Pill>, key: &str) -> Option<String> {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .and_then(|e| e.text)
    }

    fn width_of(rt: &Runtime<Pill>) -> f32 {
        rt.presented("capsule")
            .map(|(rect, _)| rect[2])
            .unwrap_or(0.0)
    }

    fn recording(elapsed_ms: u64) -> PillView {
        PillView::Recording {
            elapsed_ms,
            mode: RecordMode::Toggle,
        }
    }

    #[test]
    fn a_hidden_pill_draws_nothing() {
        let rt = render(Pill::new(false));
        assert!(
            rt.presented("capsule").is_none(),
            "a hidden pill has no capsule"
        );
        assert!(
            rt.elements()
                .iter()
                .all(|e| e.key.as_deref() != Some("dot"))
        );
    }

    #[test]
    fn backup_and_interruption_are_visible_without_exposing_a_device_name() {
        let mut pill = Pill::new(true);
        let mut snap = snapshot(recording(1000));
        snap.using_backup = true;
        pill.apply(&snap);
        assert!(pill.spoken().contains("予備マイク"));
        assert_eq!(
            text_of(&render(pill), "backup-mic").as_deref(),
            Some("予備マイク")
        );
        let mut pill = Pill::new(false);
        let mut stopped = snapshot(PillView::Transcribing);
        stopped.mic_interrupted = true;
        pill.apply(&stopped);
        assert_eq!(pill.spoken(), "Mic stopped");
        assert_eq!(
            text_of(&render(pill), "mic-interrupted").as_deref(),
            Some("Mic stopped")
        );
    }

    #[test]
    fn recording_draws_the_dot_the_wave_the_clock_and_the_language_mark() {
        let mut pill = Pill::new(false);
        pill.view = recording(3_400);
        for level in [0.9, 0.2, 0.7] {
            pill.level(level);
        }
        let rt = render(pill);
        assert_eq!(text_of(&rt, "time").as_deref(), Some("00:03"));
        assert_eq!(text_of(&rt, "lang"), None);
        assert!(rt.find("dot").is_some(), "the red dot is in the well");
        assert!(rt.find("wave").is_some());
        let (capsule, _) = rt.presented("capsule").expect("the capsule is drawn");
        let (wave, _) = rt.presented("wave").expect("the wave is drawn");
        assert!(
            wave[0] >= capsule[0] && wave[0] + wave[2] <= capsule[0] + capsule[2],
            "the wave sits inside the capsule"
        );
        assert!(
            width_of(&rt) > 100.0,
            "the capsule is as wide as its content"
        );
    }

    #[test]
    fn the_level_meter_follows_the_pushed_levels_and_starts_flat() {
        let mut pill = Pill::new(false);
        pill.view = recording(0);
        assert!(
            pill.bars.iter().all(|bar| *bar == 0.0),
            "a new wave is flat"
        );
        pill.level(1.0);
        assert_eq!(
            pill.bars.last().copied(),
            Some(1.0),
            "a loud level lands at once"
        );
        pill.level(0.0);
        let decayed = pill.bars.last().copied().unwrap_or(0.0);
        assert!(
            decayed > 0.0 && decayed < 1.0,
            "and lets go softly: {decayed}"
        );
        // Only a recording draws levels: a stopped session ignores them.
        pill.view = PillView::Transcribing;
        pill.level(1.0);
        assert_eq!(pill.bars.last().copied(), Some(decayed));
        // Going back to a recording starts flat again.
        pill.apply(&snapshot(PillView::Transcribing));
        assert!(pill.bars.iter().all(|bar| *bar == 0.0));
    }

    #[test]
    fn transcribing_swaps_the_clock_for_the_breathing_wave() {
        let mut pill = Pill::new(false);
        pill.view = PillView::Transcribing;
        let rt = render(pill);
        assert_eq!(text_of(&rt, "time"), None, "no clock while a step runs");
        assert_eq!(text_of(&rt, "lang"), None);
        let wave = rt.find("wave").expect("the breathing wave is drawn");
        assert!(wave.0 > 0.0);
    }

    #[test]
    fn refining_and_translating_name_their_step() {
        let mut pill = Pill::new(false);
        pill.view = PillView::Refining {
            task: RefineKind::Translate,
        };
        pill.refine = Some(RefineKind::Translate);
        let rt = render(pill);
        assert_eq!(text_of(&rt, "hint").as_deref(), Some("Translating"));
        assert_eq!(text_of(&rt, "lang-pair").as_deref(), Some("JA → EN"));

        let mut cleaning = Pill::new(true);
        cleaning.view = PillView::Refining {
            task: RefineKind::Clean,
        };
        cleaning.refine = Some(RefineKind::Clean);
        let rt = render(cleaning);
        assert_eq!(text_of(&rt, "hint").as_deref(), Some("整形中"));
        assert_eq!(
            text_of(&rt, "lang-pair"),
            None,
            "a cleanup shows no translation pair"
        );
        assert_eq!(text_of(&rt, "lang"), None);
    }

    #[test]
    fn delivering_is_a_busy_state_too() {
        let mut pill = Pill::new(false);
        pill.view = PillView::Delivering;
        let rt = render(pill);
        assert!(rt.find("wave").is_some(), "delivering shows the busy wave");
        assert!(rt.presented("capsule").is_some());
    }

    #[test]
    fn an_annotation_recording_shows_the_picture_count_and_the_drawing_hint() {
        let mut pill = Pill::new(false);
        pill.view = recording(500);
        pill.annotation = Some(AnnotationPill {
            images: 3,
            screen_lost: false,
        });
        let rt = render(pill);
        assert_eq!(text_of(&rt, "shot-count").as_deref(), Some("3"));
        assert_eq!(
            text_of(&rt, "hint").as_deref(),
            Some("Hold ⇧ and drag to draw")
        );
        assert_eq!(text_of(&rt, "hint-warn"), None);
    }

    #[test]
    fn the_drawing_hint_goes_away_after_three_seconds() {
        let mut pill = Pill::new(false);
        pill.view = recording(HINT_MS);
        pill.annotation = Some(AnnotationPill {
            images: 1,
            screen_lost: false,
        });
        let rt = render(pill);
        assert_eq!(text_of(&rt, "hint"), None);
        assert_eq!(text_of(&rt, "shot-count").as_deref(), Some("1"));
    }

    #[test]
    fn a_lost_screen_turns_the_mark_yellow_and_warns() {
        let mut pill = Pill::new(true);
        pill.view = recording(200);
        pill.annotation = Some(AnnotationPill {
            images: 2,
            screen_lost: true,
        });
        let rt = render(pill);
        assert_eq!(
            text_of(&rt, "hint-warn").as_deref(),
            Some("画面の取得が止まりました")
        );
        assert_eq!(
            text_of(&rt, "hint"),
            None,
            "the drawing hint yields to the warning"
        );
        let (shot, _) = rt.presented("shot").expect("the mark is drawn");
        assert!(shot[2] > 0.0);
    }

    #[test]
    fn the_cancel_countdown_drains_and_reads_its_seconds() {
        let mut pill = Pill::new(false);
        pill.view = PillView::CancelPending {
            remaining_ms: 3_000,
            from_recording: true,
        };
        let rt = render(pill);
        assert_eq!(text_of(&rt, "undo").as_deref(), Some("Esc to undo"));
        assert_eq!(text_of(&rt, "countdown-seconds").as_deref(), Some("3"));
        let (full, _) = rt.presented("countdown-left").expect("the bar is drawn");

        let mut half = Pill::new(false);
        half.view = PillView::CancelPending {
            remaining_ms: 1_500,
            from_recording: false,
        };
        let rt = render(half);
        assert_eq!(text_of(&rt, "countdown-seconds").as_deref(), Some("2"));
        let (shrunk, _) = rt.presented("countdown-left").expect("the bar is drawn");
        assert!(shrunk[2] < full[2], "the bar drains with the countdown");
    }

    #[test]
    fn a_notice_says_what_happened_in_english() {
        let mut pill = Pill::new(false);
        pill.view = PillView::Notice {
            notice: Notice::Delivered {
                outcome: DeliveryOutcome::Pasted,
            },
        };
        let rt = render(pill);
        assert_eq!(text_of(&rt, "text-main").as_deref(), Some("Pasted"));
        assert_eq!(text_of(&rt, "text-sub"), None);
        assert!(rt.find("tone").is_some());

        let mut copied = Pill::new(false);
        copied.view = PillView::Notice {
            notice: Notice::Delivered {
                outcome: DeliveryOutcome::Copied {
                    reason: CopyReason::RefineFailed,
                },
            },
        };
        let rt = render(copied);
        assert_eq!(
            text_of(&rt, "text-main").as_deref(),
            Some("Could not translate. The Japanese is copied")
        );
    }

    #[test]
    fn cleanup_skipped_keeps_the_delivery_as_its_second_line() {
        let mut pill = Pill::new(false);
        pill.view = PillView::Notice {
            notice: Notice::CleanupSkipped {
                outcome: DeliveryOutcome::Pasted,
            },
        };
        let rt = render(pill);
        assert_eq!(
            text_of(&rt, "text-main").as_deref(),
            Some("Cleanup skipped")
        );
        assert_eq!(text_of(&rt, "text-sub").as_deref(), Some("Pasted"));
        assert_eq!(
            pill_notice(
                false,
                Notice::CleanupSkipped {
                    outcome: DeliveryOutcome::Pasted,
                }
            )
            .tone,
            Tone::Warn
        );
    }

    #[test]
    fn failures_and_capture_errors_are_localized() {
        let failures = [
            (
                FailureKind::Timeout,
                "Took too long",
                "時間がかかりすぎました",
            ),
            (
                FailureKind::EmptyResult,
                "No text",
                "文字になりませんでした",
            ),
            (
                FailureKind::ModelMissing,
                "Model missing",
                "モデルがありません",
            ),
            (
                FailureKind::ModelLoadFailed,
                "Model failed to load",
                "モデルを読み込めません",
            ),
            (FailureKind::Engine, "Engine error", "エンジンのエラー"),
            (FailureKind::Audio, "Audio unreadable", "音声を読めません"),
        ];
        for (failure, en, ja) in failures {
            assert_eq!(EN.failure(failure), en);
            assert_eq!(JA.failure(failure), ja);
        }
        let captures = [
            (CaptureError::PermissionDenied, 0),
            (CaptureError::NoDevice, 1),
            (CaptureError::OpenTimeout, 2),
            (CaptureError::DeviceError, 3),
            (CaptureError::Busy, 4),
        ];
        for (error, index) in captures {
            assert_eq!(EN.capture(error), EN.capture[index]);
            assert_ne!(JA.capture(error), EN.capture(error));
        }
        let mut pill = Pill::new(true);
        pill.view = PillView::Notice {
            notice: Notice::Failed {
                failure: FailureKind::ModelMissing,
            },
        };
        let rt = render(pill);
        assert_eq!(
            text_of(&rt, "text-main").as_deref(),
            Some("モデルがありません")
        );
        assert_eq!(
            text_of(&rt, "text-sub").as_deref(),
            Some("履歴に保存しました")
        );
    }

    #[test]
    fn a_transcription_with_no_speech_says_so_in_both_languages() {
        for (ui_ja, expected) in [(false, "No speech"), (true, "話し声がありません")] {
            let mut pill = Pill::new(ui_ja);
            pill.view = PillView::Notice {
                notice: Notice::NoSpeech,
            };
            let rt = render(pill);
            assert_eq!(text_of(&rt, "text-main").as_deref(), Some(expected));
        }
    }

    #[test]
    fn annotations_say_what_was_delivered() {
        let pasted_images = pill_notice(
            false,
            Notice::AnnotationDelivered {
                outcome: DeliveryOutcome::Pasted,
                images: 2,
            },
        );
        assert_eq!(
            pasted_images.text, "Pasted 2 images and your words",
            "pictures and words are a success"
        );
        assert_eq!(pasted_images.tone, Tone::Ok);
        let one = pill_notice(
            false,
            Notice::AnnotationDelivered {
                outcome: DeliveryOutcome::Pasted,
                images: 1,
            },
        );
        assert_eq!(one.text, "Pasted 1 image and your words");
        let words_only = pill_notice(
            false,
            Notice::AnnotationDelivered {
                outcome: DeliveryOutcome::Copied {
                    reason: CopyReason::TargetNotInFront,
                },
                images: 0,
            },
        );
        assert_eq!(words_only.text, "Copied your words only");
        assert_eq!(
            words_only.sub.as_deref(),
            Some("Images are in the history folder")
        );
        assert_eq!(words_only.tone, Tone::Warn);
        let japanese = pill_notice(
            true,
            Notice::AnnotationDelivered {
                outcome: DeliveryOutcome::Pasted,
                images: 3,
            },
        );
        assert_eq!(japanese.text, "画像 3 枚と説明を貼り付けました");
    }

    fn pill_notice(ui_ja: bool, notice: Notice) -> NoticeText {
        let pill = Pill::new(ui_ja);
        pill.notice(notice)
    }

    #[test]
    fn annotation_review_notices_never_claim_a_paste_or_a_development_prompt() {
        for images in [0, 2] {
            let notice = Notice::AnnotationDelivered {
                outcome: DeliveryOutcome::Previewed,
                images,
            };
            assert_eq!(pill_notice(false, notice).text, "Review annotations");
            assert_eq!(pill_notice(true, notice).text, "注釈を確認");
        }
    }

    #[test]
    fn a_refused_annotation_names_the_missing_permission() {
        for (ui_ja, expected) in [
            (false, "Screen Recording permission needed"),
            (true, "画面収録の許可が必要です"),
        ] {
            let notice = pill_notice(
                ui_ja,
                Notice::AnnotationsRefused {
                    reason: AnnotationsRefusal::ScreenRecordingDenied,
                },
            );
            assert_eq!(notice.text, expected);
            assert_eq!(notice.tone, Tone::Warn);
        }
        assert_eq!(
            pill_notice(
                false,
                Notice::AnnotationsRefused {
                    reason: AnnotationsRefusal::MicrophoneDenied,
                }
            )
            .text,
            "Allow the microphone in Settings"
        );
    }

    #[test]
    fn an_unconfirmed_delivery_is_information_not_a_failure() {
        let notice = pill_notice(
            false,
            Notice::Delivered {
                outcome: DeliveryOutcome::Unconfirmed,
            },
        );
        assert_eq!(notice.tone, Tone::Info);
        assert_eq!(notice.text, "Probably copied");
    }

    #[test]
    fn a_click_on_the_capsule_reaches_the_controller_once() {
        let clicks = Arc::new(AtomicU32::new(0));
        let counter = clicks.clone();
        let mut pill = Pill::new(false);
        pill.view = recording(1_000);
        pill.on_click = Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let mut rt = render(pill);
        let (x, y) = rt.find("capsule").expect("the capsule takes the press");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.clicks, 1);
        assert_eq!(clicks.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_click_outside_the_capsule_does_nothing() {
        let clicks = Arc::new(AtomicU32::new(0));
        let counter = clicks.clone();
        let mut pill = Pill::new(false);
        pill.view = recording(1_000);
        pill.on_click = Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let mut rt = render(pill);
        // The window's top-left corner is transparent margin, outside the centred capsule.
        rt.pointer_down(2.0, 2.0);
        rt.pointer_up(2.0, 2.0);
        rt.frame(0.0);
        assert_eq!(clicks.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_capsule_grows_and_stays_inside_the_window() {
        let mut idle = Pill::new(false);
        idle.view = recording(0);
        let recording_width = width_of(&render(idle));

        let mut notice = Pill::new(false);
        notice.view = PillView::Notice {
            notice: Notice::NoSpeech,
        };
        let notice_width = width_of(&render(notice));

        let mut undo = Pill::new(false);
        undo.view = PillView::CancelPending {
            remaining_ms: 3_000,
            from_recording: true,
        };
        let undo_width = width_of(&render(undo));

        for width in [recording_width, notice_width, undo_width] {
            assert!(width > 0.0, "every state draws a capsule");
            assert!(
                width <= WINDOW.0,
                "the capsule stays inside the window: {width}"
            );
        }
        assert_ne!(recording_width, undo_width, "the width follows the content");
    }

    #[test]
    fn the_clock_and_the_countdown_follow_the_page() {
        assert_eq!(format_clock(0), "00:00");
        assert_eq!(format_clock(999), "00:00");
        assert_eq!(format_clock(1_000), "00:01");
        assert_eq!(format_clock(65_000), "01:05");
        assert_eq!(fraction_left(3_000, CANCEL_TOTAL_MS), 1.0);
        assert_eq!(fraction_left(1_500, CANCEL_TOTAL_MS), 0.5);
        assert_eq!(fraction_left(0, CANCEL_TOTAL_MS), 0.0);
        assert_eq!(seconds_left(3_000), 3);
        assert_eq!(seconds_left(1_000), 1);
        assert_eq!(seconds_left(999), 1);
        assert_eq!(smooth_level(0.0, 1.0, 0.78), 1.0);
        assert!((smooth_level(1.0, 0.0, 0.78) - 0.78).abs() < f32::EPSILON);
    }

    #[test]
    fn the_breathing_wave_moves_and_stays_in_its_band() {
        let first = breathe_height(0.0, 0);
        let later = breathe_height(0.3, 0);
        assert!(
            (first - later).abs() > 0.01,
            "the wave moves: {first} {later}"
        );
        assert!((1.0..=18.0).contains(&later), "inside its band: {later}");
        assert_ne!(
            breathe_height(0.0, 0),
            breathe_height(0.0, 5),
            "each bar lags its left neighbour"
        );
    }

    #[test]
    fn the_spoken_label_names_the_state() {
        let mut pill = Pill::new(false);
        pill.view = recording(3_400);
        assert_eq!(pill.spoken(), "Recording 00:03");
        pill.view = PillView::CancelPending {
            remaining_ms: 2_000,
            from_recording: true,
        };
        assert_eq!(pill.spoken(), "Esc to undo");
        pill.view = PillView::Transcribing;
        assert_eq!(pill.spoken(), "Transcribing");
        pill.ui_ja = true;
        assert_eq!(pill.spoken(), "文字起こし中");
    }

    #[test]
    fn the_overlay_configuration_keeps_the_pills_promises() {
        use rune::{KeyPolicy, OverlayInput};
        let configured = configured();
        let options = configured.options;
        assert_eq!(
            options.input,
            OverlayInput::Regions,
            "only regions take clicks"
        );
        assert_eq!(options.keys, KeyPolicy::None, "the pill never takes focus");
        assert!(
            options.exclude_from_capture,
            "the pill stays out of captures"
        );
        assert!(options.prewarm, "the first press shows no blank frame");
    }

    #[test]
    fn recording_clock_ticks_across_frames() {
        let mut pill = Pill::new(false);
        pill.apply(&snapshot(recording(0)));
        let mut rt = render(pill);
        assert_eq!(text_of(&rt, "time").as_deref(), Some("00:00"));
        assert_eq!(rt.state.spoken(), "Recording 00:00");

        rt.frame(0.9);
        assert_eq!(text_of(&rt, "time").as_deref(), Some("00:00"));

        rt.frame(0.1);
        assert_eq!(text_of(&rt, "time").as_deref(), Some("00:01"));
        assert_eq!(rt.state.spoken(), "Recording 00:01");

        rt.frame(64.0);
        assert_eq!(text_of(&rt, "time").as_deref(), Some("01:05"));
    }

    #[test]
    fn recording_after_an_idle_gap_starts_from_the_snapshots_elapsed_time() {
        let mut rt = render(Pill::new(false));
        rt.frame(30.0);
        rt.state.apply(&snapshot(recording(0)));
        rt.frame(0.016);
        assert_eq!(
            text_of(&rt, "time").as_deref(),
            Some("00:00"),
            "idle time before recording must not leak into the clock"
        );
        rt.frame(1.0);
        assert_eq!(text_of(&rt, "time").as_deref(), Some("00:01"));
    }

    #[test]
    fn annotation_hint_expires_as_recording_frames_advance() {
        let mut pill = Pill::new(false);
        let mut snap = snapshot(recording(0));
        snap.annotation = Some(AnnotationPill {
            images: 1,
            screen_lost: false,
        });
        pill.apply(&snap);
        let mut rt = render(pill);
        assert!(text_of(&rt, "hint").is_some());

        rt.frame(2.9);
        assert!(text_of(&rt, "hint").is_some());

        rt.frame(0.2);
        assert!(rt.state.elapsed_ms() >= HINT_MS);
        // Let the capsule's spring/exit settle so the removed hint leaves the tree.
        rt.frame(0.5);
        assert_eq!(text_of(&rt, "hint"), None);
    }

    #[test]
    fn cancel_countdown_ticks_and_drains_across_frames() {
        let mut pill = Pill::new(false);
        pill.apply(&snapshot(PillView::CancelPending {
            remaining_ms: CANCEL_TOTAL_MS,
            from_recording: true,
        }));
        let mut rt = render(pill);
        assert_eq!(text_of(&rt, "countdown-seconds").as_deref(), Some("3"));
        let (full, _) = rt.presented("countdown-left").expect("bar drawn");
        assert!(rt.state.is_animating());

        rt.frame(1.5);
        assert_eq!(text_of(&rt, "countdown-seconds").as_deref(), Some("2"));
        let (half, _) = rt.presented("countdown-left").expect("bar drawn");
        assert!(half[2] < full[2]);

        rt.frame(1.0);
        assert_eq!(text_of(&rt, "countdown-seconds").as_deref(), Some("1"));

        rt.frame(0.6);
        assert_eq!(rt.state.remaining_ms(), 0);
        assert!(!rt.state.is_animating());
    }

    #[test]
    fn resuming_recording_from_cancel_continues_from_recorded_elapsed_ms() {
        let mut rt = render(Pill::new(false));
        rt.state.apply(&snapshot(PillView::CancelPending {
            remaining_ms: CANCEL_TOTAL_MS,
            from_recording: true,
        }));
        rt.frame(1.2);
        rt.state.apply(&snapshot(recording(4_200)));
        rt.frame(0.016);
        assert_eq!(text_of(&rt, "time").as_deref(), Some("00:04"));

        rt.frame(1.0);
        assert_eq!(text_of(&rt, "time").as_deref(), Some("00:05"));
    }
}
