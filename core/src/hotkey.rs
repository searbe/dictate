//! The global hotkey: Ctrl+Win held to dictate, read from every keyboard with evdev (global, works on Wayland).
//! Chord is the state machine (fed key presses with their times, it says what happened); Hotkey watches the
//! keyboards under /dev/input and feeds it.
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use evdev::raw_stream::RawDevice;
use evdev::{EventType, KeyCode};

/// The name of the keyboard Paster types with (paste.rs): not one to watch.
pub const VIRTUAL: &str = "Dictate virtual keyboard";

/// The keys of the letters a to z, in that order.
pub(crate) const LETTERS: [KeyCode; 26] = [
    KeyCode::KEY_A, KeyCode::KEY_B, KeyCode::KEY_C, KeyCode::KEY_D, KeyCode::KEY_E, KeyCode::KEY_F, KeyCode::KEY_G,
    KeyCode::KEY_H, KeyCode::KEY_I, KeyCode::KEY_J, KeyCode::KEY_K, KeyCode::KEY_L, KeyCode::KEY_M, KeyCode::KEY_N,
    KeyCode::KEY_O, KeyCode::KEY_P, KeyCode::KEY_Q, KeyCode::KEY_R, KeyCode::KEY_S, KeyCode::KEY_T, KeyCode::KEY_U,
    KeyCode::KEY_V, KeyCode::KEY_W, KeyCode::KEY_X, KeyCode::KEY_Y, KeyCode::KEY_Z,
];

/// What a key is to the chord. Any other key is None.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ctrl,
    Meta,
    Alt,
    Space,
    /// a to z, lower case
    Letter(char),
}

/// What the key with this evdev code is to the chord (either Ctrl, either Win, either Alt, Space, a letter).
pub fn kind(code: u16) -> Option<Kind> {
    let key = KeyCode::new(code);
    match key {
        KeyCode::KEY_LEFTCTRL | KeyCode::KEY_RIGHTCTRL => Some(Kind::Ctrl),
        KeyCode::KEY_LEFTMETA | KeyCode::KEY_RIGHTMETA => Some(Kind::Meta),
        KeyCode::KEY_LEFTALT | KeyCode::KEY_RIGHTALT => Some(Kind::Alt),
        KeyCode::KEY_SPACE => Some(Kind::Space),
        _ => LETTERS.iter().zip('a'..='z').find(|(letter, _)| **letter == key).map(|(_, c)| Kind::Letter(c)),
    }
}

/// What the chord says happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Ctrl+Win pressed (down) or let go. alt: Alt was touched during the hold; letter: a refinement's letter
    /// pressed with Alt. Also said (down, alt) when Alt is pressed mid-hold, so the app can start loading the
    /// model.
    Hold { down: bool, alt: bool, letter: Option<char> },
    /// Two quick taps of Win with Ctrl held: start or stop transcribing. Answer it with went_again().
    Again,
    /// Another key was pressed with Ctrl+Win: it is another app's shortcut, not a dictation.
    Other,
}

/// Whether a letter is a refinement's.
pub type Letters = Box<dyn Fn(char) -> bool + Send + Sync>;

/// Ctrl+Win state machine. key() returns what happened: Hold on press, on release (alt = Alt was touched during
/// the hold, letter = any A-Z pressed with Alt), and when Alt is pressed mid-hold (so the app can start loading
/// the model).
///
/// Two quick taps of Win with Ctrl held throughout (each held under TAP, the second pressed within AGAIN of
/// lifting the first) give Again (transcribe mode) when the second is let go, instead of reporting its release:
/// both holds were reported as they were pressed, the first's release too. A first hold longer than a tap is a
/// dictation, so pressing Win again after it is just another one (pressed again by accident at the end of a
/// dictation, it started transcribing and the dictation was thrown away); so is a second hold held longer than
/// a tap (a fumbled start: tapped, then pressed and held to speak).
///
/// Any other key with Ctrl+Win (Ctrl+Win+Right, Shift, Alt and a letter that's no refinement's: letters says
/// which are) makes it another app's shortcut, not a dictation: Other is given, if the hold has been reported,
/// and nothing more is said about it. So is Ctrl+Win pressed while another key's held.
///
/// Space with Ctrl+Win makes it hands-free: letting go of Ctrl+Win isn't reported, and the dictation goes on
/// until Ctrl+Win+Space again, whose letting go is reported as the release (with any Alt and letter from either
/// hold). Meanwhile Ctrl+Win alone, or with another key (another app's shortcut), says nothing. refuse(): the
/// app didn't start a dictation for this hold, so Space doesn't make it hands-free.
///
/// Times are given to it (now), so it can be tested without waiting.
pub struct Chord {
    gesture: bool,            // two taps of Win give Again
    letters: Option<Letters>, // None: any letter is a refinement's
    held: BTreeMap<u16, Option<Kind>>,
    active: bool,
    alt: bool,
    letter: Option<char>,
    pressed_at: Option<SystemTime>, // when the chord's key was physically pressed (wall clock), for latency logs
    lifted: Option<Instant>,        // when a tap of Win was let go with Ctrl still down, until Ctrl is let go too
    since: Option<Instant>,         // when this hold began
    second: bool,                   // this hold may be the second tap of the gesture that starts transcribing
    going_again: bool,              // the gesture's been made: Again was given, and not yet answered
    other: bool,                    // this hold is another app's shortcut: report nothing more about it
    locked: bool,                   // hands-free: the dictation goes on after Ctrl+Win's let go
    unlocking: bool,                // Space pressed again: the dictation ends when Ctrl+Win's let go
    refused: bool,                  // the app didn't start a dictation for this hold
}

impl Chord {
    /// The second tap of Win after the first's let go must be pressed within this.
    pub const AGAIN: Duration = Duration::from_millis(1000);
    /// Held for less, a press of Win is a tap (half of the gesture that starts transcribing).
    pub const TAP: Duration = Duration::from_millis(500);

    /// gesture: whether two taps of Win give Again. letters: which letters are refinements' (None: all).
    pub fn new(gesture: bool, letters: Option<Letters>) -> Chord {
        Chord {
            gesture,
            letters,
            held: BTreeMap::new(),
            active: false,
            alt: false,
            letter: None,
            pressed_at: None,
            lifted: None,
            since: None,
            second: false,
            going_again: false,
            other: false,
            locked: false,
            unlocking: false,
            refused: false,
        }
    }

