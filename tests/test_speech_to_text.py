"""Speech-to-text with the real models (Silero VAD + Parakeet). Deterministic: the same audio always gives the
same text. Needs the downloaded models; uses the sample recordings that come with Parakeet."""
import os
import re
import sys
import threading
import time
import wave

import numpy as np
import pytest

from conftest import MODELS, needs_models

pytestmark = [needs_models, pytest.mark.models]
RATE = 16000
ASK_NOT = "Ask not what your country can do for you. Ask what you can do for your country."


@pytest.fixture(scope="module")
def stt():
    from dictate import stt
    stt.load()
    return stt


def sample(name):
    """A bundled sample recording as 16 kHz 16-bit samples, the way Dictate records."""
    with wave.open(str(MODELS / f"parakeet/test_wavs/{name}.wav")) as w:
        audio, rate = np.frombuffer(w.readframes(w.getnframes()), np.int16), w.getframerate()
    t = np.arange(0, len(audio) / rate, 1 / RATE)
    return np.interp(t, np.arange(len(audio)) / rate, audio).astype(np.int16)


def words(text):
    return re.findall(r"\w+", text.lower())


def silence(seconds):
    return np.zeros(int(RATE * seconds), np.int16)


def save(path, samples):
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1), w.setsampwidth(2), w.setframerate(RATE), w.writeframes(samples.tobytes())
    return path


def test_speech_is_transcribed_with_punctuation(stt, tmp_path):
    assert stt.transcribe(save(tmp_path / "a.wav", sample("en"))) == ASK_NOT


def test_other_languages_are_transcribed_in_their_own_language(stt, tmp_path):
    assert stt.transcribe(save(tmp_path / "a.wav", sample("de"))) == "Alles hat ein Ende, nur die Wurst hat zwei."


def test_silence_and_noise_give_no_text(stt, tmp_path):
    hiss = (np.random.default_rng(1).normal(0, 300, RATE * 2)).astype(np.int16)
    assert stt.transcribe(save(tmp_path / "quiet.wav", silence(2))) == ""
    assert stt.transcribe(save(tmp_path / "hiss.wav", hiss)) == ""


