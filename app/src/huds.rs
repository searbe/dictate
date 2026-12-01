//! HUDs: a moment's question or notice, on one card (docs/design/DESIGN.md, "HUD card"): the refinement picker
//! after Alt, the alert that a transcript's been paused for being quiet, the reminder that one is still being
//! recorded, what's waiting for the graphics card, and the questions a page asks over its window (the
//! confirmations, saving changes, naming a voice).
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use chrono::NaiveDateTime;
use dictate_core::refinements::{self, Refinement};
use dictate_core::{transcripts, waiting};
use gdk_x11::{X11Display, X11Surface};
use gtk::prelude::*;
use gtk::{gdk, glib};

use crate::app::App;
use crate::design::{self as d, Btn, Hud, Kind, Rect, Text};
use crate::xwin;

pub const STOP_WAYS: [&str; 3] = [
    "Stop, in Transcripts (click the capsule to open it)",
    "Hold Ctrl and tap Win twice",
    "Stop transcribing, in the capsule's menu",
];

/// (heading, what's happening) of the reminder that a transcript is still being recorded. why: "closed".
pub fn reminder_text(_why: &str, _minutes: i64) -> (String, String) {
    (
        "Still transcribing".into(),
        "Closing the window doesn't stop it: everything said through this computer's speakers and microphone is still \
         being written down."
            .into(),
    )
}

pub fn paused_text(minutes: i64) -> (String, String) {
    (
        "Transcript paused".into(),
        format!(
            "Nothing has been transcribed for {minutes} minutes, so the transcript has been paused. Resume it if the call \
             is still going: nothing said is written down until you do."
        ),
    )
}

/// Words that wrap at whatever width their card gives them. (max_chars 1: they never widen it. The widths in
/// characters that GTK 3 was given make a GTK 4 card wider than the width it's asked to be.)
fn wrapped(words: &str, kind: &str) -> gtk::Label {
    d::text_with(words, kind, Text { wrap: true, max_chars: 1, ..Text::default() })
}

/// A HUD's window, without keeping it: what's here is held by the window's own buttons and keys, and a window
/// they held would never be let go.
type Win = glib::WeakRef<gtk::Window>;

fn close(win: &Win) {
    if let Some(win) = win.upgrade() {
        win.destroy();
    }
}

fn is_open(win: &Win) -> bool {
    win.upgrade().is_some_and(|win| win.is_mapped())
}

/// gone() once the window's closed, however it was. (Not on its "destroy": GTK 4 says that only when nothing
/// holds the window any more, which may be later, or never.)
fn when_gone(win: &gtk::Window, gone: impl Fn() + 'static) {
    win.connect_unrealize(move |_| gone());
}

// --- the refinement picker (after Ctrl+Win with Alt tapped) ---

/// What a key does in the picker.
#[derive(Debug, PartialEq)]
enum Pressed {
    AsIs,
    Refinement(usize), // which of the refinements shown
    Nothing,
}

/// key: its name, as GDK gives it ("Return", "m", "M").
fn pressed(key: &str, refinements: &[Refinement]) -> Pressed {
    if key == "Return" || key == "KP_Enter" {
        return Pressed::AsIs;
    }
    let letter = key.to_lowercase();
    refinements.iter().position(|refinement| refinement.key == letter).map_or(Pressed::Nothing, Pressed::Refinement)
}

/// After Alt without a refinement's letter: shows the cleaned-up text, then calls chosen(refinement, paste):
/// refinement is None for "Paste as is", paste is false after Esc (the text is kept in history and on the
/// clipboard only). on_new() opens Refinements to add one.
pub struct RefinementPicker {
    win: Win,
    data: PathBuf,
    choices: gtk::Box,
    refinements: RefCell<Vec<Refinement>>,
    chosen: Box<dyn Fn(Option<Refinement>, bool)>,
    done: Cell<bool>,
}

impl RefinementPicker {
    pub fn show(app: &Rc<App>, text: &str, chosen: impl Fn(Option<Refinement>, bool) + 'static, on_new: impl Fn() + 'static) {
        RefinementPicker::open(app, text, chosen, on_new);
    }

