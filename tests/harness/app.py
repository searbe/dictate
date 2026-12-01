"""Runs the real Dictate app with only its hardware swapped out, driven by a test over stdin/stdout.

Replaced: the keyboard (osio.Hotkey), the microphone (osio.Recorder), the speech model (stt), the virtual
keyboard that pastes (osio.Paster) and the speaker (osio.Player). The test also swaps llama-server for
fake_llama.py (DICTATE_TEST_LLAMA). Everything in between is the real app, so the tests describe what a
user sees, and keep passing however the inside is reorganised.

With DICTATE_TEST_SPEECH (a 16 kHz WAV), the microphone "records" that file every time and the real speech
model transcribes it; DICTATE_TEST_SPEAKERS does the same for what the speakers play (transcribe mode).
With DICTATE_TEST_LLAMA pointing at the real llama-server, refining is real too.

Commands arrive as JSON lines on stdin (see COMMANDS); each gets a "done" reply with the same id.
Events go to stdout as lines starting with "EVENT "; anything else on stdout is the app's own log.
"""
import json
import os
import sys
import time
import wave
import zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
import dictate

dictate.bootstrap()
import numpy as np
from gi.repository import Gdk, GLib, Gtk

from dictate import design, llm, microphone, osio, stt, summary, topics, transcript, voices


def event(kind, **fields):
    print("EVENT " + json.dumps({"type": kind, **fields}), flush=True)


# --- the hardware, as test doubles ---
speech = {"next": None}  # what the user will say during the next recording
heard = {}  # recording path -> what was said during it
ears = []  # the transcriptions following a recording as it's made (transcribe mode), newest last
losses = {}  # "mic" or "speakers": the on_lost of the recorder streaming it (transcribe mode)
hushes = {}  # "mic" or "speakers": the recorder streaming it (transcribe mode)
microphones = []  # the microphones connected: [(name, description)], the default one first


class Hotkey:
    """The real Ctrl+Win state machine (osio.Chord), fed by the test instead of a keyboard."""

    def __init__(self, callback, on_again=None, on_other=lambda: None, letters=None):
        self.chord = osio.Chord(callback, on_again, on_other, letters)

    def start(self):
        pass


REAL_SPEECH, REAL_SPEAKERS = os.environ.get("DICTATE_TEST_SPEECH"), os.environ.get("DICTATE_TEST_SPEAKERS")


class Recorder:
    def start(self, path, speakers=False, live=None, on_audio=None, echo_cancel=False, mic=None,
              on_sound=lambda: None, on_move=lambda: None, on_lost=lambda seconds: None, on_gone=lambda: None,
              call=None):
        self.speakers, self.on_move, self.on_sound, self.hushed = speakers, on_move, on_sound, False
        self.on_gone = on_gone
        if live is not None:
            hushes["speakers" if speakers else "mic"] = self
            losses["speakers" if speakers else "mic"] = on_lost
        real = REAL_SPEAKERS if speakers else REAL_SPEECH
        audio = bytes(3200)  # what the microphone or speakers give: silence, or the speech
        if real:
            with wave.open(real) as sample:
                audio = sample.readframes(sample.getnframes())
        if live is not None:  # streamed as it's recorded (transcribe mode)
            if ears:  # (not when it's the real stt.Live)
                ears[-1].source = "speakers" if speakers else "mic"  # the stt.Live it streams to: the newest
            if call is not None:
                call.played(audio)  # (what the speakers play: before it's heard, as it's all given at once)
            live.push(audio)
            if on_audio:
                on_audio(audio)
            Path(path).write_bytes(b"recording")
        else:
            with wave.open(path, "wb") as w:  # a real recording, as the microphone would leave
                w.setnchannels(1), w.setsampwidth(2), w.setframerate(16000)
                w.writeframes(audio)
            heard[path], speech["next"] = speech["next"], None
        event("recording", path=path, speakers=speakers, echo_cancel=echo_cancel, mic=mic)

    def hush(self, on):
        self.hushed = on

    def move(self, mic):
        event("recording_moved", mic=mic, speakers=self.speakers)
        self.on_move()
        return True

    def stop(self):
        event("recording_stopped")


