//! A transcript being recorded: a call's two recordings (the microphone's and the speakers'), its call
//! (call.rs: who said what), its topics and its summary, and the file it's saved to, each time it changes.
//!
//! Whoever starts it is told what happens (Happened), on whichever thread it happens on. Asking the model
//! (topics, the summary) is done on threads of its own, one question at a time.
//!
//! While paused, the recordings get silence instead of what's heard, and nothing is transcribed (the recordings
//! stay as long as the transcript's clock). What's heard is still listened to: a sound is told as Sound.
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use chrono::{Local, NaiveDateTime, Timelike};
use serde_json::{Value, json};

use crate::call::{Call, Said, Saying, Transcript};
use crate::capture::Capture;
use crate::live::{self, Ear};
use crate::llm::Model;
use crate::models::Models;
use crate::summary::Summary;
use crate::topics::{self, Key, Line, Topics};
use crate::waiting::Gpu;
use crate::{microphone, record, remembered, store, transcripts};

pub const LOST: f64 = 5.0; // seconds of a call not recorded (lost on their way to Dictate) before it first says so
pub const PAUSE: f32 = 1.2; // seconds of silence that end a stretch: transcribed whole, more around each word makes it clearer
pub const PREVIEW: f32 = 1.0; // seconds between previews of the stretch still being spoken

/// What happens to a transcript being recorded.
#[derive(Clone, Debug, PartialEq)]
pub enum Happened {
    /// It changed: what's said, who by, its topics or summary, whether it's paused.
    Changed,
    /// Something was heard while it's paused.
    Sound,
    /// This many seconds of the call so far weren't recorded (said at LOST, then each time that's doubled).
    Lost(f64),
    /// A recorder stopped by itself: the call is no longer being recorded.
    Gone,
}

/// One of a call's two recordings, being made and listened to.
pub trait Source: Send + Sync {
    /// Save and pass on silence instead of what's heard (on), or what's heard again.
    fn hush(&self, on: bool);
    /// Stop recording, and transcribe what's left: returns once it's all reached the call.
    fn stop(&self);
    /// What to move to another microphone when the microphone changes (the microphone's recording only).
    fn moving(&self) -> Option<Arc<dyn microphone::Recording>> {
        None
    }
}

/// Where a call's recordings come from: the real microphone and speakers (Real), or a test's stand-ins.
pub trait Sources: Send + Sync {
    /// Start recording who ("me": the microphone mic, or the default one; "them": the speakers) into path,
    /// listened to by an ear of call. events: what happens to the recording (record::Event).
    fn open(
        &self, who: &'static str, path: &Path, mic: Option<&str>, call: &Arc<Call>,
        events: Box<dyn Fn(record::Event) + Send>,
    ) -> io::Result<Arc<dyn Source>>;
    /// The models, for the call (loaded when first needed).
    fn models(&self) -> Arc<dyn Fn() -> Arc<Models> + Send + Sync>;
    /// Whether the speakers' voices are told apart (the voice model is there),
    fn voices(&self) -> bool;
    /// and by where the segmentation model hears them change (it's there too).
    fn segmenter(&self) -> bool;
}

/// The real microphone and speakers, through pw-record (capture.rs, record.rs).
pub struct Real {
    pub models: Arc<dyn Fn() -> Arc<Models> + Send + Sync>,
}

struct RealSource {
    ear: Ear,
    capture: Arc<Capture>,
    recording: record::Recording,
    mic: bool,
}

impl Source for RealSource {
    fn hush(&self, on: bool) {
        self.recording.hush(on);
    }

    fn stop(&self) {
        self.recording.stop();
        self.capture.close();
        self.ear.finish();
    }

    fn moving(&self) -> Option<Arc<dyn microphone::Recording>> {
        self.mic.then(|| self.capture.clone() as Arc<dyn microphone::Recording>)
    }
}

