//! The user's cleanup prompt, refinements and vocabulary, kept in the data folder (edited on the Refinements
//! page).
//!
//! refinements.json holds {"cleanup": prompt, "refinements": [Refinement, ...], "remote_default": name}; it's
//! created from the built-in prompts (prompts/) on first use.
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::{prompts, store};

/// refinements.json in the data folder.
pub fn file(data: &Path) -> PathBuf {
    data.join("refinements.json")
}

/// vocab.txt in the data folder: one name/term per line, fed to cleanup.
pub fn vocab_file(data: &Path) -> PathBuf {
    data.join("vocab.txt")
}

/// The built-in cleanup prompt: what the user's starts as, and what Reset to default puts back.
pub fn cleanup_default() -> &'static str {
    prompts::load("cleanup")
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Refinement {
    pub name: String,
    pub key: String,    // its letter: Ctrl+Win with Alt and this picks it
    pub apps: String,   // comma-separated words matched against the focused window, to use it there automatically
    pub prompt: String,
    pub default: bool,  // applied when no app's refinement matches
}

impl Refinement {
    fn from(value: &Value) -> Self {
        let text = |name: &str| value[name].as_str().unwrap_or("").to_string();
        Self { name: text("name"), key: text("key"), apps: text("apps"), prompt: text("prompt"), default: value["default"].as_bool().unwrap_or(false) }
    }

    fn json(&self) -> Value {
        let mut value = json!({"name": self.name, "key": self.key, "apps": self.apps, "prompt": self.prompt});
        if self.default {
            value["default"] = json!(true);
        }
        value
    }
}

/// The default refinement for text typed on another computer, which has its own.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum RemoteDefault {
    /// The same as here ("remote_default" isn't in the file).
    #[default]
    Same,
    /// Cleanup only (null).
    CleanupOnly,
    /// A refinement, by name.
    Named(String),
}

/// Everything in refinements.json.
#[derive(Clone, Debug, PartialEq)]
pub struct Refinements {
    pub cleanup: String,
    pub refinements: Vec<Refinement>,
    pub remote_default: RemoteDefault,
}

impl Refinements {
    fn from(value: &Value) -> Self {
        let remote_default = match value.get("remote_default") {
            None => RemoteDefault::Same,
            Some(Value::String(name)) => RemoteDefault::Named(name.clone()),
            Some(_) => RemoteDefault::CleanupOnly,
        };
        Self {
            cleanup: value["cleanup"].as_str().unwrap_or(cleanup_default()).to_string(),
            refinements: value["refinements"].as_array().map(|all| all.iter().map(Refinement::from).collect()).unwrap_or_default(),
            remote_default,
        }
    }

    fn json(&self) -> Value {
        let refinements: Vec<Value> = self.refinements.iter().map(Refinement::json).collect();
        let mut value = json!({"cleanup": self.cleanup, "refinements": refinements});
        match &self.remote_default {
            RemoteDefault::Same => {}
            RemoteDefault::CleanupOnly => value["remote_default"] = Value::Null,
            RemoteDefault::Named(name) => value["remote_default"] = json!(name),
        }
        value
    }

    /// The refinement applied to a plain Ctrl+Win dictation (after cleanup), or None.
    /// remote: for text typed on another computer, which has its own default (remote_default).
    pub fn default(&self, remote: bool) -> Option<&Refinement> {
        match (&self.remote_default, remote) {
            (RemoteDefault::Named(name), true) => self.refinements.iter().find(|r| r.name == *name),
            (RemoteDefault::CleanupOnly, true) => None,
            _ => self.refinements.iter().find(|r| r.default),
        }
    }

    /// The refinement with this letter.
    pub fn for_key(&self, key: &str) -> Option<&Refinement> {
        self.refinements.iter().find(|r| r.key == key)
    }

    /// The first refinement whose comma-separated "apps" keywords appear in the focused app's class/title.
    pub fn for_app(&self, app: &str) -> Option<&Refinement> {
        let app = app.to_lowercase();
        let matches = |keyword: &str| !keyword.trim().is_empty() && app.contains(&keyword.trim().to_lowercase());
        self.refinements.iter().find(|r| r.apps.split(',').any(matches))
    }

    /// The letters that pick a refinement.
    pub fn letters(&self) -> BTreeSet<String> {
        self.refinements.iter().map(|r| r.key.clone()).collect()
    }
}

fn builtin(name: &str, key: &str, apps: &str, prompt: &str) -> Refinement {
    Refinement { name: name.into(), key: key.into(), apps: apps.into(), prompt: prompts::load(&format!("refinement-{prompt}")).into(), default: false }
}

/// What refinements.json is created with: the built-in cleanup prompt and refinements.
pub fn defaults() -> Refinements {
    Refinements {
        cleanup: cleanup_default().into(),
        refinements: vec![
            builtin("Slack", "s", "slack", "slack"),
            builtin("WhatsApp", "w", "whatsapp", "whatsapp"),
            builtin("Email", "e", "gmail, outlook, thunderbird, proton mail", "email"),
            builtin("AI agent", "a", "claude, chatgpt, codex, cursor, copilot, gemini", "ai-agent"),
        ],
        remote_default: RemoteDefault::Same,
    }
}

