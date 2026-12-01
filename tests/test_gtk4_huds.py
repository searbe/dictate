"""The Rust app's HUDs (app/src/huds.rs), each shown with sample content by `dictate --shot hud:<name>` and saved
as a picture. Set DICTATE_HUDS_DIR to keep the pictures to look at."""
import json
import os
import subprocess
from pathlib import Path

import cairo
import numpy as np
import pytest

from conftest import ROOT, needs_session
from harness.client import refinement

pytestmark = needs_session
APP = ROOT / "target/release/dictate"
REFINEMENTS = [refinement("Slack", "s"), refinement("WhatsApp", "w"), refinement("Email", "e"),
               refinement("AI agent", "a")]
ACCENT = (0x7c, 0x8c, 0xff)  # DESIGN.md's accent, in the dark scheme: the primary button
# each HUD, and its window's width (its card, and 16 px each side of it for the card's shadow)
HUDS = {"picker": 420, "paused": 400, "asked": 400, "waiting": 400, "still": 400, "confirm": 360, "message": 360,
        "save": 360, "name": 360}


def shot(tmp_path, name):
    """A picture of the HUD called name, as rows of (red, green, blue, alpha)."""
    out = Path(os.environ.get("DICTATE_HUDS_DIR") or tmp_path) / f"hud-{name}.png"
    out.unlink(missing_ok=True)
    data = tmp_path / "data"
    data.mkdir()
    (data / "refinements.json").write_text(json.dumps({"cleanup": "CLEANUP", "refinements": REFINEMENTS}))
    # GTK_IM_MODULE: on SteamOS a focused input otherwise asks Steam for its keyboard, which starts Steam (here,
    # setting it up in the temporary home, and keeping this test's pipes open after the app has quit)
    env = {**os.environ, "DICTATE_DATA": str(data), "HOME": str(tmp_path), "DICTATE_ROOT": str(ROOT),
           "GTK_IM_MODULE": "gtk-im-context-simple"}
    ran = subprocess.run([str(APP), "--shot", f"hud:{name}", str(out)], capture_output=True, text=True, timeout=30,
                         env=env)
    assert ran.returncode == 0 and str(out) in ran.stdout, ran.stderr[-2000:]
    assert "design:" not in ran.stderr, ran.stderr  # (GTK took every rule of the stylesheet)
    picture = cairo.ImageSurface.create_from_png(str(out))
    width, height = picture.get_width(), picture.get_height()
    rows = np.frombuffer(picture.get_data(), np.uint8).reshape(height, picture.get_stride())[:, :width * 4]
    return rows.reshape(height, width, 4)[:, :, [2, 1, 0, 3]]


@pytest.mark.parametrize("name", HUDS)
def test_each_hud_is_a_card_of_its_width_with_its_primary_button(tmp_path, name):
    picture = shot(tmp_path, name)

    height, width, _ = picture.shape
    # (the picker's as wide as a line of what was said, when that's wider)
    assert (HUDS[name] <= width < 480 if name == "picker" else width == HUDS[name]) and height > 100
    assert picture[2, 2, 3] == 0  # see-through around the card
    assert picture[height // 2, width // 2, 3] > 200  # and the card itself nearly solid
    accent = (picture[:, :, :3] == ACCENT).all(axis=2).sum()
    assert (accent < 200) if name == "confirm" else (accent > 500)  # (what can't be undone is never the primary)