    fn open(
        app: &Rc<App>, text: &str, chosen: impl Fn(Option<Refinement>, bool) + 'static, on_new: impl Fn() + 'static,
    ) -> Rc<RefinementPicker> {
        let hud = Hud::new("Refine", 420, None, false);
        hud.heading("Pick a refinement", Some("refinements"), false);
        let quote = d::classes(gtk::Box::new(gtk::Orientation::Horizontal, 0), &["quote"]);
        let said = d::text_with(text, "body", Text { wrap: true, max_chars: 56, selectable: true, ..Text::default() });
        said.set_focusable(false); // (else it opens with its text selected)
        said.set_hexpand(true);
        quote.append(&said);
        hud.card.append(&quote);
        let choices = gtk::Box::new(gtk::Orientation::Vertical, 2);
        hud.card.append(&choices);
        let picker = Rc::new(RefinementPicker {
            win: hud.win.downgrade(),
            data: app.data.clone(),
            choices,
            refinements: RefCell::new(Vec::new()),
            chosen: Box::new(chosen),
            done: Cell::new(false),
        });
        picker.refresh();

        let escaped = picker.clone();
        hud.on_escape(move || escaped.choose(None, false));
        // Before whatever in it has the keyboard: Enter pastes as it is even with a refinement's button focused.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let typed = picker.clone();
        keys.connect_key_pressed(move |_, key, _, _| {
            let name = key.name().unwrap_or_default();
            let found = pressed(&name, &typed.refinements.borrow());
            match found {
                Pressed::AsIs => typed.choose(None, true),
                Pressed::Refinement(which) => {
                    let refinement = typed.refinements.borrow().get(which).cloned();
                    typed.choose(refinement, true);
                }
                Pressed::Nothing => {}
            }
            glib::Propagation::Proceed
        });
        hud.win.add_controller(keys);
        // Closed some other way (the window manager's close): as Escape, so what was said is still kept.
        let closed = picker.clone();
        when_gone(&hud.win, move || closed.choose(None, false));

        // New refinement…: the text is kept without being pasted (as Escape), and Refinements opens to add one.
        let adding = picker.clone();
        let new = d::button_with("New refinement…", Kind::Quiet, Btn { icon: Some("plus"), ..Btn::default() }, move || {
            adding.choose(None, false);
            on_new();
        });
        let pasting = picker.clone();
        let paste = d::button_with("Paste as is", Kind::Primary, Btn { keyhint: Some("Enter"), ..Btn::default() }, move || {
            pasting.choose(None, true)
        });
        let foot = hud.buttons(&[&paste]);
        foot.set_halign(gtk::Align::Fill);
        paste.set_hexpand(true);
        paste.set_halign(gtk::Align::End);
        let hint = d::text("Esc copies only", "caption");
        hint.set_margin_start(8);
        hint.set_margin_end(8);
        foot.prepend(&hint);
        foot.prepend(&new);
        hud.show(None);
        picker
    }

    /// The refinements there are now, each with its key's badge.
    fn refresh(self: &Rc<Self>) {
        while let Some(child) = self.choices.first_child() {
            self.choices.remove(&child);
        }
        let all = refinements::load(&self.data).refinements;
        for refinement in &all {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.append(&d::key_badge(&refinement.key));
            let name = gtk::Label::builder().label(refinement.name.as_str()).xalign(0.0).hexpand(true).build();
            row.append(&name);
            let choice = d::classes(gtk::Button::new(), &["choice"]);
            choice.set_child(Some(&row));
            // (weak: the picker holds these buttons)
            let (picker, refinement) = (Rc::downgrade(self), refinement.clone());
            choice.connect_clicked(move |_| drop(picker.upgrade().map(|picker| picker.choose(Some(refinement.clone()), true))));
            self.choices.append(&choice);
        }
        self.refinements.replace(all);
    }

    /// Once: close it, and say what was chosen.
    fn choose(&self, refinement: Option<Refinement>, paste: bool) {
        if self.done.replace(true) {
            return;
        }
        close(&self.win);
        (self.chosen)(refinement, paste);
    }
}

// --- still transcribing ---

/// Back above the other windows, without the keyboard. (GTK 4 can't raise a window: X11 is asked.)
fn raise(win: &gtk::Window) {
    let Some(surface) = win.surface().and_then(|surface| surface.downcast::<X11Surface>().ok()) else { return };
    let Ok(display) = surface.display().downcast::<X11Display>() else { return };
    unsafe {
        let display: *mut x11::xlib::Display = display.xdisplay().cast();
        x11::xlib::XRaiseWindow(display, surface.xid());
        x11::xlib::XFlush(display);
    }
}

