//! The Refinements page: the cleanup prompt every dictation gets, the vocabulary, the live summary's prompt,
//! and the refinements, with an editor for the one selected.
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use dictate_core::refinements::{self, Refinement, Refinements, RemoteDefault};
use dictate_core::summary;
use gtk::prelude::*;

use crate::app::App;
use crate::design as d;
use crate::hub::{Args, Hub, Page};
use crate::huds;

const FIXED: usize = 3; // list rows before the refinements: Cleanup, Vocabulary, Live summary
const NAMES: [&str; FIXED] = ["Cleanup", "Vocabulary", "Live summary"];
const NEW: &str = "New refinement";
const HINTS: [&str; FIXED] = [
    "Always applied first, to every dictation. Keep it to light clean-up.",
    "Names and terms you use, one per line (people, products, jargon). Cleanup prefers these spellings and fixes \
     similar-sounding mis-hearings of them.",
    "How the live summary of a transcribed call is written: kept up to date every few minutes, with a final pass when \
     it's stopped. Say what it should cover and how.",
];
const HINT: &str = "Applied after cleanup: hold Ctrl+Win and press Alt and its letter, or tap Alt to choose afterwards. \
                    Also used automatically when you dictate into a matching app. Describe the refinement and give an \
                    example or two.";

/// What Reset to default puts back in row i, if it has a default.
fn default_text(i: usize) -> Option<&'static str> {
    match i {
        0 => Some(refinements::cleanup_default()),
        2 => Some(summary::default_prompt()),
        _ => None,
    }
}

/// What's missing from a refinement about to be saved, if anything. key: its letter, in lower case; others: the
/// other refinements' letters; text: its prompt.
fn problem(name: &str, key: &str, others: &[String], text: &str) -> Option<String> {
    if name.is_empty() {
        Some("Give the refinement a name.".into())
    } else if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphabetic()) {
        Some("Choose a letter A–Z.".into())
    } else if others.iter().any(|other| other == key) {
        Some(format!("{} is already used by another refinement.", key.to_uppercase()))
    } else if text.is_empty() {
        Some("Describe the refinement.".into())
    } else {
        None
    }
}

/// Take the default refinements (here and on another computer) from the file: Settings and the menu change them
/// there, after this page read it.
fn fresh_defaults(mine: &mut Refinements, file: &Refinements) {
    let default = file.refinements.iter().find(|r| r.default).map(|r| r.name.clone());
    for r in &mut mine.refinements {
        r.default = default.as_ref() == Some(&r.name);
    }
    mine.remote_default = file.remote_default.clone();
}

/// The cleanup every dictation gets, the vocabulary, and the refinements: a list, and an editor for the one
/// selected.
struct Refining {
    me: Weak<Refining>,
    hub: Weak<Hub>,
    folder: PathBuf, // the data folder
    data: RefCell<Refinements>,
    i: Cell<usize>, // the row shown
    rebuilding: Cell<bool>,
    widget: gtk::Box,
    list: gtk::ListBox,
    title: gtk::Label,
    delete_btn: gtk::Button,
    reset_btn: gtk::Button,
    saved: gtk::Label,
    name: gtk::Entry,
    key: gtk::Entry,
    apps: gtk::Entry,
    fields: gtk::Box,
    hint: gtk::Label,
    prompt: gtk::TextView,
    error: gtk::Label,
}

