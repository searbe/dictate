//! The tests' side of the app: with DICTATE_TEST set, the real app runs with stand-ins for the hardware (the
//! microphone, the speakers, the keyboard, the player, desktop notifications), takes the tests' commands as JSON
//! lines on its input, and says what happens as lines starting "EVENT " on its output (tests/harness/client.py
//! is the other side). Everything in between is the real app, so the tests describe what a user sees.
//!
//! The language model's server is the test's too ($DICTATE_TEST_LLAMA: tests/harness/fake_llama.py). With
//! $DICTATE_TEST_SPEECH or $DICTATE_TEST_SPEAKERS (a WAV file), that's what the microphone or the speakers
//! "hear", through the real speech models.
pub mod widgets;

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use dictate_core::call::Call;
use dictate_core::llm::{self, Model, Wrong};
use dictate_core::models::Models;
use dictate_core::{hotkey, live, microphone, pace, paths, playback, record, refinements, session, waiting};
use gtk::prelude::*;
use gtk::{gdk, glib};
use serde_json::{Value, json};

use crate::app::{self, App};
use crate::menu;
use crate::ports::{self, Card, Hearing, Keyboard, Keys, Notes, Ports, Recording, Speech};

/// Say what happened, for the test to read.
pub fn event(kind: &str, mut fields: Value) {
    fields["type"] = json!(kind);
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "EVENT {fields}");
    let _ = out.flush();
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// The hardware, as the test says it is.
#[derive(Default)]
struct World {
    saying: Mutex<Option<String>>,                 // what the user will say during the next recording
    said: Mutex<HashMap<PathBuf, String>>,         // recording: what was said during it
    sources: Mutex<HashMap<&'static str, Heard>>,  // "mic" or "speakers": the call's recording of it
    microphones: Mutex<Vec<microphone::Mic>>,      // the microphones connected, the default one first
    gpu: Mutex<String>,                            // the graphics card: "free", "busy" or "none"
    notes: Mutex<Vec<Box<dyn FnOnce(&str) + Send>>>, // each desktop notification's buttons, newest last
    priority: Mutex<Vec<bool>>,                    // Dictate's share of the processor asked for: raised or not, in turn
}

/// A call's recording of one source, as far as the test reaches into it.
struct Heard {
    events: Arc<dyn Fn(record::Event) + Send + Sync>,
    hushed: Arc<AtomicBool>,
}

fn wav(path: &str) -> Vec<u8> {
    // (a 16 kHz 16-bit mono WAV, as the tests make them: the samples follow its 44-byte header)
    std::fs::read(path).map(|bytes| bytes.get(44..).unwrap_or_default().to_vec()).unwrap_or_default()
}

// --- the microphone and the speech model ---
struct TestSpeech {
    world: Arc<World>,
    real: Arc<dyn Speech>,
}

struct TestRecording(Arc<dyn microphone::Recording>);

impl Recording for TestRecording {
    fn stop(&self) {
        event("recording_stopped", json!({}));
    }

    fn moving(&self) -> Option<Arc<dyn microphone::Recording>> {
        Some(self.0.clone()) // (the same one each time: it's followed, and later no longer, by which it is)
    }
}

/// A recording of the microphone, moved when the microphone changes.
struct Moved {
    ear: Option<live::Ear>,
}

impl microphone::Recording for Moved {
    fn move_to(&self, mic: &str) -> bool {
        event("recording_moved", json!({"mic": mic, "speakers": false}));
        if let Some(ear) = &self.ear {
            ear.anew();
        }
        event("listening_anew", json!({"source": "mic"}));
        true
    }
}

struct TestHearing {
    world: Arc<World>,
    path: PathBuf,
}

impl Hearing for TestHearing {
    fn finish(&self) -> String {
        self.world.said.lock().unwrap().get(&self.path).cloned().unwrap_or_default()
    }
}

impl Speech for TestSpeech {
    fn load(&self) {}

    fn record(&self, path: &Path, _mic: Option<&str>) -> io::Result<Arc<dyn Recording>> {
        // a real recording, as the microphone would leave: silence, or the speech
        let audio = env("DICTATE_TEST_SPEECH").map_or_else(|| vec![0u8; 3200], |file| wav(&file));
        let samples: Vec<f32> = audio.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect();
        dictate_core::audio::write_wav(path, &samples, 16000)?;
        let saying = self.world.saying.lock().unwrap().take();
        if let Some(saying) = saying {
            self.world.said.lock().unwrap().insert(path.into(), saying);
        }
        Ok(Arc::new(TestRecording(Arc::new(Moved { ear: None }))))
    }

