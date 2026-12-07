//! The app: the capsule (capsule.rs) and its menu, the Dictate window (hub.rs), the dictation pipeline (record,
//! transcribe, cleanup, refinement, paste or type) and transcribe mode (dictate_core::session).
//!
//! Hold Ctrl+Win to dictate; holding Ctrl, two quick taps of Win start or stop transcribe mode. So a call isn't
//! left being transcribed by mistake, closing the Dictate window while it is (the first time each day) brings
//! up a reminder beside the capsule, and nothing being added to it for QUIET seconds pauses it and says so
//! (desktop notifications if the capsule isn't on screen). How it all looks: docs/design/DESIGN.md.
//!
//! Everything here happens on the GTK thread. What the engine tells from its own threads comes through
//! on_main().
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use chrono::Local;
use dictate_core::activewin::{Focus, Window};
use dictate_core::history::{self, Dictation};
use dictate_core::hotkey;
use dictate_core::microphone::Microphone;
use dictate_core::playback::Playback;
use dictate_core::refinements::{self, Refinement};
use dictate_core::remote::Remote;
use dictate_core::session::{Happened, Session};
use dictate_core::settings::Settings;
use dictate_core::summary::Summary;
use dictate_core::topics::Line;
use dictate_core::waiting::{self, Waiting};
use dictate_core::{capture, log, refine, sharing, store, transcripts};
use gtk::prelude::*;
use gtk::{gdk, glib};
use serde_json::{Value, json};

use crate::capsule::{self, Capsule, State};
use crate::design as d;
use crate::hub::{Args, Hub};
use crate::menu::{self, Entry};
use crate::ports::{Hearing, Keys, Ports, Recording};
use crate::{huds, share_window, tray};

pub const FLASH: Duration = Duration::from_secs(3); // the icons flash for after a sound while a transcript is paused for being quiet
pub const AGAIN: Duration = Duration::from_secs(120); // a recorder that stops by itself twice within this isn't started a third time
pub const PRUNE_EVERY: u32 = 600; // seconds between deletions of recordings older than their setting
const TERMINALS: [&str; 8] = ["konsole", "terminal", "kitty", "alacritty", "wezterm", "foot", "ghostty", "yakuake"];
pub const TRANSCRIBE: &str = "Transcribe this computer";
pub const STOP_TRANSCRIBING: &str = "Stop transcribing";

/// How long things take, which the tests shorten.
#[derive(Clone, Copy)]
pub struct Pace {
    pub quiet: f64,       // seconds with nothing added to a transcript before it's paused
    pub quiet_check: f64, // seconds between checks (and updates of the tray icon's tooltip)
}

impl Default for Pace {
    fn default() -> Self {
        Self { quiet: 300.0, quiet_check: 30.0 }
    }
}

static STOP: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0); // the signal that told us to stop, if one has

