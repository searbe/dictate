//! What the local model does to a dictation before it's pasted: cleanup (always first), then a refinement.
//!
//! Each is a pass through the model (llm.rs) under the user's prompt (refinements.rs), behind the guard so a
//! message is refined rather than answered. A result that looks wrong (suspicious()) is thrown away, and the
//! text is used as it was: a dictation is never lost to the model.
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use crate::llm::{Model, Wrong};
use crate::refinements::{self, Refinement};
use crate::prompts;

const TIMEOUT: Duration = Duration::from_secs(60); // to wait for the model's answer

/// What every prompt starts with: refine the message, don't answer it.
pub fn guard() -> &'static str {
    prompts::load("guard")
}

/// The default cleanup pass, always applied first. data: the data folder, where the user's cleanup prompt and
/// vocabulary are. app is the focused window, for context ("": unknown).
pub fn cleanup(model: &dyn Model, data: &Path, text: &str, app: &str) -> String {
    run(model, text, &cleanup_prompt(data), true, app)
}

/// The user's cleanup prompt, with their vocabulary.
pub fn cleanup_prompt(data: &Path) -> String {
    let mut prompt = refinements::load(data).cleanup;
    let vocab = refinements::load_vocab(data);
    let vocab: Vec<String> = vocab.lines().map(str::trim).filter(|word| !word.is_empty()).map(|word| format!("- {word}")).collect();
    if !vocab.is_empty() {
        prompt += "\n\nNames and terms the speaker uses. Prefer these spellings, and fix similar-sounding mis-hearings of them:\n";
        prompt += &vocab.join("\n");
    }
    prompt
}

/// A refinement, applied to already cleaned-up text.
pub fn apply(model: &dyn Model, text: &str, refinement: &Refinement, app: &str) -> String {
    run(model, text, &refinement.prompt, false, app)
}

/// Refine text with prompt; falls back to text on any problem.
fn run(model: &dyn Model, text: &str, prompt: &str, strict: bool, app: &str) -> String {
    let out = match complete(model, text, prompt, app) {
        Ok(out) => out,
        Err(Wrong::Server(err) | Wrong::Cut(err)) => {
            crate::log!("refine: refining failed: {err}");
            return text.to_string();
        }
    };
    if let Some(problem) = suspicious(text, &out, strict) {
        crate::log!("refine: output rejected ({problem}), keeping input: {out}");
        return text.to_string();
    }
    out
}

/// The raw model output for text under prompt (waits for the model to finish loading).
pub fn complete(model: &dyn Model, text: &str, prompt: &str, app: &str) -> Result<String, Wrong> {
    let mut system = format!("{}{prompt}", guard());
    if !app.is_empty() {
        system += &format!("\n\n(Context: the message is being typed into this window: {app})");
    }
    let max_tokens = text.chars().count() as u64 + 200;
    model.chat(&system, &format!("<transcript>\n{text}\n</transcript>"), max_tokens, 0.0, None, TIMEOUT, true)
}

const NUMBERS: [&str; 46] = [
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve",
    "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen", "twenty", "thirty", "forty",
    "fifty", "sixty", "seventy", "eighty", "ninety", "hundred", "thousand", "million", "billion", "first", "second",
    "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth", "eleventh", "twelfth",
    "hundredth", "thousandth",
];

/// Whether a word is a number: in figures ("99", "10:1", "50/50", "3rd") or spelt out ("ninety", "fifteenth").
fn number(word: &str) -> bool {
    let figures = |word: &str| {
        word.starts_with(|c: char| c.is_ascii_digit()) && word.chars().all(|c| c.is_ascii_digit() || ",.:/".contains(c))
    };
    let ends = |end: &str| word.strip_suffix(end).is_some_and(|start| !start.is_empty() && start.chars().all(|c| c.is_ascii_alphanumeric()));
    figures(word)
        || ["st", "nd", "rd", "th"].iter().any(|end| word.strip_suffix(end).is_some_and(figures))
        || NUMBERS.contains(&word)
        || ends("teenth")
        || ends("tieth")
}

/// s's words, with numbers however written ("ninety-nine percent", "99%") as one "#" each run of them, so
/// cleanup writing a number in figures doesn't count as changing the words.
fn words(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.to_lowercase().replace('%', " percent").chars().collect();
    let letter = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '\'';
    let mut words: Vec<String> = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        if !letter(chars[at]) {
            at += 1;
            continue;
        }
        let start = at;
        while at < chars.len() && letter(chars[at]) {
            at += 1;
        }
        // and figures joined to it by one mark: 1,000 3.5 10:1 50/50
        while at + 1 < chars.len() && ",.:/".contains(chars[at]) && chars[at + 1].is_ascii_digit() {
            at += 1;
            while at < chars.len() && chars[at].is_ascii_digit() {
                at += 1;
            }
        }
        let word: String = chars[start..at].iter().collect();
        if !number(&word) {
            words.push(word);
        } else if words.last().is_none_or(|last| last != "#") {
            words.push("#".into());
        }
    }
    words
}

