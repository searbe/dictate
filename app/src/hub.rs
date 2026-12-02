//! The Dictate window: one home for everything but the capsule and a moment's HUD (docs/design/DESIGN.md). A
//! sidebar of pages (Dictations, Transcripts, Refinements, Voices, Settings); the window's title is the page
//! shown. Pages are built when first shown, and told each time they're shown again (so Dictations shows the
//! latest).
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::glib;

use crate::app::App;
use crate::design as d;
use crate::pages;

pub const PAGES: [(&str, &str, &str); 5] = [
    ("dictations", "Dictations", "history"),
    ("transcripts", "Transcripts", "transcript"),
    ("refinements", "Refinements", "refinements"),
    ("voices", "Voices", "voices"),
    ("settings", "Settings", "settings"),
];
const COMPACT: i32 = 1120; // px: a window narrower than this has the sidebar's icons only (so Transcripts fits in ~960)

/// What a page is told when it's shown.
#[derive(Clone, Default)]
pub struct Args {
    /// Transcripts: show the transcript being recorded.
    pub recording: bool,
    /// Refinements: start a new one.
    pub new: bool,
}

/// A page of the Dictate window. The app tells it what changes; it only needs the ones it shows.
pub trait Page {
    fn widget(&self) -> gtk::Widget;
    /// It's shown (again).
    fn shown(&self, _args: &Args) {}
    /// Whether it has changes that aren't saved.
    fn dirty(&self) -> bool {
        false
    }
    /// Before it's left with unsaved changes: ask whether to save them, then then(whether to go on: false to
    /// stay). (A question in GTK 4 is answered later, not while this waits.)
    fn leave(&self, then: Box<dyn FnOnce(bool)>) {
        then(true);
    }
    /// What it lists changed (a dictation was kept; a transcript changed, was added or went; the microphones).
    fn changed(&self) {}
    /// Recordings may just have gone (their setting changed): no Play for them.
    fn recordings_changed(&self) {}
    /// A final pass started waiting for the graphics card, or stopped waiting.
    fn waiting_changed(&self) {}
    /// What's being played back changed.
    fn playback_changed(&self) {}
}

pub struct Hub {
    pub app: Rc<App>,
    pub win: gtk::Window,
    side: gtk::Box,
    nav: gtk::ListBox,
    stack: gtk::Stack,
    wide_only: Vec<gtk::Widget>, // hidden while compact
    pages: RefCell<HashMap<String, Rc<dyn Page>>>,
    page: RefCell<String>,
    compact: Cell<bool>,
    closed: Cell<bool>,
    resizing: Cell<Option<(u32, std::time::Instant)>>, // size changes not yet logged: how many, since when
    watching: Cell<u32>, // pointer movements still to be logged after a resize
    by_edge: Cell<bool>, // the mouse was pressed on the window's edge: the resize that follows is by hand
}

