//! How long Dictate waits for things: the numbers a test shortens so it needn't wait as a user would. Each is
//! the constant of the same name, in the module that says why it's that long, unless set() has changed it.
use std::sync::RwLock;

use crate::{microphone, summary, topics};

#[derive(Clone, Copy, Debug)]
pub struct Pace {
    pub topics_tick: f64,     // topics::TICK
    pub topics_every: f64,    // topics::EVERY
    pub topics_most: f64,     // topics::MOST
    pub topics_free_for: f64, // topics::FREE_FOR
    pub topics_merge: f64,    // topics::MERGE
    pub summary_every: f64,   // summary::EVERY
    pub summary_words: usize, // summary::WORDS
    pub summary_slice: usize, // summary::SLICE
    pub summary_whole: usize, // summary::WHOLE
    pub microphone_poll: f64, // microphone::POLL
}

const USUAL: Pace = Pace {
    topics_tick: topics::TICK,
    topics_every: topics::EVERY,
    topics_most: topics::MOST,
    topics_free_for: topics::FREE_FOR,
    topics_merge: topics::MERGE,
    summary_every: summary::EVERY,
    summary_words: summary::WORDS,
    summary_slice: summary::SLICE,
    summary_whole: summary::WHOLE,
    microphone_poll: microphone::POLL,
};

static NOW: RwLock<Pace> = RwLock::new(USUAL);

pub fn pace() -> Pace {
    *NOW.read().unwrap()
}

pub fn set(pace: Pace) {
    *NOW.write().unwrap() = pace;
}

impl Default for Pace {
    fn default() -> Self {
        USUAL
    }
}
