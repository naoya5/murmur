//! Headless tests for the drawings layer.
//!
//! The maths is tested directly (the unit square, the point filter, the hold and the fade) and the
//! canvas through a real `Runtime` over a real [`Overlay`], so what a stroke draws and sends is
//! what the panel would draw and send. `OverlayPhase` transitions are exercised through
//! [`Overlay::apply`], the method `RuntimeHost::overlay_state` calls.
//!
//! Nothing here touches the network, the screen or a window: the layer is a `Runtime` of its own,
//! as the pill's tests are. G7: no transcript text passes through this module.
//!
//! Headless pointer events are the view's, not the window's: `OverlayInput::None` is what keeps
//! clicks out in the app (the OS never delivers them), so a headless drag reaches `on_drag`
//! whether or not the layer is interactive, exactly as the window does once Shift is held.

use std::sync::{Arc, Mutex};

use rune::{Env, Runtime};

use super::*;

/// The layer's size in the tests: 400 x 300 points, so a quarter is a whole number.
const SIZE: (f32, f32) = (400.0, 300.0);

fn point(x: f32, y: f32) -> InkPoint {
    InkPoint { x, y }
}

fn render(overlay: Overlay) -> Runtime<Overlay> {
    let mut rt = Runtime::new(overlay, view, SIZE, Env::new(true, 1.0));
    rt.poll = Some(poll);
    rt.frame(0.0);
    rt
}

fn text_of(rt: &Runtime<Overlay>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some(key))
        .and_then(|element| element.text)
}

/// A layer showing a recording, with nothing drawn yet.
fn showing(ui_ja: bool) -> Overlay {
    let mut overlay = Overlay::new(ui_ja);
    overlay.apply(OverlayPhase::Shown {
        recording_started_ms: 0.0,
    });
    overlay
}

/// A layer with one finished stroke, sent through the pointer path.
fn with_stroke() -> Overlay {
    let mut overlay = showing(false);
    overlay.pointer_down(point(0.1, 0.2));
    overlay.pointer_move(point(0.4, 0.5));
    overlay.pointer_move(point(0.6, 0.7));
    overlay.pointer_up();
    overlay
}

#[test]
fn a_pixel_position_becomes_a_share_of_the_layer() {
    let unit = to_unit(100.0, 150.0, 400.0, 300.0);
    assert!((unit.x - 0.25).abs() < 1e-6);
    assert!((unit.y - 0.5).abs() < 1e-6);
    // Outside the layer, it clamps into it (a drag can leave the window on a second display).
    assert_eq!(to_unit(-20.0, 400.0, 400.0, 300.0), point(0.0, 1.0));
    assert_eq!(to_unit(500.0, -8.0, 400.0, 300.0), point(1.0, 0.0));
    // A layer that has not been laid out yet has no square to map into.
    assert_eq!(to_unit(10.0, 10.0, 0.0, 300.0), point(0.0, 0.0));
}

#[test]
fn points_too_close_together_are_dropped() {
    let mut points = vec![point(0.5, 0.5)];
    assert!(
        !append_point(&mut points, point(0.5001, 0.5)),
        "a step under MIN_STEP is not kept"
    );
    assert_eq!(points.len(), 1);
    assert!(
        append_point(&mut points, point(0.51, 0.5)),
        "a longer step is kept"
    );
    assert_eq!(points.len(), 2);
    // A stroke stops growing at MAX_POINTS, so one drag cannot grow without bound. The path
    // zig-zags so every step is longer than MIN_STEP and only the cap can stop it.
    let mut long = vec![point(0.0, 0.0)];
    for step in 0..MAX_POINTS + 10 {
        let x = step as f32 / MAX_POINTS as f32 * 0.99;
        let y = if step % 2 == 0 { 0.25 } else { 0.75 };
        append_point(&mut long, point(x, y));
    }
    assert_eq!(long.len(), MAX_POINTS);
}

#[test]
fn a_click_is_not_a_stroke() {
    assert!(!is_stroke(&[]));
    assert!(!is_stroke(&[point(0.2, 0.2)]));
    assert!(is_stroke(&[point(0.2, 0.2), point(0.3, 0.3)]));

    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut overlay = showing(false);
    let collected = Arc::clone(&sent);
    overlay.on_stroke = Some(Arc::new(move |points, started, ended| {
        if let Ok(mut all) = collected.lock() {
            all.push((points, started, ended));
        }
    }));
    overlay.pointer_down(point(0.2, 0.2));
    overlay.pointer_up();
    assert!(overlay.strokes.is_empty(), "a click draws nothing");
    assert_eq!(overlay.strokes_sent, 0, "and sends nothing");
    assert!(
        sent.lock().map(|all| all.len()).unwrap_or(1) == 0,
        "the handler never ran"
    );
}

