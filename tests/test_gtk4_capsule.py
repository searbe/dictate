"""The Rust app's capsule, looked at: pictures of it idle, while dictating, while the model works and while a
call is transcribed, kept in $DICTATE_SHOTS if that's set (else a temporary folder). Rust app only."""
import os
import time
from pathlib import Path

import pytest

from conftest import needs_session

pytestmark = [needs_session, pytest.mark.skipif(os.environ.get("DICTATE_TEST_APP") != "rust", reason="the Rust app's")]
CAPSULE = "Dictate capsule"


def shot(app, folder, name):
    time.sleep(0.6)  # (its shape has finished changing)
    path = Path(os.environ.get("DICTATE_SHOTS") or folder) / f"capsule-{name}.png"
    app.send("screenshot", path=str(path), window_title=CAPSULE)
    assert path.stat().st_size > 300
    return path


def test_the_capsule_in_each_state(start, tmp_path, model):
    model.rules({"op": "upper"})
    app = start(refinements=[])
    shot(app, tmp_path, "idle")

    app.send("say", text="hello there")
    app.send("keys", down=["ctrl", "meta"])
    app.wait_for("recording")
    shot(app, tmp_path, "dictating")
    app.send("keys", up=["meta", "ctrl"])
    app.wait_for("icon", state="idle", timeout=20)

    app.ctrl_win_win()
    app.wait_for("recording", speakers=True)
    app.hear("Shall we look at the budget?")
    shot(app, tmp_path, "transcribing")