    fn hear(&self, path: &Path) -> Arc<dyn Hearing> {
        if env("DICTATE_TEST_SPEECH").is_some() || env("DICTATE_TEST_SPEAKERS").is_some() {
            return self.real.hear(path);
        }
        Arc::new(TestHearing { world: self.world.clone(), path: path.into() })
    }

    fn sources(&self) -> Arc<dyn session::Sources> {
        Arc::new(TestSources { world: self.world.clone() })
    }
}

struct TestSources {
    world: Arc<World>,
}

struct TestSource {
    hushed: Arc<AtomicBool>,
    ear: Option<live::Ear>,
    moved: Option<Arc<dyn microphone::Recording>>, // the microphone's: what's moved when the microphone changes
}

impl session::Source for TestSource {
    fn hush(&self, on: bool) {
        self.hushed.store(on, Ordering::Relaxed);
    }

    fn stop(&self) {
        event("recording_stopped", json!({}));
        if let Some(ear) = &self.ear {
            ear.finish();
        }
    }

    fn moving(&self) -> Option<Arc<dyn microphone::Recording>> {
        self.moved.clone()
    }
}

impl session::Sources for TestSources {
    fn open(
        &self, who: &'static str, path: &Path, mic: Option<&str>, call: &Arc<Call>,
        events: Box<dyn Fn(record::Event) + Send>,
    ) -> io::Result<Arc<dyn session::Source>> {
        let speakers = who == "them";
        let hushed = Arc::new(AtomicBool::new(false));
        let events = Mutex::new(events);
        let heard = Heard { events: Arc::new(move |event| (events.lock().unwrap())(event)), hushed: hushed.clone() };
        self.world.sources.lock().unwrap().insert(if speakers { "speakers" } else { "mic" }, heard);
        std::fs::write(path, b"recording")?;
        // with real speech: what the microphone or the speakers give goes through the real models
        let real = env(if speakers { "DICTATE_TEST_SPEAKERS" } else { "DICTATE_TEST_SPEECH" });
        let listening = env("DICTATE_TEST_SPEAKERS").is_some() || env("DICTATE_TEST_SPEECH").is_some();
        let ear = listening.then(|| {
            let (heard_by, models) = (call.clone(), ports::models());
            let ear = live::Ear::start(
                move || models(),
                live::Settings {
                    id: 0,
                    sink: Box::new(move |heard| heard_by.hear(who, heard)),
                    whole: false,
                    path: None,
                    pause: Some(session::PAUSE),
                    text: true,
                    preview: Some(session::PREVIEW),
                    piece: 0,
                },
            );
            let audio = real.map_or_else(|| vec![0u8; 3200], |file| wav(&file));
            if speakers {
                call.played(&audio); // (what the speakers play: before it's heard, as it's all given at once)
            }
            ear.push(audio);
            ear
        });
        event("recording", json!({"path": path, "speakers": speakers, "echo_cancel": !speakers, "mic": mic}));
        let moved = (!speakers).then(|| Arc::new(Moved { ear: ear.clone() }) as Arc<dyn microphone::Recording>);
        Ok(Arc::new(TestSource { hushed, ear, moved }))
    }

    fn models(&self) -> Arc<dyn Fn() -> Arc<Models> + Send + Sync> {
        ports::models()
    }

    fn voices(&self) -> bool {
        env("DICTATE_TEST_NO_VOICES").is_none()
    }

    fn segmenter(&self) -> bool {
        self.voices() && paths::models().join("segmentation.onnx").exists()
    }
}

/// The same voiceprint for the same voice, unrelated ones for different voices.
fn voiceprint(name: &str) -> Vec<f64> {
    let mut seed = name.bytes().fold(0xcbf29ce484222325u64, |hash, byte| (hash ^ byte as u64).wrapping_mul(0x100000001b3));
    let mut uniform = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let print: Vec<f64> = (0..192).map(|_| (-2.0 * uniform().max(1e-12).ln()).sqrt() * (2.0 * std::f64::consts::PI * uniform()).cos()).collect();
    let length = print.iter().map(|x| x * x).sum::<f64>().sqrt();
    print.iter().map(|x| x / length).collect()
}

// --- the keyboard ---
struct TestKeyboard;

