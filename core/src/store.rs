//! Reading and writing Dictate's own files (settings, refinements, transcripts).
//!
//! Every write goes to a temporary file first and then replaces the old one, so a crash or a full disk never
//! leaves a half-written file, and a reader (e.g. the Transcripts page, while a call is being saved) always sees
//! a whole one.
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;

pub fn write_text(path: &Path, text: &str) -> io::Result<()> {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    let written = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

pub fn write_json(path: &Path, data: &Value, pretty: bool) -> io::Result<()> {
    let text = if pretty { serde_json::to_string_pretty(data) } else { serde_json::to_string(data) };
    write_text(path, &text.map_err(io::Error::other)?)
}

/// The file's contents, or None if it's missing or isn't valid JSON.
pub fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The file's text, or "" if it can't be read.
pub fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Delete the files older than hours (None: keep them forever), except those in keep (e.g. being recorded).
pub fn prune(files: impl IntoIterator<Item = PathBuf>, hours: Option<f64>, keep: &[PathBuf]) {
    let Some(hours) = hours else { return };
    let cutoff = SystemTime::now() - Duration::from_secs_f64(hours.max(0.0) * 3600.0);
    for path in files {
        let old = std::fs::metadata(&path).and_then(|file| file.modified()).is_ok_and(|changed| changed < cutoff);
        if old && !keep.contains(&path) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dictate-store-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_save_that_fails_leaves_the_old_file_as_it_was() {
        let folder = folder("fails");
        let file = folder.join("settings.json");
        write_text(&file, "old").unwrap();
        std::fs::create_dir(folder.join(".settings.json.tmp")).unwrap(); // (the temporary file can't be written)
        assert!(write_text(&file, "new").is_err());
        assert_eq!(read_text(&file), "old");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn json_that_is_missing_or_broken_reads_as_nothing() {
        let folder = folder("json");
        assert_eq!(read_json(&folder.join("none.json")), None);
        write_text(&folder.join("broken.json"), "{").unwrap();
        assert_eq!(read_json(&folder.join("broken.json")), None);
        write_json(&folder.join("whole.json"), &serde_json::json!({"a": 1}), false).unwrap();
        assert_eq!(read_json(&folder.join("whole.json")), Some(serde_json::json!({"a": 1})));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn only_old_files_not_being_kept_are_pruned() {
        let folder = folder("prune");
        let (old, kept, new) = (folder.join("old"), folder.join("kept"), folder.join("new"));
        for file in [&old, &kept, &new] {
            write_text(file, "x").unwrap();
        }
        let long_ago = SystemTime::now() - Duration::from_secs(3 * 3600);
        for file in [&old, &kept] {
            std::fs::File::options().write(true).open(file).unwrap().set_modified(long_ago).unwrap();
        }
        prune([old.clone(), kept.clone(), new.clone()], Some(1.0), &[kept.clone()]);
        assert_eq!((old.exists(), kept.exists(), new.exists()), (false, true, true));
        prune([kept.clone()], None, &[]);
        assert!(kept.exists());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
