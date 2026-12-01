//! Remembered voices (opt-in, data/voices.json): once on, a voice you name in a transcript is remembered, on
//! this computer only, and named automatically in later transcripts. Turning it off forgets them all.
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::store;

pub fn file(data: &Path) -> PathBuf {
    data.join("voices.json")
}

fn settings(data: &Path) -> Value {
    let mut all = json!({"remember": false, "voices": []});
    if let Some(Value::Object(saved)) = store::read_json(&file(data)) {
        all.as_object_mut().unwrap().extend(saved);
    }
    all
}

fn save(data: &Path, all: &Value) {
    let _ = std::fs::create_dir_all(data);
    if let Err(err) = store::write_json(&file(data), all, false) {
        crate::log!("voices: couldn't save the remembered voices: {err}");
    }
}

fn voices(all: &Value) -> Vec<Value> {
    all["voices"].as_array().cloned().unwrap_or_default()
}

pub fn remembering(data: &Path) -> bool {
    settings(data)["remember"].as_bool().unwrap_or(false)
}

/// (name, voiceprint) of the remembered voices, if remembering is on.
pub fn remembered(data: &Path) -> Vec<(String, Vec<f64>)> {
    let all = settings(data);
    if !all["remember"].as_bool().unwrap_or(false) {
        return Vec::new();
    }
    let print = |voice: &Value| voice["vector"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect();
    voices(&all).iter().filter_map(|voice| Some((voice["name"].as_str()?.to_string(), print(voice)))).collect()
}

/// The names of the remembered voices (even when remembering has just been turned off: there are none then).
pub fn names(data: &Path) -> Vec<String> {
    voices(&settings(data)).iter().filter_map(|voice| voice["name"].as_str().map(String::from)).collect()
}

/// Turning it off forgets every remembered voice.
pub fn set_remembering(data: &Path, on: bool) {
    let mut all = settings(data);
    all["remember"] = json!(on);
    if !on {
        all["voices"] = json!([]);
    }
    save(data, &all);
}

/// Remember (or update) the voice called name, if remembering is on. at: when, e.g. "2026-12-01T10:00:00".
pub fn remember(data: &Path, name: &str, print: &[f64], at: &str) {
    let mut all = settings(data);
    if !all["remember"].as_bool().unwrap_or(false) {
        return;
    }
    let mut kept: Vec<Value> = voices(&all).into_iter().filter(|voice| voice["name"] != name).collect();
    let rounded: Vec<f64> = print.iter().map(|x| (x * 1e5).round() / 1e5).collect();
    kept.push(json!({"name": name, "vector": rounded, "t": at}));
    all["voices"] = json!(kept);
    save(data, &all);
}

pub fn forget(data: &Path, name: &str) {
    let mut all = settings(data);
    all["voices"] = json!(voices(&all).into_iter().filter(|voice| voice["name"] != name).collect::<Vec<_>>());
    save(data, &all);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dictate-remembered-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn voices_are_not_remembered_unless_it_is_turned_on() {
        let data = folder("off");
        remember(&data, "Sarah", &[1.0, 0.0], "2026-12-01T10:00:00");
        assert!(!remembering(&data) && remembered(&data).is_empty() && names(&data).is_empty());
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_named_voice_is_remembered_updated_and_forgotten() {
        let data = folder("on");
        set_remembering(&data, true);
        remember(&data, "Sarah", &[0.123456789, 0.5], "2026-12-01T10:00:00");
        remember(&data, "Tom", &[0.0, 1.0], "2026-12-01T10:01:00");
        remember(&data, "Sarah", &[0.6, 0.8], "2026-12-01T10:02:00"); // (again: updated, and now the latest)
        assert_eq!(remembered(&data), vec![("Tom".into(), vec![0.0, 1.0]), ("Sarah".into(), vec![0.6, 0.8])]);
        forget(&data, "Tom");
        assert_eq!(names(&data), vec!["Sarah".to_string()]);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn turning_it_off_forgets_every_voice() {
        let data = folder("forget");
        set_remembering(&data, true);
        remember(&data, "Sarah", &[0.123456789], "2026-12-01T10:00:00");
        assert_eq!(remembered(&data), vec![("Sarah".into(), vec![0.12346])]); // (kept to five places)
        set_remembering(&data, false);
        set_remembering(&data, true);
        assert!(remembered(&data).is_empty());
        std::fs::remove_dir_all(data).unwrap();
    }
}
