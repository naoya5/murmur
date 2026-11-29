//! The two overlays: the confirmation sheet and the toast stack.
//!
//! A port of `src/components/{Sheet,Toast}.tsx`. Both are absolute children of the window root, so
//! they draw over whatever the screen laid out and no scroll container can clip them.

use rune::{El, Spring, col, el, row, text};

use crate::theme::{Tokens, radius, space, text as type_};

/// What a confirmation sheet asks, and what its confirm button is called.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirm {
    /// The key the sheet is found by, so a test can look for the sheet it expects.
    pub key: &'static str,
    pub title: String,
    pub body: String,
    pub confirm_label: String,
    pub cancel_label: String,
    /// Paints the confirm button in the danger colour: the action destroys something.
    pub destructive: bool,
}

/// A confirmation sheet over a dimmed window. Esc and a click outside both cancel, as the React
/// sheet's backdrop did.
pub fn sheet<S: 'static>(
    t: Tokens,
    confirm: &Confirm,
    on_confirm: impl Fn(&mut S) + 'static,
    on_cancel: impl Fn(&mut S) + Clone + 'static,
) -> El {
    let dismiss = on_cancel.clone();
    let dialog = col()
        .key(confirm.key)
        .role("alertdialog")
        .label(confirm.title.clone())
        .modal(true, dismiss)
        .w(360.0)
        .padding(space::S5)
        .gap(space::S3)
        .radius(radius::SHEET)
        .fill(t.glass_solid)
        .border(1.0, t.glass_edge)
        .shadow(16.0, 36.0, t.shadow)
        .child(
            text(confirm.title.clone())
                .key("sheet-title")
                .font(type_::TITLE)
                .color(t.ink)
                .wrap(),
        )
        .child(
            text(confirm.body.clone())
                .key("sheet-body")
                .font(type_::SMALL)
                .color(t.ink2)
                .wrap(),
        )
        .child(
            row()
                .key("sheet-actions")
                .w_full()
                .justify_end()
                .gap(space::S2)
                .child(sheet_button(
                    t,
                    "sheet-cancel",
                    confirm.cancel_label.clone(),
                    false,
                    false,
                    on_cancel,
                ))
                .child(sheet_button(
                    t,
                    "sheet-confirm",
                    confirm.confirm_label.clone(),
                    true,
                    confirm.destructive,
                    on_confirm,
                )),
        );
    el().key("scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .fill(t.scrim)
        .child(dialog)
}

/// One of a sheet's two buttons.
fn sheet_button<S: 'static>(
    t: Tokens,
    key: &'static str,
    label: String,
    primary: bool,
    destructive: bool,
    action: impl Fn(&mut S) + 'static,
) -> El {
    let fill = if !primary {
        t.fill
    } else if destructive {
        t.red
    } else {
        t.accent
    };
    let ink = if primary && !destructive {
        t.accent_ink
    } else {
        t.ink
    };
    el().key(key)
        .role("button")
        .label(label.clone())
        .h(28.0)
        .px(space::S3)
        .center()
        .radius(radius::CONTROL)
        .fill(fill)
        .border(1.0, fill.alpha(0.5))
        .focusable(true)
        .hover(fill.alpha(0.88))
        .press(fill.alpha(0.75))
        .on_press(action)
        .child(
            text(label)
                .key("label")
                .font(type_::SMALL)
                .color(ink)
                .a11y_hidden(),
        )
}

/// One toast: the check mark and the sentence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toast {
    /// Monotonic, so two identical messages are two entries.
    pub id: u64,
    pub text: String,
}

/// The toast stack: the newest at the bottom, over the content pane's lower edge.
pub fn toasts(t: Tokens, entries: &[Toast]) -> El {
    let mut stack = col()
        .key("toasts")
        .role("status")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .justify_end()
        .items_center()
        .padding(space::S6)
        .gap(space::S2);
    for entry in entries {
        stack = stack.child(
            row()
                .key(format!("toast-{}", entry.id))
                .w_fit()
                .h(30.0)
                .px(space::S3)
                .center_y()
                .gap(space::S2)
                .radius(radius::FULL)
                .fill(t.glass_solid)
                .border(1.0, t.glass_edge)
                .shadow(6.0, 18.0, t.shadow)
                .motion(Spring::new(0.34, 0.86))
                .child(
                    text("✓".to_owned())
                        .key("toast-check")
                        .font(type_::SMALL)
                        .color(t.green)
                        .a11y_hidden(),
                )
                .child(
                    text(entry.text.clone())
                        .key("toast-text")
                        .font(type_::SMALL)
                        .color(t.ink),
                ),
        );
    }
    stack
}

/// The sentence the newest toast is showing, for a screen or a headless test to read.
pub fn toast_text(entries: &[Toast]) -> Option<&str> {
    entries.last().map(|entry| entry.text.as_str())
}
