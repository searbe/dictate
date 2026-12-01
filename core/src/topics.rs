//! The topics of a conversation, kept up to date while it's transcribed, so someone in the call can glance at
//! what's been discussed and what's being discussed now.
//!
//! Every so often the lines heard since the last time go to the refinement model (Model::ask), numbered, with
//! the topics so far and the few lines before them for context. It answers with the topics of those lines (at
//! most three, in JSON), each with what those lines said about it and their numbers: carrying on an earlier
//! topic (by its number) or a new one. So the list, and what's been said on each topic, only grows (a small
//! model asked to rewrite it drops things), and each line knows its topic: the Transcripts window colours it to
//! match, and who brought a topic up, and who else spoke on it, comes from whose lines they are. Lines no topic
//! claims are small talk, apart from those between two lines of one topic, which are part of it.
//!
//! Every MERGE seconds, and when it's stopped, the larger model is asked which topics turned out to be one
//! subject under two titles (it came up again later), then asked again about each pair it gives: asked about the
//! whole list, it's quick to group things only talked about together. They're merged, keeping the first's
//! colour. (Not by the smaller model: it lumps different subjects together.)
//!
//! Tried on two real calls replayed as they were heard: Qwen3.5 9B (GPU) took 0.3-3 s an update and found the
//! topics of a meeting well; merging joined its two topics on one bug, and nothing else. Told that things tried
//! in turn are a topic each, it kept one person's four cameras apart, each with what was said of it. (Also
//! tried: having the model say what's being tried, and telling it next time; it lumped everything after under
//! that.) 4B (CPU) took 8-19 s and was rougher: small talk kept as topics, and different subjects lumped into
//! one.
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::hash::{Hash, Hasher};

use serde_json::{Value, json};

use crate::llm::{Model, Wrong};
use crate::prompts;

pub const TICK: f64 = 5.0; // seconds between checks for whether an update is due (and whether the GPU has come free)
pub const FREE_FOR: f64 = 15.0; // seconds the GPU must be free, while the smaller model's on the CPU, to switch to the larger
pub const EVERY: f64 = 20.0; // seconds between updates, once SOME words have been said since the last (so the topic now keeps up)
pub const SOME: usize = 10;
pub const MOST: f64 = 45.0; // or after this many seconds, if anything has; or as soon as WORDS have
pub const WORDS: usize = 80;
pub const SLOWER: usize = 3; // times as long between updates on the smaller model on the CPU (it's slow, and the CPU's transcribing)
pub const BEFORE: usize = 6; // lines already sorted shown before the new ones, for context
pub const RECENT: usize = 8; // the latest topics are given with their last points; earlier ones by title only (a short prompt)
pub const ANSWER: u64 = 1200; // tokens: the topics of an update at most
pub const POINTS: usize = 3; // a topic's latest points, when asking which topics are one subject (all of them don't fit)
pub const MERGE: f64 = 600.0; // seconds between asking which topics are the same subject
pub const MERGE_FROM: usize = 4; // topics: fewer aren't worth asking about
pub const COLOURS: [&str; 8] = ["#7c8cff", "#ff9f43", "#2ed1a2", "#ff6b9a", "#f9d65c", "#b18cff", "#5ec8ff", "#9be15d"];
const MERGE_ANSWER: u64 = 500; // tokens: the groups of topics that are one subject at most
const SAME_ANSWER: u64 = 20; // tokens: whether two topics are one subject

/// The prompt for sorting lines into topics.
pub fn prompt() -> &'static str {
    prompts::load("topics")
}

/// The prompt asking which topics are one subject.
pub fn merge_prompt() -> &'static str {
    prompts::load("topics-merge")
}

/// The prompt asking again whether two topics are one subject.
pub fn same_prompt() -> &'static str {
    prompts::load("topics-same")
}

/// The answer's shape, for lines new lines and known topics: the model can only give numbers that exist (left
/// to count, a small model can number lines on and on).
pub fn schema(lines: usize, known: usize) -> Value {
    let number = |low: usize, high: usize| json!({"type": "integer", "minimum": low, "maximum": high});
    let topic = json!({
        "type": "object", "required": ["topic", "title", "said", "lines"], "properties": {
            "topic": number(0, known), "title": {"type": "string", "maxLength": 60},
            "said": {"type": "string", "maxLength": 200},
            "lines": {"type": "array", "minItems": 1, "maxItems": lines, "items": number(1, lines)}}});
    json!({"type": "object", "required": ["topics"],
           "properties": {"topics": {"type": "array", "maxItems": 3, "items": topic}}})
}

pub fn same_schema() -> Value {
    json!({"type": "object", "required": ["same"], "properties": {"same": {"type": "boolean"}}})
}

pub fn merge_schema(known: usize) -> Value {
    let number = json!({"type": "integer", "minimum": 1, "maximum": known});
    let group = json!({
        "type": "object", "required": ["topics", "title"], "properties": {
            "topics": {"type": "array", "minItems": 2, "maxItems": known, "items": number},
            "title": {"type": "string", "maxLength": 60}}});
    json!({"type": "object", "required": ["groups"],
           "properties": {"groups": {"type": "array", "maxItems": 5, "items": group}}})
}

/// The words of a title: runs of letters, digits and underscores, in lower case.
fn title_words(title: &str) -> BTreeSet<String> {
    let lower = title.to_lowercase();
    lower.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|word| !word.is_empty()).map(String::from).collect()
}

/// Whether two titles are much alike: a topic carried on keeps its title, give or take a word.
pub fn similar(a: &str, b: &str) -> bool {
    let (a, b) = (title_words(a), title_words(b));
    a.intersection(&b).count() >= (a.len().min(b.len()) / 2).max(1)
}

/// The colour with this number (they come round again).
pub fn colour(i: usize) -> &'static str {
    COLOURS[i % COLOURS.len()]
}

/// How many words are in text.
pub(crate) fn words(text: &str) -> usize {
    text.split_whitespace().count()
}

/// text with each run of spaces and line breaks as one space, and none around it.
fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What a line is known by: a stretch's start, in seconds (while the call is transcribed), or a paragraph's
/// place (in a saved transcript). Saved as the number it is, a whole number for a place, so the files read and
/// write as they always did. A place and a start of the same number are the same key.
#[derive(Clone, Copy, Debug)]
pub enum Key {
    Place(i64),
    Start(f64),
}

