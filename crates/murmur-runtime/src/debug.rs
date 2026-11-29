//! Debug-build-only inputs for end-to-end tests, on the runtime side: the controller reads them
//! and release builds get `None`. The signal triggers themselves belong to the shell, because
//! they call the shell, and the Rune shell does not install them yet: `scripts/e2e.sh` still
//! drives the Tauri-era signals (G13, `plan/rune-migration.md`).
//!
//! Annotation inputs, read by the controller through the functions below (release builds get
//! `None`): `MURMUR_DEBUG_SCREEN=png-dir:<dir>` plays a PNG sequence as the screen at 2 fps;
//! `MURMUR_DEBUG_POINTER=<script.json>` plays Shift presses and strokes from a script instead
//! of watching the real keys (so a person at the Mac never changes a test);
//! `MURMUR_DEBUG_COMPOSE_DELAY_MS=<n>` delays the compose step to force its timeout.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::adapters::pointer::{PointerEvent, PointerFeed};
use crate::host::InkPoint;

fn debug_var(name: &str) -> Option<String> {
    cfg!(debug_assertions)
        .then(|| std::env::var(name).ok())
        .flatten()
        .filter(|v| !v.is_empty())
}

/// The folder of PNGs that stands in for the screen, when the test asks for one.
pub fn screen_png_dir() -> Option<PathBuf> {
    debug_var("MURMUR_DEBUG_SCREEN")?
        .strip_prefix("png-dir:")
        .map(PathBuf::from)
}

/// The pointer script that stands in for the real clicks, cursor and strokes.
pub fn pointer_script() -> Option<PathBuf> {
    debug_var("MURMUR_DEBUG_POINTER").map(PathBuf::from)
}

/// An artificial delay before the compose step (to exercise its timeout).
pub fn compose_delay() -> Option<Duration> {
    debug_var("MURMUR_DEBUG_COMPOSE_DELAY_MS")?
        .parse::<u64>()
        .ok()
        .map(Duration::from_millis)
}

/// Plays a pointer script: `{"events": [...]}` with `kind` one of `shift` (`t_ms`, `held`) or
/// `stroke` (`t0_ms`, `t1_ms`, `points`). Times are recording milliseconds; positions are
/// shares of the display. Strokes are reported like the drawing layer does, in epoch
/// milliseconds. Any other kind is ignored.
pub struct ScriptPlayer {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

pub fn play_pointer_script(
    path: &std::path::Path,
    origin: Instant,
    origin_epoch_ms: f64,
    on_pointer: Arc<dyn Fn(PointerEvent) + Send + Sync>,
    on_stroke: Arc<dyn Fn(Vec<InkPoint>, f64, f64) + Send + Sync>,
) -> Result<ScriptPlayer, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let script: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let mut events: Vec<(u64, serde_json::Value)> = script["events"]
        .as_array()
        .ok_or("script without an events array")?
        .iter()
        .map(|e| {
            let t = e["t_ms"]
                .as_u64()
                .or_else(|| e["t1_ms"].as_u64())
                .unwrap_or(0);
            (t, e.clone())
        })
        .collect();
    events.sort_by_key(|(t, _)| *t);
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let thread = std::thread::Builder::new()
        .name("pointer-script".into())
        .spawn(move || {
            for (t, event) in events {
                let due = origin + Duration::from_millis(t);
                while Instant::now() < due {
                    if flag.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                if flag.load(Ordering::SeqCst) {
                    return;
                }
                let at = |v: &serde_json::Value| -> Option<(f32, f32)> {
                    Some((v.get(0)?.as_f64()? as f32, v.get(1)?.as_f64()? as f32))
                };
                match event["kind"].as_str().unwrap_or("") {
                    "shift" => on_pointer(PointerEvent::Shift(
                        event["held"].as_bool().unwrap_or(false),
                    )),
                    "stroke" => {
                        let points: Vec<InkPoint> = event["points"]
                            .as_array()
                            .map(|pts| {
                                pts.iter()
                                    .filter_map(|p| at(p).map(|(x, y)| InkPoint { x, y }))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let t0 = event["t0_ms"].as_u64().unwrap_or(t);
                        on_stroke(
                            points,
                            origin_epoch_ms + t0 as f64,
                            origin_epoch_ms + t as f64,
                        );
                    }
                    _ => {}
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(ScriptPlayer {
        stop,
        thread: Some(thread),
    })
}

impl PointerFeed for ScriptPlayer {
    fn stop(mut self: Box<Self>) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
