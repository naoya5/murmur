//! The controls the screens share: a button, a switch, a setting row, a segmented control, a tab
//! bar, a dropdown, a number field and a key recorder.
//!
//! A port of `src/components/{Button,Toggle,Segmented,Tabs,Select,TextField,KeyRecorder}.tsx`.
//! Each control is a plain element tree, so a headless `Runtime` finds it by key and presses it,
//! and the handlers write the screen's own state, exactly as the React props did.

use rune::{Align, El, Key, Spring, Tx, col, el, row, text};

use crate::hotkey::{combo_from_event, parse_accelerator};
use crate::theme::{Tokens, geometry, radius, space, text as type_};
use crate::ui::primitives::{alpha, hint};

/// A push button. `primary` fills it with the ember and paints dark ink on it.
pub fn button<S: 'static>(
    t: Tokens,
    key: impl Into<String>,
    label: impl Into<String>,
    primary: bool,
    disabled: bool,
    action: impl Fn(&mut S) + 'static,
) -> El {
    button_tx(t, key, label, primary, disabled, move |state: &mut S, _| {
        action(state)
    })
}

/// A button whose action needs the event transaction, for example to request a native dialog.
pub fn button_tx<S: 'static>(
    t: Tokens,
    key: impl Into<String>,
    label: impl Into<String>,
    primary: bool,
    disabled: bool,
    action: impl Fn(&mut S, &mut Tx) + 'static,
) -> El {
    let (fill, ink) = if primary {
        (t.accent, t.accent_ink)
    } else {
        (t.fill, t.ink)
    };
    let label = label.into();
    let mut control = el()
        .key(key)
        .role("button")
        .label(label.clone())
        .h(geometry::CONTROL_H)
        .px(space::S3)
        .center()
        .radius(radius::CONTROL)
        .fill(fill)
        .border(1.0, if primary { t.accent_line } else { t.hairline })
        .focusable(!disabled)
        .child(
            text(label)
                .key("label")
                .font(type_::SMALL.lh(16.0))
                .color(ink)
                .a11y_hidden(),
        );
    if disabled {
        return control.opacity(0.45).disabled(true);
    }
    control = control
        .hover(if primary { t.accent_hi } else { t.fill_hover })
        .press(if primary { t.accent_lo } else { t.fill_active })
        .on_press_tx(action);
    control
}

/// A square glyph button: the quiet action at the end of a history row.
pub fn icon_button<S: 'static>(
    t: Tokens,
    key: impl Into<String>,
    glyph: &str,
    label: impl Into<String>,
    disabled: bool,
    action: impl Fn(&mut S) + 'static,
) -> El {
    let mut control = el()
        .key(key)
        .role("button")
        .label(label)
        .size(24.0, 24.0)
        .center()
        .radius(radius::SM)
        .focusable(!disabled)
        .child(
            text(glyph.to_owned())
                .key("glyph")
                .font(type_::SMALL)
                .color(t.ink2)
                .a11y_hidden(),
        );
    if disabled {
        return control.opacity(0.4).disabled(true);
    }
    control = control.on_press(action);
    control
}

/// A switch: the track and its knob. The row around it owns the press.
pub fn toggle(t: Tokens, on: bool) -> El {
    let (w, h, k) = (36.0, 20.0, 16.0);
    let inset = (h - k) / 2.0;
    let mut track = el()
        .key("switch")
        .size(w, h)
        .radius(radius::FULL)
        .border(1.0, if on { t.accent_line } else { t.hairline })
        .motion(Spring::new(0.34, 0.9));
    track = if on {
        track.gradient(t.accent_hi, t.accent_lo)
    } else {
        track.fill(t.fill_active)
    };
    track
        .child(
            el().key("knob")
                .size(k, k)
                .absolute(if on { w - k - inset } else { inset }, inset)
                .radius(radius::FULL)
                .fill(crate::theme::rgb(255, 250, 244, 0.96))
                .shadow(1.0, 3.0, t.shadow)
                .lead(Spring::new(0.3, 0.8), Spring::new(0.3, 0.85))
                .a11y_hidden(),
        )
        .a11y_hidden()
}

