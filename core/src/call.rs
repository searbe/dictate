//! A call being transcribed: what its two ears (the microphone's, "me", and the speakers', "them") hear is
//! worked out here into who said what, and kept: the transcript so far. Each time it changes, Dictate is sent
//! all of it (a `transcript` event): its lines in time order, each with who said it, and what's being said now.
//! Left out of it: what's said while muted, and what the microphone hears that the speakers said at the same
//! moment (an echo that got past echo.rs: the same words, ECHO of them).
//!
//! - **Me:** each stretch is cut at its short pauses (PIECE), so that the speakers' echo in it can be left out
//!   (echo.rs) and you kept.
//! - **Them:** each stretch is sent whole at once (`pending`: whose it is, provisionally), then, once AHEAD
//!   seconds more of the speakers have been heard (the segmentation model tells a change of voice better
//!   hearing what follows), cut where the voice changes, each change moved to the gap between words, and sent
//!   kept again as its parts, each given to the voice it sounds like (voices.rs). Without the segmentation
//!   model, it's cut by voiceprints alone (turns, and by_word once two voices have been heard for a while).
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use rustfft::{FftPlanner, num_complex::Complex};

use crate::echo::Echo;
use crate::live::Heard;
use crate::models::{Models, RATE};
use crate::voices::{self, Print, Voices};

const PIECE: f32 = 0.4; // seconds: who said a stretch is worked out between pauses this short, where people take turns
const AHEAD: f64 = 10.0; // seconds of the speakers heard after a stretch before it's split between voices,
const WINDOW: f64 = 60.0; // and how much before it the segmentation model hears too
const RECENT: f64 = 300.0; // seconds of the speakers kept for that: longer than a stretch can be, plus both of those
const ECHO: f64 = 0.6; // share of a stretch's words also heard through the speakers at the same time, for it to be an echo
const R: f64 = RATE as f64;

/// A line of the transcript, as whoever keeps the call is told it: who said it ("me" or "them"), when (seconds
/// into the call), what, what they're called, and whether it's still to be split between voices.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    pub who: String,
    pub start: f64,
    pub end: f64,
    pub text: String,
    pub name: String,
    pub pending: bool,
}

/// What someone is saying now, not yet transcribed whole.
#[derive(Clone, Debug, PartialEq)]
pub struct Saying {
    pub start: f64,
    pub name: String,
    pub text: String,
}

/// The transcript as it is now: its lines in time order, what's being said, and whether something was added
/// to it just now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transcript {
    pub lines: Vec<Said>,
    pub previews: Vec<Saying>,
    pub added: bool,
}

/// Whose a line is: nobody's in particular (the microphone's is yours; the speakers', without the voice model,
/// "theirs"), not known yet (the first from the speakers, not split between voices yet), or a part's voice.
#[derive(Clone, Copy, PartialEq)]
enum Whose {
    Nobody,
    Unknown,
    Part(usize),
}

struct Line {
    who: String,
    start: f64,
    end: f64,
    text: String,
    whose: Whose,
}

#[derive(Default)]
struct State {
    heard: Vec<Line>,
    voices: Voices,
    pending: Vec<f64>, // the starts of the speakers' stretches not split between voices yet
    muted: HashMap<String, Vec<(f64, Option<f64>)>>, // who: from when to when (None: still)
    previewing: HashMap<String, (f64, String)>, // who: what they're saying, since when, before it's transcribed whole
}

fn words(text: &str) -> std::collections::HashSet<String> {
    text.to_lowercase().split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).map(String::from).collect()
}

impl State {
    /// Whether what who said from start to end is left out: muted, or (me) an echo of them saying it (them:
    /// what they said, and when).
    fn left_out(&self, who: &str, start: f64, end: f64, text: &str, them: &[(f64, f64, &str)]) -> bool {
        if self.muted.get(who).is_some_and(|spans| spans.iter().any(|(a, b)| *a < end && b.is_none_or(|b| b > start))) {
            return true;
        }
        let said = words(text);
        if who != "me" || said.is_empty() {
            return false;
        }
        // what they said at the same moment, give or take a second (a stretch here can span several of theirs:
        // the microphone and the speakers pause at different times)
        let mut theirs = std::collections::HashSet::new();
        for (s, e, text) in them {
            if *s < end + 1.0 && *e > start - 1.0 {
                theirs.extend(words(text));
            }
        }
        said.intersection(&theirs).count() as f64 >= ECHO * said.len() as f64
    }