class Call:
    """stt.Call's stand-in: nothing's worked out (the stand-in Live gives whole stretches: Session.hear)."""
    id = None

    def __init__(self, heard, voices=True, segmenter=True):
        pass

    def know(self, known):
        pass

    def played(self, chunk):
        pass

    def end(self):
        pass


class Live:
    def __init__(self, path=None, on_text=None, on_preview=None, pause=None, call=None, who=None):
        self.path, self.on_text, self.on_preview, self.t0 = path, on_text, on_preview, time.monotonic()
        if on_text:
            ears.append(self)

    def push(self, samples):
        pass

    def anew(self):
        event("listening_anew", source=getattr(self, "source", None))

    def finish(self):
        if self in ears:
            ears.remove(self)  # the recording has stopped: nothing more is heard
        return heard.get(self.path) or ""


class Paster:
    def paste(self, terminal):
        event("pasted", terminal=terminal, text=Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD).wait_for_text())
        return False

    def type_text(self, text):
        event("typed", text=text)


class Player:
    def __init__(self, on_playing=lambda playing: None):
        self.done, self.on_playing = None, on_playing

    def play(self, path, on_done):
        self.stop()
        self.done = on_done
        self.on_playing(True)
        event("playing", path=path)

    def stop(self):
        if self.done:
            GLib.idle_add(self.done)
            self.done = None
            self.on_playing(False)
            event("stopped")


notifications = []  # on_action of each desktop notification shown, newest last


def notify(title, body, actions=(), on_action=lambda key: None, image=None):
    notifications.append(on_action)
    event("notified", title=title, body=body, actions=[label for _, label in actions], image=bool(image))


osio.Hotkey, osio.Recorder, osio.Paster, osio.Player, osio.notify = Hotkey, Recorder, Paster, Player, notify
osio.microphones = lambda: list(microphones)
if not REAL_SPEECH and not REAL_SPEAKERS:
    stt.Live, stt.Whole, stt.load, stt.Call = Live, Live, lambda: None, Call
    stt.transcribe = lambda path: heard.get(str(path)) or ""
llm.SERVER = Path(os.environ["DICTATE_TEST_LLAMA"])
llm.CONTEXT = int(os.environ.get("DICTATE_TEST_CONTEXT", llm.CONTEXT))  # (the fake model's too: its command line)
if os.environ.get("DICTATE_TEST_TOAST"):  # seconds a toast stays (and stays once the pointer's left it)
    design.Toast.SECONDS = design.Toast.AGAIN = int(os.environ["DICTATE_TEST_TOAST"])
if os.environ.get("DICTATE_TEST_SLOW_CUT"):  # preparing a transcript's playback takes a while (a long call)
    _cut = transcript.cut
    transcript.cut = lambda *a: (time.sleep(float(os.environ["DICTATE_TEST_SLOW_CUT"])), _cut(*a))[1]


def fake_voiceprint(name, size=192):
    """The same voiceprint for the same voice, unrelated ones for different voices."""
    v = np.random.default_rng(zlib.crc32(name.encode())).standard_normal(size).astype(np.float32)
    return v / np.linalg.norm(v)


_voiceprint, _narrowband = voices.voiceprint, voices.narrowband  # the real ones, for real recordings
voices.voiceprint = lambda s: fake_voiceprint(s[1]) if isinstance(s, tuple) else _voiceprint(s)
voices.narrowband = lambda s=None, power=None: False if isinstance(s, tuple) else _narrowband(s, power)
voices.available = lambda: not os.environ.get("DICTATE_TEST_NO_VOICES")
llm.IDLE = float(os.environ.get("DICTATE_TEST_IDLE", llm.IDLE))
topics.TICK, topics.EVERY, topics.MOST, topics.FREE_FOR = 0.2, 0, 0, 0.6  # topics as soon as anything is said
topics.MERGE = 0.5
summary.EVERY, summary.WORDS = 0.5, 1  # a summary as soon as anything's said
if os.environ.get("DICTATE_TEST_SLICE"):  # a long conversation, as far as slices go: this many words each
    summary.SLICE = summary.WHOLE = int(os.environ["DICTATE_TEST_SLICE"])
gpu = {"state": os.environ.get("DICTATE_TEST_GPU", "free")}  # the graphics card: "free", "busy" or "none"
llm.gpu_ok = lambda: gpu["state"] == "free"
llm.gpu_present = lambda: gpu["state"] != "none"

