//! Liquid glass (macOS 26's `NSGlassEffectView`, ADR 0049): which backdrop
//! the workspace window gets for `[gui] glass`, the system and the
//! accessibility settings, and where the glass panes go. The shell
//! (`app::native`) places the views; this decides.

use serde::Deserialize;

use super::style::chrome;
use super::theme::{Rgba, Tokens};

/// `[gui] glass`: liquid glass behind the window, or behind its chrome
/// only, or none (today's blur).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GlassChoice {
    /// Today's blur under the theme's tint (ADR 0031).
    #[default]
    Off,
    /// One glass pane behind all of the gpui content.
    Window,
    /// Glass behind the bar and the sidebar; the panes keep the blur.
    Chrome,
}

impl GlassChoice {
    pub const ALL: [GlassChoice; 3] = [GlassChoice::Off, GlassChoice::Window, GlassChoice::Chrome];

    pub fn title(self) -> &'static str {
        match self {
            GlassChoice::Off => "Off",
            GlassChoice::Window => "Window",
            GlassChoice::Chrome => "Sidebar and bar",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            GlassChoice::Off => "off",
            GlassChoice::Window => "window",
            GlassChoice::Chrome => "chrome",
        }
    }
}

/// What the workspace window draws behind the gpui content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backdrop {
    /// Reduce Transparency: a plain window, the tokens flattened.
    Opaque,
    /// gpui's blurred backdrop under the theme's tint (ADR 0031).
    Blur,
    /// A transparent window over one glass pane; gpui draws no tint.
    GlassWindow,
    /// The blurred backdrop, with glass panes over it behind the bar and
    /// the sidebar; gpui tints only the panes' area.
    GlassChrome,
}

impl Backdrop {
    /// The backdrop for the setting, given whether this macOS has
    /// `NSGlassEffectView` (26 and later) and whether Reduce Transparency
    /// is on. Reduce Transparency wins over everything; without glass the
    /// setting falls back to the blur.
    pub fn resolve(choice: GlassChoice, glass_available: bool, reduce_transparency: bool) -> Self {
        match choice {
            _ if reduce_transparency => Backdrop::Opaque,
            GlassChoice::Off => Backdrop::Blur,
            _ if !glass_available => Backdrop::Blur,
            GlassChoice::Window => Backdrop::GlassWindow,
            GlassChoice::Chrome => Backdrop::GlassChrome,
        }
    }

    /// The window itself is translucent with gpui's blurred backdrop
    /// (`WindowBackgroundAppearance::Blurred`), which the blur radius
    /// setting then applies to.
    pub fn blurred(self) -> bool {
        matches!(self, Backdrop::Blur | Backdrop::GlassChrome)
    }

    /// The glass panes to place, back to front.
    pub fn regions(self) -> &'static [GlassRegion] {
        match self {
            Backdrop::Opaque | Backdrop::Blur => &[],
            Backdrop::GlassWindow => &[GlassRegion::Window],
            Backdrop::GlassChrome => &[GlassRegion::Bar, GlassRegion::Sidebar],
        }
    }

    /// How much of the window tint's alpha the glass panes take.
    pub fn tint_share(self) -> f32 {
        match self {
            Backdrop::GlassWindow => GLASS_WINDOW_TINT_SHARE,
            _ => GLASS_TINT_SHARE,
        }
    }

    /// Where gpui paints the theme's window tint: under glass it does not
    /// (the glass carries the tint), elsewhere it does.
    pub fn tint(self) -> Tint {
        match self {
            Backdrop::Opaque | Backdrop::Blur => Tint {
                chrome: true,
                content: true,
            },
            Backdrop::GlassWindow => Tint {
                chrome: false,
                content: false,
            },
            Backdrop::GlassChrome => Tint {
                chrome: false,
                content: true,
            },
        }
    }
}

/// How much of the window tint's alpha the glass takes as its own tint.
/// Glass tints its content itself and keeps its edges and highlights
/// readable, so a full-strength tint would only turn it into a flat fill.
pub const GLASS_TINT_SHARE: f32 = 0.5;

/// The share for the one glass pane behind the whole window (ADR 0161).
/// In the key window AppKit lays its own fill over the glass, and that
/// fill under the full share read as the plain blur (#254).
pub const GLASS_WINDOW_TINT_SHARE: f32 = 0.35;

/// The glass panes' tint: the theme's window colour, lighter.
pub fn glass_tint(tokens: &Tokens, backdrop: Backdrop) -> Rgba {
    Rgba {
        a: tokens.window.a * backdrop.tint_share(),
        ..tokens.window
    }
}

