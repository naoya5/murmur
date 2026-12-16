//! The shared pieces every screen draws: chips, meters, cards, the controls and the overlays.
//!
//! A port of `src/components/*` onto `rune`'s element builders. The primitives (`Badge`,
//! `ProgressBar`, `EmptyState`, `Glass`) and the controls (`Button`, `Toggle`, `Segmented`,
//! `Tabs`, `Select`, `KeyRecorder`, `Sheet`, `Toast`, `Charts`) are here so a screen composes
//! them by name and only the *content* differs between the two shells.
//!
//! `rune-kit` supplies the two controls whose behaviour is hard to reproduce: `TextInput` (text
//! editing with a real IME composition session) and `Kit` (the palette those controls read). The
//! rest is drawn on `rune`'s own elements, so the look stays the Ember glass one and every control
//! can be found, pressed and asserted on by its key in a headless `Runtime`.
//!
//! Layout note for every scroll container: a `.grow` column has a `flex-basis` of zero, so a
//! viewport inside one collapses to nothing unless the column is bounded. The screens give each
//! scrolling column `.grow(1.0).min_h(0.0)` and let the window's own height bound it.

mod charts;
mod controls;
mod icons;
mod overlays;
mod primitives;

pub use charts::{Bar, bar_chart, heatmap, trend_chart};
pub use controls::{
    Recorded, button, button_tx, card_row, icon_button, key_recorder, link_row, link_row_with_icon,
    note_row, number_field, segmented, select, setting_row, setting_row_with_icon, tabs, toggle,
};
pub use icons::{Icon, icon, icon_badge};
pub use overlays::{Banner, Confirm, Toast, sheet, toast_text, toasts, update_banner};
pub use primitives::{
    alpha, badge, dot, empty_state, error_text, group, group_keyed, group_with_badge, hint,
    lang_badge, lead, padded_panel, panel, progress, rule, section_header, status_pill,
    view_header,
};

use rune_kit::Kit;

use crate::theme::Tokens;

/// The `rune-kit` palette for the controls that take one (`TextInput`), in Murmur's colours.
///
/// The window is pinned to the dark appearance, so the kit is always built as dark and only the
/// few roles a text field paints with are overridden.
pub fn kit(t: Tokens) -> Kit {
    let mut kit = Kit::neutral(true);
    kit.c.bg_accent = t.accent;
    kit.c.border_focus = t.accent;
    kit.c.text_base = t.ink;
    kit.c.text_muted = t.ink2;
    kit.c.text_faint = t.ink3;
    kit.c.border_base = t.card_border();
    kit.c.border_muted = t.hairline;
    kit.c.border_strong = t.glass_edge;
    kit.c.hover = t.fill_hover;
    kit.c.pressed = t.fill_active;
    kit.c.surface_base = t.fill;
    kit.c.surface_weak = t.fill;
    kit.c.surface_hover = t.fill_hover;
    kit.c.surface_raised = t.well;
    kit.c.danger = rune_kit::StateColors {
        bg: t.red,
        fg: t.ink,
        border: t.red,
        icon: t.red,
    };
    kit
}