/// The alert that the transcript's been paused for being quiet, with Resume and Stop now: beside the capsule, or
/// in the middle of the screen, above other windows. Only those close it (or close(), once it's resumed some
/// other way): not Escape, nor the window manager; if it's closed anyway, that's taken as Stop now.
pub struct Paused {
    win: Win,
    closed: Rc<Cell<bool>>,
    dictating: gtk::Label,
}

impl Paused {
    /// beside: where the capsule is on screen, or None.
    pub fn show(heading: &str, body: &str, beside: Option<Rect>, on_resume: impl Fn() + 'static, on_stop: impl Fn() + 'static) -> Rc<Paused> {
        let hud = Hud::new(heading, 400, None, true);
        hud.on_escape(|| ());
        hud.win.connect_close_request(|_| glib::Propagation::Stop);
        let (closed, on_stop) = (Rc::new(Cell::new(false)), Rc::new(on_stop));
        let (shut, stop) = (closed.clone(), on_stop.clone());
        when_gone(&hud.win, move || {
            if !shut.get() {
                stop();
            }
        });
        hud.heading(heading, Some("pause"), true);
        hud.card.append(&wrapped(body, "body"));
        let dictating = wrapped("You pressed Ctrl+Win to dictate. Resume or stop this transcript first.", "strong");
        let dictating = d::classes(dictating, &["warning-text"]);
        dictating.set_visible(false);
        hud.card.append(&dictating);
        let paused = Rc::new(Paused { win: hud.win.downgrade(), closed, dictating });
        let (stopping, resuming) = (paused.clone(), paused.clone());
        hud.buttons(&[
            &d::button("Stop now", Kind::Secondary, move || {
                stopping.close();
                on_stop();
            }),
            &d::button("Resume", Kind::Primary, move || {
                resuming.close();
                on_resume();
            }),
        ]);
        hud.show(beside);
        paused
    }

    /// Back above other windows, without taking the keyboard from what you're typing in (unless focus).
    pub fn bring_up(&self, focus: bool) {
        let Some(win) = self.win.upgrade() else { return };
        xwin::keep_above(&win, true, true);
        if focus {
            win.present();
        } else {
            raise(&win);
        }
    }

    /// Ctrl+Win was pressed: say a choice is needed before dictating.
    pub fn asked_to_dictate(&self) {
        self.dictating.set_visible(true);
    }

    pub fn close(&self) {
        if !self.closed.replace(true) {
            close(&self.win);
        }
    }

    pub fn is_open(&self) -> bool {
        is_open(&self.win)
    }
}

/// A HUD beside the capsule: the calls whose final summary is waiting for the graphics card, and for how long,
/// with Use the CPU (slower) and Keep waiting.
pub struct WaitingForGpu {
    win: Win,
}

impl WaitingForGpu {
    /// calls: (when it started, seconds waited) of each; beside: where the capsule is on screen.
    pub fn show(calls: Vec<(NaiveDateTime, f64)>, beside: Rect, on_cpu: impl Fn() + 'static) -> Rc<WaitingForGpu> {
        let hud = Hud::new(waiting::POPUP, 400, None, false);
        hud.heading(waiting::POPUP, Some("hourglass"), false);
        hud.card.append(&wrapped(&waiting::explanation(calls.len()), "body"));
        for (when, seconds) in calls {
            hud.card.append(&wrapped(&waiting::line(when, seconds), "small"));
        }
        hud.card.append(&wrapped(waiting::QUESTION, "body"));
        let (keeping, using) = (hud.win.downgrade(), hud.win.downgrade());
        hud.buttons(&[
            &d::button(waiting::KEEP_WAITING, Kind::Secondary, move || close(&keeping)),
            &d::button(waiting::USE_CPU, Kind::Primary, move || {
                close(&using);
                on_cpu();
            }),
        ]);
        hud.show(Some(beside));
        Rc::new(WaitingForGpu { win: hud.win.downgrade() })
    }

    pub fn close(&self) {
        close(&self.win);
    }

    pub fn is_open(&self) -> bool {
        is_open(&self.win)
    }
}

/// A HUD beside the capsule saying a call is still being transcribed, with a picture of the capsule as it looks
/// while it is, every way to stop, and Stop now / Keep going.
pub struct StillTranscribing {
    win: Win,
}