extern "C" fn told_to_stop(signal: libc::c_int) {
    STOP.store(signal, std::sync::atomic::Ordering::Relaxed);
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// The app, on the GTK thread (None before it's started, and on any other thread).
pub fn current() -> Option<Rc<App>> {
    APP.with(|app| app.borrow().clone())
}

/// Do something with the app on the GTK thread, from any thread.
/// What a dictation is doing once it's let go (shown by hovering over the capsule).
#[derive(Clone)]
pub enum Step {
    Hearing,            // transcribing what was still being said
    Cleanup,            // tidying up the transcript (or waiting for the model to load, to)
    Refinement(String), // applying this refinement
}

/// A dictation on its way out: put on the clipboard, then pasted, typed or left there.
struct Outgoing {
    text: String,
    class: String, // the focused window's, for the log
    how: How,
}

enum How {
    Copy,
    Type,
    Paste { terminal: bool, delay: u64 },
}

/// ms after the paste keys before the clipboard may change again (the next dictation waiting)
const PASTED: u64 = 300;

pub fn on_main(what: impl FnOnce(&Rc<App>) + Send + 'static) {
    glib::MainContext::default().invoke(move || {
        if let Some(app) = APP.with(|app| app.borrow().clone()) {
            what(&app);
        }
    });
}

/// The dictation being recorded.
struct Dictating {
    rec: Arc<dyn Recording>,
    hearing: Arc<dyn Hearing>,
    wav: PathBuf,
}

enum Reminder {
    Paused(Rc<huds::Paused>),
    Still(Rc<huds::StillTranscribing>),
}

impl Reminder {
    fn is_open(&self) -> bool {
        match self {
            Reminder::Paused(hud) => hud.is_open(),
            Reminder::Still(hud) => hud.is_open(),
        }
    }

    fn close(&self) {
        match self {
            Reminder::Paused(hud) => hud.close(),
            Reminder::Still(hud) => hud.close(),
        }
    }
}

pub struct App {
    pub gtk: gtk::Application,
    pub data: PathBuf,
    pub folders: transcripts::Folders,
    pub ports: Ports,
    pub pace: Pace,
    pub settings: RefCell<Settings>,
    pub microphone: Arc<Microphone>, // which one's recorded: decided there, only
    pub focus: Arc<Focus>,
    pub remote: Arc<Remote>,
    pub waiting: Arc<Waiting>,   // stopped calls' final passes, waiting for the GPU
    pub playback: Arc<Playback>, // what's playing: everything plays and stops through it
    pub capsule: Rc<Capsule>,
    pub keys: RefCell<Option<Arc<dyn Keys>>>,
    state: Cell<State>,
    dictating: RefCell<Option<Dictating>>,
    since: Cell<Option<SystemTime>>,       // when it started
    cancelled: RefCell<Option<PathBuf>>,   // the recording of a dictation to drop (it was the first tap of the transcribe gesture)
    outbox: RefCell<std::collections::VecDeque<Outgoing>>, // dictations to put on the clipboard and paste, in turn
    step: RefCell<Option<(Step, std::time::Instant)>>, // what the dictation being processed is doing, since when
    working: Cell<u32>, // dictations being turned into text (Dictate's share of the processor is raised meanwhile)
    sending: Cell<bool>,                   // one of them is being pasted now
    previous: RefCell<Option<PathBuf>>,    // the recording of the dictation before this one
    wav: RefCell<Option<PathBuf>>,         // the recording of the latest dictation
    pub session: RefCell<Option<Arc<Session>>>, // the call being transcribed
    pub hub: RefCell<Option<Rc<Hub>>>,     // the Dictate window, while open
    reminder: RefCell<Option<Reminder>>,   // the reminder that a transcript is still being recorded, while it's shown
    gone_at: Cell<Option<Instant>>,        // when a recorder last stopped by itself mid-call
    toasting: RefCell<Option<d::Toast>>,   // the capsule's toast, while it's shown
    flash_until: Cell<Option<Instant>>,    // while the icons flash: until when
    waiting_hud: RefCell<Option<Rc<huds::WaitingForGpu>>>,
    popover: RefCell<Option<gtk::PopoverMenu>>,
    tray: RefCell<Option<tray::Tray>>,
    sharing: RefCell<Option<sharing::Server>>,
    /// What happens, for the tests to hear of (harness/): (kind, details).
    pub events: RefCell<Option<Box<dyn Fn(&str, Value)>>>,
}

impl App {
    /// Build the app (on the GTK thread), with its capsule shown. keys: the hotkey's own state, once it's
    /// watching (set_keys()).
    pub fn start(gtk: &gtk::Application, data: PathBuf, ports: Ports, pace: Pace) -> Rc<App> {
        let _ = std::fs::create_dir_all(&data);
        let settings = Settings::open(&data);
        let folders = transcripts::Folders { transcripts: data.join("transcripts"), mixes: transcripts::mixes() };

        let find = ports.microphones.clone();
        let microphone = Microphone::new(
            settings.microphones(),
            |order| {
                let order = order.to_vec();
                on_main(move |app| app.update_settings(json!({"microphones": order})));
            },
            move || find(),
        );
        let saved = Arc::new(SavedCalls { model: ports.model.clone(), folders: transcripts::Folders { transcripts: folders.transcripts.clone(), mixes: folders.mixes.clone() } });
        let waiting = Waiting::new(ports.gpu.clone().as_gpu(), saved, folders.waiting(), Box::new(|| on_main(|app| app.waiting_changed())));
        let cutter = transcripts::Folders { transcripts: folders.transcripts.clone(), mixes: folders.mixes.clone() };
        let playback = Playback::new(ports.player.clone(), Box::new(move |path, start, end, out| {
            // (the tests' long call: preparing its playback takes a while)
            if let Some(seconds) = std::env::var("DICTATE_TEST_SLOW_CUT").ok().and_then(|seconds| seconds.parse::<f64>().ok()) {
                std::thread::sleep(Duration::from_secs_f64(seconds));
            }
            cutter.cut(path, start, end, out)
        }), &dictate_core::playback::folder());

        let app = Rc::new(App {
            gtk: gtk.clone(),
            data,
            folders,
            ports,
            pace,
            settings: RefCell::new(settings),
            microphone,
            focus: Arc::new(Focus::default()),
            remote: Remote::new(dictate_core::remote::roots()),
            waiting,
            playback,
            capsule: Capsule::new(),
            keys: RefCell::new(None),
            state: Cell::new(State::Idle),
            dictating: RefCell::new(None),
            since: Cell::new(None),
            cancelled: RefCell::new(None),
            outbox: RefCell::default(),
            step: RefCell::new(None),
            working: Cell::new(0),
            sending: Cell::new(false),
            previous: RefCell::new(None),
            wav: RefCell::new(None),
            session: RefCell::new(None),
            hub: RefCell::new(None),
            reminder: RefCell::new(None),
            gone_at: Cell::new(None),
            toasting: RefCell::new(None),
            flash_until: Cell::new(None),
            waiting_hud: RefCell::new(None),
            popover: RefCell::new(None),
            tray: RefCell::new(None),
            sharing: RefCell::new(None),
            events: RefCell::new(None),
        });
        APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));

        let (pos, anchor) = (app.settings.borrow().pos(), app.settings.borrow().anchor());
        app.capsule.place((pos.0 as i32, pos.1 as i32), &anchor);
        let (clicked, menued, moved) = (Rc::downgrade(&app), Rc::downgrade(&app), Rc::downgrade(&app));
        app.capsule.interact(
            move || drop(clicked.upgrade().map(|app| app.capsule_clicked())),
            move || drop(menued.upgrade().map(|app| app.popup_menu())),
            move || drop(moved.upgrade().map(|app| app.capsule_moved())),
        );
        app.capsule.win.set_application(Some(gtk));
        let closed = Rc::downgrade(&app);
        app.capsule.win.connect_close_request(move |_| {
            if let Some(app) = closed.upgrade() {
                app.quit("the icon's window was closed");
            }
            glib::Propagation::Stop
        });
        // SIGTERM or SIGINT: quit cleanly, so what's being transcribed is saved and the KWin script unloaded
        unsafe {
            let handler = told_to_stop as extern "C" fn(libc::c_int) as *const () as libc::sighandler_t;
            libc::signal(libc::SIGTERM, handler);
            libc::signal(libc::SIGINT, handler);
        }
        let quitting = Rc::downgrade(&app);
        glib::timeout_add_local(Duration::from_millis(200), move || {
            let signal = STOP.swap(0, std::sync::atomic::Ordering::Relaxed);
            match quitting.upgrade() {
                Some(app) if signal != 0 => app.quit(if signal == libc::SIGTERM { "got SIGTERM" } else { "got SIGINT" }),
                Some(_) => {}
                None => return glib::ControlFlow::Break,
            }
            glib::ControlFlow::Continue
        });

        watch_for_stalls();
        // Claude Code asking for transcripts (the /meeting-notes skill): refused unless it's turned on in Settings
        *app.sharing.borrow_mut() = share_window::serve(&app);
        *app.tray.borrow_mut() = tray::Tray::start(
            |path| on_main(move |app| drop(menu::choose(&app.menu(), &path))),
            || on_main(|app| app.tray_menu_asked()),
        );
        // (a menu left open closes when another app gets focus)
        app.focus.on_switch(|| on_main(|app| app.close_menu()));
        app.focus.start();
        app.remote.start();
        app.microphone.listen(|| on_main(|app| app.microphones_changed()));
        app.microphone.start();
        app.waiting.start();
        app.playback.listen(Box::new(|| on_main(|app| app.playback_changed())));
        if std::env::var_os("DICTATE_NO_LOAD").is_none() {
            let speech = app.ports.speech.clone();
            std::thread::spawn(move || speech.load()); // warm up so the first dictation is fast
        }

        app.prune_audio();
        let pruning = Rc::downgrade(&app);
        glib::timeout_add_seconds_local(PRUNE_EVERY, move || match pruning.upgrade() {
            Some(app) => {
                app.prune_audio();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        app.capsule.win.present();
        app.show_state();
        log!("app: started (pid {})", std::process::id());
        app
    }

    pub fn set_keys(&self, keys: Arc<dyn Keys>) {
        *self.keys.borrow_mut() = Some(keys);
    }

    fn keys(&self) -> Option<Arc<dyn Keys>> {
        self.keys.borrow().clone()
    }

    fn tell(&self, kind: &str, details: Value) {
        if let Some(events) = self.events.borrow().as_ref() {
            events(kind, details);
        }
    }

    pub fn update_settings(&self, changes: Value) {
        if let Err(err) = self.settings.borrow_mut().update(changes) {
            log!("settings: couldn't save: {err}");
        }
    }

    pub fn session(&self) -> Option<Arc<Session>> {
        self.session.borrow().clone()
    }

    pub fn state(&self) -> State {
        self.state.get()
    }

    // --- the capsule and the tray icon ---
    fn set_state(&self, state: State) {
        self.state.set(state);
        self.tell("icon", json!({"state": match state { State::Idle => "idle", State::Rec => "rec", State::Busy => "busy" }}));
        self.show_state();
    }

    /// Tell the capsule and the tray what's happening.
    pub fn show_state(&self) {
        self.capsule.set_waiting(!self.waiting.jobs().is_empty());
        let wav = self.dictating.borrow().as_ref().map(|dictating| dictating.wav.clone());
        let level: Box<dyn Fn() -> f64> = Box::new(move || wav.as_deref().map_or(0.0, capsule::wav_level));
        self.capsule.update(self.state.get(), self.session(), self.since.get(), Some(level));
        self.update_tray();
    }

    /// The tray is asking for the menu: what it has may be out of date (a setting changed since).
    fn tray_menu_asked(&self) {
        if let Some(tray) = &*self.tray.borrow() {
            tray.update_menu(self.status(), tray::items(&self.menu()));
        }
    }

    fn update_tray(&self) {
        let Some(tray) = &*self.tray.borrow() else { return };
        let call = self.session().as_deref().map(capsule::Call::of);
        let spin = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |t| t.as_secs_f64() * 5.0);
        let icons = tray::SIZES
            .iter()
            .filter_map(|px| {
                let picture = capsule::draw_tray(*px, self.state.get(), call.as_ref(), self.capsule.flashing(), !self.waiting.jobs().is_empty(), spin)?;
                Some((*px, tray::pixmap(&picture)))
            })
            .collect();
        tray.update(tray::Shown { icons, status: self.status(), menu: tray::items(&self.menu()) });
    }

    /// A dictation started (true) or finished (false) being turned into text: while any is, Dictate's share of
    /// the processor is raised (priority.rs).
    fn working(&self, on: bool) {
        let before = self.working.get();
        let now = if on { before + 1 } else { before.saturating_sub(1) };
        self.working.set(now);
        if (before == 0) != (now == 0) {
            (self.ports.priority)(now > 0);
        }
    }

    /// The dictation being processed is at step (None: it's done). Said by the capsule's tooltip and the tray's,
    /// with how long it's been at it, until it's done.
    fn set_step(self: &Rc<Self>, step: Option<Step>) {
        let was = self.step.replace(step.map(|step| (step, std::time::Instant::now()))).is_some();
        self.show_step();
        if was || self.step.borrow().is_none() {
            return; // (already being kept up to date; or nothing to keep up to date)
        }
        let app = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(250), move || match app.upgrade() {
            Some(app) if app.step.borrow().is_some() => {
                app.show_step();
                glib::ControlFlow::Continue
            }
            _ => glib::ControlFlow::Break,
        });
    }

    fn show_step(&self) {
        let words = self.step_words();
        self.capsule.set_tooltip(words.as_deref());
        self.capsule.set_step(self.step_icons());
        if let Some(tray) = &*self.tray.borrow() {
            tray.update_menu(self.status(), tray::items(&self.menu()));
        }
    }

    /// What the dictation being processed is doing, in words: e.g. "Transcribed. Waiting for the language model
    /// to load on the graphics card · 4 s".
    pub fn step_words(&self) -> Option<String> {
        let (step, since) = self.step.borrow().clone()?;
        let place = match self.ports.gpu.mode().as_deref() {
            Some("gpu") => " on the graphics card",
            Some("cpu") => " on the processor",
            _ => "",
        };
        let words = match step {
            Step::Hearing => "Transcribing the end of what you said".to_string(),
            Step::Cleanup if !self.ports.gpu.loaded() => format!("Transcribed. Waiting for the language model to load{place}"),
            Step::Cleanup => format!("Transcribed. Tidying it up{place}"),
            Step::Refinement(name) if !self.ports.gpu.loaded() => {
                format!("Waiting for the language model to load{place}, for the \u{201c}{name}\u{201d} refinement")
            }
            Step::Refinement(name) => format!("Applying the \u{201c}{name}\u{201d} refinement{place}"),
        };
        Some(format!("{words} · {} s", since.elapsed().as_secs()))
    }

    /// The same, as the capsule shows it after its dots: an icon for the step, and one for where the model runs.
    fn step_icons(&self) -> Option<capsule::Steps> {
        let step = self.step.borrow().as_ref()?.0.clone();
        let place = match self.ports.gpu.mode().as_deref() {
            Some("gpu") => Some("gpu"),
            Some("cpu") => Some("cpu"),
            _ => None,
        };
        let loaded = self.ports.gpu.loaded();
        Some(match step {
            Step::Hearing => capsule::Steps { icon: "transcript", place: None },
            Step::Cleanup | Step::Refinement(_) if !loaded => capsule::Steps { icon: "hourglass", place },
            Step::Cleanup => capsule::Steps { icon: "tidy", place },
            Step::Refinement(_) => capsule::Steps { icon: "refinements", place },
        })
    }

    /// What Dictate's doing, for the tray icon's tooltip: while transcribing, for how long, and the topic.
    pub fn status(&self) -> String {
        if let Some(step) = self.step_words() {
            return step;
        }
        let n = self.waiting.jobs().len();
        let Some(session) = self.session() else {
            return if n > 0 { waiting::status(n) } else { "Hold Ctrl+Win to dictate".into() };
        };
        let text = format!("{} · {}", if session.paused() { "Transcribing, paused" } else { "Transcribing" }, transcripts::length(session.now()));
        match session.topics().current() {
            Some(topic) => format!("{text}\nNow: {topic}"),
            None => text,
        }
    }

    /// While transcribing, a click shows the transcript; while it's paused for being quiet, the alert; while a
    /// call's summary waits for the graphics card, what's waiting; otherwise, your latest dictations.
    pub fn capsule_clicked(self: &Rc<Self>) {
        if self.paused_alert() {
            self.draw_attention(true);
        } else if self.session().is_some() {
            self.show_transcripts(true, true);
        } else if !self.waiting.jobs().is_empty() {
            self.show_waiting();
        } else {
            self.open_hub("dictations", true, Args::default());
        }
    }

    /// What's waiting for the graphics card, and how long it's been, with Use the CPU and Keep waiting.
    fn show_waiting(self: &Rc<Self>) {
        if let Some(hud) = self.waiting_hud.borrow_mut().take() {
            hud.close();
        }
        let waiting = self.waiting.clone();
        *self.waiting_hud.borrow_mut() = Some(huds::WaitingForGpu::show(self.waiting.calls(), self.capsule.rect(), move || waiting.use_cpu()));
    }

    /// A final pass started waiting for the GPU, or stopped waiting.
    fn waiting_changed(self: &Rc<Self>) {
        if self.waiting.jobs().is_empty() {
            if let Some(hud) = self.waiting_hud.borrow_mut().take() {
                hud.close();
            }
        }
        self.show_state();
        self.transcripts_changed();
        if let Some(page) = self.page("transcripts") {
            page.waiting_changed();
        }
    }

    fn capsule_moved(&self) {
        let (x, y) = self.capsule.position();
        self.update_settings(json!({"pos": [x, y], "anchor": self.capsule.anchor()}));
    }

    // --- the menu (the capsule's right-click one, and the tray's) ---
    pub fn menu(&self) -> Vec<Entry> {
        let settings = self.settings.borrow();
        let all = refinements::load(&self.data);
        let names: Vec<String> = all.refinements.iter().map(|r| r.name.clone()).collect();
        let here = all.default(false).map(|r| r.name.clone());

        let mut defaults = vec![{
            let data = self.data.clone();
            Entry::radio("None (cleanup only)", here.is_none(), move || drop(refinements::set_default(&data, None)))
        }];
        for name in &names {
            let (data, chosen) = (self.data.clone(), name.clone());
            defaults.push(Entry::radio(name, here.as_ref() == Some(name), move || drop(refinements::set_default(&data, Some(&chosen)))));
        }

        let mut away = Vec::new();
        for (mode, label) in dictate_core::settings::REMOTE_MODES {
            away.push(Entry::radio(label, settings.remote_mode() == mode, move || drop(current().map(|app| app.update_settings(json!({"remote_mode": mode}))))));
        }
        away.push(Entry::separator());
        // per-app refinements can't apply over there: its apps can't be seen
        let there = |choice: refinements::RemoteDefault| {
            let data = self.data.clone();
            move || drop(refinements::set_remote_default(&data, choice.clone()))
        };
        let set_there = match &all.remote_default {
            refinements::RemoteDefault::Named(name) if !names.contains(name) => refinements::RemoteDefault::CleanupOnly,
            other => other.clone(),
        };
        let mut theirs = vec![
            Entry::radio("Same as here", set_there == refinements::RemoteDefault::Same, there(refinements::RemoteDefault::Same)),
            Entry::radio("None (cleanup only)", set_there == refinements::RemoteDefault::CleanupOnly, there(refinements::RemoteDefault::CleanupOnly)),
        ];
        for name in &names {
            let named = refinements::RemoteDefault::Named(name.clone());
            theirs.push(Entry::radio(name, set_there == named, there(named.clone())));
        }
        away.push(Entry::sub("Default refinement there", theirs));

        let open = |page: &'static str| move || drop(current().map(|app| app.open_hub(page, true, Args::default())));
        vec![
            Entry::action("Open Dictate", open("dictations")),
            Entry::separator(),
            Entry::check("Refine text", settings.refine(), |on| drop(current().map(|app| app.set_refine(on)))),
            Entry::sub("Default refinement", defaults),
            Entry::action("Dictations", open("dictations")),
            Entry::action("Refinements…", open("refinements")),
            Entry::action("Settings…", open("settings")),
            Entry::separator(),
            Entry::action(if self.session().is_some() { STOP_TRANSCRIBING } else { TRANSCRIBE }, || drop(current().map(|app| app.toggle_transcribing()))),
            Entry::action("Transcripts", || drop(current().map(|app| app.show_transcripts(true, false)))),
            Entry::separator(),
            Entry::sub("When another computer has the keyboard", away), // e.g. through Synergy
            Entry::check("Run at startup", capture::autostart_enabled(), |on| drop(capture::set_autostart(on))),
            Entry::action("Quit", || drop(current().map(|app| app.quit("Quit chosen from the menu")))),
        ]
    }

    fn popup_menu(&self) {
        self.close_menu();
        let popover = menu::popover(&self.menu(), &self.capsule.win);
        popover.popup();
        *self.popover.borrow_mut() = Some(popover);
    }

    pub fn close_menu(&self) {
        if let Some(popover) = self.popover.borrow_mut().take() {
            popover.popdown();
            popover.unparent();
        }
    }

    // --- settings (also changed from the Settings page) ---
    pub fn set_refine(&self, on: bool) {
        self.update_settings(json!({"refine": on}));
    }

    pub fn set_keep_audio(self: &Rc<Self>, hours: Option<f64>) {
        self.update_settings(json!({"keep_audio_hours": hours}));
        self.prune_audio();
        if let Some(page) = self.page("dictations") {
            page.recordings_changed(); // recordings may just have gone: no Play for them
        }
    }

    pub fn set_keep_calls(self: &Rc<Self>, hours: Option<f64>) {
        self.update_settings(json!({"keep_call_hours": hours}));
        self.prune_audio();
        self.transcripts_changed(); // (Play, for those whose recordings just went)
    }

    /// Delete recordings older than their setting: dictations' (keep_audio_hours) and calls' (keep_call_hours).
    /// Their text stays, in Dictations and Transcripts. Never one being recorded.
    pub fn prune_audio(&self) {
        let mut recording: Vec<PathBuf> = self.dictating.borrow().iter().map(|dictating| dictating.wav.clone()).collect();
        recording.extend(self.session().iter().flat_map(|session| session.recordings.clone()));
        let wavs = std::fs::read_dir(history::audio(&self.data)).into_iter().flatten().flatten().map(|entry| entry.path());
        store::prune(wavs.filter(|path| path.extension().is_some_and(|ext| ext == "wav")), self.settings.borrow().keep_audio_hours(), &recording);
        store::prune(self.folders.all_recordings(), self.settings.borrow().keep_call_hours(), &recording);
        self.folders.forget_mixes(); // (the copies played back from, of those deleted)
    }

    fn microphones_changed(self: &Rc<Self>) {
        if let Some(page) = self.page("settings") {
            page.changed();
        }
    }

    fn playback_changed(self: &Rc<Self>) {
        for key in ["dictations", "transcripts"] {
            if let Some(page) = self.page(key) {
                page.playback_changed();
            }
        }
    }

    // --- dictating ---
    /// What the hotkey says happened (hotkey::Event), on the GTK thread.
    pub fn on_hotkey(self: &Rc<Self>, event: hotkey::Event) {
        match event {
            hotkey::Event::Hold { down, alt, letter } => self.on_hold(down, alt, letter),
            hotkey::Event::Again => self.on_again(),
            hotkey::Event::Other => self.on_other_shortcut(),
        }
    }

    /// Ctrl+Win pressed or let go (or Alt pressed mid-hold). alt: Alt was touched during the hold; letter: a
    /// refinement's letter pressed with it. (Hands-free, Ctrl+Win+Space: let go only on Ctrl+Win+Space again.)
    fn on_hold(self: &Rc<Self>, down: bool, alt: bool, letter: Option<char>) {
        let recording = self.dictating.borrow().is_some();
        if down && !recording {
            if self.remote.on_remote_screen() && self.settings.borrow().remote_mode() == "ignore" {
                return drop(self.keys().map(|keys| keys.refuse())); // e.g. the other computer runs its own Dictate
            }
            if self.paused_alert() {
                log!("app: not dictating: the paused transcript needs resuming or stopping first");
                if let Some(Reminder::Paused(hud)) = &*self.reminder.borrow() {
                    hud.asked_to_dictate();
                }
                self.draw_attention(true);
                return drop(self.keys().map(|keys| keys.refuse()));
            }
            self.start_recording();
        }
        if down && (self.settings.borrow().refine() || alt) {
            self.ports.gpu.hold(); // load the model while the user is still speaking
        } else if !down && self.dictating.borrow().is_some() {
            self.stop_recording(alt, letter, true);
        }
    }

    fn start_recording(self: &Rc<Self>) {
        let pressed = self.keys().and_then(|keys| keys.pressed_at());
        let folder = history::audio(&self.data);
        let _ = std::fs::create_dir_all(&folder);
        let wav = folder.join(format!("{}.wav", Local::now().format("%Y%m%d-%H%M%S-%6f")));
        let mic = self.microphone.current();
        let rec = match self.ports.speech.record(&wav, mic.as_deref()) {
            Ok(rec) => rec,
            Err(err) => return log!("app: can't record: {err}"),
        };
        if let Some(moving) = rec.moving() {
            self.microphone.follow(moving); // (moved to another microphone, if it changes meanwhile)
        }
        let hearing = self.ports.speech.hear(&wav); // recognises it as you speak, in long pieces, ready at each pause
        *self.previous.borrow_mut() = self.wav.replace(Some(wav.clone()));
        *self.dictating.borrow_mut() = Some(Dictating { rec, hearing, wav: wav.clone() });
        if let Some(session) = self.session() {
            session.mute("me", true); // a dictation isn't part of the conversation
        }
        self.since.set(Some(SystemTime::now()));
        self.tell("recording", json!({"path": wav, "speakers": false, "echo_cancel": false, "mic": mic}));
        self.set_state(State::Rec);
        match pressed.and_then(|at| at.elapsed().ok()) {
            Some(gone) => log!("app: recording: {:.0} ms after the key was pressed, in {:?}", gone.as_secs_f64() * 1000.0, self.focus.snapshot().cls),
            None => log!("app: recording, in {:?}", self.focus.snapshot().cls),
        }
    }

    /// paste false: it's kept and copied, not pasted (another key was pressed with Ctrl+Win).
    fn stop_recording(self: &Rc<Self>, alt: bool, letter: Option<char>, paste: bool) {
        if let Some(session) = self.session() {
            session.mute("me", false);
        }
        let Some(dictating) = self.dictating.borrow_mut().take() else { return };
        if let Some(moving) = dictating.rec.moving() {
            self.microphone.unfollow(&moving);
        }
        // where the text will go, decided now you've stopped: the other computer if Synergy has the keyboard
        // (typed there; started here, its own Dictate never saw the press), else the focused app here (our own
        // windows are ignored, so this is still the app you're in)
        let window = if self.remote.on_remote_screen() { Window::other_computer() } else { self.focus.snapshot() };
        self.set_state(State::Busy);
        let refining = self.settings.borrow().refine() || alt; // Alt asks for a refinement, which always includes cleanup
        let dictation = Dictation {
            class: window.cls.clone(),
            title: window.title.clone(),
            remote: window.remote,
            audio: dictating.wav.to_string_lossy().into_owned(),
            cleanup: refining,
            ..Default::default()
        };
        let (model, gpu, data) = (self.ports.model.clone(), self.ports.gpu.clone(), self.data.clone());
        // (when Dictate got to the let-go, and where the text will go: if the app was too busy to see it at once,
        // this is later than the key, and perhaps another window)
        let held = self.since.get().and_then(|since| since.elapsed().ok()).map_or(0.0, |held| held.as_secs_f64());
        log!("app: let go after {held:.1} s, in {:?}", window.cls);
        self.set_step(Some(Step::Hearing));
        self.working(true);
        std::thread::spawn(move || {
            let began = std::time::Instant::now();
            let took = |since: &mut std::time::Instant| {
                let ms = since.elapsed().as_millis();
                *since = std::time::Instant::now();
                ms
            };
            let mut step = began;
            // stop recording, transcribe, cleanup, a refinement: Alt+letter's, or (Alt alone, or a refinement's
            // letter since deleted) ask which, or (no Alt) the refinement matching the focused app, else the
            // default refinement. Then paste (on the GTK thread); paste false: only keep and copy it, and say so.
            let (mut d, context) = (dictation, window.describe());
            dictating.rec.stop(); // here, not on the GTK thread: pw-record takes ~0.35 s to finish the file
            d.raw = dictating.hearing.finish(); // most of it, if not all, was recognised while you were speaking
            let heard = took(&mut step);
            if d.cleanup && !d.raw.is_empty() {
                on_main(|app| app.set_step(Some(Step::Cleanup)));
            }
            let mut pick = false;
            if d.cleanup && !d.raw.is_empty() {
                d.cleaned = refine::cleanup(model.as_ref(), &data, &d.raw, &context);
            } else {
                d.cleaned = d.raw.clone();
            }
            d.text = d.cleaned.clone();
            let cleaned = took(&mut step);
            let refinement = if alt && !d.raw.is_empty() {
                let chosen = letter.and_then(|letter| refinements::for_key(&data, &letter.to_string()));
                pick = chosen.is_none();
                chosen
            } else if d.cleanup && !d.raw.is_empty() && window.remote {
                refinements::default(&data, true) // we can't see its apps: its own default refinement
            } else if d.cleanup && !d.raw.is_empty() {
                refinements::for_app(&data, &window.matches()).or_else(|| refinements::default(&data, false))
            } else {
                None
            };
            if let Some(refinement) = &refinement {
                let name = refinement.name.clone();
                on_main(move |app| app.set_step(Some(Step::Refinement(name))));
                d.text = refine::apply(model.as_ref(), &d.text, refinement, &context);
                d.refinement = Some(refinement.name.clone());
            }
            if d.cleanup {
                gpu.release();
            }
            let refined = took(&mut step);
            log!(
                "app: heard {} words in {heard} ms, cleanup {cleaned} ms, refinement {refined} ms ({} ms in all)",
                d.raw.split_whitespace().count(),
                began.elapsed().as_millis()
            );
            on_main(move |app| {
                app.set_step(None);
                app.working(false);
                if pick {
                    app.pick_refinement(d, window);
                } else if paste {
                    app.paste(d, true, 150);
                } else {
                    app.keep_unpasted(d);
                }
            });
        });
    }

    /// Another key pressed with Ctrl+Win (e.g. Ctrl+Win+Right switching desktops, or a key touched by accident):
    /// another app's shortcut, so nothing's pasted. Whatever was said so far isn't lost: it's kept in Dictations
    /// and copied, and a notification says so.
    fn on_other_shortcut(self: &Rc<Self>) {
        if self.dictating.borrow().is_some() {
            log!("app: recording ended: another key was pressed with Ctrl+Win; kept and copied, not pasted");
            self.stop_recording(false, None, false);
        }
    }

    /// Stop recording and throw it away: nothing said is pasted or kept.
    fn drop_recording(&self) {
        if let Some(session) = self.session() {
            session.mute("me", false);
        }
        let Some(dictating) = self.dictating.borrow_mut().take() else { return };
        self.ports.gpu.release();
        self.set_state(State::Idle);
        std::thread::spawn(move || {
            dictating.rec.stop();
            dictating.hearing.finish(); // (whatever it heard is being thrown away anyway)
            let _ = std::fs::remove_file(&dictating.wav);
        });
    }

    /// Ended by another key: kept and copied, not pasted; say so (if anything was heard).
    fn keep_unpasted(self: &Rc<Self>, d: Dictation) {
        let said = !d.text.is_empty() && self.cancelled.borrow().as_deref() != Some(Path::new(&d.audio));
        self.paste(d, false, 150);
        if said {
            self.toast("Copied, not pasted", "Another key was pressed with Ctrl+Win. It's on the clipboard and in Dictations.", Some("copy"));
        }
    }

    /// A moment's notice from the capsule, beside it; if it isn't on screen, a desktop notification. It goes by
    /// itself; a new one replaces it.
    pub fn toast(&self, title: &str, body: &str, icon: Option<&str>) {
        if let Some(toast) = self.toasting.borrow_mut().take() {
            toast.close();
        }
        if !self.capsule.on_screen() {
            return self.notify(title, body, &[], |_, _| {}, None);
        }
        let mut spec = d::Toast::new(title, self.capsule.dot_rect()).body(body);
        if let Some(icon) = icon {
            spec = spec.icon(icon);
        }
        *self.toasting.borrow_mut() = Some(spec.show());
    }

    pub fn toasting(&self) -> Option<d::Toast> {
        self.toasting.borrow().clone()
    }

    /// A desktop notification; on_action(app, key) on the GTK thread when one of its buttons is clicked.
    pub fn notify(&self, title: &str, body: &str, actions: &[(&str, &str)], on_action: impl FnOnce(&Rc<App>, &str) + Send + 'static, image: Option<&Path>) {
        let clicked = Box::new(move |key: &str| {
            let key = key.to_string();
            on_main(move |app| on_action(app, &key));
        });
        self.ports.notes.notify(title, body, actions, clicked, image);
    }

    /// Alt was tapped without a refinement's letter: ask which (or none) and paste the result.
    fn pick_refinement(self: &Rc<Self>, dictation: Dictation, window: Window) {
        self.set_state(State::Idle);
        let (app, creating) = (Rc::downgrade(self), Rc::downgrade(self));
        let text = dictation.cleaned.clone();
        let chosen = move |refinement: Option<Refinement>, paste: bool| {
            let Some(app) = app.upgrade() else { return };
            let Some(refinement) = refinement else { return app.paste(dictation.clone(), paste, 400) };
            app.set_state(State::Busy);
            app.set_step(Some(Step::Refinement(refinement.name.clone())));
            app.working(true);
            let (model, mut d, context) = (app.ports.model.clone(), dictation.clone(), window.describe());
            std::thread::spawn(move || {
                d.text = refine::apply(model.as_ref(), &d.cleaned, &refinement, &context);
                d.refinement = Some(refinement.name.clone());
                on_main(move |app| {
                    app.set_step(None);
                    app.working(false);
                    app.paste(d, true, 400);
                });
            });
        };
        huds::RefinementPicker::show(self, &text, chosen, move || {
            if let Some(app) = creating.upgrade() {
                app.open_hub("refinements", true, Args { new: true, ..Default::default() });
            }
        });
    }

    /// Keep it in Dictations (with the recording, and each step: what was heard, cleaned up, refined), then
    /// paste or type the text. delay: ms for the clipboard to reach Wayland (and, after the picker, for focus to
    /// return) before pasting.
    fn paste(self: &Rc<Self>, d: Dictation, paste: bool, delay: u64) {
        if self.keys().is_some_and(|keys| keys.undecided()) {
            // this hold may be the first tap of the transcribe gesture: wait and see
            let app = Rc::downgrade(self);
            glib::timeout_add_local_once(Duration::from_millis(50), move || {
                if let Some(app) = app.upgrade() {
                    app.paste(d, paste, delay);
                }
            });
            return;
        }
        self.set_state(State::Idle);
        if self.cancelled.borrow().as_deref() == Some(Path::new(&d.audio)) {
            let _ = std::fs::remove_file(&d.audio); // it was the first tap of the transcribe gesture
            return log!("app: dropped: it was the first tap of Ctrl+Win+Win");
        }
        if d.text.is_empty() {
            let seconds = std::fs::metadata(&d.audio).map_or(0.0, |file| file.len().saturating_sub(44) as f64 / 32000.0);
            let _ = std::fs::remove_file(&d.audio);
            return log!("app: nothing heard in {seconds:.1} s of recording: nothing pasted");
        }
        let keep_audio = self.settings.borrow().keep_audio_hours() != Some(0.0);
        if !keep_audio {
            let _ = std::fs::remove_file(&d.audio);
        }
        if let Err(err) = history::add(&self.data, &d.entry(keep_audio, &history::now())) {
            log!("app: couldn't keep the dictation: {err}");
        }
        if let Some(page) = self.page("dictations") {
            page.changed();
        }
        let how = if !paste {
            How::Copy
        } else if d.remote && self.remote.on_remote_screen() {
            How::Type // the other computer has no access to our clipboard paste, so type it; Synergy forwards the keys
        } else {
            How::Paste { terminal: TERMINALS.iter().any(|terminal| d.class.to_lowercase().contains(terminal)), delay }
        };
        self.outbox.borrow_mut().push_back(Outgoing { text: d.text.clone(), class: d.class.clone(), how });
        self.send_next();
    }

    /// Put the next dictation waiting on the clipboard and paste (or type) it; then the one after. One at a time:
    /// two finished together (both waiting for the model to load) both pasted the second, the first lost, since
    /// each paste reads the clipboard as it is when the keys arrive.
    fn send_next(self: &Rc<Self>) {
        if self.sending.get() {
            return;
        }
        let Some(next) = self.outbox.borrow_mut().pop_front() else { return };
        self.copy(&next.text);
        let keyboard = self.ports.keyboard.clone();
        let app = Rc::downgrade(self);
        let then = move || {
            if let Some(app) = app.upgrade() {
                app.sending.set(false);
                app.send_next();
            }
        };
        match next.how {
            How::Copy => log!("app: copied, not pasted"),
            How::Type => {
                log!("app: typing it on the other computer");
                self.sending.set(true);
                drop(then); // (from the typing thread: on_main finds the app itself)
                std::thread::spawn(move || {
                    keyboard.type_text(&next.text);
                    on_main(|app| {
                        app.sending.set(false);
                        app.send_next();
                    });
                });
            }
            How::Paste { terminal, delay } => {
                log!("app: pasting into {:?}{}, in {delay} ms", next.class, if terminal { " (a terminal: Ctrl+Shift+V)" } else { "" });
                self.sending.set(true);
                glib::timeout_add_local_once(Duration::from_millis(delay), move || {
                    keyboard.paste(terminal);
                    // (the app pasted into reads the clipboard when the keys arrive: not changed until it has)
                    glib::timeout_add_local_once(Duration::from_millis(PASTED), then);
                });
            }
        }
    }

    pub fn copy(&self, text: &str) {
        if let Some(display) = gdk::Display::default() {
            display.clipboard().set_text(text);
        }
    }

    // --- transcribe mode ---
    /// Holding Ctrl, two quick taps of Win: start or stop transcribing. Each tap was reported as the start of a
    /// dictation, the first one's end too; drop both.
    fn on_again(self: &Rc<Self>) {
        self.drop_recording();
        *self.cancelled.borrow_mut() = self.previous.borrow().clone();
        if let Some(keys) = self.keys() {
            keys.went_again();
        }
        self.toggle_transcribing();
    }

    pub fn toggle_transcribing(self: &Rc<Self>) {
        if self.session().is_some() {
            self.stop_transcribing();
        } else {
            self.start_transcribing();
        }
    }

    pub fn start_transcribing(self: &Rc<Self>) {
        let mic = self.microphone.current();
        let started = Session::start(
            &self.data, &self.folders.transcripts, mic.as_deref(), self.ports.speech.sources(), self.ports.model.clone(),
            self.ports.gpu.clone().as_gpu(), |happened| on_main(move |app| app.session_happened(happened)),
        );
        let session = match started {
            Ok(session) => session,
            Err(err) => return log!("app: transcribe mode: can't record ({err})"), // e.g. pw-record missing
        };
        *self.session.borrow_mut() = Some(session.clone());
        let (checking, checked) = (Rc::downgrade(self), session.clone());
        glib::timeout_add_local(Duration::from_secs_f64(self.pace.quiet_check), move || match checking.upgrade() {
            Some(app) if app.check_quiet(&checked) => glib::ControlFlow::Continue,
            _ => glib::ControlFlow::Break,
        });
        if let Some(moving) = session.mic_recorder() {
            self.microphone.follow(moving); // (moved to another microphone, if it changes meanwhile)
        }
        self.show_transcripts(false, true); // started from the keyboard, mid-conversation: leave focus where it is
        self.session_happened(Happened::Changed);
        log!("app: transcribing: {}", session.path.file_name().unwrap_or_default().to_string_lossy());
    }

    pub fn stop_transcribing(self: &Rc<Self>) {
        let Some(session) = self.session.borrow_mut().take() else { return };
        if let Some(moving) = session.mic_recorder() {
            self.microphone.unfollow(&moving);
        }
        if let Some(reminder) = self.reminder.borrow_mut().take() {
            reminder.close();
        }
        let stopped = session.clone();
        session.stop(move |kept| {
            on_main(move |app| {
                if kept {
                    // its final pass: now, or once the graphics card is free
                    app.waiting.add(&stopped.path, None, stopped.clone());
                }
                if app.settings.borrow().keep_call_hours() == Some(0.0) {
                    for path in &stopped.recordings {
                        let _ = std::fs::remove_file(path);
                    }
                    app.folders.forget_mixes();
                }
                app.transcripts_changed();
                log!("app: transcribing: stopped, {} paragraphs saved to {}", stopped.paragraphs().len(), stopped.path.file_name().unwrap_or_default().to_string_lossy());
            });
        });
        self.transcripts_changed();
        self.show_state();
    }

    fn session_happened(self: &Rc<Self>, happened: Happened) {
        match happened {
            Happened::Changed => {
                self.transcripts_changed();
                self.show_state();
            }
            Happened::Sound => self.sound_while_paused(),
            Happened::Lost(seconds) => self.say_lost(seconds),
            Happened::Gone => self.recording_gone(),
        }
    }

    pub fn transcripts_changed(self: &Rc<Self>) {
        if let Some(page) = self.page("transcripts") {
            page.changed();
        }
    }

    /// While transcribing: if nothing's been added for QUIET seconds (since it started or was last resumed),
    /// pause it and say so. False once that call is no longer the one being transcribed.
    fn check_quiet(self: &Rc<Self>, session: &Arc<Session>) -> bool {
        if !self.session().is_some_and(|now| Arc::ptr_eq(&now, session)) {
            return false;
        }
        self.update_tray(); // how long it's been going, in its tooltip
        let alert_open = matches!(&*self.reminder.borrow(), Some(Reminder::Paused(hud)) if hud.is_open());
        if alert_open && !session.paused() {
            self.close_reminder(); // resumed some other way
        }
        if !session.paused() && session.quiet_for() >= self.pace.quiet {
            session.pause(true);
            log!("app: transcribing: paused, nothing added for {:.0} s", self.pace.quiet);
            self.say_paused();
        }
        true
    }

    fn close_reminder(&self) {
        if let Some(reminder) = self.reminder.borrow_mut().take() {
            reminder.close();
        }
    }

    /// A recorder stopped by itself mid-call (it crashed), and the recording with it: save the transcript so far
    /// and carry on in a new one, and say so in a notification that stays. If the one before went the same way
    /// less than AGAIN ago, it isn't started again (it would only go on doing it).
    fn recording_gone(self: &Rc<Self>) {
        let again = self.gone_at.get().is_some_and(|at| at.elapsed() < AGAIN);
        self.gone_at.set(Some(Instant::now()));
        log!("app: transcribing: the recorder stopped: {}", if again { "not started again" } else { "starting again" });
        self.stop_transcribing();
        if !again {
            self.start_transcribing();
        }
        let carried_on = self.session().is_some();
        let (title, body) = if carried_on {
            ("⚠ Dictate's recorder stopped and was started again", "A new transcript has been started: a few seconds of the call between the two are missing. ")
        } else {
            ("⚠ Dictate stopped recording this call", "It stopped twice in a row, so it hasn't been started again: nothing is being recorded now. Take notes, and restart Dictate to try again. ")
        };
        let body = format!("What was transcribed until now is saved. {body}Dictate's log says why: journalctl --user -g recording:");
        self.notify(title, &body, &[("show", "Show transcript")], move |app, _| app.show_transcripts(true, carried_on), None);
    }

    /// Some of the call didn't reach Dictate (seconds of it so far): a desktop notification that stays until
    /// it's dismissed, as it mustn't be missed.
    fn say_lost(self: &Rc<Self>, seconds: f64) {
        log!("app: transcribing: {seconds:.0} s of the call so far weren't recorded");
        let much = if seconds < 90.0 { format!("{seconds:.0} seconds") } else { format!("{:.0} minutes", seconds / 60.0) };
        let body = format!(
            "About {much} of sound so far didn't reach Dictate, so it's missing from the transcript and the recording. \
             The transcript's times are still right. If the call matters, take notes too. Dictate's log says each time \
             more is lost: journalctl --user -g recording:"
        );
        self.notify("⚠ Some of this call isn't being recorded", &body, &[("show", "Show transcript")], |app, _| app.show_transcripts(true, true), None);
    }

    /// Say a transcript has been paused for being quiet, with Resume and Stop now: beside the capsule, or in the
    /// middle of the screen if it isn't on screen.
    fn say_paused(self: &Rc<Self>) {
        self.close_reminder();
        let (heading, body) = huds::paused_text((self.pace.quiet / 60.0).round() as i64);
        let (resuming, stopping) = (Rc::downgrade(self), Rc::downgrade(self));
        let beside = self.capsule.on_screen().then(|| self.capsule.rect());
        let hud = huds::Paused::show(
            &heading,
            &body,
            beside,
            move || drop(resuming.upgrade().and_then(|app| app.session()).map(|session| session.pause(false))),
            move || drop(stopping.upgrade().map(|app| app.stop_transcribing())),
        );
        *self.reminder.borrow_mut() = Some(Reminder::Paused(hud));
    }

    /// Whether the alert that the transcript is paused for being quiet is up, waiting for Resume or Stop now.
    pub fn paused_alert(&self) -> bool {
        matches!(&*self.reminder.borrow(), Some(Reminder::Paused(hud)) if hud.is_open())
    }

    /// Something was heard while the transcript is paused: if it was paused for being quiet, draw attention to
    /// the alert.
    fn sound_while_paused(self: &Rc<Self>) {
        if self.paused_alert() {
            self.draw_attention(false);
        }
    }

    /// Flash the capsule and the tray icon for FLASH, and bring the paused alert back above other windows
    /// (focus: and to the front, for the keyboard: you've just reached for Dictate).
    pub fn draw_attention(self: &Rc<Self>, focus: bool) {
        let bring_up = |focus: bool| {
            if let Some(Reminder::Paused(hud)) = &*self.reminder.borrow() {
                hud.bring_up(focus);
            }
        };
        if focus {
            bring_up(true);
        }
        if self.flash_until.get().is_none() {
            if !focus {
                bring_up(false);
            }
            let app = Rc::downgrade(self);
            glib::timeout_add_local(Duration::from_millis(300), move || match app.upgrade() {
                Some(app) if app.flash() => glib::ControlFlow::Continue,
                _ => glib::ControlFlow::Break,
            });
        }
        self.flash_until.set(Some(Instant::now() + FLASH));
    }

    fn flash(&self) -> bool {
        let lasting = self.flash_until.get().is_some_and(|until| Instant::now() < until);
        let on = lasting && self.session().is_some_and(|session| session.paused()) && self.paused_alert();
        self.capsule.flash(on && !self.capsule.flashing());
        self.update_tray();
        if !on {
            self.flash_until.set(None);
        }
        on
    }

    pub fn flashing(&self) -> bool {
        self.capsule.flashing()
    }

    /// Say a transcript is still being recorded, and how to stop it: beside the capsule, or, if it isn't on
    /// screen, as a desktop notification. why: "closed" (the Dictate window).
    pub fn remind(self: &Rc<Self>, why: &str) {
        if self.session().is_none() || self.paused_alert() {
            return; // (the alert that it's paused stays until it's resumed or stopped)
        }
        self.close_reminder();
        let minutes = (self.pace.quiet / 60.0).round() as i64;
        log!("app: reminding that it's still transcribing ({why})");
        let stopping = Rc::downgrade(self);
        if self.capsule.on_screen() {
            let hud = huds::StillTranscribing::show(why, minutes, self.capsule.picture(), self.capsule.rect(), move || {
                drop(stopping.upgrade().map(|app| app.stop_transcribing()))
            });
            *self.reminder.borrow_mut() = Some(Reminder::Still(hud));
            return;
        }
        let (heading, body) = huds::reminder_text(why, minutes);
        let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"));
        let image = cache.join("dictate").join("transcribing.png");
        let _ = std::fs::create_dir_all(cache.join("dictate"));
        let call = self.session().as_deref().map(capsule::Call::of);
        let pictured = capsule::draw_tray(128, self.state.get(), call.as_ref(), false, false, 0.0)
            .and_then(|data| gtk::cairo::ImageSurface::create_for_data(data, gtk::cairo::Format::ARgb32, 128, 128, 128 * 4).ok())
            .and_then(capsule::texture)
            .map(|picture| picture.save_to_png(&image).is_ok());
        let ways: String = huds::STOP_WAYS.iter().map(|way| format!("\n• {way}")).collect();
        let body = format!("{body}\n\nA capsule with a red dot and a timer means it's transcribing. To stop it:{ways}");
        self.notify(
            &format!("⚠ {heading}"),
            &body,
            &[("stop", "Stop now"), ("show", "Show transcript")],
            |app, key| if key == "stop" { app.stop_transcribing() } else { app.show_transcripts(true, true) },
            (pictured == Some(true)).then_some(image.as_path()),
        );
    }

    // --- the Dictate window ---
    fn page(&self, key: &str) -> Option<Rc<dyn crate::hub::Page>> {
        self.hub.borrow().as_ref().filter(|hub| !hub.closed()).and_then(|hub| hub.page(key))
    }

    /// Open the Dictate window on page (or bring it forward), passing args to the page.
    pub fn open_hub(self: &Rc<Self>, page: &str, focus: bool, args: Args) {
        let open = self.hub.borrow().as_ref().filter(|hub| !hub.closed()).cloned();
        let hub = open.unwrap_or_else(|| {
            let hub = Hub::new(self);
            *self.hub.borrow_mut() = Some(hub.clone());
            hub
        });
        hub.show(page, focus, args);
    }

    /// Open Transcripts; with recording, showing the one being recorded.
    pub fn show_transcripts(self: &Rc<Self>, focus: bool, recording: bool) {
        self.open_hub("transcripts", focus, Args { recording, ..Default::default() });
    }

    /// The Dictate window was closed: if a transcript's being recorded, say it still is, once a day.
    pub fn hub_closed(self: &Rc<Self>) {
        let today = Local::now().format("%Y-%m-%d").to_string();
        let reminded = self.settings.borrow().get("reminded_closed").and_then(Value::as_str).map(String::from);
        if self.session().is_some() && reminded.as_deref() != Some(&today) {
            self.update_settings(json!({"reminded_closed": today}));
            let app = Rc::downgrade(self);
            glib::idle_add_local_once(move || drop(app.upgrade().map(|app| app.remind("closed"))));
        }
    }

    // --- running ---
    /// Every way out goes through here, so the log says why Dictate stopped.
    pub fn quit(self: &Rc<Self>, reason: &str) {
        log!("app: quitting: {reason}");
        if let Some(sharing) = self.sharing.borrow_mut().take() {
            sharing.close();
        }
        if let Some(dictating) = self.dictating.borrow_mut().take() {
            dictating.rec.stop(); // mid-dictation: don't leave the microphone recording
        }
        self.focus.stop();
        let leave = |app: &Rc<App>| {
            log!("app: exited");
            app.gtk.quit();
        };
        match self.session.borrow_mut().take() {
            // save what's still to be transcribed (its final pass, next time: it's saved as waiting)
            Some(session) => session.stop(move |_| on_main(move |app| leave(app))),
            None => leave(self),
        }
    }
}

