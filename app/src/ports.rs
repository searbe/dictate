//! What the app reaches the outside world through: the microphone, the keyboard, the speech and language
//! models, the desktop. The real ones (real()), or the tests' stand-ins (harness/), so the same app runs in
//! both.
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use dictate_core::llm::{self, Model};
use dictate_core::models::{Models, RATE};
use dictate_core::{capture, hotkey, live, microphone, notify, paste, paths, playback, session, waiting};

/// A dictation being recorded into a WAV file.
pub trait Recording: Send + Sync {
    /// Stop recording (slow: pw-record takes about 0.35 s to finish the file).
    fn stop(&self);
    /// What to move to another microphone, if the microphone changes meanwhile.
    fn moving(&self) -> Option<Arc<dyn microphone::Recording>> {
        None
    }
}

/// A dictation being recognised as it's recorded.
pub trait Hearing: Send + Sync {
    /// Recording has stopped: the whole text.
    fn finish(&self) -> String;
}

pub trait Speech: Send + Sync {
    /// Load the speech model now (slow, about a second), so the first dictation is quick.
    fn load(&self);
    /// Start recording the microphone (mic: its name; None, the default one) into wav.
    fn record(&self, wav: &Path, mic: Option<&str>) -> io::Result<Arc<dyn Recording>>;
    /// Follow wav as it's recorded, recognising it as you speak.
    fn hear(&self, wav: &Path) -> Arc<dyn Hearing>;
    /// Where a call's recordings come from.
    fn sources(&self) -> Arc<dyn session::Sources>;
}

pub trait Keyboard: Send + Sync {
    /// Get ready to paste: called once the hotkey is watching the keyboards.
    fn prepare(&self) {}
    /// Send the paste shortcut (terminal: Ctrl+Shift+V).
    fn paste(&self, terminal: bool);
    /// Type text key by key (into another computer, through Synergy).
    fn type_text(&self, text: &str);
}

/// The hotkey's own state, which the app asks about and tells.
pub trait Keys: Send + Sync {
    /// Don't report this hold (it isn't a dictation: e.g. the other computer runs its own Dictate).
    fn refuse(&self);
    /// Whether the hold just ended may yet turn out to be the first tap of the transcribe gesture.
    fn undecided(&self) -> bool;
    /// The transcribe gesture has been acted on.
    fn went_again(&self);
    /// When the key that started this hold was pressed.
    fn pressed_at(&self) -> Option<SystemTime>;
}

pub trait Notes: Send + Sync {
    /// A desktop notification: with buttons ([(key, label)]) it stays until dismissed and on_action(key) says
    /// which was clicked (on another thread); without, it goes by itself. image: a PNG's path.
    fn notify(&self, title: &str, body: &str, actions: &[(&str, &str)], on_action: Box<dyn FnOnce(&str) + Send>, image: Option<&Path>);
}

/// Everything the app reaches the outside world through.
pub struct Ports {
    pub speech: Arc<dyn Speech>,
    pub keyboard: Arc<dyn Keyboard>,
    pub notes: Arc<dyn Notes>,
    pub player: Arc<dyn playback::Player>,
    pub model: Arc<dyn Model>,
    pub gpu: Arc<dyn Card>,
    /// The microphones connected now: (name, description), the system's default one first.
    pub microphones: Arc<dyn Fn() -> Vec<microphone::Mic> + Send + Sync>,
    /// Dictate's share of the processor: raised (true) while it works on a dictation, normal again after.
    pub priority: Arc<dyn Fn(bool) + Send + Sync>,
}

/// The graphics card and the language model's server on it (waiting::Gpu), and holding the server for a
/// dictation.
pub trait Card: waiting::Gpu {
    /// Start the server if it isn't running, and keep it loaded until release(): a dictation is on its way.
    fn hold(&self);
    /// The dictation that held it is done: it may be unloaded once it's been unused for a while.
    fn release(&self);
    /// Whether the language model has finished loading.
    fn loaded(&self) -> bool;
    fn as_gpu(self: Arc<Self>) -> Arc<dyn waiting::Gpu>;
}

// --- the real ones ---

pub fn models() -> Arc<dyn Fn() -> Arc<Models> + Send + Sync> {
    static LOADED: OnceLock<Arc<Models>> = OnceLock::new();
    Arc::new(|| {
        LOADED
            .get_or_init(|| match Models::load(&paths::models().to_string_lossy()) {
                Ok(models) => Arc::new(models),
                Err(why) => {
                    dictate_core::log!("speech: {why}");
                    std::process::exit(1);
                }
            })
            .clone()
    })
}

struct RealSpeech;

struct RealRecording(capture::Dictation);

impl Recording for RealRecording {
    fn stop(&self) {
        self.0.stop();
    }

    fn moving(&self) -> Option<Arc<dyn microphone::Recording>> {
        Some(self.0.capture())
    }
}

impl Hearing for live::Ear {
    fn finish(&self) -> String {
        live::Ear::finish(self)
    }
}

impl Speech for RealSpeech {
    fn load(&self) {
        models()();
    }

    fn record(&self, wav: &Path, mic: Option<&str>) -> io::Result<Arc<dyn Recording>> {
        Ok(Arc::new(RealRecording(capture::Dictation::start(wav, capture::Capture::microphone(mic, false))?)))
    }

    fn hear(&self, wav: &Path) -> Arc<dyn Hearing> {
        let models = models();
        Arc::new(live::Ear::start(
            move || models(),
            live::Settings {
                id: 0,
                sink: Box::new(|_| {}),
                whole: true,
                path: Some(wav.to_string_lossy().into_owned()),
                pause: None,
                text: false,
                preview: None,
                piece: (live::PIECE * RATE as f32) as usize,
            },
        ))
    }