impl Keyboard for TestKeyboard {
    fn paste(&self, terminal: bool) {
        app::on_main(move |_| {
            let Some(display) = gdk::Display::default() else { return };
            display.clipboard().read_text_async(None::<&gtk::gio::Cancellable>, move |text| {
                let text = text.ok().flatten().map(String::from);
                event("pasted", json!({"terminal": terminal, "text": text}));
            });
        });
    }

    fn type_text(&self, text: &str) {
        event("typed", json!({"text": text}));
    }
}

/// The real Ctrl+Win state machine (hotkey::Chord), fed by the test instead of a keyboard.
struct TestKeys(Mutex<hotkey::Chord>);

impl Keys for TestKeys {
    fn refuse(&self) {
        self.0.lock().unwrap().refuse();
    }

    fn undecided(&self) -> bool {
        self.0.lock().unwrap().undecided(Instant::now())
    }

    fn went_again(&self) {
        self.0.lock().unwrap().went_again();
    }

    fn pressed_at(&self) -> Option<SystemTime> {
        self.0.lock().unwrap().pressed_at()
    }
}

fn key(name: &str) -> (u16, Option<hotkey::Kind>) {
    let ident = name.bytes().fold(7u16, |hash, byte| hash.wrapping_mul(31).wrapping_add(byte as u16));
    let kind = match name {
        "ctrl" => Some(hotkey::Kind::Ctrl),
        "meta" => Some(hotkey::Kind::Meta),
        "alt" => Some(hotkey::Kind::Alt),
        "space" => Some(hotkey::Kind::Space),
        letter if letter.len() == 1 && letter.chars().all(|c| c.is_ascii_alphabetic()) => {
            Some(hotkey::Kind::Letter(letter.chars().next().unwrap().to_ascii_lowercase()))
        }
        _ => None, // (any other key: e.g. "right")
    };
    (ident, kind)
}

// --- the desktop ---
struct TestNotes(Arc<World>);

impl Notes for TestNotes {
    fn notify(&self, title: &str, body: &str, actions: &[(&str, &str)], on_action: Box<dyn FnOnce(&str) + Send>, image: Option<&Path>) {
        self.0.notes.lock().unwrap().push(on_action);
        let labels: Vec<&str> = actions.iter().map(|(_, label)| *label).collect();
        event("notified", json!({"title": title, "body": body, "actions": labels, "image": image.is_some()}));
    }
}

#[derive(Default)]
struct TestPlayer {
    ended: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl playback::Player for TestPlayer {
    fn play(&self, path: &Path, ended: Box<dyn FnOnce() + Send>) {
        self.stop();
        *self.ended.lock().unwrap() = Some(ended);
        playing(true);
        event("playing", json!({"path": path}));
    }

    fn stop(&self) {
        let ended = self.ended.lock().unwrap().take();
        if let Some(ended) = ended {
            std::thread::spawn(ended); // (not from inside this call)
            playing(false);
            event("stopped", json!({}));
        }
    }
}

/// A recording is being played back, or no longer: a call being transcribed isn't given it as what "they" said.
fn playing(on: bool) {
    app::on_main(move |app| drop(app.session().map(|session| session.mute("them", on))));
}

/// The graphics card as the test says it is, and the test's language model on it.
struct TestCard {
    world: Arc<World>,
    server: Arc<llm::Server>,
    setup: llm::Setup,
}

impl TestCard {
    fn state(&self) -> String {
        self.world.gpu.lock().unwrap().clone()
    }

    fn where_to(&self) -> &'static str {
        if self.state() == "free" { "gpu" } else { "cpu" }
    }
}

impl waiting::Gpu for TestCard {
    fn ok(&self) -> bool {
        self.state() == "free"
    }

    fn present(&self) -> bool {
        self.state() != "none"
    }

    fn mode(&self) -> Option<String> {
        self.server.mode()
    }

    fn keep(&self, on: bool) {
        self.server.keep(on);
    }

    fn to_gpu(&self) {
        if self.ok() {
            self.server.to_gpu(&self.setup);
        }
    }

    fn warm(&self) {
        self.server.warm(&self.setup, self.where_to(), false);
    }
}

impl Card for TestCard {
    fn hold(&self) {
        self.server.warm(&self.setup, self.where_to(), true);
    }

    fn release(&self) {
        self.server.release();
    }

    fn loaded(&self) -> bool {
        self.server.loaded()
    }

    fn as_gpu(self: Arc<Self>) -> Arc<dyn waiting::Gpu> {
        self
    }
}

struct TestModel(Arc<TestCard>);

