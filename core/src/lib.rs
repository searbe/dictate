//! Dictate's engine: recording, speech-to-text, voices, the transcript of a call, the language model. Used by
//! dictate-core (main.rs: the program the Python app talks to) and by the app itself (app/).
/// A line in the log (our error output, which is Dictate's: the journal), written whole: in pieces, as
/// eprintln! writes it, it lands in the middle of a line Dictate is writing.
#[macro_export]
macro_rules! log {
    ($($part:tt)*) => {{
        use std::io::Write;
        let _ = std::io::stderr().write_all((format!($($part)*) + "\n").as_bytes());
    }};
}


pub mod call;
pub mod echo;
pub mod live;
pub mod llm;
pub mod models;
pub mod paths;
pub mod prompts;
pub mod proto;
pub mod record;
pub mod store;
pub mod voices;
