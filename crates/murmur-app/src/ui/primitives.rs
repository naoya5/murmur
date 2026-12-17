//! The small shared pieces: a chip, a status dot, a language badge, a progress meter, a card, a
//! titled group of rows and the empty state.
//!
//! A port of `src/components/{Badge,ProgressBar,EmptyState,Glass}.tsx` onto `rune` elements.

use rune::{Align, Color, El, col, el, row, text};

use crate::theme::{DotTone, Tokens, Tone, radius, space, text as type_};

/// A chip: a short label on a translucent fill, with a coloured tone when it carries a meaning.
pub fn badge(t: Tokens, key: impl Into<String>, label: impl Into<String>, tone: Tone) -> El {
    let label = label.into();
    el().key(key)
        .role("status")
        .label(label.clone())
        .h_fit()
        .w_fit()
        .px(space::S2)
        .py(2.0)
        .center()
        .radius(radius::SM)
        .fill(tone.fill(t))
        .border(1.0, tone.line(t))
        .child(
            text(label)
                .key("badge-label")
                .font(type_::NUMERIC_SMALL)
                .color(tone.ink(t))
                .a11y_hidden(),
        )
}

/// The `あ` / `A` that marks a history row's language.
pub fn lang_badge(t: Tokens, ja: bool, title: &str) -> El {
    let glyph = if ja { "あ" } else { "A" };
    el().key("lang-badge")
        .role("img")
        .label(title.to_owned())
        .size(20.0, 20.0)
        .center()
        .radius(radius::SM)
        .fill(t.well)
        .border(1.0, t.hairline)
        .child(
            text(glyph)
                .key("lang-glyph")
                .font(type_::NUMERIC_SMALL)
                .color(t.ink2)
                .a11y_hidden(),
        )
}

/// A 7 point status dot.
pub fn dot(t: Tokens, tone: DotTone) -> El {
    el().key("dot")
        .size(7.0, 7.0)
        .radius(radius::FULL)
        .fill(tone.color(t))
        .a11y_hidden()
}

/// A thin meter: the known fraction of a download, or a travelling bar when `value` is `None`.
pub fn progress(t: Tokens, value: Option<f32>, label: impl Into<String>) -> El {
    let mut track = el()
        .key("progress")
        .role("progressbar")
        .label(label)
        .h(6.0)
        .w_full()
        .radius(radius::FULL)
        .fill(t.well)
        .child(
            el().key("progress-bar")
                .h_full()
                .w_frac(value.unwrap_or(0.35).clamp(0.0, 1.0))
                .radius(radius::FULL)
                .fill(t.accent),
        );
    if value.is_none() {
        track = track.child(
            el().key("progress-indeterminate")
                .h_full()
                .w_frac(0.3)
                .radius(radius::FULL)
                .fill(t.accent_soft)
                .motion(rune::Spring::new(0.4, 0.6)),
        );
    }
    track
}

/// The translucent card a screen's content sits in: a plain fill, never a blur, so a scrolling
/// list repaints cheaply. `tight` gives it the padding a row list wants.
pub fn panel(t: Tokens) -> El {
    col()
        .key("card")
        .w_full()
        .padding(space::S1)
        .fill(t.card())
        .radius(radius::CARD)
        .border(1.0, t.card_border())
        .shadow(1.0, 2.0, t.shadow)
}

/// A card with a screen's own padding, for prose and previews.
pub fn padded_panel(t: Tokens) -> El {
    col()
        .key("card")
        .w_full()
        .padding(space::S4)
        .gap(space::S3)
        .fill(t.card())
        .radius(radius::CARD)
        .border(1.0, t.card_border())
        .shadow(1.0, 2.0, t.shadow)
}

/// A group's small upper-case title, drawn above its card as the settings screens do.
pub fn section_header(t: Tokens, title: impl Into<String>) -> El {
    text(title)
        .key("section-header")
        .font(type_::CAPTION.family(rune::Family::Sans))
        .color(t.ink3)
        .ml(space::S3)
}

/// A titled group: the header, then one card holding `rows` with a hairline between them.
pub fn group(t: Tokens, title: Option<&str>, rows: impl IntoIterator<Item = El>) -> El {
    group_with_badge(t, title, None, rows)
}

/// A titled group with an optional badge next to the section title (such as Experimental).
pub fn group_with_badge(
    t: Tokens,
    title: Option<&str>,
    badge_el: Option<El>,
    rows: impl IntoIterator<Item = El>,
) -> El {
    // Two groups of one screen are siblings: the title keeps their keys apart, so a key lookup
    // finds the group it names rather than the first one drawn.
    group_keyed(
        t,
        &format!("group-{}", title.unwrap_or("rows")),
        title,
        badge_el,
        rows,
    )
}

