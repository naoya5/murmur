//! The main window: the two things Rune has to get right in Murmur's own UI, Japanese IME input
//! and CJK glyph rendering, plus the controls that drive the pill.
//!
//! The field is `rune-kit`'s `TextInput` over a `rune::TextEdit`, which is the same widget the
//! migration would use for the Dictionary and Settings screens. Rune handles composition itself
//! (`Ime::Preedit` / `Ime::Commit` through winit's IME events), so nothing here draws a candidate
//! window.

use crate::Shared;
use crate::pill::State;
use rune::{Color, Cx, El, TextEdit, TextStyle, col, el, row, text};
use rune_kit::{Button, Kit, TextInput};

/// The window's size in points.
pub const SIZE: (f32, f32) = (560.0, 400.0);

/// The main window's state.
pub struct Main {
    /// The Japanese IME field: typed text, caret, selection and composition all live here.
    pub draft: TextEdit,
    /// How many times the field was submitted with Enter.
    pub submitted: u32,
    share: Shared,
}

impl Main {
    pub fn new(share: Shared) -> Self {
        Main {
            draft: TextEdit::new(""),
            submitted: 0,
            share,
        }
    }

    /// The state the pill is in, as the window last observed it.
    pub fn pill_state(&self) -> State {
        self.share.state()
    }
}

pub fn view(main: &Main, cx: &mut Cx<Main>) -> El {
    let dark = cx.system_dark();
    let kit = Kit::neutral(dark);
    let ink = if dark {
        Color {
            r: 0.96,
            g: 0.96,
            b: 0.98,
            a: 1.0,
        }
    } else {
        Color {
            r: 0.09,
            g: 0.09,
            b: 0.11,
            a: 1.0,
        }
    };
    let faint = ink.alpha(0.6);
    let field = TextInput::new(&main.draft)
        .label("Japanese")
        .placeholder("日本語を入力してください")
        .width(None)
        .on_edit(|main: &mut Main| &mut main.draft)
        .on_submit(|main: &mut Main, _tx| main.submitted = main.submitted.saturating_add(1))
        .build(&kit);
    let mut buttons = row().key("state-buttons").gap(8.0);
    for (key, state) in [
        ("state-idle", State::Idle),
        ("state-recording", State::Recording),
        ("state-transcribing", State::Transcribing),
    ] {
        let share = main.share.clone();
        let button = Button::new(state.label())
            .on_press(move |_: &mut Main| share.set(state))
            .build(&kit);
        buttons = buttons.child(el().key(key).child(button));
    }
    let cycle = {
        let share = main.share.clone();
        let button = Button::new("Cycle")
            .on_press(move |_: &mut Main| share.cycle())
            .build(&kit);
        el().key("state-cycle").child(button)
    };
    buttons = buttons.child(cycle);
    col()
        .key("root")
        .w_full()
        .h_full()
        .padding(24.0)
        .gap(16.0)
        .child(
            text("Rune PoC: pill states and Japanese IME")
                .font(TextStyle::new(17.0, 600.0))
                .color(ink),
        )
        .child(
            text(format!(
                "pill: {} / {}",
                main.pill_state().label(),
                main.pill_state().caption()
            ))
            .key("pill-state")
            .font(TextStyle::new(13.0, 500.0))
            .color(faint),
        )
        .child(field)
        .child(
            text(format!(
                "draft: {} chars, {} submits",
                main.draft.text.chars().count(),
                main.submitted
            ))
            .key("draft-summary")
            .font(TextStyle::new(12.0, 400.0))
            .color(faint),
        )
        .child(buttons)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Ime, Runtime};

    fn render(share: Shared) -> Runtime<Main> {
        Runtime::new(Main::new(share), view, SIZE, Env::new(true, 2.0))
    }

    #[test]
    fn a_japanese_ime_commit_lands_in_the_field() {
        let mut main = Main::new(Shared::default());
        main.draft.focused = true;
        main.draft.set_caret(0);
        let mut rt = Runtime::new(main, view, SIZE, Env::new(true, 2.0));
        rt.frame(0.0);
        // Composing にほん, then committing 日本, is what the input method sends Rune.
        rt.ime(Ime::Preedit("にほん".to_owned(), None, Vec::new()));
        rt.frame(0.0);
        rt.ime(Ime::Commit("日本".to_owned()));
        rt.frame(0.0);
        assert_eq!(
            rt.state.draft.text, "日本",
            "the committed text is in the field's edit state"
        );
        let summary = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("draft-summary"))
            .and_then(|e| e.text);
        assert_eq!(
            summary.as_deref(),
            Some("draft: 2 chars, 0 submits"),
            "and the view re-reads it"
        );
    }

    #[test]
    fn a_state_button_and_cycle_drive_the_pill() {
        let share = Shared::default();
        let mut rt = render(share.clone());
        rt.frame(0.0);
        let (x, y) = rt.find("state-recording").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(
            share.state(),
            State::Recording,
            "the button writes to the shared bus"
        );
        let shown = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("pill-state"))
            .and_then(|e| e.text);
        assert_eq!(
            shown.as_deref(),
            Some("pill: Recording / 録音中"),
            "and the window shows it"
        );
        let (x, y) = rt.find("state-cycle").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(
            share.state(),
            State::Transcribing,
            "and Cycle advances it once"
        );
    }
}
