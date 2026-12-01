//! The microphone Dictate records: decided here, and only here. The first one connected in the order set on the
//! Settings page (those seen for the first time join its end, the system's default one first, so until you
//! change the order it's the default one); a wireless headset that's switched off doesn't count as connected
//! (headsets.rs).
//!
//! What's connected is checked every POLL seconds, on a thread of its own. When the one to record changes (a
//! headset switched on or off, one plugged in or out, the order changed), every recording of the microphone
//! that's running (a dictation, a call: they follow it while they run) is moved to it by PipeWire, as it's
//! recorded: nothing's restarted, nothing's lost, and the recording carries on in the same file. Dictations
//! start with it, calls too, and the Settings page shows it.
use std::collections::HashMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

pub const POLL: f64 = 2.0; // seconds between checks of what's connected
const ANSWER_WITHIN: Duration = Duration::from_secs(2); // how long pactl may take

/// A microphone: (name, description). Names are PipeWire's, which stay the same when a microphone is plugged
/// in again.
pub type Mic = (String, String);

/// How a command went: whether it succeeded, and what it printed.
#[derive(Debug, Clone, PartialEq)]
pub struct Ran {
    pub ok: bool,
    pub out: String,
}

/// Runs a command (its name, then its arguments): None if it couldn't be run, or took too long.
pub type Run = dyn Fn(&[&str]) -> Option<Ran> + Send + Sync;

/// Run a command, for at most ANSWER_WITHIN.
pub fn run(command: &[&str]) -> Option<Ran> {
    let (program, arguments) = command.split_first()?;
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut printed = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = printed.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    });
    let deadline = Instant::now() + ANSWER_WITHIN;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    Some(Ran { ok: status.success(), out: reader.join().ok()? })
}

/// The microphones connected now, the default one first. A wireless headset that's off doesn't count, though
/// its dongle's still plugged in, where its dongle can say so: off(card) says whether the headset whose dongle
/// is ALSA's sound card number card is (headsets::off).
pub fn microphones(run: &Run, off: &dyn Fn(u32) -> bool) -> Vec<Mic> {
    let Some(sources) = run(&["pactl", "-f", "json", "list", "sources"]) else { return Vec::new() };
    let Some(default) = run(&["pactl", "get-default-source"]) else { return Vec::new() };
    listed(&sources.out, default.out.trim(), off)
}

/// The microphones among the sources pactl listed (as JSON), the default one first.
pub fn listed(sources: &str, default: &str, off: &dyn Fn(u32) -> bool) -> Vec<Mic> {
    let Ok(Value::Array(sources)) = serde_json::from_str(sources) else { return Vec::new() };
    let mut is_off: HashMap<String, bool> = HashMap::new(); // sound card: whether it's a wireless headset's dongle,
    let mut mics = Vec::new(); //                              and the headset's off
    for source in &sources {
        let Some(name) = source.get("name").and_then(Value::as_str) else { continue };
        let property = |key: &str| source.get("properties").and_then(|properties| properties.get(key));
        if property("media.class").and_then(Value::as_str) != Some("Audio/Source") {
            continue; // (a monitor of what an output plays, not a microphone)
        }
        if name.starts_with("dictate-") {
            continue; // (not our echo canceller's)
        }
        let card = match property("alsa.card") {
            Some(Value::String(card)) => Some(card.trim().to_string()),
            Some(Value::Number(card)) => Some(card.to_string()),
            _ => None,
        };
        if let Some(card) = card {
            let asked = || card.parse().is_ok_and(off);
            if *is_off.entry(card.clone()).or_insert_with(asked) {
                continue; // (a headset that's off, its dongle still plugged in, isn't connected: headsets.rs)
            }
        }
        let description = source.get("description").and_then(Value::as_str).filter(|described| !described.is_empty());
        mics.push((name.to_string(), description.unwrap_or(name).to_string()));
    }
    mics.sort_by_key(|(name, _)| name != default);
    mics
}

/// The microphones connected to this machine now.
pub fn connected_now() -> Vec<Mic> {
    microphones(&run, &crate::headsets::off)
}

/// A recording of the microphone, running, that can be moved to another microphone (capture::Capture).
pub trait Recording: Send + Sync {
    /// Record mic from now on (slow). Returns whether it does.
    fn move_to(&self, mic: &str) -> bool;
}

type Listener = Arc<dyn Fn() + Send + Sync>;