/// The pane cards' alpha over window glass (ADR 0161, 0174): none up to
/// the default Window opacity, so the glass shows through the terminal
/// exactly as through the sidebar (which has no fill of its own there),
/// then eased in (quadratic) up to opaque at the highest setting, for
/// those who want more solid panes.
pub fn glass_card_alpha(window_opacity: f32) -> f32 {
    use super::settings::{DEFAULT_OPACITY, OPACITY_MAX};
    let o = window_opacity.clamp(DEFAULT_OPACITY, OPACITY_MAX);
    let t = (o - DEFAULT_OPACITY) / (OPACITY_MAX - DEFAULT_OPACITY);
    GLASS_CARD_FLOOR + (1.0 - GLASS_CARD_FLOOR) * t * t
}

/// The card alpha over window glass at and below the default Window
/// opacity: the sidebar's fill there, none (#290).
pub const GLASS_CARD_FLOOR: f32 = 0.0;

/// The theme's tokens (already at `[gui] window_opacity`) for the window's
/// backdrop: opaque under Reduce Transparency, translucent cards over
/// window glass, unchanged otherwise.
pub fn backdrop_tokens(tokens: Tokens, backdrop: Backdrop, window_opacity: f32) -> Tokens {
    match backdrop {
        Backdrop::Opaque => tokens.opaque(),
        Backdrop::GlassWindow => Tokens {
            card: Rgba {
                a: glass_card_alpha(window_opacity),
                ..tokens.card
            },
            ..tokens
        },
        Backdrop::Blur | Backdrop::GlassChrome => tokens,
    }
}

/// Which parts of the window gpui paints the theme's tint behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tint {
    /// The bar and the sidebar.
    pub chrome: bool,
    /// The panes' area.
    pub content: bool,
}

impl Tint {
    /// One fill on the root covers it all.
    pub fn everywhere(self) -> bool {
        self.chrome && self.content
    }
}

/// A rectangle in window points, from the top-left corner of the content.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// One glass pane. Its frame follows the window's fixed chrome metrics
/// (`style::chrome`), so the views resize with the window by their
/// autoresizing masks alone; nothing is moved per frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlassRegion {
    Window,
    Bar,
    Sidebar,
}