from dictate import app as dictate_app

dictate_app.QUIET = float(os.environ.get("DICTATE_TEST_QUIET", dictate_app.QUIET))
dictate_app.QUIET_CHECK = 0.2
microphone.POLL = 0.2

_set_state = dictate_app.App.set_state
dictate_app.App.set_state = lambda self, s: (_set_state(self, s), event("icon", state=s))[0]  # what the icon shows


# --- finding things on screen, the way a user would: by window title and visible text ---
def pump():
    for _ in range(3):
        while Gtk.events_pending():
            Gtk.main_iteration()


def windows():
    return [w for w in Gtk.Window.list_toplevels() if w.get_mapped()]


def window(title):
    """The open window with this title; None means the open dialog (e.g. a confirmation)."""
    for w in windows():
        if (isinstance(w, Gtk.Dialog) if title is None else w.get_title() == title):
            return w
    raise LookupError(f"no window {title!r} open: {[w.get_title() for w in windows()]}")


def descendants(widget):
    """widget and everything inside it, including parts GTK builds itself (header bars, button labels)."""
    yield widget
    if isinstance(widget, Gtk.Container):
        kids = []
        widget.forall(kids.append)
        for kid in kids:
            yield from descendants(kid)


def shown(widget):
    return widget.get_mapped()


def texts(root):
    """What can be read: labels, entries' text, and icon buttons' tooltips (what hovering one says)."""
    out = []
    for w in descendants(root):
        if isinstance(w, Gtk.Label) and shown(w) and w.get_text():
            out.append(w.get_text())
        elif isinstance(w, Gtk.Entry) and shown(w) and w.get_text():
            out.append(w.get_text())
        elif isinstance(w, Gtk.Button) and shown(w) and w.get_tooltip_text() and not any(
                isinstance(k, Gtk.Label) for k in descendants(w)):
            out.append(w.get_tooltip_text())
    return out


def labelled(root, kind, label):
    """Shown widgets of kind whose own text, tooltip, or any text inside them, is label."""
    return [w for w in descendants(root) if isinstance(w, kind) and shown(w) and
            ((hasattr(w, "get_label") and w.get_label() == label) or w.get_tooltip_text() == label
             or label in texts(w))]


def field(root, name):
    """An input by what the user sees next to it: its placeholder, the grid label above it, or "text" for
    the big text box."""
    if name == "text":
        return next(w for w in descendants(root) if isinstance(w, Gtk.TextView) and shown(w))
    for w in descendants(root):
        if isinstance(w, Gtk.Entry) and shown(w) and w.get_placeholder_text() == name:
            return w
        if getattr(w, "label", None) == name and shown(w):  # design.field: the label above its input
            return next(k for k in descendants(w) if isinstance(k, (Gtk.Entry, Gtk.TextView)))
        if isinstance(w, Gtk.Grid):
            for kid in w.get_children():
                if isinstance(kid, Gtk.Label) and kid.get_text() == name:
                    left, top = w.child_get(kid, "left-attach", "top-attach")
                    return w.get_child_at(left, top + 1)
    raise LookupError(f"no field {name!r}")


def menu_root():
    """The floating icon's right-click menu, opened as a user would. Retried for a moment: straight after
    choosing an item, GTK is still closing the previous menu and closes the new one too."""
    for _ in range(20):
        ev = Gdk.Event.new(Gdk.EventType.BUTTON_PRESS)
        ev.button, ev.window, ev.time = 3, app.capsule.win.get_window(), Gtk.get_current_event_time()
        app.capsule.win.emit("button-press-event", ev)
        pump()
        roots = [m for m in open_menus() if not m.get_attach_widget()]  # submenus hang off an item
        if roots:
            return roots[0]
        time.sleep(0.05)
    raise LookupError("right-click opened no menu")


def open_menus():
    return [w.get_child() for w in Gtk.Window.list_toplevels()
            if isinstance(w.get_child(), Gtk.Menu) and w.get_mapped()]


def close_menus():
    for menu in open_menus():
        menu.popdown()
    pump()


