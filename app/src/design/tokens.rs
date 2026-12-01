//! The tokens of docs/design/DESIGN.md: colours for dark and light, type, spacing, radii and motion.
use std::sync::atomic::{AtomicBool, Ordering};

use gtk::gdk;

/// The desktop's preference: dark unless it says light.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scheme {
    Dark,
    Light,
}

/// Every colour token: its name, then its value in dark and in light.
const COLOURS: &[(&str, &str, &str)] = &[
    ("bg", "#111214", "#f6f6f7"),
    ("surface-1", "#17181b", "#efeff1"),
    ("surface-2", "#1d1f23", "#ffffff"),
    ("surface-3", "#25272c", "#e9e9ec"),
    ("surface-4", "#2e3137", "#dfdfe4"),
    ("raised", "#3a3d45", "#ffffff"),
    ("line", "rgba(255,255,255,0.07)", "rgba(0,0,0,0.08)"),
    ("line-strong", "rgba(255,255,255,0.14)", "rgba(0,0,0,0.16)"),
    ("text", "#ececef", "#1b1c1f"),
    ("text-2", "#a4a7b0", "#5d6068"),
    ("text-3", "#6f727b", "#8b8e96"),
    ("accent", "#7c8cff", "#5b6cff"),
    ("accent-hover", "#96a3ff", "#4a5bf0"),
    ("accent-weak", "rgba(124,140,255,0.16)", "rgba(91,108,255,0.14)"),
    ("on-accent", "#ffffff", "#ffffff"),
    ("record", "#ff5a5f", "#e5484d"),
    ("danger", "#ff7a7a", "#d93d42"),
    ("danger-weak", "rgba(255,122,122,0.14)", "rgba(217,61,66,0.10)"),
    ("warning", "#ffb547", "#b86e00"),
    ("warning-weak", "rgba(255,181,71,0.13)", "rgba(184,110,0,0.14)"),
    ("hud", "rgba(23,24,27,0.88)", "rgba(250,250,251,0.90)"),
    ("highlight", "rgba(255,255,255,0.06)", "rgba(255,255,255,0.7)"),
    ("shadow", "rgba(0,0,0,0.35)", "rgba(0,0,0,0.18)"),
];
const TOPICS_DARK: [&str; 8] = ["#8b9bff", "#ffa95c", "#3fd6a8", "#ff7aa8", "#f2cf5b", "#b79bff", "#6fcfff", "#a6e36f"];
const TOPICS_LIGHT: [&str; 8] = ["#4f5fe0", "#d46a12", "#0f9c74", "#d63f78", "#a88400", "#7e57e0", "#1c8fc7", "#5c9e1e"];

pub const FONT: &str = "\"Inter\", \"Noto Sans\", \"Cantarell\", sans-serif";
/// Each type style: its name, size in px and weight.
pub const TYPE: &[(&str, i32, i32)] = &[
    ("headline", 20, 600),
    ("title", 15, 600),
    ("body", 13, 400),
    ("body-strong", 13, 600),
    ("small", 12, 400),
    ("caption", 11, 400),
];
pub const SPACE: [i32; 6] = [4, 8, 12, 16, 24, 32];
pub const R_XS: i32 = 4;
pub const R_SM: i32 = 6;
pub const R_MD: i32 = 8;
pub const R_LG: i32 = 12;
pub const R_FULL: i32 = 999;
// seconds
pub const MORPH: f64 = 0.28;
pub const FADE: f64 = 0.18;
pub const HOVER: f64 = 0.12;
pub const PULSE: f64 = 1.2;

static LIGHT: AtomicBool = AtomicBool::new(false); // the desktop's preference, kept up to date by install()

/// The scheme in use.
pub fn scheme() -> Scheme {
    if LIGHT.load(Ordering::Relaxed) { Scheme::Light } else { Scheme::Dark }
}

pub(super) fn set_scheme(scheme: Scheme) {
    LIGHT.store(scheme == Scheme::Light, Ordering::Relaxed);
}

/// Every colour token's name and value in a scheme.
pub(super) fn colours(scheme: Scheme) -> impl Iterator<Item = (&'static str, &'static str)> {
    COLOURS.iter().map(move |&(name, dark, light)| (name, if scheme == Scheme::Dark { dark } else { light }))
}

/// A colour token's value in a scheme (a CSS colour), if there is such a token.
pub fn tok_in(scheme: Scheme, name: &str) -> Option<&'static str> {
    colours(scheme).find(|(token, _)| *token == name).map(|(_, value)| value)
}

