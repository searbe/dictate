//! HUDs: a card in a window of its own for a moment's question or notice, the toast that speaks for the
//! capsule, and putting such a window beside what it's about. GTK 4 can't place a window or say what kind it
//! is: xwin.rs does, through X11, so every position here is in the screen's (X11) pixels, as xwin's are.
use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{cairo, glib};

use super::icons::{Icon, source};
use super::tokens::{R_LG, Scheme, scheme};
use super::widgets::{Btn, Kind, Text, button_with, classes, text_with};
use crate::xwin;

/// A rectangle on the screen: x, y, width, height.
pub type Rect = (i32, i32, i32, i32);

/// Greyscale antialiasing for text on a translucent window (sub-pixel colour fringes show through it).
pub fn grayscale<W: IsA<gtk::Widget>>(widget: W) -> W {
    if let Ok(mut options) = cairo::FontOptions::new() {
        options.set_antialias(cairo::Antialias::Gray);
        #[allow(deprecated)] // (GTK 4.16 would rather have it from the desktop's settings: those are sub-pixel)
        widget.set_font_options(Some(&options));
    }
    widget
}

/// A rounded rectangle as rectangles: the middle, then a row of pixels at a time for its corners.
pub fn rounded_region(x: i32, y: i32, w: i32, h: i32, r: i32) -> Vec<Rect> {
    let mut rects = vec![(x, y + r, w, h - 2 * r)];
    for i in 0..r {
        let (r, i) = (f64::from(r), f64::from(i));
        let inset = (r - (r * r - (r - i - 0.5).powi(2)).max(0.0).sqrt()).round_ties_even() as i32;
        let i = i as i32;
        rects.extend([(x + inset, y + i, w - 2 * inset, 1), (x + inset, y + h - 1 - i, w - 2 * inset, 1)]);
    }
    rects
}

/// Ask KWin to blur what's behind card, a translucent window's card (KWin's _KDE_NET_WM_BLUR_BEHIND_REGION,
/// rectangles of x, y, width, height; ignored where there's no KWin). Only behind the card itself, rounded:
/// not its margin, where its shadow is (blurred, that showed as a box around it). The window must be shown
/// and laid out: Hud and Toast do it themselves.
pub fn blur_behind(win: &gtk::Window, card: &impl IsA<gtk::Widget>) {
    let Some(bounds) = card.compute_bounds(win) else { return }; // (without its margin, in GTK 4)
    let scale = win.scale_factor() as f32;
    let px = |value: f32| (value * scale).round() as i32;
    let rects = rounded_region(px(bounds.x()), px(bounds.y()), px(bounds.width()), px(bounds.height()), px(R_LG as f32));
    let values: Vec<i64> = rects.iter().flat_map(|&(x, y, w, h)| [x, y, w, h]).map(i64::from).collect();
    xwin::set_cardinals(win, "_KDE_NET_WM_BLUR_BEHIND_REGION", &values);
}

/// blur_behind once the window's shown and its card has been given its place.
fn blur_when_shown(win: &gtk::Window, card: &impl IsA<gtk::Widget>) {
    let card = card.clone().upcast::<gtk::Widget>();
    win.connect_map(move |win| {
        let card = card.clone();
        win.add_tick_callback(move |win, _| {
            if card.width() == 0 {
                return glib::ControlFlow::Continue;
            }
            blur_behind(win, &card);
            glib::ControlFlow::Break
        });
    });
}

/// A window's size as it will be shown, in the screen's pixels (it needn't be shown yet).
fn size(win: &gtk::Window) -> (i32, i32) {
    let (_, width, ..) = win.measure(gtk::Orientation::Horizontal, -1);
    let (_, height, ..) = win.measure(gtk::Orientation::Vertical, width);
    (width * win.scale_factor(), height * win.scale_factor())
}

/// Put win (realised) beside the rectangle near, on its screen: right of it, or left if there's no room.
pub fn place_beside(win: &gtk::Window, near: Rect) {
    let (x, y, w, h) = near;
    let (width, height) = size(win);
    let scale = win.scale_factor();
    let (ax, ay, aw, ah) = xwin::workarea(x + w / 2, y + h / 2);
    let left = if x + w + 4 * scale + width <= ax + aw { x + w + 4 * scale } else { x - 4 * scale - width };
    let top = (y + h / 2 - 40 * scale).max(ay).min(ay + ah - height);
    xwin::move_to(win, left.max(ax), top);
}

