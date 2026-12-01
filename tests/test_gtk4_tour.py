"""A tour of the Rust app in pictures, for looking it over: each page of the Dictate window, a call being
transcribed, and the HUDs, kept in $DICTATE_SHOTS if that's set (else a temporary folder). Rust app only."""
import os
import time
from pathlib import Path

import pytest

from conftest import needs_session
from harness.client import eventually, refinement
from test_dictations_page import MONDAY, TUESDAY, past
from test_topics import BUDGET, HIRING

pytestmark = [needs_session, pytest.mark.skipif(os.environ.get("DICTATE_TEST_APP") != "rust", reason="the Rust app's")]


def shot(app, folder, name, window):
    time.sleep(0.8)  # (what changed has been drawn)
    path = Path(os.environ.get("DICTATE_SHOTS") or folder) / f"{name}.png"
    app.send("screenshot", path=str(path), window_title=window)
    assert path.stat().st_size > 2000
    return path


def test_the_pages(start, tmp_path):
    app = start(refinements=[refinement("Chat", "c", apps="slack"), refinement("Email", "e", default=True)])
    past(app.data, MONDAY, TUESDAY, audio=["monday.wav"])
    for menu, title in (("Dictations", "Dictations"), ("Refinements…", "Refinements"), ("Settings…", "Settings")):
        app.send("menu", path=[menu])
        app.wait_window(title)
        shot(app, tmp_path, f"page-{title.lower()}", title)


def test_a_call_being_transcribed(start, tmp_path, model):
    model.rules(BUDGET, HIRING)
    app = start(refinements=[])
    app.ctrl_win_win()
    app.wait_window("Transcripts")
    app.hear("Shall we look at the budget for next quarter?", voice="alice", length=3)
    app.hear("I think it's too high, honestly.", source="mic", length=2)
    app.hear("We also need to hire a designer before the summer.", voice="bob", length=3)
    eventually(lambda: "The budget" in app.read("Transcripts"), timeout=15)
    shot(app, tmp_path, "call-transcribing", "Transcripts")
    shot(app, tmp_path, "call-capsule", "Dictate capsule")
    app.click("Stop", "Transcripts")
    eventually(app.stopped)
    shot(app, tmp_path, "call-stopped", "Transcripts")


def test_the_refinement_picker(start, tmp_path, model):
    app = start(refinements=[refinement("Chat", "c"), refinement("Email", "e")])
    app.dictate("so for the release we need to fix the login bug", alt=True, wait=False)
    app.wait_window("Refine")
    shot(app, tmp_path, "hud-picker", "Refine")
    app.send("press", key="Escape", window_title="Refine")


def test_paused_for_being_quiet(start, tmp_path):
    app = start(refinements=[], env={"DICTATE_TEST_QUIET": "1"})
    app.ctrl_win_win()
    app.wait_window("Transcript paused")
    shot(app, tmp_path, "hud-paused", "Transcript paused")
