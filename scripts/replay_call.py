#!/usr/bin/env python3
"""Replay a transcribed call through transcribe mode again:
python scripts/replay_call.py "data/transcripts/<stem>" [out.md]

Takes a transcript's two recordings (`<stem> them.ogg` and `<stem> me.ogg`, while they're kept) and feeds them
through transcript.Session as a call would be heard (dictate-core's ears and call, speaker voices, the echo
check), ten times as fast as it was said, then writes the new transcript to out.md (by default a temporary file;
never over the original) and prints who was heard, for how long and how alike their voices are. Use it to see
what a change to core/src, voices.py or transcript.py does to a real call.
Topics and the summary aren't made (no model is loaded). Remembered voices are only used
with --remembered (they're read, never changed)."""
import sys
import tempfile
import threading
import time
from datetime import datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
import dictate

dictate.bootstrap(gui=False)
import numpy as np
import soundfile

from dictate import stt, summary, topics, transcript, voices

FASTER = 10  # times as fast as it was said (dictate-core keeps the speakers' last two minutes: it has to keep up)


def session(stem, out, remembered=()):
    """A Session as Session() makes one, without its recorders, model or timers."""
    s = transcript.Session.__new__(transcript.Session)
    s.started, s.t0, s.on_change = datetime.strptime(Path(stem).name, transcript.STAMP), time.monotonic(), lambda: None
    s.path, s.heard, s.voices, s.pending = Path(out), [], voices.Voices(remembered), set()
    s.previewing, s.muted = {}, {who: [] for who, _ in transcript.SOURCES}
    s.paused = s.stopped = s.asking = s.deleted = False
    s.resumed = s.added = 0.0
    s.topics, s.asked, s.summary = topics.Topics(), set(), summary.Summary()
    s.call = stt.Call(s.from_core, voices=True, segmenter=voices.segmenter_available())
    return s


def samples(audio):
    return (np.clip(audio, -1, 1) * 32767).astype(np.int16).tobytes()



def replay(stem, them, me, out, remembered=()):
    """The Session that hearing them (the speakers) and me (the microphone), 16 kHz float samples, makes;
    finished, and saved to out. stem: a transcript's, for the time it started."""
    stt.load()
    lock = threading.Lock()
    transcript.GLib.idle_add = lambda f, *a: (lock.acquire(), f(*a), lock.release()) and False  # (no GTK loop here)
    s = session(stem, out, remembered)
    voices.remembering = lambda: False  # (so nothing is written beside out.md)
    ears = {who: stt.Live(pause=transcript.PAUSE, call=s.call, who=who) for who in ("them", "me")}
    for at in range(0, max(len(them), len(me)), stt.RATE):  # a second at a time, as it was said
        s.call.played(samples(them[at:at + stt.RATE]))
        ears["them"].push(samples(them[at:at + stt.RATE]))
        ears["me"].push(samples(me[at:at + stt.RATE]))
        time.sleep(1 / FASTER)
    for live in ears.values():
        live.finish()
    s.stopped = True
    s.call.end()
    s.now = lambda: len(them) / stt.RATE
    s.save()
    return s


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    if not args:
        sys.exit(" ".join(__doc__.splitlines()[:2]))  # the usage line
    stem = args[0].removesuffix(".md")
    out = args[1] if len(args) > 1 else tempfile.mkstemp(suffix=".md")[1]
    them = soundfile.read(f"{stem} them.ogg", dtype="float32")[0]
    me = soundfile.read(f"{stem} me.ogg", dtype="float32")[0]
    s = replay(stem, them, me, out, voices.remembered() if "--remembered" in sys.argv else ())

    names = [who for _, who, _ in s.paragraphs()]
    print(f"{len(names)} paragraphs, written to {out}")
    centres, heard = s.voices.centres(), {}
    for v, seconds in zip(s.voices.of, s.voices.seconds):
        heard[v] = heard.get(v, 0.0) + seconds
    label = lambda v: s.voices.label(s.voices.of.index(v))
    for v in centres:
        alike = ", ".join(f"{label(o)} {float(centres[v] @ centres[o]):.2f}" for o in centres if o != v)
        print(f"  {label(v)}: {names.count(label(v))} paragraphs, {heard[v]:.0f} s heard; alike: {alike or '-'}")
    if "Me" in names:
        print(f"  Me: {names.count('Me')} paragraphs")


if __name__ == "__main__":
    main()