/// Put win (realised) in the middle of the screen the pointer's on.
pub fn place_centred(win: &gtk::Window) {
    let (width, height) = size(win);
    let (x, y) = xwin::pointer(win).unwrap_or((0, 0));
    let (ax, ay, aw, ah) = xwin::workarea(x, y);
    xwin::move_to(win, ax + (aw - width) / 2, ay + (ah - height) / 2);
}

/// A window for a HUD: no frame, a fixed size, see-through around its card.
fn hud_window(title: &str) -> gtk::Window {
    let win = gtk::Window::builder().title(title).decorated(false).resizable(false).build();
    grayscale(classes(win, &["hud-window"]))
}

/// A HUD card in a window of its own: translucent, rounded, floating above other windows. card is where its
/// content goes; win is the window (titled, so it can be found).
#[derive(Clone)]
pub struct Hud {
    pub win: gtk::Window,
    pub card: gtk::Box,
    on_escape: Rc<RefCell<Rc<dyn Fn()>>>,
}

impl Hud {
    pub const WIDTH: i32 = 380;

    /// width: the card's, usually Hud::WIDTH. modal_for: the window it's about, which waits for it.
    /// warning: its edge in the warning colour.
    pub fn new(title: &str, width: i32, modal_for: Option<&gtk::Window>, warning: bool) -> Hud {
        let win = hud_window(title);
        if let Some(parent) = modal_for {
            win.set_transient_for(Some(parent));
            win.set_modal(true);
        }
        let card = classes(gtk::Box::new(gtk::Orientation::Vertical, 12), &["hud", if warning { "warning-edge" } else { "" }]);
        card.set_width_request(width);
        win.set_child(Some(&card));
        blur_when_shown(&win, &card);
        let closes = win.downgrade();
        let close: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(win) = closes.upgrade() {
                win.destroy();
            }
        });
        let on_escape = Rc::new(RefCell::new(close));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture); // (before whatever in it has the keyboard)
        let escape = on_escape.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            if key != gtk::gdk::Key::Escape {
                return glib::Propagation::Proceed;
            }
            let action = escape.borrow().clone();
            action();
            glib::Propagation::Stop
        });
        win.add_controller(keys);
        // Pressed on its background: move it with the pointer, as a window's title bar would. Not on a button,
        // a checkbox, a list or anything else that takes presses itself: moving starts on the press, the
        // window manager takes the pointer, and the click never happens (the mouse did nothing in the window).
        let drag = gtk::GestureClick::builder().button(1).build();
        drag.connect_pressed(|gesture, _, x, y| {
            let Some(win) = gesture.widget().and_downcast::<gtk::Window>() else { return };
            let mut under = win.pick(x, y, gtk::PickFlags::DEFAULT);
            while let Some(widget) = under.filter(|widget| widget != win.upcast_ref::<gtk::Widget>()) {
                let controllers = widget.observe_controllers();
                let takes_presses = (0..controllers.n_items())
                    .filter_map(|at| controllers.item(at))
                    .any(|controller| controller.is::<gtk::Gesture>());
                if takes_presses || widget.is::<gtk::Button>() || widget.is::<gtk::CheckButton>() || widget.is::<gtk::Editable>() {
                    return;
                }
                under = widget.parent();
            }
            let toplevel = win.surface().and_then(|surface| surface.downcast::<gtk::gdk::Toplevel>().ok());
            if let (Some(toplevel), Some(device)) = (toplevel, gesture.device()) {
                toplevel.begin_move(&device, 1, x, y, gesture.current_event_time());
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
        });
        win.add_controller(drag);
        Hud { win, card, on_escape }
    }

    /// What Escape does (unless told, it closes the HUD).
    pub fn on_escape(&self, action: impl Fn() + 'static) {
        self.on_escape.replace(Rc::new(action));
    }

    /// Its title, with an icon before it (in the accent; the warning colour for a warning).
    pub fn heading(&self, title: &str, icon: Option<&str>, warning: bool) -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        if let Some(icon) = icon {
            row.append(&classes(Icon::new(icon, 16), &[if warning { "warning-text" } else { "accent-text" }]));
        }
        let words = text_with(title, "title", Text { wrap: true, max_chars: 40, ..Text::default() });
        words.set_hexpand(true);
        row.append(&words);
        self.card.append(&row);
        row
    }

    /// Buttons at the bottom right: the safe choice first, the primary last.
    pub fn buttons(&self, buttons: &[&gtk::Button]) -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.set_margin_top(4);
        row.set_halign(gtk::Align::End);
        for button in buttons {
            row.append(*button);
        }
        self.card.append(&row);
        row
    }

    /// Show it beside near (on screen), else in the middle of the screen.
    pub fn show(&self, near: Option<Rect>) {
        WidgetExt::realize(&self.win);
        xwin::hints(&self.win, "DIALOG", true, true);
        match near {
            Some(near) => place_beside(&self.win, near),
            None => place_centred(&self.win),
        }
        self.win.present();
        xwin::hints(&self.win, "DIALOG", true, true); // (GTK writes its own as it shows a window: these, after)
    }

    pub fn close(&self) {
        self.win.destroy();
    }

    pub fn is_open(&self) -> bool {
        self.win.is_mapped()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Top,
    Bottom,
}