/// A setting row: the label, an optional hint and error line, and one control on the right. A
/// `press` makes the whole row the switch, as the React rows were.
#[allow(clippy::too_many_arguments)]
pub fn setting_row<S: 'static>(
    t: Tokens,
    key: impl Into<String>,
    label: impl Into<String>,
    detail: Option<String>,
    error: Option<String>,
    checked: Option<bool>,
    control: El,
    press: Option<impl Fn(&mut S) + 'static>,
) -> El {
    setting_row_with_icon(t, None, key, label, detail, error, checked, control, press)
}

/// A setting row with an optional leading Lucide icon, matching `Row` in `src/views/Settings.tsx`.
#[allow(clippy::too_many_arguments)]
pub fn setting_row_with_icon<S: 'static>(
    t: Tokens,
    leading: Option<crate::ui::Icon>,
    key: impl Into<String>,
    label: impl Into<String>,
    detail: Option<String>,
    error: Option<String>,
    checked: Option<bool>,
    control: El,
    press: Option<impl Fn(&mut S) + 'static>,
) -> El {
    let label = label.into();
    let mut body = col().key("body").gap(2.0).min_w(0.0).grow(1.0).child(
        text(label.clone())
            .key("row-label")
            .font(type_::BODY)
            .color(t.ink)
            .a11y_hidden(),
    );
    if let Some(detail) = detail {
        body = body.child(hint(t, detail));
    }
    if let Some(error) = error {
        body = body.child(
            text(error)
                .key("row-error")
                .role("alert")
                .font(type_::SMALL)
                .color(t.red)
                .wrap()
                .max_w(420.0),
        );
    }
    let mut line = row().key("row-body").w_full().items_center().gap(space::S3);
    if let Some(icon_kind) = leading {
        line = line.child(crate::ui::icon(icon_kind, 16.0, t.ink3));
    }
    line = line
        .child(body)
        .child(el().key("row-control").w_fit().child(control));
    let mut whole = col()
        .key(key)
        .w_full()
        .padding(space::S3)
        .gap(space::S1)
        .child(line);
    if let Some(checked) = checked {
        whole = whole.role("switch").label(label.clone()).checked(checked);
    }
    if let Some(press) = press {
        whole = whole
            .radius(radius::SM)
            .hover(t.fill_hover)
            .press(t.fill_active)
            .focusable(true)
            .on_press(press);
    }
    whole
}

/// A row that navigates: the label with a trailing word, pressed as one control.
pub fn link_row<S: 'static>(
    t: Tokens,
    key: impl Into<String>,
    label: impl Into<String>,
    detail: Option<String>,
    trailing: impl Into<String>,
    action: impl Fn(&mut S) + 'static,
) -> El {
    link_row_with_icon(t, None, key, label, detail, trailing, action)
}

/// A link row with an optional leading Lucide icon.
pub fn link_row_with_icon<S: 'static>(
    t: Tokens,
    icon_kind: Option<super::Icon>,
    key: impl Into<String>,
    label: impl Into<String>,
    detail: Option<String>,
    trailing: impl Into<String>,
    action: impl Fn(&mut S) + 'static,
) -> El {
    let label = label.into();
    let mut body = col().key("body").gap(2.0).min_w(0.0).grow(1.0).child(
        text(label.clone())
            .key("row-label")
            .font(type_::BODY)
            .color(t.ink)
            .a11y_hidden(),
    );
    if let Some(detail) = detail {
        body = body.child(hint(t, detail));
    }
    let mut line = row().key("row-body").w_full().items_center().gap(space::S3);
    if let Some(kind) = icon_kind {
        line = line.child(super::icon(kind, 16.0, t.ink3));
    }
    line = line.child(body).child(
        text(trailing)
            .key("trailing")
            .font(type_::SMALL)
            .color(t.ink3)
            .a11y_hidden(),
    );
    col()
        .key(key)
        .w_full()
        .padding(space::S3)
        .radius(radius::SM)
        .hover(t.fill_hover)
        .press(t.fill_active)
        .focusable(true)
        .role("button")
        .label(label)
        .on_press(action)
        .child(line)
}

