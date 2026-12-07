//! Dictate's design system in code: the tokens of docs/design/DESIGN.md, the CSS made from them (dark or light,
//! following the desktop's preference, live), a small icon set drawn in cairo, and the components every surface
//! is built from. Use these names, never raw colours or sizes; add to DESIGN.md first.
//!
//! Everything is reached as `design::name`: the tokens (tokens.rs), the icons (icons.rs), the components
//! (widgets.rs), what a step changed (diff.rs) and the HUD card, the toast and placing them (hud.rs).
#![allow(dead_code, unused_imports)] // the app's windows, pages and HUDs are still to be built on these: not all are used yet

mod diff;
mod hud;
mod drawn_icons;
mod icons;
mod tokens;
mod widgets;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio};

pub use diff::{REWRITE, diff_markup, similarity};
pub use hud::{Hud, Rect, Toast, ToastSpec, blur_behind, grayscale, place_beside, place_centred, rounded_region, toast_seconds};
pub use icons::{ICON_SIZES, ICONS, Icon, app_icon, draw_app_icon, draw_icon, round_rect, save_app_icon, source};
pub use tokens::{
    FADE, FONT, HOVER, MORPH, PULSE, R_FULL, R_LG, R_MD, R_SM, R_XS, SPACE, Scheme, TYPE, animations, ease, rgba,
    rgba_alpha, scheme, tok, tok_in, topic_colour, type_style,
};
pub use widgets::{
    Btn, Clamp, Kind, Text, button, button_with, chip, classes, combo, draw_layout, empty_state, field, flash, group_header,
    hairline, icon_button, key_badge, layout, page_box, page_header, scrolled, segmented, segmented_choose, set_label,
    set_on, setting_row, status_pill, status_pill_set, step_card, step_chip, switch, text, text_with, warning_strip,
};

const STYLE: &str = include_str!("style.css");

/// template with each ${name} replaced by its value (left as it is where there's no such value).
fn fill(template: &str, values: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(template.len() * 2);
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        let (before, token) = rest.split_at(start);
        out += before;
        let name = token[2..].find('}').map(|end| &token[2..2 + end]);
        match name.and_then(|name| values.get(name).map(|value| (name, value))) {
            Some((name, value)) => {
                out += value;
                rest = &token[name.len() + 3..];
            }
            None => {
                out += "${";
                rest = &token[2..];
            }
        }
    }
    out + rest
}

/// The stylesheet (style.css) for a scheme: its ${tokens} filled in from the colours, the type styles and the
/// radii (a token's name with _ for -).
pub fn css_for(scheme: Scheme) -> String {
    let mut values: HashMap<String, String> =
        tokens::colours(scheme).map(|(name, value)| (name.replace('-', "_"), value.to_string())).collect();
    for (kind, px, weight) in TYPE {
        values.insert(format!("size_{}", kind.replace('-', "_")), format!("font-size: {px}px; font-weight: {weight};"));
    }
    values.insert("font".into(), FONT.into());
    for (name, radius) in [("r_xs", R_XS), ("r_sm", R_SM), ("r_md", R_MD), ("r_lg", R_LG), ("r_full", R_FULL)] {
        values.insert(name.into(), radius.to_string());
    }
    let topics = tokens::topics(scheme).iter().enumerate().map(|(i, colour)| {
        format!(".topic-edge-{i} {{ border-left: 3px solid {colour}; }}\n.topic-text-{i} {{ color: {colour}; }}\n")
    });
    values.insert("topics".into(), topics.collect());
    fill(STYLE, &values)
}

/// The stylesheet for the scheme in use.
pub fn css() -> String {
    css_for(scheme())
}

thread_local! {
    static PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    static LISTENERS: RefCell<Vec<Rc<dyn Fn()>>> = const { RefCell::new(Vec::new()) };
    static PORTAL: RefCell<Option<gio::SignalSubscription>> = const { RefCell::new(None) };
    static APP_ICONS: Vec<gdk::Texture> = ICON_SIZES.iter().filter_map(|&px| app_icon(px)).collect();
}

const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_SETTINGS: &str = "org.freedesktop.portal.Settings";

/// Apply the design to the app's windows (and give them its icon). With force, in that scheme; without, in the
/// desktop's, following its light/dark preference from now on. Call it once GTK is up (in the app's startup).
pub fn install(force: Option<Scheme>) {
    tokens::set_scheme(force.or_else(desktop_scheme).unwrap_or(Scheme::Dark));
    apply();
    // every window's icon (title bar, task bar): GTK 4 only takes a theme's icon by name, so each window is
    // given the drawn one as it's realised
    let windows = gtk::Window::toplevels();
    let give_icon = |window: &gtk::Window| {
        if window.is_realized() {
            set_icon(window);
        }
        window.connect_realize(set_icon);
    };
    for window in windows.iter::<gtk::glib::Object>().flatten().filter_map(|item| item.downcast::<gtk::Window>().ok()) {
        give_icon(&window);
    }
    windows.connect_items_changed(move |windows, position, _, added| {
        for window in (position..position + added).filter_map(|i| windows.item(i).and_downcast::<gtk::Window>()) {
            give_icon(&window);
        }
    });
    if force.is_some() {
        return;
    }
    // live changes (the freedesktop portal; KDE and GNOME have it)
    if let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        let subscription = bus.subscribe_to_signal(
            Some(PORTAL_NAME), Some(PORTAL_SETTINGS), Some("SettingChanged"), Some(PORTAL_PATH), None,
            gio::DBusSignalFlags::NONE, |signal| changed(signal.parameters),
        );
        PORTAL.set(Some(subscription));
    }
}

