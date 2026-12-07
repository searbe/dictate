//! The icon set and the app icon, drawn in cairo so they look the same on every desktop theme.
use std::cell::RefCell;
use std::f64::consts::PI;
use std::path::Path;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{cairo, gdk, glib};

use super::tokens::rgba;

/// The settings gear's teeth: n lines from radius inner to outer around (8, 8).
fn spokes(inner: f64, outer: f64, n: usize) -> String {
    let lines = (0..n).map(|k| {
        let a = k as f64 * PI / (n / 2) as f64;
        format!("m {} {} l {} {}", 8.0 + inner * a.cos(), 8.0 + inner * a.sin(), 8.0 + outer * a.cos(), 8.0 + outer * a.sin())
    });
    lines.collect::<Vec<_>>().join(" ")
}

/// Every icon's name.
pub const ICONS: [&str; 26] = [
    "mic", "history", "transcript", "refinements", "voices", "settings", "search", "copy", "play", "stop", "pause",
    "trash", "undo", "folder", "open", "plus", "check", "warning", "close", "record", "up", "hourglass", "down",
    "tidy", "gpu", "cpu",
];

/// Each icon on a 16×16 grid, as path commands: m x y (move), l x y (line), c x1 y1 x2 y2 x y (curve),
/// a cx cy r start end (arc; angles in turns), r x y w h radius (rounded rectangle), n (new sub-path), z (close).
fn icon_path(name: &str) -> String {
    let path = match name {
        "mic" => "n a 8 4.5 2.5 .5 0 l 10.5 7.5 a 8 7.5 2.5 0 .5 z n a 8 7.5 4.5 0 .5 m 8 12 l 8 14.5",
        "history" => "n a 8 8 6 0 1 m 8 4.5 l 8 8 l 10.5 9.5",
        "transcript" => "m 3 4 l 13 4 m 3 7 l 11 7 m 3 10 l 13 10 m 3 13 l 9 13",
        "refinements" => {
            "m 8 2 c 8.5 5.5 10.5 7.5 14 8 c 10.5 8.5 8.5 10.5 8 14 c 7.5 10.5 5.5 8.5 2 8 c 5.5 7.5 7.5 5.5 8 2 z"
        }
        "voices" => "n a 8 5.5 2.75 0 1 m 2.75 14 c 3 10.5 5.5 9.5 8 9.5 c 10.5 9.5 13 10.5 13.25 14",
        "settings" => return format!("n a 8 8 2.25 0 1 {} n a 8 8 4.2 0 1", spokes(4.2, 6.0, 8)),
        "search" => "n a 7 7 4.25 0 1 m 10.2 10.2 l 13.5 13.5",
        "copy" => "r 5.5 5.5 8 8 1.75 m 3.5 10.5 l 3.5 4.25 c 3.5 3.5 3.5 2.5 4.5 2.5 l 10.5 2.5",
        "play" => "m 5 3 l 13 8 l 5 13 z",
        "stop" => "r 4 4 8 8 1.5",
        "pause" => "m 5.5 3.5 l 5.5 12.5 m 10.5 3.5 l 10.5 12.5",
        "trash" => "m 2.5 4.5 l 13.5 4.5 m 6 4.5 l 6 2.5 l 10 2.5 l 10 4.5 m 4 4.5 l 4.75 13.5 l 11.25 13.5 l 12 4.5",
        "undo" => {
            "m 5.5 3 l 2.5 6 l 5.5 9 m 2.5 6 l 9.5 6 c 12 6 13.5 7.5 13.5 9.75 c 13.5 12 12 13.5 9.5 13.5 l 6.5 13.5"
        }
        "folder" => "m 2 4 l 6 4 l 7.5 5.5 l 14 5.5 l 14 12.5 l 2 12.5 z",
        "open" => "m 9 2.5 l 13.5 2.5 l 13.5 7 m 13.5 2.5 l 7.5 8.5 m 11.5 9.5 l 11.5 13.5 l 2.5 13.5 l 2.5 4.5 l 6.5 4.5",
        "plus" => "m 8 3 l 8 13 m 3 8 l 13 8",
        "check" => "m 3 8.5 l 6.5 12 l 13 4.5",
        "warning" => "m 8 2.5 l 14 13 l 2 13 z m 8 6.5 l 8 9.25 m 8 11.25 l 8 11.3",
        "close" => "m 4 4 l 12 12 m 12 4 l 4 12",
        "record" => "n a 8 8 4 0 1",
        "up" => "m 3.5 10.5 l 8 6 l 12.5 10.5",
        "hourglass" => {
            "m 4 2.5 l 12 2.5 m 4 13.5 l 12 13.5 m 5 2.5 l 5 4.5 l 8 8 l 11 4.5 l 11 2.5 \
             m 5 13.5 l 5 11.5 l 8 8 l 11 11.5 l 11 13.5"
        }
        "down" => "m 3.5 5.5 l 8 10 l 12.5 5.5",
        // a broom: cleanup (the capsule, while it works; drawn and compared with others in Kiln)
        "tidy" => "m 13.5 2.5 l 9 7 m 7 6 l 10 9 m 7.75 6.75 l 2.5 9.5 m 8.5 7.5 l 4 12 m 9.25 8.25 l 6.5 13.5",
        // a graphics card (two fans) and a processor (a chip and its pins): where the model runs
        "gpu" => "r 1.5 4 13 8 1.5 n a 5.5 8 2 0 1 n a 10.5 8 2 0 1",
        "cpu" => {
            "r 4.5 4.5 7 7 1.25 m 6.5 2 l 6.5 4.5 m 9.5 2 l 9.5 4.5 m 6.5 11.5 l 6.5 14 m 9.5 11.5 l 9.5 14 \
             m 2 6.5 l 4.5 6.5 m 2 9.5 l 4.5 9.5 m 11.5 6.5 l 14 6.5 m 11.5 9.5 l 14 9.5"
        }
        _ => "",
    };
    path.to_string()
}