impl Hub {
    pub fn new(app: &Rc<App>) -> Rc<Hub> {
        let win = d::classes(gtk::Window::builder().title("Dictate").default_width(1120).default_height(680).build(), &["dictate"]);
        win.set_application(Some(&app.gtk));
        let bar = gtk::HeaderBar::new();
        bar.set_title_widget(Some(&gtk::Box::new(gtk::Orientation::Horizontal, 0))); // the page says what it is; the bar only holds the window's buttons
        win.set_titlebar(Some(&bar));

        let side = d::classes(gtk::Box::new(gtk::Orientation::Vertical, 0), &["sidebar"]);
        side.set_size_request(200, -1);
        side.set_hexpand(false);
        let mut wide_only: Vec<gtk::Widget> = Vec::new();
        let name = d::classes(gtk::Label::builder().label("Dictate").xalign(0.0).build(), &["app-name"]);
        side.append(&name);
        wide_only.push(name.upcast());
        let nav = d::classes(gtk::ListBox::new(), &["nav"]);
        let voices = app.ports.speech.sources().voices(); // (without the voice model there are none to list)
        for (key, title, icon) in PAGES {
            if key == "voices" && !voices {
                continue;
            }
            let row = gtk::ListBoxRow::new();
            row.set_widget_name(key);
            let inside = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            inside.append(&d::Icon::new(icon, 16));
            let label = gtk::Label::builder().label(title).xalign(0.0).hexpand(true).build();
            inside.append(&label);
            row.set_child(Some(&inside));
            row.set_tooltip_text(Some(title));
            wide_only.push(label.upcast());
            nav.append(&row);
        }
        side.append(&nav);
        let hint = d::text_with("Hold Ctrl+Win to dictate", "caption", d::Text { wrap: true, ..Default::default() });
        hint.set_margin_start(16);
        hint.set_margin_end(16);
        hint.set_margin_top(16);
        hint.set_margin_bottom(16);
        hint.set_vexpand(true);
        hint.set_valign(gtk::Align::End);
        side.append(&hint);
        wide_only.push(hint.upcast());

        // pages switch at once: a frequent action, not worth animating (and each has its own narrowest:
        // Transcripts needs more room than Settings)
        let stack = gtk::Stack::builder().hhomogeneous(false).hexpand(true).build();
        let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        body.append(&side);
        body.append(&stack);
        win.set_child(Some(&body));

        let hub = Rc::new(Hub {
            app: app.clone(),
            win,
            side,
            nav,
            stack,
            wide_only,
            pages: RefCell::new(HashMap::new()),
            page: RefCell::new(String::new()),
            compact: Cell::new(false),
            resizing: Cell::new(None),
            watching: Cell::new(0),
            by_edge: Cell::new(false),
            closed: Cell::new(false),
        });
        let chosen = Rc::downgrade(&hub);
        hub.nav.connect_row_selected(move |_, row| {
            let (Some(hub), Some(row)) = (chosen.upgrade(), row) else { return };
            let key = row.widget_name().to_string();
            if *hub.page.borrow() != key {
                hub.show(&key, true, Args::default());
            }
        });
        let closing = Rc::downgrade(&hub);
        hub.win.connect_close_request(move |_| {
            let Some(hub) = closing.upgrade() else { return glib::Propagation::Proceed };
            if !hub.may_close() {
                return glib::Propagation::Stop; // (stays open, until its unsaved changes are saved or let go)
            }
            hub.closed.set(true);
            hub.app.playback.stop();
            hub.app.hub_closed();
            glib::Propagation::Proceed
        });
        let fitted = Rc::downgrade(&hub);
        hub.win.connect_default_width_notify(move |win| {
            if let Some(hub) = fitted.upgrade() {
                hub.fit(win.default_width());
                hub.resized();
            }
        });
        // (the pointer's first movements after a resize, for the log: whether they reach us at all, with a button
        // still thought held, and what shape the pointer had: it kept the resize arrow on one desktop)
        let moves = gtk::EventControllerMotion::new();
        moves.set_propagation_phase(gtk::PropagationPhase::Capture);
        let watched = Rc::downgrade(&hub);
        moves.connect_motion(move |moves, x, y| {
            let Some(hub) = watched.upgrade().filter(|hub| hub.watching.get() > 0) else { return };
            hub.watching.set(hub.watching.get() - 1);
            let held = moves.current_event_state().intersects(gtk::gdk::ModifierType::BUTTON1_MASK);
            dictate_core::log!("window: pointer at {x:.0},{y:.0} after the resize, its shape {}, button held: {held}", hub.pointer_shape());
        });
        let left = Rc::downgrade(&hub);
        moves.connect_leave(move |_| {
            if left.upgrade().is_some_and(|hub| hub.watching.get() > 0) {
                dictate_core::log!("window: pointer left after the resize");
            }
        });
        hub.win.add_controller(moves);
        let presses = gtk::GestureClick::builder().button(1).propagation_phase(gtk::PropagationPhase::Capture).build();
        let pressed = Rc::downgrade(&hub);
        presses.connect_pressed(move |_, _, x, y| {
            let Some(hub) = pressed.upgrade() else { return };
            // (on the window itself, not on anything in it: its edge, in its shadow)
            let on_edge = hub.win.pick(x, y, gtk::PickFlags::DEFAULT).is_none_or(|under| under == *hub.win.upcast_ref::<gtk::Widget>());
            hub.by_edge.set(on_edge);
        });
        hub.win.add_controller(presses);
        let resized = Rc::downgrade(&hub);
        hub.win.connect_default_height_notify(move |_| drop(resized.upgrade().map(|hub| hub.resized())));
        hub
    }

    pub fn closed(&self) -> bool {
        self.closed.get()
    }

    pub fn page(&self, key: &str) -> Option<Rc<dyn Page>> {
        self.pages.borrow().get(key).cloned()
    }

    /// Before the window closes: a page with unsaved changes is shown, and asks whether to save them. False
    /// while it's asking: the window is closed again once it's answered (unless the answer is to stay).
    fn may_close(self: &Rc<Self>) -> bool {
        let pages: Vec<(String, Rc<dyn Page>)> = self.pages.borrow().iter().map(|(key, page)| (key.clone(), page.clone())).collect();
        let Some((key, page)) = pages.into_iter().find(|(_, page)| page.dirty()) else { return true };
        self.show(&key, true, Args::default());
        let hub = Rc::downgrade(self);
        page.leave(Box::new(move |go_on| {
            if let Some(hub) = hub.upgrade().filter(|_| go_on) {
                hub.win.close(); // (asks the next page with unsaved changes, if there's another)
            }
        }));
        false
    }