impl StillTranscribing {
    /// beside: where the capsule is on screen.
    pub fn show(why: &str, minutes: i64, picture: Option<gdk::Texture>, beside: Rect, on_stop: impl Fn() + 'static) -> Rc<StillTranscribing> {
        let (heading, body) = reminder_text(why, minutes);
        let hud = Hud::new("Still transcribing", 400, None, true);
        hud.heading(&heading, Some("warning"), true);
        hud.card.append(&wrapped(&body, "body"));
        let icon = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        if let Some(picture) = picture {
            let capsule = gtk::Picture::for_paintable(&picture);
            capsule.set_can_shrink(false);
            capsule.set_halign(gtk::Align::Start);
            capsule.set_valign(gtk::Align::Center);
            icon.append(&capsule);
        }
        let means = wrapped("This capsule means it's transcribing. Click it to see the transcript.", "small");
        means.set_hexpand(true);
        icon.append(&means);
        hud.card.append(&icon);
        let ways = gtk::Box::new(gtk::Orientation::Vertical, 4);
        ways.append(&d::text("To stop it:", "field-label"));
        for way in STOP_WAYS {
            ways.append(&wrapped(&format!("•  {way}"), "small"));
        }
        hud.card.append(&ways);
        let (keeping, stopping) = (hud.win.downgrade(), hud.win.downgrade());
        hud.buttons(&[
            &d::button("Keep going", Kind::Secondary, move || close(&keeping)),
            &d::button("Stop now", Kind::Primary, move || {
                on_stop();
                close(&stopping);
            }),
        ]);
        hud.show(Some(beside));
        Rc::new(StillTranscribing { win: hud.win.downgrade() })
    }

    pub fn close(&self) {
        close(&self.win);
    }

    pub fn is_open(&self) -> bool {
        is_open(&self.win)
    }
}

// --- questions a page asks, over its window (answered later: then() is called once, with the answer) ---

/// A HUD card over a window, which waits for it: it has the class "dialog" (how the tests find the question
/// that's open). answer(value) closes it and gives value to then; Escape, or closing it some other way, answers
/// cancelled.
struct Question<T> {
    hud: Hud,
    parent: gtk::Window,
    answer: Rc<dyn Fn(T)>,
}

impl<T: Clone + 'static> Question<T> {
    fn new(parent: &impl IsA<gtk::Window>, title: &str, cancelled: T, then: impl FnOnce(T) + 'static) -> Question<T> {
        let parent = parent.clone().upcast::<gtk::Window>();
        let hud = Hud::new(title, 360, Some(&parent), false);
        hud.win.add_css_class("dialog");
        let then: Rc<RefCell<Option<Box<dyn FnOnce(T)>>>> = Rc::new(RefCell::new(Some(Box::new(then))));
        let (asked, win) = (then.clone(), hud.win.downgrade());
        let answer: Rc<dyn Fn(T)> = Rc::new(move |value| {
            let Some(then) = asked.take() else { return };
            close(&win); // (gone before the answer's acted on: that may ask something else)
            then(value);
        });
        let (escaped, nothing) = (answer.clone(), cancelled.clone());
        hud.on_escape(move || escaped(nothing.clone()));
        when_gone(&hud.win, move || {
            if let Some(then) = then.take() {
                then(cancelled.clone());
            }
        });
        Question { hud, parent, answer }
    }

    /// The question, and a line under it.
    fn words(&self, question: &str, detail: &str) {
        self.hud.card.append(&wrapped(question, "title"));
        self.hud.card.append(&wrapped(detail, "small"));
    }

    /// A button that answers with what value() gives when it's clicked.
    fn button(&self, label: &str, kind: Kind, value: impl Fn() -> T + 'static) -> gtk::Button {
        let answer = self.answer.clone();
        d::button(label, kind, move || answer(value()))
    }

    /// Its buttons (the safe choice first, the primary last), and show it over the middle of its window. Enter
    /// takes default, which has the keyboard unless focus is given (an input) to have it; with neither, the
    /// first button (the safe choice) has it.
    fn finish(self, buttons: &[&gtk::Button], default: Option<&gtk::Button>, focus: Option<&gtk::Widget>) {
        let win = &self.hud.win;
        self.hud.buttons(buttons);
        if let Some(default) = default {
            win.set_default_widget(Some(default));
            // (Enter on a focused button or in an input is theirs, and doesn't get here)
            let keys = gtk::EventControllerKey::new();
            let takes = default.clone();
            keys.connect_key_pressed(move |_, key, _, _| {
                if key != gdk::Key::Return && key != gdk::Key::KP_Enter {
                    return glib::Propagation::Proceed;
                }
                takes.emit_clicked();
                glib::Propagation::Stop
            });
            win.add_controller(keys);
        }
        let first = buttons.first().map(|button| (*button).clone().upcast::<gtk::Widget>());
        let focused = focus.cloned().or(default.map(|button| button.clone().upcast())).or(first);
        gtk::prelude::GtkWindowExt::set_focus(win, focused.as_ref());
        WidgetExt::realize(win);
        xwin::hints(win, "DIALOG", false, true);
        // (a window that's only just been opened has no size yet: then, the middle of the screen)
        match xwin::position(&self.parent).filter(|_| self.parent.width() > 0) {
            Some((x, y)) => {
                let scale = win.scale_factor();
                let (_, width, ..) = win.measure(gtk::Orientation::Horizontal, -1);
                let (_, height, ..) = win.measure(gtk::Orientation::Vertical, width);
                let (across, down) = ((self.parent.width() - width) * scale / 2, (self.parent.height() - height) * scale / 2);
                xwin::move_to(win, (x + across).max(0), (y + down).max(0));
            }
            None => d::place_centred(win),
        }
        win.present();
        xwin::hints(win, "DIALOG", false, true); // (GTK writes its own as it shows a window: these, after)
    }
}

