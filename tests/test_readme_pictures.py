"""The README's pictures, taken from the app on sample data in the tests' own desktop (never yours):
DICTATE_README_DIR=docs .venv/bin/python scripts/test.py tests/test_readme_pictures.py
Skipped unless DICTATE_README_DIR is set. The sample is the same in each: a few days of dictations, three saved
transcripts, and a call about sign-ups and a release date."""
import json
import os
import subprocess
import time
import wave
from datetime import date, timedelta
from pathlib import Path

import cairo
import pytest
from test_summary import summary_rule
from test_topics import TOPICS

from conftest import needs_session
from harness.client import eventually

ASKED = os.environ.get("DICTATE_README_DIR")
pytestmark = [needs_session, pytest.mark.skipif(not ASKED, reason="makes the README's pictures")]
OUT = Path(os.environ.get("DICTATE_README_DIR") or ".")

TODAY, EARLIER = date.today().isoformat(), (date.today() - timedelta(days=1)).isoformat()
SAMPLE = [  # (day, time, text, raw, cleaned, app, refinement, has a recording)
    (EARLIER, "09:12:04", "Morning! Can you send me the slides before the 10 o'clock?",
     "um morning can you can you send me the slides before the uh ten o'clock", None, "Slack", "Slack", True),
    (EARLIER, "11:40:31",
     "For the release, we need to:\n- fix the login bug\n- write the release notes\n- tell marketing",
     "so for the release we need to uh fix the login bug write the release notes and then tell marketing", None,
     "Slack", "Slack", True),
    (TODAY, "14:05:12", "Run the tests with `pytest -k login` and tell me what fails.",
     "run the tests with pytest dash k login and tell me what fails", None, "other computer", "AI agent", True),
    (TODAY, "15:22:47", "running about ten minutes late sorry", None, None, "firefox", None, False),
    (TODAY, "15:48:10", "I think we should move the Tuesday stand-up to 10:30 because half the team is in a different "
                        "time zone.",
     "so I think we should like move the the stand up to ten thirty because uh half the team is in the other time zone "
     "sorry Tuesday's stand up not every day",
     "So I think we should move the Tuesday stand up to ten thirty because half the team is in the other time zone.",
     "Slack", "Slack", True),
]
SAVED = {  # transcripts saved earlier: file name, how long, [(clock, who, text)]
    "2026-10-20 10.00.00": ("32 min", [
        ("10:00:04", "Priya", "Morning, everyone. Shall we start with the roadmap and leave hiring for the end?"),
        ("10:00:11", "Me", "Sounds good. I'd like to talk about the release date first, because it affects everything "
                           "else.")]),
    "2026-10-19 16.30.00": ("1 h 05 min", [("16:30:02", "Speaker 1", "Welcome to the talk. Today I want to show you "
                                            "how speech recognition got small enough to run on a laptop.")]),
    "2026-10-16 09.15.00": ("12 min", [("09:15:06", "Speaker 1", "Hi, thanks for calling. How can I help?"),
                                       ("09:15:09", "Me", "Hi, I'm calling about my broadband bill.")]),
}
CALL = [  # (who: a voice, or "me" for the microphone, what they say)
    ("priya", "Can everyone see my screen? This is the dashboard from last week."),
    ("sam", "Yes, but it's a bit blurry."),
    ("priya", "So the sign-ups dropped on Thursday, and we think it's the new form."),
    ("me", "Is it the form, or the email check we added?"),
    ("sam", "The email check. Half the codes never arrive."),
    ("me", "Then the release has to wait. Can we move it to the tenth?"),
    ("priya", "The tenth works, QA gets the whole week."),
    ("priya", "Back to the codes: Sam, can you check the email provider today?"),
]
FOUND = [  # what the model finds as the call goes on: each new line (numbered 1), and the topic it's about
    ("Speaker 1: So the sign-ups", "Sign-ups dropped",
     "Priya: sign-ups fell on Thursday, maybe because of the new form."),
    ("Speaker 2: The email check", "Sign-ups dropped", "Sam: it's the email check; half the codes never arrive."),
    ("Me: Then the release", "Release date", "Me wants to move the release to the tenth."),
    ("Speaker 1: The tenth works", "Release date", "Priya agrees, so QA gets the whole week."),
    ("Speaker 1: Back to the codes", "Sign-ups dropped", "Priya asks Sam to check the email provider today."),
]
SUMMARY = """## Overview
Priya is walking through last week's dashboard: sign-ups fell on Thursday, and the release date depends on why.
## Discussed
- **Sign-ups:** Priya thought the new form; Sam says it's the email check, as half the codes never arrive.
- **Release date:** Me would rather move it than ship the login work half done.
## Agreed
- The release moves to the tenth, so QA gets the whole week.
## Action points
- **Sam:** check the email provider today.
## Open questions
- Whether rolling back the new form is still needed."""