    fn sources(&self) -> Arc<dyn session::Sources> {
        Arc::new(session::Real { models: models() })
    }
}

/// The virtual keyboard, made by prepare() (after the hotkey's watching, so it doesn't listen to us); if it
/// can't be made, pasting is only logged.
struct RealKeyboard(OnceLock<Option<paste::Paster>>);

impl RealKeyboard {
    fn paster(&self) -> Option<&paste::Paster> {
        let made = self.0.get_or_init(|| {
            paste::Paster::new().map_err(|err| dictate_core::log!("paste: no virtual keyboard: {err}")).ok()
        });
        made.as_ref()
    }
}

impl Keyboard for RealKeyboard {
    /// The virtual keyboard is made now, not at the first paste: the desktop takes a moment to take up a new
    /// keyboard, and keys pressed on it meanwhile are lost (the first dictation after starting wasn't pasted).
    fn prepare(&self) {
        if self.paster().is_some() {
            dictate_core::log!("paste: the virtual keyboard is ready");
        }
    }

    fn paste(&self, terminal: bool) {
        if let Some(Err(err)) = self.paster().map(|paster| paster.paste(terminal)) {
            dictate_core::log!("paste: couldn't paste: {err}");
        }
    }

    fn type_text(&self, text: &str) {
        if let Some(Err(err)) = self.paster().map(|paster| paster.type_text(text)) {
            dictate_core::log!("paste: couldn't type: {err}");
        }
    }
}

impl Keys for hotkey::Hotkey {
    fn refuse(&self) {
        hotkey::Hotkey::refuse(self);
    }

    fn undecided(&self) -> bool {
        hotkey::Hotkey::undecided(self)
    }

    fn went_again(&self) {
        hotkey::Hotkey::went_again(self);
    }

    fn pressed_at(&self) -> Option<SystemTime> {
        hotkey::Hotkey::pressed_at(self)
    }
}

impl Notes for notify::Notifier {
    fn notify(&self, title: &str, body: &str, actions: &[(&str, &str)], on_action: Box<dyn FnOnce(&str) + Send>, image: Option<&Path>) {
        notify::Notifier::notify(self, title, body, actions, on_action, image);
    }
}

/// pw-play, as playback wants a player: it says a recording has ended however it ended.
struct RealPlayer(capture::Player);

impl playback::Player for RealPlayer {
    fn play(&self, path: &Path, ended: Box<dyn FnOnce() + Send>) {
        let ended = Arc::new(Mutex::new(Some(ended)));
        let done = ended.clone();
        let started = self.0.play(path, move || {
            if let Some(ended) = done.lock().unwrap().take() {
                ended();
            }
        });
        if let Err(err) = started {
            dictate_core::log!("playback: couldn't play {}: {err}", path.display());
            let ended = ended.lock().unwrap().take();
            if let Some(ended) = ended {
                std::thread::spawn(ended); // (not from inside play())
            }
        }
    }

    fn stop(&self) {
        self.0.stop();
    }
}

/// The language model's server, and where its things are.
pub struct RealCard {
    pub server: Arc<llm::Server>,
    pub setup: llm::Setup,
}

impl RealCard {
    fn where_to(&self) -> &'static str {
        if llm::gpu_ok(&self.setup) { "gpu" } else { "cpu" }
    }
}

impl waiting::Gpu for RealCard {
    fn ok(&self) -> bool {
        llm::gpu_ok(&self.setup)
    }

    fn present(&self) -> bool {
        llm::gpu_present(&self.setup)
    }

    fn mode(&self) -> Option<String> {
        self.server.mode()
    }

    fn keep(&self, on: bool) {
        self.server.keep(on);
    }

    fn to_gpu(&self) {
        if llm::gpu_ok(&self.setup) {
            self.server.to_gpu(&self.setup);
        }
    }

    fn warm(&self) {
        self.server.warm(&self.setup, self.where_to(), false);
    }
}

impl Card for RealCard {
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

/// Where the language model's server and its models are, in the folder Dictate's installed in.
pub fn setup(root: &Path) -> llm::Setup {
    let at = |path: &str| root.join(path).to_string_lossy().into_owned();
    llm::Setup {
        server: at("bin/llama/llama-server"),
        gpu_model: at("models/qwen3.5-9b-q4_k_m.gguf"),
        cpu_model: at("models/qwen3.5-4b-q4_k_m.gguf"),
        context: 8192,
        idle: 30.0,
    }
}

/// The real microphone, keyboard, models and desktop. on_playing(playing): a recording is being played back,
/// or no longer (so a call being transcribed isn't given it as what "they" said).
pub fn real(root: PathBuf, on_playing: impl Fn(bool) + Send + Sync + 'static) -> Ports {
    let (server, setup) = (llm::Server::new(), setup(&root));
    Ports {
        speech: Arc::new(RealSpeech),
        keyboard: Arc::new(RealKeyboard(OnceLock::new())),
        notes: Arc::new(notify::Notifier::desktop()),
        player: Arc::new(RealPlayer(capture::Player::new(on_playing))),
        model: Arc::new(llm::Asked { server: server.clone(), setup: setup.clone() }),
        gpu: Arc::new(RealCard { server, setup }),
        microphones: Arc::new(microphone::connected_now),
        priority: Arc::new(dictate_core::priority::set),
    }
}