/// Ask before something that can't be undone: question, detail, and the button that does it (action, e.g.
/// "Delete all", in danger red), beside Cancel. then(true) if it's chosen.
pub fn confirm(parent: &impl IsA<gtk::Window>, question: &str, detail: &str, action: &str, then: impl FnOnce(bool) + 'static) {
    let asked = Question::new(parent, question, false, then);
    asked.words(question, detail);
    let (cancel, act) = (asked.button("Cancel", Kind::Secondary, || false), asked.button(action, Kind::Danger, || true));
    asked.finish(&[&cancel, &act], None, None);
}

/// Say something that needs no answer but OK.
pub fn message(parent: &impl IsA<gtk::Window>, heading: &str, detail: &str) {
    let said = Question::new(parent, heading, (), |()| ());
    said.words(heading, detail);
    let ok = said.button("OK", Kind::Primary, || ());
    said.finish(&[&ok], Some(&ok), None);
}

/// Ask before unsaved changes to name are lost: Save, Don't save, or Cancel. then(Some(true)): save them;
/// Some(false): discard them; None: go back to them (Cancel, Escape).
pub fn ask_save(parent: &impl IsA<gtk::Window>, name: &str, then: impl FnOnce(Option<bool>) + 'static) {
    let question = format!("Save your changes to {name}?");
    let asked = Question::new(parent, &question, None, then);
    asked.words(&question, "They haven't been saved yet.");
    let cancel = asked.button("Cancel", Kind::Secondary, || None);
    let discard = asked.button("Don't save", Kind::Secondary, || Some(false));
    let save = asked.button("Save", Kind::Primary, || Some(true));
    asked.finish(&[&cancel, &discard, &save], Some(&save), None);
}

/// What the name box starts with: the voice's name, unless it has none yet ("Speaker 2").
fn suggested(label: &str) -> &str {
    if label.starts_with("Speaker ") { "" } else { label }
}

/// The name that was typed, tidied; None if there's nothing left of it.
fn named(typed: &str) -> Option<String> {
    Some(transcripts::clean_name(typed)).filter(|name| !name.is_empty())
}

/// Ask what the voice shown as label is called (remembers: whether naming it remembers the voice for later
/// transcripts). then(Some(name)), or None if it was cancelled or no name was given.
pub fn ask_name(parent: &impl IsA<gtk::Window>, label: &str, remembers: bool, then: impl FnOnce(Option<String>) + 'static) {
    let question = format!("Who is {label}?");
    let asked = Question::new(parent, &question, None, then);
    asked.hud.card.append(&d::text(&question, "title"));
    let entry = gtk::Entry::builder().placeholder_text("Name").activates_default(true).text(suggested(label)).build();
    asked.hud.card.append(&entry);
    let what = if remembers {
        "Dictate will remember this voice and name it in later transcripts."
    } else {
        "Naming two voices the same makes them one person."
    };
    asked.hud.card.append(&wrapped(what, "small"));
    let cancel = asked.button("Cancel", Kind::Secondary, || None);
    let typed = entry.clone();
    let rename = asked.button("Rename", Kind::Primary, move || named(&typed.text()));
    asked.finish(&[&cancel, &rename], Some(&rename), Some(entry.upcast_ref()));
}