impl Sources for Real {
    fn open(
        &self, who: &'static str, path: &Path, mic: Option<&str>, call: &Arc<Call>,
        events: Box<dyn Fn(record::Event) + Send>,
    ) -> io::Result<Arc<dyn Source>> {
        let (speakers, heard_by, models) = (who == "them", call.clone(), self.models.clone());
        let ear = Ear::start(
            move || models(),
            live::Settings {
                id: 0,
                sink: Box::new(move |heard| heard_by.hear(who, heard)),
                whole: false,
                path: None,
                pause: Some(PAUSE),
                text: true,
                preview: Some(PREVIEW),
                piece: 0,
            },
        );
        let moved = ear.clone();
        let capture = if speakers { Capture::speakers() } else { Capture::microphone(mic, true) };
        let capture = Arc::new(capture.on_move(move || moved.anew()));
        let recording = record::start(record::Settings {
            program: capture.program(),
            path: path.to_string_lossy().into_owned(),
            ear: Some(ear.sender()),
            chunks: false,
            call: speakers.then(|| call.clone()),
            events,
        });
        match recording {
            Ok(recording) => Ok(Arc::new(RealSource { ear, capture, recording, mic: !speakers })),
            Err(err) => {
                capture.close();
                ear.finish();
                Err(err)
            }
        }
    }

    fn models(&self) -> Arc<dyn Fn() -> Arc<Models> + Send + Sync> {
        self.models.clone()
    }

    fn voices(&self) -> bool {
        crate::paths::models().join("titanet_small.onnx").exists()
    }

    fn segmenter(&self) -> bool {
        self.voices() && crate::paths::models().join("segmentation.onnx").exists()
    }
}

struct State {
    said: Vec<Said>,     // what's in the transcript, in time order, as the call last told it;
    saying: Vec<Saying>, // and what's being said, not yet transcribed whole
    unsaved: bool,
    paused: bool,
    stopped: bool,
    deleted: bool,
    resumed: f64, // when it was last resumed (seconds in)
    added: f64,   // when something kept was last added to it
    topics: Topics,
    asked: BTreeSet<Key>, // the lines the model's been asked to sort into topics
    asking: bool,         // the model's being asked something
    last_topics: f64,
    last_merge: f64,
    summary: Summary,
    last_summary: f64,
    gpu_free_for: f64, // seconds the GPU has been free while the smaller model is loaded on the CPU
    lost: f64,         // seconds of either recording that didn't arrive (silence instead),
    say_lost: f64,     // and how many before it's next said
    gone: bool,
}

pub struct Session {
    /// The transcript's file.
    pub path: PathBuf,
    pub started: NaiveDateTime,
    /// The two recordings' files.
    pub recordings: Vec<PathBuf>,
    /// Whether the speakers' voices are told apart.
    pub voices: bool,
    data: PathBuf,
    folder: PathBuf,
    began: Instant,
    call: Arc<Call>,
    sources: Mutex<Vec<Arc<dyn Source>>>,
    model: Arc<dyn Model>,
    gpu: Arc<dyn Gpu>,
    state: Mutex<State>,
    saving: Mutex<()>,
    changed: Mutex<Sender<()>>,
    tell: Box<dyn Fn(Happened) + Send + Sync>,
}

