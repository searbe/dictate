//! The final passes of stopped calls (their last topics and final summary), waiting for the graphics card: the
//! larger model there is the careful one, and the smaller one on the CPU is rough, slow, and in the way of a game.
//! So once a call stops, its final pass waits until the GPU has been free for FREE_FOR seconds (not just a game's
//! loading screen), unless it already is (or there isn't one); meanwhile the capsule shows a sand timer, and
//! clicking it asks whether to use the CPU instead. One at a time, oldest first.
//!
//! A call's final pass is saved as waiting (in its summary's file) as soon as it stops, so one Dictate quit
//! before doing is done the next time it starts: from the saved transcript (Saved::final_summary: its summary
//! only, its topics are left as they were).
//!
//! What the passes are and where the model runs are given to it: Gpu (the graphics card and the model's
//! server), Call (a stopped call Dictate still has) and Saved (the transcripts on disk).
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::NaiveDateTime;

pub const TICK: f64 = 5.0; // seconds between checks for whether the GPU has come free (the topics' tick)
pub const FREE_FOR: f64 = 15.0; // seconds the GPU must be free before a final pass starts on it
const STAMP: &str = "%Y-%m-%d %H.%M.%S"; // a transcript's file name: when it started

/// What's shown about the wait: the HUD beside the capsule (its title, question and buttons), see also
/// status(), explanation() and line().
pub const POPUP: &str = "Waiting for the graphics card";
pub const QUESTION: &str = "Summarise on the CPU now instead? It's slower, and a little rougher.";
pub const USE_CPU: &str = "Use the CPU";
pub const KEEP_WAITING: &str = "Keep waiting";

/// The graphics card, and the model's server, as much as waiting needs of them.
pub trait Gpu: Send + Sync {
    /// Whether the larger model would fit on the GPU now (enough VRAM free, and not busy).
    fn ok(&self) -> bool;
    /// Whether there's a GPU the larger model could use, when it's free (else it's always the CPU).
    fn present(&self) -> bool;
    /// Where the model is loaded: "gpu", "cpu", or None.
    fn mode(&self) -> Option<String>;
    /// Keep the server loaded (true) until as many keep(false).
    fn keep(&self, on: bool);
    /// The smaller model is loaded on the CPU: load the larger one on the GPU instead, if nothing's being
    /// refined (slow).
    fn to_gpu(&self);
    /// Nothing is loaded: start the larger model on the GPU (without holding it for a dictation).
    fn warm(&self);
}

/// A stopped call Dictate still has.
pub trait Call: Send + Sync {
    /// Do its final pass (its last topics and final summary), and save them: returns once it's done.
    fn final_pass(&self);
    /// Its transcript has been deleted: it mustn't be saved again.
    fn deleted(&self);
}

/// The saved transcripts.
pub trait Saved: Send + Sync {
    /// Write the final summary of the saved transcript at path, from what's saved. Err: why it couldn't.
    fn final_summary(&self, path: &Path) -> Result<(), String>;
    /// Mark the saved transcript's final pass done (if the transcript is still there, and it was waiting).
    fn clear(&self, path: &Path);
}

/// A call's final pass: path, its transcript; since: when it started waiting (seconds since 1970); call: the
/// call, while Dictate has it (else it's done from what's saved).
#[derive(Clone)]
pub struct Job {
    pub path: PathBuf,
    pub since: f64,
    call: Option<Arc<dyn Call>>,
}

/// What a saved transcript's summary says of its final pass, while it isn't done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    Waiting, // (with Use the CPU beside it)
    Writing,
}

impl Pending {
    pub fn text(self) -> &'static str {
        match self {
            Pending::Waiting => "Waiting for the graphics card to write the final summary.",
            Pending::Writing => "Writing the final summary…",
        }
    }
}

struct State {
    jobs: Vec<Job>,       // waiting, oldest first
    running: Option<Job>, // the one being done
    cpu: bool,            // you said not to wait for the GPU
    free_for: f64,        // seconds the GPU has been free
}

