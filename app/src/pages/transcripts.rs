//! The Transcripts page of the Dictate window: every transcript in a list at left (when, how long, how it
//! starts), the selected one in the middle (all the room there is), and its topics in a rail at right (the list
//! and the rail are as wide as you drag them, remembered) (the current one marked while it's recorded; click one
//! to go to it). The one being recorded (the app's session) is always first in the list and grows as it's heard
//! (kept scrolled to the end unless you've scrolled up); while it's shown, the header has its status, Pause /
//! Resume and Stop. A saved one has Play (while its recordings are kept), Copy all, Open file, Open folder and
//! Delete, and each paragraph can be played on its own. Closing the window doesn't stop the recording (it stops
//! playback).
mod rail;
mod text;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, SystemTime};

use chrono::{Local, NaiveDateTime};
use dictate_core::topics::{Key, Line, Topics};
use dictate_core::transcripts::{self, Keep, Paragraph, Saved};
use dictate_core::{log, remembered};
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use serde_json::{Value, json};

use crate::app::App;
use crate::design as d;
use crate::hub::{Args, Hub, Page};
use crate::huds;

use rail::Rail;
use text::Text;

const EMPTY: &str = "No transcripts yet";
const HOW: &str = "To start one, hold Ctrl and tap Win twice.";
const LISTENING: &str = "Listening to this computer's speakers and microphone";
const PANES: (i32, i32) = (240, 280); // px: the list's and the rail's widths, until they're dragged
const PARAGRAPH: &str = "Play this paragraph";
/// What a saved transcript's paragraph adds to the text's right-click menu: (label, its action, what's kept).
const TRIMS: [(&str, &str, Keep); 2] =
    [("Delete from here to the end…", "delete-from", Keep::Before), ("Delete everything before here…", "delete-before", Keep::From)];
const TRIM_DETAIL: &str = "Its text and its recordings of that time are deleted, and its summary is written again. This can't be undone.";

/// A transcript in the list: a saved one, or (recording) the one being recorded, which has only its path and
/// when it started.
struct Item {
    path: PathBuf,
    started: NaiveDateTime,
    recording: bool,
    length: String,
    paragraphs: Vec<Paragraph>,
    changed: Option<SystemTime>,
}

impl Item {
    fn saved(saved: Saved) -> Rc<Item> {
        Rc::new(Item {
            path: saved.path,
            started: saved.started,
            recording: false,
            length: saved.length,
            paragraphs: saved.paragraphs,
            changed: Some(saved.changed),
        })
    }

    /// Where each of its paragraphs starts, in seconds into its call.
    fn offsets(&self) -> Vec<i64> {
        let (path, paragraphs) = (self.path.clone(), self.paragraphs.clone());
        transcripts::offsets(&Saved { path, started: self.started, ended: self.started, length: String::new(), paragraphs, changed: SystemTime::UNIX_EPOCH })
    }
}

/// A row of the list: its transcript, and the labels that change while it's recorded.
struct Row {
    item: Rc<Item>,
    length: gtk::Label,
    start: gtk::Label,
}

/// What was last drawn of what's playing: the transcript shown, whether it's playing, the paragraph being
/// played, the one hovered, and how many can be played.
type Drawn = (PathBuf, bool, Option<usize>, Option<usize>, usize);

pub struct Transcripts {
    me: Weak<Transcripts>,
    app: Rc<App>,
    hub: Weak<Hub>,
    win: gtk::Window,
    widget: gtk::Box,
    list: gtk::ListBox,
    rows: RefCell<Vec<Row>>,
    shown: RefCell<Option<Rc<Item>>>,
    paths: RefCell<Option<Vec<(PathBuf, bool)>>>, // which transcripts are listed (and whether each is being recorded)
    seen: RefCell<Option<PathBuf>>,               // the recording that's been selected once, to watch it
    firsts: RefCell<HashMap<usize, gtk::TextMark>>, // where each topic is first talked about
    offsets: RefCell<Vec<i64>>,                   // where each paragraph starts in the call, if it can be played back
    controls: RefCell<HashMap<usize, gtk::Button>>, // the paragraphs' play buttons (see paragraph_control)
    hovered: Cell<Option<usize>>,
    drawn: RefCell<Option<Drawn>>,
    clicked: Cell<Option<usize>>, // the paragraph last right-clicked on
    heading: gtk::Label,
    status: gtk::Box,
    meta: gtk::Label,
    pause_btn: gtk::Button,
    play_btn: gtk::Button,
    live_actions: gtk::Box,
    saved_actions: gtk::Box,
    people: gtk::FlowBox,
    people_shown: RefCell<Option<Vec<String>>>,
    text: Text,
    scroll: gtk::ScrolledWindow,
    following: Cell<bool>,
    moving: Cell<bool>,
    content: gtk::Stack,
    rail: Rail,
    outer: gtk::Paned,
    inner: gtk::Paned,
    panes: Cell<(i32, i32)>,
    placed: Cell<bool>,
    saving: RefCell<Option<glib::SourceId>>,
    trims: gio::SimpleActionGroup,
    menu: gio::Menu,
}

thread_local! {
    static LAST: RefCell<Weak<Transcripts>> = const { RefCell::new(Weak::new()) }; // the page built last, for the tests (test_*)
}

pub fn new(app: &Rc<App>, hub: &Rc<Hub>) -> Rc<dyn Page> {
    let page = Transcripts::build(app, hub);
    LAST.with(|last| *last.borrow_mut() = Rc::downgrade(&page));
    page
}

fn open_uri(path: &Path) {
    let uri = gio::File::for_path(path).uri();
    if let Err(err) = gio::AppInfo::launch_default_for_uri(&uri, gio::AppLaunchContext::NONE) {
        log!("transcripts: couldn't open {}: {err}", path.display());
    }
}

fn icon_of(button: &gtk::Button) -> Option<d::Icon> {
    button.child().and_downcast::<d::Icon>()
}

/// How a transcript starts: its first words.
fn first_words(paragraphs: &[Paragraph]) -> String {
    let all: Vec<&str> = paragraphs.iter().map(|(_, _, text)| text.as_str()).collect();
    all.join(" ").chars().take(200).collect()
}

/// The paragraph being played, of those starting at offsets (seconds into the call): at, where playback has got
/// to; end, where it's to stop.
fn paragraph_playing(offsets: &[i64], at: f64, end: Option<f64>) -> usize {
    // (its end is where the next paragraph starts: that one isn't being played)
    let at = end.map_or(at, |end| at.min(end - 0.05));
    let before = offsets.iter().enumerate().filter(|(_, offset)| **offset as f64 <= at + 0.01);
    before.max_by_key(|(i, offset)| (**offset, *i)).map_or(0, |(i, _)| i)
}

