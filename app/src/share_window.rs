//! Sharing transcripts with Claude Code (the meeting-notes skill): the server that takes its requests
//! (dictate_core::sharing), and the window asking which transcripts to give it.
//!
//! The window says what it's looking for, and when, if it said; warns that what you share is sent to Anthropic;
//! and lists every transcript, each with three checkboxes: its Summary, its Topics and its Transcript (what was
//! said), any of them (one it doesn't have can't be ticked); none ticked, it isn't shared. Those that mention
//! what it's looking for come first, under a heading of their own, set to share their summary; if it said when,
//! only calls during that time come first (sharing::arrange decides); the rest under "Other transcripts", not
//! shared (dimmed). Each heading has None, to untick all of its group, and stays pinned at the top of the list
//! while you scroll through its group. Above the buttons, what will be shared, whatever you've scrolled to.
//! Share (once something's chosen) or Refuse; closing it, or Escape, is refusing. Drag it by its background to
//! see what's behind it.
use std::cell::RefCell;
use std::path::Path;
use std::rc::{Rc, Weak};
use std::sync::mpsc;

use chrono::NaiveDateTime;
use dictate_core::settings::Settings;
use dictate_core::sharing::{self, Part, Request, Saved, Shared};
use dictate_core::transcripts;
use gtk::prelude::*;
use gtk::{glib, graphene};
use serde_json::Value;

use crate::app::{self, App};
use crate::design as d;

const DIM: f64 = 0.45; // how a transcript that isn't being shared looks
const GIST: usize = 220; // characters of a transcript shown in its row
const WIDE: i32 = 64; // characters across, for the window's own sentences

thread_local! {
    static OPEN: RefCell<Option<Rc<ShareWindow>>> = const { RefCell::new(None) }; // the window, while it's asking
}

/// Start listening for Claude Code's requests; None if it can't.
pub fn serve(app: &Rc<App>) -> Option<sharing::Server> {
    let data = app.data.clone();
    let asking = sharing::Asking {
        // (from the file: the app's own copy is the GTK thread's)
        allowed: Box::new(move || Settings::open(&data).share_with_claude()),
        // On the server's thread: the window is shown on the GTK thread, and this waits for the answer.
        ask: Box::new(|request| {
            let (answer, answered) = mpsc::channel();
            let request = request.clone();
            app::on_main(move |app| {
                let window = ShareWindow::open(app, &request, move |shared| drop(answer.send(shared)));
                OPEN.set(Some(window));
            });
            answered.recv().ok().flatten() // (never asked, the app being gone: refused)
        }),
        too_late: Box::new(|_| app::on_main(|_| drop(OPEN.take().map(|window| window.close())))),
        read: Box::new(saved),
        wait: sharing::WAIT,
    };
    let path = sharing::address(&app.data);
    match sharing::Server::start(&path, asking) {
        Ok(server) => Some(server),
        Err(err) => {
            dictate_core::log!("sharing: can't listen at {}: {err}", path.display());
            None
        }
    }
}

/// The saved transcript at path as sharing needs it: with its Markdown, its summary and its topics.
pub fn saved(path: &Path) -> Option<Saved> {
    Some(filled(transcripts::read(path)?))
}

fn filled(item: transcripts::Saved) -> Saved {
    let summary = transcripts::read_summary(&item.path).and_then(|found| found["text"].as_str().map(String::from));
    let texts = |value: &Value| value.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
    let topic = |topic: &Value| (topic["title"].as_str().unwrap_or_default().to_string(), texts(&topic["points"]));
    let found = transcripts::read_topics(&item.path);
    let topics = found.as_ref().and_then(|found| found["topics"].as_array()).map(|all| all.iter().map(topic).collect());
    Saved {
        markdown: std::fs::read_to_string(&item.path).unwrap_or_default(),
        summary: summary.unwrap_or_default(),
        topics: topics.unwrap_or_default(),
        path: item.path,
        started: item.started,
        ended: item.ended,
        length: item.length,
        paragraphs: item.paragraphs,
    }
}

/// A row's first line: when the call started, and how long it lasted if that's known.
fn head(it: &Saved) -> String {
    let lasted = if it.length.is_empty() { String::new() } else { format!(" · {}", it.length) };
    format!("{}{lasted}", it.started.format("%a %-d %b %Y, %H:%M"))
}

/// What a row says the call was about: the start of its summary, or of what was said.
fn gist(it: &Saved) -> String {
    let mut gist = sharing::overview(&it.summary);
    if gist.is_empty() {
        gist = it.paragraphs.iter().map(|(_, _, said)| said.as_str()).collect::<Vec<_>>().join(" ");
    }
    let cut: String = gist.chars().take(GIST).collect();
    if cut.len() < gist.len() { cut + "…" } else { cut }
}