/// The final passes waiting (jobs(), oldest first, not counting the one being done: running()). on_change()
/// when that changes: on whichever thread changed it.
pub struct Waiting {
    gpu: Arc<dyn Gpu>,
    saved: Arc<dyn Saved>,
    clock: Box<dyn Fn() -> f64 + Send + Sync>,
    on_change: Box<dyn Fn() + Send + Sync>,
    state: Mutex<State>,
    me: Weak<Waiting>,
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |since| since.as_secs_f64())
}

impl Waiting {
    /// left: [(since, path)], the saved transcripts whose final pass is still to do (left by the last time
    /// Dictate ran), oldest first. Nothing happens until start().
    pub fn new(
        gpu: Arc<dyn Gpu>, saved: Arc<dyn Saved>, left: Vec<(f64, PathBuf)>, on_change: Box<dyn Fn() + Send + Sync>,
    ) -> Arc<Waiting> {
        Waiting::with_clock(gpu, saved, left, on_change, Box::new(now))
    }

    /// As new(), telling the time (seconds since 1970) from clock: the tests have their own.
    pub fn with_clock(
        gpu: Arc<dyn Gpu>, saved: Arc<dyn Saved>, left: Vec<(f64, PathBuf)>, on_change: Box<dyn Fn() + Send + Sync>,
        clock: Box<dyn Fn() -> f64 + Send + Sync>,
    ) -> Arc<Waiting> {
        let jobs: Vec<Job> = left.into_iter().map(|(since, path)| Job { path, since, call: None }).collect();
        if !jobs.is_empty() {
            let names: Vec<String> = jobs.iter().map(|job| name(&job.path)).collect();
            crate::log!("waiting: final passes waiting from before: {}", names.join(", "));
        }
        let state = Mutex::new(State { jobs, running: None, cpu: false, free_for: 0.0 });
        Arc::new_cyclic(|me| Waiting { gpu, saved, clock, on_change, state, me: me.clone() })
    }