const FILLED: [&str; 3] = ["play", "stop", "record"];

/// Draw icon name's path (icon_path); the caller strokes and fills it. A path that's cut short draws up to there.
fn icon_paths(cr: &cairo::Context, name: &str) {
    let path = icon_path(name);
    let mut words = path.split_whitespace();
    while let Some(op) = words.next() {
        let count = match op {
            "m" | "l" => 2,
            "c" => 6,
            "a" | "r" => 5,
            _ => 0,
        };
        let args: Vec<f64> = words.by_ref().take(count).filter_map(|word| word.parse().ok()).collect();
        match (op, args.as_slice()) {
            ("m", &[x, y]) => cr.move_to(x, y),
            ("l", &[x, y]) => cr.line_to(x, y),
            ("c", &[x1, y1, x2, y2, x, y]) => cr.curve_to(x1, y1, x2, y2, x, y),
            ("a", &[cx, cy, r, start, end]) => cr.arc(cx, cy, r, start * 2.0 * PI, end * 2.0 * PI),
            ("r", &[x, y, w, h, r]) => round_rect(cr, x, y, w, h, r),
            ("n", &[]) => cr.new_sub_path(),
            ("z", &[]) => cr.close_path(),
            _ => return,
        }
    }
}

/// A rounded rectangle's path.
pub fn round_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
    cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
    cr.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
    cr.close_path();
}

/// Paint with a token's colour (or any CSS colour).
pub fn source(cr: &cairo::Context, colour: &str) {
    source_rgba(cr, &rgba(colour));
}

fn source_rgba(cr: &cairo::Context, c: &gdk::RGBA) {
    cr.set_source_rgba(c.red().into(), c.green().into(), c.blue().into(), c.alpha().into());
}

// (cairo's drawing calls can only fail once its surface has: there's nothing to do about it here)

/// Draw icon name at (x, y), size px, in colour.
pub fn draw_icon(cr: &cairo::Context, name: &str, x: f64, y: f64, size: f64, colour: &gdk::RGBA) {
    let _ = cr.save();
    cr.translate(x, y);
    cr.scale(size / 16.0, size / 16.0);
    source_rgba(cr, colour);
    cr.set_line_width(1.5);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    cr.new_path();
    icon_paths(cr, name);
    if FILLED.contains(&name) {
        let _ = cr.fill_preserve();
    }
    let _ = cr.stroke();
    let _ = cr.restore();
}