    /// A key pressed (down) or let go. ident: a stable id for the physical key (its evdev code); kind: what it
    /// is to the chord; now: when; at: when the key was physically pressed, if the kernel says (else the
    /// clock's time now). Returns what happened, in order.
    pub fn key(
        &mut self, ident: u16, kind: Option<Kind>, down: bool, now: Instant, at: Option<SystemTime>,
    ) -> Vec<Event> {
        let mut events = Vec::new();
        if down {
            if self.held.contains_key(&ident) {
                return events; // auto-repeat
            }
            self.held.insert(ident, kind);
        } else {
            self.held.remove(&ident);
        }
        let holds = |kind: Kind| self.held.values().any(|held| *held == Some(kind));
        let (ctrl, meta, alt) = (holds(Kind::Ctrl), holds(Kind::Meta), holds(Kind::Alt));
        let another = self.held.values().any(|held| !modifier(*held));
        if !ctrl {
            self.lifted = None;
        }
        if self.active && down && !self.other {
            match kind {
                Some(Kind::Space) => {
                    if !self.refused {
                        self.unlocking = self.locked;
                        self.locked = true;
                    }
                }
                Some(Kind::Alt) => {
                    self.alt = true;
                    events.push(Event::Hold { down: true, alt: true, letter: None });
                }
                Some(Kind::Letter(c)) if alt && self.letters.as_ref().is_none_or(|refinements| refinements(c)) => {
                    self.letter = Some(c);
                }
                Some(Kind::Ctrl | Kind::Meta) => {}
                _ => {
                    self.other = true;
                    if !self.locked {
                        events.push(Event::Other); // (hands-free, the dictation goes on through another app's shortcut)
                    }
                }
            }
        }
        let on = ctrl && meta;
        if on == self.active {
            return events;
        }
        self.active = on;
        if !on {
            let second = std::mem::replace(&mut self.second, false);
            self.lifted = None;
            if self.locked {
                self.other = false;
                if self.unlocking {
                    self.locked = false;
                    self.unlocking = false;
                    events.push(Event::Hold { down: false, alt: self.alt, letter: self.letter });
                }
            } else if self.other {
                self.other = false; // (pressing Win again isn't the gesture either)
            } else if self.tapped(now) && second {
                self.going_again = true;
                events.push(Event::Again);
            } else {
                if self.tapped(now) && ctrl && self.gesture {
                    self.lifted = Some(now);
                }
                events.push(Event::Hold { down: false, alt: self.alt, letter: self.letter });
            }
        } else if self.locked {
            // hands-free: this hold may end it (Space), or be another app's shortcut
            self.other = another;
            self.since = Some(now);
        } else if another {
            // another key was already down: its shortcut, never reported
            self.other = true;
            self.lifted = None;
        } else {
            self.second = self.may_go_again(now);
            self.lifted = None;
            self.since = Some(now);
            self.refused = false;
            self.alt = alt;
            self.letter = None;
            self.pressed_at = Some(at.unwrap_or_else(SystemTime::now));
            events.push(Event::Hold { down: true, alt: self.alt, letter: None });
        }
        events
    }

    /// The app didn't start a dictation for this hold: Space doesn't make it hands-free.
    pub fn refuse(&mut self) {
        self.refused = true;
        self.locked = false;
        self.unlocking = false;
    }

    /// Every key counts as let go (the keyboard holding them was unplugged).
    pub fn release_all(&mut self, now: Instant) -> Vec<Event> {
        let held: Vec<(u16, Option<Kind>)> = self.held.iter().map(|(ident, kind)| (*ident, *kind)).collect();
        held.into_iter().flat_map(|(ident, kind)| self.key(ident, kind, false, now, None)).collect()
    }

    /// Again has been dealt with by the app (it has started or stopped transcribing): until then the hold that
    /// made it stays undecided, so that the first tap's dictation isn't pasted meanwhile.
    pub fn went_again(&mut self) {
        self.going_again = false;
    }

    /// When the chord's key was physically pressed (wall clock), for latency logs.
    pub fn pressed_at(&self) -> Option<SystemTime> {
        self.pressed_at
    }

    /// Whether this hold (held now, or just let go) has been a tap so far: under TAP, without Alt.
    fn tapped(&self, now: Instant) -> bool {
        !self.alt && self.since.is_some_and(|since| now.saturating_duration_since(since) < Self::TAP)
    }

    /// Whether pressing Win now would be the second tap: a tap was lifted moments ago, Ctrl is still down.
    fn may_go_again(&self, now: Instant) -> bool {
        self.lifted.is_some_and(|lifted| now.saturating_duration_since(lifted) < Self::AGAIN)
    }

    /// Whether the hold just let go may yet be the first tap of the gesture that starts transcribing: it was a
    /// tap, and Win may be (or is being) tapped again.
    pub fn undecided(&self, now: Instant) -> bool {
        self.going_again || self.may_go_again(now) || (self.active && self.second && self.tapped(now))
    }
}

fn modifier(kind: Option<Kind>) -> bool {
    matches!(kind, Some(Kind::Ctrl | Kind::Meta | Kind::Alt))
}

/// Whether this evdev key code is a button (a mouse's, a gamepad's, a tablet pen's): they come as keys too.
pub fn button(code: u16) -> bool {
    // BTN_MISC up to KEY_OK, BTN_DPAD_UP to BTN_DPAD_RIGHT, BTN_TRIGGER_HAPPY1 to 40
    (0x100..0x160).contains(&code) || (0x220..=0x223).contains(&code) || (0x2c0..=0x2e7).contains(&code)
}

/// A key event read from a keyboard: its evdev code, its value (1 pressed, 0 let go, 2 repeating), and when
/// the kernel says it happened.
#[derive(Clone, Copy, Debug)]
pub struct Key {
    pub code: u16,
    pub value: i32,
    pub at: SystemTime,
}

/// An input device, as the hotkey needs it (a real one, or a test's stand-in).
pub trait Device: Send {
    fn name(&self) -> String;
    /// Whether it has a left Ctrl key: what makes it a keyboard to us.
    fn has_ctrl(&self) -> bool;
    /// What to wait on for it to have something to read.
    fn fd(&self) -> RawFd;
    /// The key events that have arrived (called once fd() is readable). An error: it was unplugged.
    fn read(&mut self) -> io::Result<Vec<Key>>;
}

/// Opens the device at a path. PermissionDenied: not ours to read (yet); any other error: gone again already.
pub type Open = Box<dyn Fn(&Path) -> io::Result<Box<dyn Device>> + Send>;

/// Where the chord's events go. Called on the hotkey's thread: it must not wait.
pub type Callback = Box<dyn Fn(Event) + Send + Sync>;

struct Real(RawDevice);

impl Device for Real {
    fn name(&self) -> String {
        self.0.name().unwrap_or_default().to_string()
    }

