//! The rail at the right of a transcript: its topics and its summary, a tab each.
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use dictate_core::summary::{self, Kind};
use dictate_core::topics::{Topic, Topics};
use dictate_core::waiting::{self, Pending};
use gtk::prelude::*;

use crate::app::App;
use crate::design as d;

/// What the topics tab was last drawn from: the transcript, its topics, who spoke on each, the one talked about
/// now, whether it's being recorded, whether anything was heard, the warning and the scheme.
type TopicsShown = (PathBuf, Vec<Topic>, Vec<Vec<String>>, Option<usize>, bool, bool, Option<String>, d::Scheme);
/// And the summary tab: the transcript, the summary, whether it's the final one, whether it's being recorded,
/// whether anything was heard, what its final pass is waiting for and the scheme.
type SummaryShown = (PathBuf, String, bool, bool, bool, Option<Pending>, d::Scheme);

pub struct Rail {
    pub widget: gtk::Box,
    topics: gtk::Box,
    summary: gtk::Box,
    warning: gtk::Box,
    topics_shown: RefCell<Option<TopicsShown>>,
    summary_shown: RefCell<Option<SummaryShown>>,
    go_to: Rc<dyn Fn(usize)>,
}

fn wrapped(words: &str, kind: &str, max_chars: i32) -> gtk::Label {
    d::text_with(words, kind, d::Text { wrap: true, max_chars, ..Default::default() })
}

fn empty(container: &gtk::Box) {
    while let Some(kid) = container.first_child() {
        container.remove(&kid);
    }
}

/// What the topics tab says when there are no topics.
pub fn topics_hint(live: bool, heard: bool) -> &'static str {
    if live {
        "The topics of the conversation appear here as it goes on, about a minute in."
    } else if heard {
        "No topics were found."
    } else {
        "Nothing was heard."
    }
}

/// What the summary tab says when there's no summary.
pub fn summary_hint(live: bool, heard: bool) -> &'static str {
    if live {
        "A summary of the conversation appears here a few minutes in, and is kept up to date as it goes on."
    } else if heard {
        "No summary for this one."
    } else {
        "Nothing was heard."
    }
}

/// What's said above a summary: how far it is.
pub fn summary_status(live: bool, is_final: bool) -> &'static str {
    if live {
        "Kept up to date as it goes on"
    } else if is_final {
        "The final summary"
    } else {
        "As it was when it stopped"
    }
}

/// Under a topic's title: who brought it up, and who else spoke on it.
pub fn brought_up(who: &[String]) -> Option<String> {
    let (first, others) = who.split_first()?;
    let with = if others.is_empty() { String::new() } else { format!(" · with {}", others.join(", ")) };
    Some(format!("{first} brought it up{with}"))
}

/// A warning, if topics are being (or were) found by the smaller, less reliable model on the CPU. live: the
/// transcript's being recorded (on_cpu: the model's on the CPU now); small: some of a saved one's topics were
/// found by it. gpu_present: whether there's a graphics card the larger model could use (asked only if needed).
pub fn small_model(live: bool, on_cpu: bool, small: bool, gpu_present: impl Fn() -> bool) -> Option<String> {
    let why = |busy: &str| if gpu_present() { format!("your graphics card {busy}") } else { "this computer has no graphics card it can use".to_string() };
    if live {
        return on_cpu.then(|| format!("Warning: using a less reliable model because {}.", why("is busy")));
    }
    small.then(|| format!("These topics were found with a less reliable model, as {}.", why("was busy")))
}

