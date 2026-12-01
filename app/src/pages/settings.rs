//! The Settings page: everything that's otherwise in the capsule's menu, in one place.
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use dictate_core::microphone::Mic;
use dictate_core::refinements::{self, RemoteDefault};
use dictate_core::settings::{KEEP_AUDIO, REMOTE_MODES};
use dictate_core::sharing::ClaudeCode;
use dictate_core::{capture, log};
use gtk::glib;
use gtk::prelude::*;
use serde_json::json;

use crate::app::App;
use crate::design as d;
use crate::hub::{Args, Hub, Page};
use crate::huds;

const NO_REFINEMENT: &str = "None (cleanup only)";
const CLAUDE_FAILED: &str = "Couldn't change Claude Code's settings";

/// What the microphones' rows show: the one recorded, those connected, and the order they're preferred in.
type Shown = (Option<String>, Vec<Mic>, Vec<Mic>);

/// A microphone's row: what it's called, whether it's there, and which of its buttons can be used.
#[derive(Debug, PartialEq)]
struct MicRow {
    title: String,
    state: &'static str,
    label: String, // as its buttons' tooltips name it
    up: bool,
    down: bool,
    forget: bool,
}

/// A row for each microphone seen, in the order they're preferred, with buttons to move it up or down, and to
/// forget one that isn't connected.
fn microphone_rows(order: &[Mic], connected: &[Mic], current: Option<&str>) -> Vec<MicRow> {
    let rows = order.iter().enumerate().map(|(i, (name, label))| {
        let there = connected.iter().find(|(known, _)| known == name);
        MicRow {
            title: there.map_or(label, |(_, described)| described).clone(),
            state: if current == Some(name.as_str()) { "In use" } else if there.is_some() { "Connected" } else { "Not connected" },
            label: label.clone(),
            up: i > 0,
            down: i + 1 < order.len(),
            forget: there.is_none(),
        }
    });
    rows.collect()
}

/// The order with the microphone at i moved up (by -1) or down (by 1).
fn moved(order: &[Mic], i: usize, by: isize) -> Vec<Mic> {
    let mut new = order.to_vec();
    let to = i.checked_add_signed(by).filter(|to| *to < new.len());
    if let (Some(to), true) = (to, i < new.len()) {
        let mic = new.remove(i);
        new.insert(to, mic);
    }
    new
}

/// A dropdown of options (value, label) of any kind, with the one at current chosen; changed(value) when
/// another is.
fn choice<T: 'static>(options: Vec<(T, String)>, current: usize, changed: impl Fn(&T) + 'static) -> gtk::DropDown {
    let numbers: Vec<String> = (0..options.len()).map(|i| i.to_string()).collect();
    let (values, labels): (Vec<T>, Vec<String>) = options.into_iter().unzip();
    let pairs: Vec<(&str, &str)> = numbers.iter().zip(&labels).map(|(number, label)| (number.as_str(), label.as_str())).collect();
    d::combo(&pairs, &current.to_string(), move |number| {
        if let Some(value) = number.parse::<usize>().ok().and_then(|at| values.get(at)) {
            changed(value);
        }
    })
}

/// Everything that's otherwise in the menu, in one place.
pub struct SettingsPage {
    app: Rc<App>,
    hub: Weak<Hub>,
    me: Weak<SettingsPage>,
    widget: gtk::Box,
    body: gtk::Box,
    mics: RefCell<Option<gtk::Box>>,     // the microphones' rows,
    mics_shown: RefCell<Option<Shown>>, // and what they show
}

pub fn new(app: &Rc<App>, hub: &Rc<Hub>) -> Rc<dyn Page> {
    let widget = d::page_box();
    widget.append(&d::page_header("Settings", &[], None, Some(640)));
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.set_margin_start(24);
    body.set_margin_end(24);
    widget.append(&d::scrolled(&d::Clamp::new(&body, 640), false));
    Rc::new_cyclic(|me| SettingsPage {
        app: app.clone(),
        hub: Rc::downgrade(hub),
        me: me.clone(),
        widget,
        body,
        mics: RefCell::new(None),
        mics_shown: RefCell::new(None),
    })
}