struct State {
    order: Vec<Mic>,                      // every microphone seen, preferred first (the settings' "microphones")
    current: Option<String>,
    connected: Vec<Mic>,
    listeners: Vec<(u64, Listener)>,
    listened: u64,                        // how many listeners there have been
    following: Vec<Arc<dyn Recording>>,
}

/// current: the name of the microphone to record, or None: the system's default (none in the order is
/// connected); connected: those connected now. listen(f): f() when either changes.
pub struct Microphone {
    state: Mutex<State>,
    find: Box<dyn Fn() -> Vec<Mic> + Send + Sync>,
    save: Box<dyn Fn(&[Mic]) + Send + Sync>,
}

impl Microphone {
    /// order: the order from the settings; save(order) keeps it there when it changes; find() says which are
    /// connected now (connected_now). Looks once, here; start() to keep looking.
    pub fn new(
        order: Vec<Mic>,
        save: impl Fn(&[Mic]) + Send + Sync + 'static,
        find: impl Fn() -> Vec<Mic> + Send + Sync + 'static,
    ) -> Arc<Self> {
        let state = State { order, current: None, connected: Vec::new(), listeners: Vec::new(), listened: 0, following: Vec::new() };
        let microphone = Arc::new(Self { state: Mutex::new(state), find: Box::new(find), save: Box::new(save) });
        microphone.refresh();
        microphone
    }

    /// Check what's connected every POLL seconds, on a thread of its own, for as long as this is kept.
    pub fn start(self: &Arc<Self>) {
        let microphone = Arc::downgrade(self);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs_f64(crate::pace::pace().microphone_poll));
                let Some(microphone) = microphone.upgrade() else { break };
                microphone.refresh();
            }
        });
    }

    pub fn current(&self) -> Option<String> {
        self.state.lock().unwrap().current.clone()
    }

    pub fn connected(&self) -> Vec<Mic> {
        self.state.lock().unwrap().connected.clone()
    }

    pub fn order(&self) -> Vec<Mic> {
        self.state.lock().unwrap().order.clone()
    }

    /// f() whenever the microphone to record or what's connected changes, on the thread that found out (the
    /// one checking, or set_order's). Returns what unlisten takes to stop it.
    pub fn listen(&self, f: impl Fn() + Send + Sync + 'static) -> u64 {
        let mut state = self.state.lock().unwrap();
        state.listened += 1;
        let id = state.listened;
        state.listeners.push((id, Arc::new(f)));
        id
    }

    pub fn unlisten(&self, id: u64) {
        self.state.lock().unwrap().listeners.retain(|(listener, _)| *listener != id);
    }

    /// The order set on the Settings page, preferred first.
    pub fn set_order(&self, order: Vec<Mic>) {
        let connected = {
            let mut state = self.state.lock().unwrap();
            state.order = order;
            (self.save)(&state.order);
            state.connected.clone()
        };
        self.update(connected);
    }

    /// Check what's connected now, on this thread (slow-ish: about 20 ms).
    pub fn refresh(&self) {
        self.update((self.find)());
    }

    /// found: those connected now (microphones).
    pub fn update(&self, found: Vec<Mic>) {
        let mut connected: Vec<Mic> = Vec::new();
        for (name, label) in found {
            match connected.iter_mut().find(|(known, _)| *known == name) {
                Some(known) => known.1 = label,
                None => connected.push((name, label)),
            }
        }
        let mut state = self.state.lock().unwrap();
        let new: Vec<Mic> = connected.iter().filter(|(name, _)| !state.order.iter().any(|(known, _)| known == name)).cloned().collect();
        if !new.is_empty() {
            state.order.extend(new);
            (self.save)(&state.order);
        }
        let is_connected = |name: &String| connected.iter().any(|(there, _)| there == name);
        let current = state.order.iter().map(|(name, _)| name).find(|name| is_connected(name)).cloned();
        let changed = current != state.current;
        if changed {
            let label = connected.iter().find(|(name, _)| Some(name) == current.as_ref()).map(|(_, label)| label.as_str());
            crate::log!("microphone: recording {}", label.unwrap_or("the system's default"));
            state.current = current.clone();
            if let (Some(current), false) = (current, state.following.is_empty()) {
                let recordings = state.following.clone();
                std::thread::spawn(move || {
                    for recording in recordings {
                        recording.move_to(&current);
                    }
                });
            }
        }
        let same = |a: &[Mic], b: &[Mic]| a.len() == b.len() && a.iter().all(|mic| b.contains(mic));
        if changed || !same(&connected, &state.connected) {
            state.connected = connected;
            let listeners: Vec<Listener> = state.listeners.iter().map(|(_, listener)| listener.clone()).collect();
            drop(state); // (let go of before they're called: they ask what's current)
            for listener in listeners {
                listener();
            }
        }
    }

    /// recording (of the microphone, started) is moved to the microphone whenever it changes, until
    /// unfollow(recording).
    pub fn follow(&self, recording: Arc<dyn Recording>) {
        self.state.lock().unwrap().following.push(recording);
    }

    pub fn unfollow(&self, recording: &Arc<dyn Recording>) {
        let same = |followed: &Arc<dyn Recording>| std::ptr::addr_eq(Arc::as_ptr(followed), Arc::as_ptr(recording));
        let mut state = self.state.lock().unwrap();
        if let Some(at) = state.following.iter().position(same) {
            state.following.remove(at);
        }
    }
}