impl Rail {
    /// go_to(i): topic i was clicked.
    pub fn new(go_to: impl Fn(usize) + 'static) -> Rail {
        let topics = gtk::Box::new(gtk::Orientation::Vertical, 2);
        topics.set_margin_bottom(12);
        let summary = gtk::Box::new(gtk::Orientation::Vertical, 6);
        summary.set_margin_start(16);
        summary.set_margin_end(16);
        summary.set_margin_bottom(16);
        summary.set_margin_top(4);
        let tabs = gtk::Stack::new();
        tabs.add_named(&d::scrolled(&topics, false), Some("Topics"));
        tabs.add_named(&d::scrolled(&summary, false), Some("Summary"));
        tabs.set_vexpand(true);
        tabs.set_margin_top(4);
        tabs.set_margin_bottom(4);
        let choose = tabs.clone();
        let switch = d::segmented(&["Topics", "Summary"], "Topics", move |tab| choose.set_visible_child_name(tab));
        switch.set_margin_start(12);
        switch.set_margin_end(12);
        switch.set_margin_top(12);
        let warning = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        warning.set_margin_start(12);
        warning.set_margin_end(12);
        warning.set_margin_top(8);
        warning.set_visible(false);
        let widget = d::classes(gtk::Box::new(gtk::Orientation::Vertical, 0), &["panel"]);
        widget.set_size_request(200, -1);
        widget.append(&switch);
        widget.append(&warning);
        widget.append(&tabs);
        Rail { widget, topics, summary, warning, topics_shown: RefCell::new(None), summary_shown: RefCell::new(None), go_to: Rc::new(go_to) }
    }

    /// The topics of the transcript shown (at path): each a card edged in its colour, with who brought it up and
    /// who else spoke on it; the one being talked about now marked, while it's recorded. warning: that they're
    /// found by the less reliable model, or None.
    pub fn show_topics(&self, path: &Path, found: Option<&Topics>, people: &[Vec<String>], live: bool, heard: bool, warning: Option<String>) {
        let listed: &[Topic] = found.map(|found| found.topics.as_slice()).unwrap_or_default();
        let now = found.filter(|_| live).and_then(|found| found.now);
        let shown = (path.to_path_buf(), listed.to_vec(), people.to_vec(), now, live, heard, warning.clone(), d::scheme());
        if self.topics_shown.borrow().as_ref() == Some(&shown) {
            return;
        }
        self.topics_shown.replace(Some(shown));
        empty(&self.topics);
        empty(&self.warning);
        if let Some(warning) = &warning {
            let strip = d::warning_strip(warning);
            strip.set_hexpand(true);
            self.warning.append(&strip);
        }
        self.warning.set_visible(warning.is_some()); // (only when there's one)
        if listed.is_empty() {
            let hint = wrapped(topics_hint(live, heard), "small", 34);
            hint.set_margin_start(16);
            hint.set_margin_end(16);
            self.topics.append(&hint);
        }
        for (i, topic) in listed.iter().enumerate() {
            let edge = format!("topic-edge-{}", found.and_then(|found| found.hue(i)).unwrap_or(0));
            let card = d::classes(gtk::Button::new(), &["topic-card", &edge, if now == Some(i) { "now" } else { "" }]);
            let go_to = self.go_to.clone();
            card.connect_clicked(move |_| go_to(i));
            let inside = gtk::Box::new(gtk::Orientation::Vertical, 4);
            let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let title = wrapped(&topic.title, "strong", 26);
            title.set_hexpand(true);
            head.append(&title);
            if now == Some(i) {
                head.append(&d::chip("Now", true));
            }
            inside.append(&head);
            if let Some(who) = people.get(i).and_then(|who| brought_up(who)) {
                inside.append(&wrapped(&who, "caption", 34));
            }
            for point in &topic.points {
                inside.append(&wrapped(point, "small", 34));
            }
            card.set_child(Some(&inside));
            self.topics.append(&card);
        }
    }