impl Model for TestModel {
    fn chat(&self, system: &str, user: &str, max_tokens: u64, temperature: f64, schema: Option<&Value>, timeout: Duration, hold: bool) -> Result<String, Wrong> {
        self.0.server.chat(&self.0.setup, self.0.where_to(), system, user, max_tokens, temperature, schema, timeout, hold)
    }

    fn fits(&self, system: &str, user: &str, max_tokens: u64) -> Result<bool, Wrong> {
        self.0.server.fits(&self.0.setup, self.0.where_to(), system, user, max_tokens)
    }

    fn mode(&self) -> Option<String> {
        self.0.server.mode()
    }
}

// --- running ---
struct Test {
    app: Rc<App>,
    world: Arc<World>,
    keys: Arc<TestKeys>,
}

/// Run the app for the tests.
pub fn run(gtk: &gtk::Application) {
    let number = |name: &str| env(name).and_then(|value| value.parse::<f64>().ok());
    // topics and a summary as soon as anything is said; everything checked five times a second
    let mut pace = pace::Pace {
        topics_tick: 0.2,
        topics_every: 0.0,
        topics_most: 0.0,
        topics_free_for: 0.6,
        topics_merge: 0.5,
        summary_every: 0.5,
        summary_words: 1,
        microphone_poll: 0.2,
        ..Default::default()
    };
    if let Some(words) = number("DICTATE_TEST_SLICE") {
        // a long conversation, as far as slices go: this many words each
        (pace.summary_slice, pace.summary_whole) = (words as usize, words as usize);
    }
    pace::set(pace);
    if let Some(seconds) = number("DICTATE_TEST_TOAST") {
        crate::design::toast_seconds(seconds as u32); // how long a toast stays (and stays once the pointer's left it)
    }

    let world = Arc::new(World::default());
    *world.gpu.lock().unwrap() = env("DICTATE_TEST_GPU").unwrap_or_else(|| "free".into());
    let mut setup = ports::setup(&paths::root());
    setup.server = env("DICTATE_TEST_LLAMA").unwrap_or_default();
    setup.context = number("DICTATE_TEST_CONTEXT").map_or(setup.context, |n| n as u64);
    setup.idle = number("DICTATE_TEST_IDLE").unwrap_or(setup.idle);
    let card = Arc::new(TestCard { world: world.clone(), server: llm::Server::new(), setup });
    let real = ports::real(paths::root(), |_| {});
    let listed = world.clone();
    let ports = Ports {
        speech: Arc::new(TestSpeech { world: world.clone(), real: real.speech.clone() }),
        keyboard: Arc::new(TestKeyboard),
        notes: Arc::new(TestNotes(world.clone())),
        player: Arc::new(TestPlayer::default()),
        model: Arc::new(TestModel(card.clone())),
        gpu: card,
        microphones: Arc::new(move || listed.microphones.lock().unwrap().clone()),
        priority: { let asked = world.clone(); Arc::new(move |raised| asked.priority.lock().unwrap().push(raised)) },
    };
    let pace = app::Pace { quiet: number("DICTATE_TEST_QUIET").unwrap_or(app::Pace::default().quiet), quiet_check: 0.2 };
    unsafe { std::env::set_var("DICTATE_NO_LOAD", "1") };
    let app = App::start(gtk, paths::data(), ports, pace);
    *app.events.borrow_mut() = Some(Box::new(|kind, details| event(kind, details)));
    let data = app.data.clone();
    let letters: hotkey::Letters = Box::new(move |letter| refinements::letters(&data).contains(&letter.to_string()));
    let keys = Arc::new(TestKeys(Mutex::new(hotkey::Chord::new(true, Some(letters)))));
    app.set_keys(keys.clone());

    let test = Rc::new(Test { app, world, keys });
    TEST.with(|slot| *slot.borrow_mut() = Some(test));
    // the test's commands, a line each: run on the GTK thread, one at a time, in the order they came
    std::thread::spawn(|| {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let Ok(command) = serde_json::from_str::<Value>(&line) else { continue };
            glib::MainContext::default().invoke(move || {
                if let Some(test) = TEST.with(|slot| slot.borrow().clone()) {
                    test.run(command);
                }
            });
        }
        app::on_main(|app| app.quit("the test closed stdin"));
    });
    // Ready once the capsule has been drawn a few times: GTK 4 sets up its renderer with the first frames (a
    // second or so without a graphics card, as in the tests' desktop), and a key pressed meanwhile is let go
    // late: not the tap it was.
    let said = Rc::new(RefCell::new(false));
    let ready = move |said: &Rc<RefCell<bool>>| {
        if !said.replace(true) {
            event("ready", json!({"pid": std::process::id()}));
        }
    };
    let (drawn, frames, at_last) = (said.clone(), RefCell::new(0), ready.clone());
    TEST.with(|slot| {
        let Some(test) = slot.borrow().clone() else { return };
        test.app.capsule.win.add_tick_callback(move |_, _| {
            *frames.borrow_mut() += 1;
            if *frames.borrow() < 5 {
                return glib::ControlFlow::Continue;
            }
            ready(&drawn);
            glib::ControlFlow::Break
        });
    });
    glib::timeout_add_local_once(Duration::from_secs(5), move || at_last(&said)); // (if it's never drawn: hidden, say)
}

