//! A live summary of a conversation while it's transcribed: what it's about, what was discussed (and who
//! thought what), what was agreed, the action points and what's still open; a little more than an executive
//! summary, so everyone leaves with the same understanding.
//!
//! Every EVERY seconds (once enough has been said since) the refinement model gets the summary so far, the
//! topics' titles so far (topics.rs) and what was said since, and writes the whole summary again, updated: so it
//! changes as the conversation does, without the model having to read all of it each time: quick, and a little
//! rough (it hasn't heard where things went).
//!
//! Meanwhile, every SLICE words, that slice of the conversation is summarised on its own, from all of it. When
//! it's stopped there's a final pass, careful: from the whole transcript if it's short enough, else from the
//! slices' summaries, merged (the rest summarised as a slice first). So the final summary has read everything
//! that was said, once, however long the call: a rolling summary alone, rewritten a hundred times, drops and
//! blurs things, and the whole of a long call (or every topic's points, which is what overflowed before)
//! doesn't fit the model's context. If the slices' summaries don't fit either, the earliest are condensed into
//! one first, as often as it takes. Nothing is sent that doesn't leave room for the answer (Model::fits), and
//! an answer that was cut off isn't taken (Wrong::Cut): the summary stays as it was.
//! The prompt is the user's to change (Refinements → Live summary; kept in summary.txt in the data folder);
//! slices and the merge use it too, with what they're for said in the request.
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::llm::Model;
use crate::topics::{Failed, Key, Line, SLOWER, Topics, words};
use crate::{paths, prompts, store};

pub const EVERY: f64 = 30.0; // seconds between updates, so it keeps up (3-7 s each on the larger model), and a final pass at the end
pub const WORDS: usize = 30; // said since the last update, for another to be worth it
pub const WHOLE: usize = 3500; // words: a transcript this long or shorter is read whole for the final pass (within the model's context)
pub const SLICE: usize = 1500; // words: a slice of the conversation summarised on its own (about 2,000 tokens to read)
pub const SLICE_WORDS: usize = 300; // a slice's summary at most, in words (asked for: 9B wrote 330-440 words of 1,500), and in
pub const PART: u64 = 1000; // tokens (so it stops)
pub const ANSWER: u64 = 2000; // tokens: the whole summary at most (asked for in at most WORDS_MOST words: models write over)
pub const WORDS_MOST: usize = 1000;

/// The built-in prompt, which the user's own starts from.
pub fn default_prompt() -> &'static str {
    prompts::load("summary")
}

/// Where the user's own prompt is kept.
pub fn prompt_file() -> PathBuf {
    paths::data().join("summary.txt")
}

/// The prompt: the user's own, or the built-in one.
pub fn prompt() -> String {
    prompt_in(&prompt_file())
}

/// Keep the user's prompt (or, if it's the default again, go back to following the default).
pub fn save_prompt(text: &str) -> io::Result<()> {
    save_prompt_in(&prompt_file(), text)
}

fn prompt_in(file: &Path) -> String {
    let own = store::read_text(file);
    if own.is_empty() { default_prompt().to_string() } else { own }
}

fn save_prompt_in(file: &Path, text: &str) -> io::Result<()> {
    if text.trim() != default_prompt().trim() {
        return store::write_text(file, &format!("{}\n", text.trim()));
    }
    match std::fs::remove_file(file) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// A slice of the conversation summarised on its own: until: the key of its last line; text: its summary.
#[derive(Clone, Debug, PartialEq)]
pub struct Slice {
    pub until: Key,
    pub text: String,
}

/// text: the summary so far (Markdown), "" until there is one; read: the keys of the lines it has read (lines as
/// topics.rs has them, in order); is_final: whether it's the final pass's; slices: the slices summarised so far,
/// in order; waiting: when (seconds since 1970) its call stopped, while its final pass is still to do, else
/// None. slice and whole are SLICE and WHOLE, unless a test of a long conversation makes them smaller.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub text: String,
    pub read: BTreeSet<Key>,
    pub is_final: bool,
    pub slices: Vec<Slice>,
    pub waiting: Option<f64>,
    pub slice: usize,
    pub whole: usize,
}

