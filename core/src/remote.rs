//! Knows when your keyboard is controlling another computer (Synergy, Deskflow, Input Leap...), so the hotkey
//! can be ignored then: Dictate reads keys straight from the keyboard, so it sees Ctrl+Win even while they're
//! being forwarded to a remote screen.
//!
//! Two sources, because in testing neither caught every switch on its own:
//! - KWin (KDE Wayland): these apps capture input through KWin, which broadcasts each capture on D-Bus
//!   (activated = input is going elsewhere, deactivated = it's back), but not for every switch. A capture only
//!   counts once it has lasted SETTLE seconds: when Synergy can't reach the other computer it grabs and
//!   releases every few milliseconds.
//! - Synergy's log records every switch ('switch from "a" to "b"', or 'jump from' when it brings the keyboard
//!   home because the other computer dropped off); on each hotkey press we read the lines added since last
//!   time. It could go stale if Synergy died while away, so KWin's "back" resets it.
//!
//! Remote if either says so.
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::Value;

pub const SETTLE: f64 = 0.2; // seconds a KWin input capture must last to count
const KWIN: &str = "org.kde.KWin";
const CAPTURE: &str = "org.kde.KWin.EIS.InputCapture"; // the interface of KWin's input-capture signals

/// Where Synergy keeps its things: Flatpak, then a native install.
pub fn roots() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    vec![home.join(".var/app/com.symless.synergy"), home]
}

/// The screen a line of Synergy's log says the keyboard went to: 'switch from "a" to "b"', or 'jump from "a" to
/// "b"' (jump: back home when the other computer drops off).
pub fn switched_to(msg: &str) -> Option<&str> {
    let mut starts: Vec<usize> = ["switch from \"", "jump from \""]
        .iter()
        .flat_map(|verb| msg.match_indices(verb).map(|(at, verb)| at + verb.len()))
        .collect();
    starts.sort();
    starts.into_iter().find_map(|from| {
        let rest = &msg[from..];
        let to = rest[rest.find('"')? + 1..].strip_prefix(" to \"")?;
        Some(&to[..to.find('"')?])
    })
}

/// computerName in the [core] section of Synergy's config (an INI file; option names in any case).
fn computer_name(conf: &str) -> Option<String> {
    let mut section = "";
    for line in conf.lines().map(str::trim) {
        if line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            section = name;
        } else if let Some((key, value)) = line.split_once(['=', ':']) {
            if section == "core" && key.trim().eq_ignore_ascii_case("computerName") {
                return Some(value.trim().to_string());
            }
        }
    }
    None
}

/// Which screen Synergy last switched the keyboard to, from its log (only the lines added since last time are
/// read).
pub struct SynergyLog {
    roots: Vec<PathBuf>,
    path: Option<PathBuf>,  // the log, once found
    local: Option<String>,  // this computer's name in Synergy's config
    pos: u64,               // how far the log has been read
    screen: Option<String>, // the screen the keyboard is on, as far as the log says
}

impl SynergyLog {
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self { roots, path: None, local: None, pos: 0, screen: None }
    }

    fn find(&mut self) {
        for root in &self.roots {
            let log = root.join(".local/state/Synergy/synergy.jsonl");
            let mut conf = root.join(".config/Synergy/synergy-core.conf");
            if !conf.exists() {
                conf = root.join("config/Synergy/synergy-core.conf"); // Flatpak keeps config here
            }
            if log.exists() && conf.exists() {
                self.local = computer_name(&crate::store::read_text(&conf));
                self.path = Some(log);
                return;
            }
        }
    }

    /// The whole lines added to the log since it was last read; a half-written one is read next time.
    fn added(&mut self) -> std::io::Result<Vec<u8>> {
        let mut log = File::open(self.path.as_ref().ok_or(std::io::ErrorKind::NotFound)?)?;
        if log.seek(SeekFrom::End(0))? < self.pos {
            self.pos = 0; // the log was rotated
        }
        log.seek(SeekFrom::Start(self.pos))?;
        let mut new = Vec::new();
        log.read_to_end(&mut new)?;
        new.truncate(new.iter().rposition(|&byte| byte == b'\n').map_or(0, |end| end + 1));
        self.pos += new.len() as u64;
        Ok(new)
    }

    /// Whether the log says the keyboard is on another computer now.
    pub fn remote(&mut self) -> bool {
        if self.path.is_none() {
            self.find();
        }
        if self.path.is_none() || self.local.is_none() {
            return false;
        }
        let Ok(new) = self.added() else { return false };
        for line in String::from_utf8_lossy(&new).lines() {
            let Ok(entry) = serde_json::from_str::<Value>(line) else { continue };
            let msg = entry.get("msg").and_then(Value::as_str).unwrap_or("");
            if let Some(screen) = switched_to(msg) {
                self.screen = Some(screen.to_string());
            } else if msg.starts_with("starting core") {
                self.screen = self.local.clone(); // Synergy (re)started: the keyboard is back on this computer
            }
        }
        self.screen.is_some() && self.screen != self.local
    }

    /// Something else knows the keyboard is back here: lines not read yet can't say otherwise.
    pub fn back_here(&mut self) {
        self.remote();
        self.screen = self.local.clone();
    }
}

