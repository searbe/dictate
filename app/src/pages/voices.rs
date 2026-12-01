//! The Voices page: whether voices are remembered (opt-in), and the voices remembered, each of which can be
//! forgotten.
use std::rc::{Rc, Weak};

use dictate_core::remembered;
use gtk::glib;
use gtk::prelude::*;

use crate::app::App;
use crate::design as d;
use crate::hub::{Args, Hub, Page};
use crate::huds;

const EXPLAIN: &str = "Dictate keeps a voiceprint of each person you name in a transcript, on this computer only, and \
                       names them in later transcripts. A voiceprint can identify someone: ask people first. Turning \
                       this off forgets every voice.";

/// What turning remembering off asks, with n voices remembered.
fn question(n: usize) -> String {
    format!("Forget {} remembered voice{}?", if n == 1 { "the".to_string() } else { format!("all {n}") }, if n > 1 { "s" } else { "" })
}

/// Remembering voices (opt-in) and the voices remembered, each of which can be forgotten.
pub struct Voices {
    app: Rc<App>,
    hub: Weak<Hub>,
    me: Weak<Voices>,
    widget: gtk::Box,
    toggle: gtk::Switch,
    list: gtk::Box,
}

pub fn new(app: &Rc<App>, hub: &Rc<Hub>) -> Rc<dyn Page> {
    let widget = d::page_box();
    widget.append(&d::page_header("Voices", &[], None, Some(560)));
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.set_margin_start(24);
    body.set_margin_end(24);
    let toggle = gtk::Switch::builder().active(remembered::remembering(&app.data)).build();
    body.append(&d::setting_row("Remember voices I name", Some(EXPLAIN), &toggle));
    body.append(&d::hairline(false));
    body.append(&d::classes(gtk::Label::builder().label("Remembered voices").xalign(0.0).margin_top(16).margin_bottom(8).build(), &["title"]));
    let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    body.append(&list);
    widget.append(&d::Clamp::new(&body, 560));
    let page = Rc::new_cyclic(|me| Voices { app: app.clone(), hub: Rc::downgrade(hub), me: me.clone(), widget, toggle, list });
    let toggled = Rc::downgrade(&page);
    page.toggle.connect_active_notify(move |_| drop(toggled.upgrade().map(|page| page.toggled())));
    page
}

impl Voices {
    fn refresh(&self) {
        while let Some(kid) = self.list.first_child() {
            self.list.remove(&kid);
        }
        let data = &self.app.data;
        let names: Vec<String> = remembered::remembered(data).into_iter().map(|(name, _)| name).collect();
        if names.is_empty() {
            let none = if remembered::remembering(data) { "None yet. Name someone in a transcript to remember their voice." } else { "None." };
            self.list.append(&d::text(none, "small"));
        }
        for name in names {
            let row = d::classes(gtk::Box::new(gtk::Orientation::Horizontal, 8), &["row-item"]);
            row.append(&gtk::Label::builder().label(&name).xalign(0.0).hexpand(true).build());
            let me = self.me.clone();
            row.append(&d::button_with("Forget", d::Kind::Danger, d::Btn { small: true, ..Default::default() }, move || {
                if let Some(page) = me.upgrade() {
                    remembered::forget(&page.app.data, &name);
                    page.refresh();
                }
            }));
            self.list.append(&row);
        }
    }

    fn toggled(&self) {
        let on = self.toggle.is_active();
        let n = remembered::remembered(&self.app.data).len();
        if on || n == 0 {
            return self.remember(on);
        }
        let Some(hub) = self.hub.upgrade() else { return };
        let me = self.me.clone();
        huds::confirm(&hub.win, &question(n), "This can't be undone.", "Forget", move |yes| {
            let Some(page) = me.upgrade() else { return };
            if yes {
                page.remember(false);
            } else {
                // (the switch back on: later, as this may be answered while the switch is still being turned off)
                glib::idle_add_local_once(move || page.toggle.set_active(true));
            }
        });
    }

    /// Turn remembering on or off; off forgets every voice, and every transcript's voiceprints.
    fn remember(&self, on: bool) {
        remembered::set_remembering(&self.app.data, on);
        if !on {
            self.app.folders.forget_voiceprints();
        }
        self.refresh();
    }
}

impl Page for Voices {
    fn widget(&self) -> gtk::Widget {
        self.widget.clone().upcast()
    }

    fn shown(&self, _args: &Args) {
        self.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turning_remembering_off_asks_about_the_voice_or_all_of_them() {
        assert_eq!(question(1), "Forget the remembered voice?");
        assert_eq!(question(2), "Forget all 2 remembered voices?");
        assert_eq!(question(12), "Forget all 12 remembered voices?");
    }
}
