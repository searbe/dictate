//! Transcribing a recording while it's made. An ear follows a WAV file as it's written, or the 16-bit samples
//! pushed to it, on a thread of its own, in one of two ways:
//!
//! - **a call's** (`whole: false`): each stretch of speech the detector closes off (after a pause) is transcribed
//!   and sent as a `text` event, with its sound and when each word was said; while a stretch is still being
//!   spoken, what it says so far is sent as a `preview` event about every `preview` seconds (for showing only:
//!   the stretch is transcribed whole once it ends).
//! - **a dictation's** (`whole: true`): recognised in long pieces, all of their sound (pauses and all), not each
//!   stretch on its own. Cut at every short pause, the model had only a few words to go on at a time, and the
//!   detector dropped words it took for background (a mumble, a quiet word). A recording is one piece up to
//!   `piece` seconds; longer, it's cut at the first pause after that (a minute in one piece took 1.4 s, four
//!   minutes 12 s). The piece being said is recognised again at each pause: let go after a pause, and that's
//!   the text, ready; only speech since (or more than TAIL seconds of anything) needs recognising then.
//!
//! Finishing transcribes what's left and answers with the whole text.
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use sherpa_onnx::VoiceActivityDetector;

use crate::models::{LEAD, Models, PAUSE, RATE, WINDOW};

const HOLDS: f32 = 600.0; // seconds of sound the detector keeps
const PREVIEW_PAUSE: f32 = 0.25; // seconds: a preview is built from the stretch's pieces between pauses this short
pub const PIECE: f32 = 30.0; // seconds, unless told otherwise
const TAIL: usize = RATE * 3 / 2;
const MARGIN: usize = RATE / 5; // of the pause after a piece's last stretch it keeps (the next one starts there)

pub enum In {
    Push(Vec<u8>),
    /// From what's pushed next, listen afresh: the sound comes from another microphone now. The detector
    /// carries on from what it's heard, so after a loud microphone's speech, a quiet one's (a headset's can be
    /// 20 times quieter than a webcam's) sounds like background to it, and isn't transcribed at all. What's
    /// being said when it moves is ended there and transcribed; times carry on from the start.
    Anew,
    /// Recording has stopped (a file is complete): the whole text is sent back.
    Finish(Sender<String>),
}

/// What an ear hears, as it's heard (times in seconds from the start).
pub enum Heard {
    /// A stretch, transcribed: its words ([seconds into it, word]) and sound.
    Text { start: f64, end: f64, text: String, words: Vec<(f32, String)>, samples: Vec<f32> },
    /// What the stretch being spoken says so far, and the end of its sound (tail), from `at`.
    Preview { start: f64, text: String, at: f64, tail: Vec<f32> },
}

pub struct Settings {
    pub id: u64,
    pub sink: Box<dyn Fn(Heard) + Send>, // where what it hears goes: to Dictate as events, or to its call
    pub whole: bool,
    pub path: Option<String>,
    pub pause: Option<f32>,
    pub text: bool,
    pub preview: Option<f32>,
    pub piece: usize, // a dictation's (samples)
}

struct Hearing {
    models: Arc<Models>,
    settings: Settings,
    detector: VoiceActivityDetector,
    data: Option<u64>,     // where in the file the samples not yet read start
    leftover: Vec<u8>,     // less than a detector's window: fed with what comes next
    offset: usize,         // samples heard before the detector was last started afresh
    fed: usize,            // and since
    texts: Vec<String>,    // a call's stretches; a dictation's finished pieces
    // a call's previews
    speaking: Option<usize>, // where the stretch being spoken began (as fed)
    kept: Vec<f32>,          // the sound since kept_from (as fed): the stretch being spoken, and a little before
    kept_from: usize,
    previewed: Option<Instant>,
    stretch: Option<(usize, usize)>,
    pieces: HashMap<usize, (usize, String)>, // the stretch's finished pieces: where each starts, its length and text
    // a dictation
    all: Vec<f32>,   // every sample heard
    cut: usize,      // where the piece being said starts
    ended: usize,    // where the last stretch of speech closed off ended
    closed: usize,   // how many have
    guess: Option<(usize, usize, String)>, // (closed, end, text): the piece so far, recognised at the last pause
    finishing: bool,
}

/// An ear, listening on a thread of its own, as whoever started it holds it: push() it sound (if it isn't
/// following a file), say anew() when the microphone changes, and finish() for the whole text.
#[derive(Clone)]
pub struct Ear {
    to: Sender<In>,
}

