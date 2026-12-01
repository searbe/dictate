//! Saved transcripts: a call's Markdown file in data/transcripts/, named by when it started (STAMP), and what's
//! kept beside it: an Ogg Opus recording per source ("<stamp> me.ogg", "<stamp> them.ogg": about 12 MB an hour
//! each, kept as long as "keep recordings" says), its topics ("<stamp> topics.json", with which paragraph is on
//! which, by their place in it), its summary ("<stamp> summary.json") and, while remembering voices is on, its
//! voiceprints ("<stamp> voices.json"), so a voice can be named (and remembered) after the call.
//!
//! Here: how the lines kept of a call become that file (paragraphs, markdown), reading it back (read, saved),
//! and what can be done to a saved one: play it (mixdown, cut), name a voice in it (rename), delete part of it
//! (trim) or all of it (delete), and write its final summary if Dictate quit before it did (waiting,
//! final_summary). The topics and the summary themselves belong to other modules: here they're read as the JSON
//! they're saved as.
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use chrono::{Duration, NaiveDateTime, Timelike};
use serde_json::{Map, Value, json};

use crate::models::RATE;
use crate::voices::Print;
use crate::{audio, paths, store};

pub const SOURCES: [(&str, bool); 2] = [("me", false), ("them", true)]; // who, recorded from the speakers
pub const ME: &str = "Me";
pub const THEM: &str = "Them";
pub const JOIN: f64 = 10.0; // seconds: a stretch this soon after the same person's last one continues their paragraph
pub const STAMP: &str = "%Y-%m-%d %H.%M.%S"; // a transcript's file name: when it started
pub const MIXES: usize = 2; // mixed calls kept, to play from again without decoding them again (a WAV is about
// 115 MB an hour)
const TITLE: &str = "%A %-d %B %Y, %H:%M"; // when it started, as its heading says it

/// What's kept of a call, a line per stretch, in time order: (who: "me" or "them", start, end (seconds since it
/// started), text, who's name).
pub type Line = (String, f64, f64, String, String);
/// A paragraph of a transcript: (clock time "HH:MM:SS", who's name, text).
pub type Paragraph = (String, String, String);

/// A saved transcript. ended: when it says it lasted until (the next day's, if that's before it started), or
/// when it started. length: how long it says it lasted ("" if it doesn't).
#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    pub path: PathBuf,
    pub started: NaiveDateTime,
    pub ended: NaiveDateTime,
    pub length: String,
    pub paragraphs: Vec<Paragraph>,
    pub changed: SystemTime,
}

/// The line of a transcript that says how long it lasted: "Lasted 27 min, until 10:27."
#[derive(Debug, Clone, PartialEq)]
pub struct Lasted {
    pub line: String,
    pub length: String,
    pub hour: u32,
    pub minute: u32,
}

/// Which part of a transcript trim keeps: what's before a paragraph, or from it on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Keep {
    Before,
    From,
}

/// The name of a source in a transcript when its voices aren't told apart.
pub fn name(who: &str) -> &'static str {
    if who == "me" { ME } else { THEM }
}

/// Where transcripts are saved.
pub fn folder() -> PathBuf {
    paths::data().join("transcripts")
}

/// Where mixdown keeps the mixed calls: in the user's cache folder.
pub fn mixes() -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|folder| folder.is_absolute());
    let cache = cache.unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"));
    cache.join("dictate").join("mixes")
}

/// How long a call has been going, as a timer shows it: e.g. "4:07", "1:02:09".
pub fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 { format!("{hours}:{minutes:02}:{seconds:02}") } else { format!("{minutes}:{seconds:02}") }
}

/// e.g. "under a minute", "27 min", "1 h 05 min".
pub fn length(seconds: f64) -> String {
    let minutes = (seconds / 60.0).round_ties_even() as i64; // (halves to the even minute, as Python rounds)
    if seconds < 60.0 {
        "under a minute".into()
    } else if minutes < 60 {
        format!("{minutes} min")
    } else {
        format!("{} h {:02} min", minutes / 60, minutes % 60)
    }
}

fn stem(path: &Path) -> String {
    path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The files beside the transcript at path that are named after it: "<its name> <something>".
fn beside(path: &Path) -> Vec<PathBuf> {
    named(path.parent().unwrap_or(Path::new("")), &format!("{} ", stem(path)), "")
}

/// The files in folder whose names start and end like this, in the order of their names.
fn named(folder: &Path, starts: &str, ends: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let fits = |name: &str| name.len() >= starts.len() + ends.len() && name.starts_with(starts) && name.ends_with(ends);
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| fits(&entry.file_name().to_string_lossy()))
        .map(|entry| entry.path())
        .collect();
    found.sort();
    found
}

fn changed(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|file| file.modified()).ok()
}

/// The recordings saved beside the transcript at path.
pub fn recordings(path: &Path) -> Vec<PathBuf> {
    let is_sound = |file: &PathBuf| file.extension().is_some_and(|kind| kind == "ogg" || kind == "wav");
    beside(path).into_iter().filter(is_sound).collect()
}

/// Where the summary of the transcript at path is kept.
pub fn summary_file(path: &Path) -> PathBuf {
    path.with_file_name(format!("{} summary.json", stem(path)))
}

/// The summary of the saved transcript at path, as it's saved ({"text", "final", "slices", "waiting"}), or None.
pub fn read_summary(path: &Path) -> Option<Value> {
    store::read_json(&summary_file(path)).filter(|data| data.get("text").is_some())
}

/// Where the topics of the transcript at path are kept, with which paragraph is on which.
pub fn topics_file(path: &Path) -> PathBuf {
    path.with_file_name(format!("{} topics.json", stem(path)))
}

/// The topics of the saved transcript at path, as they're saved ({"topics", "of": its paragraphs by their place
/// in it, "now", "small"}), or None.
pub fn read_topics(path: &Path) -> Option<Value> {
    store::read_json(&topics_file(path))
}

/// [(place, who, text)]: a saved transcript's paragraphs as lines for the topics.
pub fn numbered(paragraphs: &[Paragraph]) -> Vec<(usize, String, String)> {
    paragraphs.iter().enumerate().map(|(i, (_, who, text))| (i, who.clone(), text.clone())).collect()
}

/// The topics as Markdown, to go above the transcript ("" if there are none). people: for each topic, who
/// started it, then who else spoke on it.
pub fn topics_markdown(topics: &[Value], people: &[Vec<String>]) -> String {
    if topics.is_empty() {
        return String::new();
    }
    let mut lines = String::new();
    for (topic, who) in topics.iter().zip(people) {
        let points: Vec<&str> = topic["points"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let who = if who.is_empty() { String::new() } else { format!(" ({})", who.join(", ")) };
        lines += &format!("- **{}**{who}: {}\n", topic["title"].as_str().unwrap_or_default(), points.join(" "));
    }
    format!("\n## Topics\n\n{lines}")
}

/// The summary as part of the transcript's Markdown (its headings a level down, under "## Summary").
pub fn summary_markdown(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let lines: Vec<String> =
        text.split('\n').map(|line| if line.starts_with("## ") { format!("#{line}") } else { line.into() }).collect();
    format!("\n## Summary\n\n{}\n", lines.join("\n"))
}

/// The line of a transcript's text that says how long it lasted, if it has one.
pub fn lasted(text: &str) -> Option<Lasted> {
    text.split('\n').find_map(|line| {
        let rest = line.strip_prefix("Lasted ")?;
        let cut = rest.len().checked_sub(14).filter(|&cut| cut > 0 && rest.is_char_boundary(cut))?;
        let (length, until) = rest.split_at(cut); // ", until 10:27."
        let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit()).then(|| part.parse::<u32>().ok()).flatten();
        let fits = until.is_ascii() && until.starts_with(", until ") && &until[10..11] == ":" && until.ends_with('.');
        if !fits {
            return None;
        }
        let (hour, minute) = (digits(&until[8..10])?, digits(&until[11..13])?);
        Some(Lasted { line: line.into(), length: length.into(), hour, minute })
    })
}

/// Whether text is a clock time as a paragraph has it: "10:00:05".
fn is_clock(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 8 && bytes.iter().enumerate().all(|(i, b)| if i % 3 == 2 { *b == b':' } else { b.is_ascii_digit() })
}

