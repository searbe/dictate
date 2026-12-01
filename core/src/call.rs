//! A call being transcribed: what its two ears (the microphone's, "me", and the speakers', "them") hear is
//! worked out here into who said what, and sent to Dictate as text: `heard` events, `settled` events (a stretch
//! from the speakers, split between voices once more has been heard) and `preview` events.
//!
//! - **Me:** each stretch is cut at its short pauses (PIECE), so that the speakers' echo in it can be left out
//!   (echo.rs) and you kept.
//! - **Them:** each stretch is sent whole at once (`pending`: whose it is, provisionally), then, once AHEAD
//!   seconds more of the speakers have been heard (the segmentation model tells a change of voice better
//!   hearing what follows), cut where the voice changes, each change moved to the gap between words, and sent
//!   again as its parts, each with a voiceprint for Dictate to tell whose it is. Without the segmentation
//!   model, it's cut by voiceprints alone (voices.rs: turns, and by_word once Dictate knows two voices).
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use rustfft::{FftPlanner, num_complex::Complex};
use serde_json::{Value, json};

use crate::echo::Echo;
use crate::live::Heard;
use crate::models::{Models, RATE};
use crate::proto::{Message, Out};
use crate::voices::{self, Print};

const PIECE: f32 = 0.4; // seconds: who said a stretch is worked out between pauses this short, where people take turns
const AHEAD: f64 = 10.0; // seconds of the speakers heard after a stretch before it's split between voices,
const WINDOW: f64 = 60.0; // and how much before it the segmentation model hears too
const RECENT: f64 = 300.0; // seconds of the speakers kept for that: longer than a stretch can be, plus both of those
const R: f64 = RATE as f64;

type Words = Vec<(f64, String)>;

/// A part of a stretch, as sent: when (seconds into the call), what was said, and for telling whose voice it
/// is (if that's to be told): its voiceprint, whether it's a phone line, and whose it was told to be word by word.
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
    id: u64,
    out: Out,
    models: Arc<Models>,
    voices: bool,    // tell the speakers' voices apart (the voice model is there)
    segmenter: bool, // by where the segmentation model hears them change (it's there too)
    echo: Mutex<Echo>,
    recent: Mutex<Recent>,
    band: Mutex<(f64, f64)>, // the speakers' power above 4 kHz, and in all: is it a phone line?
    known: Mutex<Vec<(usize, Print)>>, // the voices heard long enough to tell words apart by (Dictate says)
    settling: Mutex<Sender<Option<Stretch>>>,
    stopped: AtomicBool,
    settled: (Mutex<bool>, Condvar),
}

impl Call {
    pub fn new(id: u64, models: Arc<Models>, voices: bool, segmenter: bool, out: Out) -> Arc<Self> {
        let (settling, to_settle) = channel::<Option<Stretch>>();
        let call = Arc::new(Self {
            id,
            out,
            models,
            voices,
            segmenter,
            echo: Mutex::default(),
            recent: Mutex::new(Recent::new(RECENT)),
            band: Mutex::new((0.0, 0.0)),
            known: Mutex::default(),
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
                ours.send("settled", "them", stretch.start, false, parts);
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

    pub fn know(&self, known: Vec<(usize, Print)>) {
        *self.known.lock().unwrap() = known;
    }

    /// From an ear (on its thread): a stretch transcribed, or what's being said so far.
    pub fn hear(&self, who: &str, heard: Heard) {
        match heard {
            Heard::Preview { start, text, at, tail } => {
                let echoed = who == "me" && self.echo.lock().unwrap().echo(at, &tail);
                let text = if echoed { Value::Null } else { json!(text) }; // (the speakers, not you)
                let head = json!({"event": "preview", "call": self.id, "who": who, "start": start, "text": text});
                let _ = self.out.send(Message { head, block: Vec::new() });
            }
            Heard::Text { start, end, text, words, samples } => {
                let words: Words = words.into_iter().map(|(at, word)| (at as f64, word)).collect();
                if who == "me" {
                    let parts = parts_of(&self.models, &samples, &words, None, &|s| self.print(s));
                    let said = said_in(&parts, &words, &text);
                    let mut kept = Vec::new();
                    for ((a, b), text) in parts.into_iter().zip(said) {
                        if !text.is_empty() && !self.echo.lock().unwrap().echo(start + a, between(&samples, a, b)) {
                            kept.push(Part { start: start + a, end: start + b, text, voice: None });
                        }
                    }
                    return self.send("heard", who, start, false, kept);
                }
                if !self.voices {
                    return self.send("heard", who, start, false, vec![Part { start, end, text, voice: None }]);
                }
                let narrow = {
                    let (high, total) = band(&samples);
                    let mut so_far = self.band.lock().unwrap();
                    *so_far = (so_far.0 + high, so_far.1 + total);
                    so_far.0 < 0.0005 * if so_far.1 == 0.0 { 1.0 } else { so_far.1 } // next to nothing above 4 kHz
                };
                if self.segmenter {
                    // whose it is, provisionally: split once more is heard
                    self.send("heard", who, start, true, vec![Part { start, end, text: text.clone(), voice: None }]);
                    let _ = self.settling.lock().unwrap().send(Some(Stretch { start, end, text, samples, words, narrow }));
                    return;
                }
                let known = self.known.lock().unwrap().clone();
                let found = voiced_parts(&self.models, &samples, &words, narrow, &known, &|s| self.print(s));
                let places: Vec<(f64, f64)> = found.iter().map(|(a, b, _, _)| (*a, *b)).collect();
                let said = said_in(&places, &words, &text);
                let parts = found.into_iter().zip(said).filter(|(_, text)| !text.is_empty()).map(|((a, b, print, whose), text)| {
                    Part { start: start + a, end: start + b, text, voice: Some((print, narrow, whose)) }
                });
                self.send("heard", who, start, false, parts.collect());
            }
        }
    }

    fn print(&self, samples: &[f32]) -> Print {
        self.models.voiceprint(samples).iter().map(|x| *x as f64).collect()
    }

    /// The parts of a stretch said by one voice each: cut where the segmentation model, hearing from up to
    /// WINDOW seconds before it to AHEAD after, hears the voice change; each change moved to the gap between
    /// words. (If the model hears no sound to go by, it's kept whole: what was said is never lost.)
    fn split(&self, stretch: &Stretch) -> Vec<Part> {
        let (at, window) = self.recent.lock().unwrap().audio((stretch.end - WINDOW).min(stretch.start), stretch.end + AHEAD);
        let length = stretch.samples.len() as f64 / R;
        let mut edges = vec![0.0];
        if !window.is_empty() {
            let cuts = self.models.changes(&window).into_iter().map(|c| c as f64 + at - stretch.start);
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

    fn send(&self, event: &str, who: &str, stretch: f64, pending: bool, parts: Vec<Part>) {
        let mut block = Vec::new();
        let parts: Vec<Value> = parts
            .into_iter()
            .map(|part| {
                let told = part.voice.as_ref().map(|(print, narrow, whose)| {
                    block.extend(print.iter().flat_map(|x| (*x as f32).to_le_bytes()));
                    (*narrow, *whose)
                });
                json!({
                    "start": part.start, "end": part.end, "text": part.text, "voice": told.is_some(),
                    "narrow": told.is_some_and(|t| t.0), "likely": told.and_then(|t| t.1),
                })
            })
            .collect();
        let head = json!({"event": event, "call": self.id, "who": who, "stretch": stretch, "pending": pending, "parts": parts});
        let _ = self.out.send(Message { head, block });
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