impl SettingsPage {
    fn claude(&self) -> ClaudeCode {
        ClaudeCode { data: self.app.data.clone(), ..ClaudeCode::here() }
    }

    /// Say that Claude Code's settings couldn't be changed, and why.
    fn say(&self, err: &std::io::Error) {
        if let Some(hub) = self.hub.upgrade() {
            huds::message(&hub.win, CLAUDE_FAILED, &err.to_string());
        }
    }

    fn title(&self, title: &str) {
        let first = self.body.first_child().is_none();
        let heading = d::classes(gtk::Label::builder().label(title).xalign(0.0).margin_top(if first { 8 } else { 24 }).margin_bottom(4).build(), &["title"]);
        self.body.append(&heading);
    }

    fn row(&self, title: &str, description: &str, control: &impl IsA<gtk::Widget>) {
        self.body.append(&d::setting_row(title, Some(description), control));
        self.body.append(&d::hairline(false));
    }

    fn build(&self) {
        while let Some(kid) = self.body.first_child() {
            self.body.remove(&kid);
        }
        let app = &self.app;
        let data = app.data.clone();
        let all = refinements::load(&data);
        let names: Vec<String> = all.refinements.iter().map(|r| r.name.clone()).collect();
        let here = all.default(false).map(|r| r.name.clone());
        let (refine, keep_audio, keep_calls, remote_mode, share) = {
            let cfg = app.settings.borrow();
            (cfg.refine(), cfg.keep_audio_hours(), cfg.keep_call_hours(), cfg.remote_mode(), cfg.share_with_claude())
        };

        self.title("Dictation");
        let setting = app.clone();
        self.row(
            "Refine text",
            "Cleanup, then the refinement for the app you're dictating into (or the default), with a local model. Off \
             pastes exactly what was heard; Alt still picks a refinement.",
            &d::switch(refine, move |on| setting.set_refine(on)),
        );
        let mut defaults: Vec<(Option<String>, String)> = vec![(None, NO_REFINEMENT.into())];
        defaults.extend(names.iter().map(|name| (Some(name.clone()), name.clone())));
        let chosen = defaults.iter().position(|(value, _)| *value == here).unwrap_or(0);
        let folder = data.clone();
        self.row(
            "Default refinement",
            "Applied after cleanup to every dictation that no app's refinement matches.",
            &choice(defaults, chosen, move |name| {
                if let Err(err) = refinements::set_default(&folder, name.as_deref()) {
                    log!("settings: couldn't save the default refinement: {err}");
                }
            }),
        );

        self.title("Microphone");
        let explained = d::text_with("Dictate records the first of these that's connected.", "small", d::Text { wrap: true, ..Default::default() });
        explained.set_margin_bottom(8);
        self.body.append(&explained);
        let mics = gtk::Box::new(gtk::Orientation::Vertical, 0); // (a new one: empty)
        self.body.append(&mics);
        *self.mics.borrow_mut() = Some(mics);
        *self.mics_shown.borrow_mut() = None;
        self.show_mics();

        self.title("Recordings");
        let keeping = |hours: Option<f64>| {
            let options: Vec<(Option<f64>, String)> = KEEP_AUDIO.iter().map(|(hours, label)| (hours.map(f64::from), label.to_string())).collect();
            let chosen = options.iter().position(|(value, _)| *value == hours).unwrap_or(0);
            (options, chosen)
        };
        let (options, chosen) = keeping(keep_audio);
        let setting = app.clone();
        self.row(
            "Keep dictation recordings",
            "How long each dictation's audio is kept, to play back from Dictations. Its text is kept until you delete it.",
            &choice(options, chosen, move |hours| setting.set_keep_audio(*hours)),
        );
        let (options, chosen) = keeping(keep_calls);
        let setting = app.clone();
        self.row(
            "Keep transcript recordings",
            "How long a transcript's audio is kept, to play back from Transcripts. The transcript is kept until you \
             delete it.",
            &choice(options, chosen, move |hours| setting.set_keep_calls(*hours)),
        );

        self.title("Another computer");
        let modes: Vec<(&str, String)> = REMOTE_MODES.iter().map(|(mode, label)| (*mode, label.to_string())).collect();
        let chosen = modes.iter().position(|(mode, _)| *mode == remote_mode).unwrap_or(0);
        let setting = app.clone();
        self.row(
            "When it has the keyboard",
            "When your keyboard controls another computer (Synergy and similar).",
            &choice(modes, chosen, move |mode| setting.update_settings(json!({"remote_mode": mode}))),
        );
        let mut theirs = vec![(RemoteDefault::Same, "Same as here".to_string()), (RemoteDefault::CleanupOnly, NO_REFINEMENT.to_string())];
        theirs.extend(names.iter().map(|name| (RemoteDefault::Named(name.clone()), name.clone())));
        // (a refinement since deleted: none)
        let chosen = theirs.iter().position(|(value, _)| *value == all.remote_default).unwrap_or(1);
        let folder = data.clone();
        self.row(
            "Default refinement there",
            "Its apps can't be seen from here, so this is used for everything.",
            &choice(theirs, chosen, move |choice| {
                if let Err(err) = refinements::set_remote_default(&folder, choice.clone()) {
                    log!("settings: couldn't save the other computer's default refinement: {err}");
                }
            }),
        );

        self.title("Claude Code");
        let claude = self.claude();
        let toggling = self.me.clone();
        let small = d::Btn { small: true, ..Default::default() };
        self.row(
            "/meeting-notes",
            "A skill for every Claude Code session: you or Claude can use it to ask Dictate for transcripts about \
             something, and you choose which to share, if any. Installing it also turns on the block below.",
            &d::button_with(if claude.skill_installed() { "Remove" } else { "Install" }, d::Kind::Secondary, small, move || {
                drop(toggling.upgrade().map(|page| page.toggle_skill()))
            }),
        );
        let setting = app.clone();
        self.row(
            "Let Claude Code ask for transcripts",
            "Each time, a window here asks which to share. Off: every request is refused without asking.",
            &d::switch(share, move |on| setting.update_settings(json!({"share_with_claude": on}))),
        );
        let blocking = self.me.clone();
        self.row(
            "Block Claude Code from reading Dictate's files",
            "So transcripts reach it only through that window: its file tools and commands like cat can't open them (a \
             program that opens files itself still could). Turn off only to develop Dictate with Claude Code.",
            &d::switch(claude.blocked(), move |on| drop(blocking.upgrade().map(|page| page.set_blocked(on)))),
        );

        self.title("Startup");
        self.row(
            "Run at startup",
            "Start Dictate when you log in.",
            &d::switch(capture::autostart_enabled(), |on| {
                if capture::autostart_enabled() != on {
                    if let Err(err) = capture::set_autostart(on) {
                        log!("settings: couldn't change whether Dictate runs at startup: {err}");
                    }
                }
            }),
        );
    }

