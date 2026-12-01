//! The tests' side of the app: with DICTATE_TEST set, it takes the tests' commands on its input and says what
//! happens on its output (tests/harness/client.py), standing in for the microphone, the keyboard and the
//! desktop. Not used otherwise.
#![allow(dead_code)] // (until the app's windows are here for it to find)
pub mod widgets;

/// Run the app for the tests. (Still to come: it only says so.)
pub fn run(_app: &gtk::Application) {
    dictate_core::log!("harness: the tests' side of the app isn't here yet");
}
