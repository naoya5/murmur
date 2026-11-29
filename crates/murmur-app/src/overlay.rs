//! The annotations drawing layer: a transparent panel over the recorded display.
//!
//! A port of `src/overlay/Overlay.tsx` and `src/overlay/ink.ts` to Rune. The panel is created only
//! while the annotations experiment is on (`settings_apply` asks the host for it when the feature
//! goes on, and destroys it when the feature goes off), is never part of a screen capture, and
//! never takes focus. Clicks pass through to the app below until the user holds the modifier, when
//! the runtime turns the layer interactive and a drag draws a freehand stroke.
//!
//! The stroke rules are the page's, unchanged: a point closer than [`MIN_STEP`] to the last one is
//! dropped, a stroke of fewer than two points is a click and is not sent, a finished stroke stays
//! fully visible for [`HOLD_MS`] and then fades over [`FADE_MS`], and every point is a share of the
//! overlay (and so of the display) in 0..1. A finished stroke goes to the controller as
//! `Msg::InkStroke` with its two epoch times, as the Tauri shell's `submit_ink_stroke` did; the
//! runtime converts them to recording time.
//!
//! Drawing is Rune's: one `canvas` per visible stroke, each holding the white edge under the ember
//! line as `Shape::stroke_with` ops over a unit view box, so the points stay normalized while the
//! pen stays 4 points wide at any display scale. The fade is the element's opacity, which paints a
//! multi-piece shape once rather than blending each segment twice.

use std::sync::Arc;

use murmur_runtime::host::{InkPoint, OverlayPhase};
use rune::shape::{LineCap, Shape};
use rune::{Color, Cx, Drag, El, Phase, TextStyle, Tx, canvas, col, row, text};

use crate::pill::Strings;

/// A finished stroke stays fully opaque this long after the pointer is released.
pub const HOLD_MS: f64 = 650.0;
/// Then it fades over this long.
pub const FADE_MS: f64 = 850.0;
/// Points closer than this (as a share of the display) to the last kept point are dropped.
pub const MIN_STEP: f32 = 0.0015;
/// A stroke longer than this many points is cut: the backend does not need more detail.
pub const MAX_POINTS: usize = 2000;
/// How long the drawing hint shows after the layer appears, as the pill's own hint.
pub const HINT_MS: f64 = 3_000.0;
/// And how long it takes to fade away at the end of that.
pub const HINT_FADE_MS: f64 = 400.0;
/// The pen: the ember line over a white edge, in points (`LINE_WIDTH` / `EDGE_WIDTH` in the page).
pub const LINE_WIDTH: f32 = 4.0;
pub const EDGE_WIDTH: f32 = 7.5;

/// The ember pen (`--ink-stroke`): the same ink the bundle's pictures are drawn with.
const LINE: Color = rgb(255, 59, 48, 1.0);
/// Its white outer edge (`--ink-stroke-edge`).
const EDGE: Color = rgb(255, 255, 255, 0.92);
/// The hint's capsule, and its text: quiet enough to ignore while drawing.
const HINT_FILL: Color = rgb(12, 10, 9, 0.62);
const HINT_EDGE: Color = rgb(255, 238, 220, 0.16);
const HINT_INK: Color = rgb(255, 247, 238, 0.86);