fn set_icon(window: &gtk::Window) {
    if let Some(toplevel) = window.surface().and_then(|surface| surface.downcast::<gdk::Toplevel>().ok()) {
        APP_ICONS.with(|icons| toplevel.set_icon_list(icons));
    }
}

fn apply() {
    let Some(display) = gdk::Display::default() else { return };
    PROVIDER.with_borrow_mut(|provider| {
        let provider = provider.get_or_insert_with(|| {
            let provider = gtk::CssProvider::new();
            provider.connect_parsing_error(|_, section, error| {
                dictate_core::log!("design: style.css, {}: {}", section.to_str(), error.message());
            });
            gtk::style_context_add_provider_for_display(&display, &provider, 600); // (above the theme and the app)
            provider
        });
        provider.load_from_data(&css());
    });
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_application_prefer_dark_theme(scheme() == Scheme::Dark);
    }
    let listeners = LISTENERS.with_borrow(|listeners| listeners.clone());
    for listener in listeners {
        listener();
    }
}

/// Call listener after the scheme changes (e.g. to redraw drawn things: the capsule, text-view tags).
pub fn on_scheme(listener: impl Fn() + 'static) {
    LISTENERS.with_borrow_mut(|listeners| listeners.push(Rc::new(listener)));
}

/// The portal's color-scheme value as a scheme (0, no preference, is neither).
fn scheme_of(value: u32) -> Option<Scheme> {
    match value {
        1 => Some(Scheme::Dark),
        2 => Some(Scheme::Light),
        _ => None,
    }
}

/// What's inside a D-Bus variant, however many variants it's wrapped in (the portal's Read wraps it twice).
fn unwrapped(mut value: gtk::glib::Variant) -> gtk::glib::Variant {
    while value.is_type(gtk::glib::VariantTy::VARIANT) {
        let Some(inner) = value.as_variant() else { break };
        value = inner;
    }
    value
}

/// The portal says a setting changed: (namespace, key, value).
fn changed(parameters: &gtk::glib::Variant) {
    if parameters.n_children() != 3 {
        return;
    }
    let (namespace, key) = (parameters.child_value(0), parameters.child_value(1));
    if namespace.str() == Some("org.freedesktop.appearance") && key.str() == Some("color-scheme") {
        let value = unwrapped(parameters.child_value(2)).get::<u32>();
        let new = value.and_then(scheme_of).unwrap_or(Scheme::Dark);
        if new != scheme() {
            tokens::set_scheme(new);
            apply();
        }
    }
}

fn desktop_scheme() -> Option<Scheme> {
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
    let ask = ("org.freedesktop.appearance", "color-scheme").to_variant();
    let reply = bus.call_sync(
        Some(PORTAL_NAME), PORTAL_PATH, PORTAL_SETTINGS, "Read", Some(&ask), None, gio::DBusCallFlags::NONE, 500,
        gio::Cancellable::NONE,
    );
    let reply = reply.ok()?;
    if reply.n_children() != 1 {
        return None;
    }
    scheme_of(unwrapped(reply.child_value(0)).get::<u32>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stylesheet_has_every_token_filled_in_for_both_schemes() {
        for scheme in [Scheme::Dark, Scheme::Light] {
            let css = css_for(scheme);
            assert!(!css.contains('$'), "{scheme:?}: {:?}", css.find('$').map(|at| &css[at..at + 30]));
            assert!(css.contains(tok_in(scheme, "accent").unwrap()));
            assert!(css.contains(".topic-edge-7 { border-left: 3px solid"));
            assert!(css.contains("font-size: 13px; font-weight: 600;"));
            assert!(css.contains("border-radius: 999px"));
        }
        assert!(css_for(Scheme::Dark).contains("background-color: #111214"));
        assert!(css_for(Scheme::Light).contains("background-color: #f6f6f7"));
    }

    #[test]
    fn the_stylesheet_has_matched_braces() {
        let css = css_for(Scheme::Dark);
        assert_eq!(css.matches('{').count(), css.matches('}').count());
    }

    #[test]
    fn filling_a_template_leaves_what_it_has_no_value_for() {
        let values = HashMap::from([("a".to_string(), "1".to_string())]);
        assert_eq!(fill("x ${a} ${b} ${a", &values), "x 1 ${b} ${a");
        assert_eq!(fill("${a}${a}", &values), "11");
    }

    #[test]
    fn the_portal_says_dark_light_or_no_preference() {
        assert_eq!(scheme_of(1), Some(Scheme::Dark));
        assert_eq!(scheme_of(2), Some(Scheme::Light));
        assert_eq!(scheme_of(0), None);
    }

    #[test]
    fn a_value_is_unwrapped_from_however_many_variants() {
        let twice = 2u32.to_variant().to_variant().to_variant();
        assert_eq!(unwrapped(twice).get::<u32>(), Some(2));
        assert_eq!(unwrapped(1u32.to_variant()).get::<u32>(), Some(1));
    }
}