impl Key {
    fn number(&self) -> f64 {
        match *self {
            Key::Place(place) => place as f64,
            Key::Start(start) => start + 0.0, // (-0.0 is 0.0)
        }
    }

    /// The key a saved number is, or None if it isn't a number.
    pub fn from_json(value: &Value) -> Option<Key> {
        value.as_i64().map(Key::Place).or_else(|| value.as_f64().map(Key::Start))
    }

    pub fn to_json(&self) -> Value {
        match *self {
            Key::Place(place) => json!(place),
            Key::Start(start) => json!(start),
        }
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Key {}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        self.number().total_cmp(&other.number())
    }
}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.number().to_bits().hash(state);
    }
}

impl From<f64> for Key {
    fn from(start: f64) -> Self {
        Key::Start(start)
    }
}

impl From<usize> for Key {
    fn from(place: usize) -> Self {
        Key::Place(place as i64)
    }
}

/// Something said: its key, who said it (their name) and what.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub key: Key,
    pub who: String,
    pub text: String,
}

impl Line {
    pub fn new(key: impl Into<Key>, who: &str, text: &str) -> Self {
        Self { key: key.into(), who: who.into(), text: text.into() }
    }
}

/// Why the model's answer couldn't be had: it couldn't be asked (or its answer was cut off), or what it
/// answered isn't what was asked for.
#[derive(Debug)]
pub enum Failed {
    Model(Wrong),
    Answer(String),
}

impl From<Wrong> for Failed {
    fn from(wrong: Wrong) -> Self {
        Failed::Model(wrong)
    }
}

impl fmt::Display for Failed {
    fn fmt(&self, out: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Failed::Model(Wrong::Server(what) | Wrong::Cut(what)) | Failed::Answer(what) => out.write_str(what),
        }
    }
}

/// A topic: its title, what was said on it (an update at a time), and its colour's number (it keeps it when
/// another's merged into it).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Topic {
    pub title: String,
    pub points: Vec<String>,
    pub colour: usize,
}

/// topics: in the order they came up; of: line key -> index into topics; now: the index of the topic of the
/// latest lines sorted, or None; small: whether any were found by the smaller, less reliable model (on the CPU,
/// when the GPU was busy).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Topics {
    pub topics: Vec<Topic>,
    pub of: BTreeMap<Key, usize>,
    pub now: Option<usize>,
    pub small: bool,
}

/// Whether to update: lines are those not sorted yet; since: seconds since the last update; slow: on the
/// smaller model, on the CPU (SLOWER).
pub fn due(lines: &[Line], since: f64, slow: bool) -> bool {
    let said: usize = lines.iter().map(|line| words(&line.text)).sum();
    let f = if slow { SLOWER } else { 1 };
    let secs = f as f64;
    let pace = crate::pace::pace();
    !lines.is_empty() && (since >= pace.topics_most * secs || (since >= pace.topics_every * secs && said >= SOME) || said >= WORDS * f)
}

impl Topics {
    /// The topics as they were saved (data(), or a "* topics.json" file); what's missing or not as it should
    /// be is left out.
    pub fn from_data(data: &Value) -> Self {
        let list = |name: &str| data[name].as_array().map(Vec::as_slice).unwrap_or_default();
        let texts = |value: &Value| value.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
        let topics = list("topics").iter().enumerate().map(|(i, topic)| Topic {
            title: topic["title"].as_str().unwrap_or_default().into(),
            points: texts(&topic["points"]),
            colour: topic["colour"].as_u64().map_or(i, |colour| colour as usize),
        });
        let of = list("of").iter().filter_map(|pair| Some((Key::from_json(&pair[0])?, pair[1].as_u64()? as usize)));
        Self {
            topics: topics.collect(),
            of: of.collect(),
            now: data["now"].as_u64().map(|now| now as usize),
            small: data["small"].as_bool().unwrap_or(false),
        }
    }

    /// The topics, to save.
    pub fn data(&self) -> Value {
        let topics: Vec<Value> = self.topics.iter().map(|t| json!({"title": t.title, "points": t.points, "colour": t.colour})).collect();
        let of: Vec<Value> = self.of.iter().map(|(key, i)| json!([key.to_json(), i])).collect();
        json!({"topics": topics, "of": of, "now": self.now, "small": self.small})
    }

    /// The title of the topic being talked about now, or None.
    pub fn current(&self) -> Option<&str> {
        self.topics.get(self.now?).map(|topic| topic.title.as_str())
    }