    /// Check every TICK from now on (on a thread of its own, for as long as this is kept); first, if any were
    /// left from before, say so (on_change) and check at once.
    pub fn start(&self) {
        if !self.jobs().is_empty() {
            (self.on_change)();
            self.check();
        }
        let me = self.me.clone();
        let ticking = std::thread::Builder::new().name("waiting".into()).spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs_f64(crate::pace::pace().topics_tick));
                let Some(me) = me.upgrade() else { return };
                me.check();
            }
        });
        if let Err(err) = ticking {
            crate::log!("waiting: couldn't start checking the graphics card: {err}");
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Those waiting, oldest first (not the one being done).
    pub fn jobs(&self) -> Vec<Job> {
        self.state().jobs.clone()
    }

    /// The one being done, if any.
    pub fn running(&self) -> Option<Job> {
        self.state().running.clone()
    }

    /// A call has just stopped: its final pass is to do. path: its transcript; since: when it started waiting,
    /// if that's been saved (else now).
    pub fn add(&self, path: &Path, since: Option<f64>, call: Arc<dyn Call>) {
        let since = since.unwrap_or_else(|| (self.clock)());
        self.state().jobs.push(Job { path: path.to_path_buf(), since, call: Some(call) });
        self.check();
        if !self.jobs().is_empty() {
            crate::log!("waiting: final pass of {}: waiting for the graphics card", name(path));
            (self.on_change)();
        }
    }

    /// The saved transcript at path needs its summary written again (part of it's been deleted).
    pub fn add_saved(&self, path: &Path) {
        let since = (self.clock)();
        self.state().jobs.push(Job { path: path.to_path_buf(), since, call: None });
        self.check();
        (self.on_change)();
    }

    /// Its transcript has been deleted: nothing to do for it (and the one being done mustn't save it again).
    pub fn forget(&self, path: &Path) {
        let gone: Vec<Job> = {
            let mut state = self.state();
            let mut gone: Vec<Job> = state.jobs.iter().filter(|job| job.path == path).cloned().collect();
            gone.extend(state.running.iter().filter(|job| job.path == path).cloned());
            state.jobs.retain(|job| job.path != path);
            gone
        };
        for call in gone.iter().filter_map(|job| job.call.as_ref()) {
            call.deleted();
        }
        (self.on_change)();
    }

    /// Don't wait for the GPU: do those waiting now, wherever the model is (the CPU, while the GPU's busy).
    pub fn use_cpu(&self) {
        crate::log!("waiting: final passes: not waiting for the graphics card ({})", self.jobs().len());
        self.state().cpu = true;
        self.check();
    }

    /// Seconds a job has been waiting.
    pub fn waited(&self, job: &Job) -> f64 {
        (self.clock)() - job.since
    }

    /// Those waiting, as the HUD lists them: when each call started, and the seconds it has waited.
    pub fn calls(&self) -> Vec<(NaiveDateTime, f64)> {
        self.jobs().iter().filter_map(|job| Some((started(&job.path)?, self.waited(job)))).collect()
    }

    /// What the summary of the saved transcript at path says of its final pass: waiting, being written, or None.
    pub fn pending(&self, path: &Path) -> Option<Pending> {
        let state = self.state();
        if state.jobs.iter().any(|job| job.path == path) {
            Some(Pending::Waiting)
        } else if state.running.as_ref().is_some_and(|job| job.path == path) {
            Some(Pending::Writing)
        } else {
            None
        }
    }

    /// Every TICK (and whenever something's added or done): how long the GPU's been free, and whether to start
    /// the next.
    pub fn check(&self) {
        let ok = self.gpu.ok();
        let (free_for, cpu) = {
            let mut state = self.state();
            state.free_for = if ok { state.free_for + crate::pace::pace().topics_tick } else { 0.0 };
            if state.running.is_some() || state.jobs.is_empty() {
                return;
            }
            (state.free_for, state.cpu)
        };
        let gpu = self.gpu.mode().as_deref() == Some("gpu") || (ok && free_for >= crate::pace::pace().topics_free_for);
        if !(gpu || cpu || !self.gpu.present()) {
            return;
        }
        let job = {
            let mut state = self.state();
            if state.running.is_some() || state.jobs.is_empty() {
                return; // (another check started it meanwhile)
            }
            let job = state.jobs.remove(0);
            state.running = Some(job.clone());
            job
        };
        self.begin(job, gpu);
    }

    fn begin(&self, job: Job, gpu: bool) {
        self.gpu.keep(true);
        (self.on_change)();
        let Some(me) = self.me.upgrade() else { return };
        let work = job.clone();
        let doing = std::thread::Builder::new().name("final pass".into()).spawn(move || {
            let mode = me.gpu.mode();
            if gpu && mode.as_deref() == Some("cpu") {
                me.gpu.to_gpu(); // (if a dictation's using the smaller one, the job uses it too)
            } else if gpu && mode.is_none() {
                me.gpu.warm();
            }
            match &work.call {
                Some(call) => call.final_pass(),
                None => {
                    if let Err(err) = me.saved.final_summary(&work.path) {
                        // (it's marked done all the same, in done(): not tried again and again)
                        crate::log!("summary: couldn't write the final summary of {}: {err}", name(&work.path));
                    }
                }
            }
            me.done(&work);
        });
        if let Err(err) = doing {
            crate::log!("waiting: couldn't start the final pass of {}: {err}", name(&job.path));
            self.done(&job);
        }
    }

    fn done(&self, job: &Job) {
        self.gpu.keep(false);
        if job.call.is_none() {
            self.saved.clear(&job.path);
        }
        {
            let mut state = self.state();
            state.running = None;
            if state.jobs.is_empty() {
                state.cpu = false;
            }
        }
        crate::log!("waiting: final pass of {}: done", name(&job.path));
        (self.on_change)();
        self.check();
    }
}

fn name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// When the call of the transcript at path started (its file's name says), or None if it isn't a transcript's.
pub fn started(path: &Path) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(&path.file_stem()?.to_string_lossy(), STAMP).ok()
}

/// What Dictate's doing, for the tray icon's tooltip, while n final passes wait and no call is being transcribed.
pub fn status(n: usize) -> String {
    format!("Waiting for the graphics card to summarise {n} call{}", if n > 1 { "s" } else { "" })
}

