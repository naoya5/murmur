//! SOT: design-tokens
//!
//! What: Murmur's design tokens as Rust constants: the warm ink ladder, the ember accent and its
//! steps, the glass fills, the radii, the spacing rhythm and the type scale, plus the semantic
//! pairs the shared widgets paint with (badge tones, dots, chart bars).
//! Why: the main window, the pill and the overlay draw one product, and a second hand-typed copy
//! of the palette would drift. This module is the source of truth: it was ported value for value
//! from the React UI's `src/styles.css` `:root` block, which Phase 4B removed.
//! Where: desktop views use graphite roles while the recording pill and overlay keep their
//! warm palette. Both are dark; `ui::kit` maps the chosen roles to Rune's controls.

use rune::Color;

/// Legacy warm-palette bytes, passed directly to Rune to preserve the pill's existing paint.
pub const fn rgb(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

/// sRGB design values decoded to Rune's linear RGB channels. Alpha is already linear.
fn srgb(r: u8, g: u8, b: u8, a: f32) -> Color {
    let decode = |c: u8| {
        let c = f32::from(c) / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    Color {
        r: decode(r),
        g: decode(g),
        b: decode(b),
        a,
    }
}

/// The radius steps: controls are 10, cards 16, the content panel 14, a sheet 18.
pub mod radius {
    pub const SM: f32 = 8.0;
    pub const CONTROL: f32 = 10.0;
    pub const CARD: f32 = 16.0;
    pub const PANEL: f32 = 14.0;
    pub const SHEET: f32 = 18.0;
    pub const FULL: f32 = 999.0;
}

/// The spacing rhythm: 4, 8, 12, 16, 20, 24, 32.
pub mod space {
    pub const S1: f32 = 4.0;
    pub const S2: f32 = 8.0;
    pub const S3: f32 = 12.0;
    pub const S4: f32 = 16.0;
    pub const S5: f32 = 20.0;
    pub const S6: f32 = 24.0;
    pub const S8: f32 = 32.0;
}

/// The type scale. Sizes are the 1x steps of `--text-*`; the window does not scale them yet.
pub mod text {
    use rune::TextStyle;

    /// `--text-caption`, 11.
    pub const CAPTION: TextStyle = TextStyle::new(11.0, 400.0);
    /// `--text-small`, 12.
    pub const SMALL: TextStyle = TextStyle::new(12.0, 400.0);
    /// `--text-body`, 13, at the CSS line height of 1.45.
    pub const BODY: TextStyle = TextStyle::new(13.0, 400.0).lh(18.9);
    /// A 13 point semibold, for a row's own value.
    pub const BODY_STRONG: TextStyle = TextStyle::new(13.0, 600.0).lh(18.9);
    /// `--text-lead`, 15.
    pub const LEAD: TextStyle = TextStyle::new(15.0, 400.0).lh(21.8);
    /// `--text-title`, 17.
    pub const TITLE: TextStyle = TextStyle::new(17.0, 600.0).lh(22.0);
    /// `--text-heading`, 24: a screen's `h1`.
    pub const HEADING: TextStyle = TextStyle::new(24.0, 600.0).lh(30.0);
    /// The hero number: `--text-display`, 46.
    pub const DISPLAY: TextStyle = TextStyle::new(46.0, 600.0).lh(50.0);
    /// Tabular figures, for times, counts and sizes.
    pub const NUMERIC: TextStyle = TextStyle::new(13.0, 400.0).lh(18.9).features("'tnum' 1");
    /// A small tabular figure, for a badge or a chart label.
    pub const NUMERIC_SMALL: TextStyle = TextStyle::new(11.0, 500.0).lh(14.0).features("'tnum' 1");
}

/// The window geometry the shell lays out with, in points.
pub mod geometry {
    /// The sidebar's width: `--sidebar-w` at the default window size.
    pub const SIDEBAR_W: f32 = 168.0;
    /// The window's own padding around the sidebar and the content panel.
    pub const GAP: f32 = 8.0;
    /// The room the traffic lights need before a title can start.
    pub const TRAFFIC: f32 = 78.0;
    /// A control's height: `--control-h`.
    pub const CONTROL_H: f32 = 28.0;
}

/// Murmur's dark palette: the ported values of the old stylesheet's `:root`, plus the two the
/// controls need.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tokens {
    /// `--ink`: warm white at 96%.
    pub ink: Color,
    /// `--ink-2`: the muted text.
    pub ink2: Color,
    /// `--ink-3`: the faint text.
    pub ink3: Color,
    /// `--hairline`: a separator on glass.
    pub hairline: Color,
    /// `--fill`: a resting translucent surface.
    pub fill: Color,
    /// `--fill-hover`.
    pub fill_hover: Color,
    /// `--fill-active`.
    pub fill_active: Color,
    /// `--well`: the recessed surface behind a chart or a track.
    pub well: Color,
    /// `--accent`: the ember.
    pub accent: Color,
    /// `--accent-hi`: the top of the ember gradient.
    pub accent_hi: Color,
    /// `--accent-lo`: the bottom of it.
    pub accent_lo: Color,
    /// `--accent-ink`: text on the ember.
    pub accent_ink: Color,
    /// `--accent-soft`: a 15% ember wash behind an accent badge.
    pub accent_soft: Color,
    /// `--accent-line`: a 42% ember rim.
    pub accent_line: Color,
    /// `--accent-glow`: the light's own colour.
    pub accent_glow: Color,
    /// `--red`: a failure.
    pub red: Color,
    /// `--yellow`: a warning.
    pub yellow: Color,
    /// `--green`: a success.
    pub green: Color,
    /// The top of `--glass-panel`.
    pub glass_top: Color,
    /// The bottom of it.
    pub glass_bottom: Color,
    /// `--glass-edge`: the 1 px rim.
    pub glass_edge: Color,
    /// `--glass-rim`: the lit top edge.
    pub glass_rim: Color,
    /// `--glass-solid`: an opaque glass, for a sheet.
    pub glass_solid: Color,
    /// `--scene-tint`: the light tint over the native material.
    pub scene_tint: Color,
    /// The window shadow.
    pub shadow: Color,
    /// A dimming scrim behind a sheet.
    pub scrim: Color,
    card_fill: Color,
    card_outline: Color,
}

impl Tokens {
    /// The existing warm palette for recording and annotation surfaces.
    pub const fn dark() -> Tokens {
        Tokens {
            ink: rgb(255, 247, 238, 0.96),
            ink2: rgb(244, 230, 214, 0.75),
            ink3: rgb(244, 230, 214, 0.54),
            hairline: rgb(255, 238, 220, 0.085),
            fill: rgb(255, 240, 225, 0.055),
            fill_hover: rgb(255, 240, 225, 0.09),
            fill_active: rgb(255, 240, 225, 0.13),
            well: rgb(5, 4, 3, 0.46),
            accent: rgb(255, 157, 77, 1.0),
            accent_hi: rgb(255, 196, 138, 1.0),
            accent_lo: rgb(255, 125, 46, 1.0),
            accent_ink: rgb(42, 20, 6, 1.0),
            accent_soft: rgb(255, 157, 77, 0.15),
            accent_line: rgb(255, 157, 77, 0.42),
            accent_glow: rgb(255, 128, 40, 0.55),
            red: rgb(255, 95, 82, 1.0),
            yellow: rgb(255, 216, 74, 1.0),
            green: rgb(74, 222, 128, 1.0),
            glass_top: rgb(23, 19, 16, 0.5),
            glass_bottom: rgb(10, 8, 7, 0.62),
            glass_edge: rgb(255, 234, 212, 0.095),
            glass_rim: rgb(255, 240, 224, 0.18),
            glass_solid: rgb(26, 21, 18, 0.94),
            scene_tint: rgb(10, 8, 7, 0.42),
            shadow: rgb(0, 0, 0, 0.32),
            scrim: rgb(0, 0, 0, 0.42),
            card_fill: rgb(255, 240, 225, 0.045),
            card_outline: rgb(255, 238, 220, 0.09),
        }
    }

    /// Flat, opaque layers keep the main window legible over any wallpaper.
    pub fn desktop() -> Tokens {
        static PALETTE: std::sync::LazyLock<Tokens> = std::sync::LazyLock::new(|| Tokens {
            ink: srgb(239, 240, 244, 1.0),
            ink2: srgb(177, 181, 193, 1.0),
            ink3: srgb(154, 161, 177, 1.0),
            hairline: srgb(117, 126, 148, 0.22),
            fill: srgb(32, 35, 43, 1.0),
            fill_hover: srgb(40, 44, 54, 1.0),
            fill_active: srgb(47, 51, 62, 1.0),
            well: srgb(19, 21, 26, 1.0),
            accent: srgb(237, 171, 113, 1.0),
            accent_hi: srgb(244, 188, 139, 1.0),
            accent_lo: srgb(220, 145, 90, 1.0),
            accent_ink: srgb(36, 22, 14, 1.0),
            accent_soft: srgb(237, 171, 113, 0.14),
            accent_line: srgb(237, 171, 113, 0.40),
            accent_glow: srgb(237, 171, 113, 0.0),
            red: srgb(245, 121, 119, 1.0),
            yellow: srgb(232, 191, 106, 1.0),
            green: srgb(119, 207, 159, 1.0),
            glass_top: srgb(23, 25, 31, 1.0),
            glass_bottom: srgb(23, 25, 31, 1.0),
            glass_edge: srgb(110, 122, 148, 0.25),
            glass_rim: srgb(128, 139, 162, 0.29),
            glass_solid: srgb(28, 31, 38, 1.0),
            scene_tint: srgb(16, 18, 23, 1.0),
            shadow: srgb(0, 0, 0, 0.0),
            scrim: srgb(0, 0, 0, 0.64),
            card_fill: srgb(28, 31, 38, 1.0),
            card_outline: srgb(79, 88, 109, 0.30),
        });
        *PALETTE
    }

    /// The page or outer window layer.
    pub const fn page(self) -> Color {
        self.scene_tint
    }

    /// A card's fill, which is plain (not blurred) so a scrolling list repaints cheaply.
    pub const fn card(self) -> Color {
        self.card_fill
    }

    /// A card's border.
    pub const fn card_border(self) -> Color {
        self.card_outline
    }
}

impl Default for Tokens {
    fn default() -> Tokens {
        Tokens::dark()
    }
}

/// One of the badge tones `src/components/Badge.tsx` offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// The plain translucent chip.
    Default,
    /// The ember wash: a finished model step, today's count.
    Accent,
    /// Amber: a failure the user can retry.
    Warn,
    /// Green: a recovered entry, a ready model.
    Ok,
}

