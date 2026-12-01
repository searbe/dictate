//! Where Dictate's things are. The folder it's installed in (root) holds models/, bin/llama/ and, unless
//! DICTATE_DATA says otherwise, data/: your dictations, recordings, transcripts, settings, refinements.
use std::path::PathBuf;

/// $DICTATE_ROOT, else the nearest folder above the program that has models/ in it, else where it's run from.
pub fn root() -> PathBuf {
    if let Some(root) = std::env::var_os("DICTATE_ROOT") {
        return root.into();
    }
    let here = std::env::current_exe().ok();
    let above = here.iter().flat_map(|exe| exe.ancestors()).find(|folder| folder.join("models").is_dir());
    above.map(PathBuf::from).unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
}

/// $DICTATE_DATA (the tests use their own), else data/ in root().
pub fn data() -> PathBuf {
    std::env::var_os("DICTATE_DATA").map_or_else(|| root().join("data"), PathBuf::from)
}

pub fn models() -> PathBuf {
    root().join("models")
}