/// A colour token's value in the scheme in use ("" if there's no such token: add it to DESIGN.md and here).
pub fn tok(name: &str) -> &'static str {
    let value = tok_in(scheme(), name);
    debug_assert!(value.is_some(), "no colour token named {name}");
    value.unwrap_or("")
}

pub(super) fn topics(scheme: Scheme) -> &'static [&'static str; 8] {
    if scheme == Scheme::Dark { &TOPICS_DARK } else { &TOPICS_LIGHT }
}

/// Topic colour number n (topics keep theirs).
pub fn topic_colour(n: usize) -> &'static str {
    let colours = topics(scheme());
    colours[n % colours.len()]
}

/// A token's colour (or any CSS colour) as a gdk::RGBA; transparent if it's neither.
pub fn rgba(colour: &str) -> gdk::RGBA {
    gdk::RGBA::parse(tok_in(scheme(), colour).unwrap_or(colour)).unwrap_or(gdk::RGBA::TRANSPARENT)
}

/// A token's colour (or any CSS colour) with another alpha.
pub fn rgba_alpha(colour: &str, alpha: f32) -> gdk::RGBA {
    rgba(colour).with_alpha(alpha)
}

/// A type style's size in px and its weight (body's, for a name that isn't one).
pub fn type_style(kind: &str) -> (i32, i32) {
    TYPE.iter().find(|(name, ..)| *name == kind).map_or((13, 400), |&(_, px, weight)| (px, weight))
}

/// cubic-bezier(0.2, 0, 0, 1) for t in 0..1 (the morph curve), solved numerically.
pub fn ease(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    let (mut lo, mut hi) = (0.0_f64, 1.0_f64);
    for _ in 0..20 {
        // find u where x(u) = t
        let u = (lo + hi) / 2.0;
        let x = 3.0 * (1.0 - u).powi(2) * u * 0.2 + u.powi(3);
        if x < t { lo = u } else { hi = u }
    }
    let u = (lo + hi) / 2.0;
    3.0 * (1.0 - u) * u.powi(2) + u.powi(3)
}

/// Whether the desktop's animations are on (off: everything snaps).
pub fn animations() -> bool {
    gtk::Settings::default().is_none_or(|settings| settings.is_gtk_enable_animations())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_its_colour_and_any_css_colour_is_itself() {
        let accent = rgba("accent");
        assert_eq!((accent.red(), accent.green(), accent.blue(), accent.alpha()), (124.0 / 255.0, 140.0 / 255.0, 1.0, 1.0));
        let red = rgba("#ff0000");
        assert_eq!((red.red(), red.green(), red.blue(), red.alpha()), (1.0, 0.0, 0.0, 1.0));
        assert!((rgba("line").alpha() - 0.07).abs() < 1e-6);
    }

    #[test]
    fn a_colour_can_be_given_another_alpha() {
        let faint = rgba_alpha("text", 0.25);
        assert_eq!(faint.alpha(), 0.25);
        assert_eq!(faint.red(), rgba("text").red());
    }

    #[test]
    fn something_that_is_no_colour_is_transparent() {
        assert_eq!(rgba("no such thing"), gdk::RGBA::TRANSPARENT);
    }

    #[test]
    fn light_mirrors_every_role_of_dark() {
        for (name, dark) in colours(Scheme::Dark) {
            let light = tok_in(Scheme::Light, name).unwrap();
            assert!(gdk::RGBA::parse(dark).is_ok() && gdk::RGBA::parse(light).is_ok(), "{name}");
        }
        assert_eq!(tok_in(Scheme::Light, "accent"), Some("#5b6cff"));
        assert_eq!(tok_in(Scheme::Dark, "accent"), Some("#7c8cff"));
    }

    #[test]
    fn topics_keep_their_colour_and_come_round_again_after_eight() {
        assert_eq!(topic_colour(0), "#8b9bff");
        assert_eq!(topic_colour(9), topic_colour(1));
    }

    #[test]
    fn the_morph_curve_starts_fast_and_ends_slowly() {
        assert!(ease(0.0).abs() < 1e-4 && (ease(1.0) - 1.0).abs() < 1e-4);
        assert_eq!(ease(-1.0), ease(0.0));
        assert_eq!(ease(2.0), ease(1.0));
        assert!(ease(0.25) > 0.5, "{}", ease(0.25)); // over half the way after a quarter of the time
        let steps: Vec<f64> = (0..=20).map(|i| ease(i as f64 / 20.0)).collect();
        assert!(steps.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[test]
    fn a_type_style_has_a_size_and_a_weight() {
        assert_eq!(type_style("headline"), (20, 600));
        assert_eq!(type_style("caption"), (11, 400));
    }
}
