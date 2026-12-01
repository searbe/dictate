//! Hearing and playing, through PipeWire's own programs: what pw-record is told so it records the microphone or
//! the speakers, the echo canceller that takes the speakers out of the microphone, moving a running recording
//! to another microphone, a dictation recorded straight to a WAV file, playing one with pw-play; and whether
//! Dictate runs at startup.
//!
//! A call's recordings are made by record.rs (which runs pw-record, saves Ogg Opus and keeps to the clock):
//! Capture gives it the program to run, and is what's moved when the microphone changes.
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use crate::microphone::{Ran, Recording, Run, run};
use crate::models::RATE;

static RECORDINGS: AtomicU64 = AtomicU64::new(0);
static CANCELLERS: AtomicU64 = AtomicU64::new(0);

/// In the child: if Dictate exits or crashes, the recorder (or player) stops too. pw-record finishes its file
/// on SIGTERM. (It's the starting *thread* that counts: start these from a thread that lasts as long as Dictate.)
fn tied(command: &mut Command) -> &mut Command {
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        })
    }
}

/// Ask a program of ours to stop (so pw-record finishes its file), and wait until it has.
fn terminate(child: &mut Child) {
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    let _ = child.wait();
}

/// What pw-record is told (without where to write), and the name of the PipeWire node that reads the
/// microphone, if one does: the one to move when the microphone changes. speakers: whatever this computer is
/// playing, PipeWire's monitor of the default output (still heard while the output is muted). cancelled: the
/// echo canceller's node, if it's loaded. Else the microphone mic (its name from microphone::microphones;
/// None, the default one), read by a node named stream.
fn source(speakers: bool, cancelled: Option<&str>, mic: Option<&str>, stream: &str) -> (Vec<String>, Option<String>) {
    let (source, stream): (Vec<String>, Option<String>) = if speakers {
        (vec!["-P".into(), "{ stream.capture.sink=true }".into()], None)
    } else if let Some(name) = cancelled {
        (vec!["--target".into(), name.into()], Some(format!("{name}-capture")))
    } else {
        let mut source = vec!["-P".to_string(), format!("{{ node.name = {stream} }}")];
        source.extend(mic.iter().flat_map(|mic| ["--target".to_string(), mic.to_string()]));
        (source, Some(stream.to_string()))
    };
    let format = ["--rate".to_string(), RATE.to_string(), "--channels".into(), "1".into(), "--format".into(), "s16".into()];
    (["pw-record".to_string()].into_iter().chain(source).chain(format).collect(), stream)
}

/// What PipeWire's echo-cancel module is told: a microphone (mic, else the default one) with the speakers taken
/// out of it, as a node called name.
fn canceller_arguments(name: &str, mic: Option<&str>) -> String {
    let target = mic.map(|mic| format!("target.object = \"{mic}\" ")).unwrap_or_default();
    format!(
        "{{ library.name = aec/libspa-aec-webrtc monitor.mode = true audio.rate = {RATE} audio.channels = 1 \
         source.props = {{ node.name = \"{name}\" node.description = \"Dictate: microphone without the speakers\" \
         node.passive = true }} capture.props = {{ node.name = \"{name}-capture\" {target}}} }}"
    )
}

/// PipeWire's echo canceller, loaded: a microphone with the speakers taken out of it, as the node called name.
/// Unloaded when this is dropped.
pub struct Canceller {
    loader: Child,
    pub name: String,
}