def shot(app, name, window, width=None, height=None):
    subprocess.run(["xdotool", "mousemove", "1", "1"], check=False)  # (no row shown as hovered)
    for _ in range(2 if width else 0):  # (twice: a window whose page just changed can miss the first)
        app.send("resize", width=width, height=height, window_title=window)
        time.sleep(0.5)
    time.sleep(1)  # (what changed has been drawn)
    path = OUT / f"{name}.png"
    app.send("screenshot", path=str(path), window_title=window)
    assert path.stat().st_size > 2000
    return path


def sample(data):
    (data / "audio").mkdir(parents=True, exist_ok=True)
    lines = []
    for day, when, text, raw, cleaned, app_name, refinement, recorded in SAMPLE:
        entry = {"t": f"{day}T{when}", "text": text, "app": app_name, "cleanup": raw is not None}
        entry |= {k: v for k, v in (("raw", raw), ("cleaned", cleaned), ("refinement", refinement)) if v}
        if recorded:
            entry["audio"] = f"{day}-{when.replace(':', '')}.wav"
            with wave.open(str(data / "audio" / entry["audio"]), "wb") as w:  # (a silent stand-in)
                w.setnchannels(1), w.setsampwidth(2), w.setframerate(16000), w.writeframes(bytes(3200))
        lines.append(json.dumps(entry))
    (data / "dictations.jsonl").write_text("\n".join(lines) + "\n")
    (data / "transcripts").mkdir(exist_ok=True)
    for stem, (took, said) in SAVED.items():
        (data / "transcripts" / f"{stem}.md").write_text(f"# Transcript\n\nLasted {took}, until 00:00.\n" + "".join(
            f"\n**{clock} {who}:** {text}\n" for clock, who, text in said))
    voices = [{"name": name, "vector": [0.1] * 192, "t": "2026-10-20T10:00:00"} for name in ("Priya", "Sam")]
    (data / "voices.json").write_text(json.dumps({"remember": True, "voices": voices}))


def opened(start, model=None):
    if model:
        found = [{"prompt": TOPICS, "text": f"1. {line}", "reply": json.dumps(
            {"topics": [{"topic": 0, "title": title, "said": said, "lines": [1]}]})} for line, title, said in FOUND]
        model.rules(*found, summary_rule(SUMMARY))
    app = start()  # (the built-in refinements)
    sample(app.data)
    return app


def test_the_dictate_window(start):
    app = opened(start)
    app.send("menu", path=["Dictations"])
    app.wait_window("Dictations")
    shot(app, "dictations", "Dictations", 1120, 640)
    app.click("Cleanup", "Dictations")
    shot(app, "cleanup-step", "Dictations", 1120, 420)
    app.click("Cleanup", "Dictations")
    app.click("Slack", "Dictations")
    shot(app, "refinement-step", "Dictations", 1120, 420)
    for menu, title in (("Refinements…", "Refinements"), ("Settings…", "Settings")):
        app.send("menu", path=[menu])
        app.wait_window(title)
        if title == "Refinements":
            app.send("select", row="Slack", window_title=title)
        shot(app, title.lower(), title, 1120, 640)
    app.send("select", row="Voices", window_title="Settings")
    shot(app, "voices", "Voices", 1120, 640)