/// A row that is only a paragraph: the storage note, the cleanup note, the privacy note.
pub fn note_row(t: Tokens, key: impl Into<String>, body: impl Into<String>) -> El {
    col().key(key).w_full().padding(space::S3).child(
        text(body)
            .key("row-note")
            .font(type_::SMALL)
            .color(t.ink3)
            .wrap()
            .max_w(620.0),
    )
}

/// A label and a value on one line: the version, the engine, the settings format.
pub fn card_row(
    t: Tokens,
    key: impl Into<String>,
    label: impl Into<String>,
    value: impl Into<String>,
) -> El {
    row()
        .key(key)
        .w_full()
        .padding(space::S3)
        .items_center()
        .justify_between()
        .gap(space::S3)
        .child(text(label).key("row-label").font(type_::BODY).color(t.ink))
        .child(
            text(value)
                .key("row-value")
                .font(type_::NUMERIC)
                .color(t.ink2)
                .align(Align::End),
        )
}

/// What a key recorder is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// Waiting for the user's keys.
    Listening,
    /// A recorded combination.
    Combo,
    /// Nothing recorded, and nothing being recorded.
    Empty,
}

/// A key recorder: press it, press a combination, done. Esc cancels, and Backspace clears when the
/// field is clearable, the keys `KeyRecorder.tsx` took.
#[allow(clippy::too_many_arguments)]
pub fn key_recorder<S: 'static>(
    t: Tokens,
    key: &'static str,
    label: &str,
    value: Option<&str>,
    state: Recorded,
    hint_text: &str,
    clearable: bool,
    cancel_hint: &str,
    on_start: impl Fn(&mut S, &mut Tx) + 'static,
    on_record: impl Fn(&mut S, Option<String>) + 'static,
) -> El {
    let tokens = match state {
        Recorded::Listening => Vec::new(),
        _ => value
            .map(|acc| parse_accelerator(acc).tokens())
            .unwrap_or_default(),
    };
    let mut face = row().key("keys").h(22.0).center_y().gap(3.0);
    if tokens.is_empty() {
        face = face.child(
            text(if state == Recorded::Listening {
                hint_text.to_owned()
            } else {
                "-".to_owned()
            })
            .key("placeholder")
            .font(type_::SMALL)
            .color(t.ink3)
            .a11y_hidden(),
        );
    } else {
        for (index, token) in tokens.into_iter().enumerate() {
            face = face.child(
                el().key(format!("key-{index}"))
                    .h(20.0)
                    .min_w(20.0)
                    .px(5.0)
                    .center()
                    .radius(5.0)
                    .fill(t.fill)
                    .border(1.0, t.hairline)
                    .child(
                        text(token)
                            .font(type_::NUMERIC_SMALL)
                            .color(t.ink)
                            .a11y_hidden(),
                    )
                    .a11y_hidden(),
            );
        }
    }
    let mut control = el()
        .key(key)
        .role("button")
        .label(label.to_owned())
        .checked(state == Recorded::Listening)
        .min_w(56.0)
        .h(28.0)
        .px(space::S3)
        .center()
        .radius(radius::CONTROL)
        .fill(if state == Recorded::Listening {
            t.accent_soft
        } else {
            t.fill
        })
        .border(
            1.0,
            if state == Recorded::Listening {
                t.accent_line
            } else {
                t.hairline
            },
        )
        .focusable(true)
        .hover(t.fill_hover)
        .press(t.fill_active)
        .on_press_tx(on_start)
        .child(face);
    if state == Recorded::Listening {
        control = control.child(
            text(cancel_hint.to_owned())
                .key("cancel-hint")
                .font(type_::CAPTION)
                .color(t.ink3)
                .absolute(0.0, 26.0)
                .a11y_hidden(),
        );
    }
    control.on_key(move |s: &mut S, event: &rune::KeyEvent, _tx: &mut Tx| {
        if event.key == Key::Escape {
            on_record(s, None);
            return true;
        }
        let combo = combo_from_event(event);
        if clearable && event.key == Key::Backspace && !combo.has_modifier() {
            on_record(s, None);
            return true;
        }
        if !combo.is_complete() {
            // A modifier on its own keeps the recorder listening.
            return true;
        }
        let accelerator = combo.to_accelerator();
        on_record(s, Some(accelerator));
        true
    })
}

