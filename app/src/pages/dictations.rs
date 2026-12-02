//! The Dictations page: every dictation, newest first, grouped by day, with what each step (cleanup, a
//! refinement) changed, and its recording to play back.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::SystemTime;

use chrono::{Datelike, Local, NaiveDate, NaiveDateTime};
use dictate_core::{history, log};
use gtk::prelude::*;
use gtk::{cairo, gdk, glib};
use serde_json::Value;

use crate::app::App;
use crate::design as d;
use crate::hub::{Args, Hub, Page};
use crate::huds;

const EMPTY: &str = "Nothing dictated yet";
const FIRST: usize = 40; // rows shown at once,
const BATCH: usize = 40; // then a batch more each time the list is scrolled to within NEAR of its end
const NEAR: f64 = 1200.0; // px

/// The day a dictation was made, as its group's heading says it.
fn day(when: NaiveDateTime, today: NaiveDate) -> String {
    if when.date() == today {
        "Today".into()
    } else if Some(when.date()) == today.pred_opt() {
        "Yesterday".into()
    } else if when.year() == today.year() {
        when.format("%a %-d %b").to_string()
    } else {
        when.format("%a %-d %b %Y").to_string()
    }
}

/// An entry of dictations.jsonl, as much of it as the page shows.
#[derive(Clone, Debug, PartialEq)]
struct Entry {
    when: NaiveDateTime,
    text: String,
    app: Option<String>,
    raw: Option<String>,        // what was heard, where it isn't the text
    cleaned: Option<String>,    // after cleanup, before the refinement
    cleanup: bool,
    refinement: Option<String>, // the refinement applied after cleanup, by name
    audio: Option<String>,      // its recording's name in audio/
}

/// As Python counts a value true.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(yes) => *yes,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(items) => !items.is_empty(),
    }
}

/// When an entry says it was dictated ("2026-10-19T09:00:00"; also without seconds, or only the day).
fn moment(t: &str) -> Option<NaiveDateTime> {
    let plain = t.replace(' ', "T");
    plain
        .parse()
        .ok()
        .or_else(|| NaiveDateTime::parse_from_str(&plain, "%Y-%m-%dT%H:%M").ok())
        .or_else(|| plain.parse::<NaiveDate>().ok()?.and_hms_opt(0, 0, 0))
}

/// The entry that's this line of the file; None if it isn't one (it's left out of the list).
fn entry(line: &str) -> Option<Entry> {
    let it: Value = serde_json::from_str(line).ok()?;
    let it = it.as_object()?;
    let words = |key: &str| it.get(key).and_then(Value::as_str).map(String::from);
    Some(Entry {
        when: moment(it.get("t")?.as_str()?)?,
        text: words("text")?,
        app: words("app").filter(|app| !app.is_empty()),
        raw: words("raw"),
        cleaned: words("cleaned"),
        cleanup: truthy(it.get("cleanup")?),
        refinement: it.get("refinement").map(|name| name.as_str().map_or_else(|| name.to_string(), String::from)),
        audio: words("audio").filter(|name| !name.is_empty()),
    })
}

/// What was done to an entry's text, e.g. ["Cleanup", "Slack"].
fn applied(it: &Entry) -> Vec<String> {
    let mut labels = vec![if it.cleanup { "Cleanup" } else { "Raw transcript" }.to_string()];
    labels.extend(it.refinement.clone());
    labels
}

/// What one step did to an entry's text.
#[derive(Clone, Debug, PartialEq)]
struct Step {
    label: String,
    title: String,
    before: String,
    after: String,
}

/// What each step of an entry did to its text, where it's known (an entry with a refinement keeps the
/// cleaned-up text in between since 22 Oct 2026).
fn steps(it: &Entry) -> Vec<Step> {
    let mut out: Vec<Step> = Vec::new();
    if it.cleanup && (it.cleaned.is_some() || it.refinement.is_none()) {
        let after = if it.refinement.is_some() { it.cleaned.clone().unwrap_or_default() } else { it.text.clone() };
        let before = it.raw.clone().unwrap_or_else(|| it.text.clone());
        out.push(Step { label: "Cleanup".into(), title: "What cleanup changed".into(), before, after });
    }
    if let (Some(name), Some(cleaned)) = (&it.refinement, &it.cleaned) {
        out.retain(|step| step.label != *name); // (a refinement called Cleanup: its own step is the one shown)
        out.push(Step { label: name.clone(), title: format!("What {name} changed"), before: cleaned.clone(), after: it.text.clone() });
    }
    out
}