// The app icon: charcoal, like the capsule; the same in light and dark.
const ICON_TOP: &str = "#33363d";
const ICON_BOTTOM: &str = "#16171a";
const ICON_DOT: &str = "#ff5a5f";
pub const ICON_SIZES: [i32; 7] = [16, 24, 32, 48, 64, 128, 256];

/// Dictate's icon at px by px: a charcoal rounded square, lit along its top edge, with the white microphone
/// and a red dot (the capsule as it looks dictating).
pub fn draw_app_icon(cr: &cairo::Context, px: f64) {
    let pad = px * 0.06; // (room for the edge, as other app icons have)
    let (side, r) = (px - 2.0 * pad, (px - 2.0 * pad) * 0.24);
    let (top, bottom) = (rgba(ICON_TOP), rgba(ICON_BOTTOM));
    let fill = cairo::LinearGradient::new(0.0, pad, 0.0, px - pad);
    fill.add_color_stop_rgb(0.0, top.red().into(), top.green().into(), top.blue().into());
    fill.add_color_stop_rgb(1.0, bottom.red().into(), bottom.green().into(), bottom.blue().into());
    round_rect(cr, pad, pad, side, side, r);
    let _ = cr.set_source(&fill);
    let _ = cr.fill();
    round_rect(cr, pad + 0.5, pad + 0.5, side - 1.0, side - 1.0, r - 0.5); // its edge: lit at the top, so it
    let edge = cairo::LinearGradient::new(0.0, pad, 0.0, px - pad); // shows on a dark panel too
    edge.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.30);
    edge.add_color_stop_rgba(0.5, 1.0, 1.0, 1.0, 0.06);
    edge.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.10);
    let _ = cr.set_source(&edge);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
    // the microphone, filled (an app icon reads better solid than outlined), on the 16-unit icon grid
    let unit = side * 0.62 / 16.0;
    let small = px <= 24.0;
    let _ = cr.save();
    cr.translate((px - 16.0 * unit) / 2.0, (px - 16.0 * unit) / 2.0 + side * 0.01);
    cr.scale(unit, unit);
    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.new_sub_path();
    cr.arc(8.0, 4.5, 2.75, PI, 0.0);
    cr.arc(8.0, 7.25, 2.75, 0.0, PI);
    cr.close_path();
    let _ = cr.fill();
    cr.set_line_width(if small { 2.0 } else { 1.6 }); // (bolder when small, or it fades)
    cr.set_line_cap(cairo::LineCap::Round);
    cr.new_sub_path();
    cr.arc(8.0, 7.5, 4.75, 0.0, PI);
    cr.move_to(8.0, 12.25);
    cr.line_to(8.0, 14.5);
    let _ = cr.stroke();
    let dot = rgba(ICON_DOT);
    cr.arc(13.6, 2.6, if small { 2.1 } else { 1.7 }, 0.0, 2.0 * PI); // (bigger when small, to be seen)
    cr.set_source_rgb(dot.red().into(), dot.green().into(), dot.blue().into());
    let _ = cr.fill();
    let _ = cr.restore();
}

/// The app icon as a texture, px square (None only if cairo can't make a picture that size).
pub fn app_icon(px: i32) -> Option<gdk::Texture> {
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, px, px).ok()?;
    {
        let cr = cairo::Context::new(&surface).ok()?;
        draw_app_icon(&cr, px.into());
    }
    let stride = surface.stride() as usize;
    let pixels = glib::Bytes::from(&surface.data().ok()?[..]);
    // (cairo's ARGB32 is these bytes on a little-endian machine, which is every machine Dictate runs on)
    Some(gdk::MemoryTexture::new(px, px, gdk::MemoryFormat::B8g8r8a8Premultiplied, &pixels, stride).upcast())
}

