//! Sharing transcripts with Claude Code, one request at a time, only as you choose (the meeting-notes skill).
//!
//! A Claude Code session runs scripts/meeting_notes.py "<what it's looking for>", which connects to this Dictate
//! through a Unix socket in your runtime folder (XDG_RUNTIME_DIR: yours only; nothing goes over the network, and
//! a connection from another user is refused). Dictate asks you, in a window above the others, which transcripts
//! to give it, if any, and of each its summary, its topics or what was said (any of them); closing it, Escape, or
//! not answering within WAIT is refusing. Only then is what you chose sent back, and the script prints it in that
//! session, which sends it to Anthropic like anything else said there. Nothing is remembered: the next request
//! asks again. While "Let Claude Code ask for transcripts" is off in Settings (as it is to begin with), every
//! request is refused without asking. Every request is logged: when, from which folder, what for, and what was
//! shared.
//!
//! A request: one JSON line, {"topic": "...", "from": "<the session's folder>", "since"?, "until"?: "<a local
//! time, ISO>"} (when the calls it's looking for were: either or both). The answer: one JSON line,
//! {"shared": [{"title", "parts": [of "summary", "topics", "transcript"], "text"}]} or {"refused": "<why>"}.
//!
//! Also here: which transcripts the window puts first and what it says will be shared (keywords, relevance,
//! arrange, saying: the window itself is the app's), and Dictate in Claude Code (ClaudeCode): the /meeting-notes
//! skill (skills/meeting-notes), installed for all your sessions (~/.claude/skills/meeting-notes), and blocking
//! Claude Code from reading Dictate's data folder itself, so the window is the only way it gets them.
//!
//! The block is a deny rule in ~/.claude/settings.json (permissions.deny: Read of the data folder, which also
//! stops writing there). Claude Code applies it to its file tools and to the shell commands it recognises as
//! reading a file (cat, head, tail, sed, redirections...), from the next request, in every session; not to a
//! program that opens the files itself (a Python script): only its sandbox would stop that (Claude Code's docs,
//! permissions). It's on unless you turn it off (Settings: e.g. while developing Dictate with Claude Code), and
//! installing the skill turns it on. Only Dictate's own rules are added or removed.
use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{NaiveDate, NaiveDateTime};
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};

use crate::{paths, store};

/// To choose before it counts as refusing (within the 10 min a Claude Code command may take).
pub const WAIT: Duration = Duration::from_secs(540);
pub const LONGEST: usize = 2000; // characters: what it's looking for, at most (shown in the window)
const FROM_LONGEST: usize = 500; // characters: the folder it says it's asked from, at most
const LINE_LONGEST: u64 = 1 << 20; // bytes of a request read at most: more than that isn't one

/// The window's title, and its headings: the transcripts that come first, and the rest.
pub const TITLE: &str = "Share transcripts with Claude Code?";
pub const MATCHED: &str = "Mentions what Claude is looking for";
pub const DURING: &str = "When Claude is looking for";
pub const OTHERS: &str = "Other transcripts";

/// What of a transcript can be shared (in its Markdown's order).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Part {
    Summary,
    Topics,
    Transcript,
}

impl Part {
    pub const ALL: [Part; 3] = [Part::Summary, Part::Topics, Part::Transcript];

    /// As the answer names it.
    pub fn name(self) -> &'static str {
        match self {
            Part::Summary => "summary",
            Part::Topics => "topics",
            Part::Transcript => "transcript",
        }
    }

    /// Its checkbox in the window.
    pub fn label(self) -> &'static str {
        match self {
            Part::Summary => "Summary",
            Part::Topics => "Topics",
            Part::Transcript => "Transcript",
        }
    }

    /// Of several transcripts.
    pub fn plural(self) -> &'static str {
        match self {
            Part::Summary => "summaries",
            Part::Topics => "topics",
            Part::Transcript => "transcripts",
        }
    }
}

/// The time asked about: (since, until), either None (no limit that way).
pub type During = (Option<NaiveDateTime>, Option<NaiveDateTime>);

/// What you chose to share: each transcript (its .md) and which parts of it.
pub type Shared = Vec<(PathBuf, Vec<Part>)>;

/// A saved transcript, as much of it as sharing needs (whoever reads transcripts fills it in). ended: when it
/// says it lasted until, or when it started; length: e.g. "27 min", or ""; paragraphs: (clock, who, what was
/// said); markdown: the whole file; summary: its text, or ""; topics: (title, points).
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub path: PathBuf,
    pub started: NaiveDateTime,
    pub ended: NaiveDateTime,
    pub length: String,
    pub paragraphs: Vec<(String, String, String)>,
    pub markdown: String,
    pub summary: String,
    pub topics: Vec<(String, Vec<String>)>,
}

/// What a Claude Code session asked for. topic: what it's looking for (one line, LONGEST at most); from: the
/// session's folder, or ""; during: when the calls it's looking for were, if it said.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub topic: String,
    pub from: String,
    pub during: Option<During>,
}

/// The socket a Dictate with this data folder listens on (per data folder: the tests' Dictates have their own).
pub fn address(data: &Path) -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|folder| !folder.is_empty());
    let uid = unsafe { libc::getuid() }; // (always succeeds)
    address_in(&runtime.map_or_else(|| PathBuf::from(format!("/tmp/dictate-{uid}")), PathBuf::from), data)
}

/// As address(), in this runtime folder. scripts/meeting_notes.py works out the same name.
pub fn address_in(runtime: &Path, data: &Path) -> PathBuf {
    let digest = Sha1::digest(resolved(data).as_os_str().as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    runtime.join(format!("dictate-{}.sock", &hex[..10]))
}

/// The folder's full path, its links followed (or, if it isn't there, as it's written from here).
fn resolved(path: &Path) -> PathBuf {
    path.canonicalize().or_else(|_| std::path::absolute(path)).unwrap_or_else(|_| path.to_path_buf())
}

/// The user id of the process at the other end of a Unix socket (Linux: SO_PEERCRED).
pub fn peer_uid(conn: &UnixStream) -> io::Result<u32> {
    let mut creds = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut size = size_of::<libc::ucred>() as libc::socklen_t;
    // (the kernel fills in creds, at most size bytes of it)
    let got = unsafe {
        libc::getsockopt(conn.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut creds).cast(), &mut size)
    };
    if got == 0 { Ok(creds.uid) } else { Err(io::Error::last_os_error()) }
}

/// How the server asks. allowed(): whether asking is turned on (Settings). ask(request): ask you, and return
/// what to share once you've answered (None, or nothing: refused); it's called on a thread of its own and may
/// take as long as you do. too_late(request): you haven't answered within wait, so it's refused: close the
/// window (ask's answer no longer matters, but it should return). read(path): the saved transcript at path, or
/// None if it has gone.
pub struct Asking {
    pub allowed: Box<dyn Fn() -> bool + Send + Sync>,
    pub ask: Box<dyn Fn(&Request) -> Option<Shared> + Send + Sync>,
    pub too_late: Box<dyn Fn(&Request) + Send + Sync>,
    pub read: Box<dyn Fn(&Path) -> Option<Saved> + Send + Sync>,
    pub wait: Duration, // WAIT (shorter in tests)
}

struct Inner {
    asking: Asking,
    busy: AtomicBool, // a request is being answered: another is refused
}

/// Listens for requests while Dictate runs, until close() (or it's dropped).
pub struct Server {
    path: PathBuf,
    listener: Arc<UnixListener>,
    closed: Mutex<bool>,
}