impl Canceller {
    /// A microphone (mic, else the default one) with the speakers taken out of it, or None if PipeWire can't:
    /// its WebRTC echo canceller, comparing it with what the default output plays. Without it, the microphone
    /// hears the speakers too (unless it's headphones), as if you'd said it. Loaded by a pw-cli that keeps it
    /// loaded until it's stopped (or Dictate is), so nothing is left behind.
    pub fn load(mic: Option<&str>) -> Option<Self> {
        let name = format!("dictate-echo-cancel-{}-{}", std::process::id(), CANCELLERS.fetch_add(1, Ordering::Relaxed));
        let mut command = Command::new("pw-cli");
        command.args(["-m", "load-module", "libpipewire-module-echo-cancel", &canceller_arguments(&name, mic)]);
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let mut canceller = Self { loader: tied(&mut command).spawn().ok()?, name };
        for _ in 0..30 {
            // it's there within a few tenths of a second
            if !matches!(canceller.loader.try_wait(), Ok(None)) {
                return None;
            }
            if run(&["pw-cli", "info", &canceller.name]).is_some_and(|info| info.out.contains("id:")) {
                return Some(canceller);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        None // (dropped: its pw-cli is stopped)
    }
}

impl Drop for Canceller {
    fn drop(&mut self) {
        terminate(&mut self.loader); // which unloads the echo canceller
    }
}

/// What to record, and how: the command that records it, and, for the microphone, the means of moving the
/// recording to another microphone while it runs.
pub struct Capture {
    command: Vec<String>,                  // pw-record and what it's told, without where to write
    stream: Option<String>,                // the PipeWire node that reads the microphone
    canceller: Mutex<Option<Canceller>>,
    on_move: Box<dyn Fn() + Send + Sync>,
    run: Box<Run>,
}

impl Capture {
    fn of(speakers: bool, canceller: Option<Canceller>, mic: Option<&str>) -> Self {
        let stream = format!("dictate-recording-{}-{}", std::process::id(), RECORDINGS.fetch_add(1, Ordering::Relaxed));
        let (command, stream) = source(speakers, canceller.as_ref().map(|canceller| canceller.name.as_str()), mic, &stream);
        Self { command, stream, canceller: Mutex::new(canceller), on_move: Box::new(|| {}), run: Box::new(run) }
    }

    /// Whatever this computer is playing: PipeWire's monitor of the default output (still heard while the
    /// output is muted).
    pub fn speakers() -> Self {
        Self::of(true, None, None)
    }

    /// The microphone (mic: its name from microphone::microphones; None, the default one). echo_cancel: with
    /// what the speakers are playing taken out of it (see Canceller), where PipeWire can (slow: a few tenths of
    /// a second).
    pub fn microphone(mic: Option<&str>, echo_cancel: bool) -> Self {
        Self::of(false, if echo_cancel { Canceller::load(mic) } else { None }, mic)
    }

    /// on_move() whenever the recording has been moved to another microphone, on the thread that moved it.
    pub fn on_move(mut self, on_move: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_move = Box::new(on_move);
        self
    }

    /// The program record.rs runs (record::Settings' program): it writes the samples to its output.
    pub fn program(&self) -> Vec<String> {
        self.command.iter().cloned().chain(["--raw".to_string(), "-".to_string()]).collect()
    }

    /// The program that records into a WAV file at path.
    pub fn into_file(&self, path: &Path) -> Vec<String> {
        self.command.iter().cloned().chain([path.to_string_lossy().into_owned()]).collect()
    }

    /// The PipeWire node that reads the microphone (pw-record's, or the echo canceller's): None for the speakers.
    pub fn stream(&self) -> Option<&str> {
        self.stream.as_deref()
    }

    /// Record mic from now on (slow: not on the app's main thread): PipeWire moves the stream that reads the
    /// microphone to it, as it's recorded, as moving it in a volume control would. Returns whether it did.
    pub fn move_to(&self, mic: &str) -> bool {
        let Some(stream) = &self.stream else { return false };
        for _ in 0..10 {
            // (just started, it may not be listed yet)
            let Some(Ran { out, .. }) = (self.run)(&["pactl", "-f", "json", "list", "source-outputs"]) else { return false };
            let Ok(Value::Array(found)) = serde_json::from_str(&out) else { return false };
            let ours = |output: &&Value| output["properties"]["node.name"].as_str() == Some(stream);
            if let Some(index) = found.iter().find(ours).map(|output| output["index"].to_string()) {
                let moved = (self.run)(&["pactl", "move-source-output", &index, mic]).is_some_and(|ran| ran.ok);
                crate::log!("recording: moved to {mic}{}", if moved { "" } else { " (couldn't)" });
                if moved {
                    (self.on_move)();
                }
                return moved;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }

    /// The recording has stopped: unload the echo canceller, if it was loaded.
    pub fn close(&self) {
        self.canceller.lock().unwrap().take();
    }
}

impl Recording for Capture {
    fn move_to(&self, mic: &str) -> bool {
        Capture::move_to(self, mic)
    }
}

/// A dictation being recorded straight into a WAV file, by pw-record.
pub struct Dictation {
    capture: Arc<Capture>,
    recorder: Mutex<Option<Child>>,
}

impl Dictation {
    /// Start recording capture into a WAV file at path. Call it on a thread that lasts as long as Dictate: the
    /// recorder is told to stop when the thread that started it ends, so it never outlives Dictate.
    pub fn start(path: &Path, capture: Capture) -> io::Result<Self> {
        let program = capture.into_file(path);
        let recorder = tied(Command::new(&program[0]).args(&program[1..]).stdin(Stdio::null())).spawn()?;
        Ok(Self { capture: Arc::new(capture), recorder: Mutex::new(Some(recorder)) })
    }

    /// What's recorded: to follow (microphone::Microphone::follow), so it's moved if the microphone changes.
    pub fn capture(&self) -> Arc<Capture> {
        self.capture.clone()
    }

    /// Stop recording, and wait until the file is whole.
    pub fn stop(&self) {
        if let Some(mut recorder) = self.recorder.lock().unwrap().take() {
            terminate(&mut recorder);
        }
        self.capture.close();
    }
}

impl Drop for Dictation {
    fn drop(&mut self) {
        self.stop();
    }
}

type Slot = Arc<Mutex<Option<Child>>>; // a pw-play, until it has ended

struct Playing {
    turns: u64,            // how many recordings have been played
    current: Option<u64>,  // which of them is playing
    player: Slot,
}

/// Plays one WAV recording at a time, with pw-play. on_playing(true / false) when something starts playing
/// and when nothing is any more.
pub struct Player {
    program: String,
    on_playing: Arc<dyn Fn(bool) + Send + Sync>,
    playing: Arc<Mutex<Playing>>,
}

impl Player {
    pub fn new(on_playing: impl Fn(bool) + Send + Sync + 'static) -> Self {
        Self::with("pw-play", on_playing)
    }

    /// One that plays with program instead of pw-play (the tests' stand-in).
    pub fn with(program: &str, on_playing: impl Fn(bool) + Send + Sync + 'static) -> Self {
        let playing = Playing { turns: 0, current: None, player: Slot::default() };
        Self { program: program.to_string(), on_playing: Arc::new(on_playing), playing: Arc::new(Mutex::new(playing)) }
    }

    /// Play the recording at path, instead of any that's playing. on_done() runs when playback ends, whether
    /// it finished or was stopped, on a thread of its own. Call it on a thread that lasts as long as Dictate
    /// (see Dictation::start). An error: it couldn't be played at all, and on_done isn't called.
    pub fn play(&self, path: &Path, on_done: impl FnOnce() + Send + 'static) -> io::Result<()> {
        self.stop();
        let turn = {
            let mut playing = self.playing.lock().unwrap();
            playing.turns += 1;
            playing.current = Some(playing.turns);
            playing.turns
        };
        (self.on_playing)(true);
        let (playing, on_playing) = (self.playing.clone(), self.on_playing.clone());
        let ended = move || {
            let was_current = {
                let mut playing = playing.lock().unwrap();
                let was_current = playing.current == Some(turn); // not replaced by another recording meanwhile
                if was_current {
                    playing.current = None;
                }
                was_current
            };
            if was_current {
                on_playing(false);
            }
        };
        let mut command = Command::new(&self.program);
        command.arg(path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let player = match tied(&mut command).spawn() {
            Ok(player) => player,
            Err(err) => {
                ended();
                return Err(err);
            }
        };
        let pid = player.id();
        let slot: Slot = Arc::new(Mutex::new(Some(player)));
        self.playing.lock().unwrap().player = slot.clone();
        std::thread::spawn(move || {
            // Wait for it to end without yet forgetting it: until it's forgotten here, with the slot held, its
            // process id is still its own, so stop() can't signal some other program that was given the number.
            let mut ended_how: libc::siginfo_t = unsafe { std::mem::zeroed() };
            while unsafe { libc::waitid(libc::P_PID, pid, &mut ended_how, libc::WEXITED | libc::WNOWAIT) } != 0
                && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
            {}
            if let Some(mut player) = slot.lock().unwrap().take() {
                let _ = player.wait();
            }
            ended();
            on_done();
        });
        Ok(())
    }

    /// Stop what's playing, if anything is (its on_done follows).
    pub fn stop(&self) {
        let slot = self.playing.lock().unwrap().player.clone();
        if let Some(player) = slot.lock().unwrap().as_ref() {
            unsafe { libc::kill(player.id() as libc::pid_t, libc::SIGTERM) };
        }
    }
}

// --- run at startup: KDE/XDG autostart entry ---

/// The login entry that starts Dictate: ~/.config/autostart/dictate.desktop.
pub fn autostart_file() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config/autostart/dictate.desktop")
}

/// What the login entry says: start program, which is Dictate, shown with icon.
pub fn autostart_entry(program: &Path, icon: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Dictate\nExec=\"{}\"\nIcon={}\nStartupWMClass=dictate\n",
        program.display(),
        icon.display()
    )
}

/// Add the login entry at file (on), or remove it.
pub fn set_autostart_at(file: &Path, on: bool, program: &Path, icon: &Path) -> io::Result<()> {
    if on {
        if let Some(folder) = file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        crate::store::write_text(file, &autostart_entry(program, icon))
    } else {
        match std::fs::remove_file(file) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        }
    }
}

pub fn autostart_enabled() -> bool {
    autostart_file().exists()
}

/// Start this program at login (on), or don't.
pub fn set_autostart(on: bool) -> io::Result<()> {
    set_autostart_at(&autostart_file(), on, &std::env::current_exe()?, &crate::notify::icon())
}

#[cfg(test)]
mod tests {
    //! With stand-ins for PipeWire's programs: nothing here records, plays or moves anything real.
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Instant;

    fn words(command: &str) -> Vec<String> {
        command.split(' ').map(str::to_string).collect()
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dictate-capture-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn eventually(what: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !what() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        what()
    }

    /// A capture of the microphone, read by the node called stream, with run standing in for pactl.
    fn reading(stream: Option<&str>, run: impl Fn(&[&str]) -> Option<Ran> + Send + Sync + 'static) -> Capture {
        let stream = stream.map(str::to_string);
        Capture { command: Vec::new(), stream, canceller: Mutex::new(None), on_move: Box::new(|| {}), run: Box::new(run) }
    }

    #[test]
    fn the_default_microphone_is_recorded_by_a_node_of_our_own() {
        let (command, stream) = source(false, None, None, "dictate-recording-7-0");

        let expected = ["pw-record", "-P", "{ node.name = dictate-recording-7-0 }", "--rate", "16000", "--channels", "1", "--format", "s16"];
        assert_eq!(command, expected);
        assert_eq!(stream.as_deref(), Some("dictate-recording-7-0")); // (the one to move, if the microphone changes)
    }

    #[test]
    fn a_chosen_microphone_is_the_recordings_target() {
        let (command, stream) = source(false, None, Some("alsa_input.usb-Corsair_HS70"), "dictate-recording-7-1");

        assert_eq!(command[1..5], ["-P", "{ node.name = dictate-recording-7-1 }", "--target", "alsa_input.usb-Corsair_HS70"]);
        assert_eq!(command[5..], words("--rate 16000 --channels 1 --format s16"));
        assert_eq!(stream.as_deref(), Some("dictate-recording-7-1"));
    }

    #[test]
    fn the_speakers_are_recorded_from_the_default_outputs_monitor() {
        let (command, stream) = source(true, Some("dictate-echo-cancel-7-0"), Some("a-microphone"), "unused");

        assert_eq!(command[..3], ["pw-record", "-P", "{ stream.capture.sink=true }"]);
        assert_eq!(command[3..], words("--rate 16000 --channels 1 --format s16"));
        assert_eq!(stream, None); // (nothing to move: it isn't a microphone's)
    }

    #[test]
    fn with_the_echo_canceller_its_node_is_recorded_and_its_capture_is_what_moves() {
        let (command, stream) = source(false, Some("dictate-echo-cancel-7-0"), Some("a-microphone"), "unused");

        assert_eq!(command, words("pw-record --target dictate-echo-cancel-7-0 --rate 16000 --channels 1 --format s16"));
        assert_eq!(stream.as_deref(), Some("dictate-echo-cancel-7-0-capture"));
    }

    #[test]
    fn a_call_gets_raw_samples_and_a_dictation_a_wav_file() {
        let capture = Capture::microphone(Some("a-microphone"), false);

        assert_eq!(capture.program()[..2], ["pw-record", "-P"]);
        assert_eq!(capture.program()[capture.program().len() - 2..], ["--raw", "-"]);
        assert_eq!(capture.into_file(Path::new("/tmp/d.wav")).last().unwrap(), "/tmp/d.wav");
        let another = Capture::microphone(None, false);
        assert!(capture.stream().unwrap().starts_with(&format!("dictate-recording-{}-", std::process::id())));
        assert_ne!(capture.stream(), another.stream()); // (each recording's node has a name of its own)
        assert_eq!(Capture::speakers().stream(), None);
    }

    #[test]
    fn the_echo_canceller_is_asked_for_the_chosen_microphone_without_the_speakers() {
        let asked = canceller_arguments("dictate-echo-cancel-7-0", Some("alsa_input.usb-Corsair_HS70"));
        assert_eq!(
            asked,
            "{ library.name = aec/libspa-aec-webrtc monitor.mode = true audio.rate = 16000 audio.channels = 1 \
             source.props = { node.name = \"dictate-echo-cancel-7-0\" \
             node.description = \"Dictate: microphone without the speakers\" node.passive = true } \
             capture.props = { node.name = \"dictate-echo-cancel-7-0-capture\" \
             target.object = \"alsa_input.usb-Corsair_HS70\" } }"
        );
        let default = canceller_arguments("dictate-echo-cancel-7-1", None);
        assert!(default.ends_with("capture.props = { node.name = \"dictate-echo-cancel-7-1-capture\" } }"));
    }

    const OUTPUTS: &str = r#"[{"index": 12, "properties": {"node.name": "someone-elses"}},
                              {"index": 57, "properties": {"node.name": "dictate-recording-7-0"}}]"#;

    #[test]
    fn a_recording_is_moved_by_moving_its_stream_once_it_is_listed() {
        let ran = Arc::new(Mutex::new(Vec::new()));
        let running = ran.clone();
        let pactl = move |command: &[&str]| {
            let mut ran = running.lock().unwrap();
            ran.push(command.join(" "));
            let listed = if ran.len() < 3 { "[]" } else { OUTPUTS }; // (just started, it isn't listed yet)
            Some(Ran { ok: true, out: if command[1] == "-f" { listed.to_string() } else { String::new() } })
        };
        let (moved, moves) = channel();
        let capture = reading(Some("dictate-recording-7-0"), pactl).on_move(move || moved.send(()).unwrap());

        assert!(capture.move_to("alsa_input.usb-Corsair_HS70"));

        let ran = ran.lock().unwrap();
        assert_eq!(ran[..3], ["pactl -f json list source-outputs"; 3]);
        assert_eq!(ran[3..], ["pactl move-source-output 57 alsa_input.usb-Corsair_HS70"]);
        assert!(moves.try_recv().is_ok()); // (whoever listens to it is told: its speech detector starts anew)
    }

    #[test]
    fn a_recording_that_could_not_be_moved_says_so() {
        let refused = |command: &[&str]| Some(Ran { ok: command[1] == "-f", out: OUTPUTS.to_string() });
        let (moved, moves) = channel();
        let capture = reading(Some("dictate-recording-7-0"), refused).on_move(move || moved.send(()).unwrap());
        assert!(!capture.move_to("a-microphone-that-has-gone"));
        assert!(moves.try_recv().is_err());

        assert!(!reading(Some("dictate-recording-7-0"), |_| None).move_to("a-microphone")); // (no pactl)
        let unlisted = reading(Some("dictate-recording-7-9"), |_| Some(Ran { ok: true, out: OUTPUTS.to_string() }));
        assert!(!unlisted.move_to("a-microphone")); // (it has stopped, or never started)
    }

    #[test]
    fn the_speakers_recording_is_never_moved() {
        let capture = reading(None, |command| panic!("not expected to run {command:?}"));
        assert!(!capture.move_to("a-microphone"));
    }

    /// A stand-in pw-record: says it has started, and, told to stop, that it was allowed to finish its file.
    const RECORDER: &str = "trap 'kill $!; echo whole > \"$0\"; exit 0' TERM; echo recording > \"$0\"; sleep 30 & wait";

    #[test]
    fn a_dictation_is_recorded_until_it_is_stopped_and_its_file_is_finished() {
        let wav = folder("dictation").join("d.wav");
        let mut capture = reading(Some("dictate-recording-7-0"), |_| None);
        capture.command = vec!["sh".into(), "-c".into(), RECORDER.into()];
        let read = || std::fs::read_to_string(&wav).unwrap_or_default();

        let dictation = Dictation::start(&wav, capture).unwrap();
        assert!(eventually(|| read() == "recording\n"));
        assert_eq!(dictation.capture().stream(), Some("dictate-recording-7-0"));

        dictation.stop();
        assert_eq!(read(), "whole\n"); // (asked to stop, not killed, and waited for)
        dictation.stop(); // (again: nothing to do)
        std::fs::remove_dir_all(wav.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_dictation_that_cannot_be_recorded_says_so() {
        let mut capture = reading(None, |_| None);
        capture.command = vec!["dictate-no-such-recorder".into()];
        assert!(Dictation::start(Path::new("/tmp/never.wav"), capture).is_err());
    }

    /// A player whose pw-play is `sleep` (so a recording's "path" is how many seconds it lasts), and what it
    /// said of whether anything's playing.
    fn player() -> (Player, Arc<Mutex<Vec<bool>>>) {
        let said = Arc::new(Mutex::new(Vec::new()));
        let saying = said.clone();
        (Player::with("sleep", move |playing| saying.lock().unwrap().push(playing)), said)
    }

    #[test]
    fn a_recording_plays_to_its_end() {
        let (player, said) = player();
        let (done, ended) = channel();

        player.play(Path::new("0.05"), move || done.send(()).unwrap()).unwrap();

        assert!(ended.recv_timeout(Duration::from_secs(5)).is_ok());
        assert_eq!(*said.lock().unwrap(), [true, false]);
        player.stop(); // (nothing's playing: nothing to stop)
    }

    #[test]
    fn a_recording_that_is_stopped_ends_at_once() {
        let (player, said) = player();
        let (done, ended) = channel();
        player.play(Path::new("30"), move || done.send(()).unwrap()).unwrap();

        player.stop();

        assert!(ended.recv_timeout(Duration::from_secs(5)).is_ok());
        assert_eq!(*said.lock().unwrap(), [true, false]);
    }

    #[test]
    fn playing_another_recording_stops_the_one_playing() {
        let (player, said) = player();
        let (done, ended) = channel();
        let (first, second) = (done.clone(), done);
        player.play(Path::new("30"), move || first.send("first").unwrap()).unwrap();

        player.play(Path::new("0.3"), move || second.send("second").unwrap()).unwrap();

        assert_eq!(ended.recv_timeout(Duration::from_secs(5)), Ok("first"));
        assert_eq!(ended.recv_timeout(Duration::from_secs(5)), Ok("second"));
        let said = said.lock().unwrap();
        assert_eq!((said.first(), said.last()), (Some(&true), Some(&false)));
        assert_eq!(said.iter().filter(|playing| !**playing).count(), 1); // (the first ending didn't say nothing's playing)
    }

    #[test]
    fn a_recording_that_cannot_be_played_says_so() {
        let said = Arc::new(Mutex::new(Vec::new()));
        let saying = said.clone();
        let player = Player::with("dictate-no-such-player", move |playing| saying.lock().unwrap().push(playing));

        assert!(player.play(Path::new("a.wav"), || panic!("it never played")).is_err());
        assert_eq!(*said.lock().unwrap(), [true, false]);
    }

    #[test]
    fn run_at_startup_adds_a_login_entry_that_starts_dictate_and_removes_it_again() {
        let home = folder("autostart");
        let entry = home.join(".config/autostart/dictate.desktop");
        let (program, icon) = (Path::new("/opt/dictate/target/release/dictate"), Path::new("/opt/dictate/dictate/icon.png"));

        set_autostart_at(&entry, true, program, icon).unwrap();

        let text = std::fs::read_to_string(&entry).unwrap();
        let line = |start: &str| text.lines().find_map(|line| line.strip_prefix(start)).unwrap().to_string();
        assert_eq!(line("Exec="), "\"/opt/dictate/target/release/dictate\"");
        assert_eq!(line("Icon="), "/opt/dictate/dictate/icon.png"); // Dictate's own icon
        assert_eq!(line("StartupWMClass="), "dictate"); // (its windows' class: for the desktop's icon and name)
        assert!(text.starts_with("[Desktop Entry]\nType=Application\nName=Dictate\n"));

        set_autostart_at(&entry, false, program, icon).unwrap();
        assert!(!entry.exists());
        set_autostart_at(&entry, false, program, icon).unwrap(); // (again: nothing to remove)
        std::fs::remove_dir_all(home).unwrap();
    }
}