/// `dictate --shot hud:<name> out.png`: the HUD called name (picker, paused, asked, waiting, still, confirm,
/// message, save or name) with sample content, for looking at it. Its window.
pub fn sample(app: &Rc<App>, name: &str) -> Option<gtk::Window> {
    let beside = app.capsule.rect();
    let at = |day: u32, hour: u32, minute: u32| chrono::NaiveDate::from_ymd_opt(2026, 10, day)?.and_hms_opt(hour, minute, 0);
    let win = match name {
        "picker" => {
            let said = "So for the release, we need to fix the login bug, write the release notes, and then tell marketing.";
            RefinementPicker::open(app, said, |_, _| (), || ()).win.clone()
        }
        "paused" | "asked" => {
            let (heading, body) = paused_text(10);
            let paused = Paused::show(&heading, &body, Some(beside), || (), || ());
            if name == "asked" {
                paused.asked_to_dictate();
            }
            paused.win.clone()
        }
        "waiting" => WaitingForGpu::show(vec![(at(20, 9, 30)?, 760.0), (at(20, 14, 5)?, 40.0)], beside, || ()).win.clone(),
        "still" => StillTranscribing::show("closed", 10, app.capsule.picture(), beside, || ()).win.clone(),
        _ => {
            app.open_hub("dictations", true, crate::hub::Args::default());
            let parent = app.hub.borrow().as_ref().map(|hub| hub.win.clone())?;
            match name {
                "confirm" => confirm(&parent, "Delete all 12 dictations and their recordings?", "This can't be undone.", "Delete all", |_| ()),
                "message" => message(&parent, "Couldn't change Claude Code's settings", "The file can't be written: ~/.claude.json"),
                "save" => ask_save(&parent, "Email", |_| ()),
                "name" => ask_name(&parent, "Speaker 2", true, |_| ()),
                _ => return None,
            }
            return gtk::Window::list_toplevels().into_iter().filter_map(|w| w.downcast::<gtk::Window>().ok()).find(|w| w.has_css_class("dialog"));
        }
    };
    win.upgrade()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refinement(name: &str, key: &str) -> Refinement {
        Refinement { name: name.into(), key: key.into(), apps: String::new(), prompt: String::new(), default: false }
    }

    #[test]
    fn enter_in_the_picker_pastes_as_it_is() {
        let all = [refinement("Chat", "c"), refinement("Mail", "m")];
        assert_eq!(pressed("Return", &all), Pressed::AsIs);
        assert_eq!(pressed("KP_Enter", &all), Pressed::AsIs);
    }

    #[test]
    fn a_refinements_letter_in_the_picker_chooses_it_in_either_case() {
        let all = [refinement("Chat", "c"), refinement("Mail", "m")];
        assert_eq!(pressed("m", &all), Pressed::Refinement(1));
        assert_eq!(pressed("C", &all), Pressed::Refinement(0));
    }

    #[test]
    fn any_other_key_in_the_picker_does_nothing() {
        let all = [refinement("Chat", "c")];
        assert_eq!(pressed("z", &all), Pressed::Nothing);
        assert_eq!(pressed("Tab", &all), Pressed::Nothing);
        assert_eq!(pressed("m", &[]), Pressed::Nothing);
    }

    #[test]
    fn the_paused_alert_says_how_long_nothing_was_transcribed() {
        let (heading, body) = paused_text(10);
        assert_eq!(heading, "Transcript paused");
        assert!(body.starts_with("Nothing has been transcribed for 10 minutes, so the transcript has been paused."));
    }

    #[test]
    fn the_reminder_says_closing_the_window_does_not_stop_it() {
        let (heading, body) = reminder_text("closed", 10);
        assert_eq!(heading, "Still transcribing");
        assert!(body.starts_with("Closing the window doesn't stop it:"));
    }

    #[test]
    fn a_voice_with_a_name_is_offered_it_and_one_without_is_not() {
        assert_eq!(suggested("Sarah"), "Sarah");
        assert_eq!(suggested("Speaker 2"), "");
    }

    #[test]
    fn a_name_is_tidied_and_an_empty_one_is_no_name() {
        assert_eq!(named("  **Sarah**: "), Some("Sarah".to_string()));
        assert_eq!(named("   "), None);
    }
}