/// A line of a transcript that starts a paragraph, "**10:00:05 Them:** Shall we start?", in its parts.
fn paragraph(line: &str) -> Option<Paragraph> {
    let rest = line.strip_prefix("**")?;
    let clock = rest.get(..8).filter(|clock| is_clock(clock))?;
    let rest = rest[8..].strip_prefix(' ')?;
    let first = rest.chars().next()?.len_utf8(); // (a name is at least a letter long)
    let ends = first + rest[first..].find(":** ")?;
    Some((clock.into(), rest[..ends].into(), rest[ends + 4..].into()))
}

/// The paragraphs in a transcript's text.
pub fn paragraphs_in(text: &str) -> Vec<Paragraph> {
    text.split('\n').filter_map(paragraph).collect()
}

/// The saved transcript at path, or None if it isn't one (its name isn't when it started, or it can't be read).
pub fn read(path: &Path) -> Option<Saved> {
    let started = NaiveDateTime::parse_from_str(&stem(path), STAMP).ok()?;
    let text = std::fs::read_to_string(path).ok()?;
    let changed = changed(path)?;
    let lasted = lasted(&text);
    let until = lasted.as_ref().and_then(|lasted| started.date().and_hms_opt(lasted.hour, lasted.minute, 0));
    let mut ended = until.unwrap_or(started);
    if ended < started.with_second(0).unwrap_or(started) {
        ended += Duration::days(1);
    }
    Some(Saved {
        path: path.into(),
        started,
        ended: ended.max(started),
        length: lasted.map(|lasted| lasted.length).unwrap_or_default(),
        paragraphs: paragraphs_in(&text),
        changed,
    })
}

/// Where each of a saved transcript's paragraphs starts, in seconds into its call (by their clocks).
pub fn offsets(item: &Saved) -> Vec<i64> {
    let first = item.started.num_seconds_from_midnight() as i64;
    let seconds = |clock: &str| clock.split(':').fold(0i64, |sum, part| sum * 60 + part.parse::<i64>().unwrap_or(0));
    item.paragraphs.iter().map(|(clock, _, _)| (seconds(clock) - first).rem_euclid(86400)).collect()
}

/// Where the voiceprints of the transcript at path are kept (only while remembering voices is on).
pub fn voiceprints(path: &Path) -> PathBuf {
    path.with_file_name(format!("{} voices.json", stem(path)))
}

/// A name as it can appear in a transcript (no Markdown or line breaks), or "" for none.
pub fn clean_name(name: &str) -> String {
    let plain: String = name.chars().filter(|c| !matches!(c, '*' | ':' | '\n' | '\r')).collect();
    plain.trim().chars().take(40).collect()
}

/// The names of the voices in a transcript, in the order they first speak, apart from "Me".
pub fn labels(paragraphs: &[Paragraph]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for (_, who, _) in paragraphs {
        if who != ME && !found.contains(who) {
            found.push(who.clone());
        }
    }
    found
}

/// Rename a voice in a saved transcript. If its voiceprint was kept, it's kept under the new name, and returned
/// with the name as it's written: for the caller to remember, if remembering voices is on.
pub fn rename(path: &Path, label: &str, name: &str) -> io::Result<Option<(String, Print)>> {
    let name = clean_name(name);
    if name.is_empty() || name == label {
        return Ok(None);
    }
    let renamed = |line: &str| -> Option<String> {
        let rest = line.strip_prefix("**")?;
        let clock = rest.get(..8).filter(|clock| is_clock(clock))?;
        let said = rest[8..].strip_prefix(' ')?.strip_prefix(label)?;
        said.starts_with(":**").then(|| format!("**{clock} {name}{said}"))
    };
    let text = std::fs::read_to_string(path)?;
    let lines: Vec<String> = text.split('\n').map(|line| renamed(line).unwrap_or_else(|| line.into())).collect();
    store::write_text(path, &lines.join("\n"))?;
    let Some(Value::Object(mut prints)) = store::read_json(&voiceprints(path)) else { return Ok(None) };
    let print = |value: &Value| -> Vec<f32> {
        value.as_array().into_iter().flatten().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect()
    };
    let Some(mut vector) = prints.remove(label).map(|value| print(&value)) else { return Ok(None) };
    if let Some(other) = prints.get(&name).map(print).filter(|other| other.len() == vector.len()) {
        // two voices with one name are one voice
        vector.iter_mut().zip(other).for_each(|(x, y)| *x += y);
    }
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    let vector: Print = vector.iter().map(|x| (if norm > 0.0 { x / norm } else { *x }) as f64).collect();
    prints.insert(name.clone(), json!(vector));
    store::write_json(&voiceprints(path), &Value::Object(prints), false)?;
    Ok(Some((name, vector)))
}

/// Write a saved transcript's final summary (slow: not on the thread that draws), from its paragraphs, as a
/// call's final pass does. `summarise` is given its lines (start, who, text), the summary saved before (for its
/// slices' summaries: None if there's none) and its topics as they're saved (left as they are), and returns the
/// summary as it's to be saved (with its "text"), or what went wrong, which is returned. Replaces the summary
/// (and the Summary section of its Markdown). Returns whether there was a transcript to summarise.
pub fn final_summary(
    path: &Path,
    summarise: impl FnOnce(&[(f64, String, String)], Option<&Value>, Option<&Value>) -> Result<Value, String>,
) -> Result<bool, String> {
    let Some(item) = read(path).filter(|item| !item.paragraphs.is_empty()) else { return Ok(false) };
    // (a saved transcript has paragraphs, not stretches: one line each, by when they started, which is close
    // enough to the stretches' times the saved slices end at)
    let lines: Vec<(f64, String, String)> = offsets(&item)
        .iter()
        .zip(&item.paragraphs)
        .enumerate()
        .map(|(i, (at, (_, who, text)))| (*at as f64 + i as f64 * 1e-6, who.clone(), text.clone()))
        .collect();
    let summary = summarise(&lines, read_summary(path).as_ref(), read_topics(path).as_ref())?;
    let Some(said) = summary["text"].as_str() else { return Err("the summary to save has no text".into()) };
    if !path.exists() {
        return Ok(false); // deleted meanwhile
    }
    let oops = |err: io::Error| format!("{}: {err}", path.display());
    store::write_json(&summary_file(path), &summary, false).map_err(oops)?;
    let text = std::fs::read_to_string(path).map_err(oops)?;
    let new = summary_markdown(said);
    let new = new.trim_end_matches('\n');
    let section = text.find("\n## Summary\n").and_then(|from| {
        let after = from + "\n## Summary\n".len();
        text[after..].find("\n## ").map(|more| (from, after + more))
    });
    let text = if let Some((from, to)) = section {
        // (with the empty line before the next heading: the Python took it out, unlike a call's own final pass)
        format!("{}{new}\n{}", &text[..from], &text[to..])
    } else if let Some((head, rest)) = text.split_once("\n## ").filter(|(_, rest)| !rest.is_empty()) {
        // (none yet: above the rest, after the heading and how long it lasted)
        format!("{}\n{new}\n\n## {rest}", head.trim_end())
    } else {
        format!("{}\n{new}\n", text.trim_end())
    };
    store::write_text(path, &text).map_err(oops)?;
    Ok(true)
}

/// A paragraph of a call being recorded, and the topic it's on (its place in the topics), if any.
#[derive(Debug, Clone, PartialEq)]
pub struct Sorted {
    pub clock: String,
    pub who: String,
    pub text: String,
    pub topic: Option<usize>,
}

fn at(started: NaiveDateTime, seconds: f64) -> NaiveDateTime {
    started + Duration::microseconds((seconds * 1e6).round() as i64)
}

