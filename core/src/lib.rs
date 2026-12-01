//! Dictate's engine: recording, speech-to-text, voices, the transcript of a call, the language model. Used by
//! dictate-core (main.rs: the program the Python app talks to) and by the app itself (app/).
/// A line in the log (our error output: the journal), e.g. "14:02:07.315 app: quitting: Quit chosen from the
/// menu". Written whole: in pieces, as eprintln! writes it, it lands in the middle of a line another part of
/// Dictate is writing.
#[macro_export]
macro_rules! log {
    ($($part:tt)*) => {
        $crate::log_line(&format!($($part)*))
    };
}

#[doc(hidden)]
pub fn log_line(text: &str) {
    use std::io::Write;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let (mut local, seconds) = (unsafe { std::mem::zeroed::<libc::tm>() }, now.as_secs() as libc::time_t);
    unsafe { libc::localtime_r(&seconds, &mut local) };
    let line = format!("{:02}:{:02}:{:02}.{:03} {text}\n", local.tm_hour, local.tm_min, local.tm_sec, now.subsec_millis());
    let _ = std::io::stderr().write_all(line.as_bytes());
}

pub mod activewin;
pub mod audio;
pub mod call;
pub mod capture;
pub mod echo;
pub mod headsets;
pub mod history;
pub mod hotkey;
pub mod live;
pub mod llm;
pub mod microphone;
pub mod models;
pub mod notify;
pub mod pace;
pub mod paste;
pub mod paths;
pub mod playback;
pub mod prompts;
pub mod proto;
pub mod record;
pub mod refine;
pub mod remembered;
pub mod refinements;
pub mod remote;
pub mod session;
pub mod settings;
pub mod sharing;
pub mod store;
pub mod summary;
pub mod topics;
pub mod transcripts;
pub mod voices;
pub mod waiting;
