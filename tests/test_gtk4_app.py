"""The Rust app (app/, GTK 4), as it comes together: it starts, and its window opens on a page. The behaviour
tests still run against the Python app."""
import os
import shutil
import signal
import subprocess
import time
from pathlib import Path

import pytest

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


@pytest.mark.skipif(not os.environ.get("DICTATE_TEST_REAL_START"), reason="listens to the real keyboards")
def test_it_starts_for_real_and_stops_cleanly(tmp_path):
    """Nothing stood in for: the real hotkey listener (it only listens), the real speech model loading, the tray,
    the focused-window script. Started beside the Dictate in use (on another lock port, with its own data), left
    alone for a few seconds, and told to stop."""
    env = {**os.environ, "DICTATE_DATA": str(tmp_path / "data"), "HOME": str(tmp_path), "DICTATE_ROOT": str(ROOT),
           "DICTATE_LOCK_PORT": "47699"}
    app = subprocess.Popen([str(APP)], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=env)
    time.sleep(8)
    main_thread = Path(f"/proc/{app.pid}/task/{app.pid}/stat").read_text().rsplit(")", 1)[1].split()
    busy = (int(main_thread[11]) + int(main_thread[12])) / os.sysconf("SC_CLK_TCK")  # seconds of processor used
    app.send_signal(signal.SIGTERM)
    log = app.communicate(timeout=30)[0]

    assert app.returncode == 0, log
    assert "app: started" in log and "app: quitting: got SIGTERM" in log and "app: exited" in log, log
    assert "panicked" not in log, log
    # (made at the start: the first paste came before the desktop had taken up a keyboard made for it)
    assert "paste: the virtual keyboard is ready" in log, log
    # idle, its main thread rests (it once spent a whole processor redrawing the tray icon without end)
    assert busy < 1, f"its main thread used {busy:.1f} s of processor in 8 s, doing nothing"
    print(log)


@pytest.mark.skipif(not shutil.which("xdotool"), reason="needs xdotool, to drag with the pointer")
def test_dragging_the_windows_edge_resizes_it_all_the_way(start):
    """(With the pointer, a step at a time. And the window asks the window manager not to wait for it between
    steps: on a real KWin desktop, waiting, it went a few steps and froze.)"""
    def pointer(*args):
        subprocess.run(["xdotool", *map(str, args)], check=True, timeout=10)
        time.sleep(0.05)

    app = start(refinements=[])
    app.send("menu", path=["Settings…"])
    app.wait_window("Settings")
    time.sleep(0.5)
    at = app.send("cursor", window_title="Settings")
    found = subprocess.run(["xdotool", "search", "--name", "^Settings$"], capture_output=True, text=True)
    window = found.stdout.split()[0]
    protocols = subprocess.run(["xprop", "-id", window, "WM_PROTOCOLS"], capture_output=True, text=True).stdout
    across, down = at["edge"][0] + 3, at["edge"][1]

    pointer("mousemove", across - 40, down)
    pointer("mousemove", across, down)
    pointer("mousedown", 1)
    widths = []
    for step in range(1, 21):
        pointer("mousemove", across - 10 * step, down)
        widths.append(app.send("cursor", window_title="Settings")["width"])
    pointer("mouseup", 1)
    time.sleep(1)  # (once it's settled, the window lets go of the pointer for a moment and takes it again)
    pointer("mousemove", across - 200 - 40, down)
    pointer("mousemove", across - 200, down)
    pointer("mousedown", 1)
    pointer("mousemove", across - 250, down)
    pointer("mouseup", 1)
    again = app.send("cursor", window_title="Settings")["width"]

    assert widths == [at["width"] - 10 * step for step in range(1, 21)]
    assert again == at["width"] - 250  # (and by its edge again afterwards)
    assert "WM_DELETE_WINDOW" in protocols and "_NET_WM_SYNC_REQUEST" not in protocols