/// The paragraphs of a call that started at `started`, from the lines kept of it: each person's consecutive
/// stretches on one topic run together. `topic` says, for a line's start, the topic it was sorted into
/// (Some(None): sorted, into none), or None if it isn't sorted yet: it carries on the topic before it, so a
/// paragraph isn't split until it's known that the topic changed.
pub fn sorted_paragraphs(
    started: NaiveDateTime,
    lines: &[Line],
    topic: impl Fn(f64) -> Option<Option<usize>>,
) -> Vec<Sorted> {
    let mut out: Vec<Sorted> = Vec::new();
    let mut last: Option<(&str, f64, Option<usize>)> = None;
    for (_, start, end, text, name) in lines {
        let topic = topic(*start).unwrap_or(last.and_then(|last| last.2));
        match (last, out.last_mut()) {
            (Some((who, ended, on)), Some(before)) if who == name && start - ended < JOIN && topic == on => {
                before.text += " ";
                before.text += text;
            }
            _ => {
                let clock = at(started, *start).format("%H:%M:%S").to_string();
                out.push(Sorted { clock, who: name.clone(), text: text.clone(), topic });
            }
        }
        last = Some((name, *end, topic));
    }
    out
}

/// [(clock time, who's name, text)]: sorted_paragraphs, without their topics.
pub fn paragraphs(
    started: NaiveDateTime,
    lines: &[Line],
    topic: impl Fn(f64) -> Option<Option<usize>>,
) -> Vec<Paragraph> {
    sorted_paragraphs(started, lines, topic).into_iter().map(|p| (p.clock, p.who, p.text)).collect()
}

fn said(paragraphs: &[Paragraph]) -> String {
    paragraphs.iter().map(|(clock, who, text)| format!("\n**{clock} {who}:** {text}\n")).collect()
}

/// A transcript's file: a call that started at `started`, has gone on for `lasted` seconds and it's now `now`,
/// with its summary's text ("" for none), its topics (and for each, who spoke on it: see topics_markdown) and
/// its paragraphs.
pub fn markdown(
    started: NaiveDateTime,
    lasted: f64,
    now: NaiveDateTime,
    summary: &str,
    topics: &[Value],
    people: &[Vec<String>],
    paragraphs: &[Paragraph],
) -> String {
    let above = summary_markdown(summary) + &topics_markdown(topics, people);
    let heading = if above.is_empty() { "" } else { "\n## Transcript\n" };
    let (title, until) = (started.format(TITLE), now.format("%H:%M"));
    let head = format!("# Transcript, {title}\n\nLasted {}, until {until}.\n", length(lasted));
    head + &above + heading + &said(paragraphs)
}

/// A saved transcript's topics, as trim needs them: which paragraph (by its place) is on which.
struct Topics {
    topics: Vec<Value>,
    of: Vec<(usize, usize)>, // (a paragraph's place, its topic's)
    small: bool,
}

impl Topics {
    fn from(data: &Value) -> Self {
        let topics = data["topics"].as_array().cloned().unwrap_or_default();
        let mut of: Vec<(usize, usize)> = Vec::new();
        for pair in data["of"].as_array().into_iter().flatten() {
            let (Some(place), Some(topic)) = (pair[0].as_u64(), pair[1].as_u64()) else { continue };
            let (place, topic) = (place as usize, topic as usize);
            if topic >= topics.len() {
                continue;
            }
            match of.iter_mut().find(|(known, _)| *known == place) {
                Some(known) => known.1 = topic,
                None => of.push((place, topic)),
            }
        }
        Self { topics, of, small: data["small"].as_bool().unwrap_or(false) }
    }

    fn of(&self, place: usize) -> Option<usize> {
        self.of.iter().find(|(known, _)| *known == place).map(|(_, topic)| *topic)
    }

    /// For each topic, [who started it, then who else spoke on it], from the paragraphs in order.
    fn people(&self, paragraphs: &[Paragraph]) -> Vec<Vec<String>> {
        let mut out = vec![Vec::new(); self.topics.len()];
        for (place, (_, who, _)) in paragraphs.iter().enumerate() {
            if let Some(topic) = self.of(place).filter(|topic| !out[*topic].contains(who)) {
                out[topic].push(who.clone());
            }
        }
        out
    }

    /// What's left of them with only the paragraphs at `places` kept (now at 0, 1, 2…): the topics left with no
    /// paragraphs go.
    fn kept(&self, places: &[usize]) -> Self {
        let mut used: Vec<usize> = places.iter().filter_map(|place| self.of(*place)).collect();
        used.sort();
        used.dedup();
        let now = |topic: usize| used.iter().position(|known| *known == topic);
        let of = places.iter().enumerate().filter_map(|(new, old)| Some((new, now(self.of(*old)?)?))).collect();
        Self { topics: used.iter().map(|topic| self.topics[*topic].clone()).collect(), of, small: self.small }
    }

    fn data(&self) -> Value {
        let of: Vec<Value> = self.of.iter().map(|(place, topic)| json!([place, topic])).collect();
        json!({"topics": self.topics, "of": of, "now": null, "small": self.small})
    }
}

static MIXING: Mutex<()> = Mutex::new(()); // (two mixing at once would make the same one twice)

/// The folders saved transcripts are in: the transcripts themselves, and the mixed copies of their calls made to
/// play them back. `Folders::default()` is Dictate's own; the tests use theirs.
#[derive(Debug, Clone)]
pub struct Folders {
    pub transcripts: PathBuf,
    pub mixes: PathBuf,
}

impl Default for Folders {
    fn default() -> Self {
        Self { transcripts: folder(), mixes: mixes() }
    }
}

impl Folders {
    /// Every saved transcript, newest first.
    pub fn saved(&self) -> Vec<Saved> {
        named(&self.transcripts, "", ".md").iter().rev().filter_map(|path| read(path)).collect()
    }

    /// [(since, path)]: the saved transcripts whose final pass is still to do (Dictate quit first), oldest
    /// first; since: when the call stopped (seconds since 1970).
    pub fn waiting(&self) -> Vec<(f64, PathBuf)> {
        let mut found = Vec::new();
        for file in named(&self.transcripts, "", " summary.json") {
            let name = file.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            let path = file.with_file_name(format!("{}.md", &name[..name.len() - " summary.json".len()]));
            let since = read_summary(&path).and_then(|summary| summary["waiting"].as_f64()).unwrap_or(0.0);
            if since != 0.0 && path.exists() {
                found.push((since, path));
            }
        }
        found.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        found
    }

    /// Every transcript's recordings: what "keep recordings" prunes (store::prune), then forget_mixes.
    pub fn all_recordings(&self) -> Vec<PathBuf> {
        let mut found = named(&self.transcripts, "", ".ogg");
        found.extend(named(&self.transcripts, "", ".wav"));
        found
    }

    /// Delete every transcript's voiceprints (remembering voices was turned off).
    pub fn forget_voiceprints(&self) {
        for file in named(&self.transcripts, "", " voices.json") {
            let _ = std::fs::remove_file(file);
        }
    }

    /// Delete the mixed copies of calls whose recordings have gone, or some of them (the transcript deleted, or
    /// its recordings past "keep recordings"): a copy is never kept longer than the recordings it was made from.
    /// Each is named by its transcript and how many recordings it was made from.
    pub fn forget_mixes(&self) {
        for mix in named(&self.mixes, "", ".wav") {
            // (one being made is checked once it's made)
            let stem = stem(&mix);
            let (of, n) = stem.rsplit_once(' ').unwrap_or(("", &stem));
            let made_from = n.parse::<usize>().ok().filter(|_| n.bytes().all(|b| b.is_ascii_digit()));
            if made_from != Some(recordings(&self.transcripts.join(format!("{of}.md"))).len()) {
                let _ = std::fs::remove_file(mix);
            }
        }
    }

