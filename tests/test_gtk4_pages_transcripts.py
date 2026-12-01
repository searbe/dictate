"""The Transcripts page of the Rust app (app/src/pages/transcripts.rs, GTK 4): a picture of it, on transcripts
saved as the Python app saves them (the Markdown named by when it started, its topics, its summary and its
recordings beside it). The behaviour tests still run against the Python app."""
import json
import os
import shutil
import subprocess

import cairo
import numpy as np
import soundfile

from conftest import ROOT, needs_session

pytestmark = needs_session
APP = ROOT / "target/release/dictate"
STANDUP = """# Transcript, Wednesday 21 October 2026, 14:02

Lasted 2 min, until 14:04.

## Topics

- **Sign-ups dropped** (Priya, Me, Speaker 2): Priya: sign-ups fell on Thursday, maybe because of the new form.
- **Release date** (Me, Priya): Me wants to move the release to the tenth; Priya agrees, so QA gets the week.

## Summary

### Overview
Priya is walking through last week's dashboard.

## Transcript

**14:02:03 Priya:** Can everyone see my screen? This is the dashboard from last week.

**14:02:07 Speaker 2:** Yes, but it's a bit blurry.

**14:02:12 Priya:** So the sign-ups dropped on Thursday, and we think it's the new form.

**14:02:20 Me:** Is it the form, or the email check we added?

**14:02:26 Speaker 2:** The email check. Half the codes never arrive, and the ones that do take so long that people \
have given up and closed the tab by then, which is why it looks like the form.

**14:03:02 Me:** Then the release has to wait. Can we move it to the tenth?

**14:03:09 Priya:** The tenth works, QA gets the whole week.

**14:03:31 Priya:** Back to the codes: Sam, can you check the email provider today?
"""
TOPICS = {"topics": [{"title": "Sign-ups dropped", "colour": 0,
                      "points": ["Priya: sign-ups fell on Thursday, maybe because of the new form.",
                                 "Speaker 2: it's the email check; half the codes never arrive."]},
                     {"title": "Release date", "colour": 1,
                      "points": ["Me wants to move the release to the tenth; Priya agrees, so QA gets the week."]}],
          "of": [[2, 0], [3, 0], [4, 0], [5, 1], [6, 1], [7, 0]], "now": None, "small": False}
SUMMARY = {"text": "## Overview\nPriya is walking through last week's dashboard: sign-ups fell on Thursday.\n"
                   "## Discussed\n- **Sign-ups:** it's the email check, as half the codes never arrive.\n"
                   "## Action points\n- **Sam:** check the email provider today.", "final": True, "slices": []}
ROADMAP = """# Transcript, Tuesday 20 October 2026, 10:00

Lasted 32 min, until 10:32.

**10:00:04 Priya:** Morning, everyone. Shall we start with the roadmap and leave hiring for the end?

**10:00:11 Me:** Sounds good. I'd like to talk about the release date first.
"""
TALK = """# Transcript, Monday 19 October 2026, 16:30

Lasted 1 h 05 min, until 17:35.

**16:30:02 Speaker 1:** Welcome to the talk. Today I want to show you how speech recognition got small.
"""
NEWEST = "2026-10-21 14.02.00"


def saved(data, recordings=True):
    """Three saved transcripts in the data folder; the newest with topics, a summary and (recordings) its call."""
    folder = data / "transcripts"
    folder.mkdir(parents=True)
    for name, text in ((NEWEST, STANDUP), ("2026-10-20 10.00.00", ROADMAP), ("2026-10-19 16.30.00", TALK)):
        (folder / f"{name}.md").write_text(text)
    (folder / f"{NEWEST} topics.json").write_text(json.dumps(TOPICS))
    (folder / f"{NEWEST} summary.json").write_text(json.dumps(SUMMARY))
    if recordings:
        t = np.arange(16000 * 3) / 16000
        for who, hz in (("me", 220), ("them", 330)):
            soundfile.write(str(folder / f"{NEWEST} {who}.ogg"), (0.2 * np.sin(2 * np.pi * hz * t)).astype(np.float32),
                            16000, format="OGG", subtype="OPUS")
    return folder


def shot(tmp_path, name="transcripts"):
    """A picture of the Dictate window on Transcripts, with the data folder as it is: rows of (red, green, blue)."""
    out = tmp_path / f"{name}.png"
    env = {**os.environ, "DICTATE_DATA": str(tmp_path / "data"), "HOME": str(tmp_path), "DICTATE_ROOT": str(ROOT)}
    ran = subprocess.run([str(APP), "--shot", "transcripts", str(out)], capture_output=True, text=True, timeout=30,
                         env=env)
    assert ran.returncode == 0 and out.exists() and out.stat().st_size > 2000, ran.stderr[-2000:]
    keep = os.environ.get("DICTATE_SHOTS")  # (a folder to keep the pictures in, to look at them)
    if keep:
        os.makedirs(keep, exist_ok=True)
        shutil.copy(out, os.path.join(keep, out.name))
    picture = cairo.ImageSurface.create_from_png(str(out))
    width, height = picture.get_width(), picture.get_height()
    rows = np.frombuffer(picture.get_data(), np.uint8).reshape(height, picture.get_stride())[:, :width * 4]
    return rows.reshape(height, width, 4)[:, :, 2::-1]


def colours(picture, box=(0, 0, 1, 1)):
    """The colours in a part of the picture (left, top, right, bottom, as fractions of it)."""
    h, w, _ = picture.shape
    part = picture[int(box[1] * h):int(box[3] * h), int(box[0] * w):int(box[2] * w)]
    return {tuple(int(v) for v in colour) for colour in np.unique(part.reshape(-1, 3), axis=0)}


def blue(c):
    """The first topic's colour (DESIGN.md, topics: #8b9bff), or near it."""
    return c[2] > 200 and c[2] - c[0] > 60


def orange(c):
    """The second's (#ffa95c)."""
    return c[0] > 200 and c[0] - c[2] > 100


MIDDLE, RAIL = (0.4, 0.2, 0.74, 0.95), (0.75, 0.1, 1, 0.9)  # where the transcript is, and its topics


def test_saved_transcripts_are_listed_and_the_newest_is_shown_with_its_topics(tmp_path):
    saved(tmp_path / "data")

    picture = shot(tmp_path)

    assert picture.shape[1] >= 900 and picture.shape[0] >= 500
    assert len(colours(picture)) > 200  # (text, in several colours: not a blank window)
    for part in (MIDDLE, RAIL):  # a topic's name above its paragraphs, and the edge of its card
        found = colours(picture, part)
        assert any(blue(c) for c in found) and any(orange(c) for c in found)


def test_a_transcript_without_recordings_or_topics_is_shown_plain(tmp_path):
    folder = saved(tmp_path / "data", recordings=False)
    for extra in folder.glob(f"{NEWEST} *"):
        extra.unlink()

    picture = shot(tmp_path, "plain")

    assert len(colours(picture)) > 100
    assert not any(orange(c) for c in colours(picture, (0.4, 0.2, 1, 0.95)))  # no topics: nothing in their colours


def test_with_no_transcripts_it_says_how_to_start_one(tmp_path):
    picture = shot(tmp_path, "empty")

    assert len(colours(picture, (0.3, 0.3, 1, 0.8))) > 20  # (the icon and the two lines, in the middle)