impl Ear {
    /// Start listening. models: the models, loaded when the thread starts (it can take a second).
    pub fn start(models: impl FnOnce() -> Arc<Models> + Send + 'static, settings: Settings) -> Self {
        let (to, inbox) = channel();
        std::thread::spawn(move || run(models(), settings, inbox));
        Self { to }
    }

    /// More sound: bytes of 16-bit mono samples.
    pub fn push(&self, samples: Vec<u8>) {
        let _ = self.to.send(In::Push(samples));
    }

    pub fn anew(&self) {
        let _ = self.to.send(In::Anew);
    }

    /// Where a recorder sends what it hears (record.rs).
    pub fn sender(&self) -> Sender<In> {
        self.to.clone()
    }

    /// Recording has stopped (a file is complete): transcribe what's left; the whole text ("" if the ear's
    /// gone). Everything it heard has gone to its sink by the time this returns.
    pub fn finish(&self) -> String {
        let (answer, text) = channel();
        let _ = self.to.send(In::Finish(answer));
        text.recv().unwrap_or_default()
    }
}

fn run(models: Arc<Models>, settings: Settings, inbox: Receiver<In>) {
    let detector = models.detector(settings.pause.unwrap_or(PAUSE), HOLDS);
    let mut ear = Hearing {
        models,
        settings,
        detector,
        data: None,
        leftover: Vec::new(),
        offset: 0,
        fed: 0,
        texts: Vec::new(),
        speaking: None,
        kept: Vec::new(),
        kept_from: 0,
        previewed: None,
        stretch: None,
        pieces: HashMap::new(),
        all: Vec::new(),
        cut: 0,
        ended: 0,
        closed: 0,
        guess: None,
        finishing: false,
    };
    loop {
        let mut inputs = Vec::new();
        match inbox.recv_timeout(Duration::from_millis(100)) {
            Ok(input) => inputs.push(input),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return, // Dictate's gone
        }
        inputs.extend(inbox.try_iter());
        let (mut pushed, mut finish) = (Vec::new(), None);
        for input in inputs {
            match input {
                In::Push(more) => pushed.extend(more),
                In::Anew => {
                    ear.feed(std::mem::take(&mut pushed));
                    ear.anew();
                }
                In::Finish(id) => finish = Some(id),
            }
        }
        let new = if ear.settings.path.is_some() { ear.read() } else { Some(pushed) };
        if let Some(answer) = finish {
            let _ = answer.send(ear.finish(new));
            return;
        }
        if let Some(new) = new {
            ear.feed(new);
        }
        ear.preview();
    }
}

impl Hearing {
    /// What's been written to the file since last time, or None if there's none yet.
    fn read(&mut self) -> Option<Vec<u8>> {
        let mut file = File::open(self.settings.path.as_ref()?).ok()?; // (not created yet, perhaps)
        if self.data.is_none() {
            // find where the samples start, once the header has been written
            let mut header = Vec::new();
            file.by_ref().take(4096).read_to_end(&mut header).ok()?;
            self.data = Some(header.windows(4).position(|w| w == b"data")? as u64 + 8);
        }
        file.seek(SeekFrom::Start(self.data?)).ok()?;
        let mut new = Vec::new();
        file.read_to_end(&mut new).ok()?;
        self.data = Some(self.data? + new.len() as u64);
        Some(new)
    }

    /// Hear the sound that's arrived (whole windows of it) and transcribe any stretch of speech that has ended.
    fn feed(&mut self, new: Vec<u8>) {
        self.leftover.extend(new);
        let usable = self.leftover.len() - self.leftover.len() % (2 * WINDOW);
        let rest = self.leftover.split_off(usable);
        let samples = floats(&std::mem::replace(&mut self.leftover, rest));
        self.hear(&samples);
    }

    fn hear(&mut self, samples: &[f32]) {
        let previews = self.settings.preview.is_some() && !self.settings.whole;
        for window in samples.chunks(WINDOW) {
            self.detector.accept_waveform(window);
            self.fed += window.len();
            if !previews {
                continue;
            }
            self.kept.extend_from_slice(window);
            if !self.detector.detected() {
                self.speaking = None;
                let extra = self.kept.len().saturating_sub(LEAD); // (the next stretch can begin this far back)
                self.kept.drain(..extra);
                self.kept_from += extra;
            } else if self.speaking.is_none() {
                self.speaking = Some(self.fed.saturating_sub(LEAD).max(self.kept_from));
            }
        }
        if self.settings.whole {
            self.all.extend_from_slice(samples);
        }
        self.ready();
    }

    fn anew(&mut self) {
        self.detector.flush();
        self.ready();
        self.detector = self.models.detector(self.settings.pause.unwrap_or(PAUSE), HOLDS);
        (self.offset, self.fed) = (self.offset + self.fed, 0);
        (self.speaking, self.kept_from) = (None, 0);
        self.kept.clear();
    }