/// A segmented control: one row of labels with a raised thumb under the selected one.
pub fn segmented<S: 'static>(
    t: Tokens,
    key: impl Into<String>,
    label: &str,
    options: &[&str],
    selected: usize,
    disabled: bool,
    on_pick: impl Fn(&mut S, usize) + Clone + 'static,
) -> El {
    if options.is_empty() {
        return el().key(key).w_fit();
    }
    let count = options.len();
    let selected = selected.min(count - 1);
    let widest = options
        .iter()
        .map(|option| {
            let text_w: f32 = option
                .chars()
                .map(|c| if c.is_ascii() { 7.5 } else { 13.0 })
                .sum();
            text_w + 24.0
        })
        .fold(56.0_f32, f32::max);
    let width = 4.0 + widest * count as f32;
    let mut items = row().key("segments").w_full().h(24.0);
    for (index, option) in options.iter().enumerate() {
        let chosen = index == selected;
        let pick = on_pick.clone();
        let mut item = el()
            .key(format!("segment-{option}"))
            .role("radio")
            .label(option.to_string())
            .checked(chosen)
            .focusable(!disabled)
            .w(widest)
            .h(24.0)
            .center()
            .radius(radius::SM)
            .child(
                text((*option).to_owned())
                    .key("label")
                    .font(type_::SMALL)
                    .color(if chosen { t.ink } else { t.ink2 })
                    .a11y_hidden(),
            );
        if !disabled {
            item = item
                .hover(alpha(t.ink, 0.06))
                .on_press(move |s: &mut S| pick(s, index));
        }
        items = items.child(item);
    }
    let mut control = el()
        .key(key)
        .role("radiogroup")
        .label(label.to_owned())
        .w(width)
        .h(28.0)
        .padding(2.0)
        .radius(radius::CONTROL)
        .fill(t.well)
        .border(1.0, t.hairline)
        .child(
            el().key("thumb")
                .size(widest, 24.0)
                .absolute(2.0 + selected as f32 * widest, 2.0)
                .radius(radius::SM)
                .fill(t.fill_active)
                .border(1.0, t.hairline)
                .lead(Spring::new(0.3, 0.85), Spring::new(0.3, 0.9))
                .a11y_hidden(),
        )
        .child(items);
    if disabled {
        control = control.opacity(0.5);
    }
    control
}

