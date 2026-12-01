"""Everything that differs between Linux, Windows and macOS: the global hotkey, recording, and pasting.

Linux reads keyboards with evdev, records with pw-record and pastes through uinput (works on Wayland).
Windows and macOS use pynput for keys and sounddevice for the microphone.
"""
import ctypes
import itertools
import json
import logging
import os
import signal
import socket
import subprocess
import sys
import threading
import time
import unicodedata
import wave
from pathlib import Path

from gi.repository import GLib

from . import ROOT

log = logging.getLogger(__name__)

LINUX, WINDOWS, MAC = sys.platform.startswith("linux"), sys.platform == "win32", sys.platform == "darwin"
HEARS_SPEAKERS = LINUX  # Recorder can record what the computer plays (transcribe mode)


def _die_with_us():  # Linux, in the child: if Dictate exits or crashes, the recorder (or player) stops too
    ctypes.CDLL("libc.so.6").prctl(1, signal.SIGTERM)  # PR_SET_PDEATHSIG; pw-record finishes its file on SIGTERM


TIED = {"preexec_fn": _die_with_us} if LINUX else {}  # (it's the starting *thread* that counts: start these
# from the GTK thread, which lasts as long as Dictate)
RATE = 16000
SCRIPT = ROOT / "dictate.py"
# macOS virtual key codes (ANSI layout) for A–Z; Option changes the typed character, so match the key itself
MAC_LETTERS = dict(zip((0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16, 6),
                       "abcdefghijklmnopqrstuvwxyz"))


PLAIN = str.maketrans({"\u2018": "'", "\u2019": "'", "\u201c": '"', "\u201d": '"', "\u2013": "-", "\u2014": "-",
                      "\u2026": "...", "\u00a0": " ", "\u2022": "-"})


def plain(text):
    """Text that a plain keyboard can type: typographic quotes/dashes become ASCII, accents are dropped."""
    text = unicodedata.normalize("NFKD", text.translate(PLAIN))
    return "".join(c for c in text if not unicodedata.combining(c))


_notified = {}  # notification id: on_action, for those still showing
_listening = []  # the session bus, once listening for clicks and closes (once: not again for every notification)
NOTICE = 8000  # ms a notification without buttons stays (one with buttons asks you to do something: it stays)


def notify(title, body, actions=(), on_action=lambda key: None, image=None):
    """A desktop notification, with buttons (actions: [(key, label)]): it stays until it's dismissed; without
    any, it goes after NOTICE. on_action(key) runs on the GTK thread when one's clicked; image: a PNG's path.
    Linux only (the freedesktop Notifications service); elsewhere, or if there's none, it's only logged. Each is
    forgotten once it's closed, however."""
    log.info("notification: %s - %s", title, body)
    if not LINUX:
        return
    from gi.repository import Gio
    try:
        bus = Gio.bus_get_sync(Gio.BusType.SESSION)
        if not _listening:
            for signal, then in (("ActionInvoked", _clicked), ("NotificationClosed", _closed)):
                bus.signal_subscribe("org.freedesktop.Notifications", "org.freedesktop.Notifications", signal,
                                     "/org/freedesktop/Notifications", None, Gio.DBusSignalFlags.NONE,
                                     lambda *a, then=then: then(*a[5].unpack()))
            _listening.append(bus)
        hints = {"image-path": GLib.Variant("s", str(image))} if image else {}
        reply = bus.call_sync("org.freedesktop.Notifications", "/org/freedesktop/Notifications",
                              "org.freedesktop.Notifications", "Notify",
                              GLib.Variant("(susssasa{sv}i)", ("Dictate", 0, str(ROOT / "dictate/icon.png"), title,
                                                               body, [x for a in actions for x in a], hints,
                                                               0 if actions else NOTICE)),
                              None, Gio.DBusCallFlags.NONE, 2000, None)
        if actions:
            _notified[reply.unpack()[0]] = on_action
    except GLib.Error as err:
        log.warning("notification: couldn't show it: %s", err.message)


def _clicked(nid, key):
    if nid in _notified:
        _notified.pop(nid)(key)


def _closed(nid, _reason):
    _notified.pop(nid, None)


