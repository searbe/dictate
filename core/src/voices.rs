//! Telling voices apart: the voices in one transcript, from a voiceprint of each part heard (models.rs).
//!
//! Each part of a stretch heard is given to the voice it's closest to, or (if it's long enough to tell, and
//! close to none) to a new voice; then every part heard so far is given again to the voice it's now closest
//! to, a couple of times over, as each voice's sound becomes clearer with more of it heard (so a voice found
//! early on from a little speech doesn't split one person in two). A voice has a name (none until named,
//! unless it was a remembered voice); else it's "Speaker N", N for the order the voices first spoke in, named
//! or not (so naming one doesn't change the others' numbers), apart from those recognised as remembered voices
//! (which never had a number).
use std::collections::{HashMap, HashSet};

/// How similar two voiceprints must be to be the same voice; phone audio (nothing above 3.4 kHz) makes
/// everyone sound more alike, so it needs a closer match.
pub fn same(narrow: bool) -> f64 {
    if narrow { 0.6 } else { 0.42 }
}
const REMEMBERED: f64 = 0.55; // a remembered voice: a closer match, as a wrong name is worse than "Speaker 3"
pub const SHORT: f64 = 2.0; // seconds: a part this short is too little to tell a new voice by
pub const KNOWN: f64 = 15.0; // seconds of a voice heard, for words to be told apart by it
/// A voice heard less than KNOWN seconds this like another (all their parts) is it.
fn merged(narrow: bool) -> f64 {
    if narrow { 0.7 } else { 0.5 }
}
const SHORT_COUNTS: f64 = 0.3; // how much a short part counts towards its voice's sound, for each second of it
const REGROUP: usize = 2; // times every part is given again to the voice it's closest to, after each new one

pub type Print = Vec<f64>;

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn norm(a: &[f64]) -> f64 {
    dot(a, a).sqrt()
}

#[derive(Default)]
pub struct Voices {
    prints: Vec<Print>,   // each part's voiceprint,
    seconds: Vec<f64>,    // length
    pub of: Vec<usize>,   // and voice
    told: Vec<bool>,      // whether each part's voice was told word by word, so stays (see regroup)
    pub names: HashMap<usize, String>,
    next: usize,
    narrow: bool,
    recognised: HashSet<usize>,
    known: Vec<(String, Print)>, // the remembered voices
}

impl Voices {
    pub fn new(remembered: Vec<(String, Print)>) -> Self {
        Self { known: remembered, ..Default::default() }
    }

    /// The voices, in the order they first spoke.
    fn order(&self) -> Vec<usize> {
        let mut seen = Vec::new();
        for voice in &self.of {
            if !seen.contains(voice) {
                seen.push(*voice);
            }
        }
        seen
    }

    /// How much each part counts towards its voice's sound: how long it is, but a short part (too little to
    /// tell a voice by, given to whichever it's closest to) next to nothing, so that two people's first few
    /// words given to one voice don't make a voice that sounds like both of them.
    fn weights(&self) -> Vec<f64> {
        self.seconds.iter().map(|s| if *s >= SHORT { *s } else { SHORT_COUNTS * s }).collect()
    }

    /// Each voice's sound (a unit vector): the average of its parts' voiceprints, weighted; in order().
    pub fn centres(&self) -> Vec<(usize, Print)> {
        let weights = self.weights();
        let mut totals: Vec<(usize, Print)> = Vec::new();
        for ((voice, print), weight) in self.of.iter().zip(&self.prints).zip(&weights) {
            let at = totals.iter().position(|(v, _)| v == voice).unwrap_or_else(|| {
                totals.push((*voice, vec![0.0; print.len()]));
                totals.len() - 1
            });
            for (total, x) in totals[at].1.iter_mut().zip(print) {
                *total += x * weight;
            }
        }
        for (_, total) in &mut totals {
            let length = norm(total);
            if length != 0.0 {
                total.iter_mut().for_each(|x| *x /= length);
            }
        }
        totals
    }