/// Everything in refinements.json, created with the defaults on first use. A file that's there but isn't JSON
/// reads as the defaults too, and is left as it is (until something is saved).
pub fn load(data: &Path) -> Refinements {
    let file = file(data);
    if !file.exists() {
        let defaults = defaults();
        if let Err(err) = save(data, &defaults) {
            crate::log!("refinements: can't create {}: {err}", file.display());
        }
        return defaults;
    }
    match store::read_json(&file) {
        Some(saved) if saved.is_object() => Refinements::from(&saved),
        _ => {
            crate::log!("refinements: can't read {}, using the built-in ones", file.display());
            defaults()
        }
    }
}

pub fn save(data: &Path, all: &Refinements) -> io::Result<()> {
    store::write_json(&file(data), &all.json(), true)
}

/// See Refinements::default.
pub fn default(data: &Path, remote: bool) -> Option<Refinement> {
    load(data).default(remote).cloned()
}

/// Make this refinement (by name; None: none of them) the one applied when no app's refinement matches.
pub fn set_default(data: &Path, name: Option<&str>) -> io::Result<()> {
    let mut all = load(data);
    for r in &mut all.refinements {
        r.default = name == Some(r.name.as_str());
    }
    save(data, &all)
}

/// The other computer's default: a refinement, cleanup only, or whatever it is here.
pub fn set_remote_default(data: &Path, remote_default: RemoteDefault) -> io::Result<()> {
    let mut all = load(data);
    all.remote_default = remote_default;
    save(data, &all)
}

/// See Refinements::for_key.
pub fn for_key(data: &Path, key: &str) -> Option<Refinement> {
    load(data).for_key(key).cloned()
}

/// See Refinements::for_app.
pub fn for_app(data: &Path, app: &str) -> Option<Refinement> {
    load(data).for_app(app).cloned()
}

/// See Refinements::letters.
pub fn letters(data: &Path) -> BTreeSet<String> {
    load(data).letters()
}

pub fn load_vocab(data: &Path) -> String {
    store::read_text(&vocab_file(data))
}

