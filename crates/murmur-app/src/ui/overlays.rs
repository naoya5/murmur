//! The overlays drawn over a screen: the confirmation sheet, the toast stack and the update
//! banner.
//!
//! A port of `src/components/{Sheet,Toast,UpdateBanner}.tsx`. The sheet and the toasts are
//! absolute children of the window root, so they draw over whatever the screen laid out and no
//! scroll container can clip them; the banner sits at the top of the content pane.

use rune::{El, Spring, col, el, row, text};

use crate::theme::{Tokens, radius, space, text as type_};
use crate::ui::controls::{button, icon_button};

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

/// What the update banner says, as `UpdateBanner` in `src/components/UpdateBanner.tsx` reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Banner {
    /// `Version 0.1.5 is available`.
    pub title: String,
    /// Why the last install failed, if it did.
    pub error: Option<String>,
    /// An install runs: the primary button says so and both are disabled.
    pub installing: bool,
    pub ready: bool,
}

/// The update banner: the version, what changed, and the button that installs it.
pub fn update_banner<S: 'static>(
    t: Tokens,
    s: &crate::i18n::Strings,
    banner: &Banner,
    on_notes: impl Fn(&mut S) + 'static,
    on_install: impl Fn(&mut S) + 'static,
    on_dismiss: impl Fn(&mut S) + 'static,
) -> El {
    let mut text_column = col()
        .key("banner-text")
        .gap(2.0)
        .min_w(0.0)
        .grow(1.0)
        .child(
            text(banner.title.clone())
                .key("banner-title")
                .font(type_::SMALL)
                .color(t.ink)
                .wrap(),
        );
    if let Some(error) = &banner.error {
        text_column = text_column.child(
            text(error.clone())
                .key("banner-error")
                .role("alert")
                .font(type_::CAPTION)
                .color(t.red)
                .wrap(),
        );
    }
    let install_label = if banner.ready {
        s.settings.update_ready
    } else if banner.installing {
        s.settings.installing
    } else if banner.error.is_some() {
        s.common.retry
    } else {
        s.settings.install_update
    };
    row()
        .key("update-banner")
        .role("status")
        .w_full()
        .min_h(44.0)
        .px(space::S3)
        .py(space::S2)
        .center_y()
        .gap(space::S2)
        .radius(radius::CONTROL)
        .fill(t.glass_solid)
        .border(1.0, t.accent_line)
        .child(
            el().key("banner-mark")
                .size(8.0, 8.0)
                .radius(radius::FULL)
                .fill(t.accent)
                .a11y_hidden(),
        )
        .child(text_column)
        .child(button(
            t,
            "banner-notes",
            s.settings.release_notes,
            false,
            banner.installing,
            on_notes,
        ))
        .child(button(
            t,
            "banner-install",
            install_label,
            true,
            banner.installing || banner.ready,
            on_install,
        ))
        .child(icon_button(
            t,
            "banner-dismiss",
            "×",
            if banner.ready {
                s.settings.cancel_prepared
            } else {
                s.settings.dismiss
            },
            banner.installing,
            on_dismiss,
        ))
}
