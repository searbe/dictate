//! Dictate's settings (state.json): where the capsule is, and the choices in its menu and on the Settings page.
//!
//! The refinement choices (the default refinement, here and on another computer) are kept with the refinements
//! instead (refinements.rs), and whether Dictate runs at startup is the operating system's.
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::store;

/// Hours, for dictations' and calls' recordings; None: never deleted.
pub const KEEP_AUDIO: [(Option<u32>, &str); 8] = [
    (Some(0), "Don't keep"),
    (Some(1), "1 hour"),
    (Some(3), "3 hours"),
    (Some(12), "12 hours"),
    (Some(24), "1 day"),
    (Some(72), "3 days"),
    (Some(168), "1 week"),
    (None, "Forever"),
];
/// When another computer has the keys.
pub const REMOTE_MODES: [(&str, &str); 2] = [("type", "Type the text there"), ("ignore", "Ignore the hotkey")];
/// The other computer's default refinement: the same as here.
pub const SAME: &str = "same";

/// state.json in the data folder.
pub fn file(data: &Path) -> PathBuf {
    data.join("state.json")
}

/// What a setting is until it's changed.
pub fn defaults() -> Map<String, Value> {
    let defaults = json!({
        "pos": [100, 100],          // the capsule's window, on screen
        "anchor": "left",           // which end of the capsule is its dot (it grows away from the nearer screen edge)
        "refine": true,             // cleanup and refinements; off pastes what was heard
        "remote_mode": "type",      // one of REMOTE_MODES
        "keep_audio_hours": 24,     // how long dictations' recordings are kept: one of KEEP_AUDIO
        "keep_call_hours": 168,     // and transcripts'
        "microphones": [],          // [name, description] of each microphone seen, in the order to prefer them
        "share_with_claude": false, // Claude Code may ask for transcripts (you choose, each time)
    });
    match defaults {
        Value::Object(defaults) => defaults,
        _ => Map::new(),
    }
}

/// The settings, read once; update() changes some and saves them all.
pub struct Settings {
    path: PathBuf,
    values: Map<String, Value>,
}

impl Settings {
    /// The settings in the data folder.
    pub fn open(data: &Path) -> Self {
        Self::read(file(data))
    }

    /// The settings in this file: the defaults, with what's saved over them (a missing or damaged file is
    /// only the defaults).
    pub fn read(path: PathBuf) -> Self {
        let mut values = defaults();
        if let Some(Value::Object(saved)) = store::read_json(&path) {
            values.extend(saved);
        }
        Self { path, values }
    }

    /// A setting's value: also one with no default (e.g. "transcript_panes"), once it's been saved.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    /// Change these settings (an object: name to value) and save them all. They're changed here even if the
    /// file can't be written.
    pub fn update(&mut self, changes: Value) -> io::Result<()> {
        if let Value::Object(changes) = changes {
            self.values.extend(changes);
        }
        store::write_json(&self.path, &Value::Object(self.values.clone()), false)
    }

    /// The setting if it's saved as the kind of value it should be, else its default.
    fn valid<T>(&self, key: &str, read: impl Fn(&Value) -> Option<T>) -> Option<T> {
        self.values.get(key).and_then(&read).or_else(|| defaults().get(key).and_then(&read))
    }

    /// The capsule's window, on screen.
    pub fn pos(&self) -> (i64, i64) {
        let read = |value: &Value| Some((number(&value[0])?, number(&value[1])?));
        self.valid("pos", read).unwrap_or((100, 100))
    }

    /// Which end of the capsule is its dot: "left" or "right".
    pub fn anchor(&self) -> String {
        self.text("anchor")
    }

    /// Whether dictations are cleaned up and refined; off pastes what was heard.
    pub fn refine(&self) -> bool {
        self.valid("refine", Value::as_bool).unwrap_or(true)
    }

    /// One of REMOTE_MODES.
    pub fn remote_mode(&self) -> String {
        self.text("remote_mode")
    }

    /// How long dictations' recordings are kept; None: forever.
    pub fn keep_audio_hours(&self) -> Option<f64> {
        self.hours("keep_audio_hours")
    }

    /// How long calls' recordings are kept; None: forever.
    pub fn keep_call_hours(&self) -> Option<f64> {
        self.hours("keep_call_hours")
    }

    /// (name, description) of each microphone seen, in the order to prefer them.
    pub fn microphones(&self) -> Vec<(String, String)> {
        let pair = |one: &Value| Some((one[0].as_str()?.to_string(), one[1].as_str()?.to_string()));
        let read = |value: &Value| Some(value.as_array()?.iter().filter_map(pair).collect());
        self.valid("microphones", read).unwrap_or_default()
    }

    /// Whether Claude Code may ask for transcripts.
    pub fn share_with_claude(&self) -> bool {
        self.valid("share_with_claude", Value::as_bool).unwrap_or(false)
    }

