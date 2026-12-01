//! The pages of the Dictate window (hub.rs), one to a file.
use std::rc::Rc;

use gtk::prelude::*;

use crate::app::App;
use crate::design as d;
use crate::hub::{Hub, Page};

pub mod dictations;
pub mod refinements;
pub mod settings;
pub mod transcripts;
pub mod voices;

/// The page called key, built.
pub fn build(key: &str, app: &Rc<App>, hub: &Rc<Hub>) -> Rc<dyn Page> {
    match key {
        "dictations" => dictations::new(app, hub),
        "transcripts" => transcripts::new(app, hub),
        "refinements" => refinements::new(app, hub),
        "voices" => voices::new(app, hub),
        _ => settings::new(app, hub),
    }
}

/// A page that isn't here yet: it says so.
pub struct NotYet(gtk::Widget);

impl NotYet {
    pub fn new(key: &str) -> Self {
        let page = d::page_box();
        page.append(&d::empty_state("warning", &format!("The {key} page isn't here yet."), Some("It's still to be moved from the Python app.")));
        Self(page.upcast())
    }
}

impl Page for NotYet {
    fn widget(&self) -> gtk::Widget {
        self.0.clone()
    }
}
