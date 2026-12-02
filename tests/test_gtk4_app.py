"""The Rust app (app/, GTK 4), as it comes together: it starts, and its window opens on a page. The behaviour
tests still run against the Python app."""
import os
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
    # idle, its main thread rests (it once spent a whole processor redrawing the tray icon without end)
    assert busy < 1, f"its main thread used {busy:.1f} s of processor in 8 s, doing nothing"
    print(log)
