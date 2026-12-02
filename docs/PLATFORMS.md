# macOS and Windows

What the Python version did on macOS and Windows, kept so they can be added back to the Rust version.
The code is at the tag `python-final` (commit `dfe81d8`), the last one with both: mostly `dictate/osio.py`.

Both were written but never tested: the docs called them "untested", and every platform-conditional
test was skipped off Linux.

## Features

| Feature | macOS | Windows |
| --- | --- | --- |
| Dictation: hold the hotkey, transcribe, refine, paste | Yes, **Ctrl+Cmd** (Option is Alt) | Yes, **Ctrl+Win** |
| Hands-free (Space), Alt + letter refinements | Yes: the same `Chord` state machine as Linux | Yes |
| Transcribe mode (calls) and the Transcripts window | No | No |
| Per-app refinements | App name; window titles only with Screen Recording | App (exe name) and window title |
| Ctrl+Shift+V in terminals | No: Linux only | No |
| Typing into another computer (Synergy) | Code exists; see Gotchas | Same |
| Following a change of microphone mid-recording | No | No |
| Skipping a wireless headset that is off | No (`/dev/hidraw`, Linux only) | No |
| Sharing transcripts with Claude Code | No (Unix socket, Linux only) | No |

Transcribe mode needs to record what the computer plays. `osio.HEARS_SPEAKERS` was true on Linux only:
elsewhere the menu hid Transcribe and Transcripts, the two-tap gesture only logged "not available", and
`Recorder.start(speakers=True)` raised `NotImplementedError`. Echo cancellation was never reached.

## Mechanisms

The UI was GTK 3 through PyGObject on all three. pynput and sounddevice were installed off Linux only.