impl Default for Summary {
    fn default() -> Self {
        Self { text: String::new(), read: BTreeSet::new(), is_final: false, slices: Vec::new(), waiting: None, slice: crate::pace::pace().summary_slice, whole: crate::pace::pace().summary_whole }
    }
}

/// What was said, a line each, as the model is given it.
fn said(lines: &[Line]) -> String {
    lines.iter().map(|line| format!("{}: {}\n", line.who, line.text)).collect()
}

fn count(lines: &[Line]) -> usize {
    lines.iter().map(|line| words(&line.text)).sum()
}

/// The slices' summaries, numbered, as the model is given them.
fn parts(slices: &[Slice]) -> String {
    slices.iter().enumerate().map(|(n, slice)| format!("Part {}:\n{}", n + 1, slice.text)).collect::<Vec<_>>().join("\n\n")
}

/// The lines after the last of slices.
fn unsliced(lines: &[Line], slices: &[Slice]) -> Vec<Line> {
    lines.iter().filter(|line| slices.last().is_none_or(|last| line.key > last.until)).cloned().collect()
}

impl Summary {
    /// A summary as it was saved (data(), or a "* summary.json" file), or None if that isn't one.
    pub fn from_data(data: &Value) -> Option<Self> {
        let slices = data["slices"].as_array().into_iter().flatten().filter_map(|slice| {
            Some(Slice { until: Key::from_json(&slice["until"])?, text: slice["text"].as_str()?.to_string() })
        });
        Some(Self {
            text: data.get("text")?.as_str()?.to_string(),
            is_final: data["final"].as_bool().unwrap_or(false),
            slices: slices.collect(),
            waiting: data["waiting"].as_f64(),
            ..Self::default()
        })
    }

    /// One with no summary yet, whose call stopped at waiting (its final pass is still to do).
    pub fn waiting_since(waiting: f64) -> Self {
        Self { waiting: Some(waiting), ..Self::default() }
    }

    /// The summary, to save.
    pub fn data(&self) -> Value {
        let slices: Vec<Value> = self.slices.iter().map(|slice| json!({"until": slice.until.to_json(), "text": slice.text})).collect();
        let mut data = json!({"text": self.text, "final": self.is_final, "slices": slices});
        if let Some(waiting) = self.waiting.filter(|waiting| *waiting != 0.0) {
            data["waiting"] = json!(waiting);
        }
        data
    }

    /// The lines it hasn't read yet.
    pub fn new(&self, lines: &[Line]) -> Vec<Line> {
        lines.iter().filter(|line| !self.read.contains(&line.key)).cloned().collect()
    }

    /// Whether to update: lines are all the lines so far; since: seconds since the last update; slow: on the
    /// smaller model, on the CPU (topics::SLOWER times as long between).
    pub fn due(&self, lines: &[Line], since: f64, slow: bool) -> bool {
        since >= crate::pace::pace().summary_every * (if slow { SLOWER } else { 1 }) as f64 && count(&self.new(lines)) >= crate::pace::pace().summary_words
    }

    /// The model's updated summary, from what was said since the last (slow). If it doesn't all fit, without
    /// the topics, then with only the latest of what was said (the slices have it all).
    pub fn ask(&self, model: &dyn Model, lines: &[Line], found: &Topics) -> Result<String, Failed> {
        let (system, mut new, mut listed) = (prompt(), self.new(lines), titles(found));
        loop {
            let so_far = if self.text.is_empty() { "(none yet)" } else { &self.text };
            let topics = if listed.is_empty() { String::new() } else { format!("The topics so far:\n{listed}\n\n") };
            let user = format!(
                "The summary so far:\n{so_far}\n\n{topics}What was said since the summary was written:\n<transcript>\n{}\
                 </transcript>\n\nReply with the whole summary, updated.",
                said(&new)
            );
            if model.fits(&system, &user, ANSWER)? || (listed.is_empty() && new.len() <= 1) {
                return Ok(model.write(&system, &user, ANSWER)?);
            }
            if !listed.is_empty() {
                listed.clear();
            } else {
                new.drain(..new.len() / 2);
            }
        }
    }

    /// The lines of the next slice to summarise, once SLICE words have been said that aren't in one; or None.
    pub fn slice_due(&self, lines: &[Line]) -> Option<Vec<Line>> {
        let part = self.part(&unsliced(lines, &self.slices));
        (count(&part) >= self.slice).then_some(part)
    }