/// What hovering a step's chip says.
fn chip_tooltip(label: &str) -> String {
    format!("See what {} changed", if label == "Cleanup" { "cleanup" } else { label })
}

/// An icon of the set as a picture, in a token's colour: for an entry's own icons, which take no widget.
fn drawn(icon: &str, colour: &str) -> Option<gdk::Texture> {
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 16, 16).ok()?;
    d::draw_icon(&cairo::Context::new(&surface).ok()?, icon, 0.0, 0.0, 16.0, &d::rgba(colour));
    crate::capsule::texture(surface)
}

/// One dictation in the list.
struct Row {
    line: String, // as it is in the file
    order: usize, // its place in the list: 0 is the newest
    text: String,
    day: String,
    audio: Option<PathBuf>,
    play: gtk::Button,   // Stop while it plays; shown only while its recording exists
    actions: gtk::Box,
    words: gtk::Box,
    chips: Vec<(String, gtk::Button)>,
    steps: Vec<Step>,
    step: RefCell<Option<String>>, // the step shown under it
    revealer: RefCell<Option<gtk::Revealer>>,
}

impl Row {
    /// Show Play only while the recording exists; returns whether it does.
    fn refresh_audio(&self) -> bool {
        let there = self.audio.as_ref().is_some_and(|audio| audio.exists());
        self.play.set_visible(there);
        there
    }
}

/// Every dictation, newest first, grouped by day; search; on hover: Play, Copy, Copy original, Delete.
pub struct Dictations {
    app: Rc<App>,
    hub: Weak<Hub>,
    me: Weak<Dictations>,
    widget: gtk::Box,
    search: gtk::Entry,
    list: gtk::ListBox,
    stack: gtk::Stack,
    rows: RefCell<HashMap<gtk::ListBoxRow, Rc<Row>>>,
    pending: RefCell<Vec<(usize, String)>>,  // the entries not shown yet, newest first, each with its place in the list
    scroll: gtk::ScrolledWindow,
    filling: Cell<bool>,                     // more rows are about to be added (asked once, not at every scroll)
    loads: Cell<u32>,                        // how many times it's been loaded (a batch of an earlier load isn't added)
    stamp: Cell<Option<Option<SystemTime>>>, // history::changed() when it was last loaded
}

pub fn new(app: &Rc<App>, hub: &Rc<Hub>) -> Rc<dyn Page> {
    Dictations::new(app, hub)
}

