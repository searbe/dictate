//! A menu, as a list of entries: what the capsule's right-click menu and the tray icon's menu are both made
//! from (the same entries, so the two never differ), and what the tests read.
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

pub enum Kind {
    Action,
    /// Ticked or not; choosing it flips it.
    Check(bool),
    /// One of several, the chosen one marked.
    Radio(bool),
    Sub(Vec<Entry>),
    Separator,
}

pub struct Entry {
    pub label: String,
    pub kind: Kind,
    pub chosen: Option<Rc<dyn Fn()>>,
}

impl Entry {
    pub fn action(label: &str, chosen: impl Fn() + 'static) -> Self {
        Self { label: label.into(), kind: Kind::Action, chosen: Some(Rc::new(chosen)) }
    }

    /// chosen(on): what it's flipped to.
    pub fn check(label: &str, on: bool, chosen: impl Fn(bool) + 'static) -> Self {
        Self { label: label.into(), kind: Kind::Check(on), chosen: Some(Rc::new(move || chosen(!on))) }
    }

    pub fn radio(label: &str, on: bool, chosen: impl Fn() + 'static) -> Self {
        Self { label: label.into(), kind: Kind::Radio(on), chosen: Some(Rc::new(chosen)) }
    }

    pub fn sub(label: &str, entries: Vec<Entry>) -> Self {
        Self { label: label.into(), kind: Kind::Sub(entries), chosen: None }
    }

    pub fn separator() -> Self {
        Self { label: String::new(), kind: Kind::Separator, chosen: None }
    }

    pub fn ticked(&self) -> Option<bool> {
        match self.kind {
            Kind::Check(on) | Kind::Radio(on) => Some(on),
            _ => None,
        }
    }
}

/// The entries of the submenu at path (its labels, outermost first); the menu itself for an empty path.
pub fn at<'a>(entries: &'a [Entry], path: &[String]) -> Option<&'a [Entry]> {
    let Some((first, rest)) = path.split_first() else { return Some(entries) };
    match &entries.iter().find(|entry| &entry.label == first)?.kind {
        Kind::Sub(inside) => at(inside, rest),
        _ => None,
    }
}

/// Choose the entry at path, as clicking it would. Whether there was one to choose.
pub fn choose(entries: &[Entry], path: &[String]) -> bool {
    let Some((last, above)) = path.split_last() else { return false };
    let entry = at(entries, above).and_then(|inside| inside.iter().find(|entry| &entry.label == last));
    match entry.and_then(|entry| entry.chosen.clone()) {
        Some(chosen) => {
            chosen();
            true
        }
        None => false,
    }
}

/// The menu as GTK shows it, to pop up over parent. Ticks are as they are now: build it again each time it's
/// shown.
pub fn popover(entries: &[Entry], parent: &impl IsA<gtk::Widget>) -> gtk::PopoverMenu {
    let actions = gio::SimpleActionGroup::new();
    let mut next = 0;
    let model = model(entries, &actions, &mut next);
    let popover = gtk::PopoverMenu::from_model(Some(&model));
    popover.insert_action_group("menu", Some(&actions));
    popover.set_parent(parent);
    popover.set_has_arrow(false);
    popover
}

fn model(entries: &[Entry], actions: &gio::SimpleActionGroup, next: &mut usize) -> gio::Menu {
    let (menu, mut section) = (gio::Menu::new(), gio::Menu::new());
    for entry in entries {
        match &entry.kind {
            Kind::Separator => {
                menu.append_section(None, &section);
                section = gio::Menu::new();
            }
            Kind::Sub(inside) => section.append_submenu(Some(&entry.label), &model(inside, actions, next)),
            kind => {
                let name = format!("a{next}");
                *next += 1;
                let action = match kind {
                    Kind::Check(on) | Kind::Radio(on) => gio::SimpleAction::new_stateful(&name, None, &on.to_variant()),
                    _ => gio::SimpleAction::new(&name, None),
                };
                if let Some(chosen) = entry.chosen.clone() {
                    // (once the menu has closed: what's chosen may open a window, or build the menu again)
                    action.connect_activate(move |_, _| drop(glib::idle_add_local_once({
                        let chosen = chosen.clone();
                        move || chosen()
                    })));
                }
                actions.add_action(&action);
                section.append(Some(&entry.label), Some(&format!("menu.{name}")));
            }
        }
    }
    menu.append_section(None, &section);
    menu
}
