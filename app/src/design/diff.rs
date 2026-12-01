//! What a step changed in some text, a word at a time: the marks a step card shows, and how alike two texts
//! are. The matching is Python's difflib.SequenceMatcher (with nothing treated as junk), so a step card reads
//! the same as it did.
use std::collections::HashMap;
use std::hash::Hash;

use super::tokens::tok;

/// Words in common, as a share: below it, a step rewrote the text (show before and after).
pub const REWRITE: f64 = 0.5;

/// The longest run a[i..i + n] == b[j..j + n] within a[alo..ahi] and b[blo..bhi], as (i, j, n): the earliest
/// in a, then the earliest in b, of the longest.
fn longest_match<T: Eq + Hash>(
    a: &[T], places: &HashMap<&T, Vec<usize>>, alo: usize, ahi: usize, blo: usize, bhi: usize,
) -> (usize, usize, usize) {
    let (mut best_i, mut best_j, mut best) = (alo, blo, 0);
    let mut runs: HashMap<usize, usize> = HashMap::new(); // the length of the run ending at a[i - 1], b[j]
    for i in alo..ahi {
        let mut new_runs = HashMap::new();
        for &j in places.get(&a[i]).map_or(&[][..], Vec::as_slice) {
            if j < blo {
                continue;
            }
            if j >= bhi {
                break;
            }
            let n = j.checked_sub(1).and_then(|before| runs.get(&before)).copied().unwrap_or(0) + 1;
            new_runs.insert(j, n);
            if n > best {
                (best_i, best_j, best) = (i + 1 - n, j + 1 - n, n);
            }
        }
        runs = new_runs;
    }
    (best_i, best_j, best)
}

/// The runs a and b have in common, in order, as (i, j, n): the longest, then the longest either side of it,
/// and so on.
fn matching_blocks<T: Eq + Hash>(a: &[T], b: &[T]) -> Vec<(usize, usize, usize)> {
    let mut places: HashMap<&T, Vec<usize>> = HashMap::new();
    for (j, item) in b.iter().enumerate() {
        places.entry(item).or_default().push(j);
    }
    let mut todo = vec![(0, a.len(), 0, b.len())];
    let mut found = Vec::new();
    while let Some((alo, ahi, blo, bhi)) = todo.pop() {
        let (i, j, n) = longest_match(a, &places, alo, ahi, blo, bhi);
        if n > 0 {
            found.push((i, j, n));
            if alo < i && blo < j {
                todo.push((alo, i, blo, j));
            }
            if i + n < ahi && j + n < bhi {
                todo.push((i + n, ahi, j + n, bhi));
            }
        }
    }
    found.sort();
    let mut blocks: Vec<(usize, usize, usize)> = Vec::new();
    for (i, j, n) in found {
        match blocks.last_mut() {
            Some(last) if last.0 + last.2 == i && last.1 + last.2 == j => last.2 += n, // (they touch: one run)
            _ => blocks.push((i, j, n)),
        }
    }
    blocks
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Op {
    Equal,
    Replace,
    Delete,
    Insert,
}

/// How to turn a into b: each step is what to do with a[i1..i2] and b[j1..j2].
fn opcodes<T: Eq + Hash>(a: &[T], b: &[T]) -> Vec<(Op, usize, usize, usize, usize)> {
    let mut blocks = matching_blocks(a, b);
    blocks.push((a.len(), b.len(), 0));
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    for (ai, bj, n) in blocks {
        let op = match (i < ai, j < bj) {
            (true, true) => Some(Op::Replace),
            (true, false) => Some(Op::Delete),
            (false, true) => Some(Op::Insert),
            (false, false) => None,
        };
        if let Some(op) = op {
            out.push((op, i, ai, j, bj));
        }
        (i, j) = (ai + n, bj + n);
        if n > 0 {
            out.push((Op::Equal, ai, i, bj, j));
        }
    }
    out
}

/// How alike a and b are, 0 to 1: twice what they have in common over what they have between them.
fn ratio<T: Eq + Hash>(a: &[T], b: &[T]) -> f64 {
    let common: usize = matching_blocks(a, b).iter().map(|block| block.2).sum();
    let all = a.len() + b.len();
    if all == 0 { 1.0 } else { 2.0 * common as f64 / all as f64 }
}

/// Text as its words: a run of spaces, a word (letters, digits, apostrophes and hyphens) or one other
/// character each, so that joined they're the text again.
fn words(text: &str) -> Vec<&str> {
    let wordy = |c: char| c.is_alphanumeric() || matches!(c, '_' | '\'' | '’' | '-');
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let end = if first.is_whitespace() {
            rest.find(|c: char| !c.is_whitespace())
        } else if wordy(first) {
            rest.find(|c: char| !wordy(c))
        } else {
            Some(first.len_utf8())
        };
        let (word, after) = rest.split_at(end.unwrap_or(rest.len()));
        out.push(word);
        rest = after;
    }
    out
}