    /// The colour of topic i (None if there's no such topic).
    pub fn colour(&self, i: usize) -> Option<&'static str> {
        self.topics.get(i).map(|topic| colour(topic.colour))
    }

    /// The number of topic i's colour (for the window's styles).
    pub fn hue(&self, i: usize) -> Option<usize> {
        self.topics.get(i).map(|topic| topic.colour % COLOURS.len())
    }

    /// Sort lines (not sorted yet) into topics; before: the lines just before them. Returns whether anything
    /// changed, or why the model couldn't be asked.
    pub fn update(&mut self, model: &dyn Model, lines: &[Line], before: &[Line]) -> Result<bool, Failed> {
        if lines.is_empty() {
            return Ok(false);
        }
        let (reply, n) = self.ask(model, lines, before)?;
        Ok(self.apply(&lines[..n], &reply))
    }

    /// The model's answer for lines (slow): (reply, how many of the lines it's for), as many as fit in the
    /// model's context with room for the answer (the rest are for next time; if even one doesn't, without the
    /// lines before it).
    pub fn ask(&self, model: &dyn Model, lines: &[Line], before: &[Line]) -> Result<(String, usize), Failed> {
        let known: Vec<String> = self.topics.iter().enumerate().map(|(i, topic)| {
            let recent = i + RECENT >= self.topics.len();
            let points = &topic.points[topic.points.len().saturating_sub(2)..];
            format!("{}. {}{}", i + 1, topic.title, if recent { format!(": {}", points.join(" ")) } else { String::new() })
        }).collect();
        let known = if known.is_empty() { "(none yet)".to_string() } else { known.join("\n") };
        let before = &before[before.len().saturating_sub(BEFORE)..];
        let mut context: String = before.iter().map(|line| format!("(before) {}: {}\n", line.who, line.text)).collect();
        let mut n = lines.len();
        loop {
            let numbered: String = lines[..n].iter().enumerate().map(|(k, line)| format!("{}. {}: {}\n", k + 1, line.who, line.text)).collect();
            let user = format!("Topics so far:\n{known}\n\nWhat was said since:\n<transcript>\n{context}{numbered}</transcript>");
            if model.fits(prompt(), &user, ANSWER)? || (n <= 1 && context.is_empty()) {
                return Ok((model.ask(prompt(), &user, &schema(n, self.topics.len()), ANSWER)?, n));
            }
            if n > 1 {
                n /= 2;
            } else {
                context.clear(); // (the lines before, for context, last)
            }
        }
    }

    /// Take the model's answer for lines. Returns whether there were any topics in it.
    pub fn apply(&mut self, lines: &[Line], reply: &str) -> bool {
        let answer: Option<Value> = serde_json::from_str(reply).ok();
        let Some(found) = answer.as_ref().and_then(|answer| answer.get("topics")).and_then(Value::as_array) else {
            let start: String = reply.chars().take(100).collect();
            let end: String = reply.chars().rev().take(100).collect::<Vec<_>>().into_iter().rev().collect();
            crate::log!("topics: the model's answer isn't topics: {start} … {end}");
            return false;
        };
        let mut titles: HashMap<String, usize> = self.topics.iter().enumerate().map(|(i, t)| (t.title.to_lowercase(), i)).collect();
        let mut claimed: BTreeMap<usize, usize> = BTreeMap::new(); // line's number -> its topic
        for topic in found.iter().filter(|topic| topic.is_object()) {
            let (title, said) = (squash(&text(&topic["title"])), squash(&text(&topic["said"])));
            let about: Vec<usize> = numbers(&topic["lines"], lines.len()).collect();
            if title.is_empty() || about.is_empty() {
                continue;
            }
            let carried = || {
                let number = numbers(&topic["topic"], self.topics.len()).next()?;
                similar(&title, &self.topics[number - 1].title).then_some(number - 1)
            };
            let i = match titles.get(&title.to_lowercase()).copied().or_else(carried) {
                Some(i) => i,
                None => {
                    let colour = self.topics.iter().map(|topic| topic.colour + 1).max().unwrap_or(0);
                    titles.insert(title.to_lowercase(), self.topics.len());
                    self.topics.push(Topic { title, points: Vec::new(), colour });
                    self.topics.len() - 1
                }
            };
            let points = &mut self.topics[i].points;
            // one point per topic per update
            if !said.is_empty() && !claimed.values().any(|&topic| topic == i) && points.last() != Some(&said) {
                points.push(said);
            }
            for n in about {
                claimed.entry(n).or_insert(i);
            }
        }
        for n in 1..=lines.len() {
            // a line between two of one topic's is part of it
            if !claimed.contains_key(&n) {
                let prev = claimed.range(..n).next_back().map(|(_, &topic)| topic);
                let next = claimed.range(n + 1..).next().map(|(_, &topic)| topic);
                if let (Some(prev), true) = (prev, prev == next) {
                    claimed.insert(n, prev);
                }
            }
        }
        for (n, i) in &claimed {
            self.of.insert(lines[n - 1].key, *i);
        }
        if let Some((_, &last)) = claimed.last_key_value() {
            self.now = Some(last);
        }
        !claimed.is_empty()
    }

    /// Ask the model which topics are one subject, and merge them. Returns whether any were, or why the model
    /// couldn't be asked.
    pub fn merge(&mut self, model: &dyn Model) -> Result<bool, Failed> {
        if self.topics.len() < MERGE_FROM {
            return Ok(false);
        }
        let reply = self.merge_ask(model)?;
        Ok(self.merge_apply(&reply))
    }

    /// Topic i's title and its latest points.
    fn about(&self, i: usize) -> String {
        let points = &self.topics[i].points;
        format!("{}: {}", self.topics[i].title, points[points.len().saturating_sub(POINTS)..].join(" "))
    }

    /// The model's answer on which topics are one subject (slow). Asked about the whole list, it's quick to
    /// group things that were only talked about together; so each topic in a group it gives is asked about
    /// again, beside the group's first, and left out unless it's the same.
    pub fn merge_ask(&self, model: &dyn Model) -> Result<String, Failed> {
        let json_of = |reply: String| -> Result<Value, Failed> {
            serde_json::from_str(&reply).map_err(|err| Failed::Answer(format!("the model's answer isn't JSON: {err}")))
        };
        let count = self.topics.len();
        let mut listed = (0..count).map(|i| format!("{}. {}", i + 1, self.about(i))).collect::<Vec<_>>().join("\n");
        if !model.fits(merge_prompt(), &format!("Topics:\n{listed}"), MERGE_ANSWER)? {
            // (a long call's: by their titles)
            listed = self.topics.iter().enumerate().map(|(i, t)| format!("{}. {}", i + 1, t.title)).collect::<Vec<_>>().join("\n");
        }
        let answer = json_of(model.ask(merge_prompt(), &format!("Topics:\n{listed}"), &merge_schema(count), MERGE_ANSWER)?)?;
        let mut checked = Vec::new();
        for group in answer["groups"].as_array().into_iter().flatten().filter(|group| group.is_object()) {
            let members: BTreeSet<usize> = numbers(&group["topics"], count).collect();
            let Some(&first) = members.first() else { continue };
            let mut same = vec![first];
            for &n in members.iter().skip(1) {
                let user = format!("A. {}\n\nB. {}", self.about(first - 1), self.about(n - 1));
                if json_of(model.ask(same_prompt(), &user, &same_schema(), SAME_ANSWER)?)?["same"] == true {
                    same.push(n);
                }
            }
            if same.len() > 1 {
                let mut group = group.clone();
                group["topics"] = json!(same);
                checked.push(group);
            }
        }
        Ok(json!({"groups": checked}).to_string())
    }

    /// Take the model's answer on which topics are one subject: each group becomes its first topic, with the
    /// others' points after its own, and their lines. Returns whether any were merged.
    pub fn merge_apply(&mut self, reply: &str) -> bool {
        let answer: Option<Value> = serde_json::from_str(reply).ok();
        let Some(groups) = answer.as_ref().and_then(|answer| answer.get("groups")).and_then(Value::as_array) else {
            let start: String = reply.chars().take(100).collect();
            crate::log!("topics: the model's answer isn't groups of topics: {start}");
            return false;
        };
        let count = self.topics.len();
        let mut into: BTreeMap<usize, usize> = BTreeMap::new(); // merged topic -> the one it's merged into
        let mut used: BTreeSet<usize> = BTreeSet::new();
        for group in groups.iter().filter(|group| group.is_object()) {
            let members: BTreeSet<usize> = numbers(&group["topics"], count).map(|n| n - 1).filter(|i| !used.contains(i)).collect();
            let Some(&keep) = members.first().filter(|_| members.len() >= 2) else { continue };
            let mut merged = Vec::new();
            for &i in members.iter().skip(1) {
                into.insert(i, keep);
                let points = self.topics[i].points.clone();
                self.topics[keep].points.extend(points);
                merged.push(self.topics[i].title.clone());
            }
            let title = squash(&text(&group["title"]));
            if !title.is_empty() {
                self.topics[keep].title = title;
            }
            used.extend(members);
            crate::log!("topics: merged {merged:?} into {}", self.topics[keep].title);
        }
        if into.is_empty() {
            return false;
        }
        let left: Vec<usize> = (0..count).filter(|i| !into.contains_key(i)).collect();
        let renumber = |i: usize| left.iter().position(|&old| old == into.get(&i).copied().unwrap_or(i));
        self.of = self.of.iter().filter_map(|(&key, &i)| Some((key, renumber(i)?))).collect();
        self.now = self.now.and_then(renumber);
        let mut i = 0;
        self.topics.retain(|_| {
            i += 1;
            !into.contains_key(&(i - 1))
        });
        true
    }

    /// For each topic, who started it, then who else spoke on it, from lines in order.
    pub fn people(&self, lines: &[Line]) -> Vec<Vec<String>> {
        let mut out = vec![Vec::new(); self.topics.len()];
        for line in lines {
            if let Some(who) = self.of.get(&line.key).and_then(|&i| out.get_mut(i)) {
                if !who.contains(&line.who) {
                    who.push(line.who.clone());
                }
            }
        }
        out
    }
}