/// An sRGB colour from the tokens' `rgba()` values, as the pill's palette is built.
const fn rgb(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

/// Opacity of a finished stroke `elapsed_ms` after its end: 1 while held, then a linear fade.
pub fn stroke_alpha(elapsed_ms: f64) -> f32 {
    if elapsed_ms <= HOLD_MS {
        return 1.0;
    }
    ((1.0 - (elapsed_ms - HOLD_MS) / FADE_MS).max(0.0)) as f32
}

/// True once a finished stroke is fully gone and can be dropped.
pub fn stroke_gone(elapsed_ms: f64) -> bool {
    elapsed_ms >= HOLD_MS + FADE_MS
}

/// Maps a pixel position to the 0..1 square of the layer, clamped.
pub fn to_unit(x: f32, y: f32, width: f32, height: f32) -> InkPoint {
    if width <= 0.0 || height <= 0.0 || !width.is_finite() || !height.is_finite() {
        return InkPoint { x: 0.0, y: 0.0 };
    }
    InkPoint {
        x: (x / width).clamp(0.0, 1.0),
        y: (y / height).clamp(0.0, 1.0),
    }
}

/// Appends `next` unless it is too close to the last point or the stroke is full.
pub fn append_point(points: &mut Vec<InkPoint>, next: InkPoint) -> bool {
    if points.len() >= MAX_POINTS {
        return false;
    }
    if let Some(last) = points.last() {
        let step = ((next.x - last.x).powi(2) + (next.y - last.y).powi(2)).sqrt();
        if step < MIN_STEP {
            return false;
        }
    }
    points.push(next);
    true
}

/// A stroke needs a visible length; a plain click is not a line.
pub fn is_stroke(points: &[InkPoint]) -> bool {
    points.len() >= 2
}

/// What a finished stroke does: the shell sends it to the controller as `Msg::InkStroke`.
pub type StrokeHandler = Arc<dyn Fn(Vec<InkPoint>, f64, f64) + Send + Sync>;

/// One stroke on the canvas: its points, and when it was released (the layer's clock, in ms).
#[derive(Debug, Clone, PartialEq)]
pub struct Stroke {
    pub points: Vec<InkPoint>,
    /// `None` while the pointer is still down: the stroke is being drawn.
    pub ended_ms: Option<f64>,
}

impl Stroke {
    /// The opacity it draws at `clock_ms`, or `None` once it is gone.
    pub fn alpha(&self, clock_ms: f64) -> Option<f32> {
        match self.ended_ms {
            None => Some(1.0),
            Some(ended) => {
                let elapsed = clock_ms - ended;
                (!stroke_gone(elapsed)).then(|| stroke_alpha(elapsed))
            }
        }
    }
}

/// The stroke the pointer is drawing, with the two clocks it needs: the layer's for the fade, the
/// epoch one the runtime converts to recording time.
#[derive(Debug, Clone)]
struct Active {
    points: Vec<InkPoint>,
    /// Epoch milliseconds when the pointer went down.
    started_epoch_ms: f64,
}

/// The drawing layer's state. `RuntimeHost::overlay_state` decides whether it draws at all and
/// `RuntimeHost::set_overlay_interactive` decides whether it hears the pointer; this type holds
/// only what the frame itself needs.
pub struct Overlay {
    /// A recording runs: the hint shows and strokes are accepted and drawn.
    pub shown: bool,
    /// The finished strokes, oldest first.
    pub strokes: Vec<Stroke>,
    /// The stroke being drawn, if the pointer is down.
    active: Option<Active>,
    /// The layer's clock, in milliseconds: `poll` advances it, the fade and the hint read it.
    pub clock_ms: f64,
    /// When the layer appeared, on that clock: the drawing hint counts from it.
    shown_at_ms: f64,
    /// The hint's language, from the UI language setting.
    pub ui_ja: bool,
    /// Whether the layer takes the pointer now (Shift held). The window's own input mode is what
    /// actually switches (`OverlayHandle::set_input`); this is the same fact on the state side.
    pub interactive: bool,
    /// What a finished stroke does. Absent in a test that only reads the canvas.
    pub on_stroke: Option<StrokeHandler>,
    /// Strokes handed to `on_stroke` so far: the tests count them.
    pub strokes_sent: u32,
}

impl Overlay {
    /// A layer with nothing on it. `ui_ja` decides the hint's language.
    pub fn new(ui_ja: bool) -> Overlay {
        Overlay {
            shown: false,
            strokes: Vec::new(),
            active: None,
            clock_ms: 0.0,
            shown_at_ms: 0.0,
            ui_ja,
            interactive: false,
            on_stroke: None,
            strokes_sent: 0,
        }
    }

    /// Takes the phase the runtime published. Hiding clears the canvas, as the page's
    /// `overlayState` handler does: a stroke never survives into the next recording.
    pub fn apply(&mut self, phase: OverlayPhase) {
        match phase {
            OverlayPhase::Shown { .. } => {
                if !self.shown {
                    self.shown = true;
                    self.shown_at_ms = self.clock_ms;
                }
            }
            OverlayPhase::Hidden => {
                self.shown = false;
                self.active = None;
                self.strokes.clear();
            }
        }
    }

    /// Whether anything moves on its own: a stroke being drawn, a fading one, or the hint.
    pub fn is_animating(&self) -> bool {
        if !self.shown {
            return false;
        }
        if self.active.is_some() {
            return false;
        }
        self.hint_alpha().is_some_and(|alpha| alpha > 0.0)
            || self
                .strokes
                .iter()
                .any(|stroke| stroke.alpha(self.clock_ms).is_some())
    }

    /// The hint's opacity now, or `None` once it is gone: it holds, then fades out.
    pub fn hint_alpha(&self) -> Option<f32> {
        if !self.shown {
            return None;
        }
        let elapsed = self.clock_ms - self.shown_at_ms;
        if elapsed >= HINT_MS {
            return None;
        }
        let fading = HINT_MS - HINT_FADE_MS;
        if elapsed <= fading {
            return Some(1.0);
        }
        Some(((HINT_MS - elapsed) / HINT_FADE_MS) as f32)
    }

    /// Drops the strokes that have faded away, so the view never walks a growing list.
    fn prune(&mut self) {
        let clock = self.clock_ms;
        self.strokes
            .retain(|stroke| stroke.alpha(clock).is_some_and(|alpha| alpha > 0.0));
    }

    /// The pointer went down at `unit`: a new stroke starts.
    pub fn pointer_down(&mut self, unit: InkPoint) {
        self.begin(unit, now_epoch_ms());
    }

    /// The pointer moved to `unit` while drawing.
    pub fn pointer_move(&mut self, unit: InkPoint) {
        if let Some(active) = self.active.as_mut() {
            append_point(&mut active.points, unit);
        }
    }

    /// The pointer was released: the stroke is finished, drawn on, and sent.
    pub fn pointer_up(&mut self) {
        self.finish(now_epoch_ms());
    }

    /// Starts a stroke at a time the caller chooses (a test passes its own).
    fn begin(&mut self, unit: InkPoint, epoch_ms: f64) {
        if !self.shown || self.active.is_some() {
            return;
        }
        self.active = Some(Active {
            points: vec![unit],
            started_epoch_ms: epoch_ms,
        });
    }

    /// Finishes the stroke at a time the caller chooses (a test passes its own).
    fn finish(&mut self, epoch_ms: f64) {
        let Some(active) = self.active.take() else {
            return;
        };
        if !is_stroke(&active.points) {
            // A click is not a line: nothing is drawn and nothing is sent.
            return;
        }
        let points = active.points;
        if let Some(on_stroke) = &self.on_stroke {
            on_stroke(points.clone(), active.started_epoch_ms, epoch_ms);
            self.strokes_sent = self.strokes_sent.saturating_add(1);
        }
        self.strokes.push(Stroke {
            points,
            ended_ms: Some(self.clock_ms),
        });
    }
}

/// Milliseconds since the Unix epoch, the clock the runtime converts to recording time.
fn now_epoch_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64() * 1_000.0)
        .unwrap_or(0.0)
}