def menu_item(menu, label):
    items = [m for m in menu.get_children() if isinstance(m, Gtk.MenuItem) and m.get_label()]
    for item in items:
        if item.get_label() == label:
            return item
    raise LookupError(f"no menu item {label!r}: {[m.get_label() for m in items]}")


# --- commands ---
def cmd_say(text):
    speech["next"] = text


def now():
    """Seconds into the transcript being recorded, by its own clock (as a real recording's samples are)."""
    return time.monotonic() - app.session.t0


def cmd_hear(text, source, length=1.0, voice="them", ago=0.0):
    """Someone (voice) says text through the speakers (source "speakers"), or into the microphone ("mic"),
    while Dictate is transcribing: it's heard as a stretch of speech that has just ended (or, its times fallen
    behind the clock, as one that ended ago seconds ago)."""
    for live in reversed(ears):
        if getattr(live, "source", None) == source:
            end = now() - ago
            return live.on_text(end - length, end, text, ("voice", voice))  # may have begun before the recording


def cmd_hear_so_far(text, source, length=1.0):
    """Someone is saying text through the speakers (or into the microphone, "mic") and hasn't paused yet."""
    for live in reversed(ears):
        if getattr(live, "source", None) == source:
            return live.on_preview(now() - length, text)


def cmd_sound(source, loud=True):
    """A tenth of a second of sound (or, not loud, near silence) reaches the recorder of source ("mic" or
    "speakers"): whether it's saved as silence instead."""
    rec = hushes[source]
    if rec.hushed and loud:
        rec.on_sound()
    return {"hushed": rec.hushed}


def cmd_lose(source, seconds):
    """The recorder of source ("mic" or "speakers") finds seconds of sound didn't arrive."""
    losses[source](seconds)


def cmd_recorder_gone():
    """dictate-core stops by itself (it crashed): each recording it was making says so."""
    for rec in list(hushes.values()):
        rec.on_gone()


def cmd_flashing():
    """Whether the capsule's dot and the tray icon are flashing: watched for a second, is it ever lit up?"""
    lit = set()
    for _ in range(100):
        pump()
        lit.add(app.capsule.flashing)
        time.sleep(0.01)
    return {"flashing": lit == {True, False}}


def cmd_destroy(window_title):
    """The window is closed by something other than Dictate (e.g. killed), without asking it first."""
    window(window_title).destroy()


def at_text(view, text):
    """Where text starts in the text view: (x, y) in its window, a little inside the first character."""
    buf = view.get_buffer()
    found = buf.get_start_iter().forward_search(text, 0, None)
    rect = view.get_iter_location(found[0])
    x, y = view.buffer_to_window_coords(Gtk.TextWindowType.TEXT, rect.x, rect.y)
    return x + 2, y + rect.height // 2


def cmd_hover_text(text, window_title=None):
    """Move the pointer over text in the big text box (None: off it)."""
    view = field(window(window_title), "text")
    if text is None:
        ev = Gdk.Event.new(Gdk.EventType.LEAVE_NOTIFY)
        ev.window, ev.detail = view.get_window(Gtk.TextWindowType.TEXT), Gdk.NotifyType.ANCESTOR
        view.emit("leave-notify-event", ev)
    else:
        ev = Gdk.Event.new(Gdk.EventType.MOTION_NOTIFY)
        ev.window = view.get_window(Gtk.TextWindowType.TEXT)
        ev.x, ev.y = at_text(view, text)
        view.emit("motion-notify-event", ev)
    for _ in range(10):  # (its button is shown at the next layout: under load, a few frames later)
        pump()
        time.sleep(0.01)


menus = []  # the right-click menu opened last


def cmd_right_click_text(text, window_title=None):
    """Right-click on text in the big text box: its menu's items, [{"label", "enabled"}] (the menu's kept, to
    choose from)."""
    view = field(window(window_title), "text")
    ev = Gdk.Event.new(Gdk.EventType.BUTTON_PRESS)
    ev.button, ev.window = 3, view.get_window(Gtk.TextWindowType.TEXT)
    ev.x, ev.y = at_text(view, text)
    view.emit("button-press-event", ev)
    menu = Gtk.Menu()
    view.emit("populate-popup", menu)
    menus[:] = [menu]
    return {"items": [{"label": m.get_label(), "enabled": m.get_sensitive()} for m in menu.get_children()
                      if isinstance(m, Gtk.MenuItem) and m.get_label()]}


