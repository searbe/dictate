//! The Transcripts page of the Dictate window. STILL TO BE MOVED from dictate/transcripts_page.py.
use std::rc::Rc;

use crate::app::App;
use crate::hub::{Hub, Page};

pub fn new(_app: &Rc<App>, _hub: &Rc<Hub>) -> Rc<dyn Page> {
    Rc::new(super::NotYet::new("transcripts"))
}

// What the tests do to the big text box (still to come with the page).
pub fn test_hover_text(_text: Option<&str>) {}

pub fn test_right_click_text(_text: &str) -> Vec<(String, bool)> {
    Vec::new()
}

pub fn test_choose_from_menu(_label: &str) {}

pub fn test_highlighted() -> Vec<String> {
    Vec::new()
}

pub fn test_scroll(_to: Option<serde_json::Value>, _by_user: bool) -> serde_json::Value {
    serde_json::json!({})
}

pub fn test_panes() -> Vec<serde_json::Value> {
    Vec::new()
}
