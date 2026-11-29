//! The menu bar icon, through Rune's own tray API (`rune::Tray`, a `tray-icon` and `muda` wrapper).
//!
//! On macOS the icon must be created on the main thread and the handle must outlive the event
//! loop, so [`install`] returns it: dropping it removes the icon again.
//!
//! Rune has no `App::on_tray` hook; the callback is the closure given to `Tray::new`, which runs on
//! the main thread on macOS. It writes to the [`Shared`] bus, the same one the hotkey and the main
//! window use.

use crate::Shared;
use crate::pill::State;
use rune::{Tray, TrayError, TrayEvent, TrayIcon, TrayItem, TraySpec};

/// The icon in pixels: 44 x 44 is 22 points at 2x, the size macOS expects.
const ICON: u32 = 44;

/// Adds the menu bar icon. Returns `None` when the platform has no tray, which is not fatal.
pub fn install(share: Shared) -> Option<Tray> {
    let spec = TraySpec::new("dev.murmur.rune-poc", "Murmur Rune PoC", icon())
        .tooltip("Murmur Rune PoC")
        .menu(menu());
    match Tray::new(spec, move |event| on_event(&share, event)) {
        Ok(tray) => Some(tray),
        Err(error) => {
            report(&error);
            None
        }
    }
}

fn menu() -> Vec<TrayItem> {
    vec![
        TrayItem::action("cycle", "Next pill state"),
        TrayItem::Separator,
        TrayItem::action("idle", "Idle"),
        TrayItem::action("recording", "Recording"),
        TrayItem::action("transcribing", "Transcribing"),
        TrayItem::Separator,
        TrayItem::action("quit", "Quit"),
    ]
}

fn on_event(share: &Shared, event: TrayEvent) {
    match event {
        TrayEvent::Activate { .. } => share.cycle(),
        TrayEvent::Menu(id) => match id.as_str() {
            "cycle" => share.cycle(),
            "idle" => share.set(State::Idle),
            "recording" => share.set(State::Recording),
            "transcribing" => share.set(State::Transcribing),
            "quit" => share.quit(),
            _ => {}
        },
        // `TrayEvent` is `#[non_exhaustive]`.
        _ => {}
    }
}

fn report(error: &TrayError) {
    match error {
        TrayError::Unsupported => eprintln!("tray: not supported on this platform"),
        TrayError::Backend(why) => eprintln!("tray: {why}"),
        // `TrayError` is `#[non_exhaustive]`.
        other => eprintln!("tray: {other:?}"),
    }
}

/// A template image: macOS masks the alpha channel and tints the glyph for light and dark menu bars.
fn icon() -> TrayIcon {
    TrayIcon::rgba(ICON, ICON, dot()).template(true)
}

/// One filled dot with a single soft edge pixel, in straight (not premultiplied) RGBA.
fn dot() -> Vec<u8> {
    let mut pixels = vec![0_u8; (ICON * ICON * 4) as usize];
    let center = (ICON as f32 - 1.0) / 2.0;
    for y in 0..ICON {
        for x in 0..ICON {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let radius = (dx * dx + dy * dy).sqrt();
            // A filled dot with one soft edge pixel, the shape of a recording indicator.
            let alpha = if radius <= 7.0 {
                255
            } else if radius < 8.0 {
                (((8.0 - radius) * 255.0) as u8).max(1)
            } else {
                0
            };
            let at = ((y * ICON + x) * 4) as usize;
            pixels[at + 3] = alpha;
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_names_every_pill_state_and_quit() {
        let items = menu();
        let ids: Vec<&str> = items
            .iter()
            .filter_map(|item| match item {
                TrayItem::Action { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(ids, ["cycle", "idle", "recording", "transcribing", "quit"]);
    }

    #[test]
    fn the_icon_is_a_centred_dot_with_an_alpha_mask() {
        let pixels = dot();
        assert_eq!(
            pixels.len(),
            (ICON * ICON * 4) as usize,
            "one straight RGBA texel per pixel"
        );
        let alpha_at = |x: u32, y: u32| pixels[((y * ICON + x) * 4 + 3) as usize];
        assert_eq!(
            alpha_at(ICON / 2, ICON / 2),
            255,
            "the dot's middle is opaque"
        );
        assert_eq!(alpha_at(0, 0), 0, "the corners are transparent");
        assert_eq!(alpha_at(ICON - 1, ICON - 1), 0);
    }
}