/// A transcript's row: its checkboxes, and its words (dimmed while nothing of it is shared).
struct Row {
    path: std::path::PathBuf,
    started: NaiveDateTime,
    group: &'static str,
    checks: Vec<(Part, gtk::CheckButton)>,
    words: gtk::Box,
}

impl Row {
    fn parts(&self) -> Vec<Part> {
        self.checks.iter().filter(|(_, check)| check.is_active()).map(|(part, _)| *part).collect()
    }
}

/// answer(Some([(path, [part, ...])])) once you Share, or answer(None) if you refuse (however).
pub struct ShareWindow {
    me: Weak<ShareWindow>,
    hud: d::Hud,
    answer: RefCell<Option<Box<dyn FnOnce(Option<Shared>)>>>,
    rows: Vec<Row>,
    headers: Vec<(&'static str, usize, gtk::Box)>,
    listing: gtk::Box,
    scroll: gtk::ScrolledWindow,
    pinned: gtk::Box,
    pinned_title: RefCell<Option<&'static str>>,
    sharing: gtk::Label,
    share: gtk::Button,
}

impl ShareWindow {
    pub fn open(app: &Rc<App>, request: &Request, answer: impl FnOnce(Option<Shared>) + 'static) -> Rc<ShareWindow> {
        let items: Vec<Saved> = app.folders.saved().into_iter().map(filled).collect();
        let window = Rc::new_cyclic(|me: &Weak<ShareWindow>| {
            let does = |what: fn(&ShareWindow)| {
                let me = me.clone();
                move || drop(me.upgrade().map(|window| what(&window)))
            };
            let hud = d::Hud::new(sharing::TITLE, 560, None, false);
            hud.on_escape(does(ShareWindow::refuse));
            let closing = does(ShareWindow::refuse);
            hud.win.connect_close_request(move |_| {
                closing();
                glib::Propagation::Stop
            });
            hud.heading(sharing::TITLE, Some("transcript"), false);
            let wrapped = d::Text { wrap: true, max_chars: WIDE, ..d::Text::default() };
            let asker = if request.from.is_empty() { "Claude Code".to_string() } else { format!("Claude Code (in {})", request.from) };
            hud.card.append(&d::text_with(&format!("{asker} is looking for transcripts about:"), "body", wrapped));
            hud.card.append(&d::classes(d::text_with(&request.topic, "strong", wrapped), &["quote"]));
            if let Some(during) = request.during {
                hud.card.append(&d::text_with(&format!("{}.", sharing::describe(during)), "body", wrapped));
            }
            let warning = "Whatever you share is sent to Anthropic as part of that conversation. Nothing is shared unless \
                           it's chosen below.";
            hud.card.append(&d::warning_strip(warning));

            let groups = sharing::arrange(&items, &request.topic, request.during);
            let (mut rows, mut headers) = (Vec::new(), Vec::new());
            let listing = gtk::Box::new(gtk::Orientation::Vertical, 2);
            listing.set_margin_end(16); // (clear of the scrollbar, which shows over the list when the pointer's on it)
            for group in &groups {
                if groups.len() > 1 {
                    // (with only one kind, it needs no heading)
                    let header = heading(me, group.title, group.rows.len());
                    listing.append(&header);
                    headers.push((group.title, group.rows.len(), header));
                }
                for row in &group.rows {
                    let (line, row) = line(me, &items[row.index], row, group.title);
                    listing.append(&line);
                    rows.push(row);
                }
            }
            if groups.is_empty() {
                listing.append(&d::text("There are no transcripts.", "small"));
            }
            let scroll = d::scrolled(&listing, false);
            scroll.set_size_request(-1, 320);
            // the heading of the group at the top of the list, pinned there once its own has scrolled out of sight
            let pinned = d::classes(gtk::Box::new(gtk::Orientation::Horizontal, 0), &["pinned"]);
            pinned.set_valign(gtk::Align::Start);
            pinned.set_margin_end(16);
            pinned.set_visible(false);
            let overlay = gtk::Overlay::new();
            overlay.set_child(Some(&scroll));
            overlay.add_overlay(&pinned);
            let scrolled = does(ShareWindow::pin);
            scroll.vadjustment().connect_value_changed(move |_| scrolled());
            hud.card.append(&overlay);
            let sharing = d::text_with("", "small", wrapped);
            hud.card.append(&sharing);
            let share = d::button("Share", d::Kind::Primary, does(ShareWindow::give));
            hud.buttons(&[&d::button("Refuse", d::Kind::Secondary, does(ShareWindow::refuse)), &share]);
            ShareWindow {
                me: me.clone(),
                hud,
                answer: RefCell::new(Some(Box::new(answer))),
                rows,
                headers,
                listing,
                scroll,
                pinned,
                pinned_title: RefCell::new(None),
                sharing,
                share,
            }
        });
        window.chosen();
        window.hud.show(None);
        window
    }