/// Where playing paragraph i stops: the next paragraph's time (None: the call's end).
fn paragraph_end(offsets: &[i64], i: usize) -> Option<f64> {
    let start = offsets[i];
    offsets.iter().filter(|offset| **offset > start).min().map(|end| *end as f64)
}

/// What's asked before part of a transcript is deleted: from the paragraph at clock to the end (Keep::Before),
/// or everything before it.
fn trim_question(keep: Keep, i: usize, clock: &str) -> String {
    match keep {
        Keep::Before if i == 0 => "Delete the whole transcript?".into(),
        Keep::Before => format!("Delete everything from {clock} to the end?"),
        Keep::From => format!("Delete everything before {clock}?"),
    }
}

/// Which paragraph of a saved transcript is on which topic, by its place.
fn marks_of(found: &Topics) -> HashMap<usize, usize> {
    let place = |key: &Key| match *key {
        Key::Place(place) => place as usize,
        Key::Start(start) => start as usize,
    };
    found.of.iter().map(|(key, topic)| (place(key), *topic)).collect()
}

impl Transcripts {
    fn build(app: &Rc<App>, hub: &Rc<Hub>) -> Rc<Transcripts> {
        // the list of transcripts
        let list = d::classes(gtk::ListBox::new(), &["pick"]);
        let left = d::classes(gtk::Box::new(gtk::Orientation::Vertical, 0), &["panel"]);
        left.set_size_request(160, -1);
        let title = d::classes(gtk::Label::builder().label("Transcripts").xalign(0.0).build(), &["title"]);
        title.set_margin_start(16);
        title.set_margin_end(16);
        title.set_margin_top(16);
        title.set_margin_bottom(8);
        left.append(&title);
        left.append(&d::scrolled(&list, false));
        let folder = app.folders.transcripts.clone();
        let with = d::Btn { icon: Some("folder"), small: true, ..Default::default() };
        let open_folder = d::button_with("Open folder", d::Kind::Quiet, with, move || {
            let _ = std::fs::create_dir_all(&folder);
            open_uri(&folder);
        });
        open_folder.set_halign(gtk::Align::Start);
        open_folder.set_margin_start(12);
        open_folder.set_margin_bottom(12);
        left.append(&open_folder);

        // the transcript shown
        let heading = d::text_with("", "headline", d::Text { ellipsize: true, ..Default::default() });
        let status = d::status_pill("", false);
        let meta = d::text_with("", "small", d::Text { ellipsize: true, ..Default::default() });
        let under = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        under.append(&status);
        under.append(&meta);
        let pause_btn = d::icon_button("pause", "Pause", false, || {}); // (icons: the column stays narrow)
        let live_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        live_actions.append(&pause_btn);
        let stopping = app.clone();
        let with = d::Btn { icon: Some("stop"), ..Default::default() };
        live_actions.append(&d::button_with("Stop", d::Kind::Primary, with, move || stopping.stop_transcribing()));
        let saved_actions = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        let play_btn = d::icon_button("play", "Play", false, || {});
        let copy = d::icon_button("copy", "Copy all", false, || {});
        let open = d::icon_button("open", "Open file", false, || {});
        let delete = d::icon_button("trash", "Delete", true, || {});
        for button in [&play_btn, &copy, &open, &delete] {
            saved_actions.append(button);
        }
        let header = d::classes(gtk::Box::new(gtk::Orientation::Horizontal, 8), &["page-header"]);
        let words = gtk::Box::new(gtk::Orientation::Vertical, 6);
        words.set_hexpand(true);
        words.append(&heading);
        words.append(&under);
        header.append(&words);
        for actions in [&live_actions, &saved_actions] {
            actions.set_valign(gtk::Align::Start);
            actions.set_visible(false);
            header.append(actions);
        }
        let people = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .column_spacing(6)
            .row_spacing(6)
            .margin_start(24)
            .margin_end(24)
            .margin_bottom(8)
            .homogeneous(false)
            .max_children_per_line(40) // (wraps)
            .visible(false)
            .build();
        let text = Text::new();
        let scroll = d::scrolled(&text.view, false);
        // (a wrapping text view says the width it's laid out at is the narrowest it can be, so with "never" the
        // transcript could only ever get a little narrower than it is: "external" lets it be any width)
        scroll.set_policy(gtk::PolicyType::External, gtk::PolicyType::Automatic);
        let content = gtk::Stack::new();
        content.set_size_request(300, -1); // (narrower, a transcript is unreadable)
        let main = gtk::Box::new(gtk::Orientation::Vertical, 0);
        main.append(&header);
        main.append(&people);
        main.append(&scroll);
        content.add_named(&main, Some("transcript"));
        content.add_named(&d::empty_state("transcript", EMPTY, Some(HOW)), Some("empty"));

        // list | transcript | topics: the list and the rail keep the width they're dragged to (they don't
        // resize with the window), the transcript takes the rest
        let kept = app.settings.borrow().get("transcript_panes").cloned().unwrap_or(Value::Null);
        let width = |i: usize, unset: i32| kept[i].as_i64().map_or(unset, |px| px as i32);
        let panes = (width(0, PANES.0), width(1, PANES.1));
        // (each divider: a hairline with 2 px either side to grab, in the colour of the pane beside it)
        let outer = d::classes(gtk::Paned::builder().orientation(gtk::Orientation::Horizontal).wide_handle(false).build(), &["after-panel"]);
        let inner = d::classes(gtk::Paned::builder().orientation(gtk::Orientation::Horizontal).wide_handle(false).build(), &["before-panel"]);
        inner.set_hexpand(true);

        let page = Rc::new_cyclic(|me: &Weak<Transcripts>| {
            let go_to = me.clone();
            let rail = Rail::new(move |topic| drop(go_to.upgrade().map(|page| page.go_to_topic(topic))));
            outer.set_start_child(Some(&left));
            outer.set_resize_start_child(false);
            outer.set_shrink_start_child(false);
            outer.set_end_child(Some(&inner));
            outer.set_resize_end_child(true);
            outer.set_shrink_end_child(false);
            inner.set_start_child(Some(&content));
            inner.set_resize_start_child(true);
            inner.set_shrink_start_child(false);
            inner.set_end_child(Some(&rail.widget));
            inner.set_resize_end_child(false);
            inner.set_shrink_end_child(false);
            outer.set_position(panes.0);
            let widget = d::page_box();
            outer.set_hexpand(true);
            outer.set_vexpand(true);
            widget.append(&outer);
            let trims = gio::SimpleActionGroup::new();
            let menu = gio::Menu::new();
            for (label, action, _) in TRIMS {
                trims.add_action(&gio::SimpleAction::new(action, None));
                menu.append(Some(label), Some(&format!("transcript.{action}")));
            }
            text.view.insert_action_group("transcript", Some(&trims));
            Transcripts {
                me: me.clone(),
                app: app.clone(),
                hub: Rc::downgrade(hub),
                win: hub.win.clone(),
                widget,
                list,
                rows: RefCell::new(Vec::new()),
                shown: RefCell::new(None),
                paths: RefCell::new(None),
                seen: RefCell::new(None),
                firsts: RefCell::new(HashMap::new()),
                offsets: RefCell::new(Vec::new()),
                controls: RefCell::new(HashMap::new()),
                hovered: Cell::new(None),
                drawn: RefCell::new(None),
                clicked: Cell::new(None),
                heading,
                status,
                meta,
                pause_btn,
                play_btn,
                live_actions,
                saved_actions,
                people,
                people_shown: RefCell::new(None),
                text,
                scroll,
                // at the end, it stays there as more is heard: moved as the text grows, before it's drawn (moving
                // it a moment later showed the new line below the bottom, then jumped). It stops only when you
                // scroll up (not whenever it isn't at the end: a wheel's or touchpad's scrolling glides on, to
                // where the end was before the text grew), and follows again once you're back at the end
                following: Cell::new(true),
                moving: Cell::new(false),
                content,
                rail,
                outer,
                inner,
                panes: Cell::new(panes),
                placed: Cell::new(false),
                saving: RefCell::new(None),
                trims,
                menu,
            }
        });
        page.connect(&copy, &open, &delete);
        page
    }

