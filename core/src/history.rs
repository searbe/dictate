//! Every dictation, shown on the Dictations page: dictations.jsonl (a JSON line each, oldest first) and each
//! one's recording in audio/, kept for "keep_audio_hours" (settings.rs).
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::json;

use crate::store;

/// dictations.jsonl in the data folder.
pub fn file(data: &Path) -> PathBuf {
    data.join("dictations.jsonl")
}

/// The folder of the dictations' recordings, in the data folder.
pub fn audio(data: &Path) -> PathBuf {
    data.join("audio")
}

/// One dictation, as it goes through the pipeline: recorded -> heard (raw) -> cleaned up -> refined (text).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dictation {
    /// Where the text goes: the focused window's class and title; remote: another computer (your keyboard is
    /// driving it, so its apps can't be seen).
    pub class: String,
    pub title: String,
    pub remote: bool,
    pub audio: String,              // the recording's path
    pub raw: String,                // what was heard
    pub cleaned: String,            // after cleanup, before the refinement
    pub text: String,               // what's pasted
    pub cleanup: bool,              // whether cleanup was applied
    pub refinement: Option<String>, // the refinement applied after cleanup, by name
}

impl Dictation {
    /// Its line in dictations.jsonl (without the line's end). keep_audio: whether its recording is kept, for
    /// playing back. at: when it was dictated (now()).
    pub fn entry(&self, keep_audio: bool, at: &str) -> String {
        let app = if self.remote { "other computer" } else { &self.class };
        let mut entry = vec![("t", json!(at)), ("text", json!(self.text)), ("app", json!(app)), ("cleanup", json!(self.cleanup))];
        if !self.title.is_empty() {
            entry.push(("title", json!(self.title))); // what per-app refinements matched against
        }
        if self.raw != self.text {
            entry.push(("raw", json!(self.raw)));
        }
        if let Some(refinement) = self.refinement.as_deref().filter(|name| !name.is_empty()) {
            entry.push(("refinement", json!(refinement)));
            entry.push(("cleaned", json!(self.cleaned))); // (so what the refinement changed can be seen, apart from cleanup)
        }
        if keep_audio {
            let name = Path::new(&self.audio).file_name().map(|name| name.to_string_lossy().into_owned());
            entry.push(("audio", json!(name.unwrap_or_default())));
        }
        // written in this order (a JSON object's own order would be the alphabet's), as it always has been
        let parts: Vec<String> = entry.iter().map(|(name, value)| format!("{}: {value}", json!(name))).collect();
        format!("{{{}}}", parts.join(", "))
    }
}

/// The time here, to the second, as an entry's "t" has it: 2026-10-19T09:00:00.
pub fn now() -> String {
    let seconds = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_secs());
    let mut parts: libc::tm = unsafe { std::mem::zeroed() };
    let seconds = seconds as libc::time_t;
    unsafe { libc::localtime_r(&seconds, &mut parts) };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        parts.tm_year + 1900, parts.tm_mon + 1, parts.tm_mday, parts.tm_hour, parts.tm_min, parts.tm_sec
    )
}

/// Add an entry (a line from Dictation::entry) after the others.
pub fn add(data: &Path, entry: &str) -> io::Result<()> {
    let mut file = std::fs::File::options().append(true).create(true).open(file(data))?;
    file.write_all(format!("{entry}\n").as_bytes())
}

/// Every entry as it is in the file (a JSON line each), oldest first.
pub fn lines(data: &Path) -> Vec<String> {
    store::read_text(&file(data)).lines().map(String::from).collect()
}

/// A stamp that changes whenever an entry is added or deleted (None: there are none yet).
pub fn changed(data: &Path) -> Option<SystemTime> {
    std::fs::metadata(file(data)).and_then(|file| file.modified()).ok()
}

/// Delete the entry that's this line of the file.
pub fn remove(data: &Path, line: &str) -> io::Result<()> {
    let mut keep = lines(data);
    let Some(at) = keep.iter().position(|kept| kept == line) else { return Ok(()) };
    keep.remove(at);
    store::write_text(&file(data), &keep.iter().map(|kept| format!("{kept}\n")).collect::<String>())
}

