//! The local language model: a llama-server started on demand, and asking it things.
//!
//! warm() (at hotkey-down) starts it on the GPU (Vulkan: the larger model) or the CPU (the smaller one), as
//! Dictate says, so the model is loading while you speak. It's stopped after `idle` seconds unused, so it
//! doesn't hold the graphics card while you game. It only listens on 127.0.0.1. One server is shared by
//! everything: dictations (held from hotkey-down until pasted) and, while transcribing, the topics and the
//! summary (kept loaded for the whole call).
use std::net::TcpListener;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const SPARE_VRAM_MB: u64 = 2000; // free VRAM needed beyond the model's own size to use the GPU
const MAX_GPU_BUSY: u64 = 30; // % busy above which we assume a game/app is using the GPU
const DISCRETE: u64 = 8 << 30; // bytes of VRAM: more than this is the discrete card, not the iGPU
const OVERHEAD: u64 = 64; // tokens the chat template adds around a prompt
const LOAD_TIMEOUT: Duration = Duration::from_secs(60); // to wait for the model to load

/// Something that answers as the language model does: the real one (Asked), or a test's stand-in. What the
/// rest of the engine asks through (refine.rs, topics.rs, summary.rs), so it can be tested without a model.
pub trait Model: Send + Sync {
    /// The model's answer to user under system: as JSON matching schema, if given. hold: the caller is a
    /// dictation, which releases the server once it's pasted.
    fn chat(&self, system: &str, user: &str, max_tokens: u64, temperature: f64, schema: Option<&Value>, timeout: Duration, hold: bool) -> Result<String, Wrong>;

    /// Whether a prompt leaves room in the context for an answer of max_tokens.
    fn fits(&self, system: &str, user: &str, max_tokens: u64) -> Result<bool, Wrong>;

    /// "gpu" or "cpu": where the loaded model runs (the larger one on the GPU), or None if none is loaded.
    fn mode(&self) -> Option<String>;

    /// The answer as JSON matching schema (the topics of a call).
    fn ask(&self, system: &str, user: &str, schema: &Value, max_tokens: u64) -> Result<String, Wrong> {
        self.chat(system, user, max_tokens, 0.0, Some(schema), Duration::from_secs(120), false)
    }

    /// The answer as text (the live summary of a call).
    fn write(&self, system: &str, user: &str, max_tokens: u64) -> Result<String, Wrong> {
        self.chat(system, user, max_tokens, 0.2, None, Duration::from_secs(180), false)
    }
}

/// The real model: the server, with where its things are; loaded on the GPU if the card's free when it's
/// first needed, else on the CPU.
pub struct Asked {
    pub server: Arc<Server>,
    pub setup: Setup,
}

impl Asked {
    fn where_to(&self) -> &'static str {
        if gpu_ok(&self.setup) { "gpu" } else { "cpu" }
    }
}

impl Model for Asked {
    fn chat(&self, system: &str, user: &str, max_tokens: u64, temperature: f64, schema: Option<&Value>, timeout: Duration, hold: bool) -> Result<String, Wrong> {
        self.server.chat(&self.setup, self.where_to(), system, user, max_tokens, temperature, schema, timeout, hold)
    }

    fn fits(&self, system: &str, user: &str, max_tokens: u64) -> Result<bool, Wrong> {
        self.server.fits(&self.setup, self.where_to(), system, user, max_tokens)
    }

    fn mode(&self) -> Option<String> {
        self.server.mode()
    }
}

/// Where things are, and how long things last (Dictate says, with each request).
#[derive(Clone, Default, PartialEq)]
pub struct Setup {
    pub server: String,
    pub gpu_model: String,
    pub cpu_model: String,
    pub context: u64, // tokens: the prompt and the answer together
    pub idle: f64,    // seconds unused before unloading
}

impl Setup {
    pub fn from(value: &Value) -> Self {
        let text = |name: &str| value[name].as_str().unwrap_or("").to_string();
        Self {
            server: text("server"),
            gpu_model: text("gpu_model"),
            cpu_model: text("cpu_model"),
            context: value["context"].as_u64().unwrap_or(8192),
            idle: value["idle"].as_f64().unwrap_or(30.0),
        }
    }
}

/// The discrete card's (free VRAM in MB, % busy), if there is one: AMD cards, through amdgpu's sysfs.
fn card() -> Option<(u64, u64)> {
    for entry in std::fs::read_dir("/sys/class/drm").ok()?.flatten() {
        let device = entry.path().join("device");
        let number = |name: &str| std::fs::read_to_string(device.join(name)).ok()?.trim().parse::<u64>().ok();
        if !entry.file_name().to_string_lossy().starts_with("card") {
            continue;
        }
        let Some(total) = number("mem_info_vram_total").filter(|total| *total > DISCRETE) else { continue };
        if let (Some(used), Some(busy)) = (number("mem_info_vram_used"), number("gpu_busy_percent")) {
            return Some((total.saturating_sub(used) >> 20, busy));
        }
    }
    None
}

