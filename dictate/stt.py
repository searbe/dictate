"""Speech-to-text: Silero VAD strips non-speech, then Parakeet TDT 0.6B v3 (full precision, CPU). The models
run in dictate-core (core.py, core/src); this is how the rest of Dictate asks it.

Live transcribes while recording: at each pause, the speech so far is transcribed in the background,
so when recording stops only the stretch since the last pause is left. transcribe() does a whole file."""
import logging
import queue
import threading
import wave
from dataclasses import dataclass

import numpy as np

from . import core

log = logging.getLogger(__name__)

RATE = 16000
PREVIEW = 1.0  # seconds between previews of the stretch still being spoken (transcribe mode)


def load():
    """Load the speech model once (slow, ~1s); called in the background at startup."""
    core.ask("load")


def _sound(samples):
    return np.ascontiguousarray(samples, np.float32).tobytes()


def stretches(samples, pause=0.4):
    """[(start sample, samples)]: the stretches of speech in samples, as Live would find them."""
    head, block = core.ask("stretches", _sound(samples), pause=pause)
    sound, out, at = np.frombuffer(block, np.float32), [], 0
    for start, length in head["stretches"]:
        out.append((start, sound[at:at + length]))
        at += length
    return out


@dataclass
class Heard:
    text: str
    words: list  # [(seconds into it, word)]; the words joined are exactly the text


def _recognise(samples):
    head, _ = core.ask("recognise", _sound(samples))
    return Heard(head["text"], [tuple(w) for w in head["words"]])


def _decode(samples):
    return _recognise(samples).text.strip()


def words(heard):
    """[(seconds into the stretch, word)]; the words joined are exactly its text."""
    return heard.words


def transcribe(wav_path):
    """A whole recording's text, recognised as a dictation is (see Whole)."""
    with wave.open(str(wav_path)) as w:
        whole = Whole()
        whole.push(w.readframes(w.getnframes()))
    return whole.finish()


class Live:
    """Follows a WAV file while it's being recorded, or (no wav_path) the 16-bit samples given to push().
    Each stretch of speech the VAD closes off (i.e. after a pause) is transcribed in the background;
    finish() does the rest and returns the text. on_text(start, end, text, samples, words), if given, is called
    (on a thread of this Live's) for each stretch as it's transcribed, with its start and end in seconds from the
    start and words() for when each word was said. on_preview(start, text, samples, at), if given, is called
    about every PREVIEW seconds while a stretch is still being spoken, with what it says so far (for showing
    only: the stretch is transcribed whole once it ends) and the end of its sound, from at seconds.
    pause: seconds of silence that end a stretch (default: 0.4, for dictation). All of it is done in
    dictate-core (core/src/live.rs): this passes the sound on and what's heard back."""
    WHOLE = False
    pushed = ()  # (nothing pushed waits here: it's passed straight on)

    def __init__(self, wav_path=None, on_text=None, on_preview=None, pause=None, call=None, who=None):
        """call, who: the Call it's an ear of, and whose ("me" or "them"): what it hears goes there, in
        dictate-core, and reaches Dictate through the call, not through on_text and on_preview."""
        self.on_text, self.on_preview, self.events = on_text, on_preview, queue.Queue()
        self.thread = threading.Thread(target=self._heard, daemon=True)
        self.thread.start()
        self.ear = core.ear(lambda head, block: self.events.put((head, block)), whole=self.WHOLE,
                            path=str(wav_path) if wav_path else None, pause=pause, text=bool(on_text or call),
                            preview=PREVIEW if on_preview or call else None, piece=getattr(self, "PIECE", None),
                            call=call.id if call else None, who=who)

    def _heard(self):
        while (event := self.events.get()) is not None:
            head, samples = event[0], np.frombuffer(event[1], np.float32)
            try:
                if head["event"] == "gone":
                    continue  # (dictate-core stopped: whoever's recording says so, see osio.Recorder)
                if head["event"] == "text":
                    self.on_text(head["start"], head["end"], head["text"], samples, [tuple(w) for w in head["words"]])
                else:
                    self.on_preview(head["start"], head["text"], samples, head["at"])
            except Exception:
                log.exception("what was heard couldn't be taken in")

    def anew(self):
        """From what's pushed next, listen afresh (from any thread): the audio comes from another microphone now.
        The speech detector carries on from what it's heard, so after a loud microphone's speech, a quiet one's (a
        headset's can be 20 times quieter than a webcam's: 26 dB) sounds like background to it, and isn't
        transcribed at all: tried on a real call moved from a webcam to a headset and back, nothing said on the
        headset was found; started afresh at each move, all of it was. (Lifting the quiet one's loudness instead
        brought up other people across the room, from the webcam.) What's being said when it moves is ended
        there and transcribed; times carry on from the start."""
        core.send({"op": "anew", "ear": self.ear})

    def push(self, samples):
        """More audio (bytes of 16-bit mono samples), from any thread."""
        core.send({"op": "push", "ear": self.ear}, bytes(samples))

    def finish(self):
        """Call once recording has stopped and the file is complete. Returns the whole transcript."""
        try:
            text = core.ask("finish", ear=self.ear)[0]["text"]
        except core.Gone:
            log.warning("dictate-core stopped while transcribing: what it hadn't sent yet is lost")
            text = ""
        core.forget(self.ear)
        self.events.put(None)  # (everything heard came before the answer: it's all taken in before we return)
        self.thread.join()
        return text