/// Saved calls whose final pass didn't happen before Dictate last quit: summarised from their files.
struct SavedCalls {
    model: Arc<dyn dictate_core::llm::Model>,
    folders: transcripts::Folders,
}

impl waiting::Saved for SavedCalls {
    fn final_summary(&self, path: &Path) -> Result<(), String> {
        let model = self.model.clone();
        let done = transcripts::final_summary(path, move |lines, _before, _topics| {
            let lines: Vec<Line> = lines.iter().map(|(start, who, text)| Line::new(*start, who, text)).collect();
            let mut summary = Summary::default();
            let (reply, slices) = summary.ask_final(model.as_ref(), &lines).map_err(|err| err.to_string())?;
            if !summary.take(&reply, &lines, true, Some(slices)) {
                return Err("the model's answer isn't a summary".into());
            }
            Ok(summary.data())
        });
        done.map(|_| ())
    }

    fn clear(&self, path: &Path) {
        // mark its final pass done (it isn't tried again and again)
        if let Some(mut summary) = transcripts::read_summary(path).filter(|summary| !summary["waiting"].is_null() && path.exists()) {
            summary["waiting"] = Value::Null;
            let _ = store::write_json(&transcripts::summary_file(path), &summary, false);
        }
        let _ = &self.folders;
    }
}

/// Say so in the log when the GTK thread stops answering (its windows are frozen meanwhile), and for how long:
/// asked every tenth of a second to note the time, from a thread of its own.
fn watch_for_stalls() {
    use std::sync::atomic::{AtomicU64, Ordering};
    const SLOW: u64 = 400; // ms without an answer that's worth a line
    let began = std::time::Instant::now();
    let answered = Arc::new(AtomicU64::new(0));
    std::thread::Builder::new()
        .name("stalls".into())
        .spawn(move || {
            let mut said = false;
            loop {
                let noting = answered.clone();
                glib::MainContext::default().invoke(move || noting.store(began.elapsed().as_millis() as u64, Ordering::Relaxed));
                std::thread::sleep(Duration::from_millis(100));
                let silent = (began.elapsed().as_millis() as u64).saturating_sub(answered.load(Ordering::Relaxed));
                if silent >= SLOW && !said {
                    said = true;
                    dictate_core::log!("app: not answering (its windows are frozen): {silent} ms so far");
                } else if silent < SLOW && said {
                    said = false;
                    dictate_core::log!("app: answering again");
                }
            }
        })
        .ok();
}