    fn them(&self) -> Vec<(f64, f64, &str)> {
        self.heard.iter().filter(|line| line.who == "them").map(|line| (line.start, line.end, line.text.as_str())).collect()
    }

    fn name(&self, line: &Line) -> String {
        match line.whose {
            Whose::Unknown => "…".into(),
            Whose::Part(part) => self.voices.label(part),
            Whose::Nobody => if line.who == "me" { "Me" } else { "Them" }.into(),
        }
    }
}

type Words = Vec<(f64, String)>;

/// A part of a stretch: when (seconds into the call), what was said, and for telling whose voice it is (if
/// that's to be told): its voiceprint, whether it's a phone line, and whose it was told to be word by word.
struct Part {
    start: f64,
    end: f64,
    text: String,
    voice: Option<(Print, bool, Option<usize>)>,
}

struct Stretch {
    start: f64,
    end: f64,
    text: String,
    samples: Vec<f32>,
    words: Words,
    narrow: bool,
}

pub struct Call {
    tell: Box<dyn Fn(Transcript) + Send + Sync>, // whoever keeps the call is told the transcript, each time it changes
    models: Arc<dyn Fn() -> Arc<Models> + Send + Sync>, // (loaded when first needed)
    began: Instant,
    state: Mutex<State>,
    voices: bool,    // tell the speakers' voices apart (the voice model is there)
    segmenter: bool, // by where the segmentation model hears them change (it's there too)
    echo: Mutex<Echo>,
    recent: Mutex<Recent>,
    band: Mutex<(f64, f64)>, // the speakers' power above 4 kHz, and in all: is it a phone line?
    known: Mutex<Vec<(usize, Print)>>, // the voices heard long enough to tell words apart by
    settling: Mutex<Sender<Option<Stretch>>>,
    stopped: AtomicBool,
    settled: (Mutex<bool>, Condvar),
}

impl Call {
    pub fn new(
        models: Arc<dyn Fn() -> Arc<Models> + Send + Sync>, voices: bool, segmenter: bool,
        remembered: Vec<(String, Print)>, tell: impl Fn(Transcript) + Send + Sync + 'static,
    ) -> Arc<Self> {
        let (settling, to_settle) = channel::<Option<Stretch>>();
        let call = Arc::new(Self {
            tell: Box::new(tell),
            models,
            voices,
            segmenter,
            echo: Mutex::default(),
            recent: Mutex::new(Recent::new(RECENT)),
            band: Mutex::new((0.0, 0.0)),
            known: Mutex::default(),
            began: Instant::now(),
            state: Mutex::new(State { voices: Voices::new(remembered), ..Default::default() }),
            settling: Mutex::new(settling),
            stopped: AtomicBool::new(false),
            settled: (Mutex::new(false), Condvar::new()),
        });
        let ours = call.clone();
        std::thread::spawn(move || {
            // Split each stretch from the speakers between voices, once AHEAD seconds more have been heard (or
            // the call has ended).
            while let Ok(Some(stretch)) = to_settle.recv() {
                while !ours.stopped.load(Ordering::Relaxed) && ours.recent.lock().unwrap().end() < stretch.end + AHEAD {
                    std::thread::sleep(Duration::from_millis(200));
                }
                let parts = ours.split(&stretch);
                ours.add("them", parts, false, Some(stretch.start));
            }
            *ours.settled.0.lock().unwrap() = true;
            ours.settled.1.notify_all();
        });
        call
    }

    /// More of what the speakers play: 16-bit samples.
    pub fn played(&self, chunk: &[u8]) {
        self.echo.lock().unwrap().played(chunk);
        self.recent.lock().unwrap().add(chunk);
    }

    fn now(&self) -> f64 {
        self.began.elapsed().as_secs_f64()
    }

