//! The recording pill: Murmur's transparent capsule, drawn by Rune over the desktop.
//!
//! The capsule's material is native Liquid Glass (`SystemMaterial::Glass`, which Rune resolves to
//! `NSGlassEffectView` on macOS 26 and later and to the popover vibrancy material before that)
//! behind a single rounded element, so the glass is cut to the capsule instead of to the whole
//! window. Everything the root leaves clear stays transparent, and only the capsule takes clicks:
//! the overlay runs `OverlayInput::Regions` and the capsule is its one `El::hit()` element, so a
//! click outside it reaches the app below.
//!
//! The window never changes size. The capsule springs between [`State::width`] values inside it,
//! which is what Murmur needs and what today's fixed-width pill window cannot do (see
//! `src-tauri/src/windows.rs`, `PILL_WINDOW`).

use rune::{Color, Cx, El, Shadow, Spring, SystemMaterial, TextStyle, col, el, row, text};

/// The overlay window in points: the widest capsule plus a transparent margin on every side, where
/// the transcribing glow is drawn. Fixed for the window's whole life.
pub const WINDOW: (f32, f32) = (280.0, 96.0);
/// Capsule height in points. The corner radius is half of it.
pub const CAPSULE_HEIGHT: f32 = 40.0;
/// Gap between the capsule and the bottom of the visible screen area, in points.
pub const MARGIN: f32 = 20.0;

/// What the pill shows. Murmur's own pill has more states (refining, translating, notice, undo);
/// three are enough to prove that the capsule changes width, material and content per state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Idle,
    Recording,
    Transcribing,
}

impl State {
    /// The state the next hotkey press, tray click or capsule click moves to.
    pub const fn next(self) -> Self {
        match self {
            State::Idle => State::Recording,
            State::Recording => State::Transcribing,
            State::Transcribing => State::Idle,
        }
    }

    /// The English label the capsule draws.
    pub const fn label(self) -> &'static str {
        match self {
            State::Idle => "Idle",
            State::Recording => "Recording",
            State::Transcribing => "Transcribing",
        }
    }

    /// Capsule width in points. The width springs between states.
    pub const fn width(self) -> f32 {
        match self {
            State::Idle => 104.0,
            State::Recording => 208.0,
            State::Transcribing => 184.0,
        }
    }

    /// The indicator dot's colour.
    const fn tone(self) -> Color {
        match self {
            State::Idle => Color {
                r: 0.55,
                g: 0.56,
                b: 0.60,
                a: 1.0,
            },
            State::Recording => Color {
                r: 0.98,
                g: 0.27,
                b: 0.32,
                a: 1.0,
            },
            State::Transcribing => Color {
                r: 0.32,
                g: 0.60,
                b: 1.0,
                a: 1.0,
            },
        }
    }

    /// The Japanese caption. It also proves CJK glyphs reach Hiragino Sans through Rune's CoreText
    /// fallback, with no font shipped by the app.
    pub const fn caption(self) -> &'static str {
        match self {
            State::Idle => "待機",
            State::Recording => "録音中",
            State::Transcribing => "文字起こし",
        }
    }

    /// Round trip for the shared atomic slot, so a state can cross threads.
    pub const fn from_slot(slot: u8) -> Self {
        match slot {
            1 => State::Recording,
            2 => State::Transcribing,
            _ => State::Idle,
        }
    }

    /// This state's [`State::from_slot`] value.
    pub const fn slot(self) -> u8 {
        match self {
            State::Idle => 0,
            State::Recording => 1,
            State::Transcribing => 2,
        }
    }
}

/// The overlay's own state. `OverlayHandle::update` replaces it whole, so it holds nothing but what
/// the capsule draws and what the headless tests read back.
#[derive(Debug, Default)]
pub struct Pill {
    pub state: State,
    /// How many times the capsule was clicked.
    pub presses: u32,
}

impl Pill {
    pub const fn new() -> Self {
        Pill {
            state: State::Idle,
            presses: 0,
        }
    }
}