/// The same, with a key the caller names: two groups may share a title (two "Experimental"
/// cards) and still be found apart.
pub fn group_keyed(
    t: Tokens,
    key: &str,
    title: Option<&str>,
    badge_el: Option<El>,
    rows: impl IntoIterator<Item = El>,
) -> El {
    let rows: Vec<El> = rows.into_iter().collect();
    let count = rows.len();
    let mut card = panel(t);
    for (index, item) in rows.into_iter().enumerate() {
        card = card.child(item);
        if index + 1 < count {
            card = card.child(
                el().key(format!("separator-{index}"))
                    .w_full()
                    .h(1.0)
                    .px(space::S3)
                    .child(el().w_full().h(1.0).fill(t.hairline))
                    .a11y_hidden(),
            );
        }
    }
    let mut column = col().key(key.to_owned()).w_full().gap(space::S2);
    if let Some(title) = title {
        let mut head = row()
            .key("group-head")
            .items_center()
            .gap(space::S2)
            .child(section_header(t, title));
        if let Some(badge_el) = badge_el {
            head = head.child(badge_el);
        }
        column = column.child(head);
    }
    column.child(card)
}

/// What a screen shows instead of a list it has nothing for.
pub fn empty_state(t: Tokens, title: impl Into<String>, body: Option<&str>) -> El {
    let mut column = col()
        .key("empty")
        .w_full()
        .items_center()
        .justify_center()
        .padding(space::S8)
        .gap(space::S2);
    column = column.child(
        el().key("empty-icon")
            .size(28.0, 28.0)
            .radius(radius::FULL)
            .fill(t.fill)
            .border(1.0, t.hairline),
    );
    column = column.child(
        text(title)
            .key("empty-title")
            .font(type_::LEAD)
            .color(t.ink)
            .align(Align::Center)
            .max_w(420.0),
    );
    if let Some(body) = body {
        column = column.child(
            text(body.to_owned())
                .key("empty-body")
                .font(type_::SMALL)
                .color(t.ink3)
                .align(Align::Center)
                .wrap()
                .max_w(420.0),
        );
    }
    column
}

/// A screen's `h1` and whatever belongs beside it on the same line.
pub fn view_header(t: Tokens, title: impl Into<String>, trailing: Option<El>) -> El {
    let mut header = row()
        .key("view-header")
        .w_full()
        .h(40.0)
        .items_center()
        .justify_between();
    header = header.child(
        text(title)
            .key("view-title")
            .font(type_::HEADING)
            .color(t.ink),
    );
    if let Some(trailing) = trailing {
        header = header.child(trailing);
    }
    header
}

/// The small pill that repeats the hotkey and the language under a screen's title.
pub fn status_pill(t: Tokens, parts: &[String]) -> El {
    let mut pill = row()
        .key("status-pill")
        .h(24.0)
        .px(space::S3)
        .center_y()
        .gap(space::S2)
        .radius(radius::FULL)
        .fill(t.fill)
        .border(1.0, t.hairline)
        .child(dot(t, DotTone::Ok));
    for (index, part) in parts.iter().enumerate() {
        pill = pill.child(
            text(part.clone())
                .key(format!("status-part-{index}"))
                .font(type_::NUMERIC_SMALL)
                .color(t.ink2),
        );
    }
    pill
}

/// The screen's lead sentence.
pub fn lead(t: Tokens, body: impl Into<String>) -> El {
    text(body)
        .key("view-lead")
        .font(type_::SMALL)
        .color(t.ink2)
        .wrap()
        .max_w(640.0)
}

/// A hairline between two stacked blocks.
pub fn rule(t: Tokens) -> El {
    el().key("rule")
        .w_full()
        .h(1.0)
        .fill(t.hairline)
        .a11y_hidden()
}

/// A dimmed line, for a hint under a control.
pub fn hint(t: Tokens, body: impl Into<String>) -> El {
    text(body)
        .key("hint")
        .font(type_::SMALL)
        .color(t.ink3)
        .wrap()
        .max_w(560.0)
}

/// A failure line, for a value the runtime refused.
pub fn error_text(t: Tokens, body: impl Into<String>) -> El {
    text(body)
        .key("error")
        .role("alert")
        .font(type_::SMALL)
        .color(t.red)
        .wrap()
        .max_w(560.0)
}

/// A colour at `alpha`, for the places a token is used at another strength.
pub fn alpha(color: Color, alpha: f32) -> Color {
    Color { a: alpha, ..color }
}