impl Server {
    /// Listen at path (address(&paths::data())), answering as asking says.
    pub fn start(path: &Path, asking: Asking) -> io::Result<Server> {
        if let Some(folder) = path.parent() {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
        }
        let _ = std::fs::remove_file(path); // (left by a Dictate that crashed: only one can run)
        let listener = Arc::new(listen(path)?);
        let inner = Arc::new(Inner { asking, busy: AtomicBool::new(false) });
        let accepting = listener.clone();
        std::thread::Builder::new().name("sharing".into()).spawn(move || {
            // (until it's closed: accept fails then)
            while let Ok((conn, _)) = accepting.accept() {
                let inner = inner.clone();
                std::thread::spawn(move || {
                    let peer = peer_uid(&conn);
                    inner.handle(conn, peer, unsafe { libc::getuid() });
                });
            }
        })?;
        Ok(Server { path: path.to_path_buf(), listener, closed: Mutex::new(false) })
    }

    /// Where it listens.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stop listening, and take the socket away. A request being answered still gets its answer.
    pub fn close(&self) {
        let mut closed = self.closed.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !*closed {
            *closed = true;
            // (wakes the thread waiting in accept, which a plain close of our copy wouldn't)
            unsafe { libc::shutdown(self.listener.as_raw_fd(), libc::SHUT_RDWR) };
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.close();
    }
}

/// A socket listening at path, rw for you only from before anyone can connect (its mode is set between binding
/// and listening; not with the umask, which is the whole program's: a file another thread made meanwhile would
/// get it too).
fn listen(path: &Path) -> io::Result<UnixListener> {
    let name = path.as_os_str().as_bytes();
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() }; // (all zeros is a valid, empty address)
    if name.len() >= addr.sun_path.len() || name.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is too long for a socket", path.display())));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (to, from) in addr.sun_path.iter_mut().zip(name) {
        *to = *from as libc::c_char;
    }
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let socket = unsafe { OwnedFd::from_raw_fd(fd) }; // (ours alone: just made)
    let size = size_of::<libc::sockaddr_un>() as libc::socklen_t;
    if unsafe { libc::bind(fd, (&raw const addr).cast(), size) } != 0 {
        return Err(io::Error::last_os_error());
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    if unsafe { libc::listen(fd, 2) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(UnixListener::from(socket))
}

fn reply(mut conn: &UnixStream, answer: &Value) {
    let _ = conn.write_all(format!("{answer}\n").as_bytes());
}

fn refused(conn: &UnixStream, why: &str) {
    reply(conn, &json!({"refused": why}));
}

/// A local time as the script sends it (ISO: "2026-11-10T09:00", with a space instead, with seconds, or only the
/// day: its start), or None.
pub fn moment(text: &str) -> Option<NaiveDateTime> {
    let formats = ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"];
    formats.iter().find_map(|format| NaiveDateTime::parse_from_str(text, format).ok()).or_else(|| {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").ok().and_then(|day| day.and_hms_opt(0, 0, 0))
    })
}

/// A request's "since" or "until": Ok(None) if it isn't given, Err if it isn't a time.
fn limit(value: Option<&Value>) -> Result<Option<NaiveDateTime>, ()> {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => Ok(None),
        Some(Value::String(text)) if text.is_empty() => Ok(None),
        Some(Value::String(text)) => moment(text).map(Some).ok_or(()),
        Some(_) => Err(()),
    }
}

/// A request's "topic" or "from" as text (a number as it's written).
fn text_of(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

impl Inner {
    /// Answer the request on conn, from the user peer (if that could be told); me: who Dictate runs as.
    fn handle(self: &Arc<Self>, conn: UnixStream, peer: io::Result<u32>, me: u32) {
        let asking = &self.asking;
        let patience = Some(asking.wait + Duration::from_secs(30));
        let _ = (conn.set_read_timeout(patience), conn.set_write_timeout(patience));
        let Ok(peer) = peer else { return };
        if peer != me {
            crate::log!("sharing: refused a request from another user");
            return refused(&conn, "Dictate only answers its own user.");
        }
        let mut line = String::new();
        if BufReader::new((&conn).take(LINE_LONGEST)).read_line(&mut line).is_err() {
            return;
        }
        let line = if line.trim().is_empty() { "{}" } else { line.as_str() };
        let Ok(Value::Object(request)) = serde_json::from_str::<Value>(line) else { return };
        let topic = text_of(request.get("topic")).split_whitespace().collect::<Vec<_>>().join(" ");
        let topic: String = topic.chars().take(LONGEST).collect();
        let from: String = text_of(request.get("from")).chars().take(FROM_LONGEST).collect();
        let (Ok(since), Ok(until)) = (limit(request.get("since")), limit(request.get("until"))) else {
            return refused(&conn, "The request's since or until wasn't a time.");
        };
        let during = (since.is_some() || until.is_some()).then_some((since, until));
        let side = |limit: Option<NaiveDateTime>| limit.map_or("…".to_string(), |at| at.to_string());
        let times = |(since, until)| format!(" from {} to {}", side(since), side(until));
        let said_when = during.map_or(String::new(), times);
        let asker = if from.is_empty() { "?" } else { &from };
        crate::log!("sharing: Claude Code (in {asker}) asked for transcripts about {topic:?}{said_when}");
        if !(asking.allowed)() {
            crate::log!("sharing: refused (asking is turned off in Settings)");
            return refused(&conn, "Sharing transcripts with Claude Code is turned off in Dictate's Settings (Let \
                                   Claude Code ask for transcripts).");
        }
        if topic.is_empty() {
            return refused(&conn, "The request didn't say what it's looking for.");
        }
        if self.busy.swap(true, Ordering::SeqCst) {
            crate::log!("sharing: refused (another request is being answered)");
            return refused(&conn, "Dictate is already asking about another request.");
        }
        let request = Request { topic, from, during };
        let chosen = self.ask(&request);
        self.busy.store(false, Ordering::SeqCst);
        let shared = chosen.clone().flatten().unwrap_or_default();
        if shared.is_empty() {
            crate::log!("sharing: refused{}", if chosen.is_some() { "" } else { " (no answer in time)" });
            return refused(&conn, "The user chose not to share any transcripts.");
        }
        let out: Vec<Value> =
            shared.iter().filter_map(|(path, parts)| Some(part(&(asking.read)(path)?, parts))).collect();
        let names: Vec<String> = shared
            .iter()
            .map(|(path, parts)| {
                let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                format!("{stem} ({})", parts.iter().map(|part| part.name()).collect::<Vec<_>>().join(", "))
            })
            .collect();
        crate::log!("sharing: shared {}", names.join(", "));
        reply(&conn, &json!({"shared": out}));
    }

    /// Your answer (Some(None): you refused), or None if there was none within the wait (too late: refused).
    fn ask(self: &Arc<Self>, request: &Request) -> Option<Option<Shared>> {
        let (answered, answer) = channel();
        let (inner, asked) = (self.clone(), request.clone());
        std::thread::spawn(move || {
            let _ = answered.send((inner.asking.ask)(&asked)); // (nobody's waiting any more, if it's too late)
        });
        match answer.recv_timeout(self.asking.wait) {
            Ok(chosen) => Some(chosen),
            Err(RecvTimeoutError::Timeout) => {
                (self.asking.too_late)(request);
                None
            }
            Err(RecvTimeoutError::Disconnected) => Some(None), // (the question failed: refused)
        }
    }
}

/// The line of a transcript's Markdown saying how long it lasted ("Lasted 27 min, until 10:27."), if it has one.
fn lasted(markdown: &str) -> Option<&str> {
    markdown.lines().find(|line| {
        let Some(rest) = line.strip_prefix("Lasted ") else { return false };
        let Some(at) = rest.rfind(", until ") else { return false };
        let clock = rest[at + ", until ".len()..].as_bytes();
        let digits = |range: std::ops::Range<usize>| clock[range].iter().all(u8::is_ascii_digit);
        at > 0 && clock.len() == 6 && digits(0..2) && clock[2] == b':' && digits(3..5) && clock[5] == b'.'
    })
}

/// The summary as part of the transcript's Markdown (its headings a level down, under "## Summary").
fn summary_markdown(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let down = |line: &str| if line.starts_with("## ") { format!("#{line}") } else { line.to_string() };
    format!("\n## Summary\n\n{}\n", text.split('\n').map(down).collect::<Vec<_>>().join("\n"))
}

/// What's shared of a saved transcript: those of its summary, its topics and what was said (as its Markdown has
/// them, under ## Summary, ## Topics and ## Transcript, after how long it lasted). Never its recordings or
/// voiceprints. {"title", "parts", "text"}.
pub fn part(saved: &Saved, parts: &[Part]) -> Value {
    let mut title = format!("Transcript, {}", saved.started.format("%A %-d %B %Y, %H:%M"));
    if !saved.length.is_empty() {
        title += &format!(" ({})", saved.length);
    }
    let mut text = lasted(&saved.markdown).map_or(String::new(), |line| format!("{line}\n"));
    if parts.contains(&Part::Summary) {
        text += &summary_markdown(&saved.summary);
    }
    if parts.contains(&Part::Topics) {
        let heading = "\n## Topics\n";
        if let Some(begins) = saved.markdown.find(heading) {
            let after = begins + heading.len();
            let ends = saved.markdown[after..].find("\n## ").map_or(saved.markdown.len(), |at| after + at);
            text += saved.markdown[begins..ends].trim_end_matches('\n');
            text += "\n";
        }
    }
    if parts.contains(&Part::Transcript) {
        text += "\n## Transcript\n";
        for (clock, who, said) in &saved.paragraphs {
            text += &format!("\n**{clock} {who}:** {said}\n");
        }
    }
    let given: Vec<&str> = Part::ALL.iter().filter(|part| parts.contains(part)).map(|part| part.name()).collect();
    json!({"title": title, "parts": given, "text": text})
}

// --- Which transcripts the window puts first ---
// Those that mention what it's looking for come first, under a heading of their own, set to share their summary.
// If it said when, only calls during that time (any of it) come first: those that mention it, or if none do, all
// of them. Mentioning is plain word matching, of the request's words that say what it's about (not everyday ones
// like "about", "recent", "team" or "morning": every call has those, and the time is said apart), in each
// transcript's summary and topics (not all it said: a long call says almost every word somewhere), at least two
// of them if the request has three or more; the rest under "Other transcripts", not shared.

/// Words of 4+ letters too common in a request to say what it's about.
const EVERYDAY: &str = "
about above after again against also among another anyone anything around asked back because been before being
below between both call calls came come could decided decision decisions discuss discussed discussing discussion
does doing done down during each either else even ever every everyone everything find first from further gave
give given goes going good great have having help here into itself just keep kind know last later like look
looking made make many maybe meeting meetings might more most much must need needs never next notes nothing once
only other others over part please point points pretty quite rather really recent recently relevant request
requests right said same says should show since some someone something soon still such sure take talk talked
talking team tell than that their them then there these they thing things think this those though through time
today told took under until update upon used using very want wanted week well went were what whatever when where
whether which while whole will with within without work would year yesterday your yours
morning afternoon evening tonight earlier tomorrow hour hours minutes days weeks month monday tuesday wednesday
thursday friday saturday sunday
";

/// The words of a request that say what it's about: 4+ letters, not EVERYDAY (in alphabetical order).
pub fn keywords(topic: &str) -> Vec<String> {
    let lower = topic.to_lowercase();
    let words = lower.split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()));
    let found: BTreeSet<&str> = words.filter(|word| word.len() >= 4).collect();
    let everyday = |word: &&str| EVERYDAY.split_whitespace().any(|common| common == *word);
    found.into_iter().filter(|word| !everyday(word)).map(String::from).collect()
}