| Capability | macOS | Windows |
| --- | --- | --- |
| Hotkey | `pynput.keyboard.Listener`; Cmd is "meta" | The same; Win is "meta" |
| Recording | `sounddevice.RawInputStream`, 16 kHz mono int16, its callback writing a WAV | The same |
| Microphone list | `sounddevice.query_devices()` with input channels, default first, known by name | The same |
| Paste | `pynput.keyboard.Controller`: Cmd+V | The same: Ctrl+V |
| Typing | `Controller.type()` a line at a time, Shift+Enter between lines | The same |
| Clipboard | `Gtk.Clipboard` | The same |
| Playback | WAV read into numpy, `sounddevice.play()`; `sounddevice.wait()` on a thread; `sounddevice.stop()` | The same |
| Notifications | None: only logged | The same |
| Tray | None: the capsule's right-click menu | `Gtk.StatusIcon`, 32 px, tooltip "Dictate: status"; left or right click opens the menu |
| Active window | `NSWorkspace.frontmostApplication()` for pid and `localizedName()`; title from `Quartz.CGWindowListCopyWindowInfo` (on-screen only): the first window with that pid at layer 0 | `user32`: `GetForegroundWindow`, `GetWindowTextW`, `GetWindowThreadProcessId`; `kernel32`: `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`, `QueryFullProcessImageNameW`. Class is the exe's name without ".exe" |
| Autostart | `~/Library/LaunchAgents/local.dictate.plist`: `Label` `local.dictate`, `RunAtLoad`, `ProgramArguments` (Python, `dictate.py`) | Value `Dictate` under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`: `"pythonw.exe" "dictate.py"` |
| GPU for the LLM | Metal (`-ngl 99`) when `sysctl -n hw.memsize` is 16 GB or more | Vulkan (`--device Vulkan0 -ngl 99`) on NVIDIA when `nvidia-smi` shows enough free memory and under 30% busy |
| llama.cpp build | `macos-arm64.tar.gz` or `macos-x64.tar.gz` | `win-vulkan-x64.zip`; the server is `llama-server.exe` |

## Gotchas

**Hotkey**

- **macOS letters are matched by virtual key code** (ANSI layout, table `MAC_LETTERS`), because Option
  changes the typed character. Windows uses virtual keys 65-90.
- **macOS needs the Input Monitoring permission**, for the app Dictate is launched from.
- **AltGr counts as Alt.**
- **pynput gives no time for a key press**, so latency logs count from when the callback ran. evdev
  gives the kernel's timestamp.
- **None of Linux's keyboard handling exists here:** keyboards coming and going, letting go of a
  vanished keyboard's keys, ignoring mouse buttons, ignoring Dictate's own virtual keyboard.

**Recording and playback**

- **`move()` returns false:** sounddevice carries on with the microphone it started with.
- **Recording and playback run inside Dictate,** not in child processes as on Linux.

**Pasting and typing**

- **macOS needs the Accessibility permission** to paste.
- **New lines are typed as Shift+Enter:** a new line without sending a chat message.
- **Text is made plain first** (`osio.plain`): typographic quotes and dashes become ASCII, accents are
  dropped. Linux waits 3 ms a key so Synergy keeps up; here there is no wait.
- **Typing was probably never reached** *(inferred)*: it runs when the keyboard drives another
  computer, which `remote.py` learns from KWin (Linux only) or Synergy's log, looked for at Linux paths.

**Active window**

- **macOS shows window titles only with the Screen Recording permission.** Without it, only the app.
- **AppKit and Quartz come with pynput's dependencies.**
- **Asked when a dictation ends, not watched.** Linux's KWin script reports each switch; `on_switch`
  callbacks never ran here.
- **Dictate's own windows are skipped** by pid, keeping the previous answer. Any failure is logged and
  leaves no app context: it never breaks a dictation.

**Tray:** GTK 3 has no menu-bar icon on macOS.

**GPU**

- **macOS checks RAM only,** because Apple Silicon shares it with the GPU. It doesn't check load, or
  that the Mac is Apple Silicon.
- **Windows without `nvidia-smi` uses the CPU.** Free memory must exceed the model's size plus 2,000 MB.
- **The `nvidia-smi` answer is parsed as one line:** with two cards it doesn't parse, so the CPU is used.

**Processes and startup**

- **Windows starts `llama-server` and `nvidia-smi` with `CREATE_NO_WINDOW`** (0x08000000): no console.
- **Only Linux ties `llama-server` to Dictate's life** (`PR_SET_PDEATHSIG`). The others had nothing.
- **Windows runs under `pythonw.exe`** (no console window), so `sys.stdout` is `None` and nothing is
  logged.
- **Windows GTK lives in `gtk\`:** `bootstrap()` adds `gtk\bin` as a DLL directory and to `PATH`, and
  sets `GI_TYPELIB_PATH` and `XDG_DATA_DIRS`.
- **Windows has no SIGTERM or SIGINT handler** (`GLib.unix_signal_add`).
- **llama.cpp archives are laid out differently per platform:** `fetch.py` searches for `llama-server*`.
  It sets the executable bit except on Windows.

## Install

**macOS** (`setup-mac.sh`, Apple Silicon or Intel)

1. Needs Homebrew. `brew install python@3.14 gtk+3 pygobject3 adwaita-icon-theme`.
2. `.venv` with `--system-site-packages`, to reuse Homebrew's GTK bindings; `pip install -e .`.
3. `scripts/fetch.py` downloads the models and llama.cpp.
4. Run `.venv/bin/python dictate.py`. Grant Microphone, Input Monitoring and Accessibility (Screen
   Recording optional) to the launching app, then restart Dictate.

**Windows 10/11 x64** (`setup-windows.ps1`)

1. Needs Python 3.14 (`winget install -e --id Python.Python.3.14`): GTK's Python bindings are built
   for it.
2. Downloads gvsbuild's GTK 3 runtime (2026.8.0, about 300 MB) into `gtk\`.
3. `.venv`; installs the `pycairo` and `pygobject` wheels from `gtk\wheels`, then `pip install -e .`.
4. `scripts\fetch.py`, as above.
5. Makes `Dictate.lnk`: `pythonw.exe dictate.py`.

## Coming back

What a Rust port must supply per platform, and the Linux mechanism it stands in for.

| Capability | Replaces on Linux | Must supply |
| --- | --- | --- |
| Hotkey | evdev reading `/dev/input` | Global key down and up for Ctrl, Win/Cmd, Alt, Space and A-Z by physical key, fed to the chord state machine |
| Recording | `pw-record` | 16 kHz mono 16-bit from a named microphone |
| Speaker recording, echo cancelling | PipeWire's sink monitor and WebRTC module | Both, for transcribe mode. Never built |
| Microphone list and moving | `pactl` | Names with the default first; moving mid-recording was never built |
| Paste and typing | uinput virtual keyboard | Synthetic Ctrl+V or Cmd+V, and typed text |
| Playback | `pw-play` | Play a WAV, stop it, report the end |
| Notifications | freedesktop Notifications over D-Bus | With buttons. Never built |
| Tray | StatusNotifierItem and dbusmenu | An icon showing the same menu. Never built on macOS |
| Active window | KWin script over D-Bus | Frontmost app's name, title and pid |
| Autostart | `~/.config/autostart/dictate.desktop` | LaunchAgent; Run registry value |
| GPU check | amdgpu sysfs | Free memory and load |
| Child lifetime | `PR_SET_PDEATHSIG` | Stop `llama-server` when Dictate dies. Never built |