thread_local! {
    static TEST: RefCell<Option<Rc<Test>>> = const { RefCell::new(None) };
}

/// A command's answer: now, or (Later) once reply() is called.
enum Answer {
    Now(Result<Value, String>),
    Later,
}

impl Test {
    fn run(self: &Rc<Self>, mut command: Value) {
        let (id, name) = (command["id"].take(), command["cmd"].as_str().unwrap_or("").to_string());
        let reply = move |result: Result<Value, String>| {
            let mut done = match result {
                Ok(Value::Object(fields)) => Value::Object(fields),
                Ok(_) => json!({}),
                Err(why) => json!({"error": why}),
            };
            done["id"] = id.clone();
            event("done", done);
        };
        let began = Instant::now();
        let answer = self.command(&name, &command, Box::new(reply.clone()));
        if began.elapsed() > Duration::from_millis(100) {
            // (a command that holds the app up holds up the next one too: a gesture's taps come too far apart)
            dictate_core::log!("harness: {name} took {} ms", began.elapsed().as_millis());
        }
        match answer {
            // (a choice from the menu may be Quit: answered before the app's gone)
            Answer::Now(result) if name == "menu" => reply(result),
            Answer::Now(result) => {
                // (after what it set going has had a moment: a window it opens is there for the next command. Not
                // "when idle": while the capsule is drawn every frame, on a slow screen, it never is, and the answer
                // came seconds late: a gesture's taps then came too far apart)
                glib::timeout_add_local_once(Duration::from_millis(1), move || reply(result));
            }
            Answer::Later => {}
        }
    }