    /// The transcript's recordings (this computer's audio and the microphone) mixed into one WAV, to play back:
    /// its path, or None if they're gone (they're kept for "keep recordings"). Made once and kept (the latest
    /// MIXES of them), unless the recordings change; deleted with them (forget_mixes).
    pub fn mixdown(&self, path: &Path) -> Option<PathBuf> {
        let recs = recordings(path);
        let out = self.mixes.join(format!("{} {}.wav", stem(path), recs.len()));
        let _one = MIXING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let times: Option<Vec<SystemTime>> = recs.iter().map(|rec| changed(rec)).collect();
        let newest = times.and_then(|times| times.into_iter().max());
        if let (Some(made), Some(newest)) = (changed(&out), newest) {
            if made >= newest {
                return Some(out);
            }
        }
        let tracks: Vec<Vec<f32>> = recs.iter().filter_map(|rec| audio::read(rec).ok()).collect();
        if tracks.is_empty() {
            return None;
        }
        let mut mix = vec![0f32; tracks.iter().map(Vec::len).max().unwrap_or(0)];
        for track in &tracks {
            mix.iter_mut().zip(track).for_each(|(sum, sample)| *sum += sample);
        }
        let part = out.with_extension("part");
        let written = std::fs::create_dir_all(&self.mixes)
            .and_then(|()| audio::write_wav(&part, &mix, RATE as u32)) // (louder than full scale: clipped)
            .and_then(|()| std::fs::rename(&part, &out));
        if let Err(err) = written {
            crate::log!("transcripts: couldn't mix {} to play it: {err}", path.display());
            let _ = std::fs::remove_file(&part);
            return None;
        }
        if recordings(path).len() != recs.len() {
            let _ = std::fs::remove_file(&out); // deleted while it was being made
            return None;
        }
        let mut kept = named(&self.mixes, "", ".wav");
        kept.sort_by_key(|mix| changed(mix));
        for old in &kept[..kept.len().saturating_sub(MIXES)] {
            let _ = std::fs::remove_file(old);
        }
        Some(out)
    }

    /// Write the transcript's call (mixdown) from start to end seconds (end None: to its end) to the WAV out.
    /// False if its recordings are gone.
    pub fn cut(&self, path: &Path, start: f64, end: Option<f64>, out: &Path) -> bool {
        let Some(mix) = self.mixdown(path) else { return false };
        let written = std::fs::create_dir_all(out.parent().unwrap_or(Path::new("")))
            .and_then(|()| audio::wav_part(&mix, start, end, out));
        if let Err(err) = &written {
            crate::log!("transcripts: couldn't cut a part of {} to play it: {err}", path.display());
        }
        written.is_ok()
    }

