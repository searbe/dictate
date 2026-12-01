"""dictate-core (core/, Rust): the speech and voice models and the transcribing of a recording as it's made, in a
program of its own, so that however long a model takes, nothing here waits for it: not the window, nor the
threads reading the recordings. (In this one, sherpa-onnx's Python kept every other thread waiting for as long
as it worked out where a voice changed, 3 s at a time: on 2026-12-01 a call lost an eighth of its sound that way.)

Started when first needed, and again if it's gone; it stops when Dictate does (its input closes). ask() sends a
request and waits for its answer; send() doesn't wait. What an ear (stt.Live) hears, and what happens to a
recording (osio.Recorder), comes back as events, passed to its heard(head, block) on the reader's thread. If
dictate-core stops by itself (it crashed), each is told so with a last event, "gone": nothing more will come.
Messages are as core/src/proto.rs says."""
import itertools
import json
import logging
import struct
import subprocess
import threading

from . import ROOT

log = logging.getLogger(__name__)

PROGRAM = ROOT / "target/release/dictate-core"
MODELS = ROOT / "models"


class Gone(RuntimeError):
    """dictate-core stopped before answering."""


class Core:
    def __init__(self):
        self.proc, self.lock, self.ids = None, threading.Lock(), itertools.count(1)
        self.waiting = {}  # request id: [threading.Event, answer, the process asked], until it's answered
        self.ears = {}  # ear or recording id: its heard(head, block)
        self.owner = {}  # and the process it was started in (gone with that one, not with one before it)

    def _start(self):
        if not PROGRAM.exists():
            raise FileNotFoundError(f"{PROGRAM} isn't built: run ./cargo.sh build --release")
        self.proc = subprocess.Popen([str(PROGRAM), str(MODELS)], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        threading.Thread(target=self._read, args=(self.proc,), daemon=True, name="core").start()

    def send(self, head, block=b""):
        message = json.dumps(head).encode()
        with self.lock:
            if not self.proc or self.proc.poll() is not None:
                self._start()
            if head.get("id") in self.waiting:
                self.waiting[head["id"]][2] = self.proc
            for key in ("ear", "rec", "call"):
                if head.get(key) in self.ears:
                    self.owner.setdefault(head[key], self.proc)
            try:
                self.proc.stdin.write(struct.pack("<II", len(message), len(block)) + message + block)
                self.proc.stdin.flush()
            except OSError as err:
                raise Gone(str(err)) from err

    def ask(self, op, block=b"", **head):
        """(head, block): the answer to a request."""
        request, slot = next(self.ids), [threading.Event(), None, None]
        self.waiting[request] = slot
        try:
            self.send({"op": op, "id": request, **head}, block)
            slot[0].wait()
        finally:
            self.waiting.pop(request, None)
        if slot[1] is None:
            raise Gone(f"dictate-core stopped before answering {op}")
        if "unknown" in slot[1][0]:
            raise RuntimeError(f"dictate-core doesn't know {op!r}: it's older than this code. Build it again: "
                               "./cargo.sh build --release")
        return slot[1]

    def ear(self, heard, **settings):
        """Start transcribing a recording (core/src/live.rs); returns the ear's id, for push, anew and finish."""
        ear = next(self.ids)
        self.ears[ear] = heard
        self.send({"op": "ear", "ear": ear, **settings})
        return ear

    def listen(self, heard):
        """An id for a recording: its events go to heard(head, block), on the reader's thread."""
        rec = next(self.ids)
        self.ears[rec] = heard
        return rec

    def _read(self, proc):
        def exactly(n):
            data = proc.stdout.read(n)
            if len(data) < n:
                raise EOFError
            return data
        try:
            while True:
                head_length, block_length = struct.unpack("<II", exactly(8))
                head, block = json.loads(exactly(head_length)), exactly(block_length)
                if "event" in head:
                    heard = self.ears.get(head.get("ear", head.get("rec", head.get("call"))))
                    if heard:
                        heard(head, block)
                elif head.get("id") in self.waiting:
                    slot = self.waiting[head["id"]]
                    slot[1] = (head, block)
                    slot[0].set()
        except (EOFError, OSError, ValueError):
            log.warning("dictate-core stopped (exit code %s)", proc.wait())
            for slot in list(self.waiting.values()):  # (whoever's waiting for this one: Gone)
                if slot[2] is proc:
                    slot[0].set()
            theirs = [key for key in self.ears if self.owner.get(key) is proc]  # its ears and recordings went
            listeners = [self.ears.pop(key) for key in theirs]  # with it (not those started since, in the next)
            for heard in listeners:
                heard({"event": "gone"}, b"")


core = Core()
ask, send, ear, listen = core.ask, core.send, core.ear, core.listen


def forget(ear):
    core.ears.pop(ear, None)
