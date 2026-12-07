"""The Rust app's capsule, looked at: pictures of it idle, while dictating, while the model works and while a
call is transcribed, kept in $DICTATE_SHOTS if that's set (else a temporary folder). Rust app only."""
import os
import time
from pathlib import Path

from conftest import needs_session

pytestmark = needs_session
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


def test_while_it_works_the_capsule_shows_what_it_is_at_and_where(start, tmp_path):
    """After its three dots: the step's icon (hourglass: the language model is loading; a broom: cleanup; the
    refinements' star: a refinement) and where the model runs (a graphics card, or a chip: the processor)."""
    from harness.client import eventually, refinement
    slow = {"FAKE_LLAMA_LOAD": "2", "FAKE_LLAMA_SLOW": "2"}
    app = start(refinements=[refinement("Notes", "n", apps="kate")], env=slow)
    app.focus("org.kde.kate", "notes.txt — Kate")
    step = lambda: app.send("icon")["step"]

    mark = app.dictate("the first thing", wait=False)
    eventually(lambda: step() == {"icon": "hourglass", "place": "gpu"}, timeout=5)
    shot(app, tmp_path, "loading")
    eventually(lambda: step() == {"icon": "tidy", "place": "gpu"}, timeout=6)
    shot(app, tmp_path, "tidying")
    eventually(lambda: step() == {"icon": "refinements", "place": "gpu"}, timeout=6)
    shot(app, tmp_path, "refining")
    app.result(mark, timeout=10)
    assert step() is None

    app.send("gpu", state="busy")  # (a game has it: the smaller model, on the processor)
    app.send("menu", path=["Quit"])
    app = start(refinements=[], env={"FAKE_LLAMA_SLOW": "3"})
    app.send("gpu", state="busy")
    mark = app.dictate("the second thing", wait=False)
    eventually(lambda: step() == {"icon": "tidy", "place": "cpu"}, timeout=8)
    shot(app, tmp_path, "tidying-on-the-processor")
    app.result(mark, timeout=10)