impl Session {
    /// Start transcribing a call, into a new transcript in folder (data: the data folder, for the remembered
    /// voices). mic: the microphone to record (None: the default one).
    pub fn start(
        data: &Path, folder: &Path, mic: Option<&str>, sources: Arc<dyn Sources>, model: Arc<dyn Model>,
        gpu: Arc<dyn Gpu>, tell: impl Fn(Happened) + Send + Sync + 'static,
    ) -> io::Result<Arc<Self>> {
        std::fs::create_dir_all(folder)?;
        let mut started = Local::now().naive_local().with_nanosecond(0).unwrap_or_default();
        let file = |started: NaiveDateTime| folder.join(format!("{}.md", started.format(transcripts::STAMP)));
        while file(started).exists() {
            started += chrono::Duration::seconds(1); // another started within the same second
        }
        let stamp = started.format(transcripts::STAMP).to_string();
        let voices = sources.voices();
        let (changed, changes) = channel::<()>();
        let session = Arc::new_cyclic(|me: &Weak<Session>| {
            let told = me.clone();
            let call = Call::new(sources.models(), voices, sources.segmenter(), remembered::remembered(data), move |transcript| {
                if let Some(session) = told.upgrade() {
                    session.heard(transcript);
                }
            });
            Session {
                path: file(started),
                started,
                recordings: transcripts::SOURCES.iter().map(|(who, _)| folder.join(format!("{stamp} {who}.ogg"))).collect(),
                voices,
                data: data.into(),
                folder: folder.into(),
                began: Instant::now(),
                call,
                sources: Mutex::default(),
                model,
                gpu,
                state: Mutex::new(State {
                    said: Vec::new(),
                    saying: Vec::new(),
                    unsaved: false,
                    paused: false,
                    stopped: false,
                    deleted: false,
                    resumed: 0.0,
                    added: 0.0,
                    topics: Topics::default(),
                    asked: BTreeSet::new(),
                    asking: false,
                    last_topics: 0.0,
                    last_merge: 0.0,
                    summary: Summary::default(),
                    last_summary: 0.0,
                    gpu_free_for: 0.0,
                    lost: 0.0,
                    say_lost: LOST,
                    gone: false,
                }),
                saving: Mutex::new(()),
                changed: Mutex::new(changed),
                tell: Box::new(tell),
            }
        });
        session.gpu.keep(true); // the model, loaded for the whole call (from now, so it's ready for the first topics)
        session.gpu.warm();
        for ((who, _), path) in transcripts::SOURCES.iter().zip(&session.recordings) {
            let told = Arc::downgrade(&session);
            let events = Box::new(move |event| {
                if let Some(session) = told.upgrade() {
                    session.recorded(event);
                }
            });
            match sources.open(who, path, mic, &session.call, events) {
                Ok(source) => session.sources.lock().unwrap().push(source),
                Err(err) => {
                    session.state.lock().unwrap().stopped = true;
                    for source in session.sources.lock().unwrap().drain(..) {
                        source.stop();
                    }
                    session.gpu.keep(false);
                    return Err(err);
                }
            }
        }
        // What the call tells us is taken in on a thread of our own: the call tells it from inside itself, where
        // it can't be asked anything (its voiceprints, to save), and its ears shouldn't wait for a file to be written.
        let ours = Arc::downgrade(&session);
        std::thread::spawn(move || {
            while changes.recv().is_ok() {
                let Some(session) = ours.upgrade() else { break };
                while changes.try_recv().is_ok() {} // (several at once: once is enough)
                if std::mem::take(&mut session.state.lock().unwrap().unsaved) {
                    session.save();
                }
                (session.tell)(Happened::Changed);
            }
        });
        // Every few seconds: sort what's been said into topics, when it's due.
        let ours = Arc::downgrade(&session);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs_f64(crate::pace::pace().topics_tick));
                let Some(session) = ours.upgrade() else { break };
                if session.state.lock().unwrap().stopped {
                    break;
                }
                session.tick();
            }
        });
        session.save();
        Ok(session)
    }

    /// Seconds since it started.
    pub fn now(&self) -> f64 {
        self.began.elapsed().as_secs_f64()
    }

    /// The call: for a test to say what's heard (Call::say, Call::previewing).
    pub fn call(&self) -> &Arc<Call> {
        &self.call
    }

    fn heard(&self, transcript: Transcript) {
        let mut state = self.state.lock().unwrap();
        if transcript.added {
            state.added = self.now();
        }
        state.unsaved |= transcript.lines != state.said;
        (state.said, state.saying) = (transcript.lines, transcript.previews);
        let _ = self.changed.lock().unwrap().send(());
    }

    fn recorded(&self, event: record::Event) {
        match event {
            record::Event::Sound => (self.tell)(Happened::Sound),
            record::Event::Lost(seconds) => {
                // said at LOST seconds lost in all, then each time that's doubled: again while it carries on,
                // but not every few seconds
                let mut state = self.state.lock().unwrap();
                state.lost += seconds;
                if state.lost >= state.say_lost {
                    state.say_lost = 2.0 * state.lost;
                    let lost = state.lost;
                    drop(state);
                    (self.tell)(Happened::Lost(lost));
                }
            }
            record::Event::Gone => {
                let mut state = self.state.lock().unwrap();
                if !state.gone && !state.stopped {
                    state.gone = true; // (each recording says so: once is enough)
                    drop(state);
                    (self.tell)(Happened::Gone);
                }
            }
            record::Event::Audio(_) => {}
        }
    }

    /// The recorder of the microphone (the one moved, if the microphone changes).
    pub fn mic_recorder(&self) -> Option<Arc<dyn microphone::Recording>> {
        self.sources.lock().unwrap().iter().find_map(|source| source.moving())
    }

    pub fn paused(&self) -> bool {
        self.state.lock().unwrap().paused
    }

    pub fn stopped(&self) -> bool {
        self.state.lock().unwrap().stopped
    }

    pub fn pause(&self, on: bool) {
        {
            let mut state = self.state.lock().unwrap();
            if state.paused && !on {
                state.resumed = self.now();
            }
            state.paused = on;
        }
        for source in self.sources.lock().unwrap().iter() {
            source.hush(on);
        }
        for (who, _) in transcripts::SOURCES {
            self.mute(who, on);
        }
        (self.tell)(Happened::Changed);
    }

    /// Leave out what who ("me" or "them") says from now (on), or keep it again.
    pub fn mute(&self, who: &str, on: bool) {
        self.call.mute(who, on);
    }

    /// Name the voice shown as label (naming two voices the same makes them one): the name as it's kept, and
    /// the voice's sound, to remember it by; None if there's no such voice, or no name.
    pub fn rename(&self, label: &str, name: &str) -> Option<(String, Vec<f64>)> {
        let name = transcripts::clean_name(name);
        if name.is_empty() || !self.voices {
            return None;
        }
        let sound = self.call.rename(label, &name)?;
        remembered::remember(&self.data, &name, &sound, &Local::now().format("%Y-%m-%dT%H:%M:%S").to_string());
        Some((name, sound))
    }

    /// Seconds since anything was last added to the transcript (or since it started, or was last resumed). By
    /// the clock, not by the times of what was said: those are counted in samples, and fall behind the clock if
    /// any are lost.
    pub fn quiet_for(&self) -> f64 {
        let state = self.state.lock().unwrap();
        self.now() - state.resumed.max(state.added)
    }

    /// What was heard, minus what was muted and the microphone's echoes of the speakers, in time order.
    pub fn kept(&self) -> Vec<Said> {
        self.state.lock().unwrap().said.clone()
    }

    /// What's in the transcript, a line per stretch (once it's known who said it: not those still to be split
    /// between voices).
    pub fn lines(&self) -> Vec<Line> {
        Self::lines_of(&self.state.lock().unwrap())
    }

    fn lines_of(state: &State) -> Vec<Line> {
        state.said.iter().filter(|said| !said.pending).map(|said| Line::new(said.start, &said.name, &said.text)).collect()
    }

    /// What's being said, not yet transcribed whole: (clock, who's name, text).
    pub fn previews(&self) -> Vec<(String, String, String)> {
        let clock = |start: f64| (self.started + chrono::Duration::milliseconds((start * 1000.0) as i64)).format("%H:%M:%S").to_string();
        self.state.lock().unwrap().saying.iter().map(|saying| (clock(saying.start), saying.name.clone(), saying.text.clone())).collect()
    }

    fn sorted(&self, state: &State) -> Vec<transcripts::Sorted> {
        let lines: Vec<transcripts::Line> =
            state.said.iter().map(|said| (said.who.clone(), said.start, said.end, said.text.clone(), said.name.clone())).collect();
        // What's not sorted into topics yet carries on the topic before it, so a paragraph isn't split until
        // it's known that the topic changed.
        let topic = |start: f64| state.asked.contains(&Key::from(start)).then(|| state.topics.of.get(&Key::from(start)).copied());
        transcripts::sorted_paragraphs(self.started, &lines, topic)
    }

    /// (clock time, who's name, text): each person's consecutive stretches on one topic run together.
    pub fn paragraphs(&self) -> Vec<transcripts::Paragraph> {
        self.sorted(&self.state.lock().unwrap()).into_iter().map(|p| (p.clock, p.who, p.text)).collect()
    }

    pub fn topics(&self) -> Topics {
        self.state.lock().unwrap().topics.clone()
    }

    pub fn summary(&self) -> Summary {
        self.state.lock().unwrap().summary.clone()
    }

    /// (topics, each paragraph's topic by its place, [[who started each topic, who else spoke on it]]).
    pub fn topic_view(&self) -> (Topics, Vec<(usize, usize)>, Vec<Vec<String>>) {
        let state = self.state.lock().unwrap();
        let marks = self.sorted(&state).iter().enumerate().filter_map(|(i, p)| Some((i, p.topic?))).collect();
        (state.topics.clone(), marks, state.topics.people(&Self::lines_of(&state)))
    }

    /// Its transcript has been deleted (while its final pass was waiting, or being done): it isn't saved again.
    pub fn set_deleted(&self) {
        self.state.lock().unwrap().deleted = true;
    }

    pub fn save(&self) {
        let _one_at_a_time = self.saving.lock().unwrap();
        let (text, topics, summary) = {
            let state = self.state.lock().unwrap();
            if state.deleted {
                return;
            }
            let sorted = self.sorted(&state);
            let paragraphs: Vec<transcripts::Paragraph> = sorted.iter().map(|p| (p.clock.clone(), p.who.clone(), p.text.clone())).collect();
            let found = state.topics.data();
            let listed = found["topics"].as_array().cloned().unwrap_or_default();
            let people = state.topics.people(&Self::lines_of(&state));
            let text = transcripts::markdown(
                self.started, self.now(), Local::now().naive_local(), &state.summary.text, &listed, &people, &paragraphs,
            );
            // (saved by paragraph: a saved transcript has no stretches)
            let marks: Vec<Value> = sorted.iter().enumerate().filter_map(|(i, p)| Some(json!([i, p.topic?]))).collect();
            let mut topics = found;
            topics["of"] = json!(marks);
            let kept = !state.summary.text.is_empty() || state.summary.waiting.is_some();
            (text, (!state.topics.topics.is_empty()).then_some(topics), kept.then(|| state.summary.data()))
        };
        let mut written = store::write_text(&self.path, &text);
        if let Some(topics) = topics {
            written = written.and(store::write_json(&transcripts::topics_file(&self.path), &topics, false));
        }
        match summary {
            Some(summary) => written = written.and(store::write_json(&transcripts::summary_file(&self.path), &summary, false)),
            None => drop(std::fs::remove_file(transcripts::summary_file(&self.path))), // (one only there to say it was waiting)
        }
        if self.voices && remembered::remembering(&self.data) {
            // so its voices can be named, and remembered, later
            let prints: serde_json::Map<String, Value> = self.call.voiceprints().into_iter().map(|(label, print)| (label, json!(print))).collect();
            written = written.and(store::write_json(&transcripts::voiceprints(&self.path), &Value::Object(prints), false));
        }
        if let Err(err) = written {
            crate::log!("transcript: couldn't save {}: {err}", self.path.display());
        }
    }

    /// Stop recording, transcribe what's left and save it, then on_done(kept), on a thread of its own. If nothing
    /// was heard, nothing is kept: the transcript and its recordings are deleted. Otherwise its final pass is
    /// still to do (final_pass): it's saved as waiting for it, so it's done even if Dictate quits first.
    pub fn stop(self: &Arc<Self>, on_done: impl FnOnce(bool) + Send + 'static) {
        self.state.lock().unwrap().stopped = true;
        let session = self.clone();
        std::thread::spawn(move || {
            for source in session.sources.lock().unwrap().iter() {
                source.stop(); // its last stretches reach the call,
            }
            session.call.end(); // and the speakers' still to be split between voices are
            session.gpu.keep(false);
            let kept = {
                let mut state = session.state.lock().unwrap();
                state.unsaved = false;
                if !state.said.is_empty() && state.summary.waiting.is_none() {
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
                    state.summary.waiting = Some(now.as_secs_f64());
                }
                !state.said.is_empty()
            };
            if kept {
                session.save();
            } else {
                session.set_deleted();
                transcripts::Folders { transcripts: session.folder.clone(), mixes: transcripts::mixes() }.delete(&session.path);
            }
            (session.tell)(Happened::Changed);
            on_done(kept);
        });
    }

    /// Once it's stopped: sort what's left into topics, merge any that are one subject, and write the final
    /// summary. Returns once it's done (slow: on a thread of the caller's). On the larger model on the GPU,
    /// unless that's busy and you've said not to wait for it (waiting.rs).
    pub fn final_pass(&self) {
        self.sort_topics();
        self.merge_topics();
        self.summarise(true);
        self.state.lock().unwrap().summary.waiting = None;
        self.save();
        (self.tell)(Happened::Changed);
    }

    // --- topics and the summary ---
    fn ask(self: &Arc<Self>, what: impl FnOnce(&Session) + Send + 'static) {
        self.state.lock().unwrap().asking = true;
        let session = self.clone();
        std::thread::spawn(move || {
            what(&session);
            session.state.lock().unwrap().asking = false;
        });
    }

    fn tick(self: &Arc<Self>) {
        let (now, slow, gpu) = (self.now(), self.gpu.mode().as_deref() == Some("cpu"), self.gpu.mode().as_deref() == Some("gpu"));
        let state = self.state.lock().unwrap();
        if state.stopped {
            return;
        }
        let lines = Self::lines_of(&state);
        let unsorted: Vec<Line> = lines.iter().filter(|line| !state.asked.contains(&line.key)).cloned().collect();
        let (asking, merge_due) = (state.asking, now - state.last_merge >= crate::pace::pace().topics_merge);
        let topics_due = topics::due(&unsorted, now - state.last_topics, slow);
        // (slices on the GPU only: the smaller model's would be rough, and they can wait for the final pass)
        let slice = if gpu { state.summary.slice_due(&lines) } else { None };
        let summary_due = state.summary.due(&lines, now - state.last_summary, slow);
        // (merging is only asked of the larger model, and with enough topics: otherwise it's put off till it's
        // next due, without the model being "asked" at all, which would keep the switch back to the GPU waiting)
        let merge_now = merge_due && !asking && !topics_due && state.topics.topics.len() >= topics::MERGE_FROM && gpu;
        drop(state);
        if merge_due && !asking && !topics_due && !merge_now {
            self.state.lock().unwrap().last_merge = now;
        }
        let merge_due = merge_now;
        if asking {
        } else if topics_due {
            self.ask(|session| {
                session.sort_topics();
            });
        } else if merge_due {
            self.ask(|session| {
                session.merge_topics();
            });
        } else if let Some(part) = slice {
            self.ask(move |session| session.summarise_slice(&part));
        } else if summary_due {
            self.ask(|session| {
                session.summarise(false);
            });
        }
        self.back_to_gpu();
    }

    /// With the smaller model on the CPU (the GPU was busy), switch to the larger one on the GPU once it's been
    /// free for a while (not just a game's loading screen), between topic updates and dictations.
    fn back_to_gpu(self: &Arc<Self>) {
        let on_cpu = self.gpu.mode().as_deref() == Some("cpu");
        let mut state = self.state.lock().unwrap();
        if !on_cpu || state.asking {
            state.gpu_free_for = 0.0;
            return;
        }
        state.gpu_free_for = if self.gpu.ok() { state.gpu_free_for + crate::pace::pace().topics_tick } else { 0.0 };
        if state.gpu_free_for >= crate::pace::pace().topics_free_for {
            state.gpu_free_for = 0.0;
            drop(state);
            self.ask(|session| {
                session.gpu.to_gpu(); // (no topics while it loads)
                (session.tell)(Happened::Changed);
            });
        }
    }

    /// Ask the model for the topics of what hasn't been sorted yet, then save them. False if there was nothing
    /// to sort.
    fn sort_topics(&self) -> bool {
        let (new, before, found) = {
            let mut state = self.state.lock().unwrap();
            let lines = Self::lines_of(&state);
            let (before, new): (Vec<Line>, Vec<Line>) = lines.into_iter().partition(|line| state.asked.contains(&line.key));
            if new.is_empty() {
                return false;
            }
            state.asked.extend(new.iter().map(|line| line.key));
            state.last_topics = self.now();
            (new, before, state.topics.clone())
        };
        let answer = found.ask(self.model.as_ref(), &new, &before);
        let on_cpu = self.model.mode().as_deref() == Some("cpu");
        let mut state = self.state.lock().unwrap();
        if on_cpu {
            state.topics.small = true;
        }
        let changed = match answer {
            Ok((reply, n)) => {
                for line in &new[n.min(new.len())..] {
                    state.asked.remove(&line.key); // (those that didn't fit: next time)
                }
                state.topics.apply(&new[..n.min(new.len())], &reply)
            }
            Err(err) => {
                crate::log!("topics: couldn't ask the model: {err}");
                for line in &new {
                    state.asked.remove(&line.key); // try again next time
                }
                false
            }
        };
        drop(state);
        if changed {
            self.save();
            (self.tell)(Happened::Changed);
        }
        true
    }

    /// Ask the larger model which topics turned out to be one subject, and merge them. False if it isn't asked
    /// (too few topics, or the smaller model's loaded).
    fn merge_topics(&self) -> bool {
        let found = {
            let mut state = self.state.lock().unwrap();
            state.last_merge = self.now();
            state.topics.clone()
        };
        if found.topics.len() < topics::MERGE_FROM || self.model.mode().as_deref() != Some("gpu") {
            return false;
        }
        match found.merge_ask(self.model.as_ref()) {
            Ok(reply) => {
                if self.state.lock().unwrap().topics.merge_apply(&reply) {
                    self.save();
                    (self.tell)(Happened::Changed);
                }
            }
            Err(err) => crate::log!("topics: couldn't ask the model: {err}"),
        }
        true
    }

    /// Ask the model for the summary, updated with what's been said since (or, last, the final pass), then save
    /// it. False if there's nothing to summarise.
    fn summarise(&self, last: bool) -> bool {
        let (lines, summary, found) = {
            let mut state = self.state.lock().unwrap();
            let lines = Self::lines_of(&state);
            if lines.is_empty() || (!last && state.summary.new(&lines).is_empty()) {
                return false;
            }
            state.last_summary = self.now();
            (lines, state.summary.clone(), state.topics.clone())
        };
        let answer = if last {
            summary.ask_final(self.model.as_ref(), &lines).map(|(reply, slices)| (reply, Some(slices)))
        } else {
            summary.ask(self.model.as_ref(), &lines, &found).map(|reply| (reply, None))
        };
        match answer {
            Ok((reply, slices)) => {
                if self.state.lock().unwrap().summary.take(&reply, &lines, last, slices) {
                    self.save();
                    (self.tell)(Happened::Changed);
                }
            }
            Err(err) => crate::log!("summary: couldn't ask the model: {err}"),
        }
        true
    }

    /// Ask the model for the summary of one slice of the conversation (its lines), and keep it, for the final
    /// summary.
    fn summarise_slice(&self, part: &[Line]) {
        let summary = self.state.lock().unwrap().summary.clone();
        match summary.ask_slice(self.model.as_ref(), part) {
            Ok(text) if !text.is_empty() => {
                self.state.lock().unwrap().summary.take_slice(part, &text);
                self.save();
            }
            Ok(_) => {}
            Err(err) => crate::log!("summary: couldn't summarise a slice: {err}"),
        }
    }
}

