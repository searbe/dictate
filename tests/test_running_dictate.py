"""Starting, stopping and the things that outlive a session: run at startup, one copy only, the quit log."""
import os
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

import pytest

from conftest import ROOT, needs_session

VENV_PY = ROOT / ".venv/bin/python"


@needs_session
def test_quit_from_the_menu_exits_and_says_why_in_the_log(start):
    app = start(refinements=[])

    app.send("menu", path=["Quit"])

    assert app.proc.wait(10) == 0
    assert any(line.endswith("quitting: Quit chosen from the menu") for line in app.logs)
    assert any(line.endswith("exited") for line in app.logs)


@needs_session
def test_being_stopped_by_the_system_exits_cleanly_and_says_why(start):
    app = start(refinements=[])

    app.proc.send_signal(signal.SIGTERM)

    assert app.proc.wait(10) == 0
    assert any(line.endswith("quitting: got SIGTERM") for line in app.logs)


@needs_session
def test_quitting_mid_dictation_stops_the_microphone(start):
    app = start(refinements=[])
    app.send("keys", down=["ctrl", "meta"])
    app.wait_for("recording")

    app.proc.send_signal(signal.SIGTERM)

    assert app.proc.wait(10) == 0
    assert app.happened("recording_stopped")


@pytest.mark.skipif(not sys.platform.startswith("linux"), reason="Linux records with pw-record")
@pytest.mark.parametrize("kind", ["dictation", "transcript"])
def test_a_recorder_never_outlives_dictate_even_if_it_crashes(tmp_path, kind):
    """pw-record is a program of its own: without this, a Dictate that crashed (or was killed) mid-recording
    would leave it recording the microphone, indefinitely. (A stand-in pw-record here: no microphone.)"""
    bin_dir, pid_file = tmp_path / "bin", tmp_path / "recorder.pid"
    bin_dir.mkdir()
    (bin_dir / "pw-record").write_text(f"#!/bin/sh\necho $$ > {pid_file}\nexec sleep 60\n")
    (bin_dir / "pw-record").chmod(0o755)
    start = (f"osio.Recorder().start({str(tmp_path / 'r.wav')!r})" if kind == "dictation" else
             f"osio.Recorder().start({str(tmp_path / 'r.ogg')!r}, on_audio=lambda chunk: None)")
    code = f"import sys, time; sys.path.insert(0, {str(ROOT)!r}); from dictate import osio; {start}; time.sleep(60)"
    dictate = subprocess.Popen([str(VENV_PY), "-c", code],
                               env={**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}"})
    deadline = time.monotonic() + 10
    while not (pid_file.exists() and pid_file.read_text().strip()) and time.monotonic() < deadline:
        time.sleep(0.05)
    recorder = int(pid_file.read_text())

    dictate.kill()  # SIGKILL: no chance to tidy up
    dictate.wait()

    deadline = time.monotonic() + 5
    while _running(recorder) and time.monotonic() < deadline:
        time.sleep(0.05)
    assert not _running(recorder)


@pytest.mark.skipif(not sys.platform.startswith("linux"), reason="Linux records with pw-record")
def test_what_is_recorded_while_dictate_is_too_busy_to_read_it_is_not_lost(tmp_path):
    """pw-record throws away what it can't write, and a transcript's times are counted in the samples that
    arrive: lose some and they're behind the clock for good. (A stand-in pw-record here, that writes 10 s of
    samples at once, as pw-record does without waiting, to a Dictate that reads none of it for the first second.)"""
    bin_dir, lost = tmp_path / "bin", tmp_path / "lost"
    bin_dir.mkdir()
    (bin_dir / "pw-record").write_text(f"""#!{sys.executable}
import os, time
os.set_blocking(1, False)
lost = 0
for _ in range(320000 // 160):
    try:
        os.write(1, bytes(160))
    except BlockingIOError:
        lost += 160
open({str(lost)!r}, "w").write(str(lost))
time.sleep(60)
""")
    (bin_dir / "pw-record").chmod(0o755)
    code = f"""
import sys, time
sys.path.insert(0, {str(ROOT)!r})
from dictate import osio
got = []
def on_audio(chunk):
    if not got:
        time.sleep(1)
    got.append(len(chunk))
rec = osio.Recorder()
rec.start({str(tmp_path / 'r.ogg')!r}, on_audio=on_audio)
time.sleep(3)
rec.stop()
print(sum(got))
"""
    ran = subprocess.run([str(VENV_PY), "-c", code], capture_output=True, text=True, timeout=30,
                         env={**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}"})

    assert (lost.read_text(), ran.stdout.strip()) == ("0", "320000"), ran.stderr


@pytest.mark.skipif(not sys.platform.startswith("linux"), reason="Linux records with pw-record")
def test_a_recording_that_stops_arriving_for_a_while_keeps_to_the_clock(tmp_path):
    """Samples that never come (lost before they reach Dictate) are made up with silence, and Dictate is told how
    much: a time in the recording, counted in samples, stays that long after it began. (A stand-in pw-record:
    half a second of samples, nothing for 2.5 s, then half a second a tenth at a time.)"""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (bin_dir / "pw-record").write_text(f"""#!{sys.executable}
import os, time
os.write(1, bytes(16000))
time.sleep(2.5)
for _ in range(5):
    os.write(1, bytes(3200))
    time.sleep(0.1)
time.sleep(60)
""")
    (bin_dir / "pw-record").chmod(0o755)
    code = f"""
import sys, time
sys.path.insert(0, {str(ROOT)!r})
from dictate import osio
got, lost = [], []
rec = osio.Recorder()
rec.start({str(tmp_path / 'r.ogg')!r}, on_audio=lambda chunk: got.append(len(chunk)), on_lost=lost.append)
time.sleep(4)
rec.stop()
import soundfile
print(sum(got) / 32000, sum(lost), len(lost), soundfile.info({str(tmp_path / 'r.ogg')!r}).duration)
"""
    ran = subprocess.run([str(VENV_PY), "-c", code], capture_output=True, text=True, timeout=30,
                         env={**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}"})

    heard, lost, times, saved = map(float, ran.stdout.split())
    assert 1.9 <= lost <= 2.6 and times == 1, ran.stderr  # (short by what's still within osio.GAP of the clock)
    assert heard == pytest.approx(1.0 + lost, abs=0.01) and saved == pytest.approx(heard, abs=0.05)


@pytest.mark.skipif(not sys.platform.startswith("linux"), reason="Linux records with pw-record")
def test_a_recording_says_so_if_dictate_core_stops_by_itself(tmp_path):
    """dictate-core records a call: if it crashes, whoever was recording is told at once (and stopping the
    recording afterwards doesn't wait for something that's gone)."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (bin_dir / "pw-record").write_text("#!/bin/sh\nexec sleep 60\n")
    (bin_dir / "pw-record").chmod(0o755)
    code = f"""
import sys, time
sys.path.insert(0, {str(ROOT)!r})
from dictate import core, osio, stt
gone = []
live = stt.Live(pause=1.2, on_text=lambda *heard: None)
rec = osio.Recorder()
rec.start({str(tmp_path / 'r.ogg')!r}, live=live, on_gone=lambda: gone.append(time.monotonic()))
time.sleep(0.5)
killed = time.monotonic()
core.core.proc.kill()
time.sleep(1)
rec.stop()
live.finish()
print(len(gone), gone[0] - killed < 0.5)
"""
    ran = subprocess.run([str(VENV_PY), "-c", code], capture_output=True, text=True, timeout=30,
                         env={**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}"})

    assert ran.stdout.split() == ["1", "True"], ran.stderr


@needs_session
def test_the_gtk_4_app_built_here_runs_here():
    """app/ (Rust, GTK 4) is what Dictate's window, capsule and tray are moving to: so far, proof that a GTK 4
    program built in the build container shows a window on this machine's GTK 4, where it's told to."""
    ran = subprocess.run([str(ROOT / "target/release/dictate"), "--once"], capture_output=True, text=True, timeout=20)

    assert ran.returncode == 0 and ran.stdout.startswith("shown with GTK 4."), ran.stderr
    # GTK 4 can't put a window somewhere or say where it is: app/src/xwin.rs does, through X11 (the capsule
    # is put back where you left it, and its toasts beside it)
    assert "at Some((300, 200))" in ran.stdout and "moved to Some((420, 260))" in ran.stdout, ran.stdout
    assert "on top: Some(true)" in ran.stdout, ran.stdout  # above a window opened and brought forward after it


def _running(pid):
    try:
        return Path(f"/proc/{pid}/stat").read_text().split(")")[-1].split()[0] != "Z"
    except OSError:
        return False


@needs_session
def test_run_at_startup_adds_a_login_entry_that_starts_dictate_and_removes_it_again(start):
    app = start(refinements=[])
    entry = app.home / ".config/autostart/dictate.desktop"

    app.send("menu", path=["Run at startup"])

    exec_line = next(line for line in entry.read_text().splitlines() if line.startswith("Exec="))
    if os.environ.get("DICTATE_TEST_APP") == "rust":  # the program itself
        assert Path(exec_line[5:].strip('"')) == ROOT / "target/release/dictate"
    else:
        python, script = [Path(p) for p in exec_line[5:].strip('"').split('" "')]
        assert python.exists() and script == ROOT / "dictate.py"
    icon = next(line for line in entry.read_text().splitlines() if line.startswith("Icon="))[5:]
    assert icon == str(ROOT / "dictate/icon.png") and Path(icon).exists()  # Dictate's own icon
    assert {"label": "Run at startup", "ticked": True} in app.send("menu_items")["items"]

    app.send("menu", path=["Run at startup"])
    assert not entry.exists()


def test_a_second_copy_refuses_to_start(tmp_path):
    """Two copies would both hear the hotkey and paste everything twice."""
    holder = socket.socket()
    try:
        holder.bind(("127.0.0.1", 47613))  # stands in for the first copy (unless a real Dictate holds it already)
    except OSError:
        pass
    try:
        result = subprocess.run([sys.executable, "-c", "import dictate; dictate.bootstrap(); from dictate import app; "
                                 "app.only_instance()"], cwd=ROOT, capture_output=True, text=True, timeout=60,
                                env={**os.environ, "HOME": str(tmp_path), "DICTATE_DATA": str(tmp_path)})
    finally:
        holder.close()
    assert result.returncode == 1 and "Dictate is already running." in result.stderr


@pytest.mark.skipif(not VENV_PY.exists(), reason="no .venv: run the setup script")
def test_started_with_the_system_python_it_switches_to_its_own_environment(tmp_path):
    script = tmp_path / "launcher.py"  # like dictate.py: a script that bootstraps first
    script.write_text(f"import sys; sys.path.insert(0, {str(ROOT)!r})\n"
                      "import dictate; dictate.bootstrap(gui=False); print(sys.prefix)\n")
    system_python = "/usr/bin/python3" if Path("/usr/bin/python3").exists() else "python3"
    result = subprocess.run([system_python, str(script)], capture_output=True, text=True, timeout=60)
    assert Path(result.stdout.strip()) == ROOT / ".venv"