impl Tone {
    /// The text colour on this tone's fill.
    pub fn ink(self, t: Tokens) -> Color {
        match self {
            Tone::Default => t.ink2,
            Tone::Accent => t.accent,
            Tone::Warn => t.yellow,
            Tone::Ok => t.green,
        }
    }

    /// The fill behind it.
    pub fn fill(self, t: Tokens) -> Color {
        match self {
            Tone::Default => t.fill,
            Tone::Accent => t.accent_soft,
            Tone::Warn => rgb(255, 216, 74, 0.14),
            Tone::Ok => rgb(74, 222, 128, 0.14),
        }
    }

    /// The rim, which only the coloured tones draw.
    pub fn line(self, t: Tokens) -> Color {
        match self {
            Tone::Default => t.hairline,
            Tone::Accent => t.accent_line,
            Tone::Warn => rgb(255, 216, 74, 0.32),
            Tone::Ok => rgb(74, 222, 128, 0.32),
        }
    }
}

/// The status dot `src/components/Badge.tsx`'s `Dot` draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DotTone {
    Ok,
    Warn,
    Bad,
    None,
}

impl DotTone {
    /// Its colour, or the faint ink for "not asked yet".
    pub fn color(self, t: Tokens) -> Color {
        match self {
            DotTone::Ok => t.green,
            DotTone::Warn => t.yellow,
            DotTone::Bad => t.red,
            DotTone::None => t.ink3,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_palette_matches_the_tokens_file() {
        let t = Tokens::dark();
        // The four values a screenshot would catch first: the ink, the ember, the glass rim.
        assert_eq!(t.accent, rgb(255, 157, 77, 1.0));
        assert_eq!(t.ink, rgb(255, 247, 238, 0.96));
        assert_eq!(t.glass_rim, rgb(255, 240, 224, 0.18));
        assert_eq!(t.well, rgb(5, 4, 3, 0.46));
    }

    #[test]
    fn a_tone_paints_its_own_ink_and_fill() {
        let t = Tokens::dark();
        assert_eq!(Tone::Accent.ink(t), t.accent);
        assert_eq!(Tone::Accent.fill(t), t.accent_soft);
        assert_eq!(Tone::Warn.ink(t), t.yellow);
        assert!(Tone::Default.fill(t).a < Tone::Accent.fill(t).a);
    }
}

#[cfg(test)]
mod desktop_tests {
    use super::*;

    fn contrast(lighter: Color, darker: Color) -> f32 {
        (lighter.luminance() + 0.05) / (darker.luminance() + 0.05)
    }

    #[test]
    fn desktop_palette_keeps_dark_layers_and_readable_text() {
        let t = Tokens::desktop();
        assert_eq!(t.page().hex(), "#101217ff");
        assert!(t.page().luminance() < t.glass_top.luminance());
        assert!(t.glass_top.luminance() < t.card().luminance());
        for surface in [t.page(), t.glass_top, t.card(), t.fill_hover, t.fill_active] {
            for ink in [t.ink, t.ink2, t.ink3] {
                assert!(contrast(ink, surface) >= 4.5);
            }
        }
        assert!(contrast(t.accent, t.accent_ink) >= 4.5);
        assert_ne!(Tokens::dark().page(), t.page());
    }
}
