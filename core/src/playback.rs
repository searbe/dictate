//! What's being played back: the one place that knows. A dictation's recording, or part of a transcript's call
//! (both its recordings, mixed). The pages draw their Play / Stop buttons and the paragraph being played from it,
//! and nothing else, so two of them can never disagree or play over each other.
//!
//! A transcript's part is prepared on a thread first (the call is mixed once, then the part cut from it: the Cut
//! given), which for a long call takes a few seconds; meanwhile it's already what's playing ("preparing"), so a
//! second click stops it instead of starting another. Each request is its own: one that's been replaced or
//! stopped by the time it's ready is thrown away, and its file deleted.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

/// Between telling the pages where it's got to, while a transcript plays.
pub const TICK: Duration = Duration::from_millis(250);
static PARTS: AtomicU64 = AtomicU64::new(0); // the parts cut so far: each has a file of its own

/// Something that plays a WAV file: one at a time.
pub trait Player: Send + Sync {
    /// Play the file at path (instead of whatever it's playing), then call ended: when it has played to its end,
    /// or been stopped or replaced. Not from inside play() itself.
    fn play(&self, path: &Path, ended: Box<dyn FnOnce() + Send>);
    /// Stop what it's playing, if anything (its ended follows).
    fn stop(&self);
}

/// Cut a transcript's call (the .md given) from start to end seconds (None: to its end) out to the WAV file
/// given. Returns whether it could (not if its recordings have gone). Slow: it's called on a thread.
pub type Cut = Box<dyn Fn(&Path, f64, Option<f64>, &Path) -> bool + Send + Sync>;

/// What's playing: source, a dictation's recording or a transcript (its .md); of a transcript, start and end
/// seconds into the call (end None: to the end). began: when the sound started, None while it's being prepared.
#[derive(Clone, Debug, PartialEq)]
pub struct Playing {
    pub source: PathBuf,
    pub start: f64,
    pub end: Option<f64>,
    pub began: Option<Instant>,
    pub file: Option<PathBuf>, // the part cut for it, deleted once it's done
    id: u64,                   // which request it is: each is its own
}

impl Playing {
    pub fn preparing(&self) -> bool {
        self.began.is_none()
    }

    /// Seconds into the call it's got to (its start while it's being prepared).
    pub fn at(&self) -> f64 {
        let Some(began) = self.began else { return self.start };
        let at = self.start + began.elapsed().as_secs_f64();
        self.end.map_or(at, |end| at.min(end))
    }
}

type Listener = Arc<dyn Fn() + Send + Sync>;

struct State {
    now: Option<Playing>,
    listeners: Vec<(u64, Listener)>,
    ticking: bool,
    next: u64, // the next request's or listener's id
}

/// Everything plays and stops through it. Its listeners are told on whichever thread the change happened on (the
/// player's, the one preparing a part, the ticking one, or the caller's): a page takes it to its own.
pub struct Playback {
    player: Arc<dyn Player>,
    cut: Cut,
    folder: PathBuf,
    state: Mutex<State>,
    acting: Mutex<()>, // held while the player is told to play or stop, so two requests can't cross
    me: Weak<Playback>,
}

/// Where the parts cut to play are kept: dictate/ in your cache folder.
pub fn folder() -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME").filter(|folder| !folder.is_empty()).map(PathBuf::from);
    let home = || std::env::var_os("HOME").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    cache.unwrap_or_else(|| home().join(".cache")).join("dictate")
}

impl Playback {
    /// folder: where the parts cut to play go (folder()); those left there are deleted.
    pub fn new(player: Arc<dyn Player>, cut: Cut, folder: &Path) -> Arc<Playback> {
        for left in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let name = left.file_name().to_string_lossy().into_owned();
            if name.starts_with("part-") && name.ends_with(".wav") {
                let _ = std::fs::remove_file(left.path()); // (if Dictate didn't exit)
            }
        }
        let state = Mutex::new(State { now: None, listeners: Vec::new(), ticking: false, next: 0 });
        let folder = folder.to_path_buf();
        Arc::new_cyclic(|me| Playback { player, cut, folder, state, acting: Mutex::new(()), me: me.clone() })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn acting(&self) -> MutexGuard<'_, ()> {
        self.acting.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Call listener whenever what's playing changes, and every TICK while a transcript plays, until
    /// unlisten() with what this returns.
    pub fn listen(&self, listener: Box<dyn Fn() + Send + Sync>) -> u64 {
        let mut state = self.state();
        state.next += 1;
        let id = state.next;
        state.listeners.push((id, Arc::from(listener)));
        id
    }