    /// Add a part heard; returns its number (its voice can change as more is heard: see label()). likely: the
    /// voice it was told to be, word by word: a short part's is (too short to tell by its voiceprint as a whole).
    pub fn voice(&mut self, print: Print, seconds: f64, narrow: bool, likely: Option<usize>) -> usize {
        let centres = self.centres();
        let mut best: Option<(usize, f64)> = None;
        for (voice, centre) in &centres {
            let similar = dot(&print, centre);
            if best.is_none_or(|(_, most)| similar > most) {
                best = Some((*voice, similar));
            }
        }
        let told = seconds < SHORT && likely.is_some_and(|voice| centres.iter().any(|(v, _)| *v == voice));
        if told {
            best = Some((likely.unwrap(), 1.0));
        }
        self.told.push(told);
        self.narrow = narrow;
        match best {
            Some((voice, similar)) if similar >= same(narrow) || seconds < SHORT => self.of.push(voice),
            _ => {
                self.of.push(self.next);
                if let Some(name) = self.recognise(&print) {
                    self.names.insert(self.next, name);
                    self.recognised.insert(self.next);
                }
                self.next += 1;
            }
        }
        self.prints.push(print);
        self.seconds.push(seconds);
        self.regroup();
        self.of.len() - 1
    }

    /// Give every part to the voice it's closest to: its own as it would be without it, or another. A part
    /// that is a voice on its own goes only if it's the same voice (same()) as another.
    fn regroup(&mut self) {
        let weights = self.weights();
        for _ in 0..REGROUP {
            let ids = self.order();
            let mut of: Vec<usize> = self.of.iter().map(|v| ids.iter().position(|id| id == v).unwrap()).collect();
            let size = self.prints.first().map_or(0, Vec::len);
            let mut totals = vec![vec![0.0; size]; ids.len()];
            for ((k, print), weight) in of.iter().zip(&self.prints).zip(&weights) {
                for (total, x) in totals[*k].iter_mut().zip(print) {
                    *total += x * weight;
                }
            }
            let mut norms: Vec<f64> = totals.iter().map(|t| norm(t)).collect();
            for i in 0..self.prints.len() {
                if self.told[i] {
                    continue; // its words were compared with the voices: better than its voiceprint as a whole
                }
                let (print, weight) = (&self.prints[i], weights[i]);
                let own: Print = totals[of[i]].iter().zip(print).map(|(t, x)| t - x * weight).collect(); // without it
                let alone = norm(&own) < 1e-6;
                let (mut best, mut most) = (0, f64::NEG_INFINITY);
                for k in 0..ids.len() {
                    let similar = if k != of[i] {
                        dot(&totals[k], print) / if norms[k] > 0.0 { norms[k] } else { 1.0 }
                    } else if alone {
                        -1.0
                    } else {
                        dot(&own, print) / norm(&own)
                    };
                    if similar > most {
                        (best, most) = (k, similar);
                    }
                }
                if best != of[i] && !(alone && most < same(self.narrow)) {
                    for (total, x) in totals[best].iter_mut().zip(print) {
                        *total += x * weight;
                    }
                    norms[of[i]] = norm(&own);
                    norms[best] = norm(&totals[best]);
                    totals[of[i]] = own;
                    of[i] = best;
                }
            }
            self.of = of.iter().map(|k| ids[*k]).collect();
        }
        self.merge();
    }

    fn heard(&self) -> HashMap<usize, f64> {
        let mut heard = HashMap::new();
        for (voice, seconds) in self.of.iter().zip(&self.seconds) {
            *heard.entry(*voice).or_insert(0.0) += seconds;
        }
        heard
    }

    /// Make a voice heard only a little (less than KNOWN seconds) that sounds like another overall part of it:
    /// a voice found from a few words unlike the rest of someone's can keep a few more of theirs, each a little
    /// closer to it than to anyone (regroup() moves parts one at a time). Two people each heard for a while are
    /// left apart, however alike (two voices on one line can be). A named voice stays.
    fn merge(&mut self) {
        loop {
            let (centres, heard) = (self.centres(), self.heard());
            let mut closest: Option<(f64, usize, usize)> = None;
            for (a, centre) in &centres {
                if heard[a] >= KNOWN || self.names.contains_key(a) {
                    continue;
                }
                for (b, other) in &centres {
                    let pair = (dot(centre, other), *a, *b);
                    if a != b && closest.is_none_or(|most| pair.partial_cmp(&most) == Some(std::cmp::Ordering::Greater)) {
                        closest = Some(pair);
                    }
                }
            }
            match closest {
                Some((similar, drop, keep)) if similar >= merged(self.narrow) => {
                    self.of.iter_mut().filter(|v| **v == drop).for_each(|v| *v = keep);
                }
                _ => return,
            }
        }
    }