#[test]
fn a_finished_stroke_holds_and_then_fades_away() {
    assert_eq!(stroke_alpha(0.0), 1.0);
    assert_eq!(stroke_alpha(HOLD_MS), 1.0, "held for 0.65 s");
    let middle = stroke_alpha(HOLD_MS + FADE_MS / 2.0);
    assert!(
        (middle - 0.5).abs() < 1e-5,
        "then a linear fade, halfway at {middle}"
    );
    assert_eq!(stroke_alpha(HOLD_MS + FADE_MS), 0.0);
    assert!(!stroke_gone(HOLD_MS + FADE_MS - 1.0));
    assert!(stroke_gone(HOLD_MS + FADE_MS));
    assert_eq!(FADE_MS, 850.0, "0.85 s, as ink.ts has it");
    assert_eq!(HOLD_MS, 650.0, "0.65 s, as ink.ts has it");
}

#[test]
fn a_stroke_fades_on_the_canvas_and_is_dropped_when_gone() {
    let mut overlay = with_stroke();
    assert_eq!(overlay.strokes.len(), 1);
    let ended = overlay.strokes.first().and_then(|stroke| stroke.ended_ms);
    assert!(ended.is_some(), "the finished stroke has its end time");
    // Halfway through the fade.
    overlay.clock_ms = ended.unwrap_or(0.0) + HOLD_MS + FADE_MS / 2.0;
    let alpha = overlay
        .strokes
        .first()
        .and_then(|stroke| stroke.alpha(overlay.clock_ms));
    assert!(
        alpha.is_some_and(|alpha| (alpha - 0.5).abs() < 1e-5),
        "the canvas paints it at half opacity"
    );
    // Once the fade is over the stroke is pruned, so the view stops drawing it and, the hint long
    // gone, nothing animates on its own.
    overlay.clock_ms = ended.unwrap_or(0.0) + HOLD_MS + FADE_MS + HINT_MS;
    overlay.prune();
    assert!(overlay.strokes.is_empty(), "a gone stroke is dropped");
    assert!(!overlay.is_animating(), "and nothing keeps painting");
}

#[test]
fn hiding_the_layer_clears_the_canvas() {
    let mut overlay = with_stroke();
    overlay.apply(OverlayPhase::Hidden);
    assert!(!overlay.shown);
    assert!(overlay.strokes.is_empty(), "strokes never survive a hide");
    assert!(overlay.hint_alpha().is_none(), "nor does the hint");
    // A stroke cannot start while the layer is hidden.
    overlay.pointer_down(point(0.5, 0.5));
    overlay.pointer_up();
    assert!(overlay.strokes.is_empty());
    // Showing again draws nothing until a stroke is made.
    overlay.apply(OverlayPhase::Shown {
        recording_started_ms: 5.0,
    });
    assert!(overlay.shown);
    assert_eq!(overlay.hint_alpha(), Some(1.0), "the hint comes back");
}

#[test]
fn the_hint_holds_and_fades_over_its_three_seconds() {
    let mut overlay = showing(true);
    assert_eq!(overlay.hint_alpha(), Some(1.0), "the hint starts opaque");
    overlay.clock_ms = HINT_MS - HINT_FADE_MS;
    assert_eq!(overlay.hint_alpha(), Some(1.0), "and holds");
    overlay.clock_ms = HINT_MS - HINT_FADE_MS / 2.0;
    let halfway = overlay.hint_alpha();
    assert!(
        halfway.is_some_and(|alpha| (alpha - 0.5).abs() < 1e-3),
        "then fades: {halfway:?}"
    );
    overlay.clock_ms = HINT_MS;
    assert_eq!(overlay.hint_alpha(), None, "and is gone by three seconds");
    assert!(!overlay.is_animating(), "a quiet layer asks for no frames");
}

#[test]
fn a_finished_stroke_is_sent_normalized_with_its_timing() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut overlay = showing(false);
    let collected = Arc::clone(&sent);
    overlay.on_stroke = Some(Arc::new(move |points, started_ms, ended_ms| {
        if let Ok(mut all) = collected.lock() {
            all.push((points, started_ms, ended_ms));
        }
    }));
    overlay.begin(point(0.25, 0.5), 1_700_000_000_000.0);
    overlay.pointer_move(point(0.5, 0.75));
    overlay.finish(1_700_000_000_400.0);
    assert_eq!(overlay.strokes_sent, 1, "one stroke, one message");
    let all = sent.lock().expect("the handler's records");
    let (points, started_ms, ended_ms) = all.first().expect("one stroke was sent");
    assert_eq!(
        points,
        &vec![point(0.25, 0.5), point(0.5, 0.75)],
        "the points are the layer's 0..1 shares"
    );
    assert_eq!(*started_ms, 1_700_000_000_000.0);
    assert_eq!(*ended_ms, 1_700_000_000_400.0);
    assert!(*ended_ms > *started_ms, "a stroke takes time to draw");
}

