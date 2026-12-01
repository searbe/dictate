//! The text of a transcript: a read-only text view, its paragraphs each with a time in a gutter, who said it and
//! what; those on a topic tinted its colour, with the topic's name above them where the conversation turns to
//! it; what's being said and not yet transcribed whole greyed out at the end.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use dictate_core::topics::Topics;
use dictate_core::transcripts::Paragraph;
use gtk::pango;
use gtk::prelude::*;

use crate::design as d;

pub const GUTTER: i32 = 88; // px: a paragraph's play button and time are in a gutter this wide; what was said starts at its edge,
// and so do its wrapped lines (not under the time)
pub const PLAYING: &str = "playing"; // the tag on the paragraph being played back
const HUES: usize = 8; // topic colours (design::topic_colour)

/// A paragraph as it's written: its place, its topic (and the one of the paragraph before, its title and its
/// colour's number), its time, who said it and what; pending: still being said.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub place: usize,
    pub topic: Option<usize>,
    pub last: Option<usize>,
    pub title: Option<String>,
    pub hue: Option<usize>,
    pub clock: String,
    pub name: String,
    pub text: String,
    pub pending: bool,
}

/// What's to be written: the paragraphs, then previews (what's being said and not yet transcribed whole).
/// found: the topics, and marks: {paragraph's place: topic index}.
pub fn specs(paragraphs: &[Paragraph], previews: &[Paragraph], found: Option<&Topics>, marks: &HashMap<usize, usize>) -> Vec<Spec> {
    let (mut out, mut last) = (Vec::new(), None);
    for (place, (clock, name, text)) in paragraphs.iter().chain(previews).enumerate() {
        let pending = place >= paragraphs.len();
        let topics = found.map(|found| found.topics.as_slice()).unwrap_or_default();
        let topic = marks.get(&place).copied().filter(|topic| !pending && *topic < topics.len());
        out.push(Spec {
            place,
            topic,
            last,
            title: topic.map(|topic| topics[topic].title.clone()),
            hue: topic.and_then(|topic| found.and_then(|found| found.hue(topic))),
            clock: clock.clone(),
            name: name.clone(),
            text: text.clone(),
            pending,
        });
        last = topic;
    }
    out
}

/// A paragraph that's written: where it starts (with the gap and its topic's name above it), the mark where
/// its topic is first talked about (if that's here), and where its own line begins.
struct Block {
    spec: Spec,
    at: gtk::TextMark,
    first: Option<gtk::TextMark>,
    begins: gtk::TextMark,
}

/// A read-only text view for a transcript.
pub struct Text {
    pub view: gtk::TextView,
    blocks: RefCell<Vec<Block>>,
    chars: Cell<i32>, // how long the text was when it was last written (-1: nothing's written)
    control: Cell<bool>,
}

impl Text {
    pub fn new() -> Text {
        let view = gtk::TextView::builder()
            .editable(false)
            .cursor_visible(false)
            .wrap_mode(gtk::WrapMode::WordChar)
            .left_margin(24)
            .right_margin(24)
            .top_margin(8)
            .bottom_margin(24)
            .pixels_inside_wrap(2)
            .build();
        let mut tabs = pango::TabArray::new(1, true); // (in pixels)
        tabs.set_tab(0, pango::TabAlign::Left, GUTTER);
        view.set_tabs(&tabs);
        style_tags(&view.buffer());
        let buffer = view.buffer().downgrade();
        d::on_scheme(move || drop(buffer.upgrade().map(|buffer| style_tags(&buffer))));
        Text { view, blocks: RefCell::new(Vec::new()), chars: Cell::new(-1), control: Cell::new(false) }
    }