#[cfg(test)]
mod tests {
    //! Choosing the microphone: Dictate records the first connected one in the order set on the Settings page,
    //! and starts out with the system's default one first, so nothing changes until you change the order.
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};

    const WEBCAM: (&str, &str) = ("alsa_input.usb-Logitech_StreamCam", "StreamCam Analog Stereo");
    const HEADSET: (&str, &str) = ("alsa_input.usb-Corsair_HS70", "CORSAIR HS70 Pro Wireless Gaming Headset Mono");

    fn mics(mics: &[(&str, &str)]) -> Vec<Mic> {
        mics.iter().map(|(name, label)| (name.to_string(), label.to_string())).collect()
    }

    /// What `pactl -f json list sources` prints with the webcam and the headset's dongle plugged in, the
    /// speakers' monitor and our own echo canceller listed among them.
    const SOURCES: &str = r#"[
        {"index": 51, "name": "alsa_output.pci-0000_04_00.1.hdmi-stereo.monitor", "description": "Monitor of Speakers",
         "properties": {"media.class": "Audio/Sink", "alsa.card": "0"}},
        {"index": 60, "name": "alsa_input.usb-Logitech_StreamCam", "description": "StreamCam Analog Stereo",
         "properties": {"media.class": "Audio/Source", "alsa.card": "1"}},
        {"index": 61, "name": "alsa_input.usb-Corsair_HS70", "description": "CORSAIR HS70 Pro Wireless Gaming Headset Mono",
         "properties": {"media.class": "Audio/Source", "alsa.card": "2"}},
        {"index": 70, "name": "dictate-echo-cancel-4242-0", "description": "Dictate: microphone without the speakers",
         "properties": {"media.class": "Audio/Source"}},
        {"index": 71, "name": "bluez_input.AA_BB", "description": "",
         "properties": {"media.class": "Audio/Source"}}
    ]"#;

    fn pactl(sources: Option<&'static str>, default: &'static str) -> impl Fn(&[&str]) -> Option<Ran> + Send + Sync {
        move |command: &[&str]| match command {
            ["pactl", "-f", "json", "list", "sources"] => sources.map(|out| Ran { ok: true, out: out.to_string() }),
            ["pactl", "get-default-source"] => Some(Ran { ok: true, out: format!("{default}\n") }),
            other => panic!("not expected to run {other:?}"),
        }
    }

    #[test]
    fn the_microphones_connected_are_listed_the_default_one_first() {
        let found = microphones(&pactl(Some(SOURCES), HEADSET.0), &|_| false);

        assert_eq!(found, mics(&[HEADSET, WEBCAM, ("bluez_input.AA_BB", "bluez_input.AA_BB")]));
        let found = microphones(&pactl(Some(SOURCES), WEBCAM.0), &|_| false);
        assert_eq!(found[0], mics(&[WEBCAM])[0]); // (neither the speakers' monitor nor our echo canceller's)
    }

    #[test]
    fn a_headset_that_is_off_does_not_count_as_connected() {
        let asked = AtomicUsize::new(0);
        let off = |card: u32| {
            asked.fetch_add(1, Ordering::SeqCst);
            card == 2 // (the headset's dongle says it's off)
        };

        let found = microphones(&pactl(Some(SOURCES), HEADSET.0), &off);

        assert_eq!(found, mics(&[WEBCAM, ("bluez_input.AA_BB", "bluez_input.AA_BB")]));
        assert_eq!(asked.load(Ordering::SeqCst), 2); // (each sound card once; one without a card isn't asked about)
    }

    #[test]
    fn a_sound_card_is_asked_about_once_however_many_microphones_it_has() {
        let two = r#"[{"name": "a", "properties": {"media.class": "Audio/Source", "alsa.card": 3}},
                      {"name": "b", "properties": {"media.class": "Audio/Source", "alsa.card": 3}}]"#;
        let asked = AtomicUsize::new(0);
        let off = |_: u32| asked.fetch_add(1, Ordering::SeqCst) > 100;

        assert_eq!(listed(two, "b", &off), mics(&[("b", "b"), ("a", "a")]));
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn without_pactl_or_an_answer_from_it_no_microphones_are_listed() {
        assert_eq!(microphones(&pactl(None, ""), &|_| false), Vec::new());
        assert_eq!(microphones(&pactl(Some(""), ""), &|_| false), Vec::new()); // (PipeWire isn't running)
        assert_eq!(microphones(&pactl(Some("{\"not\": \"a list\"}"), ""), &|_| false), Vec::new());
        assert_eq!(run(&["dictate-no-such-program"]), None);
    }

    /// A Microphone whose settings and connected microphones are the test's: (it, what was saved, what's
    /// connected).
    type Saved = Arc<Mutex<Vec<Vec<Mic>>>>;
    type Connected = Arc<Mutex<Vec<Mic>>>;

    fn microphone(order: &[(&str, &str)], connected: &[(&str, &str)]) -> (Arc<Microphone>, Saved, Connected) {
        let (saved, there) = (Saved::default(), Arc::new(Mutex::new(mics(connected))));
        let (saving, finding) = (saved.clone(), there.clone());
        let save = move |order: &[Mic]| saving.lock().unwrap().push(order.to_vec());
        (Microphone::new(mics(order), save, move || finding.lock().unwrap().clone()), saved, there)
    }

    /// A recording that says where it's moved.
    struct Moved(Mutex<Sender<String>>);

    impl Recording for Moved {
        fn move_to(&self, mic: &str) -> bool {
            self.0.lock().unwrap().send(mic.to_string()).is_ok()
        }
    }

    fn recording() -> (Arc<dyn Recording>, Receiver<String>) {
        let (said, moves) = channel();
        (Arc::new(Moved(Mutex::new(said))), moves)
    }

    const SOON: Duration = Duration::from_secs(5);

    #[test]
    fn the_default_microphone_is_used_until_the_order_is_changed() {
        let (microphone, saved, _) = microphone(&[], &[WEBCAM, HEADSET]); // (the default one's listed first)

        assert_eq!(microphone.current().as_deref(), Some(WEBCAM.0));
        assert_eq!(microphone.order(), mics(&[WEBCAM, HEADSET]));
        assert_eq!(*saved.lock().unwrap(), [mics(&[WEBCAM, HEADSET])]);
        assert_eq!(microphone.connected(), mics(&[WEBCAM, HEADSET]));
    }

    #[test]
    fn moving_a_microphone_up_records_with_it() {
        let (microphone, saved, _) = microphone(&[], &[WEBCAM, HEADSET]);

        microphone.set_order(mics(&[HEADSET, WEBCAM]));

        assert_eq!(microphone.current().as_deref(), Some(HEADSET.0));
        assert_eq!(saved.lock().unwrap().last().unwrap(), &mics(&[HEADSET, WEBCAM]));
    }

    #[test]
    fn a_microphone_seen_for_the_first_time_joins_the_end_of_the_order() {
        let (microphone, saved, _) = microphone(&[HEADSET], &[HEADSET]);
        assert!(saved.lock().unwrap().is_empty()); // (nothing new: nothing to save)

        microphone.update(mics(&[WEBCAM, HEADSET])); // (though the webcam's the system's default)

        assert_eq!(microphone.order(), mics(&[HEADSET, WEBCAM]));
        assert_eq!(microphone.current().as_deref(), Some(HEADSET.0));
        assert_eq!(*saved.lock().unwrap(), [mics(&[HEADSET, WEBCAM])]);
    }

    #[test]
    fn when_the_preferred_microphone_is_unplugged_the_next_one_is_used_and_it_is_used_again_once_back() {
        let (microphone, _, _) = microphone(&[HEADSET, WEBCAM], &[WEBCAM]);
        assert_eq!(microphone.current().as_deref(), Some(WEBCAM.0));

        microphone.update(mics(&[WEBCAM, HEADSET]));
        assert_eq!(microphone.current().as_deref(), Some(HEADSET.0));
    }

    #[test]
    fn with_none_in_the_order_connected_it_is_the_systems_default() {
        let (microphone, _, _) = microphone(&[HEADSET, WEBCAM], &[]);
        assert_eq!(microphone.current(), None);
        let (recording, moves) = recording();
        microphone.follow(recording);

        microphone.update(mics(&[WEBCAM]));
        assert_eq!(moves.recv_timeout(SOON).as_deref(), Ok(WEBCAM.0));
        microphone.update(Vec::new()); // (unplugged: PipeWire moves it to its default by itself)

        assert_eq!(microphone.current(), None);
        assert!(moves.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn a_microphone_not_connected_can_be_forgotten() {
        let (microphone, saved, _) = microphone(&[HEADSET, WEBCAM], &[WEBCAM]);

        microphone.set_order(mics(&[WEBCAM]));

        assert_eq!(microphone.order(), mics(&[WEBCAM]));
        assert_eq!(*saved.lock().unwrap(), [mics(&[WEBCAM])]);
        assert_eq!(microphone.current().as_deref(), Some(WEBCAM.0));
    }

    #[test]
    fn a_recording_moves_to_a_preferred_microphone_once_it_is_there_and_back() {
        let (microphone, _, _) = microphone(&[HEADSET, WEBCAM], &[WEBCAM]); // (the headset's switched off)
        let (recording, moves) = recording();
        microphone.follow(recording);

        microphone.update(mics(&[WEBCAM, HEADSET])); // (switched on, mid-call)
        assert_eq!(moves.recv_timeout(SOON).as_deref(), Ok(HEADSET.0));

        microphone.update(mics(&[WEBCAM])); // (and off again)
        assert_eq!(moves.recv_timeout(SOON).as_deref(), Ok(WEBCAM.0));
    }

    #[test]
    fn a_recording_moves_when_the_order_is_changed() {
        let (microphone, _, _) = microphone(&[HEADSET, WEBCAM], &[WEBCAM, HEADSET]);
        let (recording, moves) = recording();
        microphone.follow(recording);

        microphone.set_order(mics(&[WEBCAM, HEADSET]));

        assert_eq!(moves.recv_timeout(SOON).as_deref(), Ok(WEBCAM.0));
    }

    #[test]
    fn a_recording_that_has_stopped_is_not_moved() {
        let (microphone, _, _) = microphone(&[HEADSET, WEBCAM], &[WEBCAM, HEADSET]);
        let ((stopped, stopped_moves), (running, running_moves)) = (recording(), recording());
        microphone.follow(stopped.clone());
        microphone.follow(running);
        microphone.unfollow(&stopped);

        microphone.update(mics(&[WEBCAM]));

        assert_eq!(running_moves.recv_timeout(SOON).as_deref(), Ok(WEBCAM.0));
        assert!(stopped_moves.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn a_recording_is_not_moved_while_its_microphone_stays_the_one_to_record() {
        let (microphone, _, _) = microphone(&[HEADSET, WEBCAM], &[HEADSET]);
        let (recording, moves) = recording();
        microphone.follow(recording);

        microphone.update(mics(&[HEADSET, WEBCAM])); // (another plugged in, lower in the order)

        assert!(moves.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn listeners_hear_of_a_microphone_connected_or_gone_until_they_stop_listening() {
        let (microphone, _, _) = microphone(&[HEADSET, WEBCAM], &[WEBCAM]);
        let heard = Arc::new(AtomicUsize::new(0));
        let (hearing, asked) = (heard.clone(), microphone.clone());
        let listening = microphone.listen(move || {
            asked.current(); // (a listener asks what's current: that mustn't wait for itself)
            hearing.fetch_add(1, Ordering::SeqCst);
        });

        microphone.update(mics(&[WEBCAM, HEADSET])); // (switched on: the one to record changes)
        assert_eq!(heard.load(Ordering::SeqCst), 1);
        microphone.update(mics(&[HEADSET, WEBCAM])); // (the same, listed the other way round: nothing to say)
        assert_eq!(heard.load(Ordering::SeqCst), 1);
        microphone.update(mics(&[HEADSET])); // (the webcam unplugged: still the headset, but fewer connected)
        assert_eq!(heard.load(Ordering::SeqCst), 2);

        microphone.unlisten(listening);
        microphone.update(mics(&[WEBCAM]));
        assert_eq!(heard.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn checking_again_finds_what_is_connected_now() {
        let (microphone, _, there) = microphone(&[HEADSET, WEBCAM], &[WEBCAM]);

        *there.lock().unwrap() = mics(&[WEBCAM, HEADSET]);
        microphone.refresh();

        assert_eq!(microphone.current().as_deref(), Some(HEADSET.0));
        assert_eq!(microphone.connected(), mics(&[WEBCAM, HEADSET]));
    }
}