    fn has_ctrl(&self) -> bool {
        self.0.supported_keys().is_some_and(|keys| keys.contains(KeyCode::KEY_LEFTCTRL))
    }

    fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    fn read(&mut self) -> io::Result<Vec<Key>> {
        let events = self.0.fetch_events()?;
        let keys = events.filter(|ev| ev.event_type() == EventType::KEY);
        Ok(keys.map(|ev| Key { code: ev.code(), value: ev.value(), at: ev.timestamp() }).collect())
    }
}

fn open_real(path: &Path) -> io::Result<Box<dyn Device>> {
    Ok(Box::new(Real(RawDevice::open(path)?)))
}

struct Shared {
    chord: Mutex<Chord>,
    callback: Callback,
    stop: AtomicBool,
}

impl Shared {
    fn chord(&self) -> MutexGuard<'_, Chord> {
        self.chord.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Tell the app what the chord said (after letting go of the chord: the app may ask it things meanwhile).
    fn tell(&self, events: Vec<Event>) {
        for event in events {
            (self.callback)(event);
        }
    }
}

/// How often the watcher looks, and tries again.
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    /// between looks at whether the folder has changed
    pub rescan: Duration,
    /// between tries of the keyboards not ours to read, while none is watched
    pub retry_unwatched: Duration,
    /// and while some are
    pub retry: Duration,
}

impl Default for Pace {
    fn default() -> Pace {
        Pace { rescan: Duration::from_secs(1), retry_unwatched: Duration::from_secs(1), retry: Duration::from_secs(30) }
    }
}

/// The keyboards in a folder, and the chord they feed. Keyboards come and go (unplugged, a USB hub dropping
/// out): one that goes is let go of, with any keys it held; one that comes is watched from then on (looked for
/// whenever the folder changes). One not ours to read yet (just after login, before logind lets this session
/// read them) is tried again: the folder doesn't change for that.
struct Watcher {
    dir: PathBuf,
    pace: Pace,
    open: Open,
    shared: Arc<Shared>,
    watching: BTreeMap<PathBuf, Box<dyn Device>>,
    denied: BTreeSet<PathBuf>,
    changed: Option<SystemTime>,
    tried: Instant,
}

impl Watcher {
    fn new(dir: &Path, pace: Pace, open: Open, shared: Arc<Shared>) -> Watcher {
        let mut watcher = Watcher {
            dir: dir.to_path_buf(),
            pace,
            open,
            shared,
            watching: BTreeMap::new(),
            denied: BTreeSet::new(),
            changed: None,
            tried: Instant::now(),
        };
        watcher.changed = watcher.stamp();
        watcher.scan();
        watcher
    }

    /// When the folder last changed (a device added or removed).
    fn stamp(&self) -> Option<SystemTime> {
        std::fs::metadata(&self.dir).and_then(|folder| folder.modified()).ok()
    }

    /// The devices in the folder: its event* nodes.
    fn devices(&self) -> Vec<PathBuf> {
        let entries = std::fs::read_dir(&self.dir).into_iter().flatten().flatten();
        let mut paths: Vec<PathBuf> =
            entries.filter(|e| e.file_name().to_string_lossy().starts_with("event")).map(|e| e.path()).collect();
        paths.sort();
        paths
    }

    /// Watch every keyboard not watched yet.
    fn scan(&mut self) {
        self.tried = Instant::now();
        let paths = self.devices();
        self.denied.retain(|path| paths.contains(path));
        for path in paths {
            if self.watching.contains_key(&path) {
                continue;
            }
            let device = match (self.open)(&path) {
                Ok(device) => device,
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                    // not ours to read (yet)
                    if self.denied.insert(path.clone()) {
                        crate::log!("hotkey: not allowed to read {} yet", path.display());
                    }
                    continue;
                }
                Err(_) => continue, // gone again already
            };
            self.denied.remove(&path);
            if device.has_ctrl() && device.name() != VIRTUAL {
                crate::log!("hotkey: watching {}", device.name());
                self.watching.insert(path, device);
            }
        }
    }

    fn lost(&mut self, path: &Path) {
        if let Some(device) = self.watching.remove(path) {
            crate::log!("hotkey: keyboard gone: {}", device.name());
        }
        // its keys can't be let go of now: don't leave Ctrl+Win held
        let events = self.shared.chord().release_all(Instant::now());
        self.shared.tell(events);
    }

    /// The watched keyboards with something to read, waiting up to pace.rescan for one.
    fn ready(&self) -> Vec<PathBuf> {
        let waiting = |device: &Box<dyn Device>| libc::pollfd { fd: device.fd(), events: libc::POLLIN, revents: 0 };
        let mut fds: Vec<libc::pollfd> = self.watching.values().map(waiting).collect();
        let wait = self.pace.rescan.as_millis().min(i32::MAX as u128) as libc::c_int;
        // Safety: fds is ours, and as long as we say it is
        let found = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait) };
        if found <= 0 {
            return Vec::new();
        }
        let ready = self.watching.keys().zip(&fds).filter(|(_, fd)| fd.revents != 0);
        ready.map(|(path, _)| path.clone()).collect()
    }

    /// One round: the keys pressed meanwhile, then a look at whether keyboards have come or gone.
    fn turn(&mut self) {
        for path in self.ready() {
            let Some(device) = self.watching.get_mut(&path) else { continue };
            let keys = match device.read() {
                Ok(keys) => keys,
                Err(_) => {
                    self.lost(&path); // unplugged
                    continue;
                }
            };
            for key in keys {
                // (not mouse buttons: clicking while dictating isn't another shortcut)
                if key.value != 2 && !button(key.code) {
                    let (what, down, now) = (kind(key.code), key.value == 1, Instant::now());
                    let events = self.shared.chord().key(key.code, what, down, now, Some(key.at));
                    self.shared.tell(events);
                }
            }
        }
        let stamp = self.stamp();
        if stamp != self.changed {
            // a device was added or removed
            self.changed = stamp;
            self.scan();
        } else if !self.denied.is_empty() {
            let retry = if self.watching.is_empty() { self.pace.retry_unwatched } else { self.pace.retry };
            if self.tried.elapsed() >= retry {
                self.scan();
            }
        }
    }

    fn run(mut self) {
        while !self.shared.stop.load(Ordering::Relaxed) {
            self.turn();
        }
    }
}

/// Watches every keyboard via evdev (global, works on Wayland), on a thread of its own, and tells the callback
/// what the chord says. The kernel timestamps each key. Dropped, it stops watching.
pub struct Hotkey {
    shared: Arc<Shared>,
}

impl Hotkey {
    /// Where the keyboards are.
    pub const DIR: &'static str = "/dev/input";