/// The longest run of words that a[alo..ahi] and b[blo..bhi] share: (where in a, where in b, how long); the
/// earliest in a, then in b, of those as long.
fn longest(a: &[String], places: &HashMap<&str, Vec<usize>>, alo: usize, ahi: usize, blo: usize, bhi: usize) -> (usize, usize, usize) {
    let (mut best_a, mut best_b, mut best) = (alo, blo, 0);
    let mut runs: HashMap<usize, usize> = HashMap::new(); // where a run ends in b: how long it is so far
    for i in alo..ahi {
        let mut new_runs = HashMap::new();
        for &j in places.get(a[i].as_str()).into_iter().flatten() {
            if j < blo {
                continue;
            }
            if j >= bhi {
                break;
            }
            let run = j.checked_sub(1).and_then(|before| runs.get(&before)).copied().unwrap_or(0) + 1;
            new_runs.insert(j, run);
            if run > best {
                (best_a, best_b, best) = (i + 1 - run, j + 1 - run, run);
            }
        }
        runs = new_runs;
    }
    (best_a, best_b, best)
}

/// How alike two lists of words are, 0 to 1: twice the words in the runs they share, over the words in both.
/// The runs are found as Python's difflib.SequenceMatcher (autojunk off) finds them - the longest first, then
/// the same again on each side of it - so the thresholds mean what they did there.
fn alike(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let mut places: HashMap<&str, Vec<usize>> = HashMap::new();
    for (j, word) in b.iter().enumerate() {
        places.entry(word.as_str()).or_default().push(j);
    }
    let (mut shared, mut todo) = (0, vec![(0, a.len(), 0, b.len())]);
    while let Some((alo, ahi, blo, bhi)) = todo.pop() {
        let (i, j, run) = longest(a, &places, alo, ahi, blo, bhi);
        if run == 0 {
            continue;
        }
        shared += run;
        if alo < i && blo < j {
            todo.push((alo, i, blo, j));
        }
        if i + run < ahi && j + run < bhi {
            todo.push((i + run, ahi, j + run, bhi));
        }
    }
    2.0 * shared as f64 / (a.len() + b.len()) as f64
}

/// Whether cleanup cutting before to after is the speaker correcting themselves ("send it to John, actually, no,
/// send it to Sarah"), which can drop more than half: they said a correction word, and the answer is made of
/// their words, only fewer (not an answer of its own), and not almost nothing.
fn corrected(before: &[String], after: &[String]) -> bool {
    const SIGNALS: [&str; 6] = ["actually", "no", "sorry", "wait", "rather", "scratch"];
    let signalled = before.iter().any(|word| SIGNALS.contains(&word.as_str()))
        || before.windows(2).any(|pair| pair[0] == "i" && pair[1] == "mean");
    let said: HashSet<&String> = before.iter().collect();
    let theirs = after.iter().filter(|word| said.contains(word)).count() as f64;
    signalled && !after.is_empty() && theirs >= 0.9 * after.len() as f64
        && after.join(" ").len() as f64 >= 0.2 * before.join(" ").len() as f64
}