/// The HUD's first paragraph, for n calls waiting.
pub fn explanation(n: usize) -> String {
    let which = if n == 1 { "this call".to_string() } else { format!("these {n} calls") };
    format!(
        "The final summary of {which} is written on the graphics card, which is busy. It's done as soon as the \
         graphics card is free."
    )
}

/// The HUD's line for a call that started at when and has waited seconds.
pub fn line(when: NaiveDateTime, seconds: f64) -> String {
    format!("•  The call at {} on {}: waiting {}", when.format("%H:%M"), when.format("%a %-d %b"), how_long(seconds))
}

/// How long, as "12 min 40 s" (or "40 s", or "1 h 05 min").
pub fn how_long(seconds: f64) -> String {
    let whole = seconds.max(0.0) as u64;
    let (h, m, sec) = (whole / 3600, whole / 60 % 60, whole % 60);
    if h > 0 {
        format!("{h} h {m:02} min")
    } else if m > 0 {
        format!("{m} min {sec} s")
    } else {
        format!("{sec} s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Instant;

    /// A stand-in for the graphics card and the model's server: what was asked of it, in order.
    struct Card {
        ok: AtomicBool,
        present: AtomicBool,
        mode: Mutex<Option<String>>,
        did: Mutex<Vec<String>>,
    }

    impl Card {
        fn new(ok: bool, mode: Option<&str>) -> Arc<Card> {
            let (ok, present) = (AtomicBool::new(ok), AtomicBool::new(true));
            Arc::new(Card { ok, present, mode: Mutex::new(mode.map(String::from)), did: Mutex::new(Vec::new()) })
        }

        fn did(&self) -> Vec<String> {
            self.did.lock().unwrap().clone()
        }
    }

    impl Gpu for Card {
        fn ok(&self) -> bool {
            self.ok.load(Ordering::SeqCst)
        }
        fn present(&self) -> bool {
            self.present.load(Ordering::SeqCst)
        }
        fn mode(&self) -> Option<String> {
            self.mode.lock().unwrap().clone()
        }
        fn keep(&self, on: bool) {
            self.did.lock().unwrap().push(if on { "keep" } else { "release" }.into());
        }
        fn to_gpu(&self) {
            self.did.lock().unwrap().push("to_gpu".into());
            *self.mode.lock().unwrap() = Some("gpu".into());
        }
        fn warm(&self) {
            self.did.lock().unwrap().push("warm".into());
            *self.mode.lock().unwrap() = Some("gpu".into());
        }
    }

    /// A stand-in for the saved transcripts: which were summarised and cleared, in order.
    #[derive(Default)]
    struct Files {
        did: Mutex<Vec<String>>,
        fails: AtomicBool,
    }

    impl Files {
        fn did(&self) -> Vec<String> {
            self.did.lock().unwrap().clone()
        }
    }

    impl Saved for Files {
        fn final_summary(&self, path: &Path) -> Result<(), String> {
            self.did.lock().unwrap().push(format!("summarise {}", name(path)));
            if self.fails.load(Ordering::SeqCst) { Err("the model's answer isn't a summary".into()) } else { Ok(()) }
        }
        fn clear(&self, path: &Path) {
            self.did.lock().unwrap().push(format!("clear {}", name(path)));
        }
    }

    /// A stand-in for a stopped call: its final pass takes until it's let go (if it has a gate).
    struct Stopped {
        name: &'static str,
        gate: Mutex<Option<Receiver<()>>>,
        did: Arc<Mutex<Vec<String>>>,
    }

    impl Call for Stopped {
        fn final_pass(&self) {
            self.did.lock().unwrap().push(format!("begin {}", self.name));
            if let Some(gate) = self.gate.lock().unwrap().as_ref() {
                let _ = gate.recv();
            }
            self.did.lock().unwrap().push(format!("end {}", self.name));
        }
        fn deleted(&self) {
            self.did.lock().unwrap().push(format!("deleted {}", self.name));
        }
    }

    struct World {
        card: Arc<Card>,
        files: Arc<Files>,
        changes: Arc<AtomicUsize>,
        clock: Arc<Mutex<f64>>,
        calls: Arc<Mutex<Vec<String>>>,
        waiting: Arc<Waiting>,
    }

    impl World {
        fn new(card: Arc<Card>, left: Vec<(f64, PathBuf)>) -> World {
            let (files, changes) = (Arc::new(Files::default()), Arc::new(AtomicUsize::new(0)));
            let clock = Arc::new(Mutex::new(1000.0));
            let (changed, time) = (changes.clone(), clock.clone());
            let waiting = Waiting::with_clock(
                card.clone(), files.clone(), left,
                Box::new(move || { changed.fetch_add(1, Ordering::SeqCst); }),
                Box::new(move || *time.lock().unwrap()),
            );
            World { card, files, changes, clock, calls: Arc::new(Mutex::new(Vec::new())), waiting }
        }

        /// A call that has just stopped; with gated, its final pass takes until the sender is used or dropped.
        fn call(&self, name: &'static str, gated: bool) -> (Arc<Stopped>, Option<Sender<()>>) {
            let (open, gate) = channel();
            let gate = Mutex::new(gated.then_some(gate));
            (Arc::new(Stopped { name, gate, did: self.calls.clone() }), gated.then_some(open))
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        fn idle(&self) -> bool {
            self.waiting.running().is_none() && self.waiting.jobs().is_empty()
        }
    }

    fn eventually(what: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !what() {
            assert!(Instant::now() < deadline, "it never happened");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn md(name: &str) -> PathBuf {
        PathBuf::from(format!("/nowhere/transcripts/{name}.md"))
    }

    const MON: &str = "2026-10-19 10.00.00";
    const TUE: &str = "2026-10-20 16.30.00";

    #[test]
    fn with_the_graphics_card_busy_the_final_pass_waits_until_it_has_been_free_a_while() {
        let world = World::new(Card::new(false, None), Vec::new());
        let (call, _) = world.call("mon", false);

        world.waiting.add(&md(MON), None, call);
        world.waiting.check();

        assert_eq!(world.waiting.jobs().len(), 1);
        assert!(world.waiting.running().is_none() && world.calls().is_empty());
        assert_eq!(status(world.waiting.jobs().len()), "Waiting for the graphics card to summarise 1 call");
        assert_eq!(world.waiting.pending(&md(MON)), Some(Pending::Waiting));
        assert!(world.changes.load(Ordering::SeqCst) >= 1);

        world.card.ok.store(true, Ordering::SeqCst);
        world.waiting.check(); // free for 5 s
        world.waiting.check(); // 10 s: it may only be a game's loading screen
        assert!(world.waiting.running().is_none() && world.calls().is_empty());
        world.waiting.check(); // 15 s

        eventually(|| world.idle());
        assert_eq!(world.calls(), ["begin mon", "end mon"]);
        assert_eq!(world.card.did(), ["keep", "warm", "release"]); // (on the GPU: nothing was loaded)
        assert_eq!(world.files.did(), [] as [&str; 0]); // (the call saves its own)
        assert_eq!(world.waiting.pending(&md(MON)), None);
    }

    #[test]
    fn the_graphics_card_getting_busy_again_starts_the_count_again() {
        let world = World::new(Card::new(true, None), Vec::new());
        let (call, _) = world.call("mon", false);
        world.waiting.add(&md(MON), None, call); // free for 5 s
        world.waiting.check(); // 10 s

        world.card.ok.store(false, Ordering::SeqCst);
        world.waiting.check();
        world.card.ok.store(true, Ordering::SeqCst);
        world.waiting.check(); // 5 s
        world.waiting.check(); // 10 s

        assert!(world.waiting.running().is_none() && world.calls().is_empty());
        world.waiting.check(); // 15 s
        eventually(|| world.idle());
    }

    #[test]
    fn with_the_model_already_on_the_graphics_card_it_does_not_wait() {
        let world = World::new(Card::new(false, Some("gpu")), Vec::new()); // (busy: with the model itself)
        let (call, _) = world.call("mon", false);

        world.waiting.add(&md(MON), None, call);

        eventually(|| world.idle());
        assert_eq!(world.calls(), ["begin mon", "end mon"]);
        assert_eq!(world.card.did(), ["keep", "release"]);
    }

    #[test]
    fn the_smaller_model_on_the_cpu_is_swapped_for_the_larger_once_the_graphics_card_is_free() {
        let world = World::new(Card::new(true, Some("cpu")), Vec::new());
        let (call, _) = world.call("mon", false);
        world.waiting.add(&md(MON), None, call);
        world.waiting.check();

        world.waiting.check();

        eventually(|| world.idle());
        assert_eq!(world.card.did(), ["keep", "to_gpu", "release"]);
    }

    #[test]
    fn without_a_graphics_card_it_does_not_wait() {
        let card = Card::new(false, None);
        card.present.store(false, Ordering::SeqCst);
        let world = World::new(card, Vec::new());
        let (call, _) = world.call("mon", false);

        world.waiting.add(&md(MON), None, call);

        eventually(|| world.idle());
        assert_eq!(world.calls(), ["begin mon", "end mon"]);
        assert_eq!(world.card.did(), ["keep", "release"]); // (wherever the model is: nothing is moved)
    }

    #[test]
    fn use_the_cpu_does_those_waiting_now_and_the_next_call_waits_again() {
        let world = World::new(Card::new(false, None), Vec::new());
        let (mon, _) = world.call("mon", false);
        let (tue, _) = world.call("tue", false);
        world.waiting.add(&md(MON), None, mon);
        world.waiting.add(&md(TUE), None, tue);
        assert_eq!(world.waiting.jobs().len(), 2);

        world.waiting.use_cpu();

        eventually(|| world.idle());
        assert_eq!(world.calls(), ["begin mon", "end mon", "begin tue", "end tue"]);
        assert_eq!(world.card.did(), ["keep", "release", "keep", "release"]); // (not moved to the GPU)

        let (wed, _) = world.call("wed", false);
        world.waiting.add(&md("2026-10-21 09.00.00"), None, wed);
        world.waiting.check();
        assert_eq!(world.waiting.jobs().len(), 1);
        assert!(world.waiting.running().is_none());
    }

    #[test]
    fn they_are_done_one_at_a_time_oldest_first() {
        let world = World::new(Card::new(false, Some("gpu")), Vec::new());
        let (mon, let_mon_end) = world.call("mon", true);
        let (tue, let_tue_end) = world.call("tue", true);

        world.waiting.add(&md(MON), None, mon);
        world.waiting.add(&md(TUE), None, tue);
        world.waiting.check();

        eventually(|| world.calls() == ["begin mon"]);
        assert_eq!(world.waiting.running().map(|job| job.path), Some(md(MON)));
        assert_eq!(world.waiting.jobs().iter().map(|job| job.path.clone()).collect::<Vec<_>>(), [md(TUE)]);
        assert_eq!(world.waiting.pending(&md(MON)), Some(Pending::Writing));
        assert_eq!(world.waiting.pending(&md(TUE)), Some(Pending::Waiting));

        drop(let_mon_end);
        eventually(|| world.calls() == ["begin mon", "end mon", "begin tue"]);
        assert!(world.waiting.jobs().is_empty());
        drop(let_tue_end);
        eventually(|| world.idle());
    }

    #[test]
    fn a_final_pass_left_from_before_is_done_from_what_is_saved_when_dictate_starts_again() {
        let left = vec![(900.0, md(MON)), (950.0, md(TUE))];
        let world = World::new(Card::new(false, Some("gpu")), left);
        assert_eq!(world.waiting.jobs().len(), 2); // (the sand timer, from the start)
        assert!(world.files.did().is_empty());

        world.waiting.start();

        eventually(|| world.idle());
        let (mon, tue) = (format!("{MON}.md"), format!("{TUE}.md"));
        let expected =
            [format!("summarise {mon}"), format!("clear {mon}"), format!("summarise {tue}"), format!("clear {tue}")];
        assert_eq!(world.files.did(), expected);
        assert!(world.changes.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn one_left_from_before_keeps_waiting_while_the_graphics_card_is_busy() {
        let world = World::new(Card::new(false, None), vec![(900.0, md(MON))]);

        world.waiting.start();
        world.waiting.check();

        assert_eq!(world.waiting.jobs().len(), 1);
        assert!(world.files.did().is_empty());
        assert_eq!(world.waiting.waited(&world.waiting.jobs()[0]), 100.0); // (since the call stopped)
    }

    #[test]
    fn a_saved_summary_that_cannot_be_written_is_not_tried_again_and_again() {
        let world = World::new(Card::new(false, Some("gpu")), Vec::new());
        world.files.fails.store(true, Ordering::SeqCst);

        world.waiting.add_saved(&md(MON));

        eventually(|| world.idle());
        world.waiting.check();
        assert_eq!(world.files.did(), [format!("summarise {MON}.md"), format!("clear {MON}.md")]);
        assert_eq!(world.card.did(), ["keep", "release"]);
    }

    #[test]
    fn a_transcript_deleted_while_it_waits_stays_deleted() {
        let world = World::new(Card::new(false, None), Vec::new());
        let (call, _) = world.call("mon", false);
        world.waiting.add(&md(MON), None, call);
        let before = world.changes.load(Ordering::SeqCst);

        world.waiting.forget(&md(MON));
        world.card.ok.store(true, Ordering::SeqCst);
        for _ in 0..4 {
            world.waiting.check();
        }

        assert!(world.idle());
        assert_eq!(world.calls(), ["deleted mon"]); // (no final pass)
        assert!(world.changes.load(Ordering::SeqCst) > before); // (the sand timer goes)
        assert!(world.card.did().is_empty());
    }

    #[test]
    fn a_transcript_deleted_while_its_final_pass_is_done_is_told_not_to_save_it_again() {
        let world = World::new(Card::new(false, Some("gpu")), Vec::new());
        let (call, let_it_end) = world.call("mon", true);
        world.waiting.add(&md(MON), None, call);
        eventually(|| world.calls() == ["begin mon"]);

        world.waiting.forget(&md(MON));

        assert_eq!(world.calls(), ["begin mon", "deleted mon"]);
        drop(let_it_end);
        eventually(|| world.idle());
    }

    #[test]
    fn how_long_it_has_waited_counts_from_when_the_call_stopped() {
        let world = World::new(Card::new(false, None), Vec::new());
        let (mon, _) = world.call("mon", false);
        let (tue, _) = world.call("tue", false);
        world.waiting.add(&md(MON), Some(400.0), mon); // (saved with the call: it stopped a while ago)
        world.waiting.add(&md(TUE), None, tue);

        *world.clock.lock().unwrap() = 1075.0;

        let calls = world.waiting.calls();
        assert_eq!(calls.iter().map(|(_, waited)| *waited).collect::<Vec<_>>(), [675.0, 75.0]);
        assert_eq!(line(calls[0].0, calls[0].1), "•  The call at 10:00 on Mon 19 Oct: waiting 11 min 15 s");
        assert_eq!(line(calls[1].0, calls[1].1), "•  The call at 16:30 on Tue 20 Oct: waiting 1 min 15 s");
    }

    #[test]
    fn the_popup_says_what_is_waiting() {
        assert_eq!(status(1), "Waiting for the graphics card to summarise 1 call");
        assert_eq!(status(3), "Waiting for the graphics card to summarise 3 calls");
        assert!(explanation(1).starts_with("The final summary of this call is written on the graphics card"));
        assert!(explanation(2).starts_with("The final summary of these 2 calls is written"));
        assert_eq!([how_long(40.9), how_long(760.0), how_long(3900.0)], ["40 s", "12 min 40 s", "1 h 05 min"]);
        assert_eq!(Pending::Waiting.text(), "Waiting for the graphics card to write the final summary.");
        assert_eq!(started(&md("notes")), None);
    }
}