    /// Whatever is clicked, moved over, scrolled or dragged does something through here.
    fn connect(self: &Rc<Self>, copy: &gtk::Button, open: &gtk::Button, delete: &gtk::Button) {
        // (each handler holds the page weakly: the window's widgets mustn't keep it, and themselves, alive)
        macro_rules! on {
            (|$page:ident $(, $arg:pat_param)*| $body:expr) => {{
                let me = Rc::downgrade(self);
                move |$($arg),*| {
                    if let Some($page) = me.upgrade() {
                        $body
                    }
                }
            }};
        }
        self.list.connect_row_selected(on!(|page, _, row| {
            let item = row.and_then(|row| page.rows.borrow().get(row.index() as usize).map(|row| row.item.clone()));
            if let Some(item) = item {
                page.show(item);
            }
        }));
        self.pause_btn.connect_clicked(on!(|page, _| page.toggle_pause()));
        self.play_btn.connect_clicked(on!(|page, _| page.play_all()));
        copy.connect_clicked(on!(|page, copy| {
            if let Some(item) = page.shown() {
                page.app.copy(&std::fs::read_to_string(&item.path).unwrap_or_default());
                d::flash(copy, "Copied", "Copy all", Some("copy"));
            }
        }));
        open.connect_clicked(on!(|page, _| drop(page.shown().map(|item| open_uri(&item.path)))));
        delete.connect_clicked(on!(|page, _| page.delete()));

        // the pointer over the text: the paragraph it's on has its play button
        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion(on!(|page, _, x, y| page.pointer_moved(x, y)));
        // (GTK 4 says it has left only when it's off the text view: not when it's onto a paragraph's own button)
        motion.connect_leave(on!(|page, _| page.pointer_left()));
        self.text.view.add_controller(motion);
        // a right-click: what it's on, for its menu (before the text view opens it)
        let right = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).propagation_phase(gtk::PropagationPhase::Capture).build();
        right.connect_pressed(on!(|page, _, _, x, y| page.right_pressed(x, y)));
        self.text.view.add_controller(right);
        for (_, action, keep) in TRIMS {
            let Some(chosen) = self.trims.lookup_action(action).and_downcast::<gio::SimpleAction>() else { continue };
            let me = Rc::downgrade(self);
            chosen.connect_activate(move |_, _| {
                // (once the menu has closed)
                let me = me.clone();
                glib::idle_add_local_once(move || {
                    if let Some((page, i)) = me.upgrade().and_then(|page| Some((page.clone(), page.clicked.get()?))) {
                        page.trim(i, keep);
                    }
                });
            });
        }