#[test]
fn the_panel_takes_no_clicks_and_stays_out_of_captures() {
    use rune::{DisplayTarget, KeyPolicy, OverlayInput, OverlayPlacement};
    let configured = configured();
    let options = configured.options;
    assert!(
        options.exclude_from_capture,
        "the strokes stay out of Murmur's own recording"
    );
    assert_eq!(options.keys, KeyPolicy::None, "drawing never takes focus");
    assert_eq!(
        options.input,
        OverlayInput::None,
        "clicks pass through until Shift is held"
    );
    assert_eq!(
        options.placement,
        Some(OverlayPlacement::FullScreen),
        "the layer covers the display it draws on"
    );
    assert_eq!(options.display, DisplayTarget::UnderPointer);
    assert!(
        options.prewarm,
        "the panel is ready before the first stroke"
    );
}

#[test]
fn a_hidden_layer_draws_nothing_at_all() {
    let rt = render(Overlay::new(false));
    assert!(
        rt.find("overlay-root").is_some(),
        "the root is always there"
    );
    assert!(rt.find("hint").is_none(), "no hint while hidden");
    assert!(rt.find("ink-0").is_none(), "no canvas while hidden");
}

#[test]
fn the_shown_layer_draws_the_hint_in_the_ui_language() {
    let rt = render(showing(false));
    assert!(rt.find("hint").is_some(), "the hint is drawn");
    assert_eq!(
        text_of(&rt, "hint-text").as_deref(),
        Some("Hold ⇧ and drag to draw")
    );
    let rt = render(showing(true));
    assert_eq!(
        text_of(&rt, "hint-text").as_deref(),
        Some("⇧ を押しながらドラッグで描けます")
    );
}

#[test]
fn a_drawn_stroke_gets_a_canvas_of_its_own() {
    let rt = render(with_stroke());
    assert!(rt.find("ink-0").is_some(), "the stroke has a canvas");
    assert!(rt.find("ink-1").is_none(), "and only one");
    // A second stroke draws over the first.
    let mut overlay = with_stroke();
    overlay.strokes.push(Stroke {
        points: vec![point(0.0, 0.0), point(1.0, 1.0)],
        ended_ms: None,
    });
    let rt = render(overlay);
    assert!(rt.find("ink-0").is_some());
    assert!(rt.find("ink-1").is_some());
}

#[test]
fn a_drag_on_the_canvas_draws_and_sends_one_stroke() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut overlay = showing(false);
    let collected = Arc::clone(&sent);
    overlay.on_stroke = Some(Arc::new(move |points, started_ms, ended_ms| {
        if let Ok(mut all) = collected.lock() {
            all.push((points, started_ms, ended_ms));
        }
    }));
    let mut rt = render(overlay);
    assert!(rt.find("hint").is_some(), "the layer is showing");
    // A freehand drag across the display: down, two moves, up.
    rt.pointer_down(100.0, 150.0);
    rt.frame(0.0);
    rt.pointer_move(200.0, 150.0);
    rt.frame(0.0);
    rt.pointer_move(300.0, 200.0);
    rt.frame(0.0);
    rt.pointer_up(300.0, 200.0);
    rt.frame(0.0);
    assert_eq!(rt.state.strokes_sent, 1, "the drag made one stroke");
    let all = sent.lock().expect("the handler's records");
    let (points, started_ms, ended_ms) = all.first().expect("one stroke was sent");
    assert!(points.len() >= 2, "a line needs two points");
    assert!(points.iter().all(|point| (0.0..=1.0).contains(&point.x)));
    assert!(points.iter().all(|point| (0.0..=1.0).contains(&point.y)));
    assert!(*ended_ms >= *started_ms, "the two epoch times are in order");
    // The canvas the frame after the release draws it.
    assert!(rt.find("ink-0").is_some(), "the stroke is on the canvas");
}

#[test]
fn a_drag_while_hidden_draws_nothing() {
    let mut rt = render(Overlay::new(false));
    rt.pointer_down(100.0, 100.0);
    rt.frame(0.0);
    rt.pointer_move(220.0, 180.0);
    rt.frame(0.0);
    rt.pointer_up(220.0, 180.0);
    rt.frame(0.0);
    assert_eq!(rt.state.strokes_sent, 0);
    assert!(rt.state.strokes.is_empty());
    assert!(rt.find("ink-0").is_none());
}

#[test]
fn an_epoch_clock_is_reported_in_milliseconds() {
    // A sanity check on the clock the runtime converts: after 2024, and a finite number.
    let now = now_epoch_ms();
    assert!(now > 1_700_000_000_000.0, "{now}");
    assert!(now.is_finite());
}

#[test]
fn the_pen_paints_the_ink_the_bundle_pictures_are_drawn_with() {
    // The overlay draws what the user sees while drawing; `adapters::draw` draws the same ink into
    // the bundle's pictures, after the panel is gone. One colour or the two read differently.
    let (r, g, b) = murmur_runtime::adapters::draw::INK_STROKE_RGB;
    assert_eq!(
        LINE,
        Color {
            r: r as f32,
            g: g as f32,
            b: b as f32,
            a: 1.0,
        }
    );
}