impl Dictations {
    fn new(app: &Rc<App>, hub: &Rc<Hub>) -> Rc<Dictations> {
        // (a gtk::Entry, which is what the tests fill in, with a search entry's icons)
        let search = gtk::Entry::builder().placeholder_text("Search").width_chars(12).max_width_chars(12).build();
        let list = d::classes(gtk::ListBox::new(), &["dictations"]);
        list.set_selection_mode(gtk::SelectionMode::None);
        let hint = "Hold Ctrl+Win, speak, and let go: what you said is pasted, and kept here.";
        let empty = d::empty_state("history", EMPTY, Some(hint));
        let inner = gtk::Box::new(gtk::Orientation::Vertical, 0);
        inner.set_margin_start(12);
        inner.set_margin_end(12);
        inner.set_margin_bottom(16);
        inner.append(&list);
        let stack = gtk::Stack::new();
        let scroll = d::scrolled(&inner, false);
        stack.add_named(&scroll, Some("list"));
        stack.add_named(&empty, Some("empty"));
        stack.set_vexpand(true);

        let page = Rc::new_cyclic(|me: &Weak<Dictations>| {
            let clearing = me.clone();
            let clear = d::button("Clear all…", d::Kind::Danger, move || drop(clearing.upgrade().map(|page| page.clear())));
            let widget = d::page_box();
            widget.append(&d::page_header("Dictations", &[search.upcast_ref(), clear.upcast_ref()], None, None));
            widget.append(&stack);
            Dictations {
                app: app.clone(),
                hub: Rc::downgrade(hub),
                me: me.clone(),
                widget,
                search,
                list,
                stack,
                rows: RefCell::new(HashMap::new()),
                pending: RefCell::new(Vec::new()),
                scroll,
                filling: Cell::new(false),
                loads: Cell::new(0),
                stamp: Cell::new(None),
            }
        });

        let matching = Rc::downgrade(&page);
        page.list.set_filter_func(move |row| {
            let Some(page) = matching.upgrade() else { return true };
            let wanted = page.search.text().to_lowercase();
            wanted.is_empty() || page.rows.borrow().get(row).is_some_and(|shown| shown.text.to_lowercase().contains(&wanted))
        });
        // (rows are added as they're wanted, not in order: a search brings older ones in before those between)
        let ordered = Rc::downgrade(&page);
        page.list.set_sort_func(move |a, b| {
            let Some(page) = ordered.upgrade() else { return gtk::Ordering::Equal };
            let rows = page.rows.borrow();
            rows.get(a).map(|row| row.order).cmp(&rows.get(b).map(|row| row.order)).into()
        });
        let adj = page.scroll.vadjustment();
        for scrolled in [true, false] {
            let wanting = Rc::downgrade(&page);
            let near_end = move |_: &gtk::Adjustment| drop(wanting.upgrade().map(|page| page.fill()));
            if scrolled { adj.connect_value_changed(near_end) } else { adj.connect_changed(near_end) };
        }
        let headed = Rc::downgrade(&page);
        page.list.set_header_func(move |row, before| {
            let Some(page) = headed.upgrade() else { return };
            let rows = page.rows.borrow();
            let day = |row: &gtk::ListBoxRow| rows.get(row).map(|shown| shown.day.clone());
            if before.is_none_or(|before| day(before) != day(row)) {
                row.set_header(Some(&d::group_header(&day(row).unwrap_or_default())));
            } else {
                row.set_header(gtk::Widget::NONE);
            }
        });
        let searched = Rc::downgrade(&page);
        page.search.connect_changed(move |search| {
            let clear = if search.text().is_empty() { None } else { drawn("close", "text-3") };
            search.set_icon_from_paintable(gtk::EntryIconPosition::Secondary, clear.as_ref());
            if let Some(page) = searched.upgrade() {
                page.list.invalidate_filter();
                page.list.invalidate_headers();
                page.fill(); // (those that match, of the ones not shown yet)
            }
        });
        page.search.connect_icon_release(|search, which| {
            if which == gtk::EntryIconPosition::Secondary {
                search.set_text("");
            }
        });
        page.search.set_icon_from_paintable(gtk::EntryIconPosition::Primary, drawn("search", "text-3").as_ref());
        let recoloured = page.search.downgrade();
        d::on_scheme(move || {
            let Some(search) = recoloured.upgrade() else { return };
            search.set_icon_from_paintable(gtk::EntryIconPosition::Primary, drawn("search", "text-3").as_ref());
            if !search.text().is_empty() {
                search.set_icon_from_paintable(gtk::EntryIconPosition::Secondary, drawn("close", "text-3").as_ref());
            }
        });
        page
    }

    fn closed(&self) -> bool {
        self.hub.upgrade().is_none_or(|hub| hub.closed())
    }

    fn row(&self, row: &gtk::ListBoxRow) -> Option<Rc<Row>> {
        self.rows.borrow().get(row).cloned()
    }

    /// Load it again if something's been dictated or deleted since.
    fn load_if_changed(&self) {
        if self.stamp.get() != Some(history::changed(&self.app.data)) {
            self.load();
        }
    }