    pub fn window(&self) -> gtk::Window {
        self.hud.win.clone()
    }

    fn none(&self, group: &str) {
        for row in self.rows.iter().filter(|row| row.group == group) {
            for (_, check) in &row.checks {
                check.set_active(false);
            }
        }
    }

    /// Pin the heading of the group at the top of the list there, once its own has scrolled out of sight.
    fn pin(&self) {
        let top = self.scroll.vadjustment().value();
        let mut current = None;
        for (title, n, header) in &self.headers {
            let at = header.compute_point(&self.listing, &graphene::Point::new(0.0, 0.0));
            if at.is_some_and(|at| f64::from(at.y()) + f64::from(header.height() / 2) <= top) {
                current = Some((*title, *n));
            }
        }
        let title = current.map(|(title, _)| title);
        if title != *self.pinned_title.borrow() {
            self.pinned_title.replace(title);
            while let Some(kid) = self.pinned.first_child() {
                self.pinned.remove(&kid);
            }
            if let Some((title, n)) = current {
                self.pinned.append(&heading(&self.me, title, n));
            }
            self.pinned.set_visible(current.is_some());
        }
    }

    /// What's chosen: each transcript with anything ticked, and which of its parts.
    fn picked(&self) -> Vec<(&Row, Vec<Part>)> {
        self.rows.iter().map(|row| (row, row.parts())).filter(|(_, parts)| !parts.is_empty()).collect()
    }

    /// What will be shared, said above the buttons (whatever's scrolled into view); Share once there's any.
    fn chosen(&self) {
        for row in &self.rows {
            row.words.set_opacity(if row.parts().is_empty() { DIM } else { 1.0 }); // (not being shared: plainly so)
        }
        let picked: Vec<(NaiveDateTime, Vec<Part>)> = self.picked().into_iter().map(|(row, parts)| (row.started, parts)).collect();
        self.sharing.set_text(&sharing::saying(&picked));
        self.share.set_sensitive(!picked.is_empty());
    }

    fn give(&self) {
        let picked: Shared = self.picked().into_iter().map(|(row, parts)| (row.path.clone(), parts)).collect();
        if !picked.is_empty() {
            // (Share is greyed out until something's chosen)
            self.finish(Some(picked));
        }
    }

    fn refuse(&self) {
        self.finish(None);
    }

    fn finish(&self, shared: Option<Shared>) {
        if let Some(answer) = self.answer.take() {
            answer(shared);
        }
        self.hud.close();
        // (the one that's asking, if that's this one: not held on to once it's answered)
        let this = OPEN.with_borrow(|open| open.as_ref().is_some_and(|open| std::ptr::eq(Rc::as_ptr(open), self)));
        if this {
            OPEN.take();
        }
    }

    /// Not answered in time: refused.
    pub fn close(&self) {
        self.finish(None);
    }