    /// The first SLICE words' worth of lines (all of them, if there are fewer).
    pub fn part(&self, lines: &[Line]) -> Vec<Line> {
        let mut said = 0;
        let enough = lines.iter().position(|line| {
            said += words(&line.text);
            said >= self.slice
        });
        lines[..enough.map_or(lines.len(), |last| last + 1)].to_vec()
    }

    /// The summary of one slice, part (its lines), on its own (slow); the slice before it gives it context.
    pub fn ask_slice(&self, model: &dyn Model, part: &[Line]) -> Result<String, Failed> {
        slice_of(model, &prompt(), part, &self.slices)
    }

    /// Keep text, the summary of the slice part.
    pub fn take_slice(&mut self, part: &[Line], text: &str) {
        if let Some(last) = part.last() {
            self.slices.push(Slice { until: last.key, text: text.into() });
        }
    }

    /// The final summary, once the conversation has ended (slow), and the slices it was made from.
    pub fn ask_final(&self, model: &dyn Model, lines: &[Line]) -> Result<(String, Vec<Slice>), Failed> {
        let system = prompt();
        let whole = format!(
            "The conversation has ended. Here is all of it:\n<transcript>\n{}</transcript>\n\nWrite the final summary.",
            said(lines)
        );
        if count(lines) <= self.whole && model.fits(&system, &whole, ANSWER)? {
            return Ok((model.write(&system, &whole, ANSWER)?, self.slices.clone()));
        }
        let mut slices = self.slices.clone();
        loop {
            // what's been said since the last slice: a slice too
            let part = self.part(&unsliced(lines, &slices));
            let Some(last) = part.last() else { break };
            let text = slice_of(model, &system, &part, &slices)?;
            slices.push(Slice { until: last.key, text });
        }
        loop {
            let merge = format!(
                "The conversation has ended. Here are summaries of its parts, in order:\n\n{}\n\nWrite the final summary \
                 of the whole conversation from them: one bullet per subject, combining what the parts say about it, and \
                 keeping everything they say, in at most {WORDS_MOST} words.",
                parts(&slices)
            );
            if model.fits(&system, &merge, ANSWER)? || slices.len() < 2 {
                return Ok((model.write(&system, &merge, ANSWER)?, slices));
            }
            let half = (slices.len() / 2).max(2); // the earliest, condensed into one
            let combine = format!(
                "Here are summaries of consecutive parts of a conversation, in order:\n\n{}\n\nCombine them into one \
                 summary of these parts, in at most {} words.",
                parts(&slices[..half]),
                SLICE_WORDS * 2
            );
            let text = clean(&model.write(&system, &combine, PART * 2)?);
            if text.is_empty() {
                return Err(Failed::Answer("the model's answer isn't a summary of the parts".into()));
            }
            slices.splice(..half, [Slice { until: slices[half - 1].until, text }]);
        }
    }

    /// Take the model's summary of lines (and, final, the slices it was made from). Returns whether it was one.
    pub fn take(&mut self, reply: &str, lines: &[Line], is_final: bool, slices: Option<Vec<Slice>>) -> bool {
        let text = clean(reply);
        if text.is_empty() {
            crate::log!("summary: the model's answer isn't a summary: {}", reply.chars().take(100).collect::<String>());
            return false;
        }
        (self.text, self.is_final) = (text, is_final);
        self.read.extend(lines.iter().map(|line| line.key));
        if let Some(slices) = slices {
            self.slices = slices;
        }
        true
    }
}

/// The summary of the slice part, after slices, under the prompt system.
fn slice_of(model: &dyn Model, system: &str, part: &[Line], slices: &[Slice]) -> Result<String, Failed> {
    let before = slices.last().map_or(String::new(), |last| {
        format!("What the conversation was about before this part, in brief:\n{}\n\n", last.text)
    });
    let user = format!(
        "{before}This is part {} of a longer conversation:\n<transcript>\n{}</transcript>\n\nSummarise just this part, in \
         at most {SLICE_WORDS} words.",
        slices.len() + 1,
        said(part)
    );
    let text = clean(&model.write(system, &user, PART)?);
    if text.is_empty() {
        return Err(Failed::Answer("the model's answer isn't a summary of the part".into()));
    }
    Ok(text)
}