    fn command(self: &Rc<Self>, name: &str, args: &Value, reply: Box<dyn Fn(Result<Value, String>)>) -> Answer {
        let text = |key: &str| args[key].as_str().map(String::from);
        let title = text("window_title");
        let window = || widgets::window(title.as_deref());
        let app = &self.app;
        let done = Answer::Now(Ok(json!({})));
        macro_rules! or_fail {
            ($result:expr) => {
                match $result {
                    Ok(value) => value,
                    Err(why) => return Answer::Now(Err(why.to_string())),
                }
            };
        }
        match name {
            // --- what's said and heard ---
            "say" => {
                *self.world.saying.lock().unwrap() = text("text");
                done
            }
            "hear" | "hear_so_far" => {
                let Some(session) = app.session() else { return done }; // (nothing's listening: nothing's heard)
                let who = if text("source").as_deref() == Some("mic") { "me" } else { "them" };
                let (length, said) = (args["length"].as_f64().unwrap_or(1.0), text("text").unwrap_or_default());
                let end = session.now() - args["ago"].as_f64().unwrap_or(0.0);
                if name == "hear" {
                    // heard as a stretch of speech that has just ended (or, its times fallen behind the clock,
                    // as one that ended `ago` seconds ago)
                    let voice = text("voice").unwrap_or_else(|| "them".into());
                    session.call().say(who, end - length, end, &said, (who == "them" && session.voices).then(|| voiceprint(&voice)));
                } else {
                    session.call().previewing(who, end - length, Some(said)); // being said, and not paused yet
                }
                done
            }
            "sound" => {
                // a tenth of a second of sound (or, not loud, near silence) reaches the recorder: whether it's
                // saved as silence instead
                let sources = self.world.sources.lock().unwrap();
                let Some(heard) = sources.get(text("source").as_deref().unwrap_or("mic")) else { return Answer::Now(Err("no such recording".into())) };
                let hushed = heard.hushed.load(Ordering::Relaxed);
                if hushed && args["loud"].as_bool().unwrap_or(true) {
                    (heard.events)(record::Event::Sound);
                }
                Answer::Now(Ok(json!({"hushed": hushed})))
            }
            "lose" => {
                let sources = self.world.sources.lock().unwrap();
                if let Some(heard) = sources.get(text("source").as_deref().unwrap_or("mic")) {
                    (heard.events)(record::Event::Lost(args["seconds"].as_f64().unwrap_or(0.0)));
                }
                done
            }
            "recorder_gone" => {
                let events: Vec<_> = self.world.sources.lock().unwrap().values().map(|heard| heard.events.clone()).collect();
                for events in events {
                    events(record::Event::Gone);
                }
                done
            }
            "microphones" => {
                let connected = args["connected"].as_array().cloned().unwrap_or_default();
                *self.world.microphones.lock().unwrap() =
                    connected.iter().filter_map(|mic| Some((mic[0].as_str()?.to_string(), mic[1].as_str()?.to_string()))).collect();
                if args["noticed"].as_bool().unwrap_or(true) {
                    app.microphone.refresh();
                }
                done
            }
            "gpu" => {
                *self.world.gpu.lock().unwrap() = text("state").unwrap_or_default();
                done
            }
            "keys" => {
                let names = |key: &str| args[key].as_array().cloned().unwrap_or_default().into_iter().filter_map(|n| n.as_str().map(String::from)).collect::<Vec<_>>();
                for (pressed, down) in names("down").into_iter().map(|n| (n, true)).chain(names("up").into_iter().map(|n| (n, false))) {
                    let (ident, kind) = key(&pressed);
                    let happened = self.keys.0.lock().unwrap().key(ident, kind, down, Instant::now(), Some(SystemTime::now()));
                    for what in happened {
                        app.on_hotkey(what);
                    }
                }
                done
            }
            "notification" => {
                let clicked = self.world.notes.lock().unwrap().pop();
                match clicked {
                    Some(on_action) => on_action(&text("button").unwrap_or_default()),
                    None => return Answer::Now(Err("no notification is showing".into())),
                }
                done
            }
            // --- the capsule, its menu and its toast ---
            "click_icon" => {
                app.capsule_clicked();
                done
            }
            "hide_icon" => {
                app.capsule.win.set_visible(false);
                done
            }
            "priority" => Answer::Now(Ok(json!({"asked": *self.world.priority.lock().unwrap()}))),
            "icon" => Answer::Now(Ok(json!({"waiting": app.capsule.waiting(), "status": app.status(), "tooltip": app.capsule.tooltip(),
                "step": app.capsule.step().map(|step| json!({"icon": step.icon, "place": step.place}))}))),
            "flashing" => {
                // watched for a second: is it ever lit up, and ever not?
                let (app, seen, left) = (app.clone(), Rc::new(RefCell::new((false, false))), Rc::new(RefCell::new(100)));
                glib::timeout_add_local(Duration::from_millis(10), move || {
                    let lit = app.flashing();
                    let mut seen = seen.borrow_mut();
                    (seen.0, seen.1) = (seen.0 || lit, seen.1 || !lit);
                    *left.borrow_mut() -= 1;
                    if *left.borrow() > 0 {
                        return glib::ControlFlow::Continue;
                    }
                    reply(Ok(json!({"flashing": seen.0 && seen.1})));
                    glib::ControlFlow::Break
                });
                Answer::Later
            }
            "menu" | "menu_items" => {
                let path: Vec<String> = args["path"].as_array().cloned().unwrap_or_default().into_iter().filter_map(|l| l.as_str().map(String::from)).collect();
                let entries = app.menu();
                if name == "menu" {
                    if !menu::choose(&entries, &path) {
                        return Answer::Now(Err(format!("no menu item {path:?}")));
                    }
                    return done;
                }
                let Some(inside) = menu::at(&entries, &path) else { return Answer::Now(Err(format!("no menu {path:?}"))) };
                let items: Vec<Value> = inside
                    .iter()
                    .filter(|entry| !entry.label.is_empty())
                    .map(|entry| match entry.ticked() {
                        Some(ticked) => json!({"label": entry.label, "ticked": ticked}),
                        None => json!({"label": entry.label}),
                    })
                    .collect();
                Answer::Now(Ok(json!({"items": items})))
            }
            "toast" => {
                let Some(toast) = app.toasting().filter(|toast| toast.is_open()) else { return Answer::Now(Ok(json!({"open": false}))) };
                Answer::Now(Ok(toast.seen(app.capsule.dot_rect())))
            }
            // --- windows, as a user finds things in them ---
            "windows" => {
                let titles: Vec<String> = widgets::windows().iter().filter_map(|w| w.title().map(String::from)).filter(|t| !t.is_empty() && t != "Dictate capsule").collect();
                Answer::Now(Ok(json!({"titles": titles})))
            }
            "read" => Answer::Now(Ok(json!({"texts": widgets::texts(&or_fail!(window()))}))),
            "click" => {
                let label = text("label").unwrap_or_default();
                or_fail!(widgets::click(&or_fail!(window()), &label, args["nth"].as_u64().unwrap_or(0) as usize));
                done
            }
            // where on the screen a button or checkbox is (its middle), for a test that clicks it with the pointer
            "where" => {
                let (window, label) = (or_fail!(window()), text("label").unwrap_or_default());
                let nth = args["nth"].as_u64().unwrap_or(0) as usize;
                // (what "click" would click: the nth button so called, else the first checkbox)
                let found: Option<gtk::Widget> = widgets::labelled::<gtk::Button>(&window, &label)
                    .into_iter()
                    .nth(nth)
                    .map(|w| w.upcast())
                    .or_else(|| widgets::labelled::<gtk::CheckButton>(&window, &label).into_iter().next().map(|w| w.upcast()));
                let widget = or_fail!(found.ok_or(format!("nothing called {label:?}")));
                let bounds = or_fail!(widget.compute_bounds(&window).ok_or("it has no place yet".to_string()));
                // (only where the pointer would reach it: not scrolled out of sight, or under something else)
                let (mid_x, mid_y) = ((bounds.x() + bounds.width() / 2.0) as f64, (bounds.y() + bounds.height() / 2.0) as f64);
                let under = window.pick(mid_x, mid_y, gtk::PickFlags::DEFAULT);
                if !under.is_some_and(|under| under == widget || under.is_ancestor(&widget)) || !widget.is_sensitive() {
                    return Answer::Now(Err(format!("{label:?} can't be reached with the pointer")));
                }
                let (shadow_x, shadow_y) = gtk::prelude::NativeExt::surface_transform(&window);
                let (x, y) = or_fail!(crate::xwin::position(&window).ok_or("the window has no place yet".to_string()));
                let across = x as f64 + shadow_x + (bounds.x() + bounds.width() / 2.0) as f64;
                let down = y as f64 + shadow_y + (bounds.y() + bounds.height() / 2.0) as f64;
                Answer::Now(Ok(json!({"x": across.round() as i64, "y": down.round() as i64})))
            }
            // the pointer's shape over the window (as the window asks for it), and where its right edge and its
            // middle are on the screen
            "cursor" => {
                let window = or_fail!(window());
                let (shadow_x, shadow_y) = gtk::prelude::NativeExt::surface_transform(&window);
                let (x, y) = or_fail!(crate::xwin::position(&window).ok_or("the window has no place yet".to_string()));
                let (left, top) = (x as f64 + shadow_x, y as f64 + shadow_y);
                let (width, height) = (window.width() as f64, window.height() as f64);
                let pointer = gtk::prelude::WidgetExt::display(&window).default_seat().and_then(|seat| seat.pointer());
                let name = window
                    .surface()
                    .and_then(|surface| pointer.and_then(|pointer| surface.device_cursor(&pointer)).or_else(|| surface.cursor()))
                    .and_then(|cursor| cursor.name())
                    .map(String::from);
                Answer::Now(Ok(json!({"name": name, "edge": [(left + width).round() as i64, (top + height / 2.0).round() as i64],
                                      "middle": [(left + width / 2.0).round() as i64, (top + height / 2.0).round() as i64],
                                      "width": window.width()})))
            }
            "fill" => {
                let field = or_fail!(widgets::field(&or_fail!(window()), &text("name").unwrap_or_default()));
                widgets::fill(&field, &text("text").unwrap_or_default());
                done
            }
            "field" => {
                let field = or_fail!(widgets::field(&or_fail!(window()), &text("name").unwrap_or_default()));
                Answer::Now(Ok(json!({"text": widgets::field_text(&field)})))
            }
            "select" => {
                or_fail!(widgets::select(&or_fail!(window()), &text("row").unwrap_or_default()));
                done
            }
            "choose" => {
                or_fail!(widgets::choose(&or_fail!(window()), &text("option").unwrap_or_default(), text("setting").as_deref()));
                done
            }
            "tick" => {
                or_fail!(widgets::tick(&or_fail!(window()), &text("label").unwrap_or_default(), text("setting").as_deref()));
                done
            }
            "ticked" => Answer::Now(Ok(json!({"ticked": or_fail!(widgets::ticked(&or_fail!(window()), text("setting").as_deref()))}))),
            "press" => {
                or_fail!(widgets::press(&or_fail!(window()), &text("key").unwrap_or_default()));
                done
            }
            "close" => {
                or_fail!(window()).close();
                done
            }
            "destroy" => {
                or_fail!(window()).destroy(); // closed by something other than Dictate, without asking it first
                done
            }
            "resize" => {
                let window = or_fail!(window());
                window.set_default_size(args["width"].as_i64().unwrap_or(800) as i32, args["height"].as_i64().unwrap_or(600) as i32);
                later(300, move || reply(Ok(json!({}))));
                Answer::Later
            }
            "screenshot" => {
                let (window, path) = (or_fail!(window()), text("path").unwrap_or_default());
                // (tried again for three seconds if nothing's drawn at that moment: between two frames, say, or while
                // the capsule's shape changes)
                let tries = Rc::new(RefCell::new(30));
                glib::timeout_add_local(Duration::from_millis(100), move || {
                    *tries.borrow_mut() -= 1;
                    match widgets::screenshot(&window, &path) {
                        Err(_) if *tries.borrow() > 0 => glib::ControlFlow::Continue,
                        taken => {
                            reply(taken.map(|()| json!({})));
                            glib::ControlFlow::Break
                        }
                    }
                });
                Answer::Later
            }
            "opacity" => {
                let (window, label, hover) = (or_fail!(window()), text("label").unwrap_or_default(), args["hover"].as_bool());
                let button = or_fail!(widgets::labelled::<gtk::Button>(&window, &label).into_iter().next().ok_or(format!("no button {label:?}")));
                widgets::hover_row(&button, hover);
                later(300, move || reply(Ok(json!({"opacity": widgets::opacity(&button)})))); // (let the fade finish)
                Answer::Later
            }
            "has_icon" => {
                let label = text("label").unwrap_or_default();
                let button = or_fail!(widgets::labelled::<gtk::Button>(&or_fail!(window()), &label).into_iter().next().ok_or(format!("no button {label:?}")));
                Answer::Now(Ok(json!({"shown": button.child().is_some_and(|child| child.is_mapped())})))
            }
            "scroll_list" => {
                or_fail!(widgets::scroll_list(&or_fail!(window()), text("to").as_deref() != Some("top")));
                later(200, move || reply(Ok(json!({}))));
                Answer::Later
            }
            "clipboard" => {
                let Some(display) = gdk::Display::default() else { return Answer::Now(Err("no display".into())) };
                display.clipboard().read_text_async(None::<&gtk::gio::Cancellable>, move |text| {
                    reply(Ok(json!({"text": text.ok().flatten().map(String::from)})));
                });
                Answer::Later
            }
            // --- the big text box of Transcripts ---
            "hover_text" => {
                crate::pages::transcripts::test_hover_text(text("text").as_deref());
                later(100, move || reply(Ok(json!({})))); // (its button is shown at the next layout)
                Answer::Later
            }
            "right_click_text" => {
                let items: Vec<Value> = crate::pages::transcripts::test_right_click_text(&text("text").unwrap_or_default())
                    .into_iter()
                    .map(|(label, enabled)| json!({"label": label, "enabled": enabled}))
                    .collect();
                Answer::Now(Ok(json!({"items": items})))
            }
            "choose_from_menu" => {
                crate::pages::transcripts::test_choose_from_menu(&text("label").unwrap_or_default());
                done
            }
            "highlighted" => Answer::Now(Ok(json!({"texts": crate::pages::transcripts::test_highlighted()}))),
            "scroll" => {
                let (to, by_user) = (Some(args["to"].clone()).filter(|to| !to.is_null()), args["by_user"].as_bool().unwrap_or(true));
                let moving = to.is_some();
                let first = crate::pages::transcripts::test_scroll(to, by_user);
                if !moving {
                    return Answer::Now(Ok(first));
                }
                // till it's there (a jump glides there), and a moment more to settle
                later(600, move || reply(Ok(crate::pages::transcripts::test_scroll(None, by_user))));
                Answer::Later
            }
            "panes" => Answer::Now(Ok(json!({"panes": crate::pages::transcripts::test_panes()}))),
            other => Answer::Now(Err(format!("no such command: {other}"))),
        }
    }
}

fn later(ms: u64, what: impl FnOnce() + 'static) {
    glib::timeout_add_local_once(Duration::from_millis(ms), what);
}