    /// The remembered voice this is, if any (and not already in this transcript).
    fn recognise(&self, print: &[f64]) -> Option<String> {
        let mut best: Option<(f64, &String)> = None;
        for (name, known) in &self.known {
            let found = (dot(print, known), name);
            if !self.names.values().any(|taken| taken == name) && best.is_none_or(|most| found > most) {
                best = Some(found);
            }
        }
        best.filter(|(similar, _)| *similar >= REMEMBERED).map(|(_, name)| name.clone())
    }

    /// What the voice of this part is called.
    pub fn label(&self, part: usize) -> String {
        let voice = self.of[part];
        if let Some(name) = self.names.get(&voice).filter(|name| !name.is_empty()) {
            return name.clone();
        }
        let numbered: Vec<usize> = self.order().into_iter().filter(|v| !self.recognised.contains(v)).collect();
        format!("Speaker {}", numbered.iter().position(|v| *v == voice).map_or(0, |n| n + 1))
    }

    /// The voice shown as label.
    pub fn find(&self, label: &str) -> Option<usize> {
        (0..self.of.len()).find(|part| self.label(*part) == label).map(|part| self.of[part])
    }

    /// Name a voice. Naming it the same as another voice in this transcript makes them one voice.
    pub fn rename(&mut self, voice: usize, name: &str) -> usize {
        match self.find(name) {
            Some(other) if other != voice => {
                self.of.iter_mut().filter(|v| **v == voice).for_each(|v| *v = other);
                self.names.remove(&voice);
                other
            }
            _ => {
                self.names.insert(voice, name.into());
                voice
            }
        }
    }

    /// The voices heard for at least this many seconds (enough to tell words apart by), and their sound.
    pub fn told_apart(&self, at_least: f64) -> Vec<(usize, Print)> {
        let heard = self.heard();
        self.centres().into_iter().filter(|(voice, _)| heard[voice] >= at_least).collect()
    }

    /// Every voice in this transcript: what it's called, and its sound.
    pub fn labelled(&self) -> Vec<(String, Print)> {
        self.centres()
            .into_iter()
            .map(|(voice, centre)| (self.label(self.of.iter().position(|v| *v == voice).unwrap()), centre))
            .collect()
    }
}

const SLICE: f64 = 1.5; // seconds: the slices turns() compares,
const STEP: f64 = 0.5; // and how far apart they start
/// The voice changes where before and after are less similar than this.
fn change(narrow: bool) -> f64 {
    if narrow { 0.6 } else { 0.45 }
}
const WINDOW: f64 = 0.8; // seconds: by_word's windows,
const HOP: f64 = 0.2; // and how far apart they start
const BRIEF: f64 = 0.7; // seconds: a run of a word or two shorter than this is another voice only if it's a sentence
const RATE: f64 = 16000.0;

/// start, start + step, ... below stop (as numpy.arange).
fn range(start: f64, stop: f64, step: f64) -> Vec<f64> {
    (0..((stop - start) / step).ceil().max(0.0) as usize).map(|i| start + i as f64 * step).collect()
}

fn sum(prints: &[Print]) -> Print {
    let mut total = vec![0.0; prints.first().map_or(0, Vec::len)];
    for print in prints {
        total.iter_mut().zip(print).for_each(|(t, x)| *t += x);
    }
    total
}

fn mean(prints: &[&Print]) -> Print {
    let mut total = vec![0.0; prints.first().map_or(0, |p| p.len())];
    for print in prints {
        total.iter_mut().zip(print.iter()).for_each(|(t, x)| *t += x / prints.len() as f64);
    }
    total
}

fn between(samples: &[f32], from: f64, to: f64) -> &[f32] {
    let at = |seconds: f64| ((seconds * RATE) as isize).clamp(0, samples.len() as isize) as usize;
    &samples[at(from)..at(to).max(at(from))]
}