    /// Parts of a stretch heard: added to the transcript (pending: whole, to be split between voices later; in
    /// place of: the stretch from the speakers that started then, now split).
    fn add(&self, who: &str, parts: Vec<Part>, pending: bool, in_place_of: Option<f64>) {
        let mut state = self.state.lock().unwrap();
        if let Some(start) = in_place_of {
            state.heard.retain(|line| !(line.who == "them" && line.start == start));
            state.pending.retain(|at| *at != start);
        }
        let mut added = false;
        for part in parts {
            let whose = if pending {
                // until it's settled: the voice heard last, as most stretches carry on from it
                state.pending.push(part.start);
                state.voices.of.len().checked_sub(1).map_or(Whose::Unknown, Whose::Part)
            } else if let Some((print, narrow, likely)) = part.voice {
                Whose::Part(state.voices.voice(print, part.end - part.start, narrow, likely))
            } else {
                Whose::Nobody
            };
            state.heard.push(Line { who: who.into(), start: part.start, end: part.end, text: part.text, whose });
            let line = state.heard.last().unwrap();
            added |= !state.left_out(who, line.start, line.end, &line.text, &state.them());
        }
        if self.voices {
            *self.known.lock().unwrap() = state.voices.told_apart(voices::KNOWN); // (to tell words apart by, from now)
        }
        state.previewing.remove(who); // now transcribed whole
        self.changed(&state, added);
    }

    /// Tell Dictate the transcript as it is now. added: something kept was added to it just now.
    fn changed(&self, state: &State, added: bool) {
        let (them, now) = (state.them(), self.now());
        let mut kept: Vec<&Line> =
            state.heard.iter().filter(|line| !state.left_out(&line.who, line.start, line.end, &line.text, &them)).collect();
        kept.sort_by(|a, b| a.start.total_cmp(&b.start));
        let lines = kept
            .iter()
            .map(|line| Said {
                who: line.who.clone(),
                start: line.start,
                end: line.end,
                text: line.text.clone(),
                name: state.name(line),
                pending: line.who == "them" && state.pending.contains(&line.start),
            })
            .collect();
        // What's being said, not yet transcribed whole (not when it would be left out: muted, or an echo).
        let mut saying: Vec<(&String, &(f64, String))> = state.previewing.iter().collect();
        saying.sort_by(|a, b| a.1.0.total_cmp(&b.1.0));
        let theirs: Vec<(f64, f64, &str)> = state.previewing.get("them").map(|(start, text)| (*start, now, text.as_str())).into_iter().collect();
        let previews = saying
            .into_iter()
            .filter(|(who, (start, text))| !state.left_out(who, *start, now, text, &theirs))
            .map(|(who, (start, text))| {
                // (whose voice it is comes once it's whole)
                let name = if who == "them" && self.voices { "…" } else if who == "me" { "Me" } else { "Them" };
                Saying { start: *start, name: name.into(), text: text.clone() }
            })
            .collect();
        (self.tell)(Transcript { lines, previews, added });
    }

    /// A stretch, whole, with nothing to work out (Dictate's tests say what's heard this way): print, its
    /// voiceprint, if whose voice it is should be told.
    pub fn say(&self, who: &str, start: f64, end: f64, text: &str, print: Option<Print>) {
        let voice = print.filter(|_| who == "them" && self.voices).map(|print| (print, false, None));
        self.add(who, vec![Part { start, end, text: text.into(), voice }], false, None);
    }

    /// What who is saying so far (None: nothing, after all: it was the speakers, not you).
    pub fn previewing(&self, who: &str, start: f64, text: Option<String>) {
        if self.stopped.load(Ordering::Relaxed) {
            return;
        }
        let mut state = self.state.lock().unwrap();
        match text {
            Some(text) => drop(state.previewing.insert(who.into(), (start, text))),
            None => drop(state.previewing.remove(who)),
        }
        self.changed(&state, false);
    }

    /// Leave out what who says from now (on), or keep it again.
    pub fn mute(&self, who: &str, on: bool) {
        let (mut state, now) = (self.state.lock().unwrap(), self.now());
        let spans = state.muted.entry(who.into()).or_default();
        match spans.last_mut() {
            Some((_, until @ None)) if !on => *until = Some(now),
            Some((_, None)) => {}
            _ if on => spans.push((now, None)),
            _ => {}
        }
        self.changed(&state, false);
    }

    /// Name the voice shown as label (naming two voices the same makes them one): its sound, to remember it by,
    /// or None if no voice is shown as that.
    pub fn rename(&self, label: &str, name: &str) -> Option<Print> {
        let mut state = self.state.lock().unwrap();
        let voice = state.voices.find(label)?;
        let voice = state.voices.rename(voice, name);
        let sound = state.voices.centres().into_iter().find(|(v, _)| *v == voice).map(|(_, sound)| sound);
        self.changed(&state, false);
        sound
    }