/// Where the keyboard is, as far as KWin's signals and Synergy's log say.
pub struct Remote {
    synergy: Mutex<SynergyLog>,
    captures: Mutex<HashMap<String, Instant>>, // KWin input capture object path: when it was activated
}

impl Remote {
    pub fn new(roots: Vec<PathBuf>) -> Arc<Self> {
        Arc::new(Self { synergy: Mutex::new(SynergyLog::new(roots)), captures: Mutex::new(HashMap::new()) })
    }

    /// One of KWin's input-capture signals (its name), from the capture at path, heard at now.
    pub fn signal(&self, name: &str, path: &str, now: Instant) {
        if name == "activated" {
            self.captures.lock().unwrap().entry(path.to_string()).or_insert(now);
        } else {
            // deactivated or disabled: input is definitely back here, whatever the log last said
            self.captures.lock().unwrap().remove(path);
            self.synergy.lock().unwrap().back_here();
        }
    }

    /// Whether the keyboard is driving another computer at now.
    pub fn on_remote_screen_at(&self, now: Instant) -> bool {
        let settled = |since: &Instant| now.saturating_duration_since(*since).as_secs_f64() >= SETTLE;
        let kwin = self.captures.lock().unwrap().values().any(settled);
        self.synergy.lock().unwrap().remote() || kwin
    }

    /// True if the keyboard is currently driving another computer.
    pub fn on_remote_screen(&self) -> bool {
        self.on_remote_screen_at(Instant::now())
    }