/// Text made safe to put in Pango markup.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Pango markup of after, with what was taken out of before struck through in danger, and what was put in
/// highlighted in the accent: a word at a time (spaces and punctuation are words too).
pub fn diff_markup(before: &str, after: &str) -> String {
    let (a, b) = (words(before), words(after));
    let mut out = String::new();
    for (op, i1, i2, j1, j2) in opcodes(&a, &b) {
        if op == Op::Equal {
            out += &escape(&a[i1..i2].concat());
            continue;
        }
        let (gone, new) = (a[i1..i2].concat(), b[j1..j2].concat());
        if !gone.trim().is_empty() {
            out += &format!("<span strikethrough=\"true\" foreground=\"{}\">{}</span>", tok("danger"), escape(&gone));
            if !new.trim().is_empty() {
                out += " "; // (so what replaced it doesn't run into it)
            }
        }
        if !new.trim().is_empty() {
            out += &format!(
                "<span background=\"{}\" bgalpha=\"22%\" foreground=\"{}\">{}</span>",
                tok("accent"), tok("text"), escape(&new)
            );
        } else if !new.is_empty() {
            out += &escape(&new);
        }
    }
    out
}

/// The share of their words (split at spaces) that before and after have in common, 0 to 1.
pub fn similarity(before: &str, after: &str) -> f64 {
    let (a, b): (Vec<&str>, Vec<&str>) = (before.split_whitespace().collect(), after.split_whitespace().collect());
    ratio(&a, &b)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GONE: &str = "<span strikethrough=\"true\" foreground=\"#ff7a7a\">";
    const NEW: &str = "<span background=\"#7c8cff\" bgalpha=\"22%\" foreground=\"#ececef\">";

    #[test]
    fn text_splits_into_spaces_words_and_punctuation_that_join_back_into_it() {
        assert_eq!(words("So, it's  half-past ten."), ["So", ",", " ", "it's", "  ", "half-past", " ", "ten", "."]);
        assert_eq!(words("naïve café’s"), ["naïve", " ", "café’s"]);
        assert_eq!(words(""), [] as [&str; 0]);
    }

    #[test]
    fn unchanged_text_has_no_marks() {
        assert_eq!(diff_markup("Move it to 10:30.", "Move it to 10:30."), "Move it to 10:30.");
    }

    #[test]
    fn a_word_taken_out_is_struck_through_in_danger() {
        assert_eq!(diff_markup("we should like move it", "we should move it"), format!("we should {GONE}like </span>move it"));
    }

    #[test]
    fn a_word_put_in_is_highlighted_in_the_accent() {
        assert_eq!(diff_markup("move it", "move it today"), format!("move it{NEW} today</span>"));
    }

    #[test]
    fn a_word_replaced_shows_the_old_one_then_a_space_then_the_new_one() {
        assert_eq!(
            diff_markup("stand up at ten thirty", "stand up at 10:30"),
            format!("stand up at {GONE}ten thirty</span> {NEW}10:30</span>")
        );
    }

    #[test]
    fn only_spaces_changing_is_not_marked() {
        assert_eq!(diff_markup("one  two", "one two"), "one two");
    }

    #[test]
    fn markup_characters_in_the_text_are_escaped() {
        assert_eq!(diff_markup("a < b & c", "a < b & c"), "a &lt; b &amp; c");
        assert_eq!(diff_markup("x", "<y>"), format!("{GONE}x</span> {NEW}&lt;y&gt;</span>"));
    }

    #[test]
    fn the_same_words_are_fully_alike_and_different_words_not_at_all() {
        assert_eq!(similarity("one two three", "one  two\nthree"), 1.0);
        assert_eq!(similarity("one two three", "four five"), 0.0);
        assert_eq!(similarity("", ""), 1.0);
    }

    #[test]
    fn similarity_is_the_share_of_words_in_common() {
        // (as Python's difflib: 2 x 3 in common / 8 words between them)
        assert_eq!(similarity("the quick brown fox", "the slow brown fox"), 0.75);
        assert_eq!(similarity("a b c d", "a b"), 2.0 * 2.0 / 6.0);
    }

    #[test]
    fn a_light_edit_stays_above_the_rewrite_line_and_a_rewrite_falls_below_it() {
        let heard = "so I think we should like move the the Tuesday stand up to ten thirty";
        assert!(similarity(heard, "I think we should move the Tuesday stand-up to 10:30.") >= REWRITE);
        assert!(similarity(heard, "Proposal: reschedule Tuesday's meeting. Reason: time zones.") < REWRITE);
    }

    #[test]
    fn matching_takes_the_longest_run_first_as_difflib_does() {
        let (a, b): (Vec<char>, Vec<char>) = (" abcd".chars().collect(), "abcd abcd".chars().collect());
        assert_eq!(matching_blocks(&a, &b), [(0, 4, 5)]);
        let (a, b): (Vec<char>, Vec<char>) = ("qabxcd".chars().collect(), "abycdf".chars().collect());
        assert_eq!(
            opcodes(&a, &b),
            [
                (Op::Delete, 0, 1, 0, 0),
                (Op::Equal, 1, 3, 0, 2),
                (Op::Replace, 3, 4, 2, 3),
                (Op::Equal, 4, 6, 3, 5),
                (Op::Insert, 6, 6, 5, 6)
            ]
        );
    }
}