    /// Every voice in the transcript: what it's called, and its sound.
    pub fn voiceprints(&self) -> Vec<(String, Print)> {
        self.state.lock().unwrap().voices.labelled()
    }

    /// From an ear (on its thread): a stretch transcribed, or what's being said so far.
    pub fn hear(&self, who: &str, heard: Heard) {
        match heard {
            Heard::Preview { start, text, at, tail } => {
                let echoed = who == "me" && self.echo.lock().unwrap().echo(at, &tail);
                self.previewing(who, start, (!echoed).then_some(text)); // (echoed: the speakers, not you)
            }
            Heard::Text { start, end, text, words, samples } => {
                let words: Words = words.into_iter().map(|(at, word)| (at as f64, word)).collect();
                if who == "me" {
                    let parts = parts_of(&(self.models)(), &samples, &words, None, &|s| self.print(s));
                    let said = said_in(&parts, &words, &text);
                    let mut kept = Vec::new();
                    for ((a, b), text) in parts.into_iter().zip(said) {
                        if !text.is_empty() && !self.echo.lock().unwrap().echo(start + a, between(&samples, a, b)) {
                            kept.push(Part { start: start + a, end: start + b, text, voice: None });
                        }
                    }
                    return self.add(who, kept, false, None);
                }
                if !self.voices {
                    return self.add(who, vec![Part { start, end, text, voice: None }], false, None);
                }
                let narrow = {
                    let (high, total) = band(&samples);
                    let mut so_far = self.band.lock().unwrap();
                    *so_far = (so_far.0 + high, so_far.1 + total);
                    so_far.0 < 0.0005 * if so_far.1 == 0.0 { 1.0 } else { so_far.1 } // next to nothing above 4 kHz
                };
                if self.segmenter {
                    // whose it is, provisionally: split once more is heard
                    self.add(who, vec![Part { start, end, text: text.clone(), voice: None }], true, None);
                    let _ = self.settling.lock().unwrap().send(Some(Stretch { start, end, text, samples, words, narrow }));
                    return;
                }
                let known = self.known.lock().unwrap().clone();
                let found = voiced_parts(&(self.models)(), &samples, &words, narrow, &known, &|s| self.print(s));
                let places: Vec<(f64, f64)> = found.iter().map(|(a, b, _, _)| (*a, *b)).collect();
                let said = said_in(&places, &words, &text);
                let parts = found.into_iter().zip(said).filter(|(_, text)| !text.is_empty()).map(|((a, b, print, whose), text)| {
                    Part { start: start + a, end: start + b, text, voice: Some((print, narrow, whose)) }
                });
                self.add(who, parts.collect(), false, None);
            }
        }
    }

    fn print(&self, samples: &[f32]) -> Print {
        (self.models)().voiceprint(samples).iter().map(|x| *x as f64).collect()
    }

    /// The parts of a stretch said by one voice each: cut where the segmentation model, hearing from up to
    /// WINDOW seconds before it to AHEAD after, hears the voice change; each change moved to the gap between
    /// words. (If the model hears no sound to go by, it's kept whole: what was said is never lost.)
    fn split(&self, stretch: &Stretch) -> Vec<Part> {
        let (at, window) = self.recent.lock().unwrap().audio((stretch.end - WINDOW).min(stretch.start), stretch.end + AHEAD);
        let length = stretch.samples.len() as f64 / R;
        let mut edges = vec![0.0];
        if !window.is_empty() {
            let cuts = (self.models)().changes(&window).into_iter().map(|c| c as f64 + at - stretch.start);
            edges.extend(cuts.filter(|c| 0.3 < *c && *c < length - 0.3));
        }
        edges.push(length);
        let mut parts: Vec<(f64, f64)> = edges.windows(2).map(|pair| (pair[0], pair[1])).collect();
        if !stretch.words.is_empty() && parts.len() > 1 {
            parts = between_words(&parts, &stretch.words);
        }
        parts.retain(|(a, b)| b - a >= 0.05);
        let said = said_in(&parts, &stretch.words, &stretch.text);
        let mut found = Vec::new();
        for ((a, b), text) in parts.into_iter().zip(said) {
            if !text.is_empty() {
                let voice = Some((self.print(between(&stretch.samples, a, b)), stretch.narrow, None));
                found.push(Part { start: stretch.start + a, end: stretch.start + b, text, voice });
            }
        }
        found
    }