    /// Write the paragraphs and the previews (see specs()). control(i): a widget to put before paragraph i's
    /// time (its Play button). Returns {topic index: a mark where it's first talked about}.
    /// Only what's changed is written again, from the first paragraph that has (usually just the preview at the
    /// end): emptying the whole text each time made it shrink to nothing for a moment, so it flashed and lost
    /// its place.
    pub fn show(
        &self, paragraphs: &[Paragraph], previews: &[Paragraph], found: Option<&Topics>, marks: &HashMap<usize, usize>,
        control: Option<&dyn Fn(usize) -> gtk::Widget>,
    ) -> HashMap<usize, gtk::TextMark> {
        let buf = self.view.buffer();
        let specs = specs(paragraphs, previews, found, marks);
        let mut blocks = self.blocks.take();
        if self.chars.get() != buf.char_count() || self.control.get() != control.is_some() {
            // start again, from nothing (e.g. a recording just stopped: played back, it has buttons; or
            // something else was written)
            buf.set_text("");
            forget(&buf, blocks.drain(..));
            self.control.set(control.is_some());
        }
        let same = blocks.iter().enumerate().position(|(k, block)| specs.get(k) != Some(&block.spec)).unwrap_or(blocks.len());
        if same < blocks.len() {
            buf.delete(&mut buf.iter_at_mark(&blocks[same].at), &mut buf.end_iter());
            forget(&buf, blocks.drain(same..));
        }
        let mut firsts: HashMap<usize, gtk::TextMark> =
            blocks.iter().filter_map(|block| Some((block.spec.topic?, block.first.clone()?))).collect();
        for spec in specs.into_iter().skip(same) {
            let at = buf.create_mark(None, &buf.end_iter(), true);
            let (mut first, mut tags) = (None, Vec::new());
            let gap = if spec.place > 0 { "\n\n" } else { "" };
            if spec.pending {
                tags.push("pending".to_string());
            }
            if let Some(topic) = spec.topic {
                // (a space on the line between them: GTK 4 gives an empty line no background, which striped a topic)
                let gap = if spec.place > 0 { "\n \n" } else { "" };
                let (tint, label) = topic_tags(&buf, spec.hue.unwrap_or(0), false);
                if spec.topic != spec.last {
                    let title = format!("{gap}● {}", spec.title.as_deref().unwrap_or_default());
                    buf.insert_with_tags_by_name(&mut buf.end_iter(), &title, &[&label, &tint]);
                    if !firsts.contains_key(&topic) {
                        let mark = buf.create_mark(None, &buf.end_iter(), true);
                        firsts.insert(topic, mark.clone());
                        first = Some(mark);
                    }
                    buf.insert_with_tags_by_name(&mut buf.end_iter(), "\n", &[&tint]);
                } else {
                    buf.insert_with_tags_by_name(&mut buf.end_iter(), gap, &[&tint]);
                }
                tags = vec![tint];
            } else {
                buf.insert(&mut buf.end_iter(), gap);
            }
            let begins = buf.create_mark(None, &buf.end_iter(), true);
            let with = |also: &'static str| -> Vec<&str> { [also].into_iter().chain(tags.iter().map(String::as_str)).filter(|tag| !tag.is_empty()).collect() };
            if let Some(widget) = control.filter(|_| !spec.pending).map(|control| control(spec.place)) {
                let anchor = buf.create_child_anchor(&mut buf.end_iter());
                self.view.add_child_at_anchor(&widget, &anchor);
                widget.set_child_visible(false); // (until it's hovered: it keeps its room, so the text doesn't move)
                buf.insert_with_tags_by_name(&mut buf.end_iter(), " ", &with("clock"));
            }
            buf.insert_with_tags_by_name(&mut buf.end_iter(), &format!("{}\t", spec.clock), &with("clock")); // (to the gutter's edge)
            buf.insert_with_tags_by_name(&mut buf.end_iter(), &format!("{}  ", spec.name), &with("who"));
            buf.insert_with_tags_by_name(&mut buf.end_iter(), &spec.text, &with(""));
            // (its button too: GTK 4 takes a line's background from what the line starts with)
            for tag in ["hang"].into_iter().chain(tags.iter().map(String::as_str)) {
                buf.apply_tag_by_name(tag, &buf.iter_at_mark(&begins), &buf.end_iter());
            }
            blocks.push(Block { spec, at, first, begins });
        }
        self.chars.set(buf.char_count());
        self.blocks.replace(blocks);
        firsts
    }

    /// Say something instead of a transcript (that nothing was heard).
    pub fn say(&self, words: &str) {
        self.view.buffer().set_text(words);
    }

    /// Where paragraph k is in the text: from its own line's start to where the next block starts (or the end).
    pub fn paragraph(&self, k: usize) -> Option<(gtk::TextIter, gtk::TextIter)> {
        let (buf, blocks) = (self.view.buffer(), self.blocks.borrow());
        let block = blocks.get(k)?;
        let ends = blocks.get(k + 1).map_or_else(|| buf.end_iter(), |next| buf.iter_at_mark(&next.at));
        Some((buf.iter_at_mark(&block.begins), ends))
    }

    /// Which of the first count paragraphs the character at offset is in.
    pub fn paragraph_of(&self, offset: i32, count: usize) -> Option<usize> {
        let written = self.blocks.borrow().len();
        (0..count.min(written)).find(|k| self.paragraph(*k).is_some_and(|(begins, ends)| begins.offset() <= offset && offset < ends.offset()))
    }
}

/// Delete the marks of blocks that are no longer written.
fn forget(buf: &gtk::TextBuffer, blocks: impl Iterator<Item = Block>) {
    for block in blocks {
        for mark in [Some(block.at), block.first, Some(block.begins)].into_iter().flatten() {
            buf.delete_mark(&mark);
        }
    }
}

fn tag(buf: &gtk::TextBuffer, name: &str) -> gtk::TextTag {
    let table = buf.tag_table();
    table.lookup(name).unwrap_or_else(|| {
        let tag = gtk::TextTag::new(Some(name));
        table.add(&tag);
        tag
    })
}