impl GlassRegion {
    /// The view's identifier, to find it again.
    pub fn id(self) -> &'static str {
        match self {
            GlassRegion::Window => "fleet.glass.window",
            GlassRegion::Bar => "fleet.glass.bar",
            GlassRegion::Sidebar => "fleet.glass.sidebar",
        }
    }

    /// Its frame in a content area `width` × `height` points.
    pub fn frame(self, width: f32, height: f32) -> Frame {
        let bar = chrome::BAR_HEIGHT.min(height);
        match self {
            GlassRegion::Window => Frame {
                x: 0.0,
                y: 0.0,
                w: width,
                h: height,
            },
            GlassRegion::Bar => Frame {
                x: 0.0,
                y: 0.0,
                w: width,
                h: bar,
            },
            GlassRegion::Sidebar => Frame {
                x: 0.0,
                y: bar,
                w: chrome::SIDEBAR_WIDTH.min(width),
                h: height - bar,
            },
        }
    }

    /// How it follows a resize: (width grows, height grows). A pane that
    /// does not grow in a direction keeps its distance to the top-left.
    pub fn grows(self) -> (bool, bool) {
        match self {
            GlassRegion::Window => (true, true),
            GlassRegion::Bar => (true, false),
            GlassRegion::Sidebar => (false, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::theme::Appearance;

    #[test]
    fn reduce_transparency_wins_over_every_choice() {
        for choice in GlassChoice::ALL {
            for available in [false, true] {
                assert_eq!(Backdrop::resolve(choice, available, true), Backdrop::Opaque);
            }
        }
    }

    #[test]
    fn without_glass_every_choice_falls_back_to_the_blur() {
        for choice in GlassChoice::ALL {
            assert_eq!(Backdrop::resolve(choice, false, false), Backdrop::Blur);
        }
    }

    #[test]
    fn with_glass_the_choice_picks_the_backdrop() {
        let r = |c| Backdrop::resolve(c, true, false);
        assert_eq!(r(GlassChoice::Off), Backdrop::Blur);
        assert_eq!(r(GlassChoice::Window), Backdrop::GlassWindow);
        assert_eq!(r(GlassChoice::Chrome), Backdrop::GlassChrome);
    }

    #[test]
    fn the_default_is_off() {
        assert_eq!(GlassChoice::default(), GlassChoice::Off);
    }

    #[test]
    fn only_the_blurred_backdrops_take_the_blur_radius() {
        assert!(Backdrop::Blur.blurred());
        assert!(Backdrop::GlassChrome.blurred());
        assert!(!Backdrop::GlassWindow.blurred());
        assert!(!Backdrop::Opaque.blurred());
    }

    #[test]
    fn gpui_tints_where_there_is_no_glass() {
        for b in [Backdrop::Opaque, Backdrop::Blur] {
            assert!(b.regions().is_empty());
            assert!(b.tint().everywhere());
        }
        assert_eq!(Backdrop::GlassWindow.regions(), &[GlassRegion::Window]);
        let t = Backdrop::GlassWindow.tint();
        assert!(!t.chrome && !t.content);
        assert_eq!(
            Backdrop::GlassChrome.regions(),
            &[GlassRegion::Bar, GlassRegion::Sidebar]
        );
        let t = Backdrop::GlassChrome.tint();
        assert!(!t.chrome && t.content);
    }

    #[test]
    fn regions_cover_the_chrome_and_follow_resizes() {
        let (w, h) = (1200.0, 760.0);
        let bar = GlassRegion::Bar.frame(w, h);
        assert_eq!(
            bar,
            Frame {
                x: 0.0,
                y: 0.0,
                w,
                h: chrome::BAR_HEIGHT
            }
        );
        let side = GlassRegion::Sidebar.frame(w, h);
        assert_eq!(side.y, chrome::BAR_HEIGHT, "under the bar");
        assert_eq!(side.w, chrome::SIDEBAR_WIDTH);
        assert_eq!(side.y + side.h, h, "down to the bottom");
        let all = GlassRegion::Window.frame(w, h);
        assert_eq!((all.w, all.h), (w, h));
        assert_eq!(GlassRegion::Window.grows(), (true, true));
        assert_eq!(GlassRegion::Bar.grows(), (true, false));
        assert_eq!(GlassRegion::Sidebar.grows(), (false, true));
    }

    #[test]
    fn regions_stay_inside_a_tiny_window() {
        let side = GlassRegion::Sidebar.frame(100.0, 20.0);
        assert!(side.w <= 100.0 && side.h >= 0.0);
        assert!(GlassRegion::Bar.frame(100.0, 20.0).h <= 20.0);
    }

    #[test]
    fn region_ids_are_distinct_and_ours() {
        let ids = [GlassRegion::Window, GlassRegion::Bar, GlassRegion::Sidebar].map(|r| r.id());
        assert!(ids.iter().all(|id| id.starts_with("fleet.glass.")));
        assert_ne!(ids[0], ids[1]);
        assert_ne!(ids[1], ids[2]);
        assert_ne!(ids[0], ids[2]);
    }

    #[test]
    fn the_glass_tint_is_the_window_colour_lighter() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            let t = Tokens::for_appearance(appearance).with_window_opacity(0.9);
            for backdrop in [Backdrop::GlassWindow, Backdrop::GlassChrome] {
                let g = glass_tint(&t, backdrop);
                assert_eq!((g.r, g.g, g.b), (t.window.r, t.window.g, t.window.b));
                // The window's own alpha (each theme scales the setting).
                assert!((g.a - t.window.a * backdrop.tint_share()).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn window_glass_takes_a_lighter_tint_than_chrome_glass() {
        // #254: AppKit adds its own fill to glass in the key window; the
        // full-window glass keeps less of our tint on top of it.
        assert_eq!(Backdrop::GlassChrome.tint_share(), GLASS_TINT_SHARE);
        assert!(Backdrop::GlassWindow.tint_share() < GLASS_TINT_SHARE);
        assert!(Backdrop::GlassWindow.tint_share() > 0.0);
    }

    fn tokens_for(appearance: Appearance, backdrop: Backdrop, opacity: f32) -> Tokens {
        let t = Tokens::for_appearance(appearance).with_window_opacity(opacity);
        backdrop_tokens(t, backdrop, opacity)
    }

    #[test]
    fn the_card_fill_follows_the_backdrop() {
        use crate::core::settings::DEFAULT_OPACITY;
        for (appearance, card) in [(Appearance::Dark, 0.97), (Appearance::Light, 0.98)] {
            // Off and Sidebar and bar: today's nearly opaque card.
            for b in [Backdrop::Blur, Backdrop::GlassChrome] {
                let t = tokens_for(appearance, b, DEFAULT_OPACITY);
                assert_eq!(t.card.a, card, "{appearance:?} {b:?}");
                assert_eq!(
                    t,
                    Tokens::for_appearance(appearance).with_window_opacity(DEFAULT_OPACITY)
                );
            }
            // Window glass: the card lets the glass through, by the
            // Window opacity setting.
            for opacity in [0.76, DEFAULT_OPACITY, 0.9, 1.0] {
                let t = tokens_for(appearance, Backdrop::GlassWindow, opacity);
                assert_eq!(
                    t.card.a,
                    glass_card_alpha(opacity),
                    "{appearance:?} {opacity}"
                );
                let p = Tokens::for_appearance(appearance).palette.bg;
                assert_eq!(
                    (t.card.r, t.card.g, t.card.b),
                    p,
                    "still the terminal's background"
                );
            }
            // Reduce Transparency: opaque.
            let t = tokens_for(appearance, Backdrop::Opaque, DEFAULT_OPACITY);
            assert_eq!(t.card.a, 1.0);
            assert_eq!(t.window.a, 1.0);
        }
    }

    #[test]
    fn at_the_default_the_glass_card_is_as_clear_as_the_sidebar() {
        use crate::core::settings::{DEFAULT_OPACITY, OPACITY_MIN};
        // #290: under window glass the sidebar has no fill of its own
        // (`Backdrop::tint`), so the cards have none either.
        assert!(!Backdrop::GlassWindow.tint().chrome);
        assert_eq!(glass_card_alpha(DEFAULT_OPACITY), GLASS_CARD_FLOOR);
        assert_eq!(GLASS_CARD_FLOOR, 0.0);
        // Below the default too: the setting only ever adds fill.
        assert_eq!(glass_card_alpha(OPACITY_MIN), GLASS_CARD_FLOOR);
        for appearance in [Appearance::Dark, Appearance::Light] {
            let t = tokens_for(appearance, Backdrop::GlassWindow, DEFAULT_OPACITY);
            assert_eq!(t.card.a, 0.0, "{appearance:?}");
        }
    }

    #[test]
    fn the_glass_card_alpha_follows_the_opacity_setting() {
        use crate::core::settings::{DEFAULT_OPACITY, OPACITY_MAX, OPACITY_MIN};
        assert_eq!(glass_card_alpha(OPACITY_MAX), 1.0, "the maximum is opaque");
        let mut last = 0.0;
        let mut o = OPACITY_MIN;
        while o <= OPACITY_MAX + 1e-6 {
            let a = glass_card_alpha(o);
            assert!(a >= last && a <= 1.0, "{o} -> {a}");
            last = a;
            o += 0.02;
        }
        // Eased in: half way up the range the cards are still mostly
        // clear, so a step above the default keeps most of the glass.
        let mid = glass_card_alpha((DEFAULT_OPACITY + OPACITY_MAX) / 2.0);
        assert!(mid > 0.0 && mid < 0.5, "mid {mid}");
        // Out-of-range settings are clamped like the window tint.
        assert_eq!(glass_card_alpha(0.0), GLASS_CARD_FLOOR);
        assert_eq!(glass_card_alpha(2.0), 1.0);
    }

    /// The desktops the contrast model puts behind the glass.
    const DESKTOPS: [Rgba; 2] = [
        Rgba {
            r: 255,
            g: 255,
            b: 255,
            a: 1.0,
        },
        Rgba {
            r: 0,
            g: 0,
            b: 0,
            a: 1.0,
        },
    ];

    #[test]
    fn text_on_a_glass_card_reads_at_least_as_well_as_the_sidebar() {
        // #290 (ADR 0174): the glass is modelled as its tint over a plain
        // white or black desktop. That model misses AppKit's own fill in
        // the key window, so it cannot promise AA for anything on bare
        // glass, the sidebar included. What it can promise is that the
        // panes never read worse than the sidebar the owner accepts.
        use crate::core::settings::{OPACITY_MAX, OPACITY_MIN};
        use crate::core::theme::contrast;
        for appearance in [Appearance::Dark, Appearance::Light] {
            let mut o = OPACITY_MIN;
            while o <= OPACITY_MAX + 1e-6 {
                let t = tokens_for(appearance, Backdrop::GlassWindow, o);
                for desktop in DESKTOPS {
                    let glass = glass_tint(&t, Backdrop::GlassWindow).over(desktop);
                    let card = t.card.over(glass);
                    let fg = Rgba::from_palette(t.palette.fg, 1.0);
                    for (name, ink) in [("terminal text", fg), ("text", t.text)] {
                        // The same colour on the sidebar's bare glass. The
                        // card may not make it worse, unless both read at
                        // AA anyway (a dark card over a black desktop).
                        let bar = contrast(ink, glass).min(4.5);
                        let c = contrast(ink, card);
                        assert!(c >= bar, "{appearance:?} at {o}: {name} {c:.2} < {bar:.2}");
                    }
                }
                o += 0.02;
            }
        }
    }

    #[test]
    fn at_the_maximum_glass_cards_keep_aa_over_any_desktop() {
        use crate::core::settings::OPACITY_MAX;
        use crate::core::theme::contrast;
        for appearance in [Appearance::Dark, Appearance::Light] {
            let t = tokens_for(appearance, Backdrop::GlassWindow, OPACITY_MAX);
            for desktop in DESKTOPS {
                let glass = glass_tint(&t, Backdrop::GlassWindow).over(desktop);
                let card = t.card.over(glass);
                let fg = Rgba::from_palette(t.palette.fg, 1.0);
                assert!(contrast(fg, card) >= 4.5, "{appearance:?} terminal text");
                assert!(contrast(t.text, card) >= 4.5, "{appearance:?} text");
            }
        }
    }
}