/// Whether the larger model would fit on the GPU now.
pub fn gpu_ok(setup: &Setup) -> bool {
    let Ok(model) = std::fs::metadata(&setup.gpu_model) else { return false };
    card().is_some_and(|(free, busy)| free > (model.len() >> 20) + SPARE_VRAM_MB && busy < MAX_GPU_BUSY)
}

/// Whether there's a GPU the larger model could use, when it's free (else it's always the CPU).
pub fn gpu_present(setup: &Setup) -> bool {
    std::path::Path::new(&setup.gpu_model).exists() && card().is_some()
}

#[derive(Default)]
struct State {
    setup: Setup,
    child: Option<Child>,
    mode: Option<String>,
    hold: bool,    // a dictation is using it
    keep: u32,     // calls being transcribed, or finished (keep(true) each, keep(false) when they're done)
    busy: u32,     // requests being answered (never unloaded mid-answer: on the CPU one can take minutes)
    loaded: bool,  // it has answered since it was started: the model's loaded
    last: Option<Instant>, // when it was last used
    port: u16,     // chosen at first start
}

impl State {
    fn running(&mut self) -> bool {
        self.child.as_mut().is_some_and(|child| matches!(child.try_wait(), Ok(None)))
    }
}

pub struct Server {
    state: Mutex<State>,
    launcher: Mutex<Sender<(Command, Sender<std::io::Result<Child>>)>>,
}

/// What went wrong asking: the server can't be reached or said no, or its answer was cut off (at max_tokens, or
/// the end of the context: it isn't whole, and half an answer is never taken for a whole one).
#[derive(Debug)]
pub enum Wrong {
    Server(String),
    Cut(String),
}