/// What a toast says and does, before it's shown: Toast::new(title, near).body("…").icon("check").show().
pub struct ToastSpec {
    title: String,
    body: Option<String>,
    near: Rect,
    icon: Option<String>,
    warning: bool,
    buttons: Vec<(String, Kind, Rc<dyn Fn()>)>,
    width: i32,
    on_close: Option<Box<dyn Fn()>>,
}

thread_local! {
    static STAYS: Cell<Option<u32>> = const { Cell::new(None) }; // seconds a toast stays, if a test has said
}

/// From now on a toast stays this many seconds (and as long again once the pointer's left it): for the tests.
pub fn toast_seconds(seconds: u32) {
    STAYS.with(|stays| stays.set(Some(seconds)));
}

struct Inner {
    win: glib::WeakRef<gtk::Window>, // (weak: the window's own handlers hold this, and GTK holds the window)
    card: gtk::Box,
    side: Side,
    point: Cell<f64>, // where the pointer is, along the card
    origin: Cell<(i32, i32)>,
    warning: bool,
    notice: bool,
    timer: RefCell<Option<glib::SourceId>>,
    closed: Cell<bool>,
    on_close: Option<Box<dyn Fn()>>,
}

/// A moment's notice from the capsule: a small HUD card above or below its dot (toward the middle of the
/// screen), with a pointer on the edge nearest it, so it reads as the capsule speaking. It doesn't take focus.
/// With buttons (it asks you to do something) it stays until one's clicked or it's closed; without, it goes
/// after SECONDS (not while the pointer's on it) or when clicked. on_close once it's gone, however.
#[derive(Clone)]
pub struct Toast(Rc<Inner>);

impl Toast {
    pub const SECONDS: u32 = 6; // how long a toast without buttons stays
    pub const AGAIN: u32 = 3; // seconds it stays once the pointer's left it
    pub const MARGIN: i32 = 16; // room around the card for its shadow
    pub const POINTER: i32 = 8; // how far the pointer reaches out of the card (and half its width)
    pub const GAP: i32 = 4; // between the pointer's tip and the dot
    pub const WIDTH: i32 = 300;

    /// A toast that says title, by near: the capsule's dot on screen. Add to it, then show() it.
    #[allow(clippy::new_ret_no_self)]
    pub fn new(title: &str, near: Rect) -> ToastSpec {
        ToastSpec {
            title: title.to_string(), body: None, near, icon: None, warning: false, buttons: Vec::new(),
            width: Toast::WIDTH, on_close: None,
        }
    }

    /// Its window (titled as the toast, so it can be found), while there is one.
    pub fn window(&self) -> Option<gtk::Window> {
        self.0.win.upgrade()
    }

    pub fn close(&self) {
        if !self.0.closed.get()
            && let Some(win) = self.0.win.upgrade()
        {
            win.destroy();
        }
    }

    pub fn is_open(&self) -> bool {
        !self.0.closed.get() && self.0.win.upgrade().is_some_and(|win| win.is_mapped())
    }