    /// Its size changed: said in the log once it's stopped changing for half a second, with how many times it
    /// changed and over how long (a resize by the edge that goes wrong shows here).
    fn resized(self: &Rc<Self>) {
        let (count, since) = self.resizing.get().unwrap_or((0, std::time::Instant::now()));
        let turn = count + 1;
        self.resizing.set(Some((turn, since)));
        let hub = Rc::downgrade(self);
        glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
            let Some(hub) = hub.upgrade() else { return };
            if let Some((count, since)) = hub.resizing.get().filter(|(count, _)| *count == turn) {
                hub.resizing.set(None);
                let (width, height) = (hub.win.default_width(), hub.win.default_height());
                let took = since.elapsed().as_millis().saturating_sub(500);
                dictate_core::log!("window: resized to {width}x{height} ({count} changes over {took} ms), the pointer's shape {}", hub.pointer_shape());
                hub.watching.set(3);
                // Resized by its edge with the mouse, the pointer kept the resize arrow afterwards, all over the
                // window, until it left the window and came back. GTK had the right shape (the log said so): it
                // wasn't being shown. The window manager shows its own arrow while it resizes, and the X server
                // (Xwayland), having changed the shape meanwhile, waits for that to be shown before sending
                // another: it never is. The pointer entering the window makes it send the shape afresh, so the
                // window stops taking the pointer for a moment, and it "enters" again.
                if hub.by_edge.replace(false) {
                    hub.reenter();
                }
            }
        });
    }

    /// Stop taking the pointer for a moment, so that it "enters" the window again. Not while a button is held
    /// (something's being dragged: the edge still, or a divider): then, once it's let go.
    fn reenter(self: &Rc<Self>) {
        let Some(surface) = self.win.surface() else { return };
        let pointer = surface.display().default_seat().and_then(|seat| seat.pointer());
        let held = pointer.and_then(|pointer| surface.device_position(&pointer)).is_some_and(|(_, _, state)| {
            state.intersects(gtk::gdk::ModifierType::BUTTON1_MASK | gtk::gdk::ModifierType::BUTTON2_MASK | gtk::gdk::ModifierType::BUTTON3_MASK)
        });
        let hub = Rc::downgrade(self);
        if held {
            glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || drop(hub.upgrade().map(|hub| hub.reenter())));
            return;
        }
        dictate_core::log!("window: resized by its edge: letting go of the pointer for a moment, so its shape is sent again");
        surface.set_input_region(Some(&gtk::cairo::Region::create()));
        glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
            let Some(hub) = hub.upgrade() else { return };
            let Some(surface) = hub.win.surface() else { return };
            // (as GTK sets it: the window, and HANDLE px of its shadow to resize it by)
            const HANDLE: i32 = 12;
            let (x, y) = gtk::prelude::NativeExt::surface_transform(&hub.win);
            let room = gtk::cairo::RectangleInt::new(x as i32 - HANDLE, y as i32 - HANDLE, hub.win.width() + 2 * HANDLE, hub.win.height() + 2 * HANDLE);
            surface.set_input_region(Some(&gtk::cairo::Region::create_rectangle(&room)));
            hub.win.queue_allocate(); // (and GTK sets its own again)
        });
    }

    /// The pointer's shape over the window, as GTK last set it ("default" when it set none).
    fn pointer_shape(&self) -> String {
        let Some(surface) = self.win.surface() else { return "?".into() };
        let pointer = surface.display().default_seat().and_then(|seat| seat.pointer());
        let cursor = pointer.and_then(|pointer| surface.device_cursor(&pointer)).or_else(|| surface.cursor());
        cursor.and_then(|cursor| cursor.name()).map_or("default".into(), String::from)
    }

    /// Collapse the sidebar to its icons in a narrow window, and back in a wide one.
    fn fit(&self, width: i32) {
        let compact = width < COMPACT;
        if self.compact.replace(compact) != compact {
            for widget in &self.wide_only {
                widget.set_visible(!compact);
            }
            self.side.set_size_request(if compact { 56 } else { 200 }, -1);
            d::set_on(&self.win, false);
            if compact {
                self.win.add_css_class("compact");
            } else {
                self.win.remove_css_class("compact");
            }
        }
    }

    /// Show page key (building it the first time), passing args to it; bring the window forward (unless not
    /// focus: e.g. started from the keyboard mid-conversation).
    pub fn show(self: &Rc<Self>, key: &str, focus: bool, args: Args) {
        let built = self.pages.borrow().get(key).cloned();
        let page = match built {
            Some(page) => page,
            None => {
                let page = pages::build(key, &self.app, self);
                self.stack.add_named(&page.widget(), Some(key));
                self.pages.borrow_mut().insert(key.into(), page.clone());
                page
            }
        };
        *self.page.borrow_mut() = key.into();
        self.stack.set_visible_child_name(key);
        if let Some((_, title, _)) = PAGES.iter().find(|(k, _, _)| *k == key) {
            self.win.set_title(Some(title));
        }
        let mut row = self.nav.first_child();
        while let Some(widget) = row {
            row = widget.next_sibling();
            if let Some(nav_row) = widget.downcast_ref::<gtk::ListBoxRow>().filter(|r| r.widget_name() == key) {
                if self.nav.selected_row().as_ref() != Some(nav_row) {
                    self.nav.select_row(Some(nav_row));
                }
            }
        }
        page.shown(&args);
        if !self.win.is_visible() {
            self.win.set_focus_visible(false);
            gtk::prelude::WidgetExt::realize(&self.win);
            crate::xwin::no_sync(&self.win);
            if focus {
                self.win.present();
            } else {
                // (shown without taking the keyboard: you're mid-conversation, in another window)
                crate::xwin::no_focus(&self.win);
                self.win.set_visible(true);
            }
        } else if focus {
            self.win.present();
        }
    }
}
