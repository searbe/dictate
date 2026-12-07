# Dictate: the technical details

What's under the hood, how to set it up, and how to check it stays on your computer. For what
Dictate does, see the [README](../README.md).

## How it works
- **Hotkey:** the keyboard is read directly (evdev on Linux), so **Ctrl+Win** works in every app, and any other key
  pressed with it (e.g. Ctrl+Win+→ to switch desktop) is left to its own shortcut: the dictation ends there, unpasted, but what was said is
  kept in Dictations and copied, with a toast by the capsule saying so. Space with it makes the dictation
  hands-free: it goes on after you let go, through Ctrl+Win alone or other shortcuts, until Ctrl+Win+Space again. Transcribe mode starts or stops
  on two taps of Win with Ctrl held, each under half a second, the second within a second of the first. A longer
  press is always a dictation, so pressing Win again at the end of one, or tapping and then holding Win to speak,
  dictates and doesn't transcribe.
- **Microphone:** decided in one place (`core/src/microphone.rs`): the first connected one in the order set on the
  Settings page, checked every 2 seconds. When it changes (a headset switched on or off, one plugged in or out, the
  order changed), every recording of the microphone that's running, a dictation or a call, is moved to it by
  PipeWire as it's recorded: nothing's restarted, and it carries on in the same file. Its transcription listens
  afresh from there: the speech detector, still tuned to a loud microphone, took a quiet one's speech (a headset can
  be 20–40 times quieter than a webcam) for background. The Settings page shows it.
  Microphones seen for the first time join the end of the list (the system's default one first), so until you change
  the order it's the default one. A wireless headset that's switched off, its dongle still plugged in, doesn't count
  as connected where Dictate can ask its dongle (so far the Corsair HS70 Pro Wireless): muted, it still does, and is
  recorded (`core/src/headsets.rs`).
- **Speech:** [Parakeet TDT 0.6B v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) on the CPU, via
  [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx), with [Silero VAD](https://github.com/snakers4/silero-vad)
  finding the pauses. A dictation is recognised whole, pauses and all, not stretch by stretch: cut at every short
  pause, the model had only a few words to go on at a time and the speech detector dropped quiet or mumbled words
  (on a day's dictations, whole fixed "call request branch" → "pull request branch", "play spodges" → "clay
  splodges" and stray capitals at each cut). Past 30 seconds it's cut at the next pause, each piece recognised in
  the background as you speak (a minute in one piece took 1.4 s, four minutes 12 s). The piece being said is
  recognised again at each pause, so after letting go the text is ready at once if you'd paused, otherwise in
  about 0.2 s (0.8 s for a 36-second dictation). Transcribe mode still recognises each stretch as it ends.
- **Cleanup and refinements:** [Qwen3.5](https://huggingface.co/Qwen/Qwen3.5-9B) in
  [llama.cpp](https://github.com/ggml-org/llama.cpp): 9B on the GPU (Vulkan)
  when one's free, 4B on the CPU otherwise. It's loaded while you speak and unloaded after 30 seconds unused, so it
  doesn't hold the graphics card while you game. A change that looks wrong (too much reworded, an answer instead of a
  cleanup) is thrown away and your words are pasted as they were.
- **Pasting:** the text goes on the clipboard and into the focused app with Ctrl+V (Ctrl+Shift+V in terminals); while
  your keyboard controls another computer (Synergy and similar), it's typed instead. Both are decided when you
  release Ctrl+Win: which computer has the keyboard, and the focused app (found through KWin, for per-app
  refinements).
- **Transcribe mode** records the computer's speakers (PipeWire's monitor) and your microphone separately:
  - **Speakers:** a segmentation model ([pyannote segmentation 3.0](https://huggingface.co/pyannote/segmentation-3.0))
    finds where the voice changes, however quick the turns, and voiceprints
    ([TitaNet small](https://catalog.ngc.nvidia.com/orgs/nvidia/teams/nemo/models/titanet_small)) tell which person
    each part is. A line is shown at once with the voice heard last, and settled about 10 seconds later: the
    segmenter tells a change better once it has heard what follows.
  - **Echo:** without headphones, the microphone hears the speakers too: what it heard is checked against what the
    speakers played (sound and words), so the call isn't written down twice as you.
  - **Topics and summary:** the refinement model updates the topics about every 20 seconds and the summary about
    every 30, from what's been said since. Every 1,500 words or so, that slice of the call is also summarised on its
    own; when you stop, the final summary is made from the slices' summaries (a short call, from all of it), so it
    has read everything once, and fits the model's context however long the call. A request that wouldn't leave room
    for the answer isn't sent as it is, and an answer cut off at its limit isn't kept.
  - **Waiting for the graphics card:** the slices and the final pass (the last topics and the final summary) are
    written by the larger model on the graphics card. While it's busy (a game), they wait, the capsule shows a
    sand timer, and clicking it offers to use the CPU instead (slower, rougher). The live topics and summary don't
    wait. A final pass still waiting when Dictate quits is done the next time it starts.
  - **Deleting part of one:** right-click a paragraph of a saved transcript to delete from it to the end, or
    everything before it: its text and its recordings of that time (and the copy mixed to play back), its topics
    left with nothing, and the voices only heard there. Its summary is written again from what's left.
  - **Left running by mistake:** closing the window during a call brings up a reminder (once a day) that it's still
    transcribing. After five minutes with nothing transcribed, it's paused: nothing is transcribed, and the
    recordings get silence instead of what's heard. An alert stays above other windows until you choose Resume or
    Stop now; closed any other way, it stops. A sound meanwhile flashes the capsule and tray icon; clicking the
    capsule brings the alert to the front, and so does Ctrl+Win, which doesn't dictate until you've chosen.

- **Claude Code (`/meeting-notes`):** a skill that lets a Claude Code session ask Dictate for transcripts about
  something, whenever you run it or Claude decides they'd help, and when they were if you said ("this morning":
  calls going on then come first). Dictate asks you in a window which to share, if any, and of each any of its summary, topics and transcript;
  nothing is shared otherwise, and it's off until you turn on "Let Claude Code ask for transcripts" in Settings.
  The request comes over a Unix socket in your runtime folder, from your own user only. Installing the skill
  (in Settings) also adds a deny rule to `~/.claude/settings.json` so Claude
  Code's file tools and file commands can't read `data/` themselves; Settings can turn that off for development.
  It doesn't stop a program that opens the files itself, unless Claude Code's sandbox is on. What you share is
  sent to Anthropic as part of that conversation.

Each file in `core/src/` explains itself at the top, with what was measured to choose how it works.

## Recommended hardware
| | Minimum | Recommended |
|---|---|---|
| **CPU** | Any 64-bit x86 from the last ~6 years | 8 cores or more, if refining text on the CPU |
| **RAM** | 8 GB | 16 GB or more |
| **GPU** | None: everything can run on the CPU | 8 GB+ of free video memory (12 GB+ card), any Vulkan GPU |
| **Disk** | ~12 GB for the models | SSD, so the models load quickly |
| **Microphone** | Built-in | A headset or close-up mic: the biggest single help in noisy rooms |

Transcription takes 0.1 s or less after you let go. Refining is the slow part: cleanup and a refinement are two
passes of the model, about 1 s each with a free GPU (a Radeon RX 9070 XT, 9B model) and 2–4 s each on a Ryzen 7
9800X3D (4B model), for a sentence or two; the time grows with the length of the dictation. The integrated graphics
of that processor was measured too: about half its speed, so it isn't used.

## Setup (self-contained)
`./setup.sh` installs into this folder and nothing anywhere else, and is safe to re-run:
- `models/`: Parakeet TDT 0.6B v3 (~2.5 GB, speech), Silero VAD, TitaNet small (40 MB, voices), pyannote segmentation (6 MB, where voices change), and Qwen3.5 4B (~2.7 GB, CPU) and 9B (~5.7 GB, GPU) for refinement.
- `bin/llama/`: a llama.cpp release (Vulkan), used for refinement.
- `target/`: Dictate itself, `target/release/dictate`, built from `core/` and `app/`.
- `data/`: your dictations, recordings, transcripts, settings, refinements and vocabulary.

Delete the folder to remove the app completely.

### Linux (SteamOS / KDE Plasma): the main platform
`./setup.sh`, then `target/release/dictate`, or Dictate from the Start menu. SteamOS has no C compiler, so
setup builds in a container (podman, which SteamOS ships); the first build takes a few minutes.
To start it at login, tick **Run at startup** in the menu (adds `~/.config/autostart/dictate.desktop`; unticking removes it).

Dictate uses GTK 4 through X11 (XWayland on a Wayland desktop): only there can the capsule be put where you
left it and kept above other windows.

### Ubuntu 24.04+ / Debian (untested since the move to Rust)
`./setup.sh` as above. On Ubuntu and Debian (and derivatives such as Mint and Pop!_OS) it first asks for your sudo password to:
- install the system packages SteamOS already ships, if missing: GTK 4, PipeWire's `pw-record`/`pw-play`, and the Vulkan loader;
- add `/etc/udev/rules.d/70-dictate.rules`, if your session can't already read the keyboards and `/dev/uinput`. It gives the logged-in user access (as Steam's rules do on SteamOS); log out and back in if the hotkey doesn't work at once. This lets any program you run read your keyboard, which is how the global hotkey works.

Building needs podman, or Rust with a C compiler, cmake and `libgtk-4-dev`.

Focused-app detection uses KWin, so per-app refinements need KDE (Kubuntu); on GNOME the tray icon needs Ubuntu's AppIndicator extension (on by default).

### macOS and Windows
Not supported. The Python version (tag `python-final`) had untested support for both;
[PLATFORMS.md](PLATFORMS.md) records how it worked, for adding them back.

## Checking that it's local only
To check that Dictate makes no network connections, on Linux after setup, run:

```sh
python3 scripts/prove_local.py
```

It runs Dictate, with the real models, in a sandbox with no network, records every network call of every process,
and ends with `RESULT: LOCAL ONLY` only if they all stayed on this computer. `--live` does the same with your actual
Dictate, keyboard and microphone (quit Dictate first). It needs `bubblewrap` and `strace` (SteamOS has both; on
Ubuntu: `sudo apt install bubblewrap strace`).

## Code
Dictate is one Rust program in two crates. Until December 2026 it was a Python (GTK 3) app: tag `python-final`.
- **The engine** (`core/`, the library `dictate_core`, no GTK in it), one file per subject in `core/src/`:
  - **Dictating:** `hotkey.rs`, `capture.rs` (recording a dictation, playing one back), `live.rs` (speech to
    text as it's recorded), `models.rs` (the speech and voice models), `refine.rs` (cleanup and refinements),
    `llm.rs` (the local model: llama-server, started on demand), `paste.rs`, `activewin.rs` (the focused
    window), `remote.rs` (another computer has the keyboard), `microphone.rs`, `headsets.rs`, `notify.rs`.
  - **Transcribe mode:** `session.rs` (a call from start to stop), `record.rs` (recording it), `call.rs` (who
    said what), `voices.rs`, `echo.rs`, `topics.rs`, `summary.rs`, `transcripts.rs` (the saved files),
    `waiting.rs` (waiting for the graphics card), `sharing.rs` (Claude Code).
  - **Your data:** `settings.rs`, `history.rs` (dictations), `refinements.rs` (refinements and vocabulary),
    `remembered.rs` (voices), and `store.rs`, which every save goes through (written to a temporary file, then
    swapped in, so a crash never leaves a half-written file). The built-in prompts are text files in
    `core/prompts/`.
- **The app** (`app/`, the program `dictate`, GTK 4): `app.rs` (the dictation pipeline and transcribe mode,
  tying the rest together), `ports.rs` (everything it reaches the outside world through, so the tests can stand
  in for it), `capsule.rs`, `menu.rs` (the capsule's menu, also in the tray), `tray.rs`, `xwin.rs` (placing
  windows and keeping them on top, through X11), `hub.rs` (the Dictate window and its sidebar), one file per
  page in `pages/`, `huds.rs` (the picker, reminders and dialogs), `share_window.rs`, `design.rs`, `design/`
  and `style.css` (the design system), `harness/` (the tests' stand-ins and commands, used only with
  `DICTATE_TEST` set).
- **Building:** `./cargo.sh build --release` (cargo in podman: SteamOS has no C compiler), or
  `cargo build --release` where there's one. Unit tests: `./cargo.sh test --release`.
- `scripts/`: `fetch.py` (downloads, used by setup), `test.py` (the behaviour tests: see
  [TESTING.md](TESTING.md)), `prove_local.py`, `meeting_notes.py` (what the Claude Code skill runs).
- `tests/` and `scripts/` are Python: lint with `.venv/bin/ruff check tests scripts` (configured in
  `pyproject.toml`).
- How the UI is designed, and the rules for changing it: [design/DESIGN.md](design/DESIGN.md).
- Not carried over from the Python version (they're at `python-final`): the benchmarks (`bench.py`,
  `bench_voices.py`, `bench_topics.py`), `replay_call.py`, `resummarise.py` and `make_screenshots.py`.

## Data
`data/` (not in git; `DICTATE_DATA` moves it): `dictations.jsonl`, recordings in `audio/` and `transcripts/`
(transcripts are Markdown, with their topics, summary and voiceprints beside them), `refinements.json`,
`summary.txt` (your live summary prompt, if you've changed it), `vocab.txt`, `voices.json` (remembered voices, if
on) and `state.json`. Logs go to `journalctl --user` when started from the desktop.

## Licenses
Dictate is MIT: see [LICENSE](../LICENSE). The models and tools the setup scripts download come under their own licenses: [Parakeet TDT](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3), [Qwen3.5](https://huggingface.co/Qwen/Qwen3.5-9B), [Silero VAD](https://github.com/snakers4/silero-vad), [TitaNet](https://catalog.ngc.nvidia.com/orgs/nvidia/teams/nemo/models/titanet_small), [pyannote segmentation](https://huggingface.co/pyannote/segmentation-3.0), [llama.cpp](https://github.com/ggml-org/llama.cpp) and [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx).