/// Which of words (lower case) its summary and topics mention (not its whole text: a long call says almost
/// every word somewhere). A word is mentioned where it begins a word: "budget" in "budgets", not in "prebudget".
pub fn relevance(saved: &Saved, words: &[String]) -> Vec<String> {
    let mut text = saved.summary.clone();
    for (title, points) in &saved.topics {
        text += &format!(" {title} {}", points.join(" "));
    }
    let text = text.to_lowercase();
    let begins_a_word = |at: usize| !text[..at].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_');
    let mentioned = |word: &str| !word.is_empty() && text.match_indices(word).any(|(at, _)| begins_a_word(at));
    words.iter().filter(|word| mentioned(word)).cloned().collect()
}

/// Whether a transcript matching these of words is about it: two of them if there are three or more.
pub fn enough(matched: &[String], words: &[String]) -> bool {
    matched.len() >= if words.len() >= 3 { 2 } else { 1 }
}

/// When a call started, as the window says it above its buttons: "Mon 19 Oct 10:00".
pub fn when(started: NaiveDateTime) -> String {
    started.format("%a %-d %b %H:%M").to_string()
}

/// Whether the call was going on at any time from since to until (either None: no limit that way).
pub fn overlaps(saved: &Saved, during: During) -> bool {
    let (since, until) = during;
    since.is_none_or(|since| saved.ended >= since) && until.is_none_or(|until| saved.started <= until)
}

/// The time asked about, in words: e.g. "From Tue 10 Nov 00:00 to 12:00".
pub fn describe(during: During) -> String {
    let full = "%a %-d %b %H:%M";
    match during {
        (Some(since), Some(until)) => {
            let end = until.format(if until.date() == since.date() { "%H:%M" } else { full });
            format!("From {} to {end}", since.format(full))
        }
        (Some(since), None) => format!("Since {}", since.format(full)),
        (None, Some(until)) => format!("Until {}", until.format(full)),
        (None, None) => String::new(),
    }
}

/// "a", "a and b", "a, b and c".
pub fn join(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [only] => only.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// A summary's words without its headings and bold marks: what a row shows of it. "" if it has none, and then
/// its Summary can't be ticked.
pub fn overview(summary: &str) -> String {
    let heading = |line: &str| line.starts_with('#') && line.trim_start_matches('#').starts_with(' ');
    let lines: Vec<&str> = summary.split('\n').map(|line| if heading(line) { "" } else { line }).collect();
    lines.join("\n").replace("**", "").trim().to_string()
}

/// A transcript's row in the window. index: which of the transcripts given; matched: the words it mentions, if
/// enough of them; ticked: what it's set to share to begin with.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub index: usize,
    pub matched: Vec<String>,
    pub ticked: Vec<Part>,
}

/// The transcripts under one heading (MATCHED, DURING or OTHERS).
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub title: &'static str,
    pub rows: Vec<Row>,
}