class Call:
    """A call being transcribed, in dictate-core (core/src/call.rs): what its ears (Live(call=, who=)) hear is
    worked out there into who said what, and kept: the microphone's stretches cut at their short pauses, without
    the speakers' echoes; the speakers' split between voices, each part given to the voice it sounds like.
    changed(head) is given the transcript each time it changes, on core.py's reader thread (it mustn't wait for
    dictate-core): head["lines"] ([who, start, end, text, who's name, whether it's still to be split between
    voices], in time order), head["previews"] ([start, who's name, text]: what's being said now) and
    head["added"] (something was added to it just now). voices, segmenter: whether those models are there;
    remembered: [(name, voiceprint)] of voices to recognise."""

    def __init__(self, changed, voices=True, segmenter=True, remembered=()):
        self.changed, self.last = changed, None
        self.id = core.listen(self._event)
        core.ask("call", call=self.id, voices=voices, segmenter=segmenter,
                 remembered=[[name, np.asarray(v).tolist()] for name, v in remembered])

    def _event(self, head, block):
        if head["event"] != "gone":  # (dictate-core stopped: whoever's recording says so, see osio.Recorder)
            self.changed(head)

    def say(self, who, start, end, text, voiceprint=None):
        """A stretch, whole, with nothing to work out (the tests say what's heard this way)."""
        block = b"" if voiceprint is None else np.ascontiguousarray(voiceprint, np.float32).tobytes()
        core.send({"op": "say", "call": self.id, "who": who, "start": start, "end": end, "text": text}, block)

    def previewing(self, who, start, text):
        """What who is saying so far (None: nothing, after all), given whole: as say()."""
        core.send({"op": "previewing", "call": self.id, "who": who, "start": start, "text": text})

    def mute(self, who, on):
        """Leave out what who says from now (on), or keep it again."""
        core.send({"op": "mute", "call": self.id, "who": who, "on": on})

    def rename(self, label, name):
        """Name the voice shown as label (naming two voices the same makes them one): its sound (to remember it
        by), or None if no voice is shown as label."""
        return core.ask("rename", call=self.id, label=label, name=name)[0].get("sound")

    def voiceprints(self):
        """{what each voice in the transcript is called: its sound}."""
        return dict(core.ask("voiceprints", call=self.id)[0].get("voices", [])) if self.last is None else self.last

    def played(self, chunk):
        """More of what the speakers play (16-bit samples), when no osio.Recorder(call=) records them."""
        core.send({"op": "played", "call": self.id}, bytes(chunk))

    def end(self):
        """Once its ears have finished: returns when everything heard is in the transcript, and changed() has
        been given it. From then on voiceprints() gives them as they were in the end, and nothing else here does
        anything: dictate-core has let go of the call."""
        try:
            self.last = dict(core.ask("end_call", call=self.id)[0].get("voices", []))
        except core.Gone:
            log.warning("dictate-core stopped before the call ended: what it hadn't sent yet is lost")
            self.last = {}
        core.forget(self.id)


class Whole(Live):
    """For dictating: follows the recording as Live does, but recognises it in long pieces, all of their sound
    (pauses and all), rather than each stretch of speech on its own. Cut at every short pause, the model had
    only a few words to go on at a time, and the speech detector dropped words it took for background (a
    mumble, a quiet word): today's dictations, recognised whole, fixed "call request branch" (pull request
    branch), "play spodges" (clay splodges), "when You get And I think" (when you get attacked and I think),
    and stray capitals at each cut. How long a piece is, and the rest: core/src/live.rs."""
    WHOLE = True
    PIECE = 30.0  # seconds: a recording's recognised in one piece up to this; longer, cut at the first pause after

    def __init__(self, wav_path=None):
        super().__init__(wav_path)
