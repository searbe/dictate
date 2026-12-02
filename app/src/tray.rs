//! The system tray icon (KDE's StatusNotifierItem, through ksni): the capsule's artwork, what Dictate's doing
//! as its tooltip, and the very same menu as the capsule's right-click one. Any click opens the menu.
//!
//! ksni runs on a thread of its own, so it's given a copy of what to show (Shown) each time that changes, and
//! says which menu entry was chosen by its path of labels: the app looks it up in the menu as it is then.
use ksni::blocking::TrayMethods;

use crate::menu::{Entry, Kind};

pub const SIZES: [i32; 2] = [22, 44]; // px the icon is drawn at (the panel's, and twice that)

/// A menu entry, as the tray needs it: nothing in it belongs to the GTK thread.
#[derive(Clone, PartialEq)]
pub enum Item {
    Action(String),
    Check(String, bool),
    Radio(String, bool),
    Sub(String, Vec<Item>),
    Separator,
}

pub fn items(entries: &[Entry]) -> Vec<Item> {
    entries
        .iter()
        .map(|entry| match &entry.kind {
            Kind::Action => Item::Action(entry.label.clone()),
            Kind::Check(on) => Item::Check(entry.label.clone(), *on),
            Kind::Radio(on) => Item::Radio(entry.label.clone(), *on),
            Kind::Sub(inside) => Item::Sub(entry.label.clone(), items(inside)),
            Kind::Separator => Item::Separator,
        })
        .collect()
}

/// What the tray shows: the icon at each of SIZES (ARGB32, not premultiplied, network byte order: see
/// pixmap()), the tooltip's text, and the menu.
#[derive(Default, Clone, PartialEq)]
pub struct Shown {
    pub icons: Vec<(i32, Vec<u8>)>,
    pub status: String,
    pub menu: Vec<Item>,
}

/// A cairo ARGB32 picture's bytes (BGRA in memory, premultiplied) as the tray wants them.
pub fn pixmap(cairo: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(cairo.len());
    for pixel in cairo.chunks_exact(4) {
        let (b, g, r, a) = (pixel[0] as u32, pixel[1] as u32, pixel[2] as u32, pixel[3] as u32);
        let plain = |c: u32| if a > 0 { (c * 255 / a).min(255) as u8 } else { 0 };
        out.extend([a as u8, plain(r), plain(g), plain(b)]);
    }
    out
}

struct Icon {
    shown: Shown,
    chosen: Box<dyn Fn(Vec<String>) + Send>,
    opening: Box<dyn Fn() + Send>,
}

impl Icon {
    fn menu_of(items: &[Item], above: &[String]) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{CheckmarkItem, StandardItem, SubMenu};
        let path = |label: &String| above.iter().cloned().chain([label.clone()]).collect::<Vec<_>>();
        items
            .iter()
            .map(|item| match item {
                Item::Separator => ksni::MenuItem::Separator,
                Item::Sub(label, inside) => {
                    SubMenu { label: label.clone(), submenu: Self::menu_of(inside, &path(label)), ..Default::default() }.into()
                }
                Item::Action(label) => {
                    let path = path(label);
                    StandardItem { label: label.clone(), activate: Box::new(move |icon: &mut Self| (icon.chosen)(path.clone())), ..Default::default() }.into()
                }
                // (a radio entry is shown ticked, as a check: ksni's radio groups choose by position, and ours
                // are chosen by name)
                Item::Check(label, on) | Item::Radio(label, on) => {
                    let path = path(label);
                    CheckmarkItem {
                        label: label.clone(),
                        checked: *on,
                        activate: Box::new(move |icon: &mut Self| (icon.chosen)(path.clone())),
                        ..Default::default()
                    }
                    .into()
                }
            })
            .collect()
    }
}

impl ksni::Tray for Icon {
    const MENU_ON_ACTIVATE: bool = true; // any click opens the menu

    fn id(&self) -> String {
        "dictate".into()
    }

    fn title(&self) -> String {
        "Dictate".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.shown.icons.iter().map(|(px, data)| ksni::Icon { width: *px, height: *px, data: data.clone() }).collect()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "Dictate".into(), description: self.shown.status.clone(), ..Default::default() }
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        (self.opening)(); // (so what it shows next time is up to date: the app sends it afresh)
        Self::menu_of(&self.shown.menu, &[])
    }
}

pub struct Tray {
    showing: std::sync::mpsc::Sender<Shown>,
    last: std::cell::RefCell<Shown>,
}

impl Tray {
    /// Put the icon in the tray; None if there's no tray to put it in. chosen(path): a menu entry was chosen
    /// (on ksni's thread); opening(): the menu is being asked for (on ksni's thread).
    pub fn start(chosen: impl Fn(Vec<String>) + Send + 'static, opening: impl Fn() + Send + 'static) -> Option<Self> {
        let icon = Icon { shown: Shown::default(), chosen: Box::new(chosen), opening: Box::new(opening) };
        match icon.assume_sni_available(true).spawn() {
            Ok(handle) => {
                // What to show is handed over on a thread of its own: telling ksni waits for it (and it for the
                // tray's host, over D-Bus: seconds, when there's none), and the app mustn't.
                let (showing, shown) = std::sync::mpsc::channel::<Shown>();
                std::thread::spawn(move || {
                    while let Ok(mut latest) = shown.recv() {
                        while let Ok(newer) = shown.try_recv() {
                            latest = newer; // (several since: only the last matters)
                        }
                        handle.update(|icon| icon.shown = latest);
                    }
                });
                Some(Self { showing, last: Default::default() })
            }
            Err(err) => {
                dictate_core::log!("tray: no tray icon: {err}");
                None
            }
        }
    }

    /// Show this from now on. Only sent if it differs from what's shown: every update makes the tray ask for
    /// the menu, which asks us to bring it up to date (opening), which is another update. Sent regardless, that
    /// went round without end, as fast as the app could draw the icon: a whole processor, and everything else
    /// the app draws came late.
    pub fn update(&self, shown: Shown) {
        if *self.last.borrow() != shown {
            self.last.replace(shown.clone());
            let _ = self.showing.send(shown);
        }
    }

    /// Bring the tooltip and the menu up to date, with the icon as it is (the menu is being asked for).
    pub fn update_menu(&self, status: String, menu: Vec<Item>) {
        let icons = self.last.borrow().icons.clone();
        self.update(Shown { icons, status, menu });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cairo_picture_becomes_plain_argb_in_network_order() {
        // one pixel, half transparent red, as cairo keeps it: blue, green, red, alpha, each times alpha
        assert_eq!(pixmap(&[0, 0, 128, 128]), vec![128, 255, 0, 0]);
        assert_eq!(pixmap(&[0, 0, 0, 0]), vec![0, 0, 0, 0]);
    }
}