    fn toggle_skill(&self) {
        let claude = self.claude();
        if claude.skill_installed() {
            claude.remove_skill();
        } else if let Err(err) = claude.install_skill() {
            self.say(&err);
        }
        self.build();
    }

    fn set_blocked(&self, on: bool) {
        if let Err(err) = self.claude().set_blocked(on) {
            self.say(&err);
            let me = self.me.clone();
            glib::idle_add_local_once(move || drop(me.upgrade().map(|page| page.build()))); // (the switch back as it is)
        }
    }

    /// The microphones' rows, again if anything they show has changed.
    fn show_mics(&self) {
        let Some(mics) = self.mics.borrow().clone() else { return };
        let microphone = &self.app.microphone;
        let shown: Shown = (microphone.current(), microphone.connected(), microphone.order());
        if self.mics_shown.borrow().as_ref() == Some(&shown) {
            return;
        }
        let (current, connected, order) = shown.clone();
        *self.mics_shown.borrow_mut() = Some(shown);
        while let Some(kid) = mics.first_child() {
            mics.remove(&kid);
        }
        for (i, row) in microphone_rows(&order, &connected, current.as_deref()).into_iter().enumerate() {
            let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            for (icon, by, way, can) in [("up", -1, "up", row.up), ("down", 1, "down", row.down)] {
                let (me, order) = (self.me.clone(), order.clone());
                let b = d::icon_button(icon, &format!("Move {} {way}", row.label), false, move || {
                    if let Some(page) = me.upgrade() {
                        page.app.microphone.set_order(moved(&order, i, by));
                        page.show_mics();
                    }
                });
                b.set_sensitive(can);
                buttons.append(&b);
            }
            if row.forget {
                let (me, order) = (self.me.clone(), order.clone());
                buttons.append(&d::icon_button("trash", &format!("Forget {}", row.label), false, move || {
                    if let Some(page) = me.upgrade() {
                        let rest = order.iter().enumerate().filter(|(at, _)| *at != i).map(|(_, mic)| mic.clone());
                        page.app.microphone.set_order(rest.collect());
                        page.show_mics();
                    }
                }));
            }
            mics.append(&d::setting_row(&row.title, Some(row.state), &buttons));
            mics.append(&d::hairline(false));
        }
    }
}