/// The text view's tags, in the design's colours (again when the scheme changes).
pub fn style_tags(buf: &gtk::TextBuffer) {
    let pending = tag(buf, "pending");
    pending.set_foreground_rgba(Some(&d::rgba("text-3")));
    pending.set_style(pango::Style::Italic);
    let who = tag(buf, "who");
    who.set_foreground_rgba(Some(&d::rgba("text")));
    who.set_weight(600);
    let clock = tag(buf, "clock");
    clock.set_foreground_rgba(Some(&d::rgba("text-3")));
    clock.set_scale(0.85);
    tag(buf, PLAYING).set_paragraph_background_rgba(Some(&d::rgba_alpha("accent", 0.16)));
    // (wrapped lines start at the gutter's edge: GTK indents a paragraph's lines after its first by a negative
    // indent)
    tag(buf, "hang").set_indent(-GUTTER);
    for i in 0..HUES {
        if buf.tag_table().lookup(&format!("topic{i}")).is_some() {
            topic_tags(buf, i, true);
        }
    }
}

/// The tags for paragraphs on a topic of colour number i (tinted that colour) and for its name above them.
fn topic_tags(buf: &gtk::TextBuffer, i: usize, restyle: bool) -> (String, String) {
    let (tint, name) = (format!("topic{i}"), format!("name{i}"));
    if restyle || buf.tag_table().lookup(&tint).is_none() {
        tag(buf, &tint).set_paragraph_background_rgba(Some(&d::rgba_alpha(d::topic_colour(i), 0.09)));
        let label = tag(buf, &name);
        label.set_foreground_rgba(Some(&d::rgba(d::topic_colour(i))));
        label.set_weight(600);
        label.set_scale(0.85);
        label.set_pixels_above_lines(8);
    }
    (tint, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn said(lines: &[(&str, &str, &str)]) -> Vec<Paragraph> {
        lines.iter().map(|(clock, who, text)| (clock.to_string(), who.to_string(), text.to_string())).collect()
    }

    fn budget_then_hiring() -> Topics {
        Topics::from_data(&json!({"topics": [{"title": "The budget", "points": []}, {"title": "Hiring", "points": [], "colour": 9}]}))
    }

    #[test]
    fn a_paragraph_on_a_topic_has_its_title_and_colour_and_knows_the_topic_before() {
        let paragraphs = said(&[("10:00:00", "Me", "Hello."), ("10:00:05", "Them", "The budget?"), ("10:00:09", "Me", "Too high."), ("10:01:00", "Them", "And hiring.")]);
        let marks = HashMap::from([(1, 0), (2, 0), (3, 1)]);

        let specs = specs(&paragraphs, &[], Some(&budget_then_hiring()), &marks);

        assert_eq!(specs.iter().map(|spec| spec.topic).collect::<Vec<_>>(), [None, Some(0), Some(0), Some(1)]);
        assert_eq!(specs.iter().map(|spec| spec.last).collect::<Vec<_>>(), [None, None, Some(0), Some(0)]);
        assert_eq!(specs[1].title.as_deref(), Some("The budget"));
        assert_eq!((specs[1].hue, specs[3].hue), (Some(0), Some(1))); // (colour 9 comes round to 1)
        assert_eq!(specs[0].title, None);
    }

    #[test]
    fn what_is_still_being_said_comes_last_and_is_on_no_topic() {
        let marks = HashMap::from([(0, 0), (1, 0)]);

        let specs = specs(&said(&[("10:00:00", "Me", "Hello.")]), &said(&[("10:00:04", "Them", "And if")]), Some(&budget_then_hiring()), &marks);

        assert_eq!(specs.iter().map(|spec| spec.pending).collect::<Vec<_>>(), [false, true]);
        assert_eq!((specs[1].topic, specs[1].last, specs[1].place), (None, Some(0), 1));
    }

    #[test]
    fn a_mark_for_a_topic_that_is_not_there_is_ignored() {
        let marks = HashMap::from([(0, 5)]);

        assert_eq!(specs(&said(&[("10:00:00", "Me", "Hello.")]), &[], Some(&budget_then_hiring()), &marks)[0].topic, None);
        assert_eq!(specs(&said(&[("10:00:00", "Me", "Hello.")]), &[], None, &marks)[0].topic, None);
    }

    #[test]
    fn a_paragraph_that_changes_is_a_different_one_to_write() {
        let before = specs(&said(&[("10:00:00", "Me", "Hello.")]), &[], None, &HashMap::new());
        let after = specs(&said(&[("10:00:00", "Me", "Hello. And more.")]), &[], None, &HashMap::new());

        assert_ne!(before, after);
        assert_eq!(before, specs(&said(&[("10:00:00", "Me", "Hello.")]), &[], None, &HashMap::new()));
    }
}