    /// Watch the computer's keyboards from now on. letters: which letters are refinements' (None: all).
    pub fn start(callback: Callback, letters: Option<Letters>) -> Hotkey {
        Hotkey::watching(Path::new(Self::DIR), Pace::default(), Box::new(open_real), callback, letters)
    }

    /// Watch the keyboards in a folder, opened by open (the tests' stand-ins). The keyboards there now are
    /// watched by the time this returns.
    pub fn watching(dir: &Path, pace: Pace, open: Open, callback: Callback, letters: Option<Letters>) -> Hotkey {
        let chord = Mutex::new(Chord::new(true, letters));
        let shared = Arc::new(Shared { chord, callback, stop: AtomicBool::new(false) });
        let watcher = Watcher::new(dir, pace, open, shared.clone());
        if let Err(err) = std::thread::Builder::new().name("hotkey".into()).spawn(move || watcher.run()) {
            crate::log!("hotkey: couldn't start watching the keyboards: {err}");
        }
        Hotkey { shared }
    }

    /// The app didn't start a dictation for this hold: Space doesn't make it hands-free.
    pub fn refuse(&self) {
        self.shared.chord().refuse();
    }

    /// Whether the hold just let go may yet be the first tap of the gesture that starts transcribing.
    pub fn undecided(&self) -> bool {
        self.shared.chord().undecided(Instant::now())
    }

    /// Event::Again has been dealt with (transcribing started or stopped): see Chord::went_again.
    pub fn went_again(&self) {
        self.shared.chord().went_again();
    }

    /// When the chord's key was physically pressed (wall clock), for latency logs.
    pub fn pressed_at(&self) -> Option<SystemTime> {
        self.shared.chord().pressed_at()
    }
}

impl Drop for Hotkey {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::sync::atomic::AtomicUsize;

    const CTRL: u16 = KeyCode::KEY_LEFTCTRL.code();
    const META: u16 = KeyCode::KEY_LEFTMETA.code();
    const ALT: u16 = KeyCode::KEY_LEFTALT.code();
    const SPACE: u16 = KeyCode::KEY_SPACE.code();
    const SHIFT: u16 = KeyCode::KEY_LEFTSHIFT.code();
    const RIGHT: u16 = KeyCode::KEY_RIGHT.code();
    const C: u16 = KeyCode::KEY_C.code();
    const X: u16 = KeyCode::KEY_X.code();

    const PRESSED: Event = Event::Hold { down: true, alt: false, letter: None };
    const LET_GO: Event = Event::Hold { down: false, alt: false, letter: None };

    /// A chord with a clock of its own: keys pressed and let go, and the time passed, as a test says.
    struct Keys {
        chord: Chord,
        now: Instant,
        events: Vec<Event>,
    }

    impl Keys {
        fn new() -> Keys {
            Keys::with(Chord::new(true, Some(Box::new(|letter| letter == 'c'))))
        }

        fn with(chord: Chord) -> Keys {
            Keys { chord, now: Instant::now(), events: Vec::new() }
        }

        fn down(&mut self, codes: &[u16]) {
            for code in codes {
                self.events.extend(self.chord.key(*code, kind(*code), true, self.now, None));
            }
        }

        fn up(&mut self, codes: &[u16]) {
            for code in codes {
                self.events.extend(self.chord.key(*code, kind(*code), false, self.now, None));
            }
        }

        fn wait(&mut self, seconds: f64) {
            self.now += Duration::from_secs_f64(seconds);
        }

        /// What has happened since this was last asked.
        fn said(&mut self) -> Vec<Event> {
            std::mem::take(&mut self.events)
        }

        fn undecided(&self) -> bool {
            self.chord.undecided(self.now)
        }
    }

    // --- dictating (tests/test_dictation.py) ---