def dbus_register(conn, path, interface, method_call, get_property=None):
    """Export a D-Bus object. register_object_with_closures2 needs GLib 2.84+; older GLib (e.g. Ubuntu 24.04)
    has register_object, which PyGObject gives the same arguments."""
    register = getattr(conn, "register_object_with_closures2", None) or conn.register_object
    return register(path, interface, method_call, get_property, None)


class Chord:
    """Ctrl+Win (Ctrl+Cmd on a Mac) state machine. Calls callback(down, alt, letter) on the GTK thread:
    on press, on release (alt = Alt was touched during the hold, letter = any A–Z pressed with Alt),
    and once when Alt is first pressed mid-hold (so the app can start loading the model).

    Two quick taps of Win with Ctrl held throughout (each held under TAP seconds, the second pressed within AGAIN
    seconds of lifting the first) call on_again() (transcribe mode) when the second is let go, instead of
    reporting its release: both holds were reported as they were pressed, the first's release too. A first hold
    longer than a tap is a dictation, so pressing Win again after it is just another one (pressed again by
    accident at the end of a dictation, it started transcribing and the dictation was thrown away); so is a
    second hold held longer than a tap (a fumbled start: tapped, then pressed and held to speak).

    Any other key with Ctrl+Win (Ctrl+Win+→, Shift, Alt and a letter that's no refinement's: letters() gives the
    refinements' letters) makes it another app's shortcut, not a dictation: on_other() is called, if the hold has
    been reported, and nothing more is said about it. So is Ctrl+Win pressed while another key's held.

    Space with Ctrl+Win makes it hands-free: letting go of Ctrl+Win isn't reported, and the dictation goes on until
    Ctrl+Win+Space again, whose letting go is reported as the release (with any Alt and letter from either hold).
    Meanwhile Ctrl+Win alone, or with another key (another app's shortcut), says nothing. refuse(): the app didn't
    start a dictation for this hold, so Space doesn't make it hands-free."""
    AGAIN = 1.0
    TAP = 0.5  # seconds: held for less, a press of Win is a tap (half of the gesture that starts transcribing)
    MODIFIERS = {"ctrl", "meta", "alt"}

    def __init__(self, callback, on_again=None, on_other=lambda: None, letters=None):
        self.callback, self.on_again, self.held = callback, on_again, {}
        self.active, self.alt, self.letter = False, False, None
        self.on_other, self.letters = on_other, letters  # letters None: any letter is a refinement's
        self.pressed_at = None  # when the chord's key was physically pressed (wall clock), for latency logs
        self.lifted = None  # when a tap of Win was let go with Ctrl still down (monotonic), until Ctrl is let go too
        self.since = None  # when this hold began (monotonic)
        self.second = False  # this hold may be the second tap of the gesture that starts transcribing
        self.going_again = False  # the gesture's been made: on_again() is about to be called
        self.other = False  # this hold is another app's shortcut: report nothing more about it
        self.locked = False  # hands-free: the dictation goes on after Ctrl+Win's let go
        self.unlocking = False  # Space pressed again: the dictation ends when Ctrl+Win's let go
        self.refused = False  # the app didn't start a dictation for this hold

    def key(self, ident, kind, down, at=None):
        """ident: a stable id for the physical key; kind: "ctrl", "meta", "alt", a letter, or None;
        at: when the key was physically pressed, if the OS says (else now)."""
        if down:
            if ident in self.held:
                return  # auto-repeat
            self.held[ident] = kind
        else:
            self.held.pop(ident, None)
        kinds = set(self.held.values())
        if "ctrl" not in kinds:
            self.lifted = None
        if self.active and down and not self.other:
            if kind == "space":
                if not self.refused:
                    self.unlocking, self.locked = self.locked, True
            elif kind == "alt":
                self.alt = True
                GLib.idle_add(self.callback, True, True, None)
            elif kind and len(kind) == 1 and "alt" in kinds and (self.letters is None or kind in self.letters()):
                self.letter = kind
            elif kind not in self.MODIFIERS:
                self.other = True
                if not self.locked:  # (hands-free, the dictation goes on through another app's shortcut)
                    GLib.idle_add(self.on_other)
        on = {"ctrl", "meta"} <= kinds
        if on == self.active:
            return
        self.active = on
        if not on:
            second, self.second, self.lifted = self.second, False, None
            if self.locked:
                self.other = False
                if self.unlocking:
                    self.locked = self.unlocking = False
                    GLib.idle_add(self.callback, False, self.alt, self.letter)
            elif self.other:
                self.other = False  # (pressing Win again isn't the gesture either)
            elif self.tapped() and second:
                self.going_again = True
                GLib.idle_add(self.again)
            else:
                if self.tapped() and "ctrl" in kinds and self.on_again:
                    self.lifted = time.monotonic()
                GLib.idle_add(self.callback, False, self.alt, self.letter)
        elif self.locked:  # hands-free: this hold may end it (Space), or be another app's shortcut
            self.other, self.since = bool(kinds - self.MODIFIERS), time.monotonic()
        elif kinds - self.MODIFIERS:  # another key was already down: its shortcut, never reported
            self.other, self.lifted = True, None
        else:
            self.second, self.lifted = self.may_go_again(), None
            self.since, self.refused = time.monotonic(), False
            self.alt, self.letter, self.pressed_at = "alt" in kinds, None, at or time.time()
            GLib.idle_add(self.callback, True, self.alt, self.letter)

    def refuse(self):
        """The app didn't start a dictation for this hold: Space doesn't make it hands-free."""
        self.refused, self.locked, self.unlocking = True, False, False

    def release_all(self):
        """Every key counts as let go (the keyboard holding them was unplugged)."""
        for ident, kind in list(self.held.items()):
            self.key(ident, kind, False)

    def again(self):
        self.going_again = False
        self.on_again()

    def tapped(self):
        """Whether this hold (held now, or just let go) has been a tap so far: under TAP, without Alt."""
        return not self.alt and time.monotonic() - self.since < self.TAP

    def may_go_again(self):
        """Whether pressing Win now would be the second tap: a tap was lifted moments ago, Ctrl is still down."""
        return bool(self.lifted) and time.monotonic() - self.lifted < self.AGAIN

    def undecided(self):
        """Whether the hold just let go may yet be the first tap of the gesture that starts transcribing: it was a
        tap, and Win may be (or is being) tapped again."""
        return self.going_again or self.may_go_again() or (self.active and self.second and self.tapped())