    /// The toast as it's seen (for the tests): its title, the window's place (x, y, w, h), which edge its
    /// pointer's on ("top": it's below the capsule), where the pointer's tip is on screen, where the capsule's
    /// dot is, and whether it has the keyboard.
    pub fn seen(&self, dot: Rect) -> serde_json::Value {
        let Some(win) = self.0.win.upgrade() else { return serde_json::json!({"open": false}) };
        let ((x, y), (w, h)) = (xwin::position(&win).unwrap_or(self.0.origin.get()), (win.width(), win.height()));
        let top = self.0.side == Side::Top;
        let tip = (x + Toast::MARGIN + self.0.point.get() as i32, if top { y + Toast::MARGIN } else { y + h - Toast::MARGIN });
        serde_json::json!({
            "open": true, "title": win.title().map(String::from), "window": [x, y, w, h], "side": if top { "top" } else { "bottom" },
            "tip": [tip.0, tip.1], "dot": [dot.0, dot.1, dot.2, dot.3], "focus": win.is_active(),
        })
    }

    /// Go after seconds (None: not while the pointer's on it).
    fn wait(&self, seconds: Option<u32>) {
        if let Some(timer) = self.0.timer.take() {
            timer.remove();
        }
        if let Some(seconds) = seconds {
            let toast = self.clone();
            let timer = glib::timeout_add_seconds_local_once(seconds, move || {
                toast.0.timer.take(); // (it has run: there's nothing left to remove)
                toast.close();
            });
            self.0.timer.replace(Some(timer));
        }
    }

    fn gone(&self) {
        if !self.0.closed.replace(true) {
            if let Some(timer) = self.0.timer.take() {
                timer.remove();
            }
            if let Some(on_close) = &self.0.on_close {
                on_close();
            }
        }
    }

    /// The card's width and its height at that width: only as tall as its words (wrapped, they'd be taller
    /// narrower), without the margins around it (GTK's sizes include them).
    fn card_size(&self) -> (i32, i32) {
        let c = &self.0.card;
        let (across, down) = (c.margin_start() + c.margin_end(), c.margin_top() + c.margin_bottom());
        let (_, width, ..) = c.measure(gtk::Orientation::Horizontal, -1);
        let (_, height, ..) = c.measure(gtk::Orientation::Vertical, width);
        (width - across, height - down)
    }

    /// Above or below the dot, the pointer's tip by it; the card reaching toward the middle of the screen.
    fn place(&self, near: Rect, area: Rect, scale: i32) {
        let (x, y, w, h) = near;
        let (ax, _, aw, _) = area;
        let (cw, ch) = self.card_size();
        let (cw, ch) = (cw * scale, ch * scale);
        let dot = x + w / 2;
        let inset = (R_LG + 4 + Toast::POINTER) * scale; // (the pointer clear of the card's rounded corners)
        let left = if dot < ax + aw / 2 { dot - inset } else { dot - cw + inset };
        let left = left.min(ax + aw - cw).max(ax);
        self.0.point.set(f64::from((dot - left).min(cw - inset).max(inset)) / f64::from(scale));
        let top = if self.0.side == Side::Top {
            y + h + Toast::GAP * scale
        } else {
            y - (Toast::GAP + Toast::POINTER) * scale - ch
        };
        // (the window's margin: room for the shadow)
        self.0.origin.set((left - Toast::MARGIN * scale, top - Toast::MARGIN * scale));
    }

    /// The card's rounded rectangle with the pointer on its side edge, one path.
    fn outline(&self, cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64) {
        let (r, p, px) = (f64::from(R_LG), f64::from(Toast::POINTER), x + self.0.point.get());
        cr.new_path();
        cr.move_to(x + r, y);
        if self.0.side == Side::Top {
            cr.line_to(px - p, y);
            cr.line_to(px, y - p);
            cr.line_to(px + p, y);
        }
        cr.arc(x + w - r, y + r, r, -PI / 2.0, 0.0);
        cr.arc(x + w - r, y + h - r, r, 0.0, PI / 2.0);
        if self.0.side == Side::Bottom {
            cr.line_to(px + p, y + h);
            cr.line_to(px, y + h + p);
            cr.line_to(px - p, y + h);
        }
        cr.arc(x + r, y + h - r, r, PI / 2.0, PI);
        cr.arc(x + r, y + r, r, PI, 3.0 * PI / 2.0);
        cr.close_path();
    }