/// What the model gave as a text: the text, or a number as it's written; nothing else is one.
fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    }
}

/// The whole numbers from 1 to most in what the model gave (a list of them, or one).
fn numbers(value: &Value, most: usize) -> impl Iterator<Item = usize> + '_ {
    let listed = value.as_array().map(Vec::as_slice).unwrap_or(std::slice::from_ref(value));
    listed.iter().filter_map(Value::as_u64).map(|n| n as usize).filter(move |n| (1..=most).contains(n))
}

/// A model for the tests: it answers by rules, as tests/harness/fake_llama.py does, and keeps what it was asked.
#[cfg(test)]
pub(crate) mod stand_in {
    use std::sync::Mutex;
    use std::time::Duration;

    use super::*;

    pub enum Answer {
        Reply(String),
        Error,
        Cut,
    }

    /// The first rule whose system, text and user are all found in the system prompt, the transcript (the whole
    /// request, if it has none) and the whole request decides the answer.
    pub struct Rule {
        pub system: &'static str,
        pub text: &'static str,
        pub user: &'static str,
        pub answer: Answer,
    }

    pub fn reply(system: &'static str, text: &'static str, reply: &str) -> Rule {
        Rule { system, text, user: "", answer: Answer::Reply(reply.into()) }
    }

    pub struct Request {
        pub system: String,
        pub user: String,
        pub max_tokens: u64,
        pub schema: Option<Value>,
    }

    /// A token is a word here; context: how many the prompt and the answer may be together (None: any number).
    #[derive(Default)]
    pub struct Fake {
        pub rules: Mutex<Vec<Rule>>,
        pub requests: Mutex<Vec<Request>>,
        pub context: Option<u64>,
    }

    impl Fake {
        pub fn new(rules: Vec<Rule>) -> Self {
            Self { rules: Mutex::new(rules), ..Self::default() }
        }

        pub fn with_context(rules: Vec<Rule>, context: u64) -> Self {
            Self { rules: Mutex::new(rules), context: Some(context), ..Self::default() }
        }

        /// The requests (their whole user message) whose system prompt or user message has this in it.
        pub fn asked(&self, what: &str) -> Vec<String> {
            let requests = self.requests.lock().unwrap();
            requests.iter().filter(|r| r.system.contains(what) || r.user.contains(what)).map(|r| r.user.clone()).collect()
        }

