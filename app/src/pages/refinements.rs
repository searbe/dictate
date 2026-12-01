//! The Refinements page of the Dictate window. STILL TO BE MOVED from dictate/refinements_page.py.
use std::rc::Rc;

use crate::app::App;
use crate::hub::{Hub, Page};

pub fn new(_app: &Rc<App>, _hub: &Rc<Hub>) -> Rc<dyn Page> {
    Rc::new(super::NotYet::new("refinements"))
}