/// The parts of a stretch spoken by one voice each (the whole of it, mostly), in seconds: found from
/// voiceprints (print: of a piece of sound) of short overlapping slices, cut where before and after differ.
pub fn turns(samples: &[f32], narrow: bool, print: &dyn Fn(&[f32]) -> Print) -> Vec<(f64, f64)> {
    let seconds = samples.len() as f64 / RATE;
    if seconds < 2.0 * SLICE {
        return vec![(0.0, seconds)];
    }
    let starts = range(0.0, seconds - SLICE + 1e-6, STEP);
    let prints: Vec<Print> = starts.iter().map(|t| print(between(samples, *t, t + SLICE))).collect();
    let apart = (SLICE / STEP).round() as usize; // slices this many apart don't overlap

    // slices a..b: the cut points (as slices), each with a slice or more either side
    fn split(prints: &[Print], a: usize, b: usize, apart: usize, narrow: bool, cuts: &mut Vec<usize>) {
        let (mut best, mut at) = (1.0, None);
        for k in a + apart..b {
            // cut where slice k starts: before it, the slices that end by then
            let (before, after) = (sum(&prints[a..k - apart + 1]), sum(&prints[k..b]));
            let similar = dot(&before, &after) / (norm(&before) * norm(&after));
            if similar < best {
                (best, at) = (similar, Some(k));
            }
        }
        if let Some(at) = at.filter(|_| best < change(narrow)) {
            split(prints, a, at - apart + 1, apart, narrow, cuts); // left: slices ending by the cut
            cuts.push(at);
            split(prints, at, b, apart, narrow, cuts);
        }
    }
    let mut cuts = Vec::new();
    split(&prints, 0, starts.len(), apart, narrow, &mut cuts);

    // to the tenth of a second: where the slice before and the slice after differ most
    let exact = |cut: f64| {
        let mut near: Vec<f64> =
            range(cut - STEP, cut + STEP + 1e-6, 0.1).into_iter().filter(|c| SLICE <= *c && *c <= seconds - SLICE).collect();
        if near.is_empty() {
            near.push(cut);
        }
        let (mut best, mut least) = (near[0], f64::INFINITY);
        for c in near {
            let similar = dot(&print(between(samples, c - SLICE, c)), &print(between(samples, c, c + SLICE)));
            if similar < least {
                (best, least) = (c, similar);
            }
        }
        best
    };
    let mut edges = vec![0.0];
    edges.extend(cuts.into_iter().map(|k| exact(starts[k])));
    edges.push(seconds);
    edges.windows(2).map(|pair| (pair[0], pair[1])).collect()
}

/// A part of a stretch said by one voice: from, to (seconds), its voiceprint, and whose it is, if told.
pub type Part = (f64, f64, Print, Option<usize>);