/// A tab bar: the labels with an ember underline under the selected one.
pub fn tabs<S: 'static>(
    t: Tokens,
    key: &'static str,
    label: &str,
    options: &[&str],
    selected: usize,
    on_pick: impl Fn(&mut S, usize) + Clone + 'static,
) -> El {
    if options.is_empty() {
        return el().key(key).w_full().h(34.0);
    }
    let selected = selected.min(options.len() - 1);
    let mut bar = row()
        .key(key)
        .role("tablist")
        .label(label.to_owned())
        .w_full()
        .h(34.0)
        .gap(space::S1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.hairline);
    for (index, option) in options.iter().enumerate() {
        let chosen = index == selected;
        let pick = on_pick.clone();
        bar = bar.child(
            col()
                .key(format!("tab-{option}"))
                .role("tab")
                .label(option.to_string())
                .checked(chosen)
                .focusable(true)
                .h(34.0)
                .px(space::S3)
                .justify_between()
                .items_center()
                .on_press(move |s: &mut S| pick(s, index))
                .child(el().h(2.0).a11y_hidden())
                .child(
                    text((*option).to_owned())
                        .key("label")
                        .font(if chosen {
                            type_::BODY_STRONG
                        } else {
                            type_::BODY
                        })
                        .color(if chosen { t.ink } else { t.ink2 })
                        .a11y_hidden(),
                )
                .child(
                    el().key("underline")
                        .w_full()
                        .h(2.0)
                        .radius(radius::FULL)
                        .fill(if chosen {
                            t.accent
                        } else {
                            alpha(t.accent, 0.0)
                        })
                        .a11y_hidden(),
                ),
        );
    }
    bar
}

/// A dropdown: the current choice, and while it is open the other choices under it.
///
/// The list is laid out inside the row rather than floated over it, so a scroll container can
/// never clip it and a headless test can press an option by key.
#[allow(clippy::too_many_arguments)]
pub fn select<S: 'static>(
    t: Tokens,
    key: String,
    label: &str,
    options: &[(String, String)],
    selected: usize,
    open: bool,
    disabled: bool,
    on_toggle: impl Fn(&mut S) + 'static,
    on_pick: impl Fn(&mut S, usize) + Clone + 'static,
) -> El {
    let current = options
        .get(selected.min(options.len().saturating_sub(1)))
        .map(|(_, text)| text.clone())
        .unwrap_or_default();
    let mut trigger = el()
        .key(format!("{key}-trigger"))
        .role("button")
        .label(label.to_owned())
        .checked(open)
        .h(geometry::CONTROL_H)
        .px(space::S3)
        .center_y()
        .gap(space::S2)
        .radius(radius::CONTROL)
        .fill(t.fill)
        .border(1.0, if open { t.accent_line } else { t.hairline })
        .focusable(!disabled)
        .child(
            text(current)
                .key("current")
                .font(type_::SMALL)
                .color(t.ink)
                .a11y_hidden(),
        )
        .child(
            text("⌄".to_owned())
                .key("chevron")
                .font(type_::CAPTION)
                .color(t.ink3)
                .a11y_hidden(),
        );
    if !disabled {
        trigger = trigger
            .hover(t.fill_hover)
            .press(t.fill_active)
            .on_press(on_toggle);
    }
    let mut column = col().key(key).w_fit().gap(space::S1).child(trigger);
    if open && !disabled {
        // Laid out in the row rather than floated, and *not* a scroll container: a scrollable
        // child reports no intrinsic height, so the row would not grow to hold its own list and
        // the next row would cover it. The screen's own column scrolls instead.
        let mut list = col()
            .key("options")
            .w_fit()
            .min_w(180.0)
            .padding(space::S1)
            .gap(2.0)
            .radius(radius::CONTROL)
            .fill(t.glass_solid)
            .border(1.0, t.glass_edge);
        for (index, (value, option)) in options.iter().enumerate() {
            let chosen = index == selected;
            let pick = on_pick.clone();
            list = list.child(
                el().key(format!("option-{value}"))
                    .role("option")
                    .label(option.clone())
                    .checked(chosen)
                    .focusable(true)
                    .w_full()
                    .h(24.0)
                    .px(space::S2)
                    .center_y()
                    .radius(radius::SM)
                    .fill(if chosen {
                        t.accent_soft
                    } else {
                        alpha(t.fill, 0.0)
                    })
                    .hover(t.fill)
                    .on_press(move |s: &mut S| pick(s, index))
                    .child(
                        text(option.clone())
                            .key("label")
                            .font(type_::SMALL)
                            .color(if chosen { t.accent } else { t.ink })
                            .a11y_hidden(),
                    ),
            );
        }
        column = column.child(list);
    }
    column
}