    /// The newest entries at once; older ones as the list is scrolled towards them (fill). Never all of them:
    /// with a few thousand rows, every frame the window drew took half a second (it was frozen while resized).
    fn load(&self) {
        self.stamp.set(Some(history::changed(&self.app.data)));
        let old: Vec<gtk::ListBoxRow> = self.rows.borrow_mut().drain().map(|(row, _)| row).collect();
        for row in old {
            self.list.remove(&row);
        }
        let mut lines = history::lines(&self.app.data);
        lines.reverse();
        *self.pending.borrow_mut() = lines.into_iter().enumerate().collect();
        self.loads.set(self.loads.get() + 1);
        self.more(FIRST);
    }

    /// Add more rows if the list is within NEAR of its end (or doesn't fill its room yet), once things are idle;
    /// and again after that, until it isn't or there are no more.
    fn fill(&self) {
        let adj = self.scroll.vadjustment();
        let near_end = adj.value() + adj.page_size() >= adj.upper() - NEAR;
        if !near_end || self.pending.borrow().is_empty() || self.closed() || self.filling.replace(true) {
            return;
        }
        let me = self.me.clone();
        glib::idle_add_local_once(move || {
            let Some(page) = me.upgrade() else { return };
            page.filling.set(false);
            let adj = page.scroll.vadjustment();
            if adj.value() + adj.page_size() >= adj.upper() - NEAR && page.more(BATCH) > 0 {
                // (asked again when the list has grown: the adjustment says so; and in case it didn't grow:)
                let again = page.me.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(50), move || drop(again.upgrade().map(|page| page.fill())));
            }
        });
    }

    /// Add the next n entries not shown yet (while searching: the next n that match); returns how many it added.
    fn more(&self, n: usize) -> usize {
        let wanted = self.search.text().to_lowercase();
        let mut batch: Vec<(usize, String, Entry)> = Vec::new();
        {
            let mut pending = self.pending.borrow_mut();
            let mut kept = Vec::with_capacity(pending.len());
            for (order, line) in pending.drain(..) {
                if batch.len() >= n {
                    kept.push((order, line));
                    continue;
                }
                match entry(&line) {
                    Some(it) if wanted.is_empty() || it.text.to_lowercase().contains(&wanted) => batch.push((order, line, it)),
                    Some(_) => kept.push((order, line)),
                    None => {} // (not a dictation: never shown)
                }
            }
            *pending = kept;
        }
        let (today, added) = (Local::now().date_naive(), batch.len());
        for (order, line, it) in batch {
            self.add(it, line, order, today);
        }
        self.refresh_empty();
        added
    }

    fn refresh_empty(&self) {
        let none = self.rows.borrow().is_empty() && self.pending.borrow().is_empty();
        self.stack.set_visible_child_name(if none { "empty" } else { "list" });
    }

    /// What a button of a row does: act(the page, its row), if both are still there.
    fn on(&self, row: &gtk::ListBoxRow, act: fn(&Dictations, &gtk::ListBoxRow)) -> impl Fn() + use<> {
        let (me, row) = (self.me.clone(), row.downgrade());
        move || {
            if let (Some(page), Some(row)) = (me.upgrade(), row.upgrade()) {
                act(&page, &row);
            }
        }
    }

    fn add(&self, it: Entry, line: String, order: usize, today: NaiveDate) {
        let row = gtk::ListBoxRow::builder().activatable(false).build();
        let item = d::classes(gtk::Box::new(gtk::Orientation::Horizontal, 12), &["row-item"]);
        let words = gtk::Box::new(gtk::Orientation::Vertical, 4);
        words.set_hexpand(true);
        let meta = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let said = [Some(it.when.format("%H:%M").to_string()), it.app.clone()];
        meta.append(&d::text(&said.into_iter().flatten().collect::<Vec<_>>().join(" · "), "caption"));
        let known = steps(&it);
        let mut chips = Vec::new();
        for label in applied(&it) {
            if known.iter().any(|step| step.label == label) {
                let (me, shown, step) = (self.me.clone(), row.downgrade(), label.clone());
                let chip = d::step_chip(&label, Some(&chip_tooltip(&label)), move || {
                    if let (Some(page), Some(row)) = (me.upgrade(), shown.upgrade()) {
                        page.show_step(&row, &step);
                    }
                });
                meta.append(&chip);
                chips.push((label, chip));
            } else {
                meta.append(&d::chip(&label, false));
            }
        }
        words.append(&meta);
        words.append(&d::text_with(&it.text, "body", d::Text { wrap: true, selectable: true, ..Default::default() }));
        item.append(&words);

        let actions = d::classes(gtk::Box::new(gtk::Orientation::Horizontal, 2), &["actions"]);
        actions.set_valign(gtk::Align::Start);
        let play = d::icon_button("play", "Play", false, self.on(&row, Dictations::play));
        actions.append(&play);
        let copy = d::icon_button("copy", "Copy", false, || {});
        let (app, text) = (self.app.clone(), it.text.clone());
        copy.connect_clicked(move |copy| {
            app.copy(&text);
            d::flash(copy, "Copied", "Copy", Some("copy"));
        });
        actions.append(&copy);
        if let Some(raw) = it.raw.clone().filter(|raw| !raw.is_empty()) {
            let original = d::icon_button("undo", "Copy original", false, || {});
            let app = self.app.clone();
            original.connect_clicked(move |original| {
                app.copy(&raw);
                d::flash(original, "Copied", "Copy original", Some("undo"));
            });
            actions.append(&original);
        }
        actions.append(&d::icon_button("trash", "Delete", true, self.on(&row, Dictations::delete)));
        item.append(&actions);
        row.set_child(Some(&item));

        let shown = Rc::new(Row {
            line,
            order,
            day: day(it.when, today),
            audio: it.audio.as_ref().map(|name| history::audio(&self.app.data).join(name)),
            text: it.text,
            play,
            actions,
            words,
            chips,
            steps: known,
            step: RefCell::new(None),
            revealer: RefCell::new(None),
        });
        shown.refresh_audio();
        self.rows.borrow_mut().insert(row.clone(), shown.clone());
        self.list.append(&row);
        self.show_playing(&shown); // (its recording may be the one playing: the list was loaded again meanwhile)
    }

    /// Show (or, clicked again, hide) what step label did to the row's text, under it.
    fn show_step(&self, row: &gtk::ListBoxRow, label: &str) {
        let Some(shown) = self.row(row) else { return };
        let Some(step) = shown.steps.iter().find(|step| step.label == label) else { return };
        let revealer = shown.revealer.borrow_mut().get_or_insert_with(|| {
            let fade = if d::animations() { (d::FADE * 1000.0) as u32 } else { 0 };
            let revealer = gtk::Revealer::builder().transition_type(gtk::RevealerTransitionType::Crossfade).transition_duration(fade).margin_top(6).build();
            // (a card that's faded out still takes its room: none once it's gone)
            revealer.connect_child_revealed_notify(|revealer| revealer.set_visible(revealer.reveals_child() || revealer.is_child_revealed()));
            shown.words.append(&revealer);
            revealer
        }).clone();
        let opening = shown.step.borrow().as_deref() != Some(label);
        for (name, chip) in &shown.chips {
            d::set_on(chip, opening && name == label);
        }
        if opening {
            revealer.set_child(Some(&d::step_card(&step.title, &step.before, &step.after)));
            revealer.set_visible(true);
        }
        revealer.set_reveal_child(opening);
        if !opening && !revealer.is_child_revealed() {
            revealer.set_visible(false); // (hidden before it had faded in: nothing says it's gone)
        }
        *shown.step.borrow_mut() = opening.then(|| label.to_string());
    }

    fn play(&self, row: &gtk::ListBoxRow) {
        let Some(shown) = self.row(row) else { return };
        let Some(audio) = &shown.audio else { return };
        if self.app.playback.playing(audio).is_some() {
            return self.app.playback.stop();
        }
        if shown.refresh_audio() {
            // (not if it's been deleted since, e.g. it got too old)
            self.app.playback.play_file(audio);
        }
    }

    /// Play or Stop on a row, as the playback says.
    fn show_playing(&self, shown: &Row) {
        let Some(audio) = &shown.audio else { return };
        let on = self.app.playback.playing(audio).is_some();
        if (shown.play.tooltip_text().as_deref() == Some("Stop")) != on {
            if let Some(icon) = shown.play.child().and_downcast::<d::Icon>() {
                icon.set_icon(if on { "stop" } else { "play" });
            }
            shown.play.set_tooltip_text(Some(if on { "Stop" } else { "Play" }));
            // keep the Stop button showing while it plays
            if on { shown.actions.add_css_class("shown") } else { shown.actions.remove_css_class("shown") }
        }
    }

    /// Remove one entry from the history file, and its recording.
    fn delete(&self, row: &gtk::ListBoxRow) {
        let Some(shown) = self.row(row) else { return };
        self.app.playback.stop();
        if let Err(err) = history::remove(&self.app.data, &shown.line) {
            log!("dictations: couldn't delete the dictation: {err}");
        }
        if let Some(audio) = &shown.audio {
            let _ = std::fs::remove_file(audio);
        }
        self.list.remove(row);
        self.rows.borrow_mut().remove(row);
        self.stamp.set(Some(history::changed(&self.app.data)));
        self.refresh_empty();
        self.fill(); // (older ones move up into its room)
    }

    fn clear(&self) {
        // (all of them: those not scrolled to yet too)
        let n = self.rows.borrow().len() + self.pending.borrow().iter().filter(|(_, line)| entry(line).is_some()).count();
        let Some(hub) = self.hub.upgrade().filter(|_| n > 0) else { return };
        let me = self.me.clone();
        huds::confirm(&hub.win, &format!("Delete all {n} dictations and their recordings?"), "This can't be undone.", "Delete all", move |yes| {
            let Some(page) = me.upgrade().filter(|_| yes) else { return };
            page.app.playback.stop();
            if let Err(err) = history::clear(&page.app.data) {
                log!("dictations: couldn't delete the dictations: {err}");
            }
            page.load();
        });
    }
}