def cmd_choose_from_menu(label):
    """Choose label from the right-click menu opened last."""
    next(m for m in menus[0].get_children() if isinstance(m, Gtk.MenuItem) and m.get_label() == label).activate()


def cmd_highlighted(window_title=None):
    """The text in the big text box that's highlighted as being played."""
    view = field(window(window_title), "text")
    buf = view.get_buffer()
    tag = buf.get_tag_table().lookup("playing")
    it, out = buf.get_start_iter(), []
    while True:
        if it.starts_tag(tag):
            end = it.copy()
            end.forward_to_tag_toggle(tag)
            out.append(buf.get_text(it, end, False).replace("\ufffc", "").replace("\t", " ").strip())
        if not it.forward_to_tag_toggle(tag):
            break
    return {"texts": out}


def cmd_screenshot(path, window_title=None):
    """Save what the window looks like now as a PNG (to look at while working on it)."""
    for _ in range(20):
        pump()
        time.sleep(0.01)
    gdk = window(window_title).get_window()
    Gdk.pixbuf_get_from_window(gdk, 0, 0, gdk.get_width(), gdk.get_height()).savev(path, "png", [], [])


def cmd_icon():
    """What the capsule and the tray icon say: whether the capsule shows the sand timer, and the tray's tooltip."""
    return {"waiting": app.capsule.waiting, "status": app.status()}


def cmd_scroll_list(to, window_title=None):
    """Scroll the window's (first) scrolled list to "top" or "end", as dragging its scroll bar there would."""
    scroll = next(w for w in descendants(window(window_title)) if isinstance(w, Gtk.ScrolledWindow) and shown(w))
    adj = scroll.get_vadjustment()
    adj.set_value(0 if to == "top" else adj.get_upper() - adj.get_page_size())
    for _ in range(20):
        pump()
        time.sleep(0.01)


def cmd_microphones(connected, noticed=True):
    """These microphones are connected now ([[name, description]], the default one first); noticed: at once (else
    when Dictate next checks, every microphone.POLL seconds)."""
    microphones[:] = [tuple(m) for m in connected]
    if noticed:
        app.microphone.refresh()


def cmd_gpu(state):
    """The graphics card becomes "free" or "busy" (a game starts or stops)."""
    gpu["state"] = state


def cmd_toast():
    """The capsule's toast, as it's seen: its title, the window's place (x, y, w, h), which edge its pointer's on
    (top: it's below the capsule) and where the pointer's tip is on screen; and where the capsule's dot is."""
    t = app.toasting
    if not (t and t.open):
        return {"open": False}
    (x, y), (w, h) = t.win.get_position(), t.win.get_size()
    tip_y = y + t.MARGIN if t.side == "top" else y + h - t.MARGIN
    return {"open": True, "title": t.win.get_title(), "window": [x, y, w, h], "side": t.side,
            "tip": [x + t.MARGIN + t.point, tip_y], "dot": list(app.capsule.dot_rect()),
            "focus": t.win.has_toplevel_focus()}


def cmd_hide_icon():
    """The floating icon isn't on screen."""
    app.capsule.win.hide()


def cmd_notification(button):
    """Click a button on the newest desktop notification."""
    notifications.pop()(button)


def cmd_keys(down=(), up=()):
    for name in down:
        app.hotkey.chord.key(name, name, True)
    for name in up:
        app.hotkey.chord.key(name, name, False)


def cmd_menu(path):
    menu = menu_root()
    for label in path[:-1]:
        menu = menu_item(menu, label).get_submenu()
    menu_item(menu, path[-1]).activate()
    close_menus()


def cmd_menu_items(path=()):
    menu = menu_root()
    for label in path:
        menu = menu_item(menu, label).get_submenu()
    items = [{"label": m.get_label(), **({"ticked": m.get_active()} if isinstance(m, Gtk.CheckMenuItem) else {})}
             for m in menu.get_children() if isinstance(m, Gtk.MenuItem) and m.get_label()]
    close_menus()
    return {"items": items}


def cmd_windows():
    return {"titles": [w.get_title() for w in windows() if w.get_title()]}


def cmd_read(window_title=None):
    return {"texts": texts(window(window_title))}