    /// Listen for KWin's input-capture signals, on a thread of its own (harmless if KWin isn't there).
    pub fn start(self: &Arc<Self>) {
        let remote = Arc::downgrade(self);
        let listen = move || -> zbus::Result<()> {
            let bus = zbus::blocking::Connection::session()?;
            let signals = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender(KWIN)?
                .interface(CAPTURE)?
                .build();
            for message in zbus::blocking::MessageIterator::for_match_rule(signals, &bus, None)? {
                let Some(remote) = remote.upgrade() else { break };
                let message = message?;
                let header = message.header();
                if let (Some(name), Some(path)) = (header.member(), header.path()) {
                    remote.signal(name.as_str(), path.as_str(), Instant::now());
                }
            }
            Ok(())
        };
        std::thread::spawn(move || {
            if let Err(err) = listen() {
                crate::log!("remote: not listening to KWin: {err}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::Path;
    use std::time::Duration;

    /// A home folder with Synergy's config naming this computer "deck", and its log, just started.
    fn home(name: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!("dictate-remote-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".config/Synergy")).unwrap();
        std::fs::create_dir_all(home.join(".local/state/Synergy")).unwrap();
        std::fs::write(home.join(".config/Synergy/synergy-core.conf"), "[core]\ncomputerName=deck\n").unwrap();
        std::fs::write(home.join(".local/state/Synergy/synergy.jsonl"), "").unwrap();
        say(&home, "starting core");
        home
    }

    fn write(home: &Path, text: &str) {
        let log = home.join(".local/state/Synergy/synergy.jsonl");
        File::options().append(true).open(log).unwrap().write_all(text.as_bytes()).unwrap();
    }

    fn say(home: &Path, msg: &str) {
        write(home, &format!("{}\n", serde_json::json!({ "msg": msg })));
    }

    fn switch(home: &Path, from: &str, to: &str) {
        say(home, &format!("switch from \"{from}\" to \"{to}\""));
    }

    #[test]
    fn a_log_line_says_which_screen_the_keyboard_went_to() {
        assert_eq!(switched_to("switch from \"deck\" to \"laptop\""), Some("laptop"));
        assert_eq!(switched_to("jump from \"laptop\" to \"deck\" at 1720,720"), Some("deck"));
        assert_eq!(switched_to("INFO: switch from \"\" to \"\""), Some(""));
        assert_eq!(switched_to("error writing to client \"laptop\""), None);
        assert_eq!(switched_to("switch from \"deck\" at 3,4"), None);
        assert_eq!(switched_to("switch from \"a\" x; jump from \"b\" to \"c\""), Some("c"));
    }

    #[test]
    fn this_computers_name_is_read_from_synergys_config() {
        assert_eq!(computer_name("[core]\ncomputerName=deck\n").as_deref(), Some("deck"));
        assert_eq!(computer_name("; saved\n[gui]\ncomputerName=no\n[core]\ncomputername = my deck \n").as_deref(), Some("my deck"));
        assert_eq!(computer_name("[core]\nport=24800\n"), None);
    }

    #[test]
    fn after_a_switch_to_the_other_computer_the_keyboard_is_there() {
        let home = home("there");
        let mut log = SynergyLog::new(vec![home.clone()]);
        assert!(!log.remote());

        switch(&home, "deck", "laptop");

        assert!(log.remote());
        assert!(log.remote()); // (still, with nothing new to read)
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn back_on_this_computer_it_is_here_again() {
        let home = home("back");
        switch(&home, "deck", "laptop");
        let mut log = SynergyLog::new(vec![home.clone()]);
        assert!(log.remote());

        switch(&home, "laptop", "deck");

        assert!(!log.remote());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn synergy_restarting_means_the_keyboard_is_back_here() {
        let home = home("restart");
        switch(&home, "deck", "laptop");
        let mut log = SynergyLog::new(vec![home.clone()]);
        assert!(log.remote());

        say(&home, "starting core");

        assert!(!log.remote());
        std::fs::remove_dir_all(home).unwrap();
    }

    /// Synergy says "jump", not "switch", when it brings the keyboard home because the other computer went away.
    #[test]
    fn when_the_other_computer_drops_off_the_keyboard_is_back_here() {
        let home = home("jump");
        switch(&home, "deck", "laptop");
        let mut log = SynergyLog::new(vec![home.clone()]);
        assert!(log.remote());

        say(&home, "error writing to client \"laptop\"");
        say(&home, "jump from \"laptop\" to \"deck\" at 1720,720");

        assert!(!log.remote());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_half_written_line_is_read_once_it_is_whole() {
        let home = home("half");
        let mut log = SynergyLog::new(vec![home.clone()]);
        let line = serde_json::json!({"msg": "switch from \"deck\" to \"laptop\""}).to_string();
        write(&home, &line[..20]);
        assert!(!log.remote());

        write(&home, &format!("{}\nnot json\n[1]\n", &line[20..]));

        assert!(log.remote()); // (and lines that aren't Synergy's say nothing)
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_log_that_was_rotated_is_read_from_its_start() {
        let home = home("rotated");
        switch(&home, "deck", "laptop");
        let mut log = SynergyLog::new(vec![home.clone()]);
        assert!(log.remote());

        std::fs::write(home.join(".local/state/Synergy/synergy.jsonl"), "").unwrap();
        switch(&home, "laptop", "deck");

        assert!(!log.remote());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn synergys_flatpak_is_found_before_a_native_install() {
        let home = home("flatpak");
        switch(&home, "deck", "laptop");
        let flatpak = home.join(".var/app/com.symless.synergy");
        std::fs::create_dir_all(flatpak.join("config/Synergy")).unwrap();
        std::fs::create_dir_all(flatpak.join(".local/state/Synergy")).unwrap();
        std::fs::write(flatpak.join("config/Synergy/synergy-core.conf"), "[core]\ncomputerName=deck\n").unwrap();
        std::fs::write(flatpak.join(".local/state/Synergy/synergy.jsonl"), "").unwrap();

        assert!(!SynergyLog::new(vec![flatpak, home.clone()]).remote());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn without_synergy_the_keyboard_is_here() {
        let nowhere = std::env::temp_dir().join(format!("dictate-remote-none-{}", std::process::id()));
        assert!(!SynergyLog::new(vec![nowhere.clone()]).remote());
        assert!(!Remote::new(vec![nowhere]).on_remote_screen());
    }

    #[test]
    fn a_kwin_capture_counts_once_it_has_lasted() {
        let remote = Remote::new(Vec::new());
        let began = Instant::now();
        remote.signal("activated", "/capture/1", began);
        remote.signal("activated", "/capture/1", began + Duration::from_millis(150)); // (said again: not begun again)

        assert!(!remote.on_remote_screen_at(began + Duration::from_millis(100)));
        assert!(remote.on_remote_screen_at(began + Duration::from_millis(250)));

        remote.signal("deactivated", "/capture/1", began + Duration::from_millis(300));
        assert!(!remote.on_remote_screen_at(began + Duration::from_secs(1)));
    }

    /// The log could go stale if Synergy died while away.
    #[test]
    fn kwin_saying_input_is_back_overrides_what_the_log_last_said() {
        let home = home("stale");
        switch(&home, "deck", "laptop");
        let remote = Remote::new(vec![home.clone()]);
        assert!(remote.on_remote_screen());

        remote.signal("disabled", "/capture/1", Instant::now());

        assert!(!remote.on_remote_screen());
        switch(&home, "deck", "laptop"); // (and the log's believed again when it next says something)
        assert!(remote.on_remote_screen());
        std::fs::remove_dir_all(home).unwrap();
    }
}