pub fn save_vocab(data: &Path, text: &str) -> io::Result<()> {
    store::write_text(&vocab_file(data), &format!("{}\n", text.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dictate-refinements-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// A test refinement whose prompt is just a marker.
    fn refinement(name: &str, key: &str, apps: &str, default: bool) -> Refinement {
        Refinement { name: name.into(), key: key.into(), apps: apps.into(), prompt: format!("REFINEMENT:{name}"), default }
    }

    /// A data folder with the tests' three refinements saved in it.
    fn saved(name: &str) -> PathBuf {
        let data = folder(name);
        let refinements = vec![
            refinement("Chat", "c", "whatsapp, slack", false),
            refinement("Mail", "m", "gmail, thunderbird", false),
            refinement("Agent", "a", "claude", false),
        ];
        save(&data, &Refinements { cleanup: "CLEANUP".into(), refinements, remote_default: RemoteDefault::Same }).unwrap();
        data
    }

    fn name(refinement: Option<Refinement>) -> Option<String> {
        refinement.map(|r| r.name)
    }

    #[test]
    fn on_first_use_the_file_is_created_with_the_built_in_prompts() {
        let data = folder("first");
        let all = load(&data);
        assert_eq!(all, defaults());
        assert!(all.cleanup.contains("Make the minimal edits"));
        let names: Vec<_> = all.refinements.iter().map(|r| (r.name.as_str(), r.key.as_str())).collect();
        assert_eq!(names, [("Slack", "s"), ("WhatsApp", "w"), ("Email", "e"), ("AI agent", "a")]);
        assert!(all.refinements.iter().all(|r| !r.prompt.is_empty() && !r.default));
        assert!(file(&data).exists());
        assert_eq!(load(&data), all); // (and reads back as it was written)
        assert_eq!(default(&data, false), None); // no default refinement until one is chosen
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_focused_windows_title_picks_the_refinement() {
        let data = saved("title");
        assert_eq!(name(for_app(&data, "org.mozilla.firefox (2) WhatsApp — Mozilla Firefox")), Some("Chat".into()));
        assert_eq!(name(for_app(&data, "org.mozilla.firefox Inbox (3) - me@gmail.com - Gmail — Mozilla Firefox")), Some("Mail".into()));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_app_name_alone_can_pick_the_refinement() {
        let data = saved("class");
        assert_eq!(name(for_app(&data, "thunderbird Write: (no subject)")), Some("Mail".into()));
        assert_eq!(name(for_app(&data, "Slack general - Acme - Slack")), Some("Chat".into()));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_first_refinement_that_matches_is_the_one() {
        let data = saved("both");
        assert_eq!(name(for_app(&data, "claude Slack and Gmail")), Some("Chat".into()));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_refinement_with_no_apps_matches_none() {
        let all = Refinements {
            cleanup: String::new(),
            refinements: vec![refinement("Plain", "p", "", false), refinement("Commas", "x", " , ,", false)],
            remote_default: RemoteDefault::Same,
        };
        assert_eq!(all.for_app("org.kde.kate notes.txt — Kate"), None);
        assert_eq!(all.for_app(""), None);
    }

    #[test]
    fn with_no_matching_app_the_default_refinement_applies() {
        let data = saved("default");
        let mut all = load(&data);
        all.refinements.truncate(1);
        all.refinements.push(refinement("Plain", "p", "", true));
        save(&data, &all).unwrap();
        let chosen = for_app(&data, "org.kde.kate notes.txt — Kate").or_else(|| default(&data, false));
        assert_eq!(name(chosen), Some("Plain".into()));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn with_no_matching_app_and_no_default_only_cleanup_applies() {
        let data = saved("none");
        assert_eq!(for_app(&data, "org.kde.kate notes.txt — Kate").or_else(|| default(&data, false)), None);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_default_refinement_chosen_is_used_and_remembered() {
        let data = saved("chosen");
        set_default(&data, Some("Agent")).unwrap();
        assert_eq!(name(default(&data, false)), Some("Agent".into()));
        set_default(&data, Some("Mail")).unwrap();
        let defaults: Vec<_> = load(&data).refinements.into_iter().filter(|r| r.default).map(|r| r.name).collect();
        assert_eq!(defaults, ["Mail"]);
        set_default(&data, None).unwrap();
        assert_eq!(default(&data, false), None);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn alt_and_a_letter_picks_that_refinement() {
        let data = saved("letter");
        assert_eq!(name(for_key(&data, "a")), Some("Agent".into()));
        assert_eq!(for_key(&data, "z"), None); // not a refinement's letter: someone else's shortcut
        assert_eq!(letters(&data), ["a", "c", "m"].map(String::from).into());
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_other_computer_has_the_same_default_until_it_is_given_its_own() {
        let data = saved("remote");
        set_default(&data, Some("Mail")).unwrap();
        assert_eq!(name(default(&data, true)), Some("Mail".into()));

        set_remote_default(&data, RemoteDefault::Named("Chat".into())).unwrap();
        assert_eq!(name(default(&data, true)), Some("Chat".into()));
        assert_eq!(name(default(&data, false)), Some("Mail".into()));
        assert_eq!(store::read_json(&file(&data)).unwrap()["remote_default"], "Chat");

        set_remote_default(&data, RemoteDefault::CleanupOnly).unwrap();
        assert_eq!(default(&data, true), None);
        assert!(store::read_json(&file(&data)).unwrap()["remote_default"].is_null());

        set_remote_default(&data, RemoteDefault::Same).unwrap();
        assert_eq!(name(default(&data, true)), Some("Mail".into()));
        assert_eq!(store::read_json(&file(&data)).unwrap().get("remote_default"), None);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_other_computers_default_once_deleted_is_cleanup_only() {
        let data = saved("deleted");
        set_default(&data, Some("Mail")).unwrap();
        set_remote_default(&data, RemoteDefault::Named("Gone".into())).unwrap();
        assert_eq!(default(&data, true), None);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_deleted_refinement_is_no_longer_used() {
        let data = saved("delete");
        let mut all = load(&data);
        all.refinements.remove(0);
        save(&data, &all).unwrap();
        assert_eq!(for_app(&data, "Slack general - Slack"), None);
        assert_eq!(for_key(&data, "c"), None);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_file_written_by_hand_is_read_as_far_as_it_goes() {
        let data = folder("hand");
        store::write_text(&file(&data), r#"{"refinements": [{"name": "Chat", "key": "c", "prompt": "Be brief", "default": true}]}"#).unwrap();
        let all = load(&data);
        assert_eq!(all.cleanup, cleanup_default());
        assert_eq!(all.refinements, [Refinement { name: "Chat".into(), key: "c".into(), apps: String::new(), prompt: "Be brief".into(), default: true }]);
        assert_eq!(all.for_app("anything"), None);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_damaged_file_reads_as_the_built_in_ones_and_is_left_alone() {
        let data = folder("damaged");
        store::write_text(&file(&data), r#"{"cleanup": "mine", "refin"#).unwrap();
        assert_eq!(load(&data), defaults());
        assert_eq!(store::read_text(&file(&data)), r#"{"cleanup": "mine", "refin"#);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_vocabulary_is_saved_trimmed_with_one_line_end() {
        let data = folder("vocab");
        assert_eq!(load_vocab(&data), "");
        save_vocab(&data, "\n  Synergy\nDeskflow\n\n").unwrap();
        assert_eq!(load_vocab(&data), "Synergy\nDeskflow\n");
        std::fs::remove_dir_all(data).unwrap();
    }
}