def cmd_opacity(label, window_title=None, hover=None):
    """How opaque the button with this label (or tooltip) looks, 0–1, with its list row hovered (hover=True) or
    not (False): what CSS makes of it, as a user sees it."""
    button = labelled(window(window_title), Gtk.Button, label)[0]
    row = next((w for w in iter(lambda b=[button]: (b.append(b[-1].get_parent()), b[-1])[1], None)
                if isinstance(w, Gtk.ListBoxRow)), None)
    if row and hover is not None:
        (row.set_state_flags if hover else row.unset_state_flags)(Gtk.StateFlags.PRELIGHT,
                                                                  *(() if not hover else (False,)))
        for _ in range(30):  # (let the fade finish)
            pump()
            time.sleep(0.01)
    opacity, w = 1.0, button
    while w:
        ctx = w.get_style_context()
        opacity *= ctx.get_property("opacity", ctx.get_state())
        w = w.get_parent()
    return {"opacity": opacity}


def cmd_has_icon(label, window_title=None):
    """Whether the icon button with this tooltip shows its icon."""
    button = labelled(window(window_title), Gtk.Button, label)[0]
    return {"shown": bool(button.get_child() and button.get_child().get_mapped())}


def cmd_resize(width, height, window_title=None):
    """Make the window this size, as dragging its edge would."""
    window(window_title).resize(width, height)
    for _ in range(30):
        pump()
        time.sleep(0.01)


def cmd_panes(window_title=None):
    """Where the split panes' dividers are: [{"x", "y", "height", "position"}] on screen, left to right."""
    out = []
    for w in descendants(window(window_title)):
        if isinstance(w, Gtk.Paned) and shown(w):
            gdk = w.get_window()
            ox, oy = gdk.get_origin()[1:]
            a = w.get_allocation()
            out.append({"x": ox + a.x + w.get_position(), "y": oy + a.y, "height": a.height,
                        "position": w.get_position()})
    return {"panes": sorted(out, key=lambda p: p["x"])}


def cmd_scroll(to=None, window_title=None, by_user=True):
    """Where the big text box is scrolled to: {"value", "upper", "page"} in pixels, and "top": where in the text
    the top of what's shown is (in characters); to: "top", "end" or a number
    of pixels first, as dragging its scroll bar there would (a moment for it to settle); not by_user: as the
    text view moving itself, or a wheel's scrolling gliding on, would."""
    scroll = field(window(window_title), "text").get_parent()
    adj = scroll.get_vadjustment()
    if to:
        target = {"top": 0, "end": adj.get_upper() - adj.get_page_size()}.get(to, to)
        if by_user:
            scroll.get_vscrollbar().emit("change-value", Gtk.ScrollType.JUMP, target)
        else:
            adj.set_value(target)
        for _ in range(200):  # till it's there (a jump glides there), and a moment more to settle
            pump()
            time.sleep(0.01)
            if abs(adj.get_value() - target) < 1:
                break
        for _ in range(10):
            pump()
            time.sleep(0.01)
    view = scroll.get_child()
    rect = view.get_visible_rect()
    return {"value": adj.get_value(), "upper": adj.get_upper(), "page": adj.get_page_size(),
            "top": view.get_iter_at_location(rect.x, rect.y)[1].get_offset()}


def cmd_click_icon():
    """Click the floating icon (press and release without moving)."""
    for kind in (Gdk.EventType.BUTTON_PRESS, Gdk.EventType.BUTTON_RELEASE):
        ev = Gdk.Event.new(kind)
        ev.button, ev.window, ev.x_root, ev.y_root = 1, app.capsule.win.get_window(), 120.0, 120.0
        app.capsule.win.emit("button-press-event" if kind == Gdk.EventType.BUTTON_PRESS else "button-release-event", ev)


def cmd_click(label, window_title=None, nth=0):
    """Click the button with this label (or tooltip); or flip the switch of the setting with this title."""
    buttons = labelled(window(window_title), Gtk.Button, label)
    if buttons:
        return buttons[nth].clicked()
    rows = [w for w in descendants(window(window_title)) if isinstance(w, Gtk.Box) and shown(w)
            and label in texts(w) and any(isinstance(k, Gtk.Switch) for k in descendants(w))]
    switch = next(k for k in descendants(rows[-1]) if isinstance(k, Gtk.Switch))
    switch.set_active(not switch.get_active())