    /// Stop telling a listener.
    pub fn unlisten(&self, id: u64) {
        self.state().listeners.retain(|(theirs, _)| *theirs != id);
    }

    fn changed(&self) {
        let listeners: Vec<Listener> = self.state().listeners.iter().map(|(_, listener)| listener.clone()).collect();
        for listener in listeners {
            listener();
        }
    }

    /// What's playing or being prepared, if anything.
    pub fn now(&self) -> Option<Playing> {
        self.state().now.clone()
    }

    /// What's playing of source (a dictation's recording or a transcript), or None.
    pub fn playing(&self, source: &Path) -> Option<Playing> {
        self.now().filter(|now| now.source == source)
    }

    /// Play a recording (a dictation's) as it is.
    pub fn play_file(&self, path: &Path) {
        {
            let _acting = self.acting();
            self.halt();
            let (source, began) = (path.to_path_buf(), Some(Instant::now()));
            let id = self.begin(Playing { source, start: 0.0, end: None, began, file: None, id: 0 });
            self.player.play(path, self.ended(id, None));
        }
        self.changed();
    }

    /// Play a transcript's call from start to end seconds (end None: to its end).
    pub fn play_transcript(&self, path: &Path, start: f64, end: Option<f64>) {
        let Some(me) = self.me.upgrade() else { return };
        let id = {
            let _acting = self.acting();
            self.halt();
            self.begin(Playing { source: path.to_path_buf(), start, end, began: None, file: None, id: 0 })
        };
        let out = self.folder.join(format!("part-{}.wav", PARTS.fetch_add(1, Ordering::SeqCst)));
        let source = path.to_path_buf();
        let preparing = std::thread::Builder::new().name("playback".into()).spawn({
            let out = out.clone();
            move || {
                let _ = std::fs::create_dir_all(&me.folder);
                let ok = (me.cut)(&source, start, end, &out);
                me.ready(id, ok, out);
            }
        });
        if preparing.is_err() {
            self.ready(id, false, out);
        }
        self.changed();
    }

    /// Make this what's playing, as a request of its own: returns which.
    fn begin(&self, mut playing: Playing) -> u64 {
        let mut state = self.state();
        state.next += 1;
        playing.id = state.next;
        state.now = Some(playing);
        state.next
    }

    /// The part asked for by request id has been cut to out (or, not ok, couldn't be).
    fn ready(&self, id: u64, ok: bool, out: PathBuf) {
        {
            let _acting = self.acting();
            let mut state = self.state();
            let ours = state.now.as_mut().filter(|now| now.id == id);
            match ours {
                None => {
                    let _ = std::fs::remove_file(&out); // stopped or replaced meanwhile
                    return;
                }
                Some(_) if !ok => {
                    state.now = None; // its recordings have gone
                    let _ = std::fs::remove_file(&out);
                }
                Some(now) => {
                    (now.file, now.began) = (Some(out.clone()), Some(Instant::now()));
                    drop(state);
                    self.player.play(&out, self.ended(id, Some(out.clone())));
                    self.tick_on();
                }
            }
        }
        self.changed();
    }

    /// What the player calls when request id has finished playing, or been stopped or replaced.
    fn ended(&self, id: u64, file: Option<PathBuf>) -> Box<dyn FnOnce() + Send> {
        let me = self.me.clone();
        Box::new(move || {
            if let Some(file) = &file {
                let _ = std::fs::remove_file(file);
            }
            let Some(me) = me.upgrade() else { return };
            let ours = {
                let mut state = me.state();
                let ours = state.now.as_ref().is_some_and(|now| now.id == id);
                if ours {
                    state.now = None;
                }
                ours
            };
            if ours {
                me.changed();
            }
        })
    }