impl Page for Dictations {
    fn widget(&self) -> gtk::Widget {
        self.widget.clone().upcast()
    }

    fn shown(&self, _args: &Args) {
        self.load_if_changed(); // (only when something's been dictated or deleted since)
    }

    /// A dictation was kept while the page is open.
    fn changed(&self) {
        self.load_if_changed();
    }

    fn recordings_changed(&self) {
        let rows: Vec<Rc<Row>> = self.rows.borrow().values().cloned().collect();
        for shown in rows {
            shown.refresh_audio();
        }
    }

    /// Play / Stop on each row, as the playback says (it may be a transcript's that's playing).
    fn playback_changed(&self) {
        let rows: Vec<Rc<Row>> = self.rows.borrow().values().cloned().collect();
        for shown in rows {
            self.show_playing(&shown);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t: &str) -> NaiveDateTime {
        moment(t).unwrap()
    }

    fn read(line: Value) -> Entry {
        entry(&line.to_string()).unwrap()
    }

    #[test]
    fn a_day_is_today_yesterday_or_its_date_with_the_year_if_it_is_another() {
        let today = NaiveDate::from_ymd_opt(2026, 10, 21).unwrap();
        assert_eq!(day(at("2026-10-21T09:00:00"), today), "Today");
        assert_eq!(day(at("2026-10-20T23:59:59"), today), "Yesterday");
        assert_eq!(day(at("2026-10-19T09:00:00"), today), "Mon 19 Oct");
        assert_eq!(day(at("2026-03-05T09:00:00"), today), "Thu 5 Mar");
        assert_eq!(day(at("2025-12-31T09:00:00"), today), "Wed 31 Dec 2025");
        assert_eq!(day(at("2025-12-31T09:00:00"), NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()), "Yesterday");
    }

    #[test]
    fn an_entry_is_read_from_its_line_and_a_line_that_is_not_one_is_left_out() {
        let it = read(serde_json::json!({"t": "2026-10-19T09:00:00", "text": "Hello.", "raw": "hello", "app": "Slack",
                                         "cleanup": true, "refinement": "Chat", "cleaned": "Hello", "audio": "a.wav"}));
        assert_eq!((it.when, it.text.as_str(), it.app.as_deref()), (at("2026-10-19T09:00:00"), "Hello.", Some("Slack")));
        assert_eq!((it.raw.as_deref(), it.cleaned.as_deref(), it.cleanup), (Some("hello"), Some("Hello"), true));
        assert_eq!((it.refinement.as_deref(), it.audio.as_deref()), (Some("Chat"), Some("a.wav")));
        let plain = read(serde_json::json!({"t": "2026-10-19T09:00", "text": "Hello", "cleanup": false, "app": ""}));
        assert_eq!((plain.app, plain.raw, plain.refinement, plain.audio, plain.cleanup), (None, None, None, None, false));
        for line in ["", "not json", "[1]", r#"{"text": "no time", "cleanup": true}"#, r#"{"t": "2026-10-19T09:00:00", "cleanup": true}"#,
                     r#"{"t": "2026-10-19T09:00:00", "text": "no cleanup"}"#, r#"{"t": "when", "text": "x", "cleanup": true}"#] {
            assert_eq!(entry(line), None, "{line}");
        }
    }

    #[test]
    fn what_was_applied_is_cleanup_or_the_raw_transcript_then_the_refinement() {
        let raw = read(serde_json::json!({"t": "2026-10-20T14:30:00", "text": "Pick up milk", "cleanup": false}));
        assert_eq!(applied(&raw), ["Raw transcript"]);
        let chat = read(serde_json::json!({"t": "2026-10-19T09:00:00", "text": "Hi", "cleanup": true, "refinement": "Chat"}));
        assert_eq!(applied(&chat), ["Cleanup", "Chat"]);
    }

    #[test]
    fn cleanup_alone_is_a_step_from_what_was_heard_to_the_text() {
        let it = read(serde_json::json!({"t": "2026-10-19T09:00:00", "text": "So, at three.", "raw": "um so at three", "cleanup": true}));
        let cleanup = Step { label: "Cleanup".into(), title: "What cleanup changed".into(), before: "um so at three".into(), after: "So, at three.".into() };
        assert_eq!(steps(&it), [cleanup]);
        // (nothing changed: what was heard is the text)
        let same = read(serde_json::json!({"t": "2026-10-19T09:00:00", "text": "at three", "cleanup": true}));
        assert_eq!((steps(&same)[0].before.as_str(), steps(&same)[0].after.as_str()), ("at three", "at three"));
    }

    #[test]
    fn with_a_refinement_each_step_is_known_only_if_the_cleaned_up_text_was_kept() {
        let kept = serde_json::json!({"t": "2026-10-20T16:00:00", "text": "SO, AT THREE.", "raw": "um so at three",
                                      "cleaned": "So, at three.", "cleanup": true, "refinement": "Chat"});
        let known = steps(&read(kept.clone()));
        assert_eq!(known.len(), 2);
        assert_eq!((known[0].label.as_str(), known[0].before.as_str(), known[0].after.as_str()), ("Cleanup", "um so at three", "So, at three."));
        assert_eq!((known[1].label.as_str(), known[1].title.as_str()), ("Chat", "What Chat changed"));
        assert_eq!((known[1].before.as_str(), known[1].after.as_str()), ("So, at three.", "SO, AT THREE."));
        // Dictations with a refinement kept before 22 Oct 2026 didn't keep the text in between.
        let mut before = kept;
        before.as_object_mut().unwrap().remove("cleaned");
        assert_eq!(steps(&read(before)), []);
    }

    #[test]
    fn a_raw_transcript_has_no_steps() {
        let raw = read(serde_json::json!({"t": "2026-10-20T14:30:00", "text": "Pick up milk", "cleanup": false}));
        assert_eq!(steps(&raw), []);
    }

    #[test]
    fn a_chips_tooltip_names_its_step() {
        assert_eq!(chip_tooltip("Cleanup"), "See what cleanup changed");
        assert_eq!(chip_tooltip("Chat"), "See what Chat changed");
    }
}