/// The frame callback: advances the clock and keeps painting while the canvas or the hint moves.
pub fn poll(overlay: &mut Overlay, seconds: f64, _tx: &mut Tx) -> bool {
    overlay.clock_ms = seconds.max(0.0) * 1_000.0;
    overlay.prune();
    overlay.is_animating()
}

/// The layer's view. The root has no fill: whatever it leaves clear stays transparent.
pub fn view(overlay: &Overlay, _cx: &mut Cx<Overlay>) -> El {
    let mut root = col().key("overlay-root").w_full().h_full().on_drag(
        |overlay: &mut Overlay, drag: &mut Drag, _tx: &mut Tx| match drag.phase {
            Phase::Down => overlay.pointer_down(to_unit(drag.x, drag.y, drag.w, drag.h)),
            Phase::Move => overlay.pointer_move(to_unit(drag.x, drag.y, drag.w, drag.h)),
            Phase::Up => overlay.pointer_up(),
        },
    );
    if !overlay.shown {
        return root;
    }
    for (index, stroke) in overlay.strokes.iter().enumerate() {
        if let Some(alpha) = stroke.alpha(overlay.clock_ms) {
            root = root.child(ink(index, &stroke.points, alpha));
        }
    }
    // The stroke being drawn is the newest and always fully opaque.
    if let Some(active) = overlay.active.as_ref() {
        root = root.child(ink(overlay.strokes.len(), &active.points, 1.0));
    }
    if let Some(alpha) = overlay.hint_alpha() {
        root = root.child(hint(overlay.ui_ja, alpha));
    }
    root
}