/// The topics' titles, a line each, as the model is given them.
pub fn titles(found: &Topics) -> String {
    found.topics.iter().map(|topic| format!("- {}", topic.title)).collect::<Vec<_>>().join("\n")
}

/// The summary in a reply: the Markdown, without anything around it (a fence, a preamble before its first
/// heading); "" if there's no heading in it.
pub fn clean(reply: &str) -> String {
    let mut text = reply.trim();
    if let Some(fenced) = text.strip_prefix("```") {
        let named = fenced.trim_start_matches(|c: char| c.is_alphanumeric() || c == '_');
        text = named.strip_prefix('\n').unwrap_or(text);
    }
    text = text.strip_suffix("\n```").unwrap_or(text);
    match text.find("## ") {
        Some(first) => text[first..].trim().to_string(),
        None => String::new(),
    }
}

/// What a line of the summary is, for how it's shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Heading,
    Bullet,
    Text,
}

/// text as Pango markup: what would be markup written out, and **this** in bold.
fn bold(text: &str) -> String {
    let escaped = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let (mut out, mut rest) = (String::new(), escaped.as_str());
    while let Some(open) = rest.find("**") {
        let inside = &rest[open + 2..];
        let first = inside.chars().next().map_or(0, char::len_utf8); // (something between them)
        let Some(close) = inside[first..].find("**").filter(|_| first > 0) else { break };
        out += &format!("{}<b>{}</b>", &rest[..open], &inside[..first + close]);
        rest = &inside[first + close + 2..];
    }
    out + rest
}

/// The summary's Markdown as lines of Pango markup, each a heading, a bullet or text.
pub fn markup_lines(text: &str) -> Vec<(Kind, String)> {
    let mut out = Vec::new();
    for line in text.lines().map(str::trim_end).filter(|line| !line.is_empty()) {
        let bullet = line.trim_start().strip_prefix(['-', '*', '•']).filter(|rest| rest.starts_with(char::is_whitespace));
        if line.starts_with('#') {
            out.push((Kind::Heading, bold(line.trim_start_matches('#').trim())));
        } else if let Some(rest) = bullet {
            out.push((Kind::Bullet, bold(rest.trim_start())));
        } else {
            out.push((Kind::Text, bold(line)));
        }
    }
    out
}