impl crate::waiting::Call for Session {
    fn final_pass(&self) {
        Session::final_pass(self);
    }

    fn deleted(&self) {
        self.set_deleted();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::Wrong;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Nothing;

    impl Source for Nothing {
        fn hush(&self, _on: bool) {}
        fn stop(&self) {}
    }

    /// No microphone, no speakers: the test says what's heard (Call::say).
    struct Told;

    impl Sources for Told {
        fn open(
            &self, _who: &'static str, _path: &Path, _mic: Option<&str>, _call: &Arc<Call>,
            _events: Box<dyn Fn(record::Event) + Send>,
        ) -> io::Result<Arc<dyn Source>> {
            Ok(Arc::new(Nothing))
        }

        fn models(&self) -> Arc<dyn Fn() -> Arc<Models> + Send + Sync> {
            Arc::new(|| unreachable!("nothing here needs the models"))
        }

        fn voices(&self) -> bool {
            true
        }

        fn segmenter(&self) -> bool {
            true
        }
    }

    /// A model that sorts everything into one topic, and summarises as "It was said."
    struct Canned;

    impl Model for Canned {
        fn chat(&self, _system: &str, _user: &str, _max: u64, _temperature: f64, schema: Option<&Value>, _timeout: Duration, _hold: bool) -> Result<String, Wrong> {
            Ok(match schema {
                Some(_) => json!({"topics": [{"topic": 0, "title": "The plan", "said": "Shipping on Monday.", "lines": [1]}]}).to_string(),
                None => "## Summary\n- It was said.".into(),
            })
        }

        fn fits(&self, _system: &str, _user: &str, _max: u64) -> Result<bool, Wrong> {
            Ok(true)
        }

        fn mode(&self) -> Option<String> {
            Some("gpu".into())
        }
    }

    #[derive(Default)]
    struct Card {
        kept: AtomicBool,
    }

    impl Gpu for Card {
        fn ok(&self) -> bool {
            true
        }
        fn present(&self) -> bool {
            true
        }
        fn mode(&self) -> Option<String> {
            Some("gpu".into())
        }
        fn keep(&self, on: bool) {
            self.kept.store(on, Ordering::Relaxed);
        }
        fn to_gpu(&self) {}
        fn warm(&self) {}
    }

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("dictate-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn started(data: &Path) -> (Arc<Session>, Arc<Card>, Arc<Mutex<Vec<Happened>>>) {
        let (card, happened) = (Arc::new(Card::default()), Arc::new(Mutex::new(Vec::new())));
        let told = happened.clone();
        let session = Session::start(data, &data.join("transcripts"), None, Arc::new(Told), Arc::new(Canned), card.clone(), move |what| {
            told.lock().unwrap().push(what)
        });
        (session.unwrap(), card, happened)
    }

    fn eventually(what: impl Fn() -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        while !what() {
            assert!(Instant::now() < until, "never happened");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn voice(n: usize) -> Vec<f64> {
        let mut print = vec![0.0; 192];
        print[n] = 1.0;
        print
    }

    #[test]
    fn what_is_heard_is_saved_as_paragraphs_by_who_said_it() {
        let data = folder("heard");
        let (session, card, _) = started(&data);
        assert!(card.kept.load(Ordering::Relaxed)); // the model, kept loaded for the call
        session.call().say("them", 0.0, 3.0, "Shall we start?", Some(voice(0)));
        session.call().say("them", 3.5, 6.5, "Yes, let's.", Some(voice(1)));
        session.call().say("me", 7.0, 8.0, "Great.", None);
        eventually(|| std::fs::read_to_string(&session.path).is_ok_and(|text| text.contains("Great.")));
        let text = std::fs::read_to_string(&session.path).unwrap();
        assert!(text.contains("Speaker 1:** Shall we start?") && text.contains("Speaker 2:** Yes, let's.") && text.contains("Me:** Great."), "{text}");
        assert_eq!(session.paragraphs().len(), 3);
        assert!(session.quiet_for() < 5.0);

        let (name, _) = session.rename("Speaker 2", "Sarah: ").unwrap(); // (a name can't have what Markdown would take)
        assert_eq!(name, "Sarah");
        eventually(|| std::fs::read_to_string(&session.path).is_ok_and(|text| text.contains("Sarah:** Yes, let's.")));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn stopped_with_nothing_heard_nothing_is_kept() {
        let data = folder("nothing");
        let (session, card, _) = started(&data);
        assert!(session.path.exists());
        let (done, kept) = channel();
        session.stop(move |kept| done.send(kept).unwrap());
        assert!(!kept.recv_timeout(Duration::from_secs(5)).unwrap());
        assert!(!session.path.exists() && !card.kept.load(Ordering::Relaxed));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn stopped_it_waits_for_its_final_pass_which_sorts_topics_and_writes_the_summary() {
        let data = folder("final");
        let (session, _, happened) = started(&data);
        session.call().say("me", 0.0, 3.0, "So the plan is to ship on Monday.", None);
        eventually(|| !session.kept().is_empty());
        let (done, kept) = channel();
        session.stop(move |kept| done.send(kept).unwrap());
        assert!(kept.recv_timeout(Duration::from_secs(5)).unwrap());
        assert!(session.summary().waiting.is_some()); // saved as waiting for it
        assert!(transcripts::summary_file(&session.path).exists());

        session.final_pass();
        let text = std::fs::read_to_string(&session.path).unwrap();
        assert!(text.contains("It was said.") && text.contains("The plan"), "{text}");
        assert!(session.summary().waiting.is_none() && session.topics().topics.len() == 1);
        assert_eq!(session.topic_view().1, vec![(0, 0)]); // its one paragraph, in its one topic
        assert!(happened.lock().unwrap().contains(&Happened::Changed));
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn lost_sound_is_said_at_five_seconds_then_each_time_it_doubles() {
        let data = folder("lost");
        let (session, _, happened) = started(&data);
        let said = || happened.lock().unwrap().iter().filter(|what| matches!(what, Happened::Lost(_))).cloned().collect::<Vec<_>>();
        session.recorded(record::Event::Lost(2.0));
        assert!(said().is_empty());
        session.recorded(record::Event::Lost(4.0));
        assert_eq!(said(), vec![Happened::Lost(6.0)]);
        session.recorded(record::Event::Lost(4.0));
        assert_eq!(said().len(), 1); // (10 s: not twice as much yet)
        session.recorded(record::Event::Lost(3.0));
        assert_eq!(said(), vec![Happened::Lost(6.0), Happened::Lost(13.0)]);
        session.recorded(record::Event::Gone);
        session.recorded(record::Event::Gone);
        assert_eq!(happened.lock().unwrap().iter().filter(|what| **what == Happened::Gone).count(), 1);
        std::fs::remove_dir_all(data).unwrap();
    }
}