/// The capsule's view. The root has no fill: whatever it leaves clear stays transparent.
pub fn view(pill: &Pill, cx: &mut Cx<Pill>) -> El {
    let dark = cx.system_dark();
    let ink = if dark {
        Color {
            r: 0.97,
            g: 0.97,
            b: 0.99,
            a: 1.0,
        }
    } else {
        Color {
            r: 0.08,
            g: 0.08,
            b: 0.10,
            a: 1.0,
        }
    };
    let mut capsule = row()
        .key("capsule")
        .size(pill.state.width(), CAPSULE_HEIGHT)
        .radius(CAPSULE_HEIGHT / 2.0)
        .px(18.0)
        .center()
        .gap(10.0)
        .continuous_corners()
        .border(1.0, ink.alpha(0.16))
        .box_shadow(Shadow::core_animation(
            0.0,
            6.0,
            16.0,
            Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.3,
            },
        ))
        .system_material(SystemMaterial::Glass)
        .motion(Spring::new(0.3, 0.12))
        .hit()
        .on_press(|pill: &mut Pill| {
            pill.presses = pill.presses.saturating_add(1);
            pill.state = pill.state.next();
        })
        .child(
            el().key("dot")
                .size(8.0, 8.0)
                .radius(4.0)
                .fill(pill.state.tone()),
        )
        .child(
            text(pill.state.label())
                .key("label")
                .font(TextStyle::new(13.0, 600.0))
                .color(ink),
        )
        .child(
            text(pill.state.caption())
                .key("caption")
                .font(TextStyle::new(12.0, 400.0))
                .color(ink.alpha(0.62)),
        );
    if pill.state == State::Recording {
        capsule = capsule.child(level_meter());
    }
    col()
        .key("pill-root")
        .w_full()
        .h_full()
        .center()
        .child(capsule)
}

/// Four bars at a fixed ratio: a frame shows a level without any real audio.
fn level_meter() -> El {
    let mut bars = row().key("meter").items_center().gap(3.0);
    for height in [5.0_f32, 12.0, 8.0, 14.0] {
        bars = bars.child(el().size(2.0, height).radius(1.0).fill(Color {
            r: 0.98,
            g: 0.27,
            b: 0.32,
            a: 0.85,
        }));
    }
    bars
}

/// The overlay's configuration, which is where Murmur's pill requirements are declared:
///
/// - `OverlaySpec` bottom edge, centred: the capsule sits 20 points above the bottom of the screen
///   and the panel itself is a non-activating `NSPanel` at status level on every Space.
/// - `input: OverlayInput::Regions`: only elements marked `El::hit()` (the capsule) take clicks.
/// - `keys: KeyPolicy::None`: showing the pill never takes focus from the app the user types in.
/// - `exclude_from_capture: true`: `NSWindowSharingType::None` while the panel is shown.
/// - `prewarm: true`: the native host is built at startup, so the first press shows no blank frame.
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    fn render(state: State) -> Runtime<Pill> {
        let mut rt = Runtime::new(
            Pill { state, presses: 0 },
            view,
            WINDOW,
            Env::new(true, 2.0),
        );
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

    #[test]
    fn the_capsule_draws_its_state_in_english_and_japanese() {
        let rt = render(State::Recording);
        assert_eq!(text_of(&rt, "label").as_deref(), Some("Recording"));
        assert_eq!(text_of(&rt, "caption").as_deref(), Some("録音中"));
        assert!(rt.find("capsule").is_some(), "the capsule is laid out");
        assert!(rt.presented("capsule").is_some(), "and drawn");
    }

    #[test]
    fn the_capsule_grows_and_stays_inside_the_window() {
        let idle = render(State::Idle);
        let recording = render(State::Recording);
        let transcribing = render(State::Transcribing);
        assert!(
            (width_of(&idle) - State::Idle.width()).abs() < 0.5,
            "idle draws at its own width"
        );
        assert!(
            width_of(&recording) > width_of(&idle) + 80.0,
            "recording is the wider capsule: {} vs {}",
            width_of(&idle),
            width_of(&recording)
        );
        for rt in [&idle, &recording, &transcribing] {
            assert!(
                width_of(rt) <= WINDOW.0,
                "the capsule stays inside the window"
            );
        }
    }

    #[test]
    fn a_click_on_the_capsule_advances_the_state() {
        let mut rt = render(State::Idle);
        let (x, y) = rt.find("capsule").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.state, State::Recording);
        assert_eq!(rt.state.presses, 1);
        assert_eq!(text_of(&rt, "label").as_deref(), Some("Recording"));
    }

    #[test]
    fn the_level_meter_is_part_of_the_capsule_only_while_recording() {
        let idle = render(State::Idle);
        let recording = render(State::Recording);
        assert!(idle.find("meter").is_none(), "no meter while idle");
        let (capsule, _) = recording.presented("capsule").unwrap();
        let (meter, _) = recording.presented("meter").unwrap();
        assert!(
            meter[0] >= capsule[0] && meter[0] + meter[2] <= capsule[0] + capsule[2],
            "the meter sits inside the capsule"
        );
    }
}