    /// The card and its pointer as one shape, behind its content: a soft shadow, the hud fill, its border and
    /// top highlight. (x, y, w, h): the card, in what's drawn on.
    fn draw(&self, cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64) {
        let (x, y, w, h) = (x + 0.5, y + 0.5, w - 1.0, h - 1.0);
        for i in 0..6 {
            // a soft shadow, as the capsule's
            let _ = cr.save();
            cr.translate(0.0, 3.0);
            self.outline(cr, x, y, w, h);
            cr.set_line_width(2.0 * f64::from(6 - i));
            cr.set_source_rgba(0.0, 0.0, 0.0, if scheme() == Scheme::Dark { 0.035 } else { 0.02 });
            let _ = cr.stroke();
            let _ = cr.restore();
        }
        self.outline(cr, x, y, w, h);
        source(cr, "hud");
        let _ = cr.fill_preserve();
        source(cr, if self.0.warning { "warning-weak" } else { "line-strong" });
        cr.set_line_width(1.0);
        let _ = cr.stroke();
        cr.move_to(x + f64::from(R_LG), y + 1.0); // the top highlight
        cr.line_to(x + w - f64::from(R_LG), y + 1.0);
        source(cr, "highlight");
        let _ = cr.stroke();
    }

    /// Put its window where it goes and show it, without the keyboard's focus.
    fn show(&self) {
        let Some(win) = self.0.win.upgrade() else { return };
        let (x, y) = self.0.origin.get();
        WidgetExt::realize(&win);
        xwin::hints(&win, "NOTIFICATION", true, true);
        xwin::move_to(&win, x, y);
        win.set_visible(true); // (not present(): that asks for the focus)
        xwin::hints(&win, "NOTIFICATION", true, true); // (GTK writes its own as it shows a window: these, after)
        xwin::no_focus(&win);
        if self.0.notice {
            self.wait(Some(STAYS.with(|stays| stays.get()).unwrap_or(Toast::SECONDS)));
        }
    }
}

impl ToastSpec {
    /// A small line under the title.
    pub fn body(mut self, body: &str) -> Self {
        self.body = Some(body.to_string());
        self
    }

    /// An icon before the words (in the accent; the warning colour for a warning).
    pub fn icon(mut self, icon: &str) -> Self {
        self.icon = Some(icon.to_string());
        self
    }

    pub fn warning(mut self, warning: bool) -> Self {
        self.warning = warning;
        self
    }

    /// A small button under the words; add the primary last. Clicking one closes the toast after its action.
    pub fn button(mut self, label: &str, kind: Kind, action: impl Fn() + 'static) -> Self {
        self.buttons.push((label.to_string(), kind, Rc::new(action)));
        self
    }

    /// The card's width (Toast::WIDTH unless told).
    pub fn width(mut self, width: i32) -> Self {
        self.width = width;
        self
    }

    /// Called once the toast is gone, however it went.
    pub fn on_close(mut self, on_close: impl Fn() + 'static) -> Self {
        self.on_close = Some(Box::new(on_close));
        self
    }

    /// Make the toast and show it.
    pub fn show(self) -> Toast {
        let toast = self.build();
        toast.show();
        toast
    }