pub fn new(app: &Rc<App>, hub: &Rc<Hub>) -> Rc<dyn Page> {
    let page = Rc::new_cyclic(|me: &Weak<Refining>| {
        // what a button does, once the page is there
        let does = |what: fn(&Refining)| {
            let me = me.clone();
            move || drop(me.upgrade().map(|page| what(&page)))
        };
        let widget = d::page_box();
        widget.append(&d::page_header("Refinements", &[], None, None));
        let body = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        body.set_margin_start(12);
        body.set_margin_end(24);
        body.set_margin_bottom(24);
        body.set_vexpand(true);
        let left = gtk::Box::new(gtk::Orientation::Vertical, 8);
        left.set_width_request(200);
        let list = d::classes(gtk::ListBox::new(), &["pick"]);
        let picked = me.clone();
        list.connect_row_selected(move |_, row| {
            if let (Some(page), Some(row)) = (picked.upgrade(), row) {
                page.picked(row.index() as usize);
            }
        });
        left.append(&list);
        let add = d::button_with(NEW, d::Kind::Quiet, d::Btn { icon: Some("plus"), ..d::Btn::default() }, does(Refining::add));
        add.set_halign(gtk::Align::Start);
        add.set_margin_start(8);
        left.append(&add);
        body.append(&left);

        let title = d::text("", "title");
        title.set_hexpand(true);
        let delete_btn = d::button("Delete", d::Kind::Danger, does(Refining::remove));
        let reset_btn = d::button("Reset to default", d::Kind::Quiet, does(Refining::reset));
        let saved = d::text("", "small");
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        top.append(&title);
        top.append(&saved);
        top.append(&reset_btn);
        top.append(&delete_btn);
        top.append(&d::button("Save", d::Kind::Primary, does(|page| drop(page.save()))));

        let name = gtk::Entry::builder().hexpand(true).build();
        let key = gtk::Entry::builder().max_length(1).width_chars(3).max_width_chars(3).build(); // (GTK 4: or it is as wide as any entry)
        let apps = gtk::Entry::builder().placeholder_text("e.g. slack, discord").build();
        let fields = gtk::Box::new(gtk::Orientation::Vertical, 12);
        let names = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let named = d::field("Name", &name, None);
        named.set_hexpand(true);
        names.append(&named);
        names.append(&d::field("Letter", &key, None));
        fields.append(&names);
        let help = "Matched against the focused app's name and window title.";
        fields.append(&d::field("Use automatically in apps", &apps, Some(help)));
        let hint = d::text_with("", "small", d::Text { wrap: true, ..d::Text::default() });
        let prompt = gtk::TextView::builder().wrap_mode(gtk::WrapMode::Word).left_margin(12).right_margin(12).build();
        prompt.set_top_margin(10);
        prompt.set_bottom_margin(10);
        let editor = d::classes(d::scrolled(&prompt, false), &["editor"]);
        let error = d::classes(d::text("", "small"), &["danger-text"]);
        let form = gtk::Box::new(gtk::Orientation::Vertical, 12);
        form.set_margin_start(24);
        form.set_hexpand(true);
        form.append(&top);
        form.append(&fields);
        form.append(&hint);
        form.append(&editor);
        form.append(&error);
        body.append(&d::hairline(true));
        body.append(&form);
        widget.append(&body);

        Refining {
            me: me.clone(),
            hub: Rc::downgrade(hub),
            folder: app.data.clone(),
            data: RefCell::new(refinements::load(&app.data)),
            i: Cell::new(0),
            rebuilding: Cell::new(false),
            widget,
            list,
            title,
            delete_btn,
            reset_btn,
            saved,
            name,
            key,
            apps,
            fields,
            hint,
            prompt,
            error,
        }
    });
    page.rebuild(0);
    page
}

impl Page for Refining {
    fn widget(&self) -> gtk::Widget {
        self.widget.clone().upcast()
    }

    fn shown(&self, args: &Args) {
        if !self.dirty() {
            // (unsaved changes stay while you look at another page)
            self.show(self.i.get()); // (what's hidden for the one selected)
        }
        if args.new {
            self.add();
        }
    }

    /// Whether what's in the editor differs from what's saved.
    fn dirty(&self) -> bool {
        let (i, text) = (self.i.get(), self.text());
        if i < FIXED {
            return text != self.saved_text(i);
        }
        let data = self.data.borrow();
        let Some(s) = data.refinements.get(i - FIXED) else { return false };
        (self.name.text().as_str(), self.key.text().to_lowercase(), self.apps.text().as_str(), text)
            != (s.name.as_str(), s.key.clone(), s.apps.as_str(), s.prompt.clone())
    }

    /// The page, or the window, is being left: as leaving the one shown, and if it's left, the editor shows what's
    /// saved again (so there's nothing more to ask about).
    fn leave(&self, then: Box<dyn FnOnce(bool)>) {
        let me = self.me.clone();
        self.leave_shown(Box::new(move |go_on| {
            if let Some(page) = me.upgrade().filter(|_| go_on) {
                let i = page.i.get();
                page.rebuild(if i < FIXED + page.data.borrow().refinements.len() { i } else { 0 });
            }
            then(go_on);
        }));
    }
}

impl Refining {
    /// What's in the big text box.
    fn text(&self) -> String {
        let buffer = self.prompt.buffer();
        buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string()
    }

    fn saved_text(&self, i: usize) -> String {
        match i {
            0 => self.data.borrow().cleanup.clone(),
            1 => refinements::load_vocab(&self.folder),
            2 => summary::prompt(),
            _ => self.data.borrow().refinements.get(i - FIXED).map(|s| s.prompt.clone()).unwrap_or_default(),
        }
    }