/// One stroke: the white edge under the ember line, over the layer's unit square.
fn ink(index: usize, points: &[InkPoint], alpha: f32) -> El {
    let points: Vec<[f32; 2]> = points.iter().map(|point| [point.x, point.y]).collect();
    let mut shape = Shape::new()
        .stroke_with(points.clone(), false, EDGE_WIDTH, LineCap::Round, EDGE)
        .stroke_with(points, false, LINE_WIDTH, LineCap::Round, LINE);
    // Normalized points: the shape stretches to the layer, the pen stays in points.
    shape.view_box = Some([1.0, 1.0]);
    canvas(shape)
        .key(format!("ink-{index}"))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .opacity(alpha)
}

/// The drawing hint: the pill's own sentence, small and quiet, at the top of the display.
fn hint(ui_ja: bool, alpha: f32) -> El {
    let label = Strings::of(ui_ja).annotation_hint;
    col()
        .key("overlay-hint")
        .absolute(0.0, 0.0)
        .w_full()
        .items_center()
        .pt(28.0)
        .opacity(alpha)
        .child(
            row()
                .key("hint")
                .h(28.0)
                .px(12.0)
                .center_y()
                .radius(14.0)
                .fill(HINT_FILL)
                .border(1.0, HINT_EDGE)
                .child(
                    text(label.to_owned())
                        .key("hint-text")
                        .font(TextStyle::new(12.0, 500.0))
                        .color(HINT_INK),
                ),
        )
}

/// The layer's specification: a transparent, non-activating panel over the display under the
/// pointer, out of every screen capture, taking no clicks until the runtime says otherwise.
///
/// - `placement: OverlayPlacement::FullScreen` over `DisplayTarget::UnderPointer`: the whole
///   display the user is drawing on, as the Tauri panel covered the screen under the mouse.
/// - `input: OverlayInput::None`: every click passes through until `set_overlay_interactive(true)`
///   turns the layer into `OverlayInput::All` while Shift is held.
/// - `keys: KeyPolicy::None`: drawing never takes focus from the app the user types in.
/// - `exclude_from_capture: true`: the strokes stay out of Murmur's own recording.
/// - `prewarm: true`: the panel is built when the feature goes on, so the first stroke is not late.
pub fn configured() -> rune::ConfiguredOverlay<Overlay> {
    use rune::{
        DisplayTarget, KeyPolicy, OverlayInput, OverlayOptions, OverlayPlacement, OverlaySpec,
    };
    let spec = OverlaySpec {
        name: "murmur-annotations",
        // The placement covers a display; the size is only the pre-first-show guess.
        size: (1440.0, 900.0),
        edge: rune::ScreenEdge::Bottom,
        margin: 0.0,
        align: rune::Align::Center,
        inset: 0.0,
        interactive: false,
        view,
    };
    spec.options(OverlayOptions {
        placement: Some(OverlayPlacement::FullScreen),
        display: DisplayTarget::UnderPointer,
        input: OverlayInput::None,
        keys: KeyPolicy::None,
        exclude_from_capture: true,
        prewarm: true,
        ..Default::default()
    })
    .poll(poll)
}

#[cfg(test)]
mod tests;
