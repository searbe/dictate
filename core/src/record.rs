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
use std::io::{self, BufWriter, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::Instant;

use ogg::writing::{PacketWriteEndInfo, PacketWriter};
use serde_json::{Value, json};

use crate::call::Call;
use crate::live::In;
use crate::models::RATE;
use crate::proto::{Message, Out};

const HELD: libc::c_int = 4 << 20; // bytes the socket holds: at least 58 s, as pw-record writes them
const GAP: f64 = 1.0; // seconds a recording may be behind the clock before the difference is made up with silence
const SOUND: f32 = 0.01; // loudness (RMS, full scale 1) of a tenth of a second heard while hushed that counts
const PIECE: usize = RATE / 5; // bytes read at a time: a tenth of a second
const FRAME: usize = RATE / 50; // samples in an Opus packet: 20 ms

pub struct Recording {
    pub child: Child,
    pub hushed: Arc<AtomicBool>,
    pub stop: Sender<Value>, // the id of the request to answer once everything recorded is saved and passed on
}

pub struct Settings {
    pub id: u64,
    pub program: Vec<String>,
    pub path: String,
    pub ear: Option<Sender<In>>,
    pub chunks: bool,
    pub call: Option<Arc<Call>>, // the call that wants to know what the speakers play, if this records them
}

/// Start recording. Called on the main thread, which lasts as long as we do: the program is told to stop when
/// the thread that started it ends, so it never outlives us (nor Dictate: we stop when it does).
pub fn start(settings: Settings, out: Out) -> io::Result<Recording> {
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
    let (stop, stopped) = std::sync::mpsc::channel::<Value>();
    let is_hushed = hushed.clone();
    std::thread::spawn(move || {
        if let Err(err) = pump(ours, file, &settings, &is_hushed, &out) {
            crate::log!("dictate-core: recording to {} stopped: {err}", settings.path);
        }
        if let Ok(id) = stopped.recv() {
            let _ = out.send(Message { head: json!({"id": id}), block: Vec::new() });
        }
    });
    Ok(Recording { child, hushed, stop })
}

fn pump(mut from: UnixStream, file: File, settings: &Settings, hushed: &AtomicBool, out: &Out) -> io::Result<()> {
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
            let _ = out.send(Message { head: json!({"event": "audio", "rec": settings.id}), block: chunk });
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
            crate::log!("dictate-core: recording: {short:.1} s of {} didn't arrive: silence instead", settings.path);
            let missing = (short * RATE as f64) as usize * 2;
            for at in (0..missing).step_by(PIECE) {
                pass_on(&mut saved, vec![0u8; PIECE.min(missing - at)])?;
            }
            got += missing / 2;
            let _ = out.send(Message {
                head: json!({"event": "lost", "rec": settings.id, "seconds": short}),
                block: Vec::new(),
            });
        }
        got += chunk.len() / 2;
        if hushed.load(Ordering::Relaxed) {
            let power: f32 = chunk
                .chunks_exact(2)
                .map(|b| (i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).powi(2))
                .sum::<f32>();
            if (power / (chunk.len() / 2).max(1) as f32).sqrt() > SOUND {
                let _ = out.send(Message { head: json!({"event": "sound", "rec": settings.id}), block: Vec::new() });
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

/// An Ogg Opus file being written (RFC 7845): 16 kHz mono in 20 ms packets, a page a second.
struct Opus {
    encoder: opus::Encoder,
    pages: PacketWriter<'static, BufWriter<File>>,
    waiting: Vec<i16>,        // less than a packet's worth: encoded with what comes next
    held: Option<Vec<u8>>,    // the last packet encoded: written once it's known whether it's the last of all
    packets: u64,
    samples: u64,             // heard so far
    lead: u64,                // samples (at 48 kHz, as Ogg Opus counts) a player skips at the start
}

const SERIAL: u32 = 0x44696374; // "Dict": the stream's number within the file (there's only the one)

impl Opus {
    fn new(file: File) -> io::Result<Self> {
        let oops = |err: opus::Error| io::Error::other(err.to_string());
        let mut encoder = opus::Encoder::new(RATE as u32, opus::Channels::Mono, opus::Application::Audio).map_err(oops)?;
        let lead = encoder.get_lookahead().map_err(oops)? as u64 * (48000 / RATE as u64);
        let mut pages = PacketWriter::new(BufWriter::new(file));
        let mut head = b"OpusHead\x01\x01".to_vec(); // version 1, one channel
        head.extend((lead as u16).to_le_bytes());
        head.extend((RATE as u32).to_le_bytes()); // (what it was recorded at: for information)
        head.extend([0, 0, 0]); // no gain; mono or stereo, in the usual order
        pages.write_packet(head, SERIAL, PacketWriteEndInfo::EndPage, 0)?;
        let mut tags = b"OpusTags".to_vec();
        tags.extend(7u32.to_le_bytes());
        tags.extend(b"Dictate");
        tags.extend(0u32.to_le_bytes());
        pages.write_packet(tags, SERIAL, PacketWriteEndInfo::EndPage, 0)?;
        Ok(Self { encoder, pages, waiting: Vec::new(), held: None, packets: 0, samples: 0, lead })
    }

    fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        self.waiting.extend(chunk.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        self.samples += chunk.len() as u64 / 2;
        let whole = self.waiting.len() / FRAME * FRAME;
        let frames: Vec<i16> = self.waiting.drain(..whole).collect();
        for frame in frames.chunks(FRAME) {
            self.packet(frame, false)?;
        }
        Ok(())
    }

    fn packet(&mut self, frame: &[i16], last: bool) -> io::Result<()> {
        let encoded = self.encoder.encode_vec(frame, 4000).map_err(|err| io::Error::other(err.to_string()))?;
        if let Some(before) = self.held.replace(encoded) {
            self.put(before, false)?;
        }
        if last {
            let held = self.held.take().unwrap();
            self.put(held, true)?;
        }
        Ok(())
    }

    fn put(&mut self, packet: Vec<u8>, last: bool) -> io::Result<()> {
        self.packets += 1;
        let (end, position) = if last {
            // (where the sound really ends: a player drops the rest of the last packet)
            (PacketWriteEndInfo::EndStream, self.lead + self.samples * (48000 / RATE as u64))
        } else if self.packets % 50 == 0 {
            (PacketWriteEndInfo::EndPage, self.packets * 960)
        } else {
            (PacketWriteEndInfo::NormalPacket, self.packets * 960)
        };
        self.pages.write_packet(packet, SERIAL, end, position)?;
        if self.packets % 50 == 0 {
            self.pages.inner_mut().flush()?; // (on disk a second at a time: what's recorded outlasts a crash)
        }
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        // The encoder is `lead` behind: a packet or two of silence more brings out the end of what was heard.
        let mut rest = std::mem::take(&mut self.waiting);
        let through = (rest.len() + (self.lead as usize).div_ceil(48000 / RATE)).div_ceil(FRAME).max(1) * FRAME;
        rest.resize(through, 0);
        let frames = rest.len() / FRAME;
        for (k, frame) in rest.chunks(FRAME).enumerate() {
            self.packet(frame, k == frames - 1)?;
        }
        self.pages.inner_mut().flush()
    }
}