    /// Before the one shown is left: if it has unsaved changes, ask whether to save them. then(false): stay on it.
    fn leave_shown(&self, then: Box<dyn FnOnce(bool)>) {
        if !self.dirty() {
            self.forget_new();
            return then(true);
        }
        let Some(hub) = self.hub.upgrade() else { return then(false) };
        let me = self.me.clone();
        huds::ask_save(&hub.win, self.title.text().as_str(), move |answer| {
            let Some(page) = me.upgrade() else { return then(false) };
            let go_on = match answer {
                Some(true) => page.save(), // (if it can't be, it says what's missing)
                Some(false) => true,
                None => false,
            };
            if go_on {
                page.forget_new();
            }
            then(go_on);
        });
    }

    /// A new one, never saved, goes when it's left.
    fn forget_new(&self) {
        let i = self.i.get();
        let mut data = self.data.borrow_mut();
        if i >= FIXED && data.refinements.get(i - FIXED).is_some_and(|s| s.key.is_empty()) {
            data.refinements.remove(i - FIXED);
        }
    }

    fn select(&self, i: usize) {
        self.rebuilding.set(true);
        self.list.select_row(self.list.row_at_index(i as i32).as_ref());
        self.rebuilding.set(false);
    }

    fn picked(&self, i: usize) {
        if self.rebuilding.get() || i == self.i.get() {
            return;
        }
        if self.dirty() {
            // back to the one with the changes, as it is, until the question's answered
            self.select(self.i.get());
        }
        let me = self.me.clone();
        self.leave_shown(Box::new(move |go_on| {
            if let Some(page) = me.upgrade().filter(|_| go_on) {
                page.rebuild(i);
            }
        }));
    }

    fn rebuild(&self, select: usize) {
        self.rebuilding.set(true);
        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        let mut rows: Vec<(String, String)> = NAMES.iter().map(|name| (name.to_string(), String::new())).collect();
        rows.extend(self.data.borrow().refinements.iter().map(|s| (s.name.clone(), s.key.clone())));
        for (name, key) in rows {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            for side in [gtk::Box::set_margin_start, gtk::Box::set_margin_end, gtk::Box::set_margin_top, gtk::Box::set_margin_bottom] {
                side(&row, 8);
            }
            row.append(&gtk::Label::builder().label(name).xalign(0.0).hexpand(true).build());
            if !key.is_empty() {
                row.append(&d::key_badge(&key));
            }
            self.list.append(&row);
        }
        self.list.select_row(self.list.row_at_index(select as i32).as_ref());
        self.rebuilding.set(false);
        self.show(select);
    }

    fn show(&self, i: usize) {
        self.i.set(i);
        let refinement = self.data.borrow().refinements.get(i.wrapping_sub(FIXED)).cloned().unwrap_or_default();
        let title = if i < FIXED {
            NAMES[i]
        } else if refinement.name.is_empty() {
            NEW
        } else {
            &refinement.name
        };
        self.title.set_text(title);
        self.fields.set_visible(i >= FIXED);
        self.delete_btn.set_visible(i >= FIXED);
        self.reset_btn.set_visible(default_text(i).is_some());
        self.name.set_text(&refinement.name);
        self.key.set_text(&refinement.key.to_uppercase());
        self.apps.set_text(&refinement.apps);
        self.prompt.buffer().set_text(&self.saved_text(i));
        self.error.set_text("");
        self.saved.set_text("");
        self.hint.set_text(HINTS.get(i).copied().unwrap_or(HINT));
    }

    fn reset(&self) {
        if let Some(text) = default_text(self.i.get()) {
            self.prompt.buffer().set_text(text);
        }
    }

    fn add(&self) {
        let me = self.me.clone();
        self.leave_shown(Box::new(move |go_on| {
            let Some(page) = me.upgrade().filter(|_| go_on) else { return };
            page.data.borrow_mut().refinements.push(Refinement { name: NEW.into(), ..Refinement::default() });
            let last = page.data.borrow().refinements.len() + FIXED - 1;
            page.rebuild(last);
            page.name.grab_focus();
        }));
    }

    /// Write refinements.json: all but a new one that hasn't been saved yet.
    fn write(&self) -> std::io::Result<()> {
        let mut all = self.data.borrow().clone();
        all.refinements.retain(|s| !s.key.is_empty());
        refinements::save(&self.folder, &all)
    }

