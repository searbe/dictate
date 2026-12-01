//! HUDs: a moment's question or notice, on one card (docs/design/DESIGN.md, "HUD card"): the refinement picker
//! after Alt, the alert that a transcript's been paused for being quiet, the reminder that one is still being
//! recorded, and what's waiting for the graphics card.
//!
//! STILL TO BE MOVED from dictate/huds.py: what's here keeps the app working (each says what it would ask in
//! the log, and answers as if it had been closed).
use std::rc::Rc;

use chrono::NaiveDateTime;
use gtk::prelude::*;
use dictate_core::refinements::Refinement;
use gtk::gdk;

use crate::app::App;
use crate::design::Rect;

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

/// After Alt without a refinement's letter: which refinement (or none) for text. chosen(refinement, paste).
pub struct RefinementPicker;

impl RefinementPicker {
    pub fn show(_app: &Rc<App>, _text: &str, chosen: impl Fn(Option<Refinement>, bool) + 'static, _on_new: impl Fn() + 'static) {
        dictate_core::log!("huds: the refinement picker isn't here yet: pasted as it is");
        chosen(None, true);
    }
}

/// The alert that the transcript's been paused for being quiet, with Resume and Stop now.
pub struct Paused;

impl Paused {
    pub fn show(heading: &str, body: &str, _beside: Option<Rect>, _on_resume: impl Fn() + 'static, _on_stop: impl Fn() + 'static) -> Rc<Paused> {
        dictate_core::log!("huds: {heading}: {body}");
        Rc::new(Paused)
    }

    /// Bring it back above other windows (focus: and to the front, for the keyboard).
    pub fn bring_up(&self, _focus: bool) {}

    /// You pressed Ctrl+Win to dictate: say it needs resuming or stopping first.
    pub fn asked_to_dictate(&self) {}

    pub fn close(&self) {}

    pub fn is_open(&self) -> bool {
        false
    }
}

/// What's waiting for the graphics card, and how long it's been, with Use the CPU and Keep waiting.
pub struct WaitingForGpu;

impl WaitingForGpu {
    pub fn show(_calls: Vec<(NaiveDateTime, f64)>, _beside: Rect, _on_cpu: impl Fn() + 'static) -> Rc<WaitingForGpu> {
        Rc::new(WaitingForGpu)
    }

    pub fn close(&self) {}

    pub fn is_open(&self) -> bool {
        false
    }
}

/// The reminder that a transcript is still being recorded, and how to stop it.
pub struct StillTranscribing;

impl StillTranscribing {
    pub fn show(_why: &str, _minutes: i64, _picture: Option<gdk::Texture>, _beside: Rect, _on_stop: impl Fn() + 'static) -> Rc<StillTranscribing> {
        Rc::new(StillTranscribing)
    }

    pub fn close(&self) {}

    pub fn is_open(&self) -> bool {
        false
    }
}

// --- questions a page asks, over its window (answered later: then() is called once, with the answer) ---

/// Ask before something that can't be undone: question, detail, and the button that does it (action, e.g.
/// "Delete all"), beside Cancel. then(true) if it's chosen.
pub fn confirm(parent: &impl IsA<gtk::Window>, question: &str, detail: &str, action: &str, then: impl FnOnce(bool) + 'static) {
    let _ = (parent, detail, action);
    dictate_core::log!("huds: can't ask yet: {question}");
    then(false);
}

/// Say something that needs no answer but OK.
pub fn message(parent: &impl IsA<gtk::Window>, heading: &str, detail: &str) {
    let _ = parent;
    dictate_core::log!("huds: {heading}: {detail}");
}

/// Unsaved changes to name: Save, Discard, or Cancel. then(Some(true)): save them; Some(false): discard; None:
/// stay.
pub fn ask_save(parent: &impl IsA<gtk::Window>, name: &str, then: impl FnOnce(Option<bool>) + 'static) {
    let _ = (parent, name);
    then(None);
}

/// Ask for the name of the voice shown as label (remembers: say that it will be remembered). then(Some(name)),
/// or None if it was cancelled.
pub fn ask_name(parent: &impl IsA<gtk::Window>, label: &str, remembers: bool, then: impl FnOnce(Option<String>) + 'static) {
    let _ = (parent, label, remembers);
    then(None);
}