def test_transcribing_while_recording_gives_the_same_text_as_afterwards(stt, tmp_path):
    """Speech, a pause, more speech: written as a recorder would while Dictate follows the file live."""
    audio = np.concatenate([silence(0.3), sample("en"), silence(1.5), sample("en"), silence(0.3)])
    path = tmp_path / "live.wav"
    live_started = threading.Event()

    def record():  # header first, then the samples arrive in 100 ms chunks (4x faster than real time)
        with open(path, "wb") as f:
            with wave.open(str(tmp_path / "header.wav"), "wb") as w:
                w.setnchannels(1), w.setsampwidth(2), w.setframerate(RATE)
            f.write((tmp_path / "header.wav").read_bytes())
            f.flush()
            live_started.wait()
            for i in range(0, len(audio), RATE // 10):
                f.write(audio[i:i + RATE // 10].tobytes())
                f.flush()
                time.sleep(0.025)

    recorder = threading.Thread(target=record)
    recorder.start()
    time.sleep(0.1)
    live = stt.Live(str(path))
    live_started.set()
    recorder.join()

    assert words(live.finish()) == words(f"{ASK_NOT} {ASK_NOT}")  # (each stretch is punctuated on its own:
    # "for you, ask" or "for you. Ask", as the model sees it there)
    assert stt.transcribe(save(tmp_path / "whole.wav", audio)) == f"{ASK_NOT} {ASK_NOT}"


def test_what_is_being_said_is_previewed_growing_from_the_start(stt, monkeypatch):
    """Two sentences with a short pause between, in a call (pause 1.2 s: one stretch): once the first is said,
    every preview starts with it, rather than showing only the last few seconds."""
    monkeypatch.setattr(stt, "PREVIEW", 0.2)
    previews = []
    live = stt.Live(on_preview=lambda start, text, *_: previews.append(text), pause=1.2)
    audio = np.concatenate([silence(0.3), sample("en"), silence(0.4), sample("en")])
    for i in range(0, len(audio), RATE // 10):  # as the recorder passes it on, 2x faster than real time
        live.push(audio[i:i + RATE // 10].tobytes())
        time.sleep(0.05)
    time.sleep(0.5)

    assert words(live.finish()) == words(f"{ASK_NOT} {ASK_NOT}")  # (each stretch is punctuated on its own:
    # "for you, ask" or "for you. Ask", as the model sees it there)
    later = [p for p in previews if len(p) > len(ASK_NOT) + 10]  # the second, growing behind the first: which
    assert len(later) > 3 and all(p.startswith(ASK_NOT) for p in later)  # stays as it was first transcribed
    assert len(set(later)) > 3  # (until the pause after it, the first is still being said, and is transcribed
    # again each time: "for you. Ask" or "for you, ask", as the model sees it then)


def heard(stt, parts):
    """What Live transcribes from parts pushed in turn as a call's microphone would push them: 16-bit samples, or
    "anew" (it's moved to another microphone). Returns [(start, text)]."""
    out = []
    live = stt.Live(pause=1.2, on_text=lambda start, end, text, *_: out.append((round(start, 1), text)))
    for part in parts:
        if isinstance(part, str):
            while live.pushed:  # (what's been pushed is fed first)
                time.sleep(0.02)
            time.sleep(0.3)
            live.anew()
            continue
        for i in range(0, len(part), RATE // 10):
            live.push(part[i:i + RATE // 10].tobytes())
    live.finish()
    return out


def test_moved_to_a_much_quieter_microphone_it_listens_afresh_and_still_hears_it(stt):
    loud, quiet = sample("en"), (sample("en") // 40).astype(np.int16)  # (a headset can be 20-40 times quieter)
    gap = silence(2)

    assert len(heard(stt, [loud, gap, quiet, gap])) == 1  # (as it was: still tuned to the loud one, it hears
    # nothing in the quiet one)
    found = heard(stt, [loud, gap, "anew", quiet, gap])
    assert [words(text) for _, text in found] == [words(ASK_NOT)] * 2
    assert found[1][0] == pytest.approx((len(loud) + len(gap)) / RATE, abs=0.5)  # (its time from the start)


def follow(stt, audio, **kw):
    """A dictation's text: audio pushed to stt.Whole as a recording arrives (4x faster than real time)."""
    whole = stt.Whole(**kw)
    for i in range(0, len(audio), RATE // 10):
        whole.push(audio[i:i + RATE // 10].tobytes())
        time.sleep(0.025)
    return whole.finish()


def test_a_dictation_is_recognised_whole_not_stretch_by_stretch(stt, tmp_path):
    """Speech, a pause, more speech: one piece, punctuated as one, the same as the file recognised afterwards."""
    audio = np.concatenate([silence(0.3), sample("en"), silence(1.0), sample("en"), silence(0.3)])

    assert follow(stt, audio) == f"{ASK_NOT} {ASK_NOT}"
    assert stt.transcribe(save(tmp_path / "a.wav", audio)) == f"{ASK_NOT} {ASK_NOT}"


def test_a_quiet_word_after_loud_ones_is_not_dropped(stt):
    """A sentence said loudly, then one mumbled 40 times quieter: the speech detector, tuned to the loud one,
    takes the quiet one for background (see test_moved_to_a_much_quieter_microphone...); a dictation still has it."""
    loud, quiet = sample("en"), (sample("en") // 40).astype(np.int16)

    assert len(heard(stt, [loud, silence(2), quiet, silence(2)])) == 1  # stretch by stretch: lost
    assert words(follow(stt, np.concatenate([loud, silence(1), quiet, silence(0.5)]))) == words(f"{ASK_NOT} {ASK_NOT}")


def test_a_long_dictation_is_recognised_in_pieces_cut_at_its_pauses(stt, monkeypatch):
    monkeypatch.setattr(stt.Whole, "PIECE", 3.0)  # (the sample's about 5 s)
    audio = np.concatenate([sample("en"), silence(0.8), sample("en"), silence(0.8), sample("en")])

    assert words(follow(stt, audio)) == words(f"{ASK_NOT} {ASK_NOT} {ASK_NOT}")


def test_letting_go_after_a_pause_the_text_is_ready(stt):
    """Recognised at the pause, while still recording: letting go, nothing's left to recognise."""
    whole = stt.Whole()
    audio = np.concatenate([sample("en"), silence(1.0)])
    for i in range(0, len(audio), RATE // 10):
        whole.push(audio[i:i + RATE // 10].tobytes())
    time.sleep(3)  # (the pause, and its recognition)
    started = time.monotonic()

    assert whole.finish() == ASK_NOT
    assert time.monotonic() - started < 0.1  # (recognising it would take ~0.15 s)


@pytest.mark.skipif(not sys.platform.startswith("linux"), reason="Linux records with pw-record")
def test_a_call_is_transcribed_as_it_is_recorded_and_saved_as_it_was_heard(stt, tmp_path, monkeypatch):
    """dictate-core runs pw-record, passes what it hears to the ear transcribing it and to Dictate, and saves it
    as Ogg Opus: played back, the file says the same. (A stand-in pw-record, that plays the sample.)"""
    import soundfile

    from dictate import osio
    bin_dir, heard_file = tmp_path / "bin", tmp_path / "heard.raw"
    bin_dir.mkdir()
    heard_file.write_bytes(np.concatenate([silence(0.3), sample("en"), silence(3)]).tobytes())  # (the pause
    # that ends the stretch is 1.2 s: with 1.5 s it only just did, 2 runs in 3)
    (bin_dir / "pw-record").write_text(f"#!/bin/sh\ncat {heard_file}\nexec sleep 60\n")
    (bin_dir / "pw-record").chmod(0o755)
    monkeypatch.setenv("PATH", f"{bin_dir}:{os.environ['PATH']}")
    stt.core.core.proc.kill()  # (dictate-core finds pw-record on the PATH it was started with: start it again)
    stt.core.core.proc.wait()
    said, passed_on = [], []
    live = stt.Live(pause=1.2, on_text=lambda start, end, text, *_: said.append(text))
    rec = osio.Recorder()

    rec.start(str(tmp_path / "call.ogg"), live=live, on_audio=passed_on.append)
    deadline = time.monotonic() + 10
    while not said and time.monotonic() < deadline:
        time.sleep(0.05)
    rec.stop()

    assert live.finish() == ASK_NOT and said == [ASK_NOT]
    assert b"".join(passed_on) == heard_file.read_bytes()
    saved, rate = soundfile.read(str(tmp_path / "call.ogg"), dtype="int16")
    assert rate == RATE and len(saved) == pytest.approx(len(heard_file.read_bytes()) // 2, abs=RATE // 100)
    assert words(stt.transcribe(save(tmp_path / "saved.wav", saved))) == words(ASK_NOT)
