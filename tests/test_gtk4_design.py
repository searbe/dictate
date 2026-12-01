"""The design system in GTK 4 (app/src/design.rs), seen through `dictate --gallery`: one window with every
component in it, saved as a picture. Set DICTATE_GALLERY_DIR to keep the pictures (gallery-dark.png and
gallery-light.png) to look at."""
import os
import subprocess
from pathlib import Path

import cairo
import numpy as np
import pytest

from conftest import ROOT, needs_session

APP = ROOT / "target/release/dictate"
BACKGROUND = {"dark": (0x11, 0x12, 0x14), "light": (0xf6, 0xf6, 0xf7)}  # DESIGN.md's bg
ACCENT = {"dark": (0x7c, 0x8c, 0xff), "light": (0x5b, 0x6c, 0xff)}


def gallery(folder, scheme):
    """Run the gallery in a scheme: (what it printed, its picture as rows of (red, green, blue))."""
    out = Path(os.environ.get("DICTATE_GALLERY_DIR") or folder) / f"gallery-{scheme}.png"
    out.unlink(missing_ok=True)
    ran = subprocess.run([str(APP), "--gallery", str(out), *(["--light"] if scheme == "light" else [])],
                         capture_output=True, text=True, timeout=30)
    assert ran.returncode == 0 and str(out) in ran.stdout, ran.stderr
    assert "design:" not in ran.stderr, ran.stderr  # (GTK took every rule of the stylesheet)
    picture = cairo.ImageSurface.create_from_png(str(out))
    width, height = picture.get_width(), picture.get_height()
    rows = np.frombuffer(picture.get_data(), np.uint8).reshape(height, picture.get_stride())[:, :width * 4]
    return ran.stdout, rows.reshape(height, width, 4)[:, :, 2::-1]


@needs_session
@pytest.mark.parametrize("scheme", ["dark", "light"])
def test_the_gallery_shows_the_components_in_dark_and_in_light(tmp_path, scheme):
    _, picture = gallery(tmp_path, scheme)

    height, width, _ = picture.shape
    assert width >= 1000 and height >= 1000
    assert tuple(picture[height - 3, 3]) == BACKGROUND[scheme]  # the page, in the scheme's background
    drawn = (picture != BACKGROUND[scheme]).any(axis=2)
    assert 0.05 < drawn.mean() < 0.9  # not blank: text, cards and buttons on it
    assert (picture == ACCENT[scheme]).all(axis=2).sum() > 500  # the primary button, in the scheme's accent


@needs_session
def test_a_toast_goes_by_the_dot_without_taking_the_focus_and_a_hud_to_the_middle_of_the_screen(tmp_path):
    said, _ = gallery(tmp_path, "dark")

    # by a dot at (600, 40), 36 px, in the screen's left half: under it, reaching right; its window starts
    # 16 px (its shadow's room) left of and above the card
    assert "toast at Some((578, 64)), open true, the gallery kept the focus true" in said, said
    # 380 px wide (its card and the room for its shadow), centred on the 1280 px screen
    assert "hud at Some((450, " in said and "), 380 by " in said and said.rstrip().endswith("open true"), said