    /// Save the one shown. False if it can't be: the page says what's missing.
    fn save(&self) -> bool {
        fresh_defaults(&mut self.data.borrow_mut(), &refinements::load(&self.folder));
        let (i, text) = (self.i.get(), self.text().trim().to_string());
        let mut kept = Ok(());
        match i {
            0 => self.data.borrow_mut().cleanup = text,
            1 => kept = refinements::save_vocab(&self.folder, &text),
            2 => kept = summary::save_prompt(&text),
            _ => {
                let j = i - FIXED;
                let (name, key) = (self.name.text().trim().to_string(), self.key.text().to_lowercase());
                let mut data = self.data.borrow_mut();
                let others: Vec<String> =
                    data.refinements.iter().enumerate().filter(|(k, _)| *k != j).map(|(_, s)| s.key.clone()).collect();
                if let Some(missing) = problem(&name, &key, &others, &text) {
                    self.error.set_text(&missing);
                    return false;
                }
                let Some(old) = data.refinements.get(j).map(|s| s.name.clone()) else { return false };
                if data.remote_default == RemoteDefault::Named(old) {
                    data.remote_default = RemoteDefault::Named(name.clone()); // follow a rename
                }
                let s = &mut data.refinements[j];
                (s.name, s.key, s.apps, s.prompt) = (name, key, self.apps.text().trim().to_string(), text);
            }
        }
        if let Err(err) = kept.and_then(|()| self.write()) {
            dictate_core::log!("refinements: can't save: {err}");
            self.error.set_text(&format!("Couldn't save it: {err}."));
            return false;
        }
        self.rebuild(i);
        self.saved.set_text("Saved");
        true
    }

    fn remove(&self) {
        let i = self.i.get();
        if i < FIXED || i - FIXED >= self.data.borrow().refinements.len() {
            return;
        }
        fresh_defaults(&mut self.data.borrow_mut(), &refinements::load(&self.folder));
        self.data.borrow_mut().refinements.remove(i - FIXED);
        if let Err(err) = self.write() {
            dictate_core::log!("refinements: can't save: {err}");
        }
        self.rebuild(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refinement(name: &str, key: &str, default: bool) -> Refinement {
        Refinement { name: name.into(), key: key.into(), default, ..Refinement::default() }
    }

    #[test]
    fn a_refinement_needs_a_name_a_free_letter_and_a_description() {
        let others = ["c".to_string()];
        assert_eq!(problem("", "x", &others, "p").as_deref(), Some("Give the refinement a name."));
        assert_eq!(problem("Loud", "", &others, "p").as_deref(), Some("Choose a letter A–Z."));
        assert_eq!(problem("Loud", "1", &others, "p").as_deref(), Some("Choose a letter A–Z."));
        assert_eq!(problem("Loud", "é", &others, "p").as_deref(), Some("Choose a letter A–Z."));
        assert_eq!(problem("Loud", "c", &others, "p").as_deref(), Some("C is already used by another refinement."));
        assert_eq!(problem("Loud", "l", &others, "").as_deref(), Some("Describe the refinement."));
        assert_eq!(problem("Loud", "l", &others, "p"), None);
    }

    #[test]
    fn saving_keeps_the_defaults_chosen_elsewhere_meanwhile() {
        let mut mine = Refinements {
            cleanup: "mine".into(),
            refinements: vec![refinement("Chat", "c", true), refinement("Mail", "m", false), refinement("New refinement", "", false)],
            remote_default: RemoteDefault::Same,
        };
        let file = Refinements {
            cleanup: "the file's".into(),
            refinements: vec![refinement("Chat", "c", false), refinement("Mail", "m", true)],
            remote_default: RemoteDefault::Named("Chat".into()),
        };

        fresh_defaults(&mut mine, &file);

        let defaults: Vec<&str> = mine.refinements.iter().filter(|r| r.default).map(|r| r.name.as_str()).collect();
        assert_eq!(defaults, ["Mail"]);
        assert_eq!(mine.remote_default, RemoteDefault::Named("Chat".into()));
        assert_eq!((mine.cleanup.as_str(), mine.refinements.len()), ("mine", 3)); // (only the defaults are taken)
    }

    #[test]
    fn only_the_cleanup_and_the_live_summary_can_be_reset_to_a_default() {
        assert!(default_text(0).is_some_and(|text| text.contains("Make the minimal edits")));
        assert!(default_text(2).is_some());
        assert!(default_text(1).is_none() && default_text(3).is_none());
    }
}