/// Why out looks like the model rewrote, cut or answered the message instead of refining it, or None.
/// strict: for cleanup, which changes little; a refinement may reshape the text.
pub fn suspicious(text: &str, out: &str, strict: bool) -> Option<&'static str> {
    if out.is_empty() {
        return Some("empty");
    }
    if text.contains('?') && !out.contains('?') {
        return Some("lost the questions");
    }
    let (before, after) = (words(text), words(out));
    if (after.join(" ").len() as f64) < before.join(" ").len() as f64 / 2.0 && !(strict && corrected(&before, &after)) {
        return Some("cut by over half");
    }
    if out.contains('[') && !text.contains('[') {
        return Some("added a placeholder");
    }
    let kept: HashSet<&String> = after.iter().collect();
    if !strict && (before.iter().filter(|word| kept.contains(word)).count() as f64) < 0.6 * before.len() as f64 {
        return Some("reworded too much"); // refinements reshape text, but should keep most of the speaker's words
    }
    // compare words, not characters: on long texts a character matcher makes near-copies score low
    if strict && alike(&before, &after) < 0.4 {
        return Some("changed too much for cleanup");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use serde_json::Value;

    use crate::refinements::{RemoteDefault, Refinements};

    /// What a stand-in model does when a rule matches.
    enum Do {
        Reply(&'static str),
        Upper,  // the transcript in capitals, so we can tell
        Error,  // the server can't be reached
        Cut,    // the answer stopped at max_tokens
    }

    /// A stand-in for the model: the first rule whose words are in the system prompt and the transcript says
    /// what it answers; with none, the transcript as it is. Keeps what it was asked.
    #[derive(Default)]
    struct Fake {
        rules: Vec<(&'static str, &'static str, Do)>, // (in the system prompt, in the transcript, what to do)
        asked: Mutex<Vec<(String, String, u64, f64, bool)>>, // (system, user, max_tokens, temperature, hold)
    }

    impl Fake {
        fn rules(rules: Vec<(&'static str, &'static str, Do)>) -> Self {
            Self { rules, asked: Mutex::default() }
        }

        fn systems(&self) -> Vec<String> {
            self.asked.lock().unwrap().iter().map(|asked| asked.0.clone()).collect()
        }
    }

    impl Model for Fake {
        fn chat(&self, system: &str, user: &str, max_tokens: u64, temperature: f64, schema: Option<&Value>, _timeout: Duration, hold: bool) -> Result<String, Wrong> {
            assert!(schema.is_none());
            self.asked.lock().unwrap().push((system.into(), user.into(), max_tokens, temperature, hold));
            let text = user.trim_start_matches("<transcript>\n").trim_end_matches("\n</transcript>");
            match self.rules.iter().find(|(prompt, said, _)| system.contains(prompt) && text.contains(said)) {
                None => Ok(text.to_string()),
                Some((_, _, Do::Reply(reply))) => Ok(reply.to_string()),
                Some((_, _, Do::Upper)) => Ok(text.to_uppercase()),
                Some((_, _, Do::Error)) => Err(Wrong::Server("connection refused".into())),
                Some((_, _, Do::Cut)) => Err(Wrong::Cut("the answer was cut off after 211 tokens".into())),
            }
        }

        fn fits(&self, _system: &str, _user: &str, _max_tokens: u64) -> Result<bool, Wrong> {
            Ok(true)
        }

        fn mode(&self) -> Option<String> {
            Some("cpu".into())
        }
    }

    /// A data folder whose cleanup prompt is just a marker, with this vocabulary.
    fn folder(name: &str, vocab: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dictate-refine-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        refinements::save(&folder, &Refinements { cleanup: "CLEANUP".into(), refinements: vec![], remote_default: RemoteDefault::Same }).unwrap();
        if !vocab.is_empty() {
            crate::store::write_text(&refinements::vocab_file(&folder), vocab).unwrap();
        }
        folder
    }

    fn chat() -> Refinement {
        Refinement { name: "Chat".into(), key: "c".into(), apps: String::new(), prompt: "REFINEMENT:Chat".into(), default: true }
    }

    fn list(words: &str) -> Vec<String> {
        words.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn vocabulary_is_given_to_the_model_for_cleanup() {
        let data = folder("vocab", "ProjectWobble\n\n  main (the Git branch; often mis-heard as \"Maine\")\n");
        let model = Fake::default();
        cleanup(&model, &data, "merge it into Maine", "");
        let system = &model.systems()[0];
        assert!(system.ends_with(
            "CLEANUP\n\nNames and terms the speaker uses. Prefer these spellings, and fix similar-sounding \
             mis-hearings of them:\n- ProjectWobble\n- main (the Git branch; often mis-heard as \"Maine\")"
        ), "{system}");
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn with_no_vocabulary_the_cleanup_prompt_is_as_it_was_written() {
        let data = folder("plain", "");
        assert_eq!(cleanup_prompt(&data), "CLEANUP");
        crate::store::write_text(&refinements::vocab_file(&data), "\n  \n").unwrap();
        assert_eq!(cleanup_prompt(&data), "CLEANUP");
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_model_is_told_which_window_the_text_is_for() {
        let data = folder("window", "");
        let model = Fake::default();
        cleanup(&model, &data, "hello team", "general - Acme - Slack (Slack)");
        apply(&model, "hello team", &chat(), "");
        let systems = model.systems();
        assert!(systems[0].ends_with("\n\n(Context: the message is being typed into this window: general - Acme - Slack (Slack))"));
        assert!(systems[1].ends_with("REFINEMENT:Chat")); // (no window known: nothing said of it)
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_model_is_asked_behind_the_guard_with_the_message_marked_as_a_transcript() {
        let model = Fake::default();
        assert_eq!(complete(&model, "héllo team", "Be brief", "").unwrap(), "héllo team");
        let asked = model.asked.lock().unwrap();
        let (system, user, max_tokens, temperature, hold) = &asked[0];
        assert_eq!(*system, format!("{}Be brief", guard()));
        assert!(system.starts_with("You refine dictated speech."));
        assert_eq!(user, "<transcript>\nhéllo team\n</transcript>");
        assert_eq!(*max_tokens, 210); // room for the message (10 letters) and 200 more
        assert_eq!(*temperature, 0.0);
        assert!(*hold); // a dictation: the model is kept loaded until it's pasted
    }

    #[test]
    fn a_model_answering_the_message_instead_of_refining_it_is_ignored() {
        let data = folder("answer", "");
        let model = Fake::rules(vec![("CLEANUP", "", Do::Reply("The capital of France is Paris."))]);
        let said = "can you tell me what the capital of France is?";
        assert_eq!(cleanup(&model, &data, said, ""), said);
        assert_eq!(suspicious(said, "The capital of France is Paris.", true), Some("lost the questions"));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn an_empty_or_placeholder_answer_is_ignored() {
        let data = folder("empty", "");
        let model = Fake::rules(vec![
            ("CLEANUP", "first", Do::Reply("")),
            ("CLEANUP", "second", Do::Reply("Hi [Name], see you at the second meeting.")),
        ]);
        assert_eq!(cleanup(&model, &data, "first meeting is at nine", ""), "first meeting is at nine");
        assert_eq!(cleanup(&model, &data, "hi see you at the second meeting", ""), "hi see you at the second meeting");
        assert_eq!(suspicious("first meeting is at nine", "", true), Some("empty"));
        assert_eq!(suspicious("hi see you at the second meeting", "Hi [Name], see you at the second meeting.", true), Some("added a placeholder"));
        assert_eq!(suspicious("see [1] for more", "See [1] for more.", true), None); // (the speaker's own bracket)
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_refinement_that_rewrites_too_much_is_ignored_but_cleanup_is_kept() {
        let data = folder("reworded", "");
        let model = Fake::rules(vec![
            ("CLEANUP", "", Do::Reply("Running ten minutes late, sorry.")),
            ("REFINEMENT:Chat", "", Do::Reply("Something else entirely happened today.")),
        ]);
        let cleaned = cleanup(&model, &data, "running ten minutes late sorry", "");
        assert_eq!(cleaned, "Running ten minutes late, sorry.");
        assert_eq!(apply(&model, &cleaned, &chat(), ""), "Running ten minutes late, sorry.");
        assert_eq!(suspicious(&cleaned, "Something else entirely happened today.", false), Some("reworded too much"));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_refinement_may_reshape_the_text_where_cleanup_may_not() {
        let said = "tell the team the release is moving to friday because the tests are failing";
        let reshaped = "Team, heads up: because the tests are failing, the release is moving to Friday.";
        assert_eq!(suspicious(said, reshaped, false), None);
        let model = Fake::rules(vec![("REFINEMENT:Chat", "", Do::Upper)]);
        assert_eq!(apply(&model, "see you soon", &chat(), ""), "SEE YOU SOON");
        // cleanup that says something else in as many words
        assert_eq!(suspicious("pick up the milk on your way home", "The weather is lovely in Lisbon today.", true), Some("changed too much for cleanup"));
        // and a refinement keeping under 6 words in 10
        assert_eq!(suspicious("one two three four five", "one two three", false), None); // (numbers are one word)
        assert_eq!(suspicious("alpha beta gamma delta epsilon", "alpha beta gamma zeta eta", false), None);
        assert_eq!(suspicious("alpha beta gamma delta epsilon", "alpha beta theta zeta eta", false), Some("reworded too much"));
    }

    #[test]
    fn an_answer_cut_to_under_half_is_ignored() {
        let said = "so the plan is we meet at the station and then walk over to the restaurant together";
        assert_eq!(suspicious(said, "So the plan is we meet.", true), Some("cut by over half"));
        assert_eq!(suspicious(said, "So the plan is we meet.", false), Some("cut by over half"));
        assert_eq!(suspicious(said, "The plan: we meet at the station, then walk to the restaurant together.", true), None);
    }

    #[test]
    fn cleanup_keeping_only_what_the_speaker_corrected_themselves_to_is_kept() {
        // (the real models' answers: thrown away, the dictation was pasted with the correction still in it)
        let corrected = [
            ("send the invoice to John, actually, no, send it to Sarah", "Send the invoice to Sarah."),
            ("I'll do it tomorrow, scratch that, I'll do it today", "I'll do it today."),
            ("ask him to call me I mean ask her to call me", "Ask her to call me."),
            ("the build is broken wait no the tests are broken", "The tests are broken."),
        ];
        for (said, cleaned) in corrected {
            assert_eq!(suspicious(said, cleaned, true), None, "{said}");
        }
        // a refinement still may not cut it so far, and nor may cleanup without a correction
        assert_eq!(suspicious(corrected[0].0, corrected[0].1, false), Some("cut by over half"));
        let plain = "so the plan is we meet at the station and then walk over to the restaurant together";
        assert_eq!(suspicious(plain, "So the plan is we meet.", true), Some("cut by over half"));
    }

    #[test]
    fn an_answer_is_not_taken_for_a_correction() {
        // words of its own, or almost nothing left
        let said = "what's the capital of France, no wait, of Spain, can you tell me";
        assert_eq!(suspicious(said, "Madrid.", true), Some("cut by over half"));
        assert_eq!(suspicious("tell me if it works or not, actually no, just fix it please", "Fix it.", true), Some("cut by over half"));
    }

    #[test]
    fn cleanup_writing_numbers_in_figures_is_not_taken_for_changing_too_much() {
        let data = folder("figures", "");
        let model = Fake::rules(vec![("CLEANUP", "fifty", Do::Reply("10:1 and 50/50.")), ("CLEANUP", "percent", Do::Reply("99%"))]);
        assert_eq!(cleanup(&model, &data, "ten to one and fifty fifty", ""), "10:1 and 50/50.");
        assert_eq!(cleanup(&model, &data, "ninety-nine percent", ""), "99%");
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn if_the_model_fails_the_transcript_is_still_used() {
        let data = folder("fails", "");
        let model = Fake::rules(vec![("CLEANUP", "", Do::Error), ("REFINEMENT:Chat", "", Do::Error)]);
        assert_eq!(cleanup(&model, &data, "still works", ""), "still works");
        assert_eq!(apply(&model, "still works", &chat(), ""), "still works");
        assert!(matches!(complete(&model, "still works", "CLEANUP", ""), Err(Wrong::Server(_))));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_cut_off_answer_is_never_taken_for_a_whole_one() {
        let data = folder("cut", "");
        let model = Fake::rules(vec![("", "", Do::Cut)]);
        assert_eq!(cleanup(&model, &data, "a long story that the model did not finish", ""), "a long story that the model did not finish");
        assert_eq!(apply(&model, "A long story.", &chat(), ""), "A long story.");
        assert!(matches!(complete(&model, "A long story.", "CLEANUP", ""), Err(Wrong::Cut(_))));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn numbers_however_written_are_one_word_each_run_of_them() {
        assert_eq!(words("Ten to one, and fifty-fifty!"), list("# to # and #"));
        assert_eq!(words("10:1 and 50/50."), list("# and #"));
        assert_eq!(words("ninety-nine percent"), words("99%"));
        assert_eq!(words("It's 1,000.50 on the 3rd, the twenty-first or the fifteenth"), list("it's # on the # the # or the #"));
        assert_eq!(words("the sixtieth and the hundredth time, 2nd of 3"), list("the # and the # time # of #"));
        assert_eq!(words("someone's tenth birthday at 9:30pm"), list("someone's # birthday at # pm"));
        assert_eq!(words("a month, a teenth, a.5 and v2"), list("a month a teenth a.5 and v2"));
        assert_eq!(words("Café déjà-vu"), list("caf d j vu")); // (as it always has: only a-z, figures and ')
        assert!(words("").is_empty() && words("?! …").is_empty());
    }

    #[test]
    fn how_alike_two_texts_are_is_measured_as_difflib_does() {
        // (the numbers are Python's: difflib.SequenceMatcher(None, a, b, autojunk=False).ratio())
        let ratio = |a: &str, b: &str| alike(&list(a), &list(b));
        assert_eq!(ratio("", ""), 1.0);
        assert_eq!(ratio("a b c", ""), 0.0);
        assert_eq!(ratio("a b c d", "a b c d"), 1.0);
        assert_eq!(ratio("# to # and #", "# and #"), 0.75);
        assert_eq!(ratio("a b c d", "b c d e"), 0.75);
        assert_eq!(ratio("a b c d e f", "d e f a b c"), 0.5); // the runs are taken in order: not both halves
        assert!((ratio("the cat sat on the mat", "the mat sat on the cat") - 2.0 / 3.0).abs() < 1e-12);
        assert!((ratio("x a b x c d a b", "a b c d x") - 8.0 / 13.0).abs() < 1e-12);
    }
}