/// Delete every entry and every recording.
pub fn clear(data: &Path) -> io::Result<()> {
    // (the recordings first: once the list is empty, they're gone)
    for entry in std::fs::read_dir(audio(data)).into_iter().flatten().flatten() {
        if entry.path().extension().is_some_and(|kind| kind == "wav") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    store::write_text(&file(data), "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const MONDAY: &str = r#"{"t": "2026-10-19T09:00:00", "text": "Morning all, standup in five.", "app": "Slack", "cleanup": true, "raw": "morning all standup in five", "refinement": "Chat", "audio": "monday.wav"}"#;
    const TUESDAY: &str = r#"{"t": "2026-10-20T14:30:00", "text": "Pick up milk", "app": "firefox", "cleanup": false}"#;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dictate-history-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(audio(&folder)).unwrap();
        folder
    }

    /// History entries (oldest first) and a recording, as if dictated earlier.
    fn past(name: &str) -> PathBuf {
        let data = folder(name);
        add(&data, MONDAY).unwrap();
        add(&data, TUESDAY).unwrap();
        std::fs::write(audio(&data).join("monday.wav"), "RIFF").unwrap();
        data
    }

    fn dictation() -> Dictation {
        Dictation {
            class: "Slack".into(),
            title: "general - Acme - Slack".into(),
            audio: "/data/audio/20261019-090000-000001.wav".into(),
            raw: "um so the meeting is at three".into(),
            cleaned: "So, the meeting is at three.".into(),
            text: "SO, THE MEETING IS AT THREE.".into(),
            cleanup: true,
            refinement: Some("Chat".into()),
            ..Dictation::default()
        }
    }

    #[test]
    fn history_keeps_dictations_oldest_first() {
        let data = past("order");
        assert_eq!(lines(&data), [MONDAY, TUESDAY]);
        let texts: Vec<Value> = lines(&data).iter().map(|line| serde_json::from_str::<Value>(line).unwrap()["text"].clone()).collect();
        assert_eq!(texts, ["Morning all, standup in five.", "Pick up milk"]);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn an_empty_history_has_no_lines_and_no_stamp() {
        let data = folder("empty");
        assert!(lines(&data).is_empty());
        assert_eq!(changed(&data), None);
        remove(&data, MONDAY).unwrap(); // (nothing to delete: nothing happens)
        assert!(!file(&data).exists());
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn deleting_an_entry_removes_only_it() {
        let data = past("remove");
        remove(&data, MONDAY).unwrap();
        assert_eq!(lines(&data), [TUESDAY]);
        remove(&data, "not an entry").unwrap();
        assert_eq!(lines(&data), [TUESDAY]);
        assert!(audio(&data).join("monday.wav").exists()); // (its recording is the page's to delete)
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn of_two_dictations_that_are_the_same_line_one_is_deleted() {
        let data = folder("twice");
        for _ in 0..2 {
            add(&data, TUESDAY).unwrap();
        }
        remove(&data, TUESDAY).unwrap();
        assert_eq!(lines(&data), [TUESDAY]);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn clear_history_deletes_every_entry_and_recording() {
        let data = past("clear");
        std::fs::write(audio(&data).join("notes.txt"), "not a recording").unwrap();
        clear(&data).unwrap();
        assert!(lines(&data).is_empty());
        assert!(!audio(&data).join("monday.wav").exists());
        assert!(audio(&data).join("notes.txt").exists());
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_stamp_changes_when_an_entry_is_added_or_deleted() {
        let data = folder("stamp");
        add(&data, MONDAY).unwrap();
        let first = changed(&data).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        add(&data, TUESDAY).unwrap();
        let second = changed(&data).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        remove(&data, MONDAY).unwrap();
        assert!(first < second && second < changed(&data).unwrap());
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn an_entry_says_what_was_heard_what_was_applied_and_where() {
        let entry: Value = serde_json::from_str(&dictation().entry(true, "2026-10-19T09:00:00")).unwrap();
        assert_eq!(entry, json!({
            "t": "2026-10-19T09:00:00", "text": "SO, THE MEETING IS AT THREE.", "app": "Slack", "cleanup": true,
            "title": "general - Acme - Slack", "raw": "um so the meeting is at three", "refinement": "Chat",
            "cleaned": "So, the meeting is at three.", "audio": "20261019-090000-000001.wav",
        }));
    }

    #[test]
    fn an_entry_is_written_in_the_order_it_always_was() {
        let line = dictation().entry(false, "2026-10-19T09:00:00");
        assert!(line.starts_with(r#"{"t": "2026-10-19T09:00:00", "text": "SO, THE MEETING IS AT THREE.", "app": "Slack", "cleanup": true, "title":"#), "{line}");
        assert!(line.ends_with(r#""refinement": "Chat", "cleaned": "So, the meeting is at three."}"#), "{line}");
    }

    #[test]
    fn an_entry_leaves_out_what_there_is_not() {
        let plain = Dictation { class: "firefox".into(), raw: "pick up milk".into(), text: "pick up milk".into(), ..Dictation::default() };
        let entry: Value = serde_json::from_str(&plain.entry(false, "2026-10-20T14:30:00")).unwrap();
        assert_eq!(entry, json!({"t": "2026-10-20T14:30:00", "text": "pick up milk", "app": "firefox", "cleanup": false}));
    }

    #[test]
    fn a_dictation_typed_on_another_computer_says_so() {
        let there = Dictation { remote: true, text: "Hello.".into(), raw: "hello".into(), cleanup: true, ..Dictation::default() };
        let entry: Value = serde_json::from_str(&there.entry(false, "2026-10-20T14:30:00")).unwrap();
        assert_eq!(entry["app"], "other computer");
        assert_eq!(entry["raw"], "hello");
    }

    #[test]
    fn text_with_quotes_and_new_lines_is_still_one_line() {
        let said = Dictation { text: "She said \"hi\"\nthen left".into(), raw: "she said hi then left".into(), ..Dictation::default() };
        let data = folder("quotes");
        add(&data, &said.entry(false, &now())).unwrap();
        let lines = lines(&data);
        assert_eq!(lines.len(), 1);
        assert_eq!(serde_json::from_str::<Value>(&lines[0]).unwrap()["text"], "She said \"hi\"\nthen left");
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn now_is_a_date_and_a_time_to_the_second() {
        let now = now();
        let shape: String = now.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
        assert_eq!(shape, "0000-00-00T00:00:00", "{now}");
    }
}