/// The parts of a stretch spoken by one voice each, told apart a word at a time by which of the known voices
/// (two or more, each heard KNOWN seconds or more) it sounds most like, in short windows around it; the voice
/// is None if it's long enough to tell (SHORT) and like none of them: someone new, for Voices to find. Catches
/// a "yeah" or a quick reply between someone's sentences, which turns() (comparing 1.5 s slices, with no idea
/// who's who) can't. A run of a word or two that isn't a sentence of its own (BRIEF) stays with the voice
/// around it: one word's window often hears its neighbours.
pub fn by_word(
    samples: &[f32], words: &[(f64, String)], known: &[(usize, Print)], narrow: bool, print: &dyn Fn(&[f32]) -> Print,
) -> Vec<Part> {
    let seconds = samples.len() as f64 / RATE;
    if words.is_empty() || seconds < WINDOW {
        return vec![(0.0, seconds, print(samples), None)]; // (it's whoever it sounds like as a whole)
    }
    let whole = print(samples);
    let closest = known.iter().map(|(_, centre)| dot(centre, &whole)).fold(f64::NEG_INFINITY, f64::max);
    if seconds >= SHORT && closest < same(narrow) {
        return vec![(0.0, seconds, whole, None)];
    }
    let mids = range(WINDOW / 2.0, (seconds - WINDOW / 2.0).max(WINDOW / 2.0) + 1e-6, HOP);
    let prints: Vec<Print> = mids.iter().map(|m| print(between(samples, m - WINDOW / 2.0, m + WINDOW / 2.0))).collect();
    let nearest = |to: f64| {
        (0..mids.len()).min_by(|a, b| (mids[*a] - to).abs().total_cmp(&(mids[*b] - to).abs())).unwrap_or(0)
    };
    let starts: Vec<f64> = words.iter().map(|(t, _)| *t).collect();
    let mut ends: Vec<f64> = starts[1..].to_vec();
    ends.push(seconds);
    let mut who: Vec<usize> = Vec::new(); // each word's voice (its place in known)
    for (t, e) in starts.iter().zip(&ends) {
        let mid = (t + e.min(t + 0.6)) / 2.0; // (a word's end isn't given: the next one's start, or 0.6 s on at most)
        let mut near: Vec<&Print> =
            mids.iter().zip(&prints).filter(|(m, _)| (*m - mid).abs() <= (WINDOW / 2.0).max(HOP)).map(|(_, p)| p).collect();
        if near.is_empty() {
            near.push(&prints[nearest(mid)]);
        }
        let around = mean(&near);
        let (mut best, mut most) = (0, f64::NEG_INFINITY);
        for (k, (_, centre)) in known.iter().enumerate() {
            let similar = dot(&around, centre);
            if similar > most {
                (best, most) = (k, similar);
            }
        }
        who.push(best);
    }

    let ends_sentence = |word: &str| word.trim_end().ends_with(['.', '?', '!']);
    loop {
        // a brief run that isn't a sentence of its own joins the voice before it (or after, first)
        let mut runs: Vec<(usize, usize, usize)> = vec![(who[0], 0, 1)];
        for i in 1..who.len() {
            if who[i] == runs.last().unwrap().0 {
                runs.last_mut().unwrap().2 = i + 1;
            } else {
                runs.push((who[i], i, i + 1));
            }
        }
        let mut changed = false;
        if runs.len() > 1 {
            for (k, (_, a, b)) in runs.iter().enumerate() {
                let brief = b - a <= 2 || ends[b - 1] - starts[*a] < BRIEF;
                let sentence = (*a == 0 || ends_sentence(&words[a - 1].1)) && (*b == words.len() || ends_sentence(&words[b - 1].1));
                if brief && !sentence {
                    let other = if k > 0 { runs[k - 1].0 } else { runs[k + 1].0 };
                    who[*a..*b].fill(other);
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let mut edges = vec![0usize];
    for i in 1..who.len() {
        if who[i] != who[i - 1] {
            // a change of voice: at the end of a sentence, if one's within two words of it
            let from = (edges.last().unwrap() + 1).max(i.saturating_sub(2));
            let sentence = (from..who.len().min(i + 3)).filter(|j| ends_sentence(&words[j - 1].1)).min_by_key(|j| j.abs_diff(i));
            edges.push(sentence.unwrap_or(i));
        }
    }
    edges.sort();
    edges.dedup();
    let mut voice: Vec<usize> = Vec::new(); // each part's: most of its words'
    for (k, i) in edges.iter().enumerate() {
        let theirs = &who[*i..edges.get(k + 1).copied().unwrap_or(who.len())];
        let mut most = (0, 0);
        for candidate in 0..known.len() {
            let count = theirs.iter().filter(|w| **w == candidate).count();
            if count > most.1 {
                most = (candidate, count);
            }
        }
        voice.push(most.0);
    }
    let keep: Vec<usize> = (0..edges.len()).filter(|k| *k == 0 || voice[*k] != voice[k - 1]).collect(); // (two the same: one)
    let (edges, voice): (Vec<usize>, Vec<usize>) = keep.iter().map(|k| (edges[*k], voice[*k])).unzip();
    let mut parts = Vec::new();
    for (k, i) in edges.iter().enumerate() {
        let a = if k == 0 { 0.0 } else { starts[*i] - 0.01 }; // just before the word that starts the part
        let b = if k == edges.len() - 1 { seconds } else { starts[edges[k + 1]] - 0.01 };
        let vector = if edges.len() == 1 {
            whole.clone()
        } else if b - a >= SHORT {
            print(between(samples, a, b))
        } else {
            let mut inside: Vec<&Print> = mids.iter().zip(&prints).filter(|(m, _)| **m >= a && **m <= b).map(|(_, p)| p).collect();
            if inside.is_empty() {
                inside.push(&prints[nearest((a + b) / 2.0)]);
            }
            mean(&inside)
        };
        let length = match norm(&vector) {
            0.0 => 1.0,
            length => length,
        };
        parts.push((a, b, vector.iter().map(|x| x / length).collect(), Some(known[voice[k]].0)));
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axis(i: usize) -> Print {
        let mut v = vec![0.0; 192];
        v[i] = 1.0;
        v
    }

    fn mix(parts: &[(f64, usize)]) -> Print {
        let mut v = vec![0.0; 192];
        for (much, i) in parts {
            v[*i] += much;
        }
        let length = norm(&v);
        v.iter().map(|x| x / length).collect()
    }

    fn labels(found: &Voices) -> HashSet<String> {
        (0..found.of.len()).map(|part| found.label(part)).collect()
    }

    #[test]
    fn a_voice_keeps_its_number_when_another_is_named() {
        let mut found = Voices::default();
        let (first, second) = (found.voice(axis(0), 3.0, false, None), found.voice(axis(1), 3.0, false, None));
        let one = found.find("Speaker 1").unwrap();
        found.rename(one, "Sarah");
        assert_eq!((found.label(first), found.label(second)), ("Sarah".into(), "Speaker 2".into()));
    }

    #[test]
    fn naming_two_voices_the_same_makes_them_one() {
        let mut found = Voices::default();
        let (first, second) = (found.voice(axis(0), 3.0, false, None), found.voice(axis(1), 3.0, false, None));
        found.rename(found.of[first], "Sarah");
        found.rename(found.of[second], "Sarah");
        assert_eq!(found.of[first], found.of[second]);
        assert_eq!(found.label(second), "Sarah");
    }

    #[test]
    fn a_part_told_apart_word_by_word_keeps_the_voice_it_was_given() {
        let mut found = Voices::default();
        let (first, second) = (found.voice(axis(0), 5.0, false, None), found.voice(axis(1), 5.0, false, None));
        let part = found.voice(mix(&[(0.4, 0), (0.9, 1)]), 1.0, false, Some(found.of[first]));
        assert_eq!(found.label(part), found.label(first));
        assert_ne!(found.label(part), found.label(second));
    }

    #[test]
    fn a_long_part_unlike_the_voice_it_was_given_is_someone_new() {
        let mut found = Voices::default();
        let first = found.voice(axis(0), 5.0, false, None);
        found.voice(axis(1), 5.0, false, None);
        let part = found.voice(axis(2), 6.0, false, Some(found.of[first]));
        assert_eq!(found.label(part), "Speaker 3");
    }

    /// Someone heard for 20 s, then a new voice from `starts` seconds of words 0.4 like theirs, then more words
    /// (`then` seconds each) closer to the new voice than to them, but that make it sound more like them.
    fn drifting(starts: f64, then: f64) -> (Voices, usize) {
        let mut found = Voices::default();
        let first = (0..4).map(|_| found.voice(axis(0), 5.0, false, None)).collect::<Vec<_>>()[0];
        found.voice(mix(&[(0.4, 0), ((1.0f64 - 0.16).sqrt(), 1)]), starts, false, None);
        for _ in 0..3 {
            found.voice(mix(&[(0.6, 0), (0.8, 1)]), then, false, None);
        }
        (found, first)
    }

    #[test]
    fn a_voice_from_a_few_words_that_turns_out_to_sound_like_another_becomes_it() {
        let (found, first) = drifting(2.5, 2.5); // 10 s in all
        assert_eq!(labels(&found), HashSet::from([found.label(first)]));
    }

    #[test]
    fn two_people_each_heard_for_a_while_stay_apart_however_alike() {
        let (found, _) = drifting(16.0, 6.0);
        assert_eq!(labels(&found).len(), 2);
    }

    #[test]
    fn a_remembered_voice_is_named_and_has_no_number() {
        let mut found = Voices::new(vec![("Sarah".into(), axis(1))]);
        let (first, second) = (found.voice(axis(0), 3.0, false, None), found.voice(axis(1), 3.0, false, None));
        let third = found.voice(axis(2), 3.0, false, None);
        assert_eq!(
            (found.label(first), found.label(second), found.label(third)),
            ("Speaker 1".into(), "Sarah".into(), "Speaker 2".into())
        );
    }
}