    /// The summary of the transcript shown (at path): its sections and bullets, and whether it's still being
    /// written (or its final pass is waiting for the graphics card: dictate_core::waiting).
    pub fn show_summary(&self, app: &Rc<App>, path: &Path, text: &str, is_final: bool, live: bool, heard: bool) {
        let pending = if live { None } else { app.waiting.pending(path) };
        let shown = (path.to_path_buf(), text.to_string(), is_final, live, heard, pending, d::scheme());
        if self.summary_shown.borrow().as_ref() == Some(&shown) {
            return;
        }
        self.summary_shown.replace(Some(shown));
        empty(&self.summary);
        match pending {
            Some(Pending::Waiting) => {
                let waits = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let says = wrapped(Pending::Waiting.text(), "small", 26);
                says.set_hexpand(true);
                waits.append(&says);
                let waiting = app.waiting.clone();
                let with = d::Btn { small: true, tooltip: Some("Slower, and a little rougher"), ..Default::default() };
                let cpu = d::button_with(waiting::USE_CPU, d::Kind::Secondary, with, move || waiting.use_cpu());
                cpu.set_valign(gtk::Align::Center);
                waits.append(&cpu);
                self.summary.append(&waits);
            }
            Some(Pending::Writing) => self.summary.append(&wrapped(Pending::Writing.text(), "small", 34)),
            None => {}
        }
        if text.is_empty() && pending.is_none() {
            self.summary.append(&wrapped(summary_hint(live, heard), "small", 34));
        } else if !text.is_empty() {
            let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let status = d::text_with(summary_status(live, is_final), "caption", d::Text { wrap: true, ..Default::default() });
            status.set_hexpand(true);
            top.append(&status);
            let copy = d::icon_button("copy", "Copy summary", false, || {});
            let (app, text_) = (app.clone(), text.to_string());
            copy.connect_clicked(move |copy| {
                app.copy(&text_);
                d::flash(copy, "Copied", "Copy summary", Some("copy"));
            });
            copy.set_valign(gtk::Align::Start);
            top.append(&copy);
            self.summary.append(&top);
            for (n, (kind, markup)) in summary::markup_lines(text).into_iter().enumerate() {
                let (line, markup) = match kind {
                    Kind::Heading => {
                        let heading = wrapped("", "strong", 34);
                        heading.set_margin_top(if n == 0 { 0 } else { 10 });
                        (heading, markup)
                    }
                    Kind::Bullet => {
                        let bullet = wrapped("", "small", 34);
                        bullet.set_margin_start(4);
                        (bullet, format!("•  {markup}"))
                    }
                    Kind::Text => (wrapped("", "small", 34), markup),
                };
                line.set_markup(&markup);
                line.set_selectable(true);
                line.set_can_focus(false);
                self.summary.append(&line);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_topic_says_who_brought_it_up_and_who_else_spoke_on_it() {
        let names = |who: &[&str]| who.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        assert_eq!(brought_up(&names(&["Speaker 1", "Me"])).as_deref(), Some("Speaker 1 brought it up · with Me"));
        assert_eq!(brought_up(&names(&["Priya", "Me", "Speaker 2"])).as_deref(), Some("Priya brought it up · with Me, Speaker 2"));
        assert_eq!(brought_up(&names(&["Me"])).as_deref(), Some("Me brought it up"));
        assert_eq!(brought_up(&[]), None);
    }

    #[test]
    fn while_recording_it_warns_only_while_the_smaller_model_is_in_use() {
        let busy = "Warning: using a less reliable model because your graphics card is busy.";
        assert_eq!(small_model(true, true, false, || true).as_deref(), Some(busy));
        assert_eq!(small_model(true, false, true, || true), None);
        let none = "Warning: using a less reliable model because this computer has no graphics card it can use.";
        assert_eq!(small_model(true, true, false, || false).as_deref(), Some(none));
    }

    #[test]
    fn a_saved_transcript_says_its_topics_were_found_with_the_smaller_model() {
        let was = "These topics were found with a less reliable model, as your graphics card was busy.";
        assert_eq!(small_model(false, false, true, || true).as_deref(), Some(was));
        assert_eq!(small_model(false, true, false, || true), None);
        let none = "These topics were found with a less reliable model, as this computer has no graphics card it can use.";
        assert_eq!(small_model(false, false, true, || false).as_deref(), Some(none));
    }

    #[test]
    fn with_no_topics_or_summary_it_says_why() {
        assert_eq!(topics_hint(true, false), "The topics of the conversation appear here as it goes on, about a minute in.");
        assert_eq!(topics_hint(false, true), "No topics were found.");
        assert_eq!(topics_hint(false, false), "Nothing was heard.");
        assert_eq!(summary_hint(true, true), "A summary of the conversation appears here a few minutes in, and is kept up to date as it goes on.");
        assert_eq!(summary_hint(false, true), "No summary for this one.");
        assert_eq!(summary_hint(false, false), "Nothing was heard.");
    }

    #[test]
    fn a_summary_says_how_far_it_is() {
        assert_eq!(summary_status(true, false), "Kept up to date as it goes on");
        assert_eq!(summary_status(false, true), "The final summary");
        assert_eq!(summary_status(false, false), "As it was when it stopped");
    }
}