        // following the end (see `following`)
        let adj = self.scroll.vadjustment();
        adj.connect_value_changed(on!(|page, _| page.scrolled()));
        adj.connect_changed(on!(|page, _| page.follow()));
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        wheel.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = Rc::downgrade(self);
        wheel.connect_scroll(move |_, _, dy| {
            if let Some(page) = me.upgrade().filter(|_| dy < 0.0) {
                page.following.set(false); // (up)
            }
            glib::Propagation::Proceed
        });
        self.text.view.add_controller(wheel);
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let me = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, _| {
            let up = key.name().is_some_and(|name| ["Up", "Page_Up", "Home", "KP_Up", "KP_Page_Up", "KP_Home"].contains(&name.as_str()));
            if let Some(page) = me.upgrade().filter(|_| up) {
                page.following.set(false);
            }
            glib::Propagation::Proceed
        });
        self.text.view.add_controller(keys);
        if let Some(bar) = self.scroll_bar() {
            let me = Rc::downgrade(self);
            bar.connect_change_value(move |bar, _, value| {
                if let Some(page) = me.upgrade() {
                    let adj = bar.adjustment();
                    page.following.set(value >= adj.upper() - adj.page_size() - 20.0);
                }
                glib::Propagation::Proceed
            });
        }

        // the dividers
        let me = Rc::downgrade(self);
        // (placed with the first frame after it's shown. Not asked every frame until then: a page built and not
        // yet shown kept the window drawing frames without end)
        self.inner.connect_map(move |inner| {
            let me = me.clone();
            inner.add_tick_callback(move |inner, _| match me.upgrade() {
                Some(page) if inner.width() > 0 => {
                    page.place_rail(inner.width());
                    glib::ControlFlow::Break
                }
                Some(_) if inner.is_mapped() => glib::ControlFlow::Continue,
                _ => glib::ControlFlow::Break,
            });
        });
        for paned in [&self.outer, &self.inner] {
            paned.connect_position_notify(on!(|page, _| page.dragged()));
        }

        // (the recording's clock: it runs whether or not anything's heard)
        let me = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_secs(1), move || match me.upgrade() {
            Some(page) if page.tick() => glib::ControlFlow::Continue,
            _ => glib::ControlFlow::Break,
        });
    }

    /// The part of the text's scroll bar that's dragged (in GTK 4 the scroll bar holds it).
    fn scroll_bar(&self) -> Option<gtk::Range> {
        self.scroll.vscrollbar().first_child().and_downcast::<gtk::Range>()
    }

    /// The first time there's room: the rail as wide as it was left (after that, the window growing or
    /// shrinking leaves it be, as the transcript takes up the difference).
    fn place_rail(&self, room: i32) {
        self.inner.set_position((room - self.panes.get().1).max(0));
        self.placed.set(true);
    }

    /// Remember how wide the list and the rail were left (once dragging stops).
    fn dragged(&self) {
        if !self.placed.get() || self.inner.width() <= 0 || !self.rail.widget.is_visible() {
            return;
        }
        let panes = (self.outer.position(), self.inner.width() - self.inner.position());
        if panes == self.panes.get() {
            return;
        }
        self.panes.set(panes);
        if let Some(saving) = self.saving.take() {
            saving.remove();
        }
        let me = self.me.clone();
        let later = glib::timeout_add_local_once(Duration::from_millis(500), move || {
            if let Some(page) = me.upgrade() {
                page.saving.take();
                let (list, rail) = page.panes.get();
                page.app.update_settings(json!({"transcript_panes": [list, rail]}));
            }
        });
        self.saving.replace(Some(later));
    }

    fn closed(&self) -> bool {
        self.hub.upgrade().is_none_or(|hub| hub.closed())
    }

    fn shown(&self) -> Option<Rc<Item>> {
        self.shown.borrow().clone()
    }

    /// The call being recorded, if the transcript shown is its.
    fn live(&self) -> Option<std::sync::Arc<dictate_core::session::Session>> {
        self.app.session().filter(|_| self.shown().is_some_and(|item| item.recording))
    }

    /// Every second: the clock of the transcript being recorded, if it's shown (the rest changes only as
    /// something's heard: a quiet stretch, or a microphone switched off, mustn't stop the clock). False once the
    /// window's closed.
    fn tick(&self) -> bool {
        if self.closed() {
            return false;
        }
        if let Some(session) = self.live() {
            d::status_pill_set(&self.status, &transcripts::clock(session.now()), session.paused());
        }
        true
    }

    /// The one being recorded first, then the saved transcripts, newest first.
    fn items(&self) -> Vec<Rc<Item>> {
        let session = self.app.session();
        let recorded = session.as_ref().map(|session| session.path.clone());
        let saved = self.app.folders.saved().into_iter().filter(|saved| Some(&saved.path) != recorded.as_ref());
        let mut items: Vec<Rc<Item>> = saved.map(Item::saved).collect();
        if let Some(session) = session {
            let (path, started) = (session.path.clone(), session.started);
            items.insert(0, Rc::new(Item { path, started, recording: true, length: String::new(), paragraphs: Vec::new(), changed: None }));
        }
        items
    }

    fn row(&self, item: &Rc<Item>) -> (gtk::ListBoxRow, Row) {
        let inside = gtk::Box::new(gtk::Orientation::Vertical, 2);
        inside.set_margin_top(8);
        inside.set_margin_bottom(8);
        inside.set_margin_start(10);
        inside.set_margin_end(10);
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let when = d::text(&item.started.format("%a %d %b · %H:%M").to_string(), "strong");
        when.set_hexpand(true);
        top.append(&when);
        let length = d::text("", "caption");
        top.append(&length);
        inside.append(&top);
        let start = d::text_with("", "small", d::Text { ellipsize: true, max_chars: 30, ..Default::default() });
        inside.append(&start);
        let widget = gtk::ListBoxRow::new();
        widget.set_child(Some(&inside));
        let row = Row { item: item.clone(), length, start };
        self.describe(&row);
        (widget, row)
    }

    /// Fill in a row's length and first words (the recording's change as it's heard).
    fn describe(&self, row: &Row) {
        match self.app.session().filter(|_| row.item.recording) {
            Some(session) => {
                row.length.set_text(if session.paused() { "Paused" } else { "Recording now" });
                let start = first_words(&session.paragraphs());
                row.start.set_text(if start.is_empty() { "Nothing heard yet." } else { &start });
            }
            None => {
                row.length.set_text(&row.item.length);
                let start = first_words(&row.item.paragraphs);
                row.start.set_text(if start.is_empty() { "Nothing was heard." } else { &start });
            }
        }
    }

    /// Something changed: a recording started, grew, paused or stopped, or a transcript was deleted.
    /// The list is only rebuilt if which transcripts there are has changed, so reading one isn't disturbed.
    fn refresh(&self) {
        if self.closed() {
            return;
        }
        let items = self.items();
        let paths: Vec<(PathBuf, bool)> = items.iter().map(|item| (item.path.clone(), item.recording)).collect();
        if self.paths.borrow().as_ref() != Some(&paths) {
            self.paths.replace(Some(paths));
            let recorded = self.app.session().map(|session| session.path.clone());
            let new = recorded.filter(|path| self.seen.borrow().as_ref() != Some(path));
            let select = match new {
                Some(path) => {
                    self.seen.replace(Some(path.clone())); // a new recording: select it, to watch it
                    Some(path)
                }
                None => self.shown().map(|item| item.path.clone()),
            };
            return self.rebuild(items, select.as_deref());
        }
        for row in self.rows.borrow().iter().filter(|row| row.item.recording) {
            self.describe(row);
        }
        let Some(shown) = self.shown() else { return };
        if shown.recording {
            self.show(shown);
        } else if let Some(again) = transcripts::read(&shown.path).filter(|again| shown.changed.is_some_and(|changed| changed != again.changed)) {
            self.show(Item::saved(again)); // e.g. its last topics, just found
        }
    }

    /// Select the one being recorded (it's always first).
    fn show_recording(&self) {
        let recording = self.rows.borrow().first().is_some_and(|row| row.item.recording);
        if let Some(first) = self.list.row_at_index(0).filter(|_| recording) {
            self.list.select_row(Some(&first));
        }
    }

    fn rebuild(&self, items: Vec<Rc<Item>>, select: Option<&Path>) {
        self.rows.borrow_mut().clear(); // (first: a row that goes says nothing is selected, which is no transcript to show)
        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        let mut rows = Vec::new();
        for item in &items {
            let (widget, row) = self.row(item);
            self.list.append(&widget);
            rows.push(row);
        }
        self.rows.replace(rows);
        if items.is_empty() {
            self.shown.replace(None);
            self.content.set_visible_child_name("empty");
            self.rail.widget.set_visible(false);
            return;
        }
        self.content.set_visible_child_name("transcript");
        self.rail.widget.set_visible(true);
        let at = items.iter().position(|item| Some(item.path.as_path()) == select).unwrap_or(0);
        self.list.select_row(self.list.row_at_index(at as i32).as_ref());
    }

    /// Select the transcript at path, if it's listed.
    fn select(&self, path: &Path) {
        let at = self.rows.borrow().iter().position(|row| row.item.path == path);
        if let Some(row) = at.and_then(|at| self.list.row_at_index(at as i32)) {
            self.list.select_row(Some(&row));
        }
    }

    fn show(&self, mut item: Rc<Item>) {
        let session = self.app.session().filter(|_| item.recording);
        if item.recording && session.is_none() {
            // stopped since: show it as saved
            item = transcripts::read(&item.path).map(Item::saved).unwrap_or(item);
        }
        let before = self.shown();
        if !before.as_ref().is_some_and(|before| Rc::ptr_eq(before, &item)) {
            self.following.set(session.is_some()); // (one being recorded is shown at its end; a saved one, from the start)
        }
        if let Some(before) = before.filter(|before| before.path != item.path) {
            if self.app.playback.playing(&before.path).is_some() {
                self.app.playback.stop(); // (another transcript: playing one that isn't shown can't be stopped)
            }
            self.hovered.set(None);
        }
        self.shown.replace(Some(item.clone()));
        self.heading.set_text(&item.started.format("%A %-d %B, %H:%M").to_string());
        self.saved_actions.set_visible(session.is_none());
        self.live_actions.set_visible(session.is_some());
        self.status.set_visible(session.is_some());
        let playable = session.is_none() && !transcripts::recordings(&item.path).is_empty();
        self.play_btn.set_visible(playable);
        let heard = !item.paragraphs.is_empty();
        match &session {
            Some(session) => {
                let paused = session.paused();
                self.pause_btn.set_tooltip_text(Some(if paused { "Resume" } else { "Pause" }));
                drop(icon_of(&self.pause_btn).map(|icon| icon.set_icon(if paused { "record" } else { "pause" })));
                d::status_pill_set(&self.status, &transcripts::clock(session.now()), paused);
                self.status.set_tooltip_text(Some(if paused { "Paused" } else { "Recording" }));
                self.meta.set_text(if paused { "Nothing is being added" } else { LISTENING });
                self.offsets.borrow_mut().clear(); // (not played back while it's recorded)
                let (found, marks, people) = session.topic_view();
                let (paragraphs, previews) = (session.paragraphs(), session.previews());
                let marks: HashMap<usize, usize> = marks.into_iter().collect();
                let firsts = self.text.show(&paragraphs, &previews, Some(&found), &marks, None);
                self.firsts.replace(firsts);
                if paragraphs.is_empty() && previews.is_empty() {
                    self.text.say("Nothing heard yet.");
                }
                let on_cpu = self.app.ports.gpu.mode().as_deref() == Some("cpu");
                let warning = rail::small_model(true, on_cpu, false, || self.app.ports.gpu.present());
                self.rail.show_topics(&item.path, Some(&found), &people, true, heard, warning);
                let summary = session.summary();
                self.rail.show_summary(&self.app, &item.path, &summary.text, summary.is_final, true, heard);
                // without the voice model, a recording's voices are all "Them"
                self.show_people(if session.voices { transcripts::labels(&paragraphs) } else { Vec::new() });
            }
            None => {
                self.meta.set_text(&item.length);
                let found = transcripts::read_topics(&item.path).map(|data| Topics::from_data(&data));
                let marks = found.as_ref().map(marks_of).unwrap_or_default();
                let lines: Vec<Line> = transcripts::numbered(&item.paragraphs).iter().map(|(place, who, text)| Line::new(*place, who, text)).collect();
                let people = found.as_ref().map(|found| found.people(&lines)).unwrap_or_default();
                let offsets = if playable { item.offsets() } else { Vec::new() };
                self.offsets.replace(offsets);
                let control = |i: usize| self.paragraph_control(i);
                let control: Option<&dyn Fn(usize) -> gtk::Widget> = if playable { Some(&control) } else { None };
                let firsts = self.text.show(&item.paragraphs, &[], found.as_ref(), &marks, control);
                self.firsts.replace(firsts);
                if !heard {
                    self.text.say("Nothing was heard.");
                }
                let small = found.as_ref().is_some_and(|found| found.small && !found.topics.is_empty());
                let warning = rail::small_model(false, false, small, || self.app.ports.gpu.present());
                self.rail.show_topics(&item.path, found.as_ref(), &people, false, heard, warning);
                let summary = transcripts::read_summary(&item.path).unwrap_or(Value::Null);
                let (words, is_final) = (summary["text"].as_str().unwrap_or_default(), summary["final"].as_bool().unwrap_or(false));
                self.rail.show_summary(&self.app, &item.path, words, is_final, false, heard);
                self.show_people(transcripts::labels(&item.paragraphs));
            }
        }
        self.drawn.replace(None);
        self.draw_playback();
    }

    // --- playing it back ---
    // Everything is drawn from the app's playback (what's playing, and where it's got to), never kept here too:
    // the Play button above (Stop while any of this transcript plays), and before each paragraph's time a play
    // button, shown while it's hovered, and while it's the paragraph being played (highlighted, its button
    // Stop): as the whole call plays, that moves on from paragraph to paragraph.
    /// Paragraph i's play button (the text puts it before its time, hidden until it's hovered: it keeps its
    /// room, so the text doesn't move).
    fn paragraph_control(&self, i: usize) -> gtk::Widget {
        let button = d::classes(gtk::Button::new(), &["btn", "icon", "inline"]);
        button.set_tooltip_text(Some(PARAGRAPH));
        button.set_child(Some(&d::Icon::new("play", 12)));
        button.set_cursor_from_name(Some("pointer")); // (a hand over it; over the text, it's selectable)
        let me = self.me.clone();
        button.connect_clicked(move |_| drop(me.upgrade().map(|page| page.play_paragraph(i))));
        let over = gtk::EventControllerMotion::new();
        let me = self.me.clone();
        over.connect_enter(move |_, _, _| drop(me.upgrade().map(|page| page.hover(Some(i)))));
        button.add_controller(over);
        self.controls.borrow_mut().insert(i, button.clone());
        button.upcast()
    }

    fn play_all(&self) {
        let Some(item) = self.shown() else { return };
        if self.app.playback.playing(&item.path).is_some() {
            self.app.playback.stop();
        } else {
            self.app.playback.play_transcript(&item.path, 0.0, None);
        }
    }

    /// Play paragraph i, from its time to the next paragraph's; or, if it's the one playing, stop.
    fn play_paragraph(&self, i: usize) {
        if Some(i) == self.playing_paragraph() {
            return self.app.playback.stop();
        }
        let (start, end) = {
            let offsets = self.offsets.borrow();
            let Some(start) = offsets.get(i) else { return };
            (*start as f64, paragraph_end(&offsets, i))
        };
        if let Some(item) = self.shown() {
            self.app.playback.play_transcript(&item.path, start, end);
        }
    }

    /// The paragraph being played (of the transcript shown), or None.
    fn playing_paragraph(&self) -> Option<usize> {
        let offsets = self.offsets.borrow();
        let now = self.shown().filter(|_| !offsets.is_empty()).and_then(|item| self.app.playback.playing(&item.path))?;
        Some(paragraph_playing(&offsets, now.at(), now.end))
    }

    /// The paragraph at (x, y) in the text view, or None (only those played back from, unless any_saved: those
    /// of a saved transcript, its recordings kept or not).
    fn paragraph_at(&self, x: f64, y: f64, any_saved: bool) -> Option<usize> {
        let saved = self.shown().filter(|item| any_saved && !item.recording);
        let playable = self.offsets.borrow().len();
        if playable == 0 && saved.is_none() {
            return None;
        }
        let view = &self.text.view;
        let (bx, by) = view.window_to_buffer_coords(gtk::TextWindowType::Widget, x as i32, y as i32);
        let at = view.iter_at_location(bx, by)?;
        self.text.paragraph_of(at.offset(), saved.map_or(playable, |item| item.paragraphs.len()))
    }

    fn pointer_moved(&self, x: f64, y: f64) {
        self.hover(self.paragraph_at(x, y, false));
    }

    fn pointer_left(&self) {
        self.hover(None);
    }

    fn hover(&self, i: Option<usize>) {
        if self.hovered.replace(i) != i {
            self.draw_playback();
        }
    }

    /// Draw what's playing: the Play button above, and the paragraph being played.
    fn draw_playback(&self) {
        let Some(item) = self.shown().filter(|_| !self.closed()) else { return };
        let playing = self.app.playback.playing(&item.path).is_some();
        let (current, hovered, playable) = (self.playing_paragraph(), self.hovered.get(), self.offsets.borrow().len());
        let drawn: Drawn = (item.path.clone(), playing, current, hovered, playable);
        if self.drawn.borrow().as_ref() == Some(&drawn) {
            return;
        }
        self.drawn.replace(Some(drawn));
        drop(icon_of(&self.play_btn).map(|icon| icon.set_icon(if playing { "stop" } else { "play" })));
        self.play_btn.set_tooltip_text(Some(if playing { "Stop" } else { "Play" }));
        let controls: Vec<(usize, gtk::Button)> = self.controls.borrow().iter().filter(|(i, _)| **i < playable).map(|(i, button)| (*i, button.clone())).collect();
        for (i, button) in controls {
            button.set_child_visible(Some(i) == current || Some(i) == hovered);
            drop(icon_of(&button).map(|icon| icon.set_icon(if Some(i) == current { "stop" } else { "play" })));
            button.set_tooltip_text(Some(if Some(i) == current { "Stop" } else { PARAGRAPH }));
        }
        let buf = self.text.view.buffer();
        let Some(tag) = buf.tag_table().lookup(text::PLAYING) else { return };
        buf.remove_tag(&tag, &buf.start_iter(), &buf.end_iter());
        if let Some((begins, ends)) = current.and_then(|current| self.text.paragraph(current)) {
            tag.set_priority(buf.tag_table().size() - 1); // (over its topic's tint)
            buf.apply_tag(&tag, &begins, &ends);
        }
    }

    // --- deleting part of it ---
    /// A right-click at (x, y) in the text: what the text's menu is to offer for what it's on. For a saved
    /// transcript's paragraph, also Delete from here to the end, and Delete everything before here.
    fn right_pressed(&self, x: f64, y: f64) {
        let on = self.paragraph_at(x, y, true).filter(|_| self.shown().is_some_and(|item| !item.recording));
        self.clicked.set(on);
        for (_, action, keep) in TRIMS {
            let allowed = on.is_some_and(|i| keep == Keep::Before || i > 0); // (nothing's before the first)
            drop(self.trims.lookup_action(action).and_downcast::<gio::SimpleAction>().map(|action| action.set_enabled(allowed)));
        }
        self.text.view.set_extra_menu(on.map(|_| &self.menu));
    }

    /// What the text's menu offers beyond the text view's own, as it is now: (label, whether it can be chosen).
    fn menu_items(&self) -> Vec<(String, bool)> {
        if self.text.view.extra_menu().is_none() {
            return Vec::new();
        }
        TRIMS.iter().map(|(label, action, _)| (label.to_string(), self.trims.lookup_action(action).is_some_and(|action| action.is_enabled()))).collect()
    }

    /// Delete paragraph i to the end (Keep::Before), or everything before it (Keep::From), with its audio, once
    /// it's confirmed.
    fn trim(&self, i: usize, keep: Keep) {
        let Some(item) = self.shown().filter(|item| !item.recording && i < item.paragraphs.len()) else { return };
        let whole = keep == Keep::Before && i == 0;
        let me = self.me.clone();
        huds::confirm(&self.win, &trim_question(keep, i, &item.paragraphs[i].0), TRIM_DETAIL, "Delete", move |yes| {
            let Some(page) = me.upgrade().filter(|_| yes) else { return };
            if page.app.playback.playing(&item.path).is_some() {
                page.app.playback.stop();
            }
            let mut now = None;
            if whole {
                page.app.waiting.forget(&item.path);
                page.app.folders.delete(&item.path);
            } else {
                now = page.app.folders.trim(&item.path, i, keep).unwrap_or_else(|err| {
                    log!("transcripts: couldn't delete part of {}: {err}", item.path.display());
                    None
                });
                if let Some(now) = &now {
                    page.app.waiting.add_saved(now); // (its summary, written again)
                }
            }
            page.read_again();
            if !whole {
                page.select(now.as_deref().unwrap_or(&item.path));
            }
        });
    }

    /// What's listed and shown, read again from its files.
    fn read_again(&self) {
        self.shown.replace(None);
        self.paths.replace(None);
        self.refresh();
    }

    fn waiting_changed_(&self) {
        // The saved transcript shown may have started or stopped waiting for its final pass (waiting.rs).
        let Some(item) = self.shown().filter(|item| !item.recording && !self.closed()) else { return };
        let summary = transcripts::read_summary(&item.path).unwrap_or(Value::Null);
        let (words, is_final) = (summary["text"].as_str().unwrap_or_default(), summary["final"].as_bool().unwrap_or(false));
        self.rail.show_summary(&self.app, &item.path, words, is_final, false, !item.paragraphs.is_empty());
    }

    /// Scroll the transcript to where topic i is first talked about.
    fn go_to_topic(&self, i: usize) {
        let mark = self.firsts.borrow().get(&i).cloned();
        if let Some(mark) = mark.filter(|mark| !mark.is_deleted()) {
            self.following.set(false);
            self.text.view.scroll_to_mark(&mark, 0.0, true, 0.0, 0.1);
        }
    }

    /// A button per voice in the transcript shown, to name it.
    fn show_people(&self, labels: Vec<String>) {
        if self.people_shown.borrow().as_ref() == Some(&labels) {
            return;
        }
        while let Some(child) = self.people.child_at_index(0) {
            self.people.remove(&child);
        }
        let speakers = d::text("Speakers", "caption");
        speakers.set_margin_end(4);
        self.people.append(&speakers);
        for label in &labels {
            let (me, who) = (self.me.clone(), label.clone());
            let with = d::Btn { small: true, tooltip: Some(&format!("Rename {label}")), ..Default::default() };
            self.people.append(&d::button_with(label, d::Kind::Secondary, with, move || drop(me.upgrade().map(|page| page.rename(&who)))));
        }
        let mut child = self.people.first_child();
        while let Some(holder) = child {
            holder.set_focusable(false); // (the buttons take the keyboard, not what the flow box wraps them in)
            child = holder.next_sibling();
        }
        self.people.set_visible(!labels.is_empty());
        self.people_shown.replace(Some(labels));
    }

    fn rename(&self, label: &str) {
        let Some(item) = self.shown() else { return };
        let live = self.live().is_some();
        let remembers = remembered::remembering(&self.app.data) && (live || transcripts::voiceprints(&item.path).exists());
        let (me, label_) = (self.me.clone(), label.to_string());
        huds::ask_name(&self.win, label, remembers, move |name| {
            let (Some(page), Some(name)) = (me.upgrade(), name.filter(|name| !name.is_empty())) else { return };
            if let Some(session) = page.app.session().filter(|_| live) {
                let _ = session.rename(&label_, &name); // (it remembers the voice, and says it changed: that shows it)
                return;
            }
            match transcripts::rename(&item.path, &label_, &name) {
                Ok(Some((name, print))) => {
                    remembered::remember(&page.app.data, &name, &print, &Local::now().format("%Y-%m-%dT%H:%M:%S").to_string())
                }
                Ok(None) => {}
                Err(err) => log!("transcripts: couldn't rename {label_} in {}: {err}", item.path.display()),
            }
            page.read_again();
            page.select(&item.path);
        });
    }

    // --- following the end ---
    fn at_end(&self) -> bool {
        let adj = self.scroll.vadjustment();
        adj.value() >= adj.upper() - adj.page_size() - 20.0
    }

    fn scrolled(&self) {
        if self.moving.get() {
            return;
        }
        if self.at_end() {
            self.following.set(true);
        } else {
            self.follow(); // moved, not by you (you scrolling up stops it following first): back to the end
        }
    }

    /// Keep it at the end, if it's following (the text has grown, or the window's changed size).
    fn follow(&self) {
        let adj = self.scroll.vadjustment();
        let end = adj.upper() - adj.page_size();
        if self.following.get() && adj.value() != end {
            self.moving.set(true);
            adj.set_value(end);
            self.moving.set(false);
        }
    }

    fn toggle_pause(&self) {
        if let Some(session) = self.app.session() {
            session.pause(!session.paused());
        }
    }

    fn delete(&self) {
        let Some(item) = self.shown() else { return };
        let question = format!("Delete the transcript from {}?", item.started.format("%a %d %b, %H:%M"));
        let me = self.me.clone();
        huds::confirm(&self.win, &question, "Its recordings are deleted too. This can't be undone.", "Delete", move |yes| {
            let Some(page) = me.upgrade().filter(|_| yes) else { return };
            if page.app.playback.playing(&item.path).is_some() {
                page.app.playback.stop();
            }
            page.app.waiting.forget(&item.path); // (its final pass, if it's still to do)
            page.app.folders.delete(&item.path);
            page.shown.replace(None);
            page.refresh();
        });
    }
}