    /// The call has ended (its ears have finished): split what's still to be split now, and wait until it's
    /// all been sent.
    pub fn end(&self) {
        self.stopped.store(true, Ordering::Relaxed);
        let _ = self.settling.lock().unwrap().send(None);
        let mut settled = self.settled.0.lock().unwrap();
        while !*settled {
            settled = self.settled.1.wait(settled).unwrap();
        }
    }
}

fn between(samples: &[f32], from: f64, to: f64) -> &[f32] {
    let at = |seconds: f64| ((seconds * R) as isize).clamp(0, samples.len() as isize) as usize;
    &samples[at(from)..at(to).max(at(from))]
}

/// (power above 4 kHz, all the power) of samples.
fn band(samples: &[f32]) -> (f64, f64) {
    if samples.is_empty() {
        return (0.0, 0.0);
    }
    let mut spectrum: Vec<Complex<f64>> = samples.iter().map(|x| Complex::new(*x as f64, 0.0)).collect();
    FftPlanner::new().plan_fft_forward(samples.len()).process(&mut spectrum);
    let power: Vec<f64> = spectrum[..samples.len() / 2 + 1].iter().map(|x| x.norm_sqr()).collect();
    (power[power.len() / 2..].iter().sum(), power.iter().sum())
}

/// The short pieces of a stretch (between pauses of PIECE): where each starts (samples), and its sound.
fn pieces(models: &Models, samples: &[f32]) -> Vec<(usize, Vec<f32>)> {
    let found = models.stretches(samples, PIECE);
    if found.is_empty() { vec![(0, samples.to_vec())] } else { found }
}

/// The parts of a stretch said by one voice each (seconds): cut at its short pauses and, within those (if
/// narrow is given: whether it's a phone line), where the voice changes (voices::turns), between words.
fn parts_of(
    models: &Models, samples: &[f32], words: &Words, narrow: Option<bool>, print: &dyn Fn(&[f32]) -> Print,
) -> Vec<(f64, f64)> {
    let mut parts = Vec::new();
    for (at, piece) in pieces(models, samples) {
        let from = at as f64 / R;
        let turns: Vec<(f64, f64)> = match narrow {
            Some(narrow) => voices::turns(&piece, narrow, print).into_iter().map(|(a, b)| (from + a, from + b)).collect(),
            None => vec![(from, (at + piece.len()) as f64 / R)],
        };
        parts.extend(if words.is_empty() { turns } else { between_words(&turns, words) });
    }
    parts
}

/// The parts of a stretch said by one voice each, with their voiceprints. Once two voices or more are known, a
/// piece between short pauses that has words is told apart word by word (voices::by_word), giving each part the
/// voice it is; else, and before then, by where the voice changes, leaving which voice to Dictate.
fn voiced_parts(
    models: &Models, samples: &[f32], words: &Words, narrow: bool, known: &[(usize, Print)],
    print: &dyn Fn(&[f32]) -> Print,
) -> Vec<voices::Part> {
    if known.len() < 2 || words.is_empty() {
        let parts = parts_of(models, samples, words, Some(narrow), print);
        return parts.into_iter().map(|(a, b)| (a, b, print(between(samples, a, b)), None)).collect();
    }
    let mut parts = Vec::new();
    for (at, piece) in pieces(models, samples) {
        let (a, b) = (at as f64 / R, (at + piece.len()) as f64 / R);
        // (a word can start just before its audio)
        let inside: Words = words.iter().filter(|(t, _)| a - 0.1 <= *t && *t < b).map(|(t, w)| (t - a, w.clone())).collect();
        let told = voices::by_word(&piece, &inside, known, narrow, print);
        parts.extend(told.into_iter().map(|(s, e, print, whose)| (a + s, a + e, print, whose)));
    }
    parts
}

/// The words of each part: from its start to the next one's (so a word in a pause between them is kept).
fn said_in(parts: &[(f64, f64)], words: &Words, text: &str) -> Vec<String> {
    if parts.len() == 1 {
        return vec![text.to_string()];
    }
    (0..parts.len())
        .map(|i| {
            let mine = words.iter().filter(|(t, _)| (i == 0 || *t >= parts[i].0) && (i == parts.len() - 1 || *t < parts[i + 1].0));
            mine.map(|(_, word)| word.as_str()).collect::<String>().trim().to_string()
        })
        .collect()
}

