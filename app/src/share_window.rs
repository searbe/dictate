//! Sharing transcripts with Claude Code (the meeting-notes skill): the server that takes its requests, and the
//! window asking which transcripts to give it.
//!
//! STILL TO BE MOVED from dictate/share_window.py: until then, nothing is shared.
use std::rc::Rc;

use dictate_core::sharing;

use crate::app::App;

/// Start listening for Claude Code's requests; None if it can't.
pub fn serve(_app: &Rc<App>) -> Option<sharing::Server> {
    None
}