impl Page for Transcripts {
    fn widget(&self) -> gtk::Widget {
        self.widget.clone().upcast()
    }

    fn shown(&self, args: &Args) {
        self.refresh();
        if args.recording {
            self.show_recording();
        }
    }

    fn changed(&self) {
        self.refresh();
    }

    fn waiting_changed(&self) {
        self.waiting_changed_();
    }

    fn playback_changed(&self) {
        self.draw_playback();
    }
}

// --- for the behaviour tests (the harness): what a pointer does to the big text box, which GTK 4 can't be made
// to believe happened. Each goes through what a real pointer's events do, on the page built last. ---

fn last() -> Option<Rc<Transcripts>> {
    LAST.with(|last| last.borrow().upgrade())
}

fn settle(times: usize) {
    for _ in 0..times {
        crate::harness::widgets::pump();
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Where words start in the text view: (x, y) in it, a little inside the first character.
fn at_text(view: &gtk::TextView, words: &str) -> Option<(f64, f64)> {
    let (found, _) = view.buffer().start_iter().forward_search(words, gtk::TextSearchFlags::empty(), None)?;
    let place = view.iter_location(&found);
    let (x, y) = view.buffer_to_window_coords(gtk::TextWindowType::Widget, place.x(), place.y());
    Some((f64::from(x + 2), f64::from(y + place.height() / 2)))
}

/// As moving the pointer over the first occurrence of words in the big text box (None: off it).
pub fn test_hover_text(words: Option<&str>) {
    let Some(page) = last() else { return };
    match words {
        Some(words) => drop(at_text(&page.text.view, words).map(|(x, y)| page.pointer_moved(x, y))),
        None => page.pointer_left(),
    }
    settle(10); // (its button is shown at the next layout: under load, a few frames later)
}

/// As right-clicking on words in the big text box: the items its menu adds, (label, whether it can be chosen).
/// They stay as they are for test_choose_from_menu.
pub fn test_right_click_text(words: &str) -> Vec<(String, bool)> {
    let Some(page) = last() else { return Vec::new() };
    let Some((x, y)) = at_text(&page.text.view, words) else { return Vec::new() };
    page.right_pressed(x, y);
    page.menu_items()
}

/// Choose the item labelled label from the menu opened last.
pub fn test_choose_from_menu(label: &str) {
    let Some(page) = last() else { return };
    let offered = page.menu_items().iter().any(|(offered, enabled)| offered == label && *enabled);
    if let Some((_, action, _)) = TRIMS.iter().find(|(known, _, _)| *known == label && offered) {
        gio::prelude::ActionGroupExt::activate_action(&page.trims, action, None);
    }
}

/// The stretches of the big text box highlighted as being played.
pub fn test_highlighted() -> Vec<String> {
    let Some(page) = last() else { return Vec::new() };
    let buf = page.text.view.buffer();
    let Some(tag) = buf.tag_table().lookup(text::PLAYING) else { return Vec::new() };
    let (mut at, mut out) = (buf.start_iter(), Vec::new());
    loop {
        if at.starts_tag(Some(&tag)) {
            let mut end = at;
            end.forward_to_tag_toggle(Some(&tag));
            out.push(buf.text(&at, &end, false).replace('\u{fffc}', "").replace('\t', " ").trim().to_string());
        }
        if !at.forward_to_tag_toggle(Some(&tag)) {
            return out;
        }
    }
}

/// Where the big text box is scrolled to: {"value", "upper", "page"} in pixels, and "top": where in the text
/// the top of what's shown is (in characters). to: "top", "end" or a number of pixels first; by_user: as
/// dragging its scroll bar there would (else as the text view moving itself, or a wheel's scrolling gliding
/// on, would).
pub fn test_scroll(to: Option<Value>, by_user: bool) -> Value {
    let Some(page) = last() else { return Value::Null };
    let adj = page.scroll.vadjustment();
    let target = match &to {
        Some(Value::String(place)) if place == "top" => Some(0.0),
        Some(Value::String(place)) if place == "end" => Some(adj.upper() - adj.page_size()),
        Some(pixels) => pixels.as_f64().filter(|pixels| *pixels != 0.0),
        None => None,
    };
    if let Some(target) = target {
        match page.scroll_bar().filter(|_| by_user) {
            Some(bar) => drop(bar.emit_by_name::<bool>("change-value", &[&gtk::ScrollType::Jump, &target])),
            None => adj.set_value(target),
        }
        for _ in 0..200 {
            // till it's there (a jump glides there), and a moment more to settle
            settle(1);
            if (adj.value() - target).abs() < 1.0 {
                break;
            }
        }
        settle(10);
    }
    let view = &page.text.view;
    let seen = view.visible_rect();
    let top = view.iter_at_location(seen.x(), seen.y()).map_or(0, |at| at.offset());
    json!({"value": adj.value(), "upper": adj.upper(), "page": adj.page_size(), "top": top})
}

/// Where the split panes' dividers are: [{"x", "y", "height", "position"}] on screen, left to right.
pub fn test_panes() -> Vec<Value> {
    let Some(page) = last() else { return Vec::new() };
    let (mut ox, mut oy) = crate::xwin::position(&page.win).unwrap_or((0, 0));
    // (the window's own corner is inside its X11 window by the room GTK leaves around it for its shadow)
    let (shadow_x, shadow_y) = gtk::prelude::NativeExt::surface_transform(&page.win);
    (ox, oy) = (ox + shadow_x as i32, oy + shadow_y as i32);
    let mut out = Vec::new();
    for paned in [&page.outer, &page.inner] {
        let Some(corner) = paned.compute_point(&page.win, &gtk::graphene::Point::new(0.0, 0.0)).filter(|_| paned.is_mapped()) else { continue };
        let x = ox + corner.x() as i32 + paned.position();
        out.push((x, json!({"x": x, "y": oy + corner.y() as i32, "height": paned.height(), "position": paned.position()})));
    }
    out.sort_by_key(|(x, _)| *x);
    out.into_iter().map(|(_, pane)| pane).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn said(lines: &[&str]) -> Vec<Paragraph> {
        lines.iter().map(|text| ("10:00:00".to_string(), "Me".to_string(), text.to_string())).collect()
    }

    #[test]
    fn a_transcript_is_listed_by_how_it_starts() {
        assert_eq!(first_words(&said(&["Shall we start with the roadmap?", "Yes, the roadmap first."])), "Shall we start with the roadmap? Yes, the roadmap first.");
        assert_eq!(first_words(&[]), "");
        assert_eq!(first_words(&said(&[&"é".repeat(300)])).chars().count(), 200);
    }

    #[test]
    fn the_paragraph_being_played_is_the_last_that_started_before_where_it_has_got_to() {
        let offsets = [0, 3, 6];
        assert_eq!(paragraph_playing(&offsets, 0.0, None), 0);
        assert_eq!(paragraph_playing(&offsets, 2.9, None), 0);
        assert_eq!(paragraph_playing(&offsets, 3.0, None), 1);
        assert_eq!(paragraph_playing(&offsets, 9.0, None), 2);
    }

    #[test]
    fn a_paragraph_played_to_its_end_is_still_the_one_being_played_not_the_next() {
        assert_eq!(paragraph_playing(&[0, 3, 6], 3.0, Some(3.0)), 0);
        assert_eq!(paragraph_playing(&[0, 3, 6], 6.0, Some(6.0)), 1);
    }

    #[test]
    fn before_the_first_paragraphs_time_the_first_is_the_one_being_played() {
        assert_eq!(paragraph_playing(&[5, 9], 0.0, None), 0);
    }

    #[test]
    fn of_paragraphs_at_the_same_second_the_later_is_the_one_being_played() {
        assert_eq!(paragraph_playing(&[0, 3, 3], 3.5, None), 2);
    }

    #[test]
    fn a_paragraph_plays_until_the_next_ones_time_and_the_last_to_the_end() {
        assert_eq!(paragraph_end(&[0, 3, 6], 1), Some(6.0));
        assert_eq!(paragraph_end(&[0, 3, 6], 2), None);
        assert_eq!(paragraph_end(&[0, 3, 3, 8], 1), Some(8.0)); // (not the one at the same second)
    }

    #[test]
    fn deleting_part_asks_what_exactly() {
        assert_eq!(trim_question(Keep::Before, 2, "10:00:06"), "Delete everything from 10:00:06 to the end?");
        assert_eq!(trim_question(Keep::From, 2, "10:00:06"), "Delete everything before 10:00:06?");
        assert_eq!(trim_question(Keep::Before, 0, "10:00:00"), "Delete the whole transcript?");
    }

    #[test]
    fn a_saved_transcripts_paragraphs_are_on_their_topics_by_their_place() {
        let found = Topics::from_data(&json!({"topics": [{"title": "The budget"}, {"title": "Hiring"}], "of": [[0, 0], [2, 1]]}));
        assert_eq!(marks_of(&found), HashMap::from([(0, 0), (2, 1)]));
    }
}