    /// Delete part of a saved transcript: from paragraph i to the end (Keep::Before), or everything before it
    /// (Keep::From), and its recordings' audio of that time, cut off there. Everything before cut off, the call
    /// starts at paragraph i's time (its paragraphs' times are whole seconds, rounded down: none of it is cut):
    /// the transcript and everything beside it are renamed for that, so what's left still plays at its times.
    /// The copy mixed to play back is deleted (it has the old audio). Its topics that are left with no
    /// paragraphs go; the voices only heard in what's deleted are forgotten; its summary is to be written again
    /// (it's saved as waiting for its final pass). Returns the transcript's path now, or None if nothing was
    /// deleted; an error if a recording can't be read or something can't be written.
    pub fn trim(&self, path: &Path, i: usize, keep: Keep) -> io::Result<Option<PathBuf>> {
        let Some(item) = read(path) else { return Ok(None) };
        if i >= item.paragraphs.len() || (keep == Keep::From && i == 0) {
            return Ok(None);
        }
        let at = offsets(&item)[i];
        let places: Vec<usize> =
            if keep == Keep::Before { (0..i).collect() } else { (i..item.paragraphs.len()).collect() };
        let left: Vec<Paragraph> = places.iter().map(|place| item.paragraphs[*place].clone()).collect();
        let mut total = 0.0f64;
        for rec in recordings(path) {
            let data = audio::read(&rec)?;
            total = total.max(data.len() as f64 / RATE as f64);
            let cut = (at as usize * RATE).min(data.len());
            let data = if keep == Keep::Before { &data[..cut] } else { &data[cut..] };
            let name = rec.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            let part = rec.with_file_name(format!(".{name}.part"));
            audio::write_opus(&part, data)?;
            std::fs::rename(&part, &rec)?;
        }
        for mix in named(&self.mixes, &format!("{} ", stem(path)), ".wav") {
            let _ = std::fs::remove_file(mix);
        }
        let found = read_topics(path).map(|data| Topics::from(&data).kept(&places));
        if let Some(found) = &found {
            if found.topics.is_empty() {
                let _ = std::fs::remove_file(topics_file(path));
            } else {
                store::write_json(&topics_file(path), &found.data(), false)?;
            }
        }
        let prints = store::read_json(&voiceprints(path)).filter(|prints| prints != &json!({}));
        if let Some(Value::Object(prints)) = prints {
            let heard = labels(&left);
            let prints: Map<String, Value> = prints.into_iter().filter(|(label, _)| heard.contains(label)).collect();
            store::write_json(&voiceprints(path), &Value::Object(prints), false)?;
        }
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |since| since.as_secs_f64());
        let summary = json!({"text": "", "final": false, "slices": [], "waiting": now});
        store::write_json(&summary_file(path), &summary, false)?;
        let lasted_line = if total > 0.0 && keep == Keep::Before {
            format!("Lasted {}, until {}.\n", length(at as f64), self::at(item.started, at as f64).format("%H:%M"))
        } else if total > 0.0 {
            format!("Lasted {}, until {}.\n", length(total - at as f64), self::at(item.started, total).format("%H:%M"))
        } else {
            lasted(&store::read_text(path)).map(|lasted| lasted.line + "\n").unwrap_or_default()
        };
        let above = found.as_ref().map(|found| topics_markdown(&found.topics, &found.people(&left)));
        let above = above.unwrap_or_default();
        let started = if keep == Keep::From { item.started + Duration::seconds(at) } else { item.started };
        let heading = if above.is_empty() { "" } else { "\n## Transcript\n" };
        let text = format!("# Transcript, {}\n\n{lasted_line}{above}{heading}{}", started.format(TITLE), said(&left));
        store::write_text(path, &text)?;
        if started == item.started {
            return Ok(Some(path.into()));
        }
        let (old, new) = (stem(path), started.format(STAMP).to_string());
        let moved = path.with_file_name(format!("{new}.md"));
        if moved.exists() {
            // (another transcript started then: unlikely, but not to be written over)
            crate::log!("transcripts: trim: {new}.md exists already: {old}.md keeps its name");
            return Ok(Some(path.into()));
        }
        for file in [vec![path.to_path_buf()], beside(path)].concat() {
            let name = file.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            std::fs::rename(&file, file.with_file_name(format!("{new}{}", &name[old.len()..])))?;
        }
        Ok(Some(moved))
    }

    /// Delete a saved transcript, its recordings (and the copy mixed from them to play back), voiceprints,
    /// topics and summary.
    pub fn delete(&self, path: &Path) {
        let mut files = vec![path.to_path_buf(), voiceprints(path), topics_file(path), summary_file(path)];
        files.extend(recordings(path));
        for file in files {
            let _ = std::fs::remove_file(file);
        }
        self.forget_mixes();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use std::time::Duration as Elapsed;

    const MONDAY: &str = "# Transcript, Monday 19 October 2026, 10:00

Lasted 27 min, until 10:27.

**10:00:05 Them:** Shall we start with the roadmap?

**10:00:09 Me:** Yes, the roadmap first.
";
    const TUESDAY: &str = "# Transcript, Tuesday 20 October 2026, 16:30

Lasted 1 h 05 min, until 17:35.

**16:30:02 Them:** Welcome to the talk.
";
    const NAME: &str = "2026-10-19 10.00.00";
    const CALL: &str = "# Transcript, Monday 19 October 2026, 10:00

Lasted 10 s, until 10:00.

**10:00:00 Them:** Shall we start with the roadmap?

**10:00:03 Me:** Yes, the roadmap first.

**10:00:06 Them:** Then the budget.
";
    // (what's left of the call, everything before 10:00:06 deleted, starts then)
    const LATER: &str = "2026-10-19 10.00.06";

    /// The folders of a test, empty.
    fn folders(name: &str) -> Folders {
        let root = std::env::temp_dir().join(format!("dictate-transcripts-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let folders = Folders { transcripts: root.join("transcripts"), mixes: root.join("cache").join("mixes") };
        std::fs::create_dir_all(&folders.transcripts).unwrap();
        folders
    }

    fn done(folders: Folders) {
        std::fs::remove_dir_all(folders.transcripts.parent().unwrap()).unwrap();
    }

    fn save(folders: &Folders, name: &str, text: &str) -> PathBuf {
        let path = folders.transcripts.join(format!("{name}.md"));
        std::fs::write(&path, text).unwrap();
        path
    }

    /// CALL, saved, with its recordings (a tone each, seconds long).
    fn call(folders: &Folders, seconds: usize) -> PathBuf {
        for (who, hz) in [("me", 220.0), ("them", 330.0)] {
            let wave = |i: usize| 0.2 * (2.0 * std::f32::consts::PI * hz * i as f32 / RATE as f32).sin();
            let tone: Vec<f32> = (0..RATE * seconds).map(wave).collect();
            audio::write_opus(&folders.transcripts.join(format!("{NAME} {who}.ogg")), &tone).unwrap();
        }
        save(folders, NAME, CALL)
    }

    fn names(folder: &Path) -> Vec<String> {
        let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
        let mut names: Vec<String> = files.map(|file| file.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    fn seconds(file: &Path) -> f64 {
        audio::read(file).unwrap().len() as f64 / RATE as f64
    }

    fn when(day: u32, hour: u32, minute: u32, second: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 10, day).unwrap().and_hms_opt(hour, minute, second).unwrap()
    }

    fn line(who: &str, start: f64, end: f64, text: &str, name: &str) -> Line {
        (who.into(), start, end, text.into(), name.into())
    }

    fn paragraph(clock: &str, who: &str, text: &str) -> Paragraph {
        (clock.into(), who.into(), text.into())
    }

    fn sorted(_: f64) -> Option<Option<usize>> {
        None
    }

    #[test]
    fn a_calls_clock_and_length_read_as_a_timer_and_as_words() {
        assert_eq!(clock(247.9), "4:07");
        assert_eq!(clock(3729.0), "1:02:09");
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(length(59.9), "under a minute");
        assert_eq!(length(27.0 * 60.0), "27 min");
        assert_eq!(length(65.0 * 60.0), "1 h 05 min");
        assert_eq!(length(90.0), "2 min"); // (a half goes to the even minute)
        assert_eq!(length(150.0), "2 min");
    }

    #[test]
    fn a_saved_transcript_reads_back_with_when_how_long_and_what_was_said() {
        let folders = folders("read");
        let item = read(&save(&folders, NAME, MONDAY)).unwrap();
        assert_eq!((item.started, item.ended), (when(19, 10, 0, 0), when(19, 10, 27, 0)));
        assert_eq!(item.length, "27 min");
        assert_eq!(
            item.paragraphs,
            [
                paragraph("10:00:05", "Them", "Shall we start with the roadmap?"),
                paragraph("10:00:09", "Me", "Yes, the roadmap first.")
            ]
        );
        assert_eq!(item.started.format("%a %-d %b · %H:%M").to_string(), "Mon 19 Oct · 10:00");
        done(folders);
    }

    #[test]
    fn every_transcript_is_listed_newest_first() {
        let folders = folders("saved");
        save(&folders, NAME, MONDAY);
        save(&folders, "2026-10-20 16.30.00", TUESDAY);
        save(&folders, "notes", "Not a transcript.");
        std::fs::write(folders.transcripts.join(format!("{NAME} summary.json")), "{}").unwrap();
        let saved = folders.saved();
        assert_eq!(saved.iter().map(|item| item.length.as_str()).collect::<Vec<_>>(), ["1 h 05 min", "27 min"]);
        assert_eq!(saved[0].ended, when(20, 17, 35, 0));
        done(folders);
    }

    #[test]
    fn a_call_that_went_past_midnight_ended_the_next_day() {
        let folders = folders("midnight");
        let text = "# Transcript, Monday 19 October 2026, 23:50\n\nLasted 20 min, until 00:10.\n";
        assert_eq!(read(&save(&folders, "2026-10-19 23.50.30", text)).unwrap().ended, when(20, 0, 10, 0));
        // one that ended within the minute it started in didn't end before it started
        let short = read(&save(&folders, "2026-10-19 10.00.30", "Lasted under a minute, until 10:00.\n")).unwrap();
        assert_eq!(short.ended, when(19, 10, 0, 30));
        done(folders);
    }

    #[test]
    fn a_file_that_does_not_say_how_long_it_lasted_or_is_not_a_transcript_still_reads_or_is_nothing() {
        let folders = folders("odd");
        let odd = "**10:00:05 Dr. Who: the 2nd:** At 10:30: tea. **Really:** yes.\n";
        let bare = read(&save(&folders, NAME, odd)).unwrap();
        assert_eq!((bare.length.as_str(), bare.ended), ("", bare.started));
        assert_eq!(bare.paragraphs, [paragraph("10:00:05", "Dr. Who: the 2nd", "At 10:30: tea. **Really:** yes.")]);
        assert_eq!(read(&save(&folders, "notes", MONDAY)), None);
        assert_eq!(read(&folders.transcripts.join("2026-10-21 10.00.00.md")), None);
        assert_eq!(lasted("Lasted, until 10:27."), None);
        assert_eq!(lasted("It Lasted 27 min, until 10:27."), None);
        done(folders);
    }

    #[test]
    fn what_is_written_for_a_call_reads_back_as_the_same_paragraphs() {
        let folders = folders("written");
        let lines = [
            line("them", 5.2, 7.0, "Shall we start with the roadmap?", "Them"),
            line("me", 9.9, 11.0, "Yes, the roadmap first.", "Me"),
        ];
        let said = paragraphs(when(19, 10, 0, 0), &lines, sorted);
        let text = markdown(when(19, 10, 0, 0), 27.0 * 60.0, when(19, 10, 27, 12), "", &[], &[], &said);
        assert_eq!(text, MONDAY);
        let item = read(&save(&folders, NAME, &text)).unwrap();
        assert_eq!((item.paragraphs, item.length.as_str()), (said, "27 min"));
        done(folders);
    }

    #[test]
    fn the_summary_and_the_topics_go_above_what_was_said() {
        let topics = [
            json!({"title": "Roadmap", "points": ["Starts in May.", "Two teams."]}),
            json!({"title": "Budget", "points": []}),
        ];
        let people = [vec!["Them".to_string(), "Me".to_string()], vec![]];
        let said = [paragraph("10:00:05", "Them", "Shall we start?")];
        let summary = "## Overview\nThe roadmap.";
        let text = markdown(when(19, 10, 0, 0), 30.0, when(19, 10, 0, 30), summary, &topics, &people, &said);
        assert_eq!(
            text,
            "# Transcript, Monday 19 October 2026, 10:00\n\nLasted under a minute, until 10:00.\n\n## Summary\n\n\
             ### Overview\nThe roadmap.\n\n## Topics\n\n- **Roadmap** (Them, Me): Starts in May. Two teams.\n\
             - **Budget**: \n\
             \n## Transcript\n\n**10:00:05 Them:** Shall we start?\n"
        );
        assert_eq!(paragraphs_in(&text), said);
        assert_eq!(topics_markdown(&[], &[]), "");
    }

    #[test]
    fn one_person_talking_on_is_one_paragraph() {
        let lines = [
            line("them", 1.0, 2.0, "First point.", "Speaker 1"),
            line("them", 3.0, 4.0, "Second point.", "Speaker 1"),
            line("me", 5.0, 6.0, "Fair enough.", "Me"),
        ];
        assert_eq!(
            paragraphs(when(19, 10, 0, 0), &lines, sorted),
            [
                paragraph("10:00:01", "Speaker 1", "First point. Second point."),
                paragraph("10:00:05", "Me", "Fair enough.")
            ]
        );
    }

    #[test]
    fn a_stretch_long_after_the_same_persons_last_one_starts_a_new_paragraph() {
        let lines = [
            line("them", 1.0, 2.0, "First.", "Sarah"),
            line("them", 11.9, 13.0, "Soon after.", "Sarah"),
            line("them", 23.0, 24.0, "Much later.", "Sarah"),
            line("them", 3599.5, 3605.0, "An hour in.", "Sarah"),
        ];
        assert_eq!(
            paragraphs(when(19, 23, 0, 0), &lines, sorted),
            [
                paragraph("23:00:01", "Sarah", "First. Soon after."),
                paragraph("23:00:23", "Sarah", "Much later."),
                paragraph("23:59:59", "Sarah", "An hour in.")
            ]
        );
    }

    #[test]
    fn a_paragraph_ends_where_the_topic_changes_once_that_is_known() {
        let lines = [
            line("them", 1.0, 2.0, "About the roadmap.", "Sarah"),
            line("them", 3.0, 4.0, "More on it.", "Sarah"),
            line("them", 5.0, 6.0, "Now the budget.", "Sarah"),
            line("them", 7.0, 8.0, "Not sorted yet.", "Sarah"),
        ];
        let topic = |start: f64| match start as u32 {
            1 | 3 => Some(Some(0)),
            5 => Some(Some(1)),
            _ => None, // (carries on the topic before it)
        };
        let found = sorted_paragraphs(when(19, 10, 0, 0), &lines, topic);
        let shown: Vec<(&str, Option<usize>)> = found.iter().map(|p| (p.text.as_str(), p.topic)).collect();
        assert_eq!(shown, [("About the roadmap. More on it.", Some(0)), ("Now the budget. Not sorted yet.", Some(1))]);
        // sorted into no topic is a change too; nothing sorted yet is none
        let none = sorted_paragraphs(when(19, 10, 0, 0), &lines, |start| (start > 4.0).then_some(None));
        assert_eq!(none.len(), 1);
        let some = sorted_paragraphs(when(19, 10, 0, 0), &lines, |start| Some((start < 4.0).then_some(0)));
        assert_eq!(some.iter().map(|p| p.topic).collect::<Vec<_>>(), [Some(0), None]);
    }

    #[test]
    fn each_paragraph_starts_where_its_clock_says_into_the_call() {
        let folders = folders("offsets");
        assert_eq!(offsets(&read(&save(&folders, NAME, CALL)).unwrap()), [0, 3, 6]);
        let late = "**23:59:58 Me:** Nearly midnight.\n\n**00:00:04 Me:** Past it.\n";
        assert_eq!(offsets(&read(&save(&folders, "2026-10-19 23.59.50", late)).unwrap()), [8, 14]);
        done(folders);
    }

    #[test]
    fn a_calls_two_recordings_are_mixed_into_one_to_play() {
        let folders = folders("mix");
        let path = call(&folders, 3);
        std::fs::write(folders.transcripts.join(format!("{NAME} summary.json")), "{}").unwrap(); // (not a recording)
        let mix = folders.mixdown(&path).unwrap();
        assert_eq!(mix, folders.mixes.join(format!("{NAME} 2.wav")));
        let recs = recordings(&path);
        let (mixed, me, them) =
            (audio::read(&mix).unwrap(), audio::read(&recs[0]).unwrap(), audio::read(&recs[1]).unwrap());
        assert_eq!(mixed.len(), RATE * 3);
        assert!(mixed.iter().zip(me.iter().zip(&them)).all(|(mix, (me, them))| (mix - (me + them)).abs() < 0.001));
        done(folders);
    }

    #[test]
    fn the_mixed_copy_is_kept_until_the_recordings_change_and_is_as_long_as_the_longer() {
        let folders = folders("remix");
        let path = call(&folders, 2);
        let mix = folders.mixdown(&path).unwrap();
        let made = changed(&mix).unwrap();
        std::fs::File::options().write(true).open(&mix).unwrap().set_modified(made + Elapsed::from_secs(5)).unwrap();
        assert_eq!(folders.mixdown(&path), Some(mix.clone()));
        assert_eq!(changed(&mix), Some(made + Elapsed::from_secs(5))); // (not made again)

        let longer = folders.transcripts.join(format!("{NAME} me.ogg"));
        audio::write_opus(&longer, &vec![0.1; RATE * 3]).unwrap();
        let later = made + Elapsed::from_secs(60);
        std::fs::File::options().write(true).open(&longer).unwrap().set_modified(later).unwrap();
        assert_eq!(seconds(&folders.mixdown(&path).unwrap()), 3.0);
        done(folders);
    }

    #[test]
    fn a_transcript_whose_recordings_are_gone_or_broken_has_nothing_to_play() {
        let folders = folders("gone");
        let path = save(&folders, NAME, CALL);
        assert_eq!(folders.mixdown(&path), None);
        assert!(!folders.cut(&path, 0.0, None, &folders.mixes.join("part.wav")));
        std::fs::write(folders.transcripts.join(format!("{NAME} me.ogg")), b"audio").unwrap();
        assert_eq!(folders.mixdown(&path), None);
        // a broken one beside a whole one is left out
        audio::write_opus(&folders.transcripts.join(format!("{NAME} them.ogg")), &vec![0.1; RATE]).unwrap();
        assert_eq!(seconds(&folders.mixdown(&path).unwrap()), 1.0);
        done(folders);
    }

    #[test]
    fn only_the_latest_mixed_copies_are_kept() {
        let folders = folders("latest");
        let mut made = Vec::new();
        for (k, name) in ["2026-10-19 10.00.00", "2026-10-20 10.00.00", "2026-10-21 10.00.00"].iter().enumerate() {
            let path = save(&folders, name, CALL);
            let rec = folders.transcripts.join(format!("{name} them.ogg"));
            audio::write_opus(&rec, &vec![0.1; RATE / 2]).unwrap();
            let long_ago = SystemTime::now() - Elapsed::from_secs(3600);
            std::fs::File::options().write(true).open(&rec).unwrap().set_modified(long_ago).unwrap();
            let mix = folders.mixdown(&path).unwrap();
            let then = SystemTime::now() - Elapsed::from_secs(60 - 10 * k as u64);
            std::fs::File::options().write(true).open(&mix).unwrap().set_modified(then).unwrap();
            made.push(mix);
        }
        assert_eq!(names(&folders.mixes), ["2026-10-20 10.00.00 1.wav", "2026-10-21 10.00.00 1.wav"]);
        done(folders);
    }

    #[test]
    fn part_of_a_call_is_cut_out_to_play_a_paragraph() {
        let folders = folders("cut");
        let path = call(&folders, 10);
        let out = folders.mixes.parent().unwrap().join("parts").join("part-1.wav");
        assert!(folders.cut(&path, 3.0, Some(6.0), &out));
        assert_eq!(seconds(&out), 3.0);
        assert!(folders.cut(&path, 6.0, None, &out));
        assert_eq!(seconds(&out), 4.0);
        assert!(folders.cut(&path, 0.0, None, &out));
        assert_eq!(seconds(&out), 10.0);
        done(folders);
    }

    #[test]
    fn deleting_from_a_paragraph_to_the_end_cuts_the_text_and_the_audio_off_there() {
        let folders = folders("trim-before");
        let path = call(&folders, 10);
        folders.mixdown(&path).unwrap();

        assert_eq!(folders.trim(&path, 1, Keep::Before).unwrap(), Some(path.clone()));

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# Transcript, Monday 19 October 2026, 10:00\n\nLasted under a minute, until 10:00.\n\n\
             **10:00:00 Them:** Shall we start with the roadmap?\n"
        );
        for who in ["me", "them"] {
            // (cut off at 10:00:03)
            assert!((seconds(&folders.transcripts.join(format!("{NAME} {who}.ogg"))) - 3.0).abs() < 0.1);
        }
        assert_eq!(names(&folders.mixes), [] as [&str; 0]); // (it has the old audio)
        assert_eq!(folders.waiting().len(), 1); // (its summary is to be written again)
        done(folders);
    }

    #[test]
    fn deleting_everything_before_a_paragraph_starts_the_call_there_under_a_new_name() {
        let folders = folders("trim-from");
        let path = call(&folders, 10);

        let now = folders.trim(&path, 2, Keep::From).unwrap().unwrap();

        assert_eq!(now, folders.transcripts.join(format!("{LATER}.md")));
        assert_eq!(
            names(&folders.transcripts), // (renamed: the call starts later now)
            [
                format!("{LATER} me.ogg"),
                format!("{LATER} summary.json"),
                format!("{LATER} them.ogg"),
                format!("{LATER}.md")
            ]
        );
        assert_eq!(
            std::fs::read_to_string(&now).unwrap(),
            "# Transcript, Monday 19 October 2026, 10:00\n\nLasted under a minute, until 10:00.\n\n\
             **10:00:06 Them:** Then the budget.\n"
        );
        // (cut off before 10:00:06)
        assert!((seconds(&folders.transcripts.join(format!("{LATER} them.ogg"))) - 4.0).abs() < 0.1);
        let item = read(&now).unwrap();
        assert_eq!(offsets(&item), [0]); // (what's left still plays at its times: the last paragraph, from 0 s)
        assert!((seconds(&folders.mixdown(&now).unwrap()) - 4.0).abs() < 0.1);
        let summary = read_summary(&now).unwrap();
        assert_eq!((summary["text"].as_str(), summary["final"].as_bool()), (Some(""), Some(false)));
        assert_eq!(folders.waiting().iter().map(|(_, path)| path.clone()).collect::<Vec<_>>(), [now]);
        done(folders);
    }

    #[test]
    fn nothing_is_deleted_before_the_first_paragraph_or_from_one_that_is_not_there() {
        let folders = folders("trim-none");
        let path = call(&folders, 2);
        assert_eq!(folders.trim(&path, 0, Keep::From).unwrap(), None);
        assert_eq!(folders.trim(&path, 3, Keep::Before).unwrap(), None);
        assert_eq!(folders.trim(&folders.transcripts.join("none.md"), 1, Keep::Before).unwrap(), None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), CALL);
        assert_eq!(seconds(&folders.transcripts.join(format!("{NAME} me.ogg"))), 2.0);
        done(folders);
    }

    #[test]
    fn deleting_part_keeps_the_topics_and_the_voices_of_what_is_left() {
        let folders = folders("trim-beside");
        let path = save(&folders, NAME, &CALL.replace("Them", "Sarah").replacen("Sarah", "Speaker 1", 1));
        let roadmap = json!({"title": "Roadmap", "points": ["First."], "colour": 0});
        let budget = json!({"title": "Budget", "points": ["Then."], "colour": 1});
        let topics = json!({"topics": [roadmap, budget], "of": [[0, 0], [1, 0], [2, 1]], "now": 1, "small": true});
        store::write_json(&topics_file(&path), &topics, false).unwrap();
        store::write_json(&voiceprints(&path), &json!({"Speaker 1": [1.0, 0.0], "Sarah": [0.0, 1.0]}), false).unwrap();
        let summary = json!({"text": "## Overview\nThe roadmap, then the budget.", "final": true});
        store::write_json(&summary_file(&path), &summary, false).unwrap();

        let now = folders.trim(&path, 1, Keep::From).unwrap().unwrap();

        // (no recordings: it lasted what it said; without its summary, which is to be written again)
        assert_eq!(
            std::fs::read_to_string(&now).unwrap(),
            "# Transcript, Monday 19 October 2026, 10:00\n\nLasted 10 s, until 10:00.\n\n## Topics\n\n\
             - **Roadmap** (Me): First.\n- **Budget** (Sarah): Then.\n\n## Transcript\n\n\
             **10:00:03 Me:** Yes, the roadmap first.\n\n**10:00:06 Sarah:** Then the budget.\n"
        );
        assert_eq!(now.file_name().unwrap(), "2026-10-19 10.00.03.md");
        let found = read_topics(&now).unwrap();
        assert_eq!(found["of"], json!([[0, 0], [1, 1]]));
        assert_eq!((&found["small"], &found["now"]), (&json!(true), &Value::Null));
        assert_eq!(store::read_json(&voiceprints(&now)), Some(json!({"Sarah": [0.0, 1.0]})));

        let now = folders.trim(&now, 1, Keep::Before).unwrap().unwrap();
        let found = read_topics(&now).unwrap();
        assert_eq!(found["topics"].as_array().unwrap().len(), 1);
        assert_eq!((&found["topics"][0]["title"], &found["of"]), (&json!("Roadmap"), &json!([[0, 0]])));
        assert_eq!(store::read_json(&voiceprints(&now)), Some(json!({})));
        done(folders);
    }

    #[test]
    fn topics_left_with_no_paragraphs_go_with_their_file() {
        let folders = folders("trim-topics");
        let path = save(&folders, NAME, CALL);
        let topics = json!({"topics": [{"title": "Budget", "points": []}], "of": [[2, 0]]});
        store::write_json(&topics_file(&path), &topics, false).unwrap();
        folders.trim(&path, 2, Keep::Before).unwrap().unwrap();
        assert!(!topics_file(&path).exists());
        assert!(!std::fs::read_to_string(&path).unwrap().contains("## Topics"));
        done(folders);
    }

    #[test]
    fn what_is_left_keeps_its_name_if_another_transcript_started_when_it_now_does() {
        let folders = folders("trim-taken");
        let path = save(&folders, NAME, CALL);
        save(&folders, LATER, TUESDAY);
        assert_eq!(folders.trim(&path, 2, Keep::From).unwrap(), Some(path.clone()));
        assert_eq!(std::fs::read_to_string(folders.transcripts.join(format!("{LATER}.md"))).unwrap(), TUESDAY);
        done(folders);
    }

    #[test]
    fn a_voice_in_a_saved_transcript_can_be_named() {
        let folders = folders("rename");
        let text = "**10:00:01 Speaker 1:** Let's begin, Speaker 1: you first.\n\n\
                    **10:00:05 Speaker 11:** Fine.\n\n**10:00:09 Speaker 1:** Good.\n";
        let path = save(&folders, NAME, text);
        assert_eq!(rename(&path, "Speaker 1", " *Priya:*\n").unwrap(), None); // (no voiceprint kept: none to remember)
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "**10:00:01 Priya:** Let's begin, Speaker 1: you first.\n\n\
             **10:00:05 Speaker 11:** Fine.\n\n**10:00:09 Priya:** Good.\n"
        );
        assert_eq!(labels(&read(&path).unwrap().paragraphs), ["Priya", "Speaker 11"]);
        // no name, or the one it has, changes nothing
        assert_eq!(rename(&path, "Priya", "**").unwrap(), None);
        assert_eq!(rename(&path, "Priya", "Priya").unwrap(), None);
        assert!(std::fs::read_to_string(&path).unwrap().contains("**10:00:09 Priya:** Good."));
        assert!(rename(&folders.transcripts.join("none.md"), "Priya", "Sarah").is_err());
        done(folders);
    }

    #[test]
    fn naming_a_voice_whose_voiceprint_was_kept_gives_it_to_remember() {
        let folders = folders("rename-prints");
        let path = save(&folders, NAME, "**10:00:01 Speaker 1:** Hello.\n\n**10:00:05 Speaker 2:** Hello again.\n");
        let prints = json!({"Speaker 1": [1.0, 0.0], "Speaker 2": [0.0, 1.0]});
        store::write_json(&voiceprints(&path), &prints, false).unwrap();

        assert_eq!(rename(&path, "Speaker 1", "Sarah").unwrap(), Some(("Sarah".into(), vec![1.0, 0.0])));
        assert_eq!(store::read_json(&voiceprints(&path)), Some(json!({"Sarah": [1.0, 0.0], "Speaker 2": [0.0, 1.0]})));

        // two voices with one name are one voice
        let (name, print) = rename(&path, "Speaker 2", "Sarah").unwrap().unwrap();
        assert_eq!(name, "Sarah");
        assert!(print.iter().all(|x| (x - 0.5f64.sqrt()).abs() < 1e-6));
        assert_eq!(store::read_json(&voiceprints(&path)).unwrap().as_object().unwrap().len(), 1);
        assert_eq!(labels(&read(&path).unwrap().paragraphs), ["Sarah"]);
        done(folders);
    }

    #[test]
    fn a_name_has_no_markdown_or_line_breaks_and_is_not_too_long() {
        assert_eq!(clean_name("  **Sarah**: \r\n"), "Sarah");
        assert_eq!(clean_name(""), "");
        assert_eq!(clean_name(&"é".repeat(50)).chars().count(), 40);
        assert_eq!((name("me"), name("them")), ("Me", "Them"));
    }

    #[test]
    fn deleting_a_transcript_deletes_its_recordings_and_everything_beside_it() {
        let folders = folders("delete");
        let path = call(&folders, 1);
        let other = save(&folders, "2026-10-20 16.30.00", TUESDAY);
        audio::write_opus(&folders.transcripts.join("2026-10-20 16.30.00 them.ogg"), &vec![0.1; RATE / 2]).unwrap();
        for file in [voiceprints(&path), topics_file(&path), summary_file(&path)] {
            std::fs::write(file, "{}").unwrap();
        }
        folders.mixdown(&path).unwrap();
        let kept = folders.mixdown(&other).unwrap();

        folders.delete(&path);

        assert_eq!(names(&folders.transcripts), ["2026-10-20 16.30.00 them.ogg", "2026-10-20 16.30.00.md"]);
        assert_eq!(names(&folders.mixes), [kept.file_name().unwrap().to_string_lossy()]); // (the other's copy stays)
        folders.delete(&path); // (already gone: nothing happens)
        done(folders);
    }

    #[test]
    fn recordings_past_their_keep_setting_go_with_the_copy_mixed_from_them_and_the_text_stays() {
        let folders = folders("keep");
        let path = call(&folders, 1);
        folders.mixdown(&path).unwrap();
        let two_days_ago = SystemTime::now() - Elapsed::from_secs(48 * 3600);
        let old = folders.transcripts.join(format!("{NAME} them.ogg"));
        std::fs::File::options().write(true).open(&old).unwrap().set_modified(two_days_ago).unwrap();

        store::prune(folders.all_recordings(), Some(168.0), &[]);
        folders.forget_mixes();
        assert_eq!((recordings(&path).len(), names(&folders.mixes).len()), (2, 1)); // (kept a week)

        store::prune(folders.all_recordings(), Some(24.0), &[]);
        folders.forget_mixes();
        assert_eq!(recordings(&path), [folders.transcripts.join(format!("{NAME} me.ogg"))]);
        assert_eq!(names(&folders.mixes), [] as [&str; 0]); // (made from two: one's gone)

        store::prune(folders.all_recordings(), Some(0.0), &[]);
        assert_eq!(names(&folders.transcripts), [format!("{NAME}.md")]);
        assert_eq!(folders.mixdown(&path), None);
        done(folders);
    }

    #[test]
    fn turning_remembering_off_forgets_every_transcripts_voiceprints() {
        let folders = folders("forget");
        let path = save(&folders, NAME, MONDAY);
        std::fs::write(voiceprints(&path), "{}").unwrap();
        std::fs::write(voiceprints(&folders.transcripts.join("2026-10-20 16.30.00.md")), "{}").unwrap();
        std::fs::write(summary_file(&path), "{}").unwrap();
        folders.forget_voiceprints();
        assert_eq!(names(&folders.transcripts), [format!("{NAME} summary.json"), format!("{NAME}.md")]);
        done(folders);
    }

    #[test]
    fn the_transcripts_still_waiting_for_their_final_pass_are_listed_oldest_first() {
        let folders = folders("waiting");
        let (monday, tuesday) = (save(&folders, NAME, MONDAY), save(&folders, "2026-10-20 16.30.00", TUESDAY));
        let done_one = save(&folders, "2026-10-21 09.00.00", TUESDAY);
        store::write_json(&summary_file(&monday), &json!({"text": "", "waiting": 2000.5}), false).unwrap();
        store::write_json(&summary_file(&tuesday), &json!({"text": "So far.", "waiting": 1000.0}), false).unwrap();
        store::write_json(&summary_file(&done_one), &json!({"text": "All of it.", "final": true}), false).unwrap();
        let gone = folders.transcripts.join("2026-10-22 09.00.00.md"); // (its transcript was deleted)
        store::write_json(&summary_file(&gone), &json!({"text": "", "waiting": 500.0}), false).unwrap();
        assert_eq!(folders.waiting(), [(1000.0, tuesday), (2000.5, monday.clone())]);
        assert_eq!(read_summary(&monday).unwrap()["waiting"], json!(2000.5));
        std::fs::write(summary_file(&monday), "{\"final\": true}").unwrap(); // (no text: not a summary)
        assert_eq!(read_summary(&monday), None);
        assert_eq!(read_topics(&monday), None);
        done(folders);
    }

    #[test]
    fn the_final_summary_of_a_saved_transcript_is_written_from_its_paragraphs_in_place_of_the_old() {
        let folders = folders("final");
        let text = CALL.replace("\n**10:00:00", "\n## Summary\n\n### Overview\nSo far.\n\n## Transcript\n\n**10:00:00");
        let path = save(&folders, NAME, &text);
        let before = json!({"text": "## Overview\nSo far.", "slices": [{"to": 3.0}], "waiting": 5.0});
        store::write_json(&summary_file(&path), &before, false).unwrap();
        let topics = json!({"topics": [{"title": "Roadmap", "points": []}], "of": [[0, 0]]});
        store::write_json(&topics_file(&path), &topics, false).unwrap();

        let written = final_summary(&path, |lines, before, topics| {
            assert_eq!(lines.len(), 3);
            assert_eq!(lines[1], (3.000001, "Me".to_string(), "Yes, the roadmap first.".to_string()));
            assert_eq!(before.unwrap()["slices"], json!([{"to": 3.0}]));
            assert_eq!(topics.unwrap()["topics"][0]["title"], json!("Roadmap"));
            let text = "## Overview\nThe roadmap, then the budget.\n## Decisions\nNone.";
            Ok(json!({"text": text, "final": true, "slices": []}))
        });

        assert_eq!(written, Ok(true));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            text.replace("### Overview\nSo far.", "### Overview\nThe roadmap, then the budget.\n### Decisions\nNone.")
        );
        assert_eq!(read_summary(&path).unwrap()["final"], json!(true));
        assert_eq!(folders.waiting(), []);
        done(folders);
    }

    #[test]
    fn a_transcript_with_no_summary_yet_gets_it_above_the_rest() {
        let folders = folders("final-new");
        let summary = |_: &[(f64, String, String)], _: Option<&Value>, _: Option<&Value>| {
            Ok(json!({"text": "## Overview\nOnly the budget."}))
        };
        let topics = "\n## Topics\n\n- **Budget**: Then.\n\n## Transcript\n\n**10:00:00";
        let with_topics = CALL.replace("\n**10:00:00", topics);
        let path = save(&folders, NAME, &with_topics);
        assert_eq!(final_summary(&path, summary), Ok(true));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            with_topics.replace("\n## Topics", "\n## Summary\n\n### Overview\nOnly the budget.\n\n## Topics")
        );
        // with nothing above what was said, it goes at the end
        let path = save(&folders, LATER, CALL);
        assert_eq!(final_summary(&path, summary), Ok(true));
        let written = std::fs::read_to_string(&path).unwrap();
        assert_eq!(written, format!("{CALL}\n## Summary\n\n### Overview\nOnly the budget.\n"));
        done(folders);
    }

    #[test]
    fn a_final_summary_that_fails_or_has_nothing_to_summarise_changes_nothing() {
        let folders = folders("final-none");
        let path = save(&folders, NAME, CALL);
        let wrong = "the model's answer isn't a summary".to_string();
        assert_eq!(final_summary(&path, |_, _, _| Err(wrong.clone())), Err(wrong));
        assert!(final_summary(&path, |_, _, _| Ok(json!({"final": true}))).is_err());
        let nothing_said = "# Transcript, Monday 19 October 2026, 10:00\n\nLasted under a minute, until 10:00.\n";
        let empty = save(&folders, LATER, nothing_said);
        assert_eq!(final_summary(&empty, |_, _, _| panic!("nothing to ask about")), Ok(false));
        let none = folders.transcripts.join("none.md");
        assert_eq!(final_summary(&none, |_, _, _| panic!("nothing to ask about")), Ok(false));
        // deleted while the model was asked: not written again
        let deleted = final_summary(&path, |_, _, _| {
            std::fs::remove_file(&path).unwrap();
            Ok(json!({"text": "## Overview\nToo late."}))
        });
        assert_eq!(deleted, Ok(false));
        assert_eq!(names(&folders.transcripts), [format!("{LATER}.md")]);
        done(folders);
    }

    #[test]
    fn a_saved_transcripts_paragraphs_are_numbered_by_their_place_for_its_topics() {
        let said = [paragraph("10:00:05", "Them", "Shall we start?"), paragraph("10:00:09", "Me", "Yes.")];
        let lines = numbered(&said);
        let places: Vec<(usize, &str, &str)> = lines.iter().map(|(i, who, text)| (*i, &who[..], &text[..])).collect();
        assert_eq!(places, [(0, "Them", "Shall we start?"), (1, "Me", "Yes.")]);
        assert_eq!(labels(&said), ["Them"]);
    }
}