    /// Make the toast without showing it: its window's child is the whole of it (the gallery shows that).
    pub fn build(self) -> Toast {
        let (x, y, w, h) = self.near;
        let area = xwin::workarea(x + w / 2, y + h / 2);
        let side = if y + h / 2 < area.1 + area.3 / 2 { Side::Top } else { Side::Bottom }; // the pointer's edge: toward the dot
        let win = hud_window(&self.title);
        let (m, pointer) = (Toast::MARGIN, Toast::MARGIN + Toast::POINTER);
        let card = classes(gtk::Box::new(gtk::Orientation::Vertical, 8), &["toast"]);
        card.set_width_request(self.width);
        card.set_margin_start(m);
        card.set_margin_end(m);
        card.set_margin_top(if side == Side::Top { pointer } else { m });
        card.set_margin_bottom(if side == Side::Bottom { pointer } else { m });
        card.set_valign(gtk::Align::Start);
        card.set_halign(gtk::Align::Start);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        if let Some(icon) = &self.icon {
            let mark = classes(Icon::new(icon, 16), &[if self.warning { "warning-text" } else { "accent-text" }]);
            mark.set_valign(gtk::Align::Start);
            row.append(&mark);
        }
        let words = gtk::Box::new(gtk::Orientation::Vertical, 2);
        words.set_hexpand(true);
        // (max_chars 1: the words never widen it past width; they wrap at whatever width it gives them)
        let wrapped = Text { wrap: true, max_chars: 1, ..Text::default() };
        words.append(&text_with(&self.title, "body-strong", wrapped));
        if let Some(body) = &self.body {
            words.append(&text_with(body, "small", wrapped));
        }
        row.append(&words);
        card.append(&row);
        let notice = self.buttons.is_empty(); // (a notice: it goes by itself, or when clicked)
        if !notice {
            let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            actions.set_halign(gtk::Align::End);
            for (label, kind, action) in self.buttons {
                let closes = win.downgrade();
                let small = Btn { small: true, ..Btn::default() };
                actions.append(&button_with(&label, kind, small, move || {
                    action();
                    if let Some(win) = closes.upgrade() {
                        win.destroy();
                    }
                }));
            }
            card.append(&actions);
        }
        let toast = Toast(Rc::new(Inner {
            win: win.downgrade(), card: card.clone(), side, point: Cell::new(0.0), origin: Cell::new((0, 0)),
            warning: self.warning, notice, timer: RefCell::new(None), closed: Cell::new(false), on_close: self.on_close,
        }));
        // The card and its pointer are drawn behind the content: the drawing is the window's child, the content
        // lies over it and gives the window its size.
        let back = gtk::DrawingArea::new();
        let drawn = toast.clone();
        back.set_draw_func(move |back, cr, _, _| {
            if let Some(b) = drawn.0.card.compute_bounds(back) {
                drawn.draw(cr, b.x().into(), b.y().into(), b.width().into(), b.height().into());
            }
        });
        let whole = gtk::Overlay::new();
        whole.set_child(Some(&back));
        whole.add_overlay(&card);
        whole.set_measure_overlay(&card, true);
        win.set_child(Some(&whole));
        blur_when_shown(&win, &card);
        let gone = toast.clone();
        win.connect_destroy(move |_| gone.gone());
        if notice {
            let click = gtk::GestureClick::new();
            let clicked = toast.clone();
            click.connect_pressed(move |_, _, _, _| clicked.close());
            win.add_controller(click);
            let pointer = gtk::EventControllerMotion::new();
            let (entered, left) = (toast.clone(), toast.clone());
            pointer.connect_enter(move |_, _, _| entered.wait(None));
            pointer.connect_leave(move |_| left.wait(Some(STAYS.with(|stays| stays.get()).unwrap_or(Toast::AGAIN))));
            win.add_controller(pointer);
        }
        toast.place(self.near, area, win.scale_factor());
        toast
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rounded_region_is_its_middle_and_a_row_a_pixel_for_each_corner_row() {
        let rects = rounded_region(16, 16, 300, 60, 12);
        assert_eq!(rects.len(), 1 + 2 * 12);
        assert_eq!(rects[0], (16, 28, 300, 36));
        assert_eq!(rects[1], (16 + 9, 16, 300 - 18, 1)); // the top row: well in from the corner
        assert_eq!(rects[2], (16 + 9, 16 + 59, 300 - 18, 1)); // and the bottom one
        assert_eq!(rects[23], (16, 16 + 11, 300, 1)); // the last row of the corner: the full width
        // each row covers no less than the one outside it, and none reaches outside the rectangle
        let tops: Vec<Rect> = rects[1..].iter().step_by(2).copied().collect();
        assert!(tops.windows(2).all(|pair| pair[0].2 <= pair[1].2));
        assert!(rects.iter().all(|&(x, y, w, h)| x >= 16 && x + w <= 316 && y >= 16 && y + h <= 76));
    }

    #[test]
    fn a_rectangle_with_no_rounding_is_one_rectangle() {
        assert_eq!(rounded_region(0, 0, 10, 10, 0), [(0, 0, 10, 10)]);
    }
}