impl Server {
    pub fn new() -> Arc<Self> {
        // Processes are started from one thread that lasts as long as we do: the signal that stops the server
        // with us fires when the *thread* that started it ends.
        let (launcher, requests) = channel::<(Command, Sender<std::io::Result<Child>>)>();
        std::thread::spawn(move || {
            for (mut command, done) in requests {
                let _ = done.send(command.spawn());
            }
        });
        let server = Arc::new(Self { state: Mutex::default(), launcher: Mutex::new(launcher) });
        let ours = server.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(5));
                ours.stop(true);
            }
        });
        server
    }

    /// "gpu" or "cpu": where the loaded model runs (the larger one on the GPU), or None if none is loaded.
    /// Whether the model has finished loading (it's running, and has answered since it was started).
    pub fn loaded(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        state.running() && state.loaded
    }

    pub fn mode(&self) -> Option<String> {
        let mut state = self.state.lock().unwrap();
        if state.running() { state.mode.clone() } else { None }
    }

    /// Start the server if it isn't running (without waiting for it to load); with hold, keep it loaded until
    /// release(). mode: "gpu" or "cpu".
    pub fn warm(&self, setup: &Setup, mode: &str, hold: bool) {
        let mut state = self.state.lock().unwrap();
        state.setup = setup.clone();
        if state.port == 0 {
            state.port = TcpListener::bind("127.0.0.1:0").and_then(|socket| socket.local_addr()).map_or(0, |at| at.port());
        }
        state.hold |= hold;
        state.last = Some(Instant::now());
        if state.running() {
            return;
        }
        state.mode = Some(mode.into());
        state.loaded = false;
        let (model, device) = if mode == "gpu" {
            (&setup.gpu_model, ["--device", "Vulkan0", "-ngl", "99"])
        } else {
            (&setup.cpu_model, ["--device", "none", "-ngl", "0"])
        };
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8).to_string();
        let mut command = Command::new(&setup.server);
        command
            .args(["-m", model, "--host", "127.0.0.1", "--port", &state.port.to_string(), "-c", &setup.context.to_string()])
            .args(["--no-webui", "--reasoning", "off", "-t", &threads])
            .args(device)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            // if we exit or crash, the server (and its VRAM) goes too; llama-server can hang on SIGTERM
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        let (done, started) = channel();
        let _ = self.launcher.lock().unwrap().send((command, done));
        match started.recv() {
            Ok(Ok(child)) => {
                state.child = Some(child);
                crate::log!("llm: loading {} on {mode}", model.rsplit('/').next().unwrap_or(model));
            }
            // refining is skipped (the transcript is used as it is) until this is fixed
            Ok(Err(err)) => crate::log!("llm: can't start llama-server: {err}"),
            Err(_) => {}
        }
    }

    /// The dictation that warmed it is done: it may be unloaded once it's been unused for `idle` seconds.
    pub fn release(&self) {
        let mut state = self.state.lock().unwrap();
        (state.hold, state.last) = (false, Some(Instant::now()));
    }

    /// Keep the server loaded (while transcribing, for its topics), however long it's unused, until as many
    /// keep(false) as keep(true).
    pub fn keep(&self, on: bool) {
        let mut state = self.state.lock().unwrap();
        state.keep = if on { state.keep + 1 } else { state.keep.saturating_sub(1) };
        state.last = Some(Instant::now());
    }

    fn busy(&self, on: bool) {
        let mut state = self.state.lock().unwrap();
        state.busy = if on { state.busy + 1 } else { state.busy.saturating_sub(1) };
        state.last = Some(Instant::now());
    }

    pub fn stop(&self, if_idle: bool) {
        let mut state = self.state.lock().unwrap();
        let unused = state.last.is_none_or(|last| last.elapsed().as_secs_f64() >= state.setup.idle);
        if if_idle && (state.hold || state.keep > 0 || state.busy > 0 || !unused) {
            return;
        }
        let Some(mut child) = state.child.take() else { return };
        state.loaded = false;
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(3);
        while matches!(child.try_wait(), Ok(None)) {
            if Instant::now() > deadline {
                let _ = child.kill(); // llama-server sometimes ignores SIGTERM
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.wait();
        crate::log!("llm: unloaded");
    }

    /// If the smaller model is loaded on the CPU (the GPU was busy) and nothing is being refined: load the
    /// larger one on the GPU instead (Dictate has seen that it's free now). Returns whether it did.
    pub fn to_gpu(&self, setup: &Setup) -> bool {
        {
            let mut state = self.state.lock().unwrap();
            if !(state.running() && state.mode.as_deref() == Some("cpu") && !state.hold) {
                return false;
            }
        }
        self.stop(false);
        self.warm(setup, "gpu", false);
        true
    }

    /// Start the model if need be (mode: where, if it isn't running), and wait for it to finish loading.
    fn ready(&self, setup: &Setup, mode: &str, hold: bool) -> Result<(), Wrong> {
        self.warm(setup, mode, hold);
        let deadline = Instant::now() + LOAD_TIMEOUT;
        while Instant::now() < deadline {
            if !self.state.lock().unwrap().running() {
                return Err(Wrong::Server("llama-server isn't running".into()));
            }
            if self.post("/health", None, Duration::from_secs(1)).is_ok() {
                self.state.lock().unwrap().loaded = true;
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    fn post(&self, path: &str, body: Option<&Value>, timeout: Duration) -> Result<Value, Wrong> {
        let url = format!("http://127.0.0.1:{}{path}", self.state.lock().unwrap().port);
        let answer = match body {
            Some(body) => ureq::post(&url).timeout(timeout).send_json(body),
            None => ureq::get(&url).timeout(timeout).call(),
        };
        let answer = answer.map_err(|err| Wrong::Server(err.to_string()))?;
        answer.into_json().map_err(|err| Wrong::Server(err.to_string()))
    }

    /// How many tokens text is, to the model loaded.
    pub fn tokens(&self, setup: &Setup, mode: &str, text: &str) -> Result<u64, Wrong> {
        self.ready(setup, mode, false)?;
        let answer = self.post("/tokenize", Some(&json!({"content": text})), Duration::from_secs(10))?;
        answer["tokens"].as_array().map(|tokens| tokens.len() as u64).ok_or_else(|| Wrong::Server("no tokens in the answer".into()))
    }

    /// Whether a prompt leaves room in the context for an answer of max_tokens.
    pub fn fits(&self, setup: &Setup, mode: &str, system: &str, user: &str, max_tokens: u64) -> Result<bool, Wrong> {
        Ok(self.tokens(setup, mode, system)? + self.tokens(setup, mode, user)? + OVERHEAD + max_tokens <= setup.context)
    }

    /// The model's answer to user under system (as JSON matching schema, if given). Waits for it to load. hold:
    /// the caller is a dictation, which releases the server once it's pasted.
    #[allow(clippy::too_many_arguments)]
    pub fn chat(
        &self, setup: &Setup, mode: &str, system: &str, user: &str, max_tokens: u64, temperature: f64,
        schema: Option<&Value>, timeout: Duration, hold: bool,
    ) -> Result<String, Wrong> {
        self.ready(setup, mode, hold)?;
        let mut body = json!({
            "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
            "temperature": temperature, "max_tokens": max_tokens, "chat_template_kwargs": {"enable_thinking": false},
        });
        if let Some(schema) = schema {
            body["response_format"] = json!({"type": "json_schema", "json_schema": {"schema": schema}});
        }
        self.busy(true);
        let answer = self.post("/v1/chat/completions", Some(&body), timeout);
        self.busy(false);
        let answer = answer?;
        let choice = &answer["choices"][0];
        let Some(text) = choice["message"]["content"].as_str() else {
            return Err(Wrong::Server("no answer in what llama-server sent".into()));
        };
        if choice["finish_reason"] == "length" {
            let end: String = text.chars().rev().take(60).collect::<Vec<_>>().into_iter().rev().collect();
            return Err(Wrong::Cut(format!("the answer was cut off after {max_tokens} tokens: …{end:?}")));
        }
        Ok(text.trim().to_string())
    }
}