    pub fn is_open(&self) -> bool {
        self.hud.is_open()
    }
}

/// A group's heading: its title, how many, and None (untick them all).
fn heading(window: &Weak<ShareWindow>, title: &'static str, n: usize) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_margin_top(8);
    row.set_margin_bottom(2);
    row.set_hexpand(true);
    let label = d::classes(gtk::Label::builder().label(format!("{title} ({n})")).xalign(0.0).hexpand(true).build(), &["field-label"]);
    // (in a box of its own, so it's as deep in the list as a transcript's words: the tests read a window a level
    // at a time, and so read the headings and the transcripts in the order they're shown)
    let words = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    words.append(&label);
    row.append(&words);
    let tooltip = format!("Don't share any of: {}", title.to_lowercase());
    let window = window.clone();
    let none = d::button_with("None", d::Kind::Quiet, d::Btn { small: true, tooltip: Some(&tooltip), ..d::Btn::default() }, move || {
        drop(window.upgrade().map(|window| window.none(title)));
    });
    row.append(&none);
    row
}

/// A transcript's line in the list, and what the window keeps of it.
fn line(window: &Weak<ShareWindow>, it: &Saved, row: &sharing::Row, group: &'static str) -> (gtk::Box, Row) {
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    line.set_margin_top(6);
    line.set_margin_bottom(6);
    let words = gtk::Box::new(gtk::Orientation::Vertical, 2);
    words.set_hexpand(true);
    words.append(&d::text(&head(it), "strong"));
    if !row.matched.is_empty() {
        words.append(&d::text(&format!("Mentions {}", row.matched.join(", ")), "caption"));
    }
    words.append(&d::text_with(&gist(it), "small", d::Text { wrap: true, max_chars: 56, ..d::Text::default() }));
    line.append(&words);
    let ticks = gtk::Box::new(gtk::Orientation::Vertical, 0);
    ticks.set_valign(gtk::Align::Start);
    let mut checks = Vec::new();
    for part in Part::ALL {
        let has = match part {
            Part::Summary => !sharing::overview(&it.summary).is_empty(),
            Part::Topics => !it.topics.is_empty(),
            Part::Transcript => true,
        };
        let label = part.label();
        let check = gtk::CheckButton::builder().label(label).active(row.ticked.contains(&part)).sensitive(has).build();
        let lower = label.to_lowercase();
        check.set_tooltip_text(Some(&if has { format!("Share its {lower}") } else { format!("It has no {lower}") }));
        let window = window.clone();
        check.connect_toggled(move |_| drop(window.upgrade().map(|window| window.chosen())));
        ticks.append(&check);
        checks.push((part, check));
    }
    line.append(&ticks);
    (line, Row { path: it.path.clone(), started: it.started, group, checks, words })
}

/// `--shot share`: the window, asking about a sample request (no server, and no one's waiting for the answer).
pub fn sample(app: &Rc<App>) -> gtk::Window {
    let time = |text: &str| NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").ok();
    let request = Request {
        topic: "the demo budget".into(),
        from: "~/Projects/demo".into(),
        during: Some((time("2026-10-19 00:00"), time("2026-10-23 18:00"))),
    };
    let window = ShareWindow::open(app, &request, |_| {});
    OPEN.set(Some(window.clone()));
    window.window()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("dictate-share-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    const BUDGET: &str = "# Transcript, Monday 19 October 2026, 10:00\n\nLasted 27 min, until 10:27.\n\n## Summary\n\n\
        ### Overview\nThey went through the demo budget.\n\n## Topics\n\n- **Demo budget** (Speaker 1, Me): Budget first.\n\n\
        ## Transcript\n\n**10:00:05 Speaker 1:** Shall we go through the demo budget?\n\n**10:00:09 Me:** Yes, the budget first.\n";

    #[test]
    fn a_saved_transcript_is_read_with_its_summary_and_topics() {
        let folder = folder("read");
        let path = folder.join("2026-10-19 10.00.00.md");
        std::fs::write(&path, BUDGET).unwrap();
        std::fs::write(folder.join("2026-10-19 10.00.00 summary.json"), r###"{"text": "## Overview\nThey went through the demo budget.", "final": true}"###).unwrap();
        std::fs::write(folder.join("2026-10-19 10.00.00 topics.json"), r#"{"topics": [{"title": "Demo budget", "points": ["Budget first."]}], "of": [[0, 0], [1, 0]]}"#).unwrap();

        let it = saved(&path).unwrap();

        assert_eq!(it.summary, "## Overview\nThey went through the demo budget.");
        assert_eq!(it.topics, [("Demo budget".to_string(), vec!["Budget first.".to_string()])]);
        assert_eq!((it.markdown.as_str(), it.length.as_str(), it.paragraphs.len()), (BUDGET, "27 min", 2));
        assert_eq!(head(&it), "Mon 19 Oct 2026, 10:00 · 27 min");
        assert_eq!(gist(&it), "They went through the demo budget.");
        let shared = sharing::part(&it, &[Part::Summary, Part::Topics]);
        let text = shared["text"].as_str().unwrap();
        assert!(text.contains("They went through the demo budget.") && text.contains("Budget first.") && !text.contains("Shall we"));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_transcript_with_no_summary_or_topics_shows_what_was_said_cut_short() {
        let folder = folder("plain");
        let path = folder.join("2026-10-20 16.30.00.md");
        let said = "Lovely weather today. ".repeat(20);
        std::fs::write(&path, format!("# Transcript\n\n**16:30:02 Speaker 1:** {}\n", said.trim())).unwrap();

        let it = saved(&path).unwrap();

        assert_eq!((it.summary.as_str(), it.topics.len()), ("", 0));
        assert_eq!(head(&it), "Tue 20 Oct 2026, 16:30"); // (it doesn't say how long it lasted)
        let shown = gist(&it);
        assert!(shown.starts_with("Lovely weather today. Lovely") && shown.ends_with('…'));
        assert_eq!(shown.chars().count(), GIST + 1);
        assert!(saved(&folder.join("2026-10-21 09.00.00.md")).is_none()); // (gone)
        let _ = std::fs::remove_dir_all(&folder);
    }
}
