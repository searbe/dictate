"""The Rust app (app/, GTK 4), as it comes together: it starts, and its window opens on a page. The behaviour
tests still run against the Python app."""
import os
import subprocess

from conftest import ROOT, needs_session

pytestmark = needs_session
APP = ROOT / "target/release/dictate"


def shot(tmp_path, page):
    """A picture of the Dictate window on page, with an empty data folder."""
    out = tmp_path / f"{page}.png"
    env = {**os.environ, "DICTATE_DATA": str(tmp_path / "data"), "HOME": str(tmp_path), "DICTATE_ROOT": str(ROOT)}
    ran = subprocess.run([str(APP), "--shot", page, str(out)], capture_output=True, text=True, timeout=30, env=env)
    assert ran.returncode == 0 and out.exists() and out.stat().st_size > 2000, ran.stderr[-2000:]
    return out


def test_the_app_starts_and_its_window_opens(tmp_path):
    shot(tmp_path, "dictations")