def test_a_call(start, model):
    app = opened(start, model)
    app.ctrl_win_win()
    app.wait_window("Transcripts")
    for who, text in CALL:
        if who == "me":
            app.hear(text, source="mic", length=2)
        else:
            app.hear(text, voice=who, length=2)
        time.sleep(0.3)
    eventually(lambda: "Release date" in app.read("Transcripts"), timeout=30)
    for label, new in (("Speaker 1", "Priya"), ("Speaker 2", "Sam")):
        app.click(label, "Transcripts")
        app.wait_window(None)
        app.send("fill", name="Name", text=new)
        app.click("Rename")
        eventually(lambda new=new: new in app.read("Transcripts"))
    shot(app, "transcripts", "Transcripts", 1180, 600)
    app.click("Summary", "Transcripts")
    eventually(lambda: "Action points" in app.read("Transcripts"), timeout=30)
    shot(app, "summary", "Transcripts", 1180, 600)
    capsule(app, "call")


def test_the_picker_and_the_capsule(start, model):
    cleaned = "So for the release, we need to fix the login bug, write the release notes, and then tell marketing."
    model.rules({"prompt": "", "text": "", "reply": cleaned})
    app = opened(start)
    capsule(app, "idle")
    app.send("say", text="so for the release we need to fix the login bug")
    app.send("keys", down=["ctrl", "meta"])
    app.wait_for("recording")
    time.sleep(2)  # (its clock has moved on)
    capsule(app, "dictating")
    app.send("keys", down=["alt"])
    app.send("keys", up=["alt"])
    app.send("keys", up=["meta", "ctrl"])
    app.wait_window("Refine")
    shot(app, "picker", "Refine")
    app.send("press", key="Escape", window_title="Refine")


def capsule(app, name):
    time.sleep(0.8)
    app.send("screenshot", path=str(OUT / f".capsule-{name}.png"), window_title="Dictate capsule")


def test_the_capsule_in_each_state(start, model):
    """The idle, dictating and call capsules (taken above), and one at work: side by side, at twice the size, over a
    backdrop like a desktop's, each named under it."""
    model.rules({"op": "upper"})
    app = start(refinements=[], env={"FAKE_LLAMA_LOAD": "3"})
    app.dictate("hello there", wait=False)
    eventually(lambda: (app.send("icon")["step"] or {}).get("icon") == "hourglass", timeout=5)
    time.sleep(1.5)
    capsule(app, "working")
    states = [("Idle", "idle"), ("Dictating", "dictating"), ("Working on it", "working"),
              ("Transcribing a call", "call")]
    cell, scale = 230, 2  # px
    width, height = cell * len(states) + 16, 56 + 24
    surface = cairo.ImageSurface(cairo.FORMAT_ARGB32, width * scale, height * scale)
    cr = cairo.Context(surface)
    cr.scale(scale, scale)
    backdrop = cairo.LinearGradient(0, 0, width, height)
    backdrop.add_color_stop_rgb(0, 0.16, 0.18, 0.26)
    backdrop.add_color_stop_rgb(1, 0.09, 0.10, 0.14)
    cr.set_source(backdrop)
    cr.paint()
    for n, (label, name) in enumerate(states):
        picture = OUT / f".capsule-{name}.png"
        cr.set_source_surface(cairo.ImageSurface.create_from_png(str(picture)), 16 + n * cell - 10, 0)
        cr.paint()
        picture.unlink()
        cr.select_font_face("Inter", cairo.FONT_SLANT_NORMAL, cairo.FONT_WEIGHT_NORMAL)
        cr.set_font_size(11)
        cr.set_source_rgba(0.64, 0.65, 0.69, 1)
        cr.move_to(16 + n * cell, 56 + 12)
        cr.show_text(label)
    surface.write_to_png(str(OUT / "capsule-states.png"))