        pub fn count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }
    }

    impl Model for Fake {
        fn chat(&self, system: &str, user: &str, max_tokens: u64, _: f64, schema: Option<&Value>, _: Duration, _: bool) -> Result<String, Wrong> {
            let text = match (user.find("<transcript>\n"), user.rfind("\n</transcript>")) {
                (Some(from), Some(to)) if from + 13 <= to => &user[from + 13..to],
                _ => user,
            };
            self.requests.lock().unwrap().push(Request {
                system: system.into(), user: user.into(), max_tokens, schema: schema.cloned(),
            });
            if self.context.is_some_and(|context| (words(system) + words(user)) as u64 + max_tokens > context) {
                return Err(Wrong::Server("the request exceeds the available context size".into()));
            }
            for rule in self.rules.lock().unwrap().iter() {
                if system.contains(rule.system) && text.contains(rule.text) && user.contains(rule.user) {
                    return match &rule.answer {
                        Answer::Reply(reply) => Ok(reply.clone()),
                        Answer::Error => Err(Wrong::Server("fake failure".into())),
                        Answer::Cut => Err(Wrong::Cut(format!("the answer was cut off after {max_tokens} tokens"))),
                    };
                }
            }
            Ok(text.to_string()) // (a model with nothing to say)
        }

        fn fits(&self, system: &str, user: &str, max_tokens: u64) -> Result<bool, Wrong> {
            Ok(self.context.is_none_or(|context| (words(system) + words(user)) as u64 + 64 + max_tokens <= context))
        }

        fn mode(&self) -> Option<String> {
            Some("gpu".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::stand_in::{Answer, Fake, Rule, reply};
    use super::*;

    const TOPICS: &str = "live list of the topics"; // in the topics prompt
    const MERGING: &str = "Reply with the groups of topics"; // in the prompt asking which topics are one subject
    const SAME: &str = "Are they one subject"; // and in the one asking again about each pair

    /// The model's answer with these topics: (the number of the topic carried on, title, what was said, lines).
    fn found(topics: &[(usize, &str, &str, &[usize])]) -> String {
        let topics: Vec<Value> = topics.iter().map(|(topic, title, said, lines)| json!({"topic": topic, "title": title, "said": said, "lines": lines})).collect();
        json!({"topics": topics}).to_string()
    }

    /// A rule: when the lines sent include when, the model answers with these.
    fn answer(when: &'static str, topics: &[(usize, &str, &str, &[usize])]) -> Rule {
        reply(TOPICS, when, &found(topics))
    }

    fn budget() -> Rule {
        answer("budget", &[(0, "The budget", "Speaker 1 asked about it; Me thinks it's too high.", &[1, 2])])
    }

    fn hiring() -> Rule {
        answer("hire", &[(0, "Hiring", "Speaker 1 wants to hire a designer.", &[1])])
    }

    fn lines(said: &[(f64, &str, &str)]) -> Vec<Line> {
        said.iter().map(|(start, who, text)| Line::new(*start, who, text)).collect()
    }

    fn titles(topics: &Topics) -> Vec<&str> {
        topics.topics.iter().map(|topic| topic.title.as_str()).collect()
    }

    /// Topics with these titles, each with one point and one line (at 0 s, 1 s, ...), the last the topic now.
    fn with_topics(titled: &[(&str, &str)]) -> Topics {
        let mut topics = Topics::default();
        for (i, (title, point)) in titled.iter().enumerate() {
            topics.topics.push(Topic { title: title.to_string(), points: vec![point.to_string()], colour: i });
            topics.of.insert(Key::Start(i as f64), i);
            topics.now = Some(i);
        }
        topics
    }

    fn four_topics() -> Topics {
        with_topics(&[
            ("The budget", "Speaker 1 asked about it; Me thinks it's too high."),
            ("Hiring", "Speaker 1 wants a designer."),
            ("Office move", "Me says the move is in May."),
            ("Cutting costs", "Me will cut the travel costs."),
        ])
    }

    #[test]
    fn an_update_sorts_lines_into_topics_with_who_brought_them_up() {
        let model = Fake::new(vec![budget()]);
        let mut topics = Topics::default();
        let said = lines(&[(0.5, "Speaker 1", "Shall we look at the budget?"), (4.0, "Me", "Yes, the budget is too high.")]);

        assert!(topics.update(&model, &said, &[]).unwrap());

        assert_eq!(titles(&topics), ["The budget"]);
        assert_eq!(topics.topics[0].points, ["Speaker 1 asked about it; Me thinks it's too high."]);
        assert_eq!((topics.of[&Key::Start(0.5)], topics.of[&Key::Start(4.0)]), (0, 0));
        assert_eq!((topics.now, topics.current()), (Some(0), Some("The budget")));
        assert_eq!(topics.people(&said), [["Speaker 1", "Me"]]);
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests[0].user, "Topics so far:\n(none yet)\n\nWhat was said since:\n<transcript>\n\
            1. Speaker 1: Shall we look at the budget?\n2. Me: Yes, the budget is too high.\n</transcript>");
        assert_eq!((requests[0].max_tokens, requests[0].schema.clone()), (ANSWER, Some(schema(2, 0))));
    }

    #[test]
    fn small_talk_is_no_topic() {
        let model = Fake::new(vec![answer("weather", &[])]);
        let mut topics = Topics::default();
        let said = lines(&[(0.0, "Speaker 1", "Lovely weather today.")]);

        assert!(!topics.update(&model, &said, &[]).unwrap());

        assert_eq!(model.asked(TOPICS).len(), 1);
        assert_eq!(topics, Topics::default());
    }

    #[test]
    fn a_line_no_topic_claims_is_left_out() {
        let mut topics = Topics::default();
        let said = lines(&[(0.0, "Speaker 1", "Shall we look at the budget?"), (3.0, "Me", "Lovely weather today.")]);

        assert!(topics.apply(&said, &found(&[(0, "The budget", "Speaker 1 asked about it.", &[1])])));

        assert_eq!(topics.of.get(&Key::Start(0.0)), Some(&0));
        assert_eq!(topics.of.get(&Key::Start(3.0)), None);
        assert_eq!(topics.people(&said), [["Speaker 1"]]);
    }

    #[test]
    fn the_topic_now_is_the_latest_and_the_lines_before_are_sent_for_context() {
        let model = Fake::new(vec![hiring(), budget()]); // (the lines before, sent for context, mention the budget)
        let mut topics = Topics::default();
        let first = lines(&[(0.0, "Speaker 1", "Shall we look at the budget?")]);
        topics.update(&model, &first, &[]).unwrap();

        let second = lines(&[(5.0, "Speaker 1", "And we need to hire a designer.")]);
        assert!(topics.update(&model, &second, &first).unwrap());

        assert_eq!(titles(&topics), ["The budget", "Hiring"]); // in the order they came up
        assert_eq!((topics.now, topics.current()), (Some(1), Some("Hiring")));
        assert_eq!((topics.of[&Key::Start(0.0)], topics.of[&Key::Start(5.0)]), (0, 1));
        assert_eq!((topics.colour(0), topics.colour(1), topics.colour(2)), (Some("#7c8cff"), Some("#ff9f43"), None));
        let asked = model.asked(TOPICS);
        assert!(asked[1].starts_with("Topics so far:\n1. The budget: Speaker 1 asked about it; Me thinks it's too high.\n\n"));
        assert!(asked[1].contains("<transcript>\n(before) Speaker 1: Shall we look at the budget?\n1. Speaker 1: And we need"));
    }

    #[test]
    fn going_back_to_a_topic_carries_it_on() {
        let mut topics = Topics::default();
        let said = lines(&[(0.0, "Speaker 1", "Shall we look at the budget?"), (5.0, "Speaker 1", "And we need to hire a designer."), (9.0, "Me", "Back to the money, I'll cut it.")]);
        topics.apply(&said[..1], &found(&[(0, "The budget", "Speaker 1 asked about it.", &[1])]));
        topics.apply(&said[1..2], &found(&[(0, "Hiring", "Speaker 1 wants to hire a designer.", &[1])]));

        assert!(topics.apply(&said[2..], &found(&[(0, "the  Budget", "Me will cut it.", &[1])])));

        assert_eq!(titles(&topics), ["The budget", "Hiring"]); // still one topic, with what was said before, and now
        assert_eq!(topics.topics[0].points, ["Speaker 1 asked about it.", "Me will cut it."]);
        assert_eq!(topics.now, Some(0)); // the budget again
        assert_eq!(topics.of[&Key::Start(9.0)], 0);
        assert_eq!(topics.people(&said), [vec!["Speaker 1", "Me"], vec!["Speaker 1"]]);
    }

    #[test]
    fn a_topic_is_carried_on_by_its_number_when_the_title_is_much_alike() {
        let mut topics = with_topics(&[("The budget", "Too high."), ("Hiring a designer", "Wanted.")]);
        let said = lines(&[(10.0, "Me", "I'll cut the budget."), (12.0, "Me", "And the designer starts in May.")]);

        assert!(topics.apply(&said, &found(&[(1, "Budget cuts", "Me will cut it.", &[1]), (1, "Office move", "In May.", &[2])])));

        assert_eq!(titles(&topics), ["The budget", "Hiring a designer", "Office move"]); // (unlike: a new one)
        assert_eq!(topics.topics[0].points, ["Too high.", "Me will cut it."]);
        assert_eq!((topics.of[&Key::Start(10.0)], topics.of[&Key::Start(12.0)]), (0, 2));
        assert_eq!(topics.topics[2].colour, 2);
    }

    #[test]
    fn titles_are_alike_when_half_the_words_of_the_shorter_are_shared() {
        assert!(similar("The budget", "Budget cuts"));
        assert!(similar("Hiring", "hiring a designer"));
        assert!(similar("Next year's budget and costs", "Costs, budget!"));
        assert!(!similar("The budget", "Hiring"));
        assert!(!similar("", "Hiring"));
    }

    #[test]
    fn a_line_between_two_lines_of_one_topic_joins_it() {
        let mut topics = Topics::default();
        let said = lines(&[(0.0, "Speaker 1", "The budget."), (2.0, "Me", "Mm."), (3.0, "Me", "Right."), (4.0, "Speaker 1", "It's too high."),
                           (6.0, "Me", "Anyway."), (8.0, "Speaker 1", "We need a designer."), (9.0, "Me", "Bye.")]);

        assert!(topics.apply(&said, &found(&[(0, "The budget", "Too high.", &[1, 4]), (0, "Hiring", "A designer.", &[6])])));

        let of: Vec<Option<usize>> = said.iter().map(|line| topics.of.get(&line.key).copied()).collect();
        // (the one between two topics, and the one after the last, are no topic's)
        assert_eq!(of, [Some(0), Some(0), Some(0), Some(0), None, Some(1), None]);
        assert_eq!(topics.now, Some(1));
    }

    #[test]
    fn a_topic_gets_one_point_an_update_and_a_line_keeps_the_first_topic_that_claims_it() {
        let mut topics = Topics::default();
        let said = lines(&[(0.0, "Speaker 1", "The budget."), (2.0, "Me", "It's too high.")]);

        topics.apply(&said, &found(&[(0, "The budget", "Too high.", &[1]), (0, "The budget", "Again.", &[2]), (0, "Hiring", "No.", &[2])]));
        topics.apply(&lines(&[(5.0, "Me", "Still too high.")]), &found(&[(1, "The budget", "Too high.", &[1])]));

        assert_eq!(topics.topics[0].points, ["Too high."]); // (said again in the same words: not twice)
        assert_eq!(topics.topics[1].points, ["No."]);
        assert_eq!(topics.of[&Key::Start(2.0)], 0);
    }

    #[test]
    fn a_bad_answer_changes_nothing() {
        let said = lines(&[(0.0, "Speaker 1", "Shall we look at the budget?")]);
        for bad in [
            "Shall we look at the budget?".to_string(),
            "".to_string(),
            "{}".to_string(),
            r#"{"topics": 5}"#.to_string(),
            r#"{"topics": [7, "x", null]}"#.to_string(),
            r#"{"topics": [{"topic": 0, "title": "The budget", "said": "x"}]}"#.to_string(),
            r#"{"topics": [{"topic": 0, "title": "The budget", "said": "x", "lines": "all"}]}"#.to_string(),
            found(&[(0, "  ", "No title.", &[1])]),
            found(&[(0, "The budget", "No such lines.", &[0, 2, 99])]),
        ] {
            let mut topics = Topics::default();
            assert!(!topics.apply(&said, &bad), "{bad}");
            assert_eq!(topics, Topics::default(), "{bad}");
        }
    }

    #[test]
    fn when_the_model_fails_nothing_changes() {
        let model = Fake::new(vec![Rule { system: TOPICS, text: "", user: "", answer: Answer::Error }]);
        let mut topics = Topics::default();

        let asked = topics.update(&model, &lines(&[(0.0, "Speaker 1", "Shall we look at the budget?")]), &[]);

        assert!(matches!(asked, Err(Failed::Model(Wrong::Server(_)))));
        assert_eq!(asked.unwrap_err().to_string(), "fake failure");
        assert_eq!(topics, Topics::default());
        assert!(!topics.update(&model, &[], &[]).unwrap()); // (and nothing to sort isn't asked about)
        assert_eq!(model.count(), 1);
    }

    #[test]
    fn topics_that_turn_out_to_be_one_subject_are_merged() {
        let group = json!({"groups": [{"topics": [1, 4], "title": "Budget and costs"}]}).to_string();
        let model = Fake::new(vec![reply(MERGING, "", &group), reply(SAME, "", r#"{"same": true}"#)]);
        let mut topics = four_topics();

        assert!(topics.merge(&model).unwrap());

        assert_eq!(titles(&topics), ["Budget and costs", "Hiring", "Office move"]); // the others stay as they were
        assert_eq!(topics.topics[0].points, ["Speaker 1 asked about it; Me thinks it's too high.", "Me will cut the travel costs."]);
        let of: Vec<usize> = (0..4).map(|i| topics.of[&Key::Start(i as f64)]).collect();
        assert_eq!(of, [0, 1, 2, 0]); // its lines are the first's, both times the conversation turned to it
        assert_eq!(topics.now, Some(0));
        assert_eq!(topics.topics.iter().map(|topic| topic.colour).collect::<Vec<_>>(), [0, 1, 2]); // (the first's colour)
        assert_eq!(model.asked(MERGING), ["Topics:\n1. The budget: Speaker 1 asked about it; Me thinks it's too high.\n\
            2. Hiring: Speaker 1 wants a designer.\n3. Office move: Me says the move is in May.\n4. Cutting costs: Me will cut the travel costs."]);
        assert_eq!(model.asked(SAME), ["A. The budget: Speaker 1 asked about it; Me thinks it's too high.\n\n\
            B. Cutting costs: Me will cut the travel costs."]);
    }

    #[test]
    fn a_topic_found_after_a_merge_gets_a_colour_none_has() {
        let mut topics = four_topics();
        topics.merge_apply(r#"{"groups": [{"topics": [3, 4], "title": ""}]}"#);

        topics.apply(&lines(&[(20.0, "Me", "Lunch?")]), &found(&[(0, "Lunch", "Me is hungry.", &[1])]));

        assert_eq!(titles(&topics), ["The budget", "Hiring", "Office move", "Lunch"]); // (no title given: the first's)
        assert_eq!(topics.topics[3].colour, 3);
        assert_eq!((topics.hue(3), topics.hue(4)), (Some(3), None));
        assert_eq!((colour(3), colour(11)), ("#ff6b9a", "#ff6b9a")); // (they come round again)
    }

    #[test]
    fn topics_are_not_merged_unless_asked_again_they_are_one_subject() {
        // Asked about the whole list, a model is quick to group things only talked about together.
        let group = json!({"groups": [{"topics": [2, 3], "title": "Hiring and the office"}]}).to_string();
        let model = Fake::new(vec![reply(MERGING, "", &group), reply(SAME, "", r#"{"same": false}"#)]);
        let mut topics = four_topics();

        assert!(!topics.merge(&model).unwrap());

        assert_eq!(model.asked(SAME).len(), 1);
        assert_eq!(topics, four_topics());
    }

    #[test]
    fn only_the_topics_that_are_the_same_as_a_groups_first_are_merged_into_it() {
        let group = json!({"groups": [{"topics": [4, 2, 1], "title": "Money"}]}).to_string();
        let model = Fake::new(vec![reply(MERGING, "", &group), reply(SAME, "B. Hiring", r#"{"same": false}"#), reply(SAME, "", r#"{"same": true}"#)]);

        let checked = four_topics().merge_ask(&model).unwrap();

        assert_eq!(serde_json::from_str::<Value>(&checked).unwrap(), json!({"groups": [{"topics": [1, 4], "title": "Money"}]}));
    }

    #[test]
    fn too_few_topics_are_not_asked_about() {
        let model = Fake::new(vec![]);
        let mut topics = with_topics(&[("The budget", "a"), ("Hiring", "b"), ("Office move", "c")]);

        assert!(!topics.merge(&model).unwrap());

        assert_eq!(model.count(), 0);
    }

    #[test]
    fn a_bad_answer_on_which_topics_are_one_merges_nothing() {
        for bad in ["no", "{}", r#"{"groups": 1}"#, r#"{"groups": [3, {"topics": [2], "title": "One"}, {"topics": [9, 2, 2]}]}"#] {
            let mut topics = four_topics();
            assert!(!topics.merge_apply(bad), "{bad}");
            assert_eq!(topics, four_topics(), "{bad}");
        }
        let model = Fake::new(vec![reply(MERGING, "", "not JSON")]);
        assert!(matches!(four_topics().merge(&model), Err(Failed::Answer(_))));
        let model = Fake::new(vec![reply(MERGING, "", r#"{"other": 1}"#)]);
        assert!(!four_topics().merge(&model).unwrap());
    }

    #[test]
    fn a_topic_is_merged_into_one_group_only() {
        let mut topics = four_topics();
        topics.now = Some(2);

        assert!(topics.merge_apply(r#"{"groups": [{"topics": [1, 2], "title": "Money and people"}, {"topics": [2, 3, 4], "title": "The rest"}]}"#));

        assert_eq!(titles(&topics), ["Money and people", "The rest"]);
        assert_eq!(topics.topics[1].points, ["Me says the move is in May.", "Me will cut the travel costs."]);
        assert_eq!((0..4).map(|i| topics.of[&Key::Start(i as f64)]).collect::<Vec<_>>(), [0, 0, 1, 1]);
        assert_eq!(topics.now, Some(1));
    }

    #[test]
    fn a_long_calls_topics_are_asked_about_by_title_and_only_the_latest_are_sent_with_their_points() {
        let titled: Vec<(String, String)> = (1..=10).map(|n| (format!("Subject {n}"), "point ".repeat(40))).collect();
        let mut topics = with_topics(&titled.iter().map(|(title, point)| (title.as_str(), point.as_str())).collect::<Vec<_>>());
        topics.topics[9].points = ["one", "two", "three", "four"].map(String::from).to_vec();
        let model = Fake::with_context(vec![reply(MERGING, "", r#"{"groups": []}"#), answer("", &[])], words(merge_prompt()) as u64 + 64 + 500 + 100);

        topics.merge(&model).unwrap();

        assert_eq!(model.asked(MERGING)[0].lines().nth(10), Some("10. Subject 10")); // (with their points, they don't fit)
        let fits = Fake::new(vec![reply(MERGING, "", r#"{"groups": []}"#)]);
        topics.merge(&fits).unwrap();
        assert_eq!(fits.asked(MERGING)[0].lines().nth(10), Some("10. Subject 10: two three four")); // (the last POINTS)
        let sorting = Fake::new(vec![answer("", &[])]);
        topics.ask(&sorting, &lines(&[(0.0, "Me", "Hello.")]), &[]).unwrap();
        let asked = sorting.asked(TOPICS);
        let known: Vec<&str> = asked[0].lines().collect();
        assert_eq!((known[1], known[2]), ("1. Subject 1", "2. Subject 2")); // by title only: a short prompt
        assert!(known[3].starts_with("3. Subject 3: point point"));
        assert_eq!(known[10], "10. Subject 10: three four");
    }

    #[test]
    fn an_update_is_due_after_a_while_or_once_a_lot_has_been_said() {
        let said = |count: usize| lines(&[(0.0, "Me", &"word ".repeat(count))]);
        assert!(!due(&[], 1000.0, false)); // nothing said: never
        assert!(!due(&said(9), 44.9, false));
        assert!(due(&said(1), 45.0, false)); // after MOST seconds, if anything has been said
        assert!(!due(&said(10), 19.9, false));
        assert!(due(&said(10), 20.0, false)); // after EVERY, once SOME words have
        assert!(!due(&said(9), 20.0, false));
        assert!(!due(&said(79), 0.0, false));
        assert!(due(&said(80), 0.0, false)); // as soon as WORDS have
        let both = lines(&[(0.0, "Me", "one two three four five"), (2.0, "You", "six seven eight nine ten")]);
        assert!(due(&both, 20.0, false)); // (the words of all the lines)
    }

    #[test]
    fn on_the_smaller_model_updates_are_three_times_as_far_apart() {
        let said = |count: usize| lines(&[(0.0, "Me", &"word ".repeat(count))]);
        assert!(!due(&said(1), 134.9, true));
        assert!(due(&said(1), 135.0, true));
        assert!(!due(&said(10), 59.9, true));
        assert!(due(&said(10), 60.0, true));
        assert!(!due(&said(239), 0.0, true));
        assert!(due(&said(240), 0.0, true));
    }

    #[test]
    fn what_was_said_since_is_sent_in_parts_when_it_does_not_all_fit() {
        let long: Vec<String> = (1..=4).map(|n| format!("Point {n}: {}", ["budget"; 30].join(" "))).collect(); // 32 words each
        let said: Vec<Line> = long.iter().enumerate().map(|(i, text)| Line::new(i as f64, "Me", text)).collect();
        // the prompt, the answer, the request around it, and two of them
        let room = (words(prompt()) + 1200 + 64 + 20 + 2 * 34) as u64;
        let model = Fake::with_context(vec![answer("budget", &[(0, "The budget", "Lots on the budget.", &[1])])], room);
        let mut topics = Topics::default();

        let (reply, n) = topics.ask(&model, &said, &[]).unwrap();

        assert_eq!(n, 2); // half of them: the rest are for next time
        let requests = model.requests.lock().unwrap();
        assert!(requests[0].user.contains(&long[1]) && !requests[0].user.contains(&long[2]));
        assert_eq!(requests[0].schema, Some(schema(2, 0))); // (and it can only answer about those)
        assert!(topics.apply(&said[..n], &reply));
        assert_eq!(topics.of.keys().copied().collect::<Vec<_>>(), [Key::Start(0.0)]);
    }

    #[test]
    fn if_even_one_line_does_not_fit_it_is_sent_without_the_lines_before_it() {
        let before = lines(&[(0.0, "Me", &["earlier"; 30].join(" "))]);
        let said = lines(&[(5.0, "Me", &["budget"; 30].join(" ")), (9.0, "Me", &["hiring"; 30].join(" "))]);
        let room = (words(prompt()) + 1200 + 64 + 20 + 34) as u64;
        let model = Fake::with_context(vec![answer("", &[])], room);

        let (_, n) = Topics::default().ask(&model, &said, &before).unwrap();

        let requests = model.requests.lock().unwrap();
        assert_eq!((n, requests.len()), (1, 1));
        assert!(requests[0].user.contains("1. Me: budget") && !requests[0].user.contains("hiring"));
        assert!(!requests[0].user.contains("(before)"));
    }

    #[test]
    fn only_the_last_few_lines_before_are_sent() {
        let before: Vec<Line> = (0..8).map(|i| Line::new(i as f64, "Me", &format!("Earlier {i}."))).collect();
        let model = Fake::new(vec![answer("", &[])]);

        Topics::default().ask(&model, &lines(&[(9.0, "Me", "Now.")]), &before).unwrap();

        let asked = model.asked(TOPICS);
        assert!(!asked[0].contains("Earlier 1.") && asked[0].contains("<transcript>\n(before) Me: Earlier 2.\n"));
    }

    #[test]
    fn the_model_can_only_give_numbers_that_exist() {
        let shape = schema(4, 2);
        let topic = &shape["properties"]["topics"]["items"]["properties"];
        assert_eq!(shape["properties"]["topics"]["maxItems"], 3);
        assert_eq!(topic["topic"], json!({"type": "integer", "minimum": 0, "maximum": 2}));
        assert_eq!(topic["lines"]["items"], json!({"type": "integer", "minimum": 1, "maximum": 4}));
        assert_eq!(merge_schema(5)["properties"]["groups"]["items"]["properties"]["topics"]["items"]["maximum"], 5);
    }

    #[test]
    fn saved_topics_read_and_write_as_the_file_has_them() {
        let saved = r##"{"topics": [{"title": "The budget", "points": ["Too high.", "Cut."], "colour": 0},
            {"title": "Hiring", "points": [], "colour": 5}], "of": [[0, 0], [2, 1], [12.5, 1], [3.0, 0]], "now": 1, "small": true}"##;
        let data: Value = serde_json::from_str(saved).unwrap();

        let topics = Topics::from_data(&data);

        assert_eq!(titles(&topics), ["The budget", "Hiring"]);
        assert_eq!((topics.topics[0].points.len(), topics.topics[1].colour, topics.now, topics.small), (2, 5, Some(1), true));
        assert_eq!((topics.of[&Key::Place(2)], topics.of[&Key::Start(12.5)]), (1, 1));
        assert_eq!(topics.people(&[Line::new(0usize, "Me", "Hm."), Line::new(2usize, "You", "Hm.")]), [["Me"], ["You"]]);
        let written = topics.data();
        assert_eq!(written["topics"], data["topics"]);
        assert_eq!((&written["now"], &written["small"]), (&data["now"], &data["small"]));
        // a paragraph's place is saved as a whole number, a stretch's start as the fraction it was read as
        assert_eq!(written["of"].to_string(), "[[0,0],[2,1],[3.0,0],[12.5,1]]");
        assert_eq!(Topics::from_data(&written), topics);
    }

    #[test]
    fn topics_with_nothing_saved_are_none() {
        assert_eq!(Topics::from_data(&json!({})), Topics::default());
        assert_eq!(Topics::from_data(&json!([1, 2])), Topics::default());
        assert_eq!(Topics::default().data(), json!({"topics": [], "of": [], "now": null, "small": false}));
        assert_eq!(Topics::default().current(), None);
    }

    #[test]
    fn a_place_and_a_start_of_the_same_number_are_one_key() {
        assert_eq!(Key::Place(2), Key::Start(2.0));
        assert!(Key::Place(2) < Key::Start(2.5) && Key::Start(2.5) < Key::Place(3));
        let mut of = BTreeMap::new();
        of.insert(Key::Start(2.0), 1);
        assert_eq!(of.get(&Key::from(2usize)), Some(&1));
        assert_eq!((Key::from_json(&json!(7)), Key::from_json(&json!(0.1)), Key::from_json(&json!("7"))), (Some(Key::Place(7)), Some(Key::Start(0.1)), None));
        assert_eq!((Key::Place(7).to_json().to_string(), Key::Start(7.0).to_json().to_string()), ("7".to_string(), "7.0".to_string()));
    }
}