/// The window's list for a request: the transcripts that come first (MATCHED, or DURING), then the rest (OTHERS),
/// newest first in each; a group with none is left out (with only one kind, the window gives it no heading).
/// Transcripts in which nothing was said aren't listed.
pub fn arrange(saved: &[Saved], topic: &str, during: Option<During>) -> Vec<Group> {
    let words = keywords(topic);
    let mut items: Vec<(usize, Vec<String>)> = Vec::new();
    for (index, it) in saved.iter().enumerate().filter(|(_, it)| !it.paragraphs.is_empty()) {
        let matched = relevance(it, &words);
        items.push((index, if enough(&matched, &words) { matched } else { Vec::new() }));
    }
    items.sort_by_key(|(index, _)| std::cmp::Reverse(saved[*index].started));
    let mentions = |item: &&(usize, Vec<String>)| !item.1.is_empty();
    let (mut first, mut heading): (Vec<_>, _) = (items.iter().filter(mentions).cloned().collect(), MATCHED);
    if let Some(during) = during {
        let inside: Vec<_> = items.iter().filter(|(index, _)| overlaps(&saved[*index], during)).cloned().collect();
        first = inside.iter().filter(mentions).cloned().collect();
        if first.is_empty() {
            (first, heading) = (inside, DURING);
        }
    }
    let rest: Vec<_> = items.iter().filter(|item| !first.contains(item)).cloned().collect();
    let rows = |group: Vec<(usize, Vec<String>)>, wanted: bool| -> Vec<Row> {
        let row = |(index, matched): (usize, Vec<String>)| {
            // (a summary, not the whole transcript, unasked)
            let summary = wanted && !overview(&saved[index].summary).is_empty();
            Row { index, matched, ticked: if summary { vec![Part::Summary] } else { Vec::new() } }
        };
        group.into_iter().map(row).collect()
    };
    let groups = [Group { title: heading, rows: rows(first, true) }, Group { title: OTHERS, rows: rows(rest, false) }];
    groups.into_iter().filter(|group| !group.rows.is_empty()).collect()
}

/// What will be shared, said above the window's buttons. picked: when each transcript chosen started, and which
/// parts of it, in the list's order. The same parts of several transcripts are said once.
pub fn saying(picked: &[(NaiveDateTime, Vec<Part>)]) -> String {
    let mut alike: Vec<(Vec<Part>, Vec<String>)> = Vec::new();
    for (started, parts) in picked.iter().filter(|(_, parts)| !parts.is_empty()) {
        let parts: Vec<Part> = Part::ALL.into_iter().filter(|part| parts.contains(part)).collect();
        match alike.iter_mut().find(|(same, _)| *same == parts) {
            Some((_, whens)) => whens.push(when(*started)),
            None => alike.push((parts, vec![when(*started)])),
        }
    }
    if alike.is_empty() {
        return "Nothing chosen to share.".to_string();
    }
    let said = |(parts, whens): &(Vec<Part>, Vec<String>)| {
        let name = |part: &Part| if whens.len() > 1 { part.plural() } else { part.name() }.to_string();
        format!("the {} of {}", join(&parts.iter().map(name).collect::<Vec<_>>()), join(whens))
    };
    format!("Sharing {}.", alike.iter().map(said).collect::<Vec<_>>().join("; "))
}

// --- Dictate in Claude Code ---

/// Where Claude Code's things and Dictate's are: home (~), Dictate's data folder (what the block covers) and the
/// folder Dictate is installed in (the skill and its script).
#[derive(Clone, Debug)]
pub struct ClaudeCode {
    pub home: PathBuf,
    pub data: PathBuf,
    pub root: PathBuf,
}

impl ClaudeCode {
    /// Yours: $HOME, and this Dictate's folders.
    pub fn here() -> ClaudeCode {
        let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
        ClaudeCode { home, data: paths::data(), root: paths::root() }
    }

    pub fn settings_file(&self) -> PathBuf {
        self.home.join(".claude").join("settings.json")
    }

    pub fn skill_dir(&self) -> PathBuf {
        self.home.join(".claude").join("skills").join("meeting-notes")
    }

    /// The deny rules that block reading data (and writing there): "//" makes the path absolute.
    pub fn rules(&self) -> Vec<String> {
        vec![format!("Read(/{}/**)", resolved(&self.data).display())]
    }