    #[test]
    fn holding_ctrl_win_is_reported_when_pressed_and_when_let_go() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        assert_eq!(keys.said(), [PRESSED]);
        keys.wait(2.0);
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [LET_GO]);
    }

    #[test]
    fn holding_the_keys_down_records_once() {
        // Keyboards repeat a held key; that mustn't restart the recording.
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        keys.down(&[META, CTRL, META]); // auto-repeat
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, LET_GO]);
    }

    #[test]
    fn the_keys_can_be_pressed_in_either_order() {
        let mut keys = Keys::new();
        keys.down(&[META]);
        keys.down(&[CTRL]);
        keys.up(&[CTRL, META]);
        assert_eq!(keys.said(), [PRESSED, LET_GO]);
    }

    #[test]
    fn either_ctrl_and_either_win_will_do() {
        let mut keys = Keys::new();
        keys.down(&[KeyCode::KEY_RIGHTCTRL.code(), KeyCode::KEY_RIGHTMETA.code()]);
        keys.up(&[KeyCode::KEY_RIGHTMETA.code(), KeyCode::KEY_RIGHTCTRL.code()]);
        assert_eq!(keys.said(), [PRESSED, LET_GO]);
    }

    #[test]
    fn win_alone_or_ctrl_alone_does_nothing() {
        let mut keys = Keys::new();
        for key in [META, CTRL] {
            keys.down(&[key]);
            keys.up(&[key]);
        }
        assert_eq!(keys.said(), []);
    }

    #[test]
    fn another_key_with_ctrl_win_is_another_apps_shortcut_said_at_once_and_nothing_more() {
        // e.g. Ctrl+Win+Right switches desktop, or a key touched by accident
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        keys.down(&[RIGHT]);
        assert_eq!(keys.said(), [PRESSED, Event::Other]); // (at once, without waiting for Ctrl+Win to be let go)
        keys.up(&[RIGHT]);
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), []);
    }

    #[test]
    fn shift_touched_while_dictating_ends_it_like_any_other_key() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        keys.down(&[SHIFT]);
        keys.up(&[SHIFT]);
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, Event::Other]);
    }

    #[test]
    fn more_keys_of_another_apps_shortcut_are_said_once() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META, RIGHT, SHIFT, SPACE, ALT]);
        keys.up(&[ALT, SPACE, SHIFT, RIGHT, META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, Event::Other]);
    }

    #[test]
    fn after_another_apps_shortcut_win_again_is_an_ordinary_dictation() {
        // Ctrl+Win+Right, lift Win, Win again (Ctrl held): not the gesture that starts transcribing.
        let mut keys = Keys::new();
        keys.down(&[CTRL, META, RIGHT]);
        keys.up(&[RIGHT, META]);
        assert_eq!(keys.said(), [PRESSED, Event::Other]);
        assert!(!keys.undecided());

        keys.down(&[META]);
        keys.up(&[META, CTRL]);

        assert_eq!(keys.said(), [PRESSED, LET_GO]);
    }

    #[test]
    fn ctrl_win_pressed_while_another_key_is_held_is_never_reported() {
        let mut keys = Keys::new();
        keys.down(&[RIGHT, CTRL, META]);
        keys.up(&[META, CTRL, RIGHT]);
        assert_eq!(keys.said(), []);

        keys.down(&[CTRL, META]); // and the next is a dictation as usual
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, LET_GO]);
    }

    #[test]
    fn alt_pressed_mid_hold_is_said_at_once_and_again_at_the_release() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        keys.down(&[ALT]);
        assert_eq!(keys.said(), [PRESSED, Event::Hold { down: true, alt: true, letter: None }]);
        keys.up(&[ALT, META, CTRL]);
        assert_eq!(keys.said(), [Event::Hold { down: false, alt: true, letter: None }]);
    }

    #[test]
    fn alt_held_before_ctrl_win_counts() {
        let mut keys = Keys::new();
        keys.down(&[ALT, CTRL, META]);
        keys.up(&[META, CTRL, ALT]);
        let alt = |down| Event::Hold { down, alt: true, letter: None };
        assert_eq!(keys.said(), [alt(true), alt(false)]);
    }

    #[test]
    fn alt_and_a_refinements_letter_choose_it() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META, ALT, C]);
        keys.up(&[C, ALT, META, CTRL]);
        let said = keys.said();
        assert_eq!(said.last(), Some(&Event::Hold { down: false, alt: true, letter: Some('c') }));
        assert!(!said.contains(&Event::Other));
    }

    #[test]
    fn alt_and_a_letter_that_is_no_refinements_is_another_apps_shortcut() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META, ALT, X]);
        keys.up(&[X, ALT, META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, Event::Hold { down: true, alt: true, letter: None }, Event::Other]);
    }

    #[test]
    fn a_letter_without_alt_is_another_apps_shortcut() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META, C]);
        keys.up(&[C, META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, Event::Other]);
    }

    #[test]
    fn without_a_list_of_refinements_any_letter_with_alt_is_one() {
        let mut keys = Keys::with(Chord::new(true, None));
        keys.down(&[CTRL, META, ALT, X]);
        keys.up(&[X, ALT, META, CTRL]);
        assert_eq!(keys.said().last(), Some(&Event::Hold { down: false, alt: true, letter: Some('x') }));
    }

    #[test]
    fn the_next_hold_starts_without_the_last_ones_alt_and_letter() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META, ALT, C]);
        keys.up(&[C, ALT, META, CTRL]);
        keys.wait(2.0);
        keys.said();
        keys.down(&[CTRL, META]);
        keys.wait(2.0);
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, LET_GO]);
    }

    #[test]
    fn when_the_key_was_pressed_is_the_kernels_time_for_it() {
        let mut chord = Chord::new(true, None);
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        assert_eq!(chord.pressed_at(), None);
        chord.key(CTRL, kind(CTRL), true, Instant::now(), Some(at - Duration::from_secs(1)));
        chord.key(META, kind(META), true, Instant::now(), Some(at));
        assert_eq!(chord.pressed_at(), Some(at));
    }

    // --- hands-free ---

    /// Ctrl+Win+Space, let go: still dictating.
    fn hands_free() -> Keys {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        keys.down(&[SPACE]);
        keys.up(&[SPACE]);
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [PRESSED]); // let go of Ctrl+Win: still dictating
        keys.wait(0.8);
        keys
    }

    fn ctrl_win_space(keys: &mut Keys) {
        keys.down(&[CTRL, META, SPACE]);
        keys.up(&[SPACE, META, CTRL]);
    }

    #[test]
    fn ctrl_win_space_dictates_hands_free_until_ctrl_win_space_again() {
        let mut keys = hands_free();
        ctrl_win_space(&mut keys);
        assert_eq!(keys.said(), [LET_GO]);

        keys.down(&[CTRL, META]); // and the next is a dictation as usual
        keys.wait(1.0);
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, LET_GO]);
    }

    #[test]
    fn hands_free_ctrl_win_alone_or_another_apps_shortcut_does_not_end_it() {
        let mut keys = hands_free();
        keys.down(&[CTRL, META]);
        keys.up(&[META, CTRL]);
        keys.down(&[CTRL, META, RIGHT]); // e.g. switching desktops
        keys.up(&[RIGHT, META, CTRL]);
        keys.wait(0.8);
        assert_eq!(keys.said(), []);

        ctrl_win_space(&mut keys);
        assert_eq!(keys.said(), [LET_GO]);
    }

    #[test]
    fn hands_free_ctrl_win_pressed_while_another_key_is_held_does_not_end_it_even_with_space() {
        let mut keys = hands_free();
        keys.down(&[RIGHT, CTRL, META, SPACE]);
        keys.up(&[SPACE, META, CTRL, RIGHT]);
        assert_eq!(keys.said(), []);
    }

    #[test]
    fn hands_free_alt_and_a_letter_choose_its_refinement_as_usual() {
        let mut keys = hands_free();
        keys.down(&[CTRL, META, SPACE, ALT, C]);
        keys.up(&[C, ALT, SPACE, META, CTRL]);
        let alt = Event::Hold { down: true, alt: true, letter: None };
        assert_eq!(keys.said(), [alt, Event::Hold { down: false, alt: true, letter: Some('c') }]);
    }

    #[test]
    fn hands_free_alt_from_the_first_hold_is_kept() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META, ALT, C, SPACE]);
        keys.up(&[SPACE, C, ALT, META, CTRL]);
        keys.said();
        ctrl_win_space(&mut keys);
        assert_eq!(keys.said(), [Event::Hold { down: false, alt: true, letter: Some('c') }]);
    }

    #[test]
    fn space_does_not_make_it_hands_free_when_no_dictation_was_started() {
        // e.g. a paused transcript needs answering first: Ctrl+Win must work as usual next time.
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        keys.chord.refuse();
        keys.down(&[SPACE]);
        keys.up(&[SPACE]);
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, LET_GO]);

        keys.wait(2.0);
        keys.down(&[CTRL, META]);
        keys.wait(1.0);
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, LET_GO]);
    }

    // --- the two taps that start and stop transcribing (tests/test_transcribe_mode.py) ---

    #[test]
    fn two_quick_taps_of_win_with_ctrl_held_start_transcribing() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        keys.wait(0.1);
        keys.up(&[META]);
        assert_eq!(keys.said(), [PRESSED, LET_GO]); // the first tap is reported like any hold
        assert!(keys.undecided()); // but may yet be the gesture: its dictation waits
        keys.wait(0.2);
        keys.down(&[META]);
        assert_eq!(keys.said(), [PRESSED]);
        assert!(keys.undecided());
        keys.wait(0.1);
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [Event::Again]); // instead of the second's release
        assert!(keys.undecided()); // until the app has dealt with it
        keys.chord.went_again();
        assert!(!keys.undecided());
    }

    #[test]
    fn doing_it_again_stops_it() {
        let mut keys = Keys::new();
        for _ in 0..2 {
            keys.down(&[CTRL, META]);
            keys.up(&[META]);
            keys.down(&[META]);
            keys.up(&[META, CTRL]);
            assert_eq!(keys.said(), [PRESSED, LET_GO, PRESSED, Event::Again]);
            keys.chord.went_again();
            keys.wait(3.0);
        }
    }

    #[test]
    fn a_tap_alone_is_decided_once_ctrl_is_let_go_or_a_second_has_passed() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        keys.up(&[META]);
        assert!(keys.undecided());
        keys.wait(0.99);
        assert!(keys.undecided());
        keys.wait(0.02);
        assert!(!keys.undecided());

        keys.up(&[CTRL]);
        keys.down(&[CTRL, META]);
        keys.up(&[META]);
        assert!(keys.undecided());
        keys.up(&[CTRL]);
        assert!(!keys.undecided());
    }

    #[test]
    fn letting_go_of_ctrl_first_is_not_a_tap_towards_the_gesture() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        keys.up(&[CTRL]);
        assert!(!keys.undecided());
        keys.down(&[CTRL]);
        keys.up(&[CTRL, META]);
        assert_eq!(keys.said(), [PRESSED, LET_GO, PRESSED, LET_GO]);
    }

    #[test]
    fn an_ordinary_dictation_is_not_mistaken_for_it() {
        // Letting go of Win before Ctrl, then pressing Win again after a moment, is just dictating.
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        keys.up(&[META]);
        keys.wait(1.2); // Ctrl still held, but too long to be the gesture
        keys.down(&[META]);
        assert!(!keys.undecided());
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, LET_GO, PRESSED, LET_GO]);
    }

    #[test]
    fn pressing_win_again_at_the_end_of_a_dictation_keeps_it() {
        // Holding Ctrl, Win let go after a dictation and pressed again at once: the dictation's kept, and the
        // second press is just another dictation (once, this started transcribing and threw the dictation away).
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        keys.wait(0.7); // longer than a tap
        keys.up(&[META]);
        assert!(!keys.undecided());
        keys.down(&[META]);
        assert!(!keys.undecided());
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, LET_GO, PRESSED, LET_GO]);
    }

    #[test]
    fn a_tap_then_holding_win_to_speak_is_a_dictation() {
        // A fumbled start: Win tapped, then pressed again and held while speaking. That's dictating.
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        keys.up(&[META]);
        keys.down(&[META]);
        assert!(keys.undecided());
        keys.wait(0.7);
        assert!(!keys.undecided()); // held longer than a tap: the first tap's dictation need wait no more
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, LET_GO, PRESSED, LET_GO]);
    }

    #[test]
    fn a_hold_is_a_tap_for_just_under_half_a_second() {
        for (held, tap) in [(0.49, true), (0.5, false)] {
            let mut keys = Keys::new();
            keys.down(&[CTRL, META]);
            keys.wait(held);
            keys.up(&[META]);
            assert_eq!(keys.undecided(), tap, "held {held} s");
        }
    }

    #[test]
    fn a_hold_with_alt_is_not_a_tap() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META, ALT]);
        keys.up(&[ALT, META]);
        assert!(!keys.undecided());
        keys.down(&[META]);
        keys.up(&[META, CTRL]);
        assert!(!keys.said().contains(&Event::Again));
    }

    #[test]
    fn without_the_gesture_two_taps_are_two_dictations() {
        let mut keys = Keys::with(Chord::new(false, None));
        keys.down(&[CTRL, META]);
        keys.up(&[META]);
        assert!(!keys.undecided());
        keys.down(&[META]);
        keys.up(&[META, CTRL]);
        assert_eq!(keys.said(), [PRESSED, LET_GO, PRESSED, LET_GO]);
    }

    #[test]
    fn a_keyboard_unplugged_lets_go_of_every_key() {
        let mut keys = Keys::new();
        keys.down(&[CTRL, META]);
        keys.wait(1.0);
        let events = keys.chord.release_all(keys.now);
        assert_eq!(events, [LET_GO]);
        keys.said();

        keys.down(&[CTRL, META]); // (not taken for auto-repeat of the keys it held)
        assert_eq!(keys.said(), [PRESSED]);
    }

    #[test]
    fn the_keys_of_the_chord_are_known_by_their_codes() {
        assert_eq!(kind(KeyCode::KEY_RIGHTALT.code()), Some(Kind::Alt));
        assert_eq!(kind(KeyCode::KEY_A.code()), Some(Kind::Letter('a')));
        assert_eq!(kind(KeyCode::KEY_Z.code()), Some(Kind::Letter('z')));
        assert_eq!(kind(SPACE), Some(Kind::Space));
        assert_eq!(kind(RIGHT), None);
        assert_eq!(kind(SHIFT), None);
    }

    #[test]
    fn mouse_and_gamepad_buttons_are_buttons_and_keyboard_keys_are_not() {
        for code in [0x110, 0x111, 0x112, 0x113, 0x100, 0x130, 0x14a, 0x220, 0x2c0] {
            assert!(button(code), "{code:#x}");
        }
        for code in [CTRL, META, RIGHT, SPACE, KeyCode::KEY_MICMUTE.code(), 0x160, 0x1d0] {
            assert!(!button(code), "{code:#x}");
        }
    }

    // --- keyboards coming and going (tests/test_keyboards.py). The keyboards here are stand-ins (no key
    // reaches your desktop), in a folder of the test's own, but the hotkey watching them is the real one. ---

    /// A stand-in keyboard, as the test holds it.
    #[derive(Clone)]
    struct Plug {
        path: PathBuf,
        name: String,
        ctrl: bool,
        denied: Arc<AtomicBool>, // not this session's to read (yet)
        gone: Arc<AtomicBool>,
        queued: Arc<Mutex<VecDeque<Key>>>,
        read: Arc<OwnedFd>,
        write: Arc<OwnedFd>,
    }

    impl Plug {
        fn key(&self, code: u16, down: bool) {
            self.queued.lock().unwrap().push_back(Key { code, value: down as i32, at: SystemTime::now() });
            self.nudge();
        }

        fn nudge(&self) {
            assert_eq!(unsafe { libc::write(self.write.as_raw_fd(), b".".as_ptr().cast(), 1) }, 1);
        }

        fn chord(&self, down: bool) {
            for code in if down { [CTRL, META] } else { [META, CTRL] } {
                self.key(code, down);
            }
        }

        fn unplug(&self) {
            self.gone.store(true, Ordering::SeqCst);
            std::fs::remove_file(&self.path).unwrap();
            self.nudge();
        }
    }

    /// The same keyboard, as the hotkey reads it.
    struct Stand(Plug);

    impl Device for Stand {
        fn name(&self) -> String {
            self.0.name.clone()
        }

        fn has_ctrl(&self) -> bool {
            self.0.ctrl
        }

        fn fd(&self) -> RawFd {
            self.0.read.as_raw_fd()
        }

        fn read(&mut self) -> io::Result<Vec<Key>> {
            let mut byte = [0u8; 1];
            unsafe { libc::read(self.0.read.as_raw_fd(), byte.as_mut_ptr().cast(), 1) };
            if self.0.gone.load(Ordering::SeqCst) {
                return Err(io::Error::from_raw_os_error(libc::ENODEV));
            }
            Ok(self.0.queued.lock().unwrap().pop_front().into_iter().collect())
        }
    }

    /// A folder of stand-in keyboards, the hotkey watching them, and what it has said.
    struct Desk {
        folder: PathBuf,
        plugs: Arc<Mutex<HashMap<PathBuf, Plug>>>,
        said: Arc<Mutex<Vec<Event>>>,
        opened: Arc<AtomicUsize>,
    }

    impl Desk {
        fn new(name: &str) -> Desk {
            let folder = std::env::temp_dir().join(format!("dictate-hotkey-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder).unwrap();
            Desk { folder, plugs: Arc::default(), said: Arc::default(), opened: Arc::default() }
        }

        /// Plug in a keyboard, as event<n>.
        fn plug(&self, n: u32) -> Plug {
            self.plug_as(n, "USB keyboard", true, false)
        }

        fn plug_as(&self, n: u32, name: &str, ctrl: bool, denied: bool) -> Plug {
            let mut ends = [0; 2];
            assert_eq!(unsafe { libc::pipe(ends.as_mut_ptr()) }, 0);
            let (read, write) = unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
            let plug = Plug {
                path: self.folder.join(format!("event{n}")),
                name: name.to_string(),
                ctrl,
                denied: Arc::new(AtomicBool::new(denied)),
                gone: Arc::default(),
                queued: Arc::default(),
                read: Arc::new(read),
                write: Arc::new(write),
            };
            self.plugs.lock().unwrap().insert(plug.path.clone(), plug.clone());
            std::fs::write(&plug.path, "").unwrap(); // the device's node appearing
            // (a new node changes the folder: make sure of it, however coarse the folder's clock)
            let later = SystemTime::now() + Duration::from_millis(n as u64 + 1);
            std::fs::File::open(&self.folder).unwrap().set_modified(later).unwrap();
            plug
        }

        fn open(&self) -> Open {
            let (plugs, opened) = (self.plugs.clone(), self.opened.clone());
            Box::new(move |path| {
                opened.fetch_add(1, Ordering::SeqCst);
                let plug = plugs.lock().unwrap().get(path).cloned().ok_or(io::ErrorKind::NotFound)?;
                if plug.gone.load(Ordering::SeqCst) {
                    return Err(io::ErrorKind::NotFound.into());
                }
                if plug.denied.load(Ordering::SeqCst) {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                Ok(Box::new(Stand(plug)) as Box<dyn Device>)
            })
        }

        fn pace() -> Pace {
            let short = Duration::from_millis(50);
            Pace { rescan: short, retry_unwatched: short, retry: short }
        }

        fn callback(&self) -> Callback {
            let said = self.said.clone();
            Box::new(move |event| said.lock().unwrap().push(event))
        }

        /// The real hotkey, watching this folder's keyboards.
        fn hotkey(&self) -> Hotkey {
            Hotkey::watching(&self.folder, Self::pace(), self.open(), self.callback(), None)
        }

        /// The watcher alone, not running: for looking at what it watches.
        fn watcher(&self, pace: Pace) -> Watcher {
            let chord = Mutex::new(Chord::new(true, None));
            let shared = Arc::new(Shared { chord, callback: self.callback(), stop: AtomicBool::new(false) });
            Watcher::new(&self.folder, pace, self.open(), shared)
        }

        fn eventually(&self, expected: &[Event]) {
            let deadline = Instant::now() + Duration::from_secs(3);
            while *self.said.lock().unwrap() != expected {
                assert!(Instant::now() < deadline, "never happened: {:?}", self.said.lock().unwrap());
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl Drop for Desk {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    fn sleep(seconds: f64) {
        std::thread::sleep(Duration::from_secs_f64(seconds));
    }

    #[test]
    fn ctrl_win_still_works_after_a_keyboard_is_unplugged() {
        let desk = Desk::new("unplugged");
        let (gone, kept) = (desk.plug(1), desk.plug(2));
        let _hotkey = desk.hotkey();

        gone.unplug();
        sleep(0.2);
        kept.chord(true);
        kept.chord(false);

        desk.eventually(&[PRESSED, LET_GO]);
    }

    #[test]
    fn a_keyboard_plugged_in_later_works() {
        let desk = Desk::new("later");
        desk.plug(1);
        let _hotkey = desk.hotkey();

        let new = desk.plug(2);
        sleep(0.3);
        new.chord(true);

        desk.eventually(&[PRESSED]);
    }

    #[test]
    fn a_keyboard_that_drops_out_and_comes_back_works_again() {
        // A USB hub dropping out for a moment: the same keyboard, gone, then back (as a new device).
        let desk = Desk::new("back");
        let keyboard = desk.plug(1);
        let _hotkey = desk.hotkey();
        keyboard.unplug();
        sleep(0.2);

        let back = desk.plug(1);
        sleep(0.3);
        back.chord(true);
        back.chord(false);

        desk.eventually(&[PRESSED, LET_GO]);
    }

    #[test]
    fn unplugged_mid_dictation_it_counts_as_let_go() {
        let desk = Desk::new("mid-dictation");
        let keyboard = desk.plug(1);
        let _hotkey = desk.hotkey();
        keyboard.chord(true);
        desk.eventually(&[PRESSED]);

        keyboard.unplug();

        desk.eventually(&[PRESSED, LET_GO]); // not left recording, with Ctrl+Win held for ever
    }

    #[test]
    fn a_keyboard_not_ours_to_read_at_first_works_once_it_is() {
        // Started at login, before logind lets this session read the keyboards: nothing in the folder changes
        // when it does.
        let desk = Desk::new("denied");
        let keyboard = desk.plug_as(1, "USB keyboard", true, true);
        let _hotkey = desk.hotkey();
        sleep(0.2);

        keyboard.denied.store(false, Ordering::SeqCst);
        sleep(0.3);
        keyboard.chord(true);

        desk.eventually(&[PRESSED]);
    }

    #[test]
    fn a_keyboard_not_ours_to_read_is_tried_again_sooner_while_none_is_watched() {
        let desk = Desk::new("retry");
        desk.plug_as(1, "USB keyboard", true, true);
        let (look, soon, late) = (Duration::from_millis(10), Duration::from_millis(300), Duration::from_secs(60));
        let slow = Pace { rescan: look, retry_unwatched: soon, retry: late };
        let mut watcher = desk.watcher(slow);
        assert_eq!(watcher.denied.len(), 1);
        let tries = || desk.opened.load(Ordering::SeqCst);
        assert_eq!(tries(), 1);

        watcher.turn();
        assert_eq!(tries(), 1); // (not at every look)
        sleep(0.35);
        watcher.turn();
        assert_eq!(tries(), 2);

        desk.plug(2); // one is watched now: the other is tried only every retry
        watcher.turn();
        assert_eq!(watcher.watching.len(), 1);
        let before = tries();
        sleep(0.35);
        watcher.turn();
        assert_eq!(tries(), before);
    }

    #[test]
    fn a_keyboard_that_is_gone_is_no_longer_waited_for() {
        let desk = Desk::new("denied-gone");
        let keyboard = desk.plug_as(1, "USB keyboard", true, true);
        let mut watcher = desk.watcher(Desk::pace());
        assert_eq!(watcher.denied.len(), 1);

        std::fs::remove_file(&keyboard.path).unwrap();
        watcher.scan();

        assert!(watcher.denied.is_empty());
    }

    #[test]
    fn dictates_own_virtual_keyboard_is_not_watched() {
        let desk = Desk::new("virtual");
        desk.plug_as(1, VIRTUAL, true, false);
        let watcher = desk.watcher(Desk::pace());

        assert!(watcher.watching.is_empty());
    }

    #[test]
    fn only_keyboards_are_watched_and_only_event_nodes_are_looked_at() {
        let desk = Desk::new("mice");
        desk.plug_as(1, "USB mouse", false, false);
        let keyboard = desk.plug(2);
        std::fs::write(desk.folder.join("mouse0"), "").unwrap();
        std::fs::create_dir(desk.folder.join("by-id")).unwrap();
        let watcher = desk.watcher(Desk::pace());

        assert_eq!(watcher.watching.keys().collect::<Vec<_>>(), [&keyboard.path]);
        assert_eq!(desk.opened.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_folder_that_is_not_there_is_no_keyboards() {
        let desk = Desk::new("missing");
        std::fs::remove_dir_all(&desk.folder).unwrap();
        let mut watcher = desk.watcher(Desk::pace());
        watcher.turn();
        assert!(watcher.watching.is_empty());
    }

    #[test]
    fn clicking_the_mouse_while_dictating_is_not_another_apps_shortcut() {
        // A mouse's buttons come as keys too (and some mice are keyboards as well): clicking around while
        // holding Ctrl+Win carries on dictating.
        let desk = Desk::new("mouse");
        let keyboard = desk.plug(1);
        let _hotkey = desk.hotkey();
        keyboard.chord(true);

        for button in [KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT, KeyCode::BTN_MIDDLE, KeyCode::BTN_SIDE] {
            keyboard.key(button.code(), true);
            keyboard.key(button.code(), false);
        }
        keyboard.chord(false);

        desk.eventually(&[PRESSED, LET_GO]);
    }

    #[test]
    fn another_key_while_dictating_is_still_another_apps_shortcut() {
        let desk = Desk::new("other");
        let keyboard = desk.plug(1);
        let _hotkey = desk.hotkey();
        keyboard.chord(true);

        keyboard.key(RIGHT, true);

        desk.eventually(&[PRESSED, Event::Other]);
    }

    #[test]
    fn space_while_dictating_makes_it_hands_free_until_space_again() {
        let desk = Desk::new("hands-free");
        let keyboard = desk.plug(1);
        let _hotkey = desk.hotkey();
        keyboard.chord(true);
        keyboard.key(SPACE, true);
        keyboard.key(SPACE, false);
        keyboard.chord(false);
        keyboard.chord(true); // (Ctrl+Win alone: nothing)
        keyboard.chord(false);
        sleep(0.2);
        desk.eventually(&[PRESSED]);

        keyboard.chord(true);
        keyboard.key(SPACE, true);
        keyboard.key(SPACE, false);
        keyboard.chord(false);

        desk.eventually(&[PRESSED, LET_GO]);
    }

    #[test]
    fn space_does_not_make_it_hands_free_when_the_app_started_no_dictation() {
        // e.g. a paused transcript needs answering first: Ctrl+Win must work as usual next time.
        let desk = Desk::new("refused");
        let keyboard = desk.plug(1);
        let hotkey = desk.hotkey();
        keyboard.chord(true);
        desk.eventually(&[PRESSED]);
        hotkey.refuse();

        keyboard.key(SPACE, true);
        keyboard.key(SPACE, false);
        keyboard.chord(false);

        desk.eventually(&[PRESSED, LET_GO]);
    }

    #[test]
    fn a_repeating_key_is_not_another_press() {
        let desk = Desk::new("repeat");
        let keyboard = desk.plug(1);
        let _hotkey = desk.hotkey();
        keyboard.chord(true);
        for _ in 0..3 {
            let repeat = Key { code: META, value: 2, at: SystemTime::now() };
            keyboard.queued.lock().unwrap().push_back(repeat);
            keyboard.nudge();
        }
        sleep(0.6);
        keyboard.chord(false);

        desk.eventually(&[PRESSED, LET_GO]);
    }

    #[test]
    fn the_app_can_ask_about_the_two_taps_and_when_the_key_was_pressed() {
        let desk = Desk::new("asked");
        let keyboard = desk.plug(1);
        let hotkey = desk.hotkey();
        assert!(!hotkey.undecided() && hotkey.pressed_at().is_none());
        keyboard.chord(true);
        keyboard.key(META, false);
        keyboard.key(META, true);
        keyboard.chord(false);

        desk.eventually(&[PRESSED, LET_GO, PRESSED, Event::Again]);
        assert!(hotkey.undecided() && hotkey.pressed_at().is_some());
        hotkey.went_again();
        assert!(!hotkey.undecided());
    }
}
