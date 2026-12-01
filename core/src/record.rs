//! Recording, as it's heard: a recorder runs the program that hears the microphone or the speakers (pw-record,
//! writing 16 kHz 16-bit mono samples to its output), and on a thread of its own saves them to an Ogg Opus file
//! (about a tenth of a WAV's size), passes them to the ear transcribing them, and, if asked, on to Dictate
//! (`audio` events), a tenth of a second at a time.
//!
//! **Nothing is lost while anything's busy.** pw-record throws away what it can't write, so its output is a
//! socket that holds a minute of sound (HELD), not a pipe: a pipe holds 2 s, and only 0.25 s once the user's
//! programs have 64 MB of pipes between them (fs.pipe-user-pages-soft). On 2026-12-01, read by a Python thread
//! that waited 1.3 s at a time for a model, with pipes of 0.25 s, a call lost an eighth of its sound.
//!
//! **The recording keeps to the clock.** A transcript's times are counted in samples. If samples don't come
//! (lost on their way, or none while PipeWire moves the stream), then once the recording is GAP seconds short
//! the difference is made up with silence, saved and passed on like the rest, and a `lost` event says how much.
//!
//! **Hushed** (the transcript's paused), silence is saved and passed on instead of what's heard; what's heard is
//! still listened to, and a `sound` event sent for each tenth of a second louder than SOUND.
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::sync::mpsc::Sender;
use std::time::Instant;

use crate::audio::Opus;
use crate::call::Call;
use crate::live::In;
use crate::models::RATE;

const HELD: libc::c_int = 4 << 20; // bytes the socket holds: at least 58 s, as pw-record writes them
const GAP: f64 = 1.0; // seconds a recording may be behind the clock before the difference is made up with silence
const SOUND: f32 = 0.01; // loudness (RMS, full scale 1) of a tenth of a second heard while hushed that counts
const PIECE: usize = RATE / 5; // bytes read at a time: a tenth of a second

/// What happens to a recording, as it happens (told on the recording's thread).
pub enum Event {
    /// This many seconds of sound didn't arrive: silence was saved and passed on in their place.
    Lost(f64),
    /// While hushed: a tenth of a second louder than SOUND was heard.
    Sound,
    /// A tenth of a second of what was recorded (16-bit samples), for whoever asked for `chunks`.
    Audio(Vec<u8>),
    /// The recorder stopped by itself (it crashed, or was killed): nothing more is recorded.
    Gone,
}

pub struct Recording {
    child: Mutex<Child>,
    hushed: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    saving: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Recording {
    /// Save and pass on silence instead of what's heard (on), or what's heard again.
    pub fn hush(&self, on: bool) {
        self.hushed.store(on, Ordering::Relaxed);
    }

    /// Stop recording: returns once everything recorded is saved and passed on.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Relaxed);
        let mut child = self.child.lock().unwrap();
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        if let Some(saving) = self.saving.lock().unwrap().take() {
            let _ = saving.join();
        }
        let _ = child.wait();
    }
}

pub struct Settings {
    pub program: Vec<String>,
    pub path: String,
    pub ear: Option<Sender<In>>,
    pub chunks: bool,
    pub call: Option<Arc<Call>>, // the call that wants to know what the speakers play, if this records them
    pub events: Box<dyn Fn(Event) + Send>,
}

/// Start recording. Call it on a thread that lasts as long as the program does (the main one): the recorder is
/// told to stop when the thread that started it ends, so it never outlives us.
pub fn start(settings: Settings) -> io::Result<Recording> {
    let (ours, theirs) = UnixStream::pair()?;
    unsafe {
        let held = &HELD as *const libc::c_int as *const libc::c_void;
        libc::setsockopt(theirs.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDBUF, held, size_of::<libc::c_int>() as u32);
    }
    let file = File::create(&settings.path)?;
    let mut command = Command::new(&settings.program[0]);
    command.args(&settings.program[1..]).stdin(Stdio::null()).stdout(OwnedFd::from(theirs));
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let child = command.spawn()?;
    drop(command); // (our copy of its end of the socket: closed, so the socket ends when the program does)
    let hushed = Arc::new(AtomicBool::new(false));
    let stopping = Arc::new(AtomicBool::new(false));
    let (is_hushed, is_stopping) = (hushed.clone(), stopping.clone());
    let saving = std::thread::spawn(move || {
        if let Err(err) = pump(ours, file, &settings, &is_hushed) {
            crate::log!("recording: to {} stopped: {err}", settings.path);
        }
        if !is_stopping.load(Ordering::Relaxed) {
            crate::log!("recording: the recorder of {} stopped by itself", settings.path);
            (settings.events)(Event::Gone);
        }
    });
    Ok(Recording { child: Mutex::new(child), hushed, stopping, saving: Mutex::new(Some(saving)) })
}

fn pump(mut from: UnixStream, file: File, settings: &Settings, hushed: &AtomicBool) -> io::Result<()> {
    let mut saved = Opus::new(file)?;
    let mut began: Option<Instant> = None;
    let mut got = 0usize; // samples so far
    let pass_on = |saved: &mut Opus, chunk: Vec<u8>| -> io::Result<()> {
        saved.write(&chunk)?;
        if let Some(call) = &settings.call {
            call.played(&chunk);
        }
        if let Some(ear) = &settings.ear {
            let _ = ear.send(In::Push(chunk.clone()));
        }
        if settings.chunks {
            (settings.events)(Event::Audio(chunk));
        }
        Ok(())
    };
    loop {
        let mut chunk = read(&mut from, PIECE)?;
        if chunk.is_empty() {
            break;
        }
        let now = Instant::now();
        chunk.truncate(chunk.len() / 2 * 2);
        let began = *began.get_or_insert(now - std::time::Duration::from_secs_f64(chunk.len() as f64 / 2.0 / RATE as f64));
        let have = got + (chunk.len() + waiting(&from)) / 2; // (what's waiting to be read isn't lost)
        let short = (now - began).as_secs_f64() - have as f64 / RATE as f64;
        if short > GAP {
            crate::log!("recording: {short:.1} s of {} didn't arrive: silence instead", settings.path);
            let missing = (short * RATE as f64) as usize * 2;
            for at in (0..missing).step_by(PIECE) {
                pass_on(&mut saved, vec![0u8; PIECE.min(missing - at)])?;
            }
            got += missing / 2;
            (settings.events)(Event::Lost(short));
        }
        got += chunk.len() / 2;
        if hushed.load(Ordering::Relaxed) {
            let power: f32 = chunk
                .chunks_exact(2)
                .map(|b| (i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).powi(2))
                .sum::<f32>();
            if (power / (chunk.len() / 2).max(1) as f32).sqrt() > SOUND {
                (settings.events)(Event::Sound);
            }
            chunk.fill(0);
        }
        pass_on(&mut saved, chunk)?;
    }
    saved.finish()
}

/// The next n bytes (fewer only at the end), waiting for them.
fn read(from: &mut UnixStream, n: usize) -> io::Result<Vec<u8>> {
    let mut chunk = vec![0u8; n];
    let mut have = 0;
    while have < n {
        match from.read(&mut chunk[have..]) {
            Ok(0) => break,
            Ok(more) => have += more,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    chunk.truncate(have);
    Ok(chunk)
}

/// How many bytes the socket holds, not yet read.
fn waiting(socket: &UnixStream) -> usize {
    let mut bytes: libc::c_int = 0;
    unsafe { libc::ioctl(socket.as_raw_fd(), libc::FIONREAD, &mut bytes) };
    bytes.max(0) as usize
}