/// The summary as part of the transcript's Markdown (its headings a level down, under "## Summary").
pub fn markdown(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let down: Vec<String> = text.split('\n').map(|line| if line.starts_with("## ") { format!("#{line}") } else { line.to_string() }).collect();
    format!("\n## Summary\n\n{}\n", down.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::Wrong;
    use crate::topics::Topic;
    use crate::topics::stand_in::{Answer, Fake, Rule};

    const FIRST: &str = "## Overview\nThey're looking at the budget.\n## Action points\n- **Me:** cut the travel costs.";
    const LATER: &str = "## Overview\nThey're looking at the budget, then hiring.\n## Agreed\n- Hire a designer.";
    const FINAL: &str = "## Overview\nThey agreed the budget and to hire a designer.\n## Action points\n- **Speaker 1:** post the job.";
    const SINCE: &str = "Reply with the whole summary, updated."; // (asked for as the conversation goes on)
    const PART_OF: &str = "Summarise just this part"; // (asked of each slice)
    const MERGE: &str = "summaries of its parts"; // (the final pass of a long conversation)
    const COMBINE: &str = "Combine them"; // (the earliest slices, condensed)

    /// A rule: when the lines sent include text and the request user, the model answers with reply.
    fn rule(reply: &str, text: &'static str, user: &'static str) -> Rule {
        Rule { system: "", text, user, answer: Answer::Reply(reply.into()) }
    }

    fn lines(said: &[(f64, &str, &str)]) -> Vec<Line> {
        said.iter().map(|(start, who, text)| Line::new(*start, who, text)).collect()
    }

    fn topics(titles: &[&str]) -> Topics {
        let topics = titles.iter().map(|title| Topic { title: title.to_string(), ..Topic::default() }).collect();
        Topics { topics, ..Topics::default() }
    }

    /// A summary for which a slice is 5 words, and longer than that is a long conversation.
    fn sliced() -> Summary {
        Summary { slice: 5, whole: 5, ..Summary::default() }
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dictate-summary-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn the_first_summary_is_of_what_has_been_said_so_far() {
        let model = Fake::new(vec![rule(FIRST, "", "")]);
        let mut summary = Summary::default();
        let said = lines(&[(0.0, "Speaker 1", "Shall we look at the budget? I'll cut the travel costs.")]);

        let reply = summary.ask(&model, &said, &topics(&["The budget", "Travel"])).unwrap();
        assert!(summary.take(&reply, &said, false, None));

        assert_eq!((summary.text.as_str(), summary.is_final), (FIRST, false));
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests[0].user, "The summary so far:\n(none yet)\n\nThe topics so far:\n- The budget\n- Travel\n\n\
            What was said since the summary was written:\n<transcript>\nSpeaker 1: Shall we look at the budget? I'll cut the travel costs.\n\
            </transcript>\n\nReply with the whole summary, updated.");
        assert_eq!((requests[0].max_tokens, requests[0].schema.is_none()), (ANSWER, true));
        assert!(requests[0].system.contains("running summary of a meeting")); // the default prompt
    }

    #[test]
    fn it_is_kept_up_to_date_from_only_what_is_new() {
        let model = Fake::new(vec![rule(LATER, "hire", ""), rule(FIRST, "", "")]);
        let mut summary = Summary::default();
        let mut said = lines(&[(0.0, "Speaker 1", "Shall we look at the budget?")]);
        let reply = summary.ask(&model, &said, &Topics::default()).unwrap();
        summary.take(&reply, &said, false, None);

        said.push(Line::new(6.0, "Speaker 1", "And we need to hire a designer."));
        assert_eq!(summary.new(&said), said[1..]);
        let reply = summary.ask(&model, &said, &Topics::default()).unwrap();
        assert!(summary.take(&reply, &said, false, None));

        assert_eq!(summary.text, LATER);
        assert!(summary.new(&said).is_empty());
        let later = &model.asked(SINCE)[1];
        assert!(later.contains("hire a designer") && !later.contains("Shall we look"));
        assert!(later.starts_with(&format!("The summary so far:\n{FIRST}\n\nWhat was said since"))); // (no topics: none listed)
    }

    #[test]
    fn an_update_is_due_once_enough_has_been_said_since_the_last() {
        let mut summary = Summary::default();
        let mut said = lines(&[(0.0, "Me", &"word ".repeat(29))]);
        assert!(!summary.due(&said, 1000.0, false));
        said.push(Line::new(9.0, "You", "more"));
        assert!(summary.due(&said, 30.0, false));
        assert!(!summary.due(&said, 29.9, false));
        assert!(!summary.due(&said, 89.9, true)); // on the smaller model, three times as far apart
        assert!(summary.due(&said, 90.0, true));
        summary.take(FIRST, &said, false, None);
        said.push(Line::new(12.0, "You", &"word ".repeat(29)));
        assert!(!summary.due(&said, 1000.0, false)); // (only what it hasn't read counts)
    }

    #[test]
    fn when_it_does_not_all_fit_the_topics_go_first_then_the_earliest_of_what_was_said() {
        let said: Vec<Line> = (0..4).map(|i| Line::new(i as f64, "Me", &format!("Point {i}: {}", ["budget"; 30].join(" ")))).collect();
        let found = topics(&["One two three four five six seven eight nine ten"]);
        // the prompt, the answer, the request around it, and two of the lines (33 words each)
        let room = (words(&prompt()) + 2000 + 64 + 30 + 2 * 33) as u64;
        let model = Fake::with_context(vec![rule(FIRST, "", "")], room);

        assert_eq!(Summary::default().ask(&model, &said, &found).unwrap(), FIRST);

        let asked = model.asked(SINCE);
        assert_eq!(asked.len(), 1); // (nothing is sent that doesn't fit)
        assert!(!asked[0].contains("The topics so far"));
        assert!(!asked[0].contains("Point 1") && asked[0].contains("Me: Point 2") && asked[0].contains("Me: Point 3"));
    }

    #[test]
    fn a_short_conversations_final_pass_reads_all_of_it() {
        let model = Fake::new(vec![rule(FINAL, "", "has ended"), rule(FIRST, "", "")]);
        let mut summary = Summary::default();
        let said = lines(&[(0.0, "Speaker 1", "Shall we look at the budget?"), (5.0, "Me", "Yes.")]);
        summary.take(FIRST, &said[..1], false, None);

        let (reply, slices) = summary.ask_final(&model, &said).unwrap();
        assert!(summary.take(&reply, &said, true, Some(slices)));

        assert_eq!((summary.text.as_str(), summary.is_final, summary.slices.len()), (FINAL, true, 0));
        assert_eq!(model.asked("has ended"), ["The conversation has ended. Here is all of it:\n<transcript>\n\
            Speaker 1: Shall we look at the budget?\nMe: Yes.\n</transcript>\n\nWrite the final summary."]);
        assert_eq!(markdown(&summary.text), "\n## Summary\n\n### Overview\nThey agreed the budget and to hire a designer.\n\
            ### Action points\n- **Speaker 1:** post the job.\n");
    }

    #[test]
    fn a_long_conversation_is_summarised_a_slice_at_a_time_and_the_final_pass_merges_them() {
        let model = Fake::new(vec![
            rule("## Discussed\n- The budget.", "budget", PART_OF),
            rule("```markdown\n## Discussed\n- Hiring a designer.\n```", "designer", PART_OF),
            rule(FINAL, "", MERGE),
            rule(FIRST, "", ""),
        ]);
        let mut summary = sliced();
        let mut said = lines(&[(0.0, "Speaker 1", "Shall we look at")]);
        assert_eq!(summary.slice_due(&said), None); // (not 5 words yet)
        said.push(Line::new(2.0, "Speaker 1", "the budget today?"));
        said.push(Line::new(4.0, "Speaker 1", "And we need to"));

        let part = summary.slice_due(&said).unwrap();
        assert_eq!(part, said[..2]); // the first 5 words' worth of lines
        let text = summary.ask_slice(&model, &part).unwrap();
        summary.take_slice(&part, &text);
        assert_eq!(summary.slices, [Slice { until: Key::Start(2.0), text: "## Discussed\n- The budget.".into() }]);
        assert_eq!(summary.slice_due(&said), None); // (the next isn't 5 words yet)
        said.push(Line::new(6.0, "Speaker 1", "hire a designer soon."));

        let (reply, slices) = summary.ask_final(&model, &said).unwrap();
        assert!(summary.take(&reply, &said, true, Some(slices)));

        assert_eq!((summary.text.as_str(), summary.is_final), (FINAL, true));
        let merge = &model.asked(MERGE)[0];
        assert!(merge.contains("in order:\n\nPart 1:\n## Discussed\n- The budget.\n\nPart 2:\n## Discussed\n- Hiring a designer.\n\nWrite the final"));
        assert!(!merge.contains("Shall we look")); // from the slices' summaries, not the transcript
        let parts = model.asked(PART_OF);
        assert!(parts[0].starts_with("This is part 1 of a longer conversation:\n<transcript>\nSpeaker 1: Shall we look at\n"));
        assert!(parts[0].contains("budget") && !parts[0].contains("designer"));
        assert!(parts[1].starts_with("What the conversation was about before this part, in brief:\n## Discussed\n- The budget.\n\nThis is part 2 of"));
        assert!(parts[1].contains("designer") && !parts[1].contains("budget today"));
        let saved = summary.data();
        assert_eq!(saved["slices"], json!([{"until": 2.0, "text": "## Discussed\n- The budget."}, {"until": 6.0, "text": "## Discussed\n- Hiring a designer."}]));
    }

    #[test]
    fn if_the_parts_summaries_do_not_fit_together_the_earliest_are_condensed_first() {
        let long = format!("## Discussed\n- {}", ["word"; 300].join(" "));
        let said = lines(&[(0.0, "Me", "Shall we look at the budget today?"), (5.0, "Me", "And we need to hire a designer soon."), (9.0, "Me", "Then the office move next month.")]);
        let mut summary = sliced();
        for line in &said {
            summary.take_slice(std::slice::from_ref(line), &long);
        }
        // (3 parts don't fit, 2 do)
        let model = Fake::with_context(vec![rule("## Discussed\n- Earlier things.", "", COMBINE), rule(FINAL, "", MERGE)], words(&prompt()) as u64 + 2000 + 64 + 700);

        let (reply, slices) = summary.ask_final(&model, &said).unwrap();

        assert_eq!(reply, FINAL);
        let merge = &model.asked(MERGE)[0];
        assert!(merge.contains("Part 1:\n## Discussed\n- Earlier things.") && merge.contains(&format!("Part 2:\n{long}")));
        assert!(!merge.contains("Part 3:"));
        let combine = &model.asked(COMBINE)[0];
        assert!(combine.contains("Part 2:") && !combine.contains("Part 3:") && combine.ends_with("in at most 600 words."));
        assert_eq!(model.count(), 2); // (nothing is sent that doesn't fit)
        // the condensed one ends where the last of those it was made from did
        assert_eq!(slices.iter().map(|slice| slice.until).collect::<Vec<_>>(), [Key::Start(5.0), Key::Start(9.0)]);
        assert_eq!(summary.slices.len(), 3); // (as they were, until the answer is taken)
    }

    #[test]
    fn a_summary_cut_off_by_the_model_is_not_taken() {
        let model = Fake::new(vec![Rule { system: "", text: "hire", user: "", answer: Answer::Cut }, rule(FIRST, "", "")]);
        let mut summary = Summary::default();
        let mut said = lines(&[(0.0, "Speaker 1", "Shall we look at the budget?")]);
        let reply = summary.ask(&model, &said, &Topics::default()).unwrap();
        summary.take(&reply, &said, false, None);
        let before = summary.clone();
        said.push(Line::new(6.0, "Speaker 1", "And we need to hire a designer."));

        let asked = summary.ask(&model, &said, &Topics::default());

        assert!(matches!(asked, Err(Failed::Model(Wrong::Cut(_)))));
        assert!(matches!(summary.ask_final(&model, &said), Err(Failed::Model(Wrong::Cut(_)))));
        assert_eq!(summary, before); // the summary as it was
        assert_eq!(summary.new(&said), said[1..]); // (and what was said is still to be read)
    }

    #[test]
    fn an_answer_that_is_not_a_summary_is_not_taken() {
        let mut summary = Summary::default();
        let said = lines(&[(0.0, "Speaker 1", "Shall we look at the budget today?")]);
        summary.take(FIRST, &[], false, None);

        assert!(!summary.take("Sorry, I can't summarise that.", &said, true, Some(vec![])));

        assert_eq!((summary.text.as_str(), summary.is_final, summary.read.len()), (FIRST, false, 0));
        let model = Fake::new(vec![rule("No headings here.", "", "")]);
        assert!(matches!(sliced().ask_slice(&model, &said), Err(Failed::Answer(_))));
        assert!(matches!(sliced().ask_final(&model, &[said[0].clone(), said[0].clone()]), Err(Failed::Answer(_))));
        let failing = Fake::new(vec![Rule { system: "", text: "", user: "", answer: Answer::Error }]);
        assert!(matches!(sliced().ask_slice(&failing, &said), Err(Failed::Model(Wrong::Server(_)))));
    }

    #[test]
    fn the_summary_is_the_markdown_in_the_reply_without_what_is_around_it() {
        assert_eq!(clean(FIRST), FIRST);
        assert_eq!(clean(&format!("  ```markdown\n{FIRST}\n```\n")), FIRST);
        assert_eq!(clean(&format!("```\n{FIRST}\n```")), FIRST);
        assert_eq!(clean(&format!("Here is the summary:\n\n{FIRST}\n")), FIRST);
        assert_eq!(clean("They talked about the budget."), "");
        assert_eq!(clean(""), "");
    }

    #[test]
    fn the_summary_is_shown_as_headings_bullets_and_text() {
        let shown = markup_lines("## Overview\nBudget & <hiring>.\n\n### Action points  \n- **Me:** cut **travel** costs.\n  * Post the job\n• Done\n**Note** this\n- \n2 ** 3");
        assert_eq!(shown, [
            (Kind::Heading, "Overview".to_string()),
            (Kind::Text, "Budget &amp; &lt;hiring&gt;.".to_string()),
            (Kind::Heading, "Action points".to_string()),
            (Kind::Bullet, "<b>Me:</b> cut <b>travel</b> costs.".to_string()),
            (Kind::Bullet, "Post the job".to_string()),
            (Kind::Bullet, "Done".to_string()),
            (Kind::Text, "<b>Note</b> this".to_string()),
            (Kind::Text, "-".to_string()),
            (Kind::Text, "2 ** 3".to_string()),
        ]);
        assert_eq!(bold("****"), "****");
        assert_eq!(bold("**é** and *****"), "<b>é</b> and <b>*</b>");
    }

    #[test]
    fn in_the_transcript_the_summary_goes_under_its_own_heading() {
        assert_eq!(markdown(""), "");
        assert_eq!(markdown("## Overview\nAll of it.\n### Deeper\n## Agreed\n- This."), "\n## Summary\n\n### Overview\nAll of it.\n### Deeper\n### Agreed\n- This.\n");
    }

    #[test]
    fn the_users_own_prompt_is_used_until_it_is_the_default_again() {
        let file = folder("prompt").join("summary.txt");
        assert_eq!(prompt_in(&file), default_prompt());

        save_prompt_in(&file, "  Summarise it like a ship's log.\n\n").unwrap();
        assert_eq!(store::read_text(&file), "Summarise it like a ship's log.\n");
        assert_eq!(prompt_in(&file), "Summarise it like a ship's log.\n");

        save_prompt_in(&file, &format!("{}\n\n", default_prompt())).unwrap();
        assert!(!file.exists()); // back to following the default
        save_prompt_in(&file, default_prompt()).unwrap(); // (nothing to go back from)
        assert_eq!(prompt_in(&file), default_prompt());
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_saved_summary_reads_and_writes_as_the_file_has_it() {
        let saved = json!({"text": FINAL, "final": true, "slices": [{"until": 61.25, "text": "## Discussed\n- A."}, {"until": 3, "text": "## Discussed\n- B."}]});

        let summary = Summary::from_data(&saved).unwrap();

        assert_eq!((summary.text.as_str(), summary.is_final, summary.waiting), (FINAL, true, None));
        assert_eq!(summary.slices[0], Slice { until: Key::Start(61.25), text: "## Discussed\n- A.".into() });
        assert_eq!(summary.data(), saved);
        assert_eq!(summary.data()["slices"][1]["until"].to_string(), "3"); // (a whole number stays one)
        assert_eq!(Summary::from_data(&json!({"text": FINAL, "final": true})).unwrap().text, FINAL);
        assert_eq!(Summary::from_data(&json!({"final": true})), None);
        assert_eq!(Summary::from_data(&json!("text")), None);
    }

    #[test]
    fn a_summary_still_to_be_written_is_saved_as_waiting() {
        let waiting = Summary::waiting_since(1795000000.5);
        assert_eq!(waiting.data(), json!({"text": "", "final": false, "slices": [], "waiting": 1795000000.5}));
        assert_eq!(Summary::from_data(&waiting.data()), Some(waiting));
        assert_eq!(Summary::default().data(), json!({"text": "", "final": false, "slices": []}));
    }

    #[test]
    fn a_saved_transcripts_lines_after_its_last_slice_are_summarised_as_slices_too() {
        // (a saved transcript's lines are keyed by when their paragraphs started; its slices end at stretches' starts)
        let said = lines(&[(0.0, "Me", "one two three four five"), (10.0, "You", "six seven eight nine ten"), (20.0, "Me", "eleven"), (30.0, "You", "twelve")]);
        let mut summary = sliced();
        summary.slices.push(Slice { until: Key::Start(4.5), text: "## Discussed\n- The first.".into() });
        let model = Fake::new(vec![rule("## Discussed\n- More.", "", PART_OF), rule(FINAL, "", MERGE)]);

        let (_, slices) = summary.ask_final(&model, &said).unwrap();

        let parts = model.asked(PART_OF);
        assert_eq!(parts.len(), 2);
        assert!(parts[0].contains("This is part 2") && parts[0].contains("six seven") && !parts[0].contains("one two") && !parts[0].contains("eleven"));
        assert!(parts[1].contains("This is part 3") && parts[1].contains("Me: eleven\nYou: twelve\n"));
        assert_eq!(slices.iter().map(|slice| slice.until).collect::<Vec<_>>(), [Key::Start(4.5), Key::Start(10.0), Key::Start(30.0)]);
    }
}