    /// Stop whatever's playing or being prepared, without telling the pages. Returns whether anything was.
    fn halt(&self) -> bool {
        let now = self.state().now.take();
        if now.as_ref().is_some_and(|now| !now.preparing()) {
            self.player.stop(); // (its ended follows, and deletes its file)
        }
        now.is_some()
    }

    /// Stop whatever's playing or being prepared.
    pub fn stop(&self) {
        let was = {
            let _acting = self.acting();
            self.halt()
        };
        if was {
            self.changed();
        }
    }

    /// Tell the pages every TICK from now, for as long as a transcript plays.
    fn tick_on(&self) {
        if std::mem::replace(&mut self.state().ticking, true) {
            return;
        }
        let me = self.me.clone();
        let ticking = std::thread::Builder::new().name("playback tick".into()).spawn(move || {
            loop {
                std::thread::sleep(TICK);
                let Some(me) = me.upgrade() else { return };
                {
                    let mut state = me.state();
                    let md = |now: &Playing| now.source.extension().is_some_and(|ext| ext == "md");
                    let transcript = |now: &Playing| !now.preparing() && md(now);
                    if !state.now.as_ref().is_some_and(transcript) {
                        state.ticking = false;
                        return;
                    }
                }
                me.changed();
            }
        });
        if ticking.is_err() {
            self.state().ticking = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc::{Receiver, Sender, channel};

    /// A stand-in for the player: what it was told to play, and how often to stop. It never finishes by itself:
    /// finish() is the recording reaching its end.
    #[derive(Default)]
    struct Speaker {
        played: Mutex<Vec<PathBuf>>,
        stops: AtomicUsize,
        ended: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl Speaker {
        fn played(&self) -> Vec<PathBuf> {
            self.played.lock().unwrap().clone()
        }

        fn finish(&self) {
            let ended = self.ended.lock().unwrap().take();
            if let Some(ended) = ended {
                ended();
            }
        }
    }

    impl Player for Speaker {
        fn play(&self, path: &Path, ended: Box<dyn FnOnce() + Send>) {
            self.finish(); // (replaced)
            self.played.lock().unwrap().push(path.to_path_buf());
            *self.ended.lock().unwrap() = Some(ended);
        }

        fn stop(&self) {
            self.stops.fetch_add(1, Ordering::SeqCst);
            self.finish();
        }
    }

    struct World {
        folder: PathBuf,
        speaker: Arc<Speaker>,
        playback: Arc<Playback>,
        changes: Arc<AtomicUsize>,
        cuts: Arc<Mutex<Vec<(f64, Option<f64>)>>>,
        go: Option<Sender<bool>>, // with a slow cut: each send lets one finish (true: it could)
    }

    /// slow: each part takes until it's let go (World::go).
    fn world(name: &str, slow: bool) -> World {
        let folder = std::env::temp_dir().join(format!("dictate-playback-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let (go, gate): (Sender<bool>, Receiver<bool>) = channel();
        let (gate, cuts) = (Mutex::new(gate), Arc::new(Mutex::new(Vec::new())));
        let asked = cuts.clone();
        let cut: Cut = Box::new(move |_, start, end, out| {
            asked.lock().unwrap().push((start, end));
            let ok = if slow { gate.lock().unwrap().recv().unwrap_or(false) } else { true };
            if ok {
                std::fs::write(out, "RIFF").unwrap();
            }
            ok
        });
        let speaker = Arc::new(Speaker::default());
        let playback = Playback::new(speaker.clone(), cut, &folder);
        let changes = Arc::new(AtomicUsize::new(0));
        let changed = changes.clone();
        playback.listen(Box::new(move || {
            changed.fetch_add(1, Ordering::SeqCst);
        }));
        World { folder, speaker, playback, changes, cuts, go: Some(go) }
    }

    impl World {
        fn changes(&self) -> usize {
            self.changes.load(Ordering::SeqCst)
        }

        fn parts(&self) -> Vec<PathBuf> {
            let files = std::fs::read_dir(&self.folder).unwrap().flatten();
            let mut parts: Vec<PathBuf> = files.map(|file| file.path()).collect();
            parts.sort();
            parts
        }

        fn let_go(&self, ok: bool) {
            self.go.as_ref().unwrap().send(ok).unwrap();
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    fn eventually(what: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !what() {
            assert!(Instant::now() < deadline, "it never happened");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn call() -> PathBuf {
        PathBuf::from("/nowhere/transcripts/2026-10-19 10.00.00.md")
    }

    #[test]
    fn a_dictations_recording_plays_as_it_is_until_it_ends() {
        let world = world("file", false);
        let recording = PathBuf::from("/nowhere/audio/monday.wav");

        world.playback.play_file(&recording);

        let now = world.playback.playing(&recording).unwrap();
        assert!(!now.preparing() && now.file.is_none());
        assert_eq!(world.speaker.played(), [recording.clone()]);
        assert_eq!(world.playback.playing(&call()), None);
        assert_eq!(world.changes(), 1);

        world.speaker.finish();

        assert_eq!(world.playback.now(), None);
        assert_eq!(world.changes(), 2);
    }

    #[test]
    fn stopping_it_stops_the_player_and_tells_the_pages_once() {
        let world = world("stop", false);
        world.playback.play_file(Path::new("/nowhere/audio/monday.wav"));

        world.playback.stop();

        assert_eq!(world.playback.now(), None);
        assert_eq!(world.speaker.stops.load(Ordering::SeqCst), 1);
        assert_eq!(world.changes(), 2);
        world.playback.stop(); // (nothing's playing: nothing to say)
        assert_eq!(world.changes(), 2);
    }

    #[test]
    fn a_part_of_a_call_is_cut_then_played_and_its_file_deleted_once_it_is_done() {
        let world = world("part", false);

        world.playback.play_transcript(&call(), 3.0, Some(6.0));

        eventually(|| world.speaker.played().len() == 1);
        assert_eq!(*world.cuts.lock().unwrap(), [(3.0, Some(6.0))]);
        let now = world.playback.playing(&call()).unwrap();
        assert_eq!((now.start, now.end, now.preparing()), (3.0, Some(6.0), false));
        assert_eq!(now.file, Some(world.speaker.played()[0].clone()));
        assert_eq!(world.parts(), world.speaker.played());
        let name = world.parts()[0].file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("part-") && name.ends_with(".wav"));

        world.playback.stop();

        assert_eq!(world.playback.now(), None);
        assert!(world.parts().is_empty());
    }

    #[test]
    fn where_it_has_got_to_follows_the_call_and_stays_at_the_end_of_its_part() {
        let world = world("at", false);

        world.playback.play_transcript(&call(), 3.0, Some(3.05));
        eventually(|| world.speaker.played().len() == 1);

        let at = world.playback.playing(&call()).unwrap().at();
        assert!((3.0..=3.05).contains(&at));
        std::thread::sleep(Duration::from_millis(80)); // past its end (the stand-in player never finishes by itself)
        assert_eq!(world.playback.playing(&call()).unwrap().at(), 3.05);

        world.playback.play_transcript(&call(), 0.0, None); // (to the end: it goes on)
        eventually(|| world.speaker.played().len() == 2);
        std::thread::sleep(Duration::from_millis(20));
        assert!(world.playback.playing(&call()).unwrap().at() >= 0.02);
    }

    #[test]
    fn while_it_is_being_prepared_it_is_already_playing_and_stopping_it_plays_nothing() {
        let world = world("preparing", true);

        world.playback.play_transcript(&call(), 0.0, None);

        let now = world.playback.playing(&call()).unwrap();
        assert!(now.preparing() && now.at() == 0.0);
        assert_eq!(world.changes(), 1);
        world.playback.stop();
        assert_eq!(world.playback.now(), None);
        assert_eq!(world.changes(), 2);
        assert_eq!(world.speaker.stops.load(Ordering::SeqCst), 0); // (the player had nothing to stop)

        world.let_go(true);

        eventually(|| world.parts().is_empty() && world.cuts.lock().unwrap().len() == 1);
        std::thread::sleep(Duration::from_millis(50));
        assert!(world.speaker.played().is_empty() && world.parts().is_empty());
        assert_eq!(world.playback.now(), None);
    }

    #[test]
    fn asking_for_another_part_while_one_is_prepared_plays_only_the_last() {
        let world = world("another", true);

        world.playback.play_transcript(&call(), 0.0, None);
        world.playback.play_transcript(&call(), 6.0, None);
        world.let_go(true);
        world.let_go(true);

        eventually(|| world.speaker.played().len() == 1 && world.parts().len() == 1);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(world.speaker.played(), world.parts()); // (the first one's file is deleted)
        assert_eq!(world.playback.playing(&call()).map(|now| now.start), Some(6.0));
    }

    #[test]
    fn another_part_while_one_plays_plays_that_one_instead() {
        let world = world("instead", false);
        world.playback.play_transcript(&call(), 3.0, Some(6.0));
        eventually(|| world.speaker.played().len() == 1);

        world.playback.play_transcript(&call(), 6.0, None);

        eventually(|| world.speaker.played().len() == 2);
        let now = world.playback.playing(&call()).unwrap();
        assert_eq!((now.start, now.end), (6.0, None));
        assert_eq!(world.parts(), [world.speaker.played()[1].clone()]);
    }

    #[test]
    fn a_call_whose_recordings_have_gone_plays_nothing() {
        let world = world("gone", true);
        world.playback.play_transcript(&call(), 0.0, None);

        world.let_go(false);

        eventually(|| world.playback.now().is_none());
        assert!(world.speaker.played().is_empty() && world.parts().is_empty());
        eventually(|| world.changes() == 2);
    }

    #[test]
    fn playing_a_dictation_stops_a_transcript_playing() {
        let world = world("one", false);
        let recording = PathBuf::from("/nowhere/audio/monday.wav");
        world.playback.play_transcript(&call(), 0.0, None);
        eventually(|| world.speaker.played().len() == 1);

        world.playback.play_file(&recording);

        assert_eq!(world.playback.playing(&call()), None);
        assert!(world.playback.playing(&recording).is_some());
        assert_eq!(world.speaker.played()[1], recording);
        assert!(world.parts().is_empty()); // (the part cut for the call is deleted)
    }

    #[test]
    fn the_pages_are_told_where_it_has_got_to_while_a_transcript_plays_and_not_after() {
        let world = world("tick", false);
        world.playback.play_transcript(&call(), 0.0, None);
        eventually(|| world.speaker.played().len() == 1);
        let before = world.changes();

        eventually(|| world.changes() >= before + 2);

        world.playback.stop();
        std::thread::sleep(TICK * 2);
        let after = world.changes();
        std::thread::sleep(TICK * 2);
        assert_eq!(world.changes(), after);
    }

    #[test]
    fn a_dictations_recording_has_no_position_to_tell() {
        let world = world("quiet", false);

        world.playback.play_file(Path::new("/nowhere/audio/monday.wav"));
        std::thread::sleep(TICK * 2);

        assert_eq!(world.changes(), 1);
    }

    #[test]
    fn a_listener_that_has_stopped_listening_is_not_told() {
        let world = world("unlisten", false);
        let told = Arc::new(AtomicUsize::new(0));
        let counted = told.clone();
        let id = world.playback.listen(Box::new(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        }));
        world.playback.play_file(Path::new("/nowhere/audio/monday.wav"));
        assert_eq!(told.load(Ordering::SeqCst), 1);

        world.playback.unlisten(id);
        world.playback.stop();

        assert_eq!(told.load(Ordering::SeqCst), 1);
        assert_eq!(world.changes(), 2);
    }

    #[test]
    fn parts_left_by_a_dictate_that_did_not_exit_are_deleted_when_it_starts() {
        let folder = std::env::temp_dir().join(format!("dictate-playback-left-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("mixes")).unwrap();
        for name in ["part-3.wav", "part-12.wav", "other.wav", "mixes/part-1.wav"] {
            std::fs::write(folder.join(name), "RIFF").unwrap();
        }

        let _playback = Playback::new(Arc::new(Speaker::default()), Box::new(|_, _, _, _| false), &folder);

        let left = |name: &str| folder.join(name).exists();
        let are = [left("part-3.wav"), left("part-12.wav"), left("other.wav"), left("mixes/part-1.wav")];
        assert_eq!(are, [false, false, true, true]);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