if LINUX:
    import fcntl
    import selectors
    import termios

    import evdev
    from evdev import ecodes as e

    KINDS = {e.KEY_LEFTCTRL: "ctrl", e.KEY_RIGHTCTRL: "ctrl", e.KEY_LEFTMETA: "meta", e.KEY_RIGHTMETA: "meta",
             e.KEY_LEFTALT: "alt", e.KEY_RIGHTALT: "alt", e.KEY_SPACE: "space",
             **{getattr(e, f"KEY_{c}"): c.lower() for c in "ABCDEFGHIJKLMNOPQRSTUVWXYZ"}}

    VIRTUAL = "Dictate virtual keyboard"  # the one Paster types with: not one to watch

    class Hotkey(threading.Thread):
        """Watches every keyboard via evdev (global, works on Wayland). The kernel timestamps each key.
        Keyboards come and go (unplugged, a USB hub dropping out): one that goes is let go of, with any keys it
        held; one that comes is watched from then on (looked for whenever DIR changes). One not ours to read yet
        (just after login, before logind lets this session read them) is tried again: DIR doesn't change for that."""
        DIR = "/dev/input"
        RESCAN = 1.0  # seconds between looks at whether DIR has changed
        RETRY = 1.0, 30.0  # seconds between tries of those not ours to read: while none is watched, and otherwise

        def __init__(self, callback, on_again=None, on_other=lambda: None, letters=None):
            super().__init__(daemon=True)
            self.chord, self.sel = Chord(callback, on_again, on_other, letters), selectors.DefaultSelector()
            self.watching, self.denied = {}, set()
            self.changed = self.stamp()
            self.scan()

        def stamp(self):
            try:
                return os.stat(self.DIR).st_mtime_ns
            except OSError:
                return None

        def scan(self):
            """Watch every keyboard not watched yet."""
            self.tried, paths = time.monotonic(), evdev.list_devices(self.DIR)
            self.denied &= set(paths)
            for path in paths:
                if path in self.watching:
                    continue
                try:
                    dev = evdev.InputDevice(path)
                    keyboard = e.KEY_LEFTCTRL in dev.capabilities().get(e.EV_KEY, []) and dev.name != VIRTUAL
                except PermissionError:  # not ours to read (yet)
                    if path not in self.denied:
                        log.info("hotkey: not allowed to read %s yet", path)
                        self.denied.add(path)
                    continue
                except OSError:  # gone again already
                    continue
                self.denied.discard(path)
                if keyboard:
                    self.sel.register(dev, selectors.EVENT_READ)
                    self.watching[path] = dev
                    log.info("hotkey: watching %s", dev.name)
                else:
                    dev.close()

        def lost(self, dev):
            self.sel.unregister(dev)
            self.watching.pop(dev.path, None)
            try:
                dev.close()
            except OSError:
                pass
            log.info("hotkey: keyboard gone: %s", dev.name)
            self.chord.release_all()  # its keys can't be let go of now: don't leave Ctrl+Win held

        def run(self):
            while True:
                for key, _ in self.sel.select(self.RESCAN):
                    try:
                        events = list(key.fileobj.read())  # (read() is a generator: it raises when iterated)
                    except OSError:  # unplugged
                        self.lost(key.fileobj)
                        continue
                    for ev in events:  # (not mouse buttons: clicking while dictating isn't another shortcut)
                        if ev.type == e.EV_KEY and ev.value != 2 and ev.code not in e.BTN:
                            self.chord.key(ev.code, KINDS.get(ev.code), ev.value == 1, ev.timestamp())
                if self.stamp() != self.changed:  # a device was added or removed
                    self.changed = self.stamp()
                    self.scan()
                elif self.denied and time.monotonic() - self.tried >= self.RETRY[bool(self.watching)]:
                    self.scan()

    _cancellers = itertools.count()

    def microphones():
        """The microphones connected now, the default one first: [(name, description)]. Names are PipeWire's,
        which stay the same when a microphone is plugged in again. A wireless headset that's off doesn't count,
        though its dongle's still plugged in, where its dongle can say so (headsets.py)."""
        try:
            sources = json.loads(subprocess.run(["pactl", "-f", "json", "list", "sources"], capture_output=True,
                                                text=True, timeout=2).stdout)
            default = subprocess.run(["pactl", "get-default-source"], capture_output=True, text=True,
                                     timeout=2).stdout.strip()
        except (OSError, ValueError, subprocess.TimeoutExpired):
            return []
        from . import headsets
        off = {}  # sound card: whether it's a wireless headset's dongle, and the headset's off

        def connected(s):
            card = s.get("properties", {}).get("alsa.card")
            if card is None:
                return True
            if card not in off:
                off[card] = headsets.off(card)
            return not off[card]
        mics = [(s["name"], s.get("description") or s["name"]) for s in sources
                if s.get("properties", {}).get("media.class") == "Audio/Source"
                and not s["name"].startswith("dictate-")  # (not our echo canceller's)
                and connected(s)]  # (a headset that's off, its dongle still plugged in, isn't: headsets.py)
        return sorted(mics, key=lambda m: m[0] != default)

    _recordings = itertools.count()
    # pw-record's samples reach us through a socket that holds this many bytes of them (at least a minute, as
    # pw-record writes them) while we're too busy to read: a voice model can keep Python for over a second at a
    # time. pw-record throws away what it can't write, and the transcript's times, counted in samples, fall
    # behind the clock for good. A pipe holds 2 s, and only 0.25 s once the user's programs have 64 MB of pipes
    # between them (fs.pipe-user-pages-soft), and can't be made larger then: on 2026-12-01, with a pipe of
    # 0.25 s, a call lost 1.3 s of every 5 to 10, was 5 minutes behind after 40, and was paused for being quiet
    # though it wasn't (xdg-desktop-portal had 638 pipes open).
    HELD = 4 << 20
    GAP = 1.0  # seconds a recording may be behind the clock before the difference is made up with silence


    def _read(sock, n):
        """The next n bytes from sock (fewer only at its end), waiting for them."""
        parts = []
        while n and (part := sock.recv(n)):
            parts.append(part)
            n -= len(part)
        return b"".join(parts)

    def _waiting(sock):
        """How many bytes sock holds, not yet read."""
        return int.from_bytes(fcntl.ioctl(sock, termios.FIONREAD, bytes(4)), sys.byteorder)

    class Recorder:
        def start(self, path, speakers=False, on_audio=None, echo_cancel=False, mic=None, hush=None,
                  on_move=lambda: None, on_lost=lambda seconds: None):
            """Record the microphone (mic: its name from microphones(); None, the default one), or (speakers)
            whatever this computer is playing: PipeWire's monitor of the default output (still heard while the
            output is muted). Into a WAV file; or, with on_audio, into an Ogg Opus file (about a tenth of the
            size) while passing each chunk of 16-bit samples to on_audio as it's recorded (on the recorder's
            thread). echo_cancel: the microphone with what the speakers are playing taken out of it (see
            _echo_cancelled), where PipeWire can. hush(chunk), with on_audio: True to save and pass on silence
            instead of that chunk (it's still heard by hush). A microphone's recording can be moved to another
            microphone as it's recorded (move); on_move() then, on the thread that moved it. With on_audio, the
            recording keeps to the clock: if samples don't come (lost on their way, or none while PipeWire moves
            the stream), then once it's GAP seconds short the difference is made up with silence, saved and
            passed on like the rest, and on_lost(seconds) says how much (on the recorder's thread). So a time in
            the recording, counted in samples, is that long after it began, however long it runs."""
            self.canceller, self.stream = None, None  # self.stream: the PipeWire node that reads the microphone
            self.on_move = on_move
            if speakers:
                source = ["-P", "{ stream.capture.sink=true }"]
            elif echo_cancel and (found := _echo_cancelled(mic)):
                self.canceller, name = found
                source, self.stream = ["--target", name], f"{name}-capture"
            else:
                self.stream = f"dictate-recording-{os.getpid()}-{next(_recordings)}"
                source = ["-P", f"{{ node.name = {self.stream} }}", *(["--target", mic] if mic else [])]
            cmd = ["pw-record", *source, "--rate", str(RATE), "--channels", "1", "--format", "s16"]
            if not on_audio:
                self.proc, self.reader = subprocess.Popen([*cmd, path], **TIED), None
                return
            import numpy as np
            import soundfile
            out = soundfile.SoundFile(path, "w", RATE, 1, format="OGG", subtype="OPUS")
            ours, theirs = socket.socketpair()  # not a pipe: see HELD
            theirs.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, HELD)
            self.proc = subprocess.Popen([*cmd, "--raw", "-"], stdout=theirs, **TIED)
            theirs.close()

            def pump():
                began, got, piece = None, 0, RATE // 5  # (0.1 s of samples)
                with out, ours:
                    while chunk := _read(ours, piece):
                        now = time.monotonic()  # (read before what's waiting: if we're held up between the two,
                        chunk = chunk[:len(chunk) // 2 * 2]  # more is waiting, and it only looks less behind)
                        if began is None:
                            began = now - len(chunk) / 2 / RATE
                        short = now - began - (got + (len(chunk) + _waiting(ours)) // 2) / RATE
                        if short > GAP:
                            log.warning("recording: %.1f s of %s didn't arrive: silence instead", short,
                                        "the speakers" if speakers else "the microphone")
                            for at in range(0, int(short * RATE) * 2, piece):
                                silence = bytes(min(piece, int(short * RATE) * 2 - at))
                                out.write(np.frombuffer(silence, np.int16))
                                on_audio(silence)
                            got += int(short * RATE)
                            on_lost(short)
                        got += len(chunk) // 2
                        if hush and hush(chunk):
                            chunk = bytes(len(chunk))
                        out.write(np.frombuffer(chunk, np.int16))
                        on_audio(chunk)
            self.reader = threading.Thread(target=pump, daemon=True)
            self.reader.start()

        def move(self, mic):
            """Record mic from now on (slow: not on the GTK thread): PipeWire moves the stream that reads the
            microphone (pw-record's, or the echo canceller's) to it, as it's recorded, as moving it in a volume
            control would. Returns whether it did."""
            if not self.stream:
                return False
            for _ in range(10):  # (just started, it may not be listed yet)
                try:
                    found = json.loads(subprocess.run(["pactl", "-f", "json", "list", "source-outputs"],
                                                      capture_output=True, text=True, timeout=2).stdout)
                except (OSError, ValueError, subprocess.TimeoutExpired):
                    return False
                index = next((o["index"] for o in found if o.get("properties", {}).get("node.name") == self.stream),
                             None)
                if index is not None:
                    moved = subprocess.run(["pactl", "move-source-output", str(index), mic], capture_output=True,
                                           timeout=2).returncode == 0
                    log.info("recording: moved to %s%s", mic, "" if moved else " (couldn't)")
                    if moved:
                        self.on_move()
                    return moved
                time.sleep(0.1)
            return False

        def stop(self):
            self.proc.terminate()
            self.proc.wait()
            if self.reader:
                self.reader.join()  # everything recorded has been passed on and saved
            if self.canceller:
                self.canceller.terminate()  # which unloads the echo canceller
                self.canceller.wait()

    def _echo_cancelled(mic=None):
        """(process, node name) of a microphone (mic, else the default one) with the speakers taken out of it, or
        None if PipeWire can't: its WebRTC echo canceller, comparing it with what the default output plays. Without
        it, the microphone hears the speakers too (unless it's headphones), as if you'd said it. Loaded by a
        pw-cli that keeps it loaded until it's stopped (or Dictate is), so nothing is left behind."""
        name = f"dictate-echo-cancel-{os.getpid()}-{next(_cancellers)}"
        args = (f'{{ library.name = aec/libspa-aec-webrtc monitor.mode = true audio.rate = {RATE} audio.channels = 1 '
                f'source.props = {{ node.name = "{name}" node.description = "Dictate: microphone without the speakers" '
                f'node.passive = true }} capture.props = {{ node.name = "{name}-capture" '
                + (f'target.object = "{mic}" ' if mic else "") + "} }")
        try:
            proc = subprocess.Popen(["pw-cli", "-m", "load-module", "libpipewire-module-echo-cancel", args],
                                    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                    **TIED)
        except OSError:
            return None
        for _ in range(30):  # it's there within a few tenths of a second
            if proc.poll() is not None:
                return None
            if "id:" in subprocess.run(["pw-cli", "info", name], capture_output=True, text=True).stdout:
                return proc, name
            time.sleep(0.1)
        proc.terminate()
        return None

    def _layout():
        """The first keyboard layout KDE is set to (e.g. "gb"), else "us"."""
        try:
            for line in (Path.home() / ".config/kxkbrc").read_text().splitlines():
                if line.startswith("LayoutList="):
                    return line.split("=", 1)[1].split(",")[0].strip() or "us"
        except OSError:
            pass
        return "us"

    def _keymap(layout):
        """char -> (key code, needs Shift) for typing on this machine's layout (US, with UK differences)."""
        keys = {}
        for c in "abcdefghijklmnopqrstuvwxyz":
            code = getattr(e, f"KEY_{c.upper()}")
            keys[c], keys[c.upper()] = (code, False), (code, True)
        for row, shifted in (("1234567890", "!@#$%^&*()"), ("-=[];',./`\\", '_+{}:"<>?~|')):
            names = {"-": "MINUS", "=": "EQUAL", "[": "LEFTBRACE", "]": "RIGHTBRACE", ";": "SEMICOLON",
                     "'": "APOSTROPHE", ",": "COMMA", ".": "DOT", "/": "SLASH", "`": "GRAVE", "\\": "BACKSLASH"}
            for plain_c, shift_c in zip(row, shifted):
                code = getattr(e, f"KEY_{names.get(plain_c, plain_c)}")
                keys[plain_c], keys[shift_c] = (code, False), (code, True)
        if layout == "gb":  # where UK keyboards differ from US ones
            keys.update({'"': (e.KEY_2, True), "@": (e.KEY_APOSTROPHE, True), "#": (e.KEY_BACKSLASH, False),
                         "~": (e.KEY_BACKSLASH, True), "\\": (e.KEY_102ND, False), "|": (e.KEY_102ND, True),
                         "\u00a3": (e.KEY_3, True), "\u00ac": (e.KEY_GRAVE, True)})
        keys[" "], keys["\t"], keys["\n"] = (e.KEY_SPACE, False), (e.KEY_TAB, False), (e.KEY_ENTER, True)
        return keys  # Enter is Shift+Enter: a new line without sending a chat message

    class Paster:
        """Types the paste shortcut (or whole text) through a virtual keyboard (named VIRTUAL, so Hotkey
        doesn't watch it)."""

        def __init__(self):
            self.kbd = evdev.UInput(name=VIRTUAL)
            self.keys = _keymap(_layout())

        def type_text(self, text):
            """Type text key by key (e.g. into another computer through Synergy). Skips untypeable characters."""
            for c in plain(text):
                if c not in self.keys:
                    continue
                code, shift = self.keys[c]
                for k, v in (([(e.KEY_LEFTSHIFT, 1)] if shift else []) + [(code, 1), (code, 0)]
                             + ([(e.KEY_LEFTSHIFT, 0)] if shift else [])):
                    self.kbd.write(e.EV_KEY, k, v)
                    self.kbd.syn()
                    time.sleep(0.003)  # let the forwarding (e.g. Synergy over the network) keep up

        def paste(self, terminal):
            mods = (e.KEY_LEFTCTRL, e.KEY_LEFTSHIFT) if terminal else (e.KEY_LEFTCTRL,)  # terminals: Ctrl+Shift+V
            for code, val in [(k, 1) for k in mods] + [(e.KEY_V, 1), (e.KEY_V, 0)] + [(k, 0) for k in reversed(mods)]:
                self.kbd.write(e.EV_KEY, code, val)
                self.kbd.syn()

else:
    import sounddevice
    from pynput import keyboard

    K = keyboard.Key
    KINDS = {K.ctrl: "ctrl", K.ctrl_l: "ctrl", K.ctrl_r: "ctrl", K.cmd: "meta", K.cmd_l: "meta", K.cmd_r: "meta",
             K.alt: "alt", K.alt_l: "alt", K.alt_r: "alt", getattr(K, "alt_gr", K.alt_r): "alt", K.space: "space"}

    def _ident_kind(key):
        if isinstance(key, keyboard.KeyCode):
            vk = key.vk
            letter = MAC_LETTERS.get(vk) if MAC else (chr(vk).lower() if vk and 65 <= vk <= 90 else None)
            return ("vk", vk), letter
        return key, KINDS.get(key)

    class Hotkey:
        """Global key listener via pynput (on macOS this needs Input Monitoring permission)."""

        def __init__(self, callback, on_again=None, on_other=lambda: None, letters=None):
            self.chord = chord = Chord(callback, on_again, on_other, letters)
            self.listener = keyboard.Listener(on_press=lambda k: chord.key(*_ident_kind(k), True),
                                              on_release=lambda k: chord.key(*_ident_kind(k), False))

        def start(self):
            self.listener.start()

    def microphones():
        """The microphones connected now, the default one first: [(name, name)]."""
        try:
            default = sounddevice.default.device[0]
            mics = [(d["name"], i) for i, d in enumerate(sounddevice.query_devices()) if d["max_input_channels"]]
        except sounddevice.PortAudioError:
            return []
        return [(name, name) for name, _ in sorted(mics, key=lambda m: m[1] != default)]

    class Recorder:
        def start(self, path, speakers=False, on_audio=None, echo_cancel=False, mic=None, hush=None,
                  on_move=None):
            if speakers or on_audio:  # (so echo_cancel doesn't arise)
                raise NotImplementedError("recording the speakers is Linux-only for now")
            self.wav = wave.open(path, "wb")  # noqa: SIM115 (open until stop())
            self.wav.setnchannels(1)
            self.wav.setsampwidth(2)
            self.wav.setframerate(RATE)
            self.stream = sounddevice.RawInputStream(samplerate=RATE, channels=1, dtype="int16", device=mic,
                                                     callback=lambda data, *_: self.wav.writeframes(bytes(data)))
            self.stream.start()

        def move(self, mic):
            return False  # (sounddevice can't: it carries on with the one it started with)

        def stop(self):
            self.stream.stop()
            self.stream.close()
            self.wav.close()

    class Paster:
        """Presses Ctrl+V (Cmd+V on a Mac; on macOS this needs Accessibility permission)."""

        def __init__(self):
            self.kbd = keyboard.Controller()

        def paste(self, terminal):
            with self.kbd.pressed(K.cmd if MAC else K.ctrl):
                self.kbd.tap("v")

        def type_text(self, text):
            """Type text key by key (e.g. into another computer through Synergy). New lines are Shift+Enter."""
            for i, line in enumerate(plain(text).split("\n")):
                if i:
                    with self.kbd.pressed(K.shift):
                        self.kbd.tap(K.enter)
                self.kbd.type(line)


class Player:
    """Plays one WAV recording at a time (pw-play on Linux, sounddevice elsewhere).
    on_done() runs on the GTK thread when playback ends, whether it finished or was stopped;
    on_playing(True / False) when something starts playing and when nothing is any more."""

    def __init__(self, on_playing=lambda playing: None):
        self.proc, self.on_playing, self.current = None, on_playing, None

    def play(self, path, on_done):
        self.stop()
        self.current = turn = object()
        self.on_playing(True)
        def ended():
            if self.current is turn:  # not replaced by another recording meanwhile
                self.current = None
                self.on_playing(False)
            on_done()
        if LINUX:
            proc = self.proc = subprocess.Popen(["pw-play", path], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                                **TIED)
            wait = proc.wait
        else:
            import numpy as np
            with wave.open(path) as w:
                samples, rate = np.frombuffer(w.readframes(w.getnframes()), np.int16), w.getframerate()
            sounddevice.play(samples, rate)
            wait = sounddevice.wait
        threading.Thread(target=lambda: (wait(), GLib.idle_add(ended)), daemon=True).start()

    def stop(self):
        if LINUX and self.proc and self.proc.poll() is None:
            self.proc.terminate()
        elif not LINUX:
            sounddevice.stop()


# --- run at startup: KDE/XDG autostart entry, the Windows Run registry key, or a macOS LaunchAgent ---
if LINUX:
    AUTOSTART = Path.home() / ".config/autostart/dictate.desktop"

    def autostart_enabled():
        return AUTOSTART.exists()

    def set_autostart(on):
        if on:
            AUTOSTART.parent.mkdir(parents=True, exist_ok=True)
            AUTOSTART.write_text(f'[Desktop Entry]\nType=Application\nName=Dictate\n'
                                 f'Exec="{sys.executable}" "{SCRIPT}"\nIcon={ROOT / "dictate/icon.png"}\n'
                                 f'StartupWMClass=dictate\n')
        else:
            AUTOSTART.unlink(missing_ok=True)

elif WINDOWS:
    import winreg
    RUN_KEY = r"Software\Microsoft\Windows\CurrentVersion\Run"

    def autostart_enabled():
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY) as key:
            try:
                winreg.QueryValueEx(key, "Dictate")
                return True
            except FileNotFoundError:
                return False

    def set_autostart(on):
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY, 0, winreg.KEY_SET_VALUE) as key:
            if on:
                pythonw = Path(sys.executable).with_name("pythonw.exe")  # no console window
                winreg.SetValueEx(key, "Dictate", 0, winreg.REG_SZ, f'"{pythonw}" "{SCRIPT}"')
            else:
                try:
                    winreg.DeleteValue(key, "Dictate")
                except FileNotFoundError:
                    pass

else:
    import plistlib
    AGENT = Path.home() / "Library/LaunchAgents/local.dictate.plist"

    def autostart_enabled():
        return AGENT.exists()

    def set_autostart(on):
        if on:
            AGENT.parent.mkdir(parents=True, exist_ok=True)
            AGENT.write_bytes(plistlib.dumps({"Label": "local.dictate", "RunAtLoad": True,
                                              "ProgramArguments": [sys.executable, str(SCRIPT)]}))
        else:
            AGENT.unlink(missing_ok=True)