impl Page for SettingsPage {
    fn widget(&self) -> gtk::Widget {
        self.widget.clone().upcast()
    }

    fn shown(&self, _args: &Args) {
        self.build();
    }

    /// As microphones are connected and gone, it's shown.
    fn changed(&self) {
        if self.hub.upgrade().is_some_and(|hub| !hub.closed()) {
            self.show_mics();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mic(name: &str, label: &str) -> Mic {
        (name.to_string(), label.to_string())
    }

    #[test]
    fn each_microphone_seen_has_a_row_in_the_order_they_are_preferred() {
        let order = [mic("cam", "StreamCam"), mic("headset", "HS70"), mic("dock", "Dock")];
        let connected = [mic("headset", "HS70 Pro"), mic("cam", "StreamCam")];
        let rows = microphone_rows(&order, &connected, Some("cam"));
        assert_eq!(rows.iter().map(|row| (row.title.as_str(), row.state)).collect::<Vec<_>>(),
                   [("StreamCam", "In use"), ("HS70 Pro", "Connected"), ("Dock", "Not connected")]);
        // (its buttons name it as the order does)
        assert_eq!(rows.iter().map(|row| row.label.as_str()).collect::<Vec<_>>(), ["StreamCam", "HS70", "Dock"]);
    }

    #[test]
    fn the_first_cannot_move_up_nor_the_last_down_and_only_one_not_connected_can_be_forgotten() {
        let order = [mic("cam", "StreamCam"), mic("headset", "HS70")];
        let rows = microphone_rows(&order, &[mic("cam", "StreamCam")], Some("cam"));
        assert_eq!(rows.iter().map(|row| (row.up, row.down, row.forget)).collect::<Vec<_>>(), [(false, true, false), (true, false, true)]);
        let only = microphone_rows(&order[..1], &[], None);
        assert_eq!((only[0].up, only[0].down, only[0].forget, only[0].state), (false, false, true, "Not connected"));
    }

    #[test]
    fn moving_a_microphone_swaps_it_with_the_one_above_or_below() {
        let order = [mic("a", "A"), mic("b", "B"), mic("c", "C")];
        let names = |order: Vec<Mic>| order.into_iter().map(|(name, _)| name).collect::<Vec<_>>().join("");
        assert_eq!(names(moved(&order, 1, -1)), "bac");
        assert_eq!(names(moved(&order, 1, 1)), "acb");
        assert_eq!(names(moved(&order, 0, -1)), "abc");
        assert_eq!(names(moved(&order, 2, 1)), "abc");
    }
}