    fn text(&self, key: &str) -> String {
        self.valid(key, |value| value.as_str().map(String::from)).unwrap_or_default()
    }

    /// Saved as null: forever, which isn't the same as not saved (the default).
    fn hours(&self, key: &str) -> Option<f64> {
        let read = |value: &Value| if value.is_null() { Some(None) } else { value.as_f64().map(Some) };
        self.valid(key, read).flatten()
    }
}

/// A whole number, however it was saved (the capsule's position has been saved as 100 and as 100.0).
fn number(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_f64().map(|number| number.round() as i64))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dictate-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn with_nothing_saved_every_setting_is_its_default() {
        let data = folder("defaults");
        let settings = Settings::open(&data);
        assert_eq!(settings.pos(), (100, 100));
        assert_eq!(settings.anchor(), "left");
        assert!(settings.refine());
        assert_eq!(settings.remote_mode(), "type");
        assert_eq!(settings.keep_audio_hours(), Some(24.0));
        assert_eq!(settings.keep_call_hours(), Some(168.0));
        assert!(settings.microphones().is_empty());
        assert!(!settings.share_with_claude());
        assert_eq!(settings.get("reminded_closed"), None);
        assert!(!file(&data).exists()); // (reading saves nothing)
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_change_is_saved_with_everything_else_and_read_back() {
        let data = folder("update");
        let mut settings = Settings::open(&data);
        settings.update(json!({"refine": false, "pos": [640, 20], "anchor": "right"})).unwrap();
        settings.update(json!({"microphones": [["alsa_input.usb", "Desk microphone"]]})).unwrap();

        let again = Settings::open(&data);
        assert!(!again.refine());
        assert_eq!((again.pos(), again.anchor()), ((640, 20), "right".to_string()));
        assert_eq!(again.microphones(), [("alsa_input.usb".to_string(), "Desk microphone".to_string())]);
        assert_eq!(store::read_json(&file(&data)).unwrap()["keep_call_hours"], 168); // the defaults are saved too
        let names: Vec<_> = std::fs::read_dir(&data).unwrap().flatten().map(|entry| entry.file_name()).collect();
        assert_eq!(names, ["state.json"]); // (saved whole: nothing left behind)
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn settings_saved_before_a_new_one_existed_get_its_default() {
        let data = folder("older");
        store::write_text(&file(&data), r#"{"refine": false, "keep_audio_hours": 3}"#).unwrap();
        let settings = Settings::open(&data);
        assert!(!settings.refine());
        assert_eq!(settings.keep_audio_hours(), Some(3.0));
        assert_eq!(settings.keep_call_hours(), Some(168.0));
        assert_eq!(settings.remote_mode(), "type");
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_damaged_file_or_one_that_is_not_settings_reads_as_the_defaults() {
        let data = folder("damaged");
        for saved in [r#"{"refine": fa"#, "[1, 2]", r#"{"refine": "yes", "pos": "top", "anchor": 3}"#] {
            store::write_text(&file(&data), saved).unwrap();
            let settings = Settings::open(&data);
            assert!(settings.refine(), "{saved}");
            assert_eq!((settings.pos(), settings.anchor()), ((100, 100), "left".to_string()), "{saved}");
        }
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn kept_forever_is_saved_and_is_not_the_default() {
        let data = folder("forever");
        let mut settings = Settings::open(&data);
        settings.update(json!({"keep_audio_hours": null, "keep_call_hours": 0})).unwrap();
        let again = Settings::open(&data);
        assert_eq!(again.keep_audio_hours(), None);
        assert_eq!(again.keep_call_hours(), Some(0.0));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_setting_with_no_default_is_kept_once_saved() {
        let data = folder("extra");
        let mut settings = Settings::open(&data);
        settings.update(json!({"reminded_closed": "2026-12-01", "transcript_panes": [300, 400]})).unwrap();
        settings.update(json!({"refine": false})).unwrap();
        let again = Settings::open(&data);
        assert_eq!(again.get("reminded_closed"), Some(&json!("2026-12-01")));
        assert_eq!(again.get("transcript_panes"), Some(&json!([300, 400])));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn every_choice_of_how_long_to_keep_recordings_has_a_name() {
        assert_eq!(KEEP_AUDIO.first(), Some(&(Some(0), "Don't keep")));
        assert_eq!(KEEP_AUDIO.last(), Some(&(None, "Forever")));
        assert!(KEEP_AUDIO.contains(&(Some(24), "1 day")) && KEEP_AUDIO.contains(&(Some(168), "1 week")));
        assert!(REMOTE_MODES.iter().any(|(mode, _)| *mode == Settings::read(PathBuf::from("/nonexistent")).remote_mode()));
    }
}