def cmd_fill(name, text, window_title=None):
    w = field(window(window_title), name)
    if isinstance(w, Gtk.TextView):
        w.get_buffer().set_text(text)
    else:
        w.set_text(text)


def cmd_field(name, window_title=None):
    w = field(window(window_title), name)
    return {"text": (w.get_buffer().props.text.replace("\t", " ")  # (a tab shows as space to the gutter's edge)
                     if isinstance(w, Gtk.TextView) else w.get_text())}


def cmd_select(row, window_title=None):
    lb = next(w for w in descendants(window(window_title))
              if isinstance(w, Gtk.ListBox) and labelled(w, Gtk.ListBoxRow, row))
    lb.select_row(labelled(lb, Gtk.ListBoxRow, row)[0])


def cmd_choose(option, window_title=None, setting=None):
    """Choose option in the dropdown (of the setting with this title, if there are several)."""
    root = window(window_title)
    if setting:
        root = [w for w in descendants(root) if isinstance(w, Gtk.Box) and shown(w) and setting in texts(w)
                and any(isinstance(k, Gtk.ComboBoxText) for k in descendants(w))][-1]
    combo = next(w for w in descendants(root) if isinstance(w, Gtk.ComboBoxText) and shown(w))
    model = [r[0] for r in combo.get_model()]
    combo.set_active(model.index(option))


def cmd_tick(label, window_title=None, setting=None):
    """Tick or untick the checkbox with this label (in the row with this text, if there are several)."""
    root = window(window_title)
    if setting:
        root = [w for w in descendants(root) if isinstance(w, Gtk.Box) and shown(w) and setting in texts(w)
                and any(isinstance(k, Gtk.CheckButton) for k in descendants(w))][-1]
    check = labelled(root, Gtk.CheckButton, label)[0]
    if check.is_sensitive():  # (as clicking it: one greyed out can't be)
        check.set_active(not check.get_active())


def cmd_ticked(window_title=None, setting=None):
    """The labels of the ticked checkboxes (in the row with this text, if given)."""
    root = window(window_title)
    if setting:
        root = [w for w in descendants(root) if isinstance(w, Gtk.Box) and shown(w) and setting in texts(w)
                and any(isinstance(k, Gtk.CheckButton) for k in descendants(w))][-1]
    return {"ticked": [w.get_label() for w in descendants(root) if isinstance(w, Gtk.CheckButton) and shown(w)
                       and w.get_active()]}


def cmd_press(key, window_title=None):
    ev = Gdk.Event.new(Gdk.EventType.KEY_PRESS)
    ev.keyval = Gdk.keyval_from_name(key)
    window(window_title).emit("key-press-event", ev)


def cmd_close(window_title):
    window(window_title).close()


def cmd_clipboard():
    return {"text": Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD).wait_for_text()}


COMMANDS = {name[4:]: f for name, f in globals().items() if name.startswith("cmd_")}
buffer = b""


def on_input(fd, condition):
    global buffer
    chunk = os.read(fd, 65536)
    if not chunk:
        app.quit("the test closed stdin")
        return False
    buffer += chunk
    while b"\n" in buffer:
        line, buffer = buffer.split(b"\n", 1)
        GLib.idle_add(run, json.loads(line))  # not here: a command may open a dialog that waits for the next one
    return True


def run(msg):
    cid, name, replied = msg.pop("id"), msg.pop("cmd"), []

    def reply(**result):
        if not replied:
            replied.append(True)
            event("done", id=cid, **result)

    if name in ("click", "select", "close", "choose_from_menu"):  # one that opens a confirmation dialog only
        # returns once it's answered
        GLib.timeout_add(200, lambda: reply() or False)
    try:
        result = COMMANDS[name](**msg) or {}
        pump()
        reply(**result)
    except Exception as err:  # report it to the test rather than dying
        reply(error=f"{type(err).__name__}: {err}")
    return False


app = dictate_app.App()
GLib.io_add_watch(sys.stdin.fileno(), GLib.PRIORITY_DEFAULT, GLib.IO_IN | GLib.IO_HUP, on_input)
GLib.idle_add(lambda: event("ready", pid=os.getpid()))
app.run()