/// Write the app icon to a PNG, px square (256 for the launchers' and notifications' icon).
pub fn save_app_icon(path: &Path, px: i32) -> Result<(), glib::BoolError> {
    app_icon(px).ok_or_else(|| glib::bool_error!("no picture of {px} px"))?.save_to_png(path)
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Icon {
        pub name: RefCell<String>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Icon {
        const NAME: &'static str = "DictateIcon";
        type Type = super::Icon;
        type ParentType = gtk::DrawingArea;
    }

    impl ObjectImpl for Icon {}
    impl WidgetImpl for Icon {}
    impl DrawingAreaImpl for Icon {}
}

glib::wrapper! {
    /// An icon from the set, in its widget's CSS colour (so it follows hover and state).
    pub struct Icon(ObjectSubclass<imp::Icon>)
        @extends gtk::DrawingArea, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Icon {
    pub fn new(name: &str, size: i32) -> Self {
        let icon: Self = glib::Object::builder().build();
        icon.set_content_width(size);
        icon.set_content_height(size);
        icon.set_valign(gtk::Align::Center);
        icon.set_halign(gtk::Align::Center);
        icon.imp().name.replace(name.to_string());
        icon.set_draw_func(move |area, cr, _, _| {
            if let Some(icon) = area.downcast_ref::<Icon>() {
                draw_icon(cr, &icon.imp().name.borrow(), 0.0, 0.0, size.into(), &area.color());
            }
        });
        icon
    }

    /// Show another icon of the set.
    pub fn set_icon(&self, name: &str) {
        self.imp().name.replace(name.to_string());
        self.queue_draw();
    }

    /// Which icon it shows.
    pub fn icon(&self) -> String {
        self.imp().name.borrow().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// name drawn at 16 px on a transparent picture: its pixels (premultiplied BGRA).
    fn drawn(name: &str) -> Vec<u8> {
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 16, 16).unwrap();
        {
            let cr = cairo::Context::new(&surface).unwrap();
            draw_icon(&cr, name, 0.0, 0.0, 16.0, &gdk::RGBA::WHITE);
        }
        surface.data().unwrap().to_vec()
    }

    #[test]
    fn every_icon_of_the_set_draws_something_and_an_unknown_name_draws_nothing() {
        for name in ICONS {
            assert!(drawn(name).iter().any(|&byte| byte != 0), "{name}");
        }
        assert!(drawn("no such icon").iter().all(|&byte| byte == 0));
    }

    #[test]
    fn every_icon_path_is_whole_commands() {
        for name in ICONS {
            let path = icon_path(name);
            let mut words = path.split_whitespace();
            while let Some(op) = words.next() {
                let count = match op {
                    "m" | "l" => 2,
                    "c" => 6,
                    "a" | "r" => 5,
                    "n" | "z" => 0,
                    other => panic!("{name}: {other} is no command"),
                };
                let numbers = words.by_ref().take(count).filter(|word| word.parse::<f64>().is_ok()).count();
                assert_eq!(numbers, count, "{name}: {op}");
            }
        }
    }

    #[test]
    fn the_gear_has_eight_teeth() {
        assert_eq!(spokes(4.2, 6.0, 8).matches("m ").count(), 8);
        assert!(spokes(4.2, 6.0, 8).starts_with("m 12.2 8 l 14 8"));
    }

    #[test]
    fn the_app_icon_is_charcoal_with_a_white_microphone_and_a_red_dot() {
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 256, 256).unwrap();
        {
            let cr = cairo::Context::new(&surface).unwrap();
            draw_app_icon(&cr, 256.0);
        }
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let at = |x: usize, y: usize| -> (u8, u8, u8, u8) {
            let p = &data[y * stride + x * 4..][..4];
            (p[2], p[1], p[0], p[3]) // (red, green, blue, alpha)
        };
        assert_eq!(at(2, 2).3, 0); // outside its rounded corner
        assert_eq!(at(128, 100), (255, 255, 255, 255)); // the microphone's head
        let (r, g, b, a) = at(60, 128); // the square, left of the microphone
        assert!(a == 255 && r < 0x34 && g < 0x37 && b < 0x3e && r > 0x15, "{r} {g} {b}");
        let unit = (256.0 - 2.0 * 256.0 * 0.06) * 0.62 / 16.0; // the dot: at (13.6, 2.6) on the microphone's grid
        let (x, y) = ((256.0 - 16.0 * unit) / 2.0 + 13.6 * unit, (256.0 - 16.0 * unit) / 2.0 + 2.6 * unit);
        assert_eq!(at(x as usize, y as usize + 2), (0xff, 0x5a, 0x5f, 255));
    }
}