    /// ~/.claude/settings.json, or {} if there isn't one. An error if it isn't JSON: it's not ours to overwrite.
    fn settings(&self) -> io::Result<Map<String, Value>> {
        let file = self.settings_file();
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
            Err(err) => return Err(err),
        };
        if text.trim().is_empty() {
            return Ok(Map::new());
        }
        let wrong = |why: String| io::Error::new(io::ErrorKind::InvalidData, format!("{} {why}", file.display()));
        match serde_json::from_str(&text) {
            Ok(Value::Object(found)) => Ok(found),
            Ok(_) => Err(wrong("isn't a JSON object".into())),
            Err(err) => Err(wrong(format!("isn't JSON: {err}"))),
        }
    }

    /// Whether Claude Code is blocked from reading Dictate's data folder (all of Dictate's rules are there).
    pub fn blocked(&self) -> bool {
        let Ok(found) = self.settings() else { return false };
        let deny = found.get("permissions").and_then(|permissions| permissions.get("deny"));
        let Some(deny) = deny.and_then(Value::as_array) else { return false };
        self.rules().iter().all(|rule| deny.iter().any(|there| there.as_str() == Some(rule)))
    }

    /// Add Dictate's deny rules to ~/.claude/settings.json (on), or take them out, leaving everything else as it
    /// was. An error if the file isn't JSON (or its permissions aren't what Claude Code writes), or can't be
    /// written: it's left alone then.
    pub fn set_blocked(&self, on: bool) -> io::Result<()> {
        let file = self.settings_file();
        let wrong = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("{} {what}", file.display()));
        let mut found = self.settings()?;
        let permissions = found.entry("permissions").or_insert_with(|| json!({}));
        let permissions = permissions.as_object_mut().ok_or_else(|| wrong("has permissions that aren't an object"))?;
        let ours = self.rules();
        let mut deny = match permissions.get("deny") {
            None => Vec::new(),
            Some(Value::Array(deny)) => deny.clone(),
            Some(_) => return Err(wrong("has a permissions.deny that isn't a list")),
        };
        deny.retain(|rule| !ours.iter().any(|our| rule.as_str() == Some(our)));
        if on {
            deny.extend(ours.into_iter().map(Value::String));
        }
        if deny.is_empty() {
            permissions.remove("deny");
        } else {
            permissions.insert("deny".into(), Value::Array(deny));
        }
        if permissions.is_empty() {
            found.remove("permissions");
        }
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let text = serde_json::to_string_pretty(&Value::Object(found)).map_err(io::Error::other)?;
        store::write_text(&file, &(text + "\n"))
    }

    pub fn skill_installed(&self) -> bool {
        self.skill_dir().join("SKILL.md").exists()
    }

    /// Install /meeting-notes for every Claude Code session (pointing at this copy of Dictate's script), and
    /// block reading Dictate's data folder.
    pub fn install_skill(&self) -> io::Result<()> {
        let skill = std::fs::read_to_string(self.root.join("skills").join("meeting-notes").join("SKILL.md"))?;
        let script = self.root.join("scripts").join("meeting_notes.py");
        std::fs::create_dir_all(self.skill_dir())?;
        store::write_text(&self.skill_dir().join("SKILL.md"), &skill.replace("{SCRIPT}", &script.to_string_lossy()))?;
        self.set_blocked(true)
    }

    /// Take /meeting-notes out of Claude Code (the block stays as it is: it's turned off on its own).
    pub fn remove_skill(&self) {
        let _ = std::fs::remove_dir_all(self.skill_dir());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::FileTypeExt;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::{Receiver, Sender};

    const BUDGET: &str = "# Transcript, Monday 19 October 2026, 10:00

Lasted 27 min, until 10:27.

## Summary

### Overview
They went through the demo budget.

## Topics

- **Demo budget** (Speaker 1, Me): Budget first.

## Transcript

**10:00:05 Speaker 1:** Shall we go through the demo budget?

**10:00:09 Me:** Yes, the budget first.
";
    const WEATHER: &str = "# Transcript, Tuesday 20 October 2026, 16:30

Lasted 5 min, until 16:35.

**16:30:02 Speaker 1:** Lovely weather today.
";
    const SUMMARY: &str = "## Overview\nThey went through the demo budget.";

    fn at(text: &str) -> NaiveDateTime {
        moment(text).unwrap()
    }

    fn said(lines: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
        lines.iter().map(|(clock, who, text)| (clock.to_string(), who.to_string(), text.to_string())).collect()
    }

    /// Monday's call, about the demo budget, with a summary and topics.
    fn budget() -> Saved {
        Saved {
            path: PathBuf::from("/nowhere/transcripts/2026-10-19 10.00.00.md"),
            started: at("2026-10-19 10:00"),
            ended: at("2026-10-19 10:27"),
            length: "27 min".into(),
            paragraphs: said(&[
                ("10:00:05", "Speaker 1", "Shall we go through the demo budget?"),
                ("10:00:09", "Me", "Yes, the budget first."),
            ]),
            markdown: BUDGET.into(),
            summary: SUMMARY.into(),
            topics: vec![("Demo budget".into(), vec!["Budget first.".into()])],
        }
    }

    /// Tuesday's, with neither.
    fn weather() -> Saved {
        Saved {
            path: PathBuf::from("/nowhere/transcripts/2026-10-20 16.30.00.md"),
            started: at("2026-10-20 16:30"),
            ended: at("2026-10-20 16:35"),
            length: "5 min".into(),
            paragraphs: said(&[("16:30:02", "Speaker 1", "Lovely weather today.")]),
            markdown: WEATHER.into(),
            summary: String::new(),
            topics: Vec::new(),
        }
    }

    /// A 09:00 call on a day of October 2026 with this summary.
    fn other(day: u32, summary: &str, text: &str) -> Saved {
        let started = at(&format!("2026-10-{day} 09:00"));
        Saved {
            path: PathBuf::from(format!("/nowhere/transcripts/2026-10-{day} 09.00.00.md")),
            started,
            ended: started,
            length: String::new(),
            paragraphs: said(&[("09:00:00", "Speaker 1", text)]),
            markdown: format!("# Transcript\n\n**09:00:00 Speaker 1:** {text}\n"),
            summary: summary.into(),
            topics: Vec::new(),
        }
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dictate-sharing-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// A Dictate listening in a folder of its own, where you answer as choose says; with what was asked of you,
    /// and how often it was too late.
    struct Listening {
        folder: PathBuf,
        server: Server,
        asked: Arc<Mutex<Vec<Request>>>,
        late: Arc<AtomicUsize>,
    }

    impl Drop for Listening {
        fn drop(&mut self) {
            self.server.close();
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    fn listening(
        name: &str, allowed: bool, wait: Duration, choose: impl Fn(&Request) -> Option<Shared> + Send + Sync + 'static,
    ) -> Listening {
        let folder = folder(name);
        let (asked, late) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
        let (requests, lates) = (asked.clone(), late.clone());
        let asking = Asking {
            allowed: Box::new(move || allowed),
            ask: Box::new(move |request| {
                requests.lock().unwrap().push(request.clone());
                choose(request)
            }),
            too_late: Box::new(move |_| {
                lates.fetch_add(1, Ordering::SeqCst);
            }),
            read: Box::new(|path| [budget(), weather()].into_iter().find(|saved| saved.path == path)),
            wait,
        };
        let server = Server::start(&address_in(&folder.join("run"), &folder.join("data")), asking).unwrap();
        Listening { folder, server, asked, late }
    }

    /// Send a request as the skill's script does, and wait for the answer (Null: closed without one).
    fn ask(path: &Path, line: &str) -> Value {
        let mut conn = UnixStream::connect(path).unwrap();
        conn.write_all(format!("{line}\n").as_bytes()).unwrap();
        let mut answer = String::new();
        BufReader::new(conn).read_line(&mut answer).unwrap();
        serde_json::from_str(&answer).unwrap_or(Value::Null)
    }

    fn summaries(_: &Request) -> Option<Shared> {
        Some(vec![(budget().path, vec![Part::Summary])])
    }

    const ABOUT_BUDGET: &str = r#"{"topic": "the demo budget", "from": "/home/me/project"}"#;

    #[test]
    fn the_socket_is_named_after_the_data_folder_in_the_runtime_folder() {
        let data = Path::new("/nowhere/dictate/data");
        // (as scripts/meeting_notes.py works it out: the first 10 of the path's SHA-1, in hex)
        assert_eq!(address_in(Path::new("/run/user/1000"), data), Path::new("/run/user/1000/dictate-3c856378de.sock"));
        let other = Path::new("/nowhere/other/data");
        assert_ne!(address_in(Path::new("/run"), data), address_in(Path::new("/run"), other));
        let here = folder("address");
        std::os::unix::fs::symlink(&here, here.join("link")).unwrap();
        assert_eq!(address_in(&here, &here.join("link")), address_in(&here, &here)); // (links followed)
        std::fs::remove_dir_all(here).unwrap();
    }

    #[test]
    fn it_is_off_until_turned_on_and_then_refused_without_asking() {
        let dictate = listening("off", false, WAIT, summaries);

        let answer = ask(dictate.server.path(), ABOUT_BUDGET);

        assert!(answer["refused"].as_str().unwrap().contains("turned off in Dictate's Settings"));
        assert!(dictate.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn it_asks_saying_what_for_and_shares_what_is_chosen() {
        let dictate = listening("asks", true, WAIT, summaries);

        let answer = ask(dictate.server.path(), ABOUT_BUDGET);

        let asked = dictate.asked.lock().unwrap().clone();
        assert_eq!(asked, [Request { topic: "the demo budget".into(), from: "/home/me/project".into(), during: None }]);
        let shared = answer["shared"].as_array().unwrap();
        assert_eq!(shared.len(), 1);
        assert_eq!(shared[0]["title"], "Transcript, Monday 19 October 2026, 10:00 (27 min)");
        assert_eq!(shared[0]["parts"], json!(["summary"]));
        let text = shared[0]["text"].as_str().unwrap();
        assert!(text.contains("They went through the demo budget.") && !text.contains("Lovely weather"));
        assert_eq!(dictate.late.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn when_it_says_when_you_are_told_and_a_long_request_is_one_line_cut_short() {
        let dictate = listening("when", true, WAIT, |_| None);
        let long = "budget \n ".repeat(1000);
        let (since, until) = ("2026-10-19T00:00", "2026-10-19T12:00");
        let line = json!({"topic": long, "from": "/x".repeat(400), "since": since, "until": until});

        ask(dictate.server.path(), &line.to_string());
        ask(dictate.server.path(), r#"{"topic": "since Monday", "since": "2026-10-19"}"#);

        let asked = dictate.asked.lock().unwrap().clone();
        assert_eq!(asked[0].during, Some((Some(at("2026-10-19 00:00")), Some(at("2026-10-19 12:00")))));
        assert_eq!(asked[0].topic.chars().count(), LONGEST);
        assert!(asked[0].topic.starts_with("budget budget budget") && !asked[0].topic.contains('\n'));
        assert_eq!(asked[0].from.chars().count(), 500);
        assert_eq!(asked[1].during, Some((Some(at("2026-10-19 00:00")), None)));
    }

    #[test]
    fn a_time_that_is_not_one_is_refused_before_asking() {
        let dictate = listening("time", true, WAIT, summaries);

        let answer = ask(dictate.server.path(), r#"{"topic": "the demo budget", "since": "this morning"}"#);

        assert_eq!(answer, json!({"refused": "The request's since or until wasn't a time."}));
        assert!(dictate.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn a_request_that_does_not_say_what_for_is_refused_and_one_that_is_not_json_gets_no_answer() {
        let dictate = listening("nothing", true, WAIT, summaries);

        let nothing = json!({"refused": "The request didn't say what it's looking for."});
        assert_eq!(ask(dictate.server.path(), r#"{"topic": "  "}"#), nothing);
        assert_eq!(ask(dictate.server.path(), ""), json!({"refused": "The request didn't say what it's looking for."}));
        assert_eq!(ask(dictate.server.path(), "{ not json"), Value::Null);
        assert_eq!(ask(dictate.server.path(), r#"["the demo budget"]"#), Value::Null);
        assert!(dictate.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn refusing_or_choosing_nothing_shares_nothing() {
        for (name, choice) in [("refuse", None), ("empty", Some(Vec::new()))] {
            let dictate = listening(name, true, WAIT, move |_| choice.clone());

            let answer = ask(dictate.server.path(), ABOUT_BUDGET);

            assert_eq!(answer, json!({"refused": "The user chose not to share any transcripts."}));
        }
    }

    #[test]
    fn a_transcript_that_has_gone_by_the_time_it_is_shared_is_left_out() {
        let dictate = listening("gone", true, WAIT, |_| {
            let gone = PathBuf::from("/nowhere/transcripts/2026-01-01 09.00.00.md");
            Some(vec![(gone, vec![Part::Transcript]), (weather().path, vec![Part::Transcript])])
        });

        let answer = ask(dictate.server.path(), ABOUT_BUDGET);

        let shared = answer["shared"].as_array().unwrap();
        assert_eq!(shared.len(), 1);
        assert_eq!(shared[0]["title"], "Transcript, Tuesday 20 October 2026, 16:30 (5 min)");
    }

    #[test]
    fn another_request_while_one_is_asked_is_refused() {
        let (answer_it, answered): (Sender<()>, Receiver<()>) = channel();
        let answered = Mutex::new(answered);
        let dictate = listening("busy", true, WAIT, move |_| {
            let _ = answered.lock().unwrap().recv();
            None
        });
        let path = dictate.server.path().to_path_buf();
        let first = std::thread::spawn({
            let path = path.clone();
            move || ask(&path, ABOUT_BUDGET)
        });
        while dictate.asked.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(5)); // (until the first is being asked)
        }

        let second = ask(&path, r#"{"topic": "something else"}"#);

        assert_eq!(second, json!({"refused": "Dictate is already asking about another request."}));
        answer_it.send(()).unwrap();
        assert_eq!(first.join().unwrap(), json!({"refused": "The user chose not to share any transcripts."}));
        assert_eq!(dictate.asked.lock().unwrap().len(), 1);
        // and once that's answered, the next is asked again
        answer_it.send(()).unwrap();
        ask(&path, ABOUT_BUDGET);
        assert_eq!(dictate.asked.lock().unwrap().len(), 2);
    }

    #[test]
    fn not_answering_in_time_is_refusing_and_the_window_is_told_to_close() {
        let (close, closed): (Sender<()>, Receiver<()>) = channel();
        let closed = Mutex::new(closed);
        let dictate = listening("late", true, Duration::from_millis(100), move |request| {
            let _ = closed.lock().unwrap().recv(); // (the window stays open)
            summaries(request) // (too late: it isn't shared)
        });

        let answer = ask(dictate.server.path(), ABOUT_BUDGET);

        assert_eq!(answer, json!({"refused": "The user chose not to share any transcripts."}));
        assert_eq!(dictate.late.load(Ordering::SeqCst), 1);
        drop(close);
        // and the next request is asked, not refused as if that one were still open
        let again = ask(dictate.server.path(), ABOUT_BUDGET);
        assert!(again["shared"].is_array());
    }

    #[test]
    fn only_you_can_connect() {
        let dictate = listening("yours", true, WAIT, summaries);
        let file = std::fs::metadata(dictate.server.path()).unwrap();
        assert!(file.file_type().is_socket());
        assert_eq!(file.permissions().mode() & 0o777, 0o600);
        let run = std::fs::metadata(dictate.server.path().parent().unwrap()).unwrap();
        assert_eq!(run.permissions().mode() & 0o777, 0o700);

        // and it checks who: the user at the other end is told from the connection itself
        let me = unsafe { libc::getuid() };
        let (theirs, ours) = UnixStream::pair().unwrap();
        assert_eq!(peer_uid(&ours).unwrap(), me);
        let inner = Arc::new(Inner { asking: sharing_summaries(), busy: AtomicBool::new(false) });

        inner.handle(ours, Ok(me + 1), me); // (refused before anything it sends is read)

        let mut answer = String::new();
        BufReader::new(&theirs).read_line(&mut answer).unwrap();
        assert_eq!(answer.trim(), r#"{"refused":"Dictate only answers its own user."}"#);

        // (the same request from you is answered)
        let (theirs, ours) = UnixStream::pair().unwrap();
        (&theirs).write_all(format!("{ABOUT_BUDGET}\n").as_bytes()).unwrap();
        inner.handle(ours, Ok(me), me);
        let mut answer = String::new();
        BufReader::new(&theirs).read_line(&mut answer).unwrap();
        assert!(answer.contains("shared"));
    }

    #[test]
    fn a_socket_left_by_a_dictate_that_crashed_is_replaced_and_closing_takes_it_away() {
        let dictate = listening("left", true, WAIT, summaries);
        let path = dictate.server.path().to_path_buf();
        dictate.server.close();
        assert!(!path.exists());
        assert!(UnixStream::connect(&path).is_err()); // (the script says Dictate isn't running)
        std::fs::write(&path, "").unwrap(); // (what a crash leaves isn't listened on)

        let again = Server::start(&path, sharing_summaries()).unwrap();

        assert!(ask(&path, ABOUT_BUDGET)["shared"].is_array());
        drop(again);
        assert!(!path.exists());
    }

    /// You always share Monday's summary.
    fn sharing_summaries() -> Asking {
        Asking {
            allowed: Box::new(|| true),
            ask: Box::new(summaries),
            too_late: Box::new(|_| ()),
            read: Box::new(|_| Some(budget())),
            wait: WAIT,
        }
    }

    fn text_of_parts(saved: &Saved, parts: &[Part]) -> String {
        part(saved, parts)["text"].as_str().unwrap().to_string()
    }

    #[test]
    fn any_of_its_summary_topics_and_transcript_can_be_shared() {
        let (summary, topics) = ("They went through the demo budget.", "Budget first.");
        let transcript = "Shall we go through";
        let has = |parts: &[Part]| {
            let text = text_of_parts(&budget(), parts);
            assert!(text.starts_with("Lasted 27 min, until 10:27.\n")); // (always: how long it lasted)
            (text.contains(summary), text.contains(topics), text.contains(transcript))
        };
        assert_eq!(has(&[Part::Summary]), (true, false, false));
        assert_eq!(has(&[Part::Topics]), (false, true, false));
        assert_eq!(has(&[Part::Transcript]), (false, false, true));
        assert_eq!(has(&[Part::Summary, Part::Topics]), (true, true, false));
        assert_eq!(has(&[Part::Summary, Part::Transcript]), (true, false, true));
        assert_eq!(has(&[Part::Topics, Part::Transcript]), (false, true, true));
        assert_eq!(has(&[Part::Summary, Part::Topics, Part::Transcript]), (true, true, true));
        assert_eq!(has(&[]), (false, false, false));
    }

    #[test]
    fn each_part_is_as_the_transcripts_markdown_has_it() {
        assert_eq!(
            text_of_parts(&budget(), &[Part::Summary]),
            "Lasted 27 min, until 10:27.\n\n## Summary\n\n### Overview\nThey went through the demo budget.\n"
        );
        assert_eq!(
            text_of_parts(&budget(), &[Part::Topics]),
            "Lasted 27 min, until 10:27.\n\n## Topics\n\n- **Demo budget** (Speaker 1, Me): Budget first.\n"
        );
        assert_eq!(
            text_of_parts(&budget(), &[Part::Transcript]),
            "Lasted 27 min, until 10:27.\n\n## Transcript\n\n\
             **10:00:05 Speaker 1:** Shall we go through the demo budget?\n\n\
             **10:00:09 Me:** Yes, the budget first.\n"
        );
        // one with neither a summary nor topics: only what was said, whatever's asked
        assert_eq!(
            text_of_parts(&weather(), &[Part::Summary, Part::Topics, Part::Transcript]),
            "Lasted 5 min, until 16:35.\n\n## Transcript\n\n**16:30:02 Speaker 1:** Lovely weather today.\n"
        );
        // topics that end the file, and no line saying how long it lasted
        let mut ends = other(21, "", "Hello.");
        ends.markdown = "# Transcript\n\n## Topics\n\n- **Hello** (Speaker 1): Said.\n".into();
        assert_eq!(text_of_parts(&ends, &[Part::Topics]), "\n## Topics\n\n- **Hello** (Speaker 1): Said.\n");
    }

    #[test]
    fn all_three_can_be_shared_in_the_markdowns_order_whatever_order_they_were_chosen_in() {
        let shared = part(&budget(), &[Part::Transcript, Part::Summary, Part::Topics]);

        assert_eq!(shared["parts"], json!(["summary", "topics", "transcript"]));
        let text = shared["text"].as_str().unwrap();
        let place = |words: &str| text.find(words).unwrap();
        let (summary, topics, transcript) = (place("They went through"), place("Budget first."), place("Shall we go"));
        assert!(summary < topics && topics < transcript);
        let title = part(&other(21, "", "Hello."), &[Part::Transcript])["title"].clone();
        assert_eq!(title, "Transcript, Wednesday 21 October 2026, 09:00");
    }

    const REAL: &str = "Recent meetings where you or the team talked about the level editor, custom arena shapes \
                        (donut, figure 8), or feedback on the camera and debug-menu experiments, so I can act on any \
                        decisions or requests.";

    #[test]
    fn the_words_that_say_what_a_request_is_about_are_not_the_everyday_ones() {
        assert_eq!(keywords("the demo budget"), ["budget", "demo"]);
        assert_eq!(keywords("the notes from Monday morning"), [] as [&str; 0]);
        let expected = [
            "arena", "camera", "custom", "debug", "donut", "editor", "experiments", "feedback", "figure", "level",
            "menu", "shapes",
        ];
        assert_eq!(keywords(REAL), expected);
        assert_eq!(keywords("Q3 2026 roadmap, the ROADMAP"), ["2026", "roadmap"]);
    }

    #[test]
    fn mentioning_is_in_its_summary_and_topics_where_a_word_begins() {
        let words = |list: &[&str]| list.iter().map(|word| word.to_string()).collect::<Vec<_>>();
        assert_eq!(relevance(&budget(), &words(&["budget", "demo", "weather"])), ["budget", "demo"]);
        assert_eq!(relevance(&weather(), &words(&["weather"])), [] as [&str; 0]); // (only said: not in a summary)
        let mut topics = weather();
        topics.topics = vec![("The forecast".into(), vec!["Rainy weekends.".into()])];
        assert_eq!(relevance(&topics, &words(&["forecast", "rain", "week", "ends"])), ["forecast", "rain", "week"]);
        assert!(enough(&words(&["budget"]), &words(&["budget", "demo"])));
        assert!(!enough(&words(&["budget"]), &words(&["budget", "demo", "plan"])));
        assert!(enough(&words(&["budget", "demo"]), &words(&["budget", "demo", "plan"])));
        assert!(!enough(&[], &words(&["budget"])));
    }

    fn titles(groups: &[Group], saved: &[Saved]) -> Vec<(&'static str, Vec<String>)> {
        let day = |row: &Row| saved[row.index].started.format("%a").to_string();
        let days = |group: &Group| group.rows.iter().map(day).collect();
        groups.iter().map(|group| (group.title, days(group))).collect()
    }

    #[test]
    fn nothing_mentioning_it_is_one_list_newest_first_with_nothing_ticked() {
        let saved = [budget(), weather()];

        let groups = arrange(&saved, "quarterly hiring plans", None);

        assert_eq!(titles(&groups, &saved), [(OTHERS, vec!["Tue".to_string(), "Mon".to_string()])]);
        assert!(groups[0].rows.iter().all(|row| row.matched.is_empty() && row.ticked.is_empty()));
        assert_eq!(saying(&[]), "Nothing chosen to share.");
    }

    #[test]
    fn those_that_mention_it_come_first_set_to_share_their_summary() {
        let saved = [weather(), budget()];

        let groups = arrange(&saved, "the demo budget", None);

        assert_eq!(titles(&groups, &saved), [(MATCHED, vec!["Mon".to_string()]), (OTHERS, vec!["Tue".to_string()])]);
        let mentions: Vec<String> = vec!["budget".into(), "demo".into()];
        assert_eq!(groups[0].rows[0], Row { index: 1, matched: mentions, ticked: vec![Part::Summary] });
        assert!(groups[1].rows[0].ticked.is_empty());
        assert_eq!(format!("Mentions {}", groups[0].rows[0].matched.join(", ")), "Mentions budget, demo");
        let rows = groups.iter().flat_map(|group| &group.rows);
        let picked: Vec<_> = rows.map(|row| (saved[row.index].started, row.ticked.clone())).collect();
        assert_eq!(saying(&picked), "Sharing the summary of Mon 19 Oct 10:00.");
    }

    #[test]
    fn saying_when_puts_the_calls_then_first_set_to_share_their_summary() {
        let saved = [weather(), budget()];
        let during = (Some(at("2026-10-19 00:00")), Some(at("2026-10-19 12:00")));

        let groups = arrange(&saved, "the notes from Monday morning", Some(during));

        assert_eq!(describe(during), "From Mon 19 Oct 00:00 to 12:00");
        assert_eq!(titles(&groups, &saved), [(DURING, vec!["Mon".to_string()]), (OTHERS, vec!["Tue".to_string()])]);
        assert_eq!(groups[0].rows[0].ticked, [Part::Summary]);
        assert!(groups[0].rows[0].matched.is_empty());
    }

    #[test]
    fn when_it_is_said_a_call_at_another_time_does_not_come_first_even_if_it_mentions_it() {
        let saved = [weather(), budget()];
        let during = (Some(at("2026-10-20 12:00")), Some(at("2026-10-20 18:00")));

        let groups = arrange(&saved, "the demo budget", Some(during));

        assert_eq!(titles(&groups, &saved), [(DURING, vec!["Tue".to_string()]), (OTHERS, vec!["Mon".to_string()])]);
        assert!(groups[0].rows[0].ticked.is_empty()); // (it has no summary to share)
        assert!(groups[1].rows[0].ticked.is_empty());
    }

    #[test]
    fn a_call_still_going_on_when_the_time_starts_counts_and_one_after_it_does_not() {
        let saved = [weather(), budget()];
        let during = (Some(at("2026-10-19 10:20")), Some(at("2026-10-20 16:00")));

        let groups = arrange(&saved, "the demo budget", Some(during));

        assert_eq!(describe(during), "From Mon 19 Oct 10:20 to Tue 20 Oct 16:00");
        assert_eq!(titles(&groups, &saved), [(MATCHED, vec!["Mon".to_string()]), (OTHERS, vec!["Tue".to_string()])]);
        assert!(overlaps(&budget(), during) && !overlaps(&weather(), during));
        let (since, until) = (|text: &str| (Some(at(text)), None), |text: &str| (None, Some(at(text))));
        assert!(overlaps(&weather(), since("2026-10-20 16:35")) && !overlaps(&weather(), since("2026-10-20 16:36")));
        assert!(overlaps(&budget(), until("2026-10-19 10:00")) && !overlaps(&budget(), until("2026-10-19 09:59")));
        assert_eq!(describe((Some(at("2026-10-19 00:00")), None)), "Since Mon 19 Oct 00:00");
        assert_eq!(describe((None, Some(at("2026-11-02 09:30")))), "Until Mon 2 Nov 09:30");
    }

    #[test]
    fn everyday_words_and_what_was_only_said_in_passing_do_not_make_a_match() {
        let saved = [
            other(23, "## Overview\nThey planned the trip.", "Mind the camera on the way."),
            other(22, "## Overview\nThey reviewed the level editor and the new arena shapes.", "The editor is in."),
            other(21, "## Overview\nThe team talked about recent meetings and what was decided.", "We talked of it."),
            weather(),
            budget(), // ("They went through the demo budget.")
        ];

        let groups = arrange(&saved, REAL, None);

        assert_eq!(groups[0].title, MATCHED);
        assert_eq!(groups[0].rows.len(), 1);
        assert_eq!(groups[0].rows[0].matched, ["arena", "editor", "level", "shapes"]);
        let row = &groups[0].rows[0];
        let shared = saying(&[(saved[row.index].started, row.ticked.clone())]);
        assert_eq!(shared, "Sharing the summary of Thu 22 Oct 09:00.");
        assert_eq!((groups[1].title, groups[1].rows.len()), (OTHERS, 4)); // (not those with only everyday words, or
        // "camera" said in passing)
        assert!(groups[1].rows.iter().all(|row| row.matched.is_empty() && row.ticked.is_empty()));
    }

    #[test]
    fn a_transcript_in_which_nothing_was_said_is_not_listed_and_a_summary_of_only_headings_is_none() {
        let mut silent = weather();
        silent.paragraphs.clear();
        let mut headings = budget();
        headings.summary = "## Overview\n\n## **Budget**".into();
        headings.topics = vec![("Demo budget".into(), Vec::new())];

        let groups = arrange(&[silent, headings], "the demo budget", None);

        assert_eq!(groups.len(), 1);
        let mentions: Vec<String> = vec!["budget".into(), "demo".into()];
        assert_eq!(groups[0].rows, [Row { index: 1, matched: mentions, ticked: Vec::new() }]);
        assert_eq!(overview(SUMMARY), "They went through the demo budget.");
        let summary = "## Overview\nThey **agreed** the budget.\n### Next\n- Hire.";
        assert_eq!(overview(summary), "They agreed the budget.\n\n- Hire.");
    }

    #[test]
    fn what_will_be_shared_is_said_once_for_the_same_parts_of_several() {
        let (mon, tue) = (budget().started, weather().started);
        assert_eq!(when(mon), "Mon 19 Oct 10:00");
        assert_eq!(
            saying(&[(tue, vec![Part::Transcript]), (mon, vec![Part::Transcript, Part::Topics])]),
            "Sharing the transcript of Tue 20 Oct 16:30; the topics and transcript of Mon 19 Oct 10:00."
        );
        let all = saying(&[(mon, Part::ALL.to_vec())]);
        assert_eq!(all, "Sharing the summary, topics and transcript of Mon 19 Oct 10:00.");
        let both = vec![Part::Summary, Part::Transcript];
        assert_eq!(
            saying(&[(tue, both.clone()), (mon, both.clone()), (mon, Vec::new())]),
            "Sharing the summaries and transcripts of Tue 20 Oct 16:30 and Mon 19 Oct 10:00."
        );
        let names = |list: &[&str]| list.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        assert_eq!(join(&names(&["a"])), "a");
        assert_eq!(join(&names(&["a", "b"])), "a and b");
        assert_eq!(join(&names(&["a", "b", "c"])), "a, b and c");
    }

    /// Dictate (this checkout: its skill) and Claude Code in a home folder of their own.
    fn claude_code(name: &str) -> ClaudeCode {
        let home = folder(name);
        std::fs::create_dir_all(home.join("data")).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
        ClaudeCode { data: home.join("data"), home, root }
    }

    fn settings_json(claude: &ClaudeCode) -> Value {
        serde_json::from_str(&std::fs::read_to_string(claude.settings_file()).unwrap()).unwrap()
    }

    #[test]
    fn settings_installs_the_skill_and_the_block_and_the_block_can_be_turned_off() {
        let claude = claude_code("install");
        std::fs::create_dir_all(claude.home.join(".claude")).unwrap();
        let theirs = r#"{"theme": "dark", "permissions": {"deny": ["Read(./.env)"]}}"#;
        std::fs::write(claude.settings_file(), theirs).unwrap();
        assert!(!claude.skill_installed() && !claude.blocked());

        claude.install_skill().unwrap();

        assert!(claude.skill_installed());
        let skill = std::fs::read_to_string(claude.home.join(".claude/skills/meeting-notes/SKILL.md")).unwrap();
        let script = claude.root.join("scripts/meeting_notes.py");
        assert!(skill.contains(&format!("python3 {} ", script.display())) && !skill.contains("{SCRIPT}"));
        assert!(!skill.contains("disable-model-invocation"));
        let rule = format!("Read(/{}/**)", claude.data.canonicalize().unwrap().display());
        assert_eq!(settings_json(&claude), json!({"theme": "dark", "permissions": {"deny": ["Read(./.env)", rule]}}));
        assert!(claude.blocked());

        claude.set_blocked(false).unwrap();

        assert_eq!(settings_json(&claude), json!({"theme": "dark", "permissions": {"deny": ["Read(./.env)"]}}));
        assert!(!claude.blocked());
        claude.set_blocked(true).unwrap();
        claude.set_blocked(true).unwrap(); // (once is enough: the rule isn't there twice)
        assert_eq!(settings_json(&claude)["permissions"]["deny"], json!(["Read(./.env)", rule]));
        claude.remove_skill();
        assert!(!claude.skill_dir().exists() && !claude.skill_installed());
        assert!(claude.blocked()); // (the block stays as it is)
        std::fs::remove_dir_all(&claude.home).unwrap();
    }

    #[test]
    fn the_block_is_added_where_there_are_no_settings_and_taken_out_leaving_none_of_its_own() {
        let claude = claude_code("fresh");

        claude.set_blocked(true).unwrap();

        let text = std::fs::read_to_string(claude.settings_file()).unwrap();
        assert!(text.starts_with("{\n  \"permissions\": {\n    \"deny\": [\n") && text.ends_with("}\n"));
        assert!(claude.blocked());
        claude.set_blocked(false).unwrap();
        assert_eq!(std::fs::read_to_string(claude.settings_file()).unwrap(), "{}\n");
        std::fs::write(claude.settings_file(), "").unwrap(); // (an empty file is no settings)
        claude.set_blocked(true).unwrap();
        assert!(claude.blocked());
        std::fs::remove_dir_all(&claude.home).unwrap();
    }

    #[test]
    fn claude_codes_settings_are_left_alone_if_they_are_not_json() {
        let claude = claude_code("broken");
        std::fs::create_dir_all(claude.home.join(".claude")).unwrap();
        for broken in ["{ not json", "[1, 2]", r#"{"permissions": {"deny": "all"}}"#] {
            std::fs::write(claude.settings_file(), broken).unwrap();

            let err = claude.set_blocked(true).unwrap_err();

            assert!(err.to_string().contains("settings.json"));
            assert_eq!(std::fs::read_to_string(claude.settings_file()).unwrap(), broken);
            assert!(!claude.blocked());
            assert!(claude.install_skill().is_err()); // (the dialog says why; the settings are still as they were)
            assert_eq!(std::fs::read_to_string(claude.settings_file()).unwrap(), broken);
        }
        std::fs::remove_dir_all(&claude.home).unwrap();
    }
}