/// parts, with each change of voice moved to the longest gap between words within NEAR seconds of it (people
/// take turns between words, and voiceprints only find the change to within a few tenths).
fn between_words(parts: &[(f64, f64)], words: &Words) -> Vec<(f64, f64)> {
    const NEAR: f64 = 0.6;
    let starts: Vec<f64> = words.iter().map(|(t, _)| *t).collect();
    let mut edges = vec![parts[0].0];
    for (_, cut) in &parts[..parts.len() - 1] {
        let gaps = (1..starts.len()).filter(|i| (starts[*i] - cut).abs() <= NEAR).map(|i| (starts[i] - starts[i - 1], starts[i]));
        let longest = gaps.fold(None, |most: Option<(f64, f64)>, gap| if most.is_none_or(|most| gap > most) { Some(gap) } else { most });
        edges.push(longest.map_or(*cut, |(_, start)| start - 0.01)); // just before the word that starts the new turn
    }
    edges.push(parts[parts.len() - 1].1);
    edges.windows(2).map(|pair| (pair[0], pair[1])).collect()
}

/// The last few minutes of what the speakers played, for the segmentation model.
struct Recent {
    most: usize,
    kept: std::collections::VecDeque<i16>,
    total: usize, // samples played in all
}

impl Recent {
    fn new(seconds: f64) -> Self {
        Self { most: (seconds * R) as usize, kept: Default::default(), total: 0 }
    }

    fn add(&mut self, chunk: &[u8]) {
        self.kept.extend(chunk.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        self.total += chunk.len() / 2;
        let extra = self.kept.len().saturating_sub(self.most);
        self.kept.drain(..extra);
    }

    /// Seconds played so far.
    fn end(&self) -> f64 {
        self.total as f64 / R
    }

    /// What was played from a to b seconds, and when it starts (later than a, if that's no longer kept).
    fn audio(&self, a: f64, b: f64) -> (f64, Vec<f32>) {
        let first = self.total - self.kept.len();
        let place = |seconds: f64| (((seconds * R) as i64 - first as i64).max(0) as usize).min(self.kept.len());
        let (i, j) = (place(a), place(b));
        ((first + i) as f64 / R, self.kept.range(i..j.max(i)).map(|x| *x as f32 / 32768.0).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(times: &[f64]) -> Words {
        times.iter().enumerate().map(|(i, t)| (*t, format!(" w{i}"))).collect()
    }

    #[test]
    fn a_change_of_voice_moves_to_the_longest_gap_between_words_near_it() {
        let parts = between_words(&[(0.0, 2.1), (2.1, 5.0)], &words(&[0.0, 0.5, 1.0, 1.9, 2.3, 2.6]));
        assert_eq!(parts.len(), 2);
        assert!((parts[0].1 - 1.89).abs() < 1e-9 && parts[1] == (parts[0].1, 5.0)); // before "w3", after the 0.9 s gap
        assert_eq!(between_words(&[(0.0, 2.1), (2.1, 5.0)], &words(&[0.0, 0.2])), vec![(0.0, 2.1), (2.1, 5.0)]); // none near
    }

    #[test]
    fn each_part_has_the_words_from_its_start_to_the_next_ones() {
        let said = said_in(&[(0.0, 1.0), (1.2, 2.0)], &words(&[0.0, 0.5, 1.1, 1.5]), "whole");
        assert_eq!(said, vec!["w0 w1 w2", "w3"]); // (w2, in the pause between them, is kept)
        assert_eq!(said_in(&[(0.0, 2.0)], &words(&[0.0]), "whole"), vec!["whole"]);
    }

    #[test]
    fn only_the_last_of_the_speakers_is_kept() {
        let mut recent = Recent::new(1.0);
        for second in 0..3i16 {
            recent.add(&[second.to_le_bytes(); RATE].concat());
        }
        assert_eq!(recent.end(), 3.0);
        let (from, sound) = recent.audio(0.0, 2.5);
        assert_eq!((from, sound.len()), (2.0, RATE / 2));
        assert!(sound.iter().all(|x| *x == 2.0 / 32768.0));
    }
}