/// The narrowest a number field's value box draws, in points: room for three digits and the
/// longest unit.
const VALUE_MIN_W: f32 = 92.0;

/// A number field: the value with its unit, between two steppers. This is what the settings
/// screens need from `NumberField.tsx`.
#[allow(clippy::too_many_arguments)]
pub fn number_field<S: 'static>(
    t: Tokens,
    key: String,
    label: &str,
    value: u32,
    min: u32,
    max: u32,
    unit: &str,
    on_set: impl Fn(&mut S, u32) + Clone + 'static,
) -> El {
    let below = value.saturating_sub(1).max(min);
    let above = value.saturating_add(1).min(max);
    let down = on_set.clone();
    let up = on_set;
    row()
        .key(key)
        .h(geometry::CONTROL_H)
        .center_y()
        .gap(space::S1)
        .child(
            el().key("step-down")
                .role("button")
                .label("-1")
                .size(22.0, 22.0)
                .center()
                .radius(radius::SM)
                .fill(t.fill)
                .border(1.0, t.hairline)
                .focusable(value > min)
                .hover(t.fill_hover)
                .press(t.fill_active)
                .on_press(move |s: &mut S| down(s, below))
                .child(
                    text("−".to_owned())
                        .key("glyph")
                        .font(type_::SMALL)
                        .color(t.ink2)
                        .a11y_hidden(),
                ),
        )
        .child(
            row()
                .key("value")
                .h(geometry::CONTROL_H)
                // One width for every field, so the steppers of a column line up whatever the
                // unit ("words/min" against "chars/min").
                .min_w(VALUE_MIN_W)
                .px(space::S2)
                .center_y()
                .justify_center()
                .gap(3.0)
                .radius(radius::SM)
                .fill(t.well)
                .border(1.0, t.hairline)
                .child(
                    text(value.to_string())
                        .key("number")
                        .font(type_::NUMERIC)
                        .color(t.ink)
                        .label(label.to_owned()),
                )
                .child(
                    text(unit.to_owned())
                        .key("unit")
                        .font(type_::NUMERIC_SMALL)
                        .color(t.ink3),
                ),
        )
        .child(
            el().key("step-up")
                .role("button")
                .label("+1")
                .size(22.0, 22.0)
                .center()
                .radius(radius::SM)
                .fill(t.fill)
                .border(1.0, t.hairline)
                .focusable(value < max)
                .hover(t.fill_hover)
                .press(t.fill_active)
                .on_press(move |s: &mut S| up(s, above))
                .child(
                    text("+".to_owned())
                        .key("glyph")
                        .font(type_::SMALL)
                        .color(t.ink2)
                        .a11y_hidden(),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Tokens;
    use rune::{Env, Mods, Runtime};

    struct Screen {
        picked: usize,
        recorded: Option<String>,
        number: u32,
        open: bool,
    }

    fn view(app: &Screen, _cx: &mut rune::Cx<Screen>) -> El {
        let t = Tokens::dark();
        col()
            .key("root")
            .w_full()
            .h_full()
            .padding(16.0)
            .gap(8.0)
            .child(segmented(
                t,
                "seg",
                "Choice",
                &["One", "Two"],
                app.picked,
                false,
                |app: &mut Screen, index| app.picked = index,
            ))
            .child(tabs(
                t,
                "tabs",
                "Tabs",
                &["Alpha", "Beta"],
                app.picked,
                |app: &mut Screen, index| app.picked = index,
            ))
            .child(select(
                t,
                "pick".to_owned(),
                "Pick",
                &[
                    ("one".to_owned(), "First".to_owned()),
                    ("two".to_owned(), "Second".to_owned()),
                ],
                app.picked,
                app.open,
                false,
                |app: &mut Screen| app.open = !app.open,
                |app: &mut Screen, index| {
                    app.picked = index;
                    app.open = false;
                },
            ))
            .child(number_field(
                t,
                "count".to_owned(),
                "Count",
                app.number,
                1,
                90,
                "days",
                |app: &mut Screen, value| app.number = value,
            ))
            .child(key_recorder(
                t,
                "hotkey",
                "Hotkey",
                app.recorded.as_deref(),
                if app.recorded.is_some() {
                    Recorded::Combo
                } else {
                    Recorded::Listening
                },
                "Press keys",
                false,
                "Esc cancels",
                |_app: &mut Screen, _tx: &mut Tx| {},
                |app: &mut Screen, value| app.recorded = value,
            ))
    }

    fn render(app: Screen) -> Runtime<Screen> {
        let mut rt = Runtime::new(app, view, (620.0, 520.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    fn press(rt: &mut Runtime<Screen>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("no {key}"));
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        // Presentation lags a size change by a frame (a list that just opened, a row that grew),
        // and a hit test reads the presented boxes: settle them before the next press.
        rt.settle_all();
        rt.frame(0.0);
    }

    fn screen() -> Screen {
        Screen {
            picked: 0,
            recorded: None,
            number: 7,
            open: false,
        }
    }

    #[test]
    fn a_segment_a_tab_and_an_option_all_write_the_state() {
        let mut rt = render(screen());
        press(&mut rt, "segment-Two");
        assert_eq!(rt.state.picked, 1);
        press(&mut rt, "segment-One");
        assert_eq!(rt.state.picked, 0);
        press(&mut rt, "tab-Beta");
        assert_eq!(rt.state.picked, 1);
    }

    #[test]
    fn the_dropdown_opens_lists_its_options_and_closes_on_a_pick() {
        let mut rt = render(screen());
        assert!(
            rt.find("option-two").is_none(),
            "a closed list draws nothing"
        );
        press(&mut rt, "pick-trigger");
        assert!(rt.state.open, "the trigger opened it");
        assert!(rt.find("option-two").is_some(), "the list is on screen");
        press(&mut rt, "option-two");
        assert_eq!(rt.state.picked, 1);
        assert!(!rt.state.open, "a pick closes the list");
    }

    #[test]
    fn a_number_field_steps_within_its_bounds() {
        let mut rt = render(screen());
        press(&mut rt, "step-up");
        assert_eq!(rt.state.number, 8);
        press(&mut rt, "step-down");
        assert_eq!(rt.state.number, 7);
        rt.update(|app, _| app.number = 90);
        rt.frame(0.0);
        press(&mut rt, "step-up");
        assert_eq!(rt.state.number, 90, "the upper bound holds");
    }

    #[test]
    fn a_key_recorder_holds_the_keyboard_until_a_combo_arrives() {
        let mut rt = render(screen());
        press(&mut rt, "hotkey");
        rt.key(rune::KeyEvent {
            key: Key::Text("d".to_owned()),
            mods: Mods {
                alt: true,
                ..Mods::default()
            },
        });
        rt.frame(0.0);
        assert_eq!(rt.state.recorded.as_deref(), Some("Alt+D"));
    }

    #[test]
    fn a_swallowed_modifier_keeps_the_recorder_listening() {
        let mut rt = render(screen());
        press(&mut rt, "hotkey");
        rt.key(rune::KeyEvent {
            key: Key::Modifier {
                modifier: rune::Modifier::AltLeft,
                pressed: true,
            },
            mods: Mods {
                alt: true,
                ..Mods::default()
            },
        });
        rt.frame(0.0);
        assert_eq!(rt.state.recorded, None, "nothing is recorded yet");
    }

    #[test]
    fn a_toggle_row_carries_its_switch() {
        let t = Tokens::dark();
        let _row = setting_row::<Screen>(
            t,
            "sounds",
            "Start and stop sounds",
            None,
            None,
            Some(true),
            toggle(t, true),
            Some(|app: &mut Screen| app.picked = 1),
        );
    }
}