    fn decode(&self, samples: &[f32]) -> String {
        self.models.recognise(samples).text.trim().to_string()
    }

    /// Transcribe the stretches of speech that have closed off.
    fn ready(&mut self) {
        if self.settings.whole {
            return self.ready_whole();
        }
        while let Some(stretch) = self.detector.front() {
            let samples = stretch.samples().to_vec();
            let start = self.offset + stretch.start() as usize;
            self.detector.pop();
            let heard = self.models.recognise(&samples);
            let text = heard.text.trim().to_string();
            self.texts.push(text.clone());
            if self.settings.text && !text.is_empty() {
                let (start, end) = (start as f64 / RATE as f64, (start + samples.len()) as f64 / RATE as f64);
                (self.settings.sink)(Heard::Text { start, end, text, words: heard.words, samples });
            }
        }
    }

    fn ready_whole(&mut self) {
        let mut closed = false;
        while let Some(stretch) = self.detector.front() {
            self.ended = stretch.start() as usize + stretch.n() as usize;
            self.detector.pop();
            (self.closed, closed) = (self.closed + 1, true);
            if self.ended > self.cut + self.settings.piece {
                // a finished piece
                let end = self.all.len().min(self.ended + MARGIN);
                self.texts.push(self.decode(&self.all[self.cut..end]));
                (self.cut, self.guess, closed) = (end, None, false);
            }
        }
        if closed && !self.finishing {
            let end = self.all.len().min(self.ended + MARGIN);
            self.guess = Some((self.closed, end, self.decode(&self.all[self.cut.min(end)..end])));
        }
    }

    /// What the stretch still being spoken says so far. It grows as it's said: the stretch is cut at its short
    /// pauses, each piece before the last is transcribed once and kept, and only the last, still being said,
    /// again each time; so what's shown doesn't jump about.
    fn preview(&mut self) {
        let (Some(every), Some(start)) = (self.settings.preview, self.speaking) else { return };
        if self.previewed.is_some_and(|at| at.elapsed().as_secs_f32() < every) {
            return;
        }
        self.previewed = Some(Instant::now());
        let samples = &self.kept[start - self.kept_from..];
        if samples.len() <= RATE / 2 {
            return;
        }
        if self.stretch != Some((self.offset, start)) {
            self.stretch = Some((self.offset, start)); // a new stretch
            self.pieces.clear();
        }
        let mut pieces = self.models.stretches(samples, PREVIEW_PAUSE);
        if pieces.is_empty() {
            pieces.push((0, samples.to_vec()));
        }
        let mut texts = Vec::new();
        for (k, (at, piece)) in pieces.iter().enumerate() {
            let last = k == pieces.len() - 1;
            match self.pieces.get(at) {
                Some((length, text)) if !last && *length == piece.len() => texts.push(text.clone()),
                _ => {
                    let text = self.decode(piece);
                    if !last {
                        self.pieces.insert(*at, (piece.len(), text.clone())); // (a finished piece's text is kept)
                    }
                    texts.push(text);
                }
            }
        }
        let text = texts.into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
        let (at, tail) = pieces.last().unwrap();
        if !text.is_empty() {
            let from = self.offset + start;
            let (start, at) = (from as f64 / RATE as f64, (from + at) as f64 / RATE as f64);
            (self.settings.sink)(Heard::Preview { start, text, at, tail: tail.clone() });
        }
    }

    fn finish(&mut self, new: Option<Vec<u8>>) -> String {
        self.finishing = true;
        if let Some(new) = new {
            self.feed(new);
        }
        let whole = self.leftover.len() / 2 * 2; // a final partial window, whole samples only
        let tail = floats(&self.leftover[..whole]);
        if !tail.is_empty() {
            if self.settings.whole {
                self.hear(&tail);
            } else {
                self.detector.accept_waveform(&tail);
            }
        }
        self.detector.flush();
        self.ready();
        if self.settings.whole {
            let last = match &self.guess {
                // nothing said since the last pause: recognised already
                Some((closed, end, text)) if *closed == self.closed && self.all.len() - end < TAIL => text.clone(),
                // no speech heard at all (silence, a hiss): the model can make words of noise
                _ if self.closed == 0 => String::new(),
                _ if self.all.len() - self.cut > RATE / 10 => self.decode(&self.all[self.cut..]),
                _ => String::new(),
            };
            self.texts.push(last);
        }
        self.texts.iter().filter(|t| !t.is_empty()).cloned().collect::<Vec<_>>().join(" ")
    }
}

/// 16-bit samples as the models hear them.
fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect()
}
