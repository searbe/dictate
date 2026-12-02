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

APP = ROOT / "target/release/dictate"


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


def stand_in(tmp_path, script):
    """A stand-in pw-record, first on the path; returns the environment to record in."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (bin_dir / "pw-record").write_text(script)
    (bin_dir / "pw-record").chmod(0o755)
    return {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}"}


def test_a_recorder_never_outlives_dictate_even_if_it_crashes(tmp_path):
    """pw-record is a program of its own: without this, a Dictate that crashed (or was killed) mid-recording
    would leave it recording the microphone, indefinitely. (A stand-in pw-record here: no microphone.)"""
    pid_file = tmp_path / "recorder.pid"
    env = stand_in(tmp_path, f"#!/bin/sh\necho $$ > {pid_file}\nexec sleep 60\n")
    dictate = subprocess.Popen([str(APP), "--record", str(tmp_path / "r.ogg"), "60"], env=env)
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


def test_what_is_recorded_while_dictate_is_too_busy_to_read_it_is_not_lost(tmp_path):
    """pw-record throws away what it can't write, and a transcript's times are counted in the samples that
    arrive: lose some and they're behind the clock for good. (A stand-in pw-record here, that writes 10 s of
    samples at once, as pw-record does without waiting, to a Dictate that reads none of it for the first second.)"""
    lost = tmp_path / "lost"
    env = stand_in(tmp_path, f"""#!{sys.executable}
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

    ran = subprocess.run([str(APP), "--record", str(tmp_path / "r.ogg"), "3", "busy"], capture_output=True,
                         text=True, timeout=30, env=env)

    assert (lost.read_text(), ran.stdout.split()[0]) == ("0", "320000"), ran.stderr


def test_a_recording_that_stops_arriving_for_a_while_keeps_to_the_clock(tmp_path):
    """Samples that never come (lost before they reach Dictate) are made up with silence, and Dictate is told how
    much: a time in the recording, counted in samples, stays that long after it began. (A stand-in pw-record:
    half a second of samples, nothing for 2.5 s, then half a second a tenth at a time.)"""
    env = stand_in(tmp_path, f"""#!{sys.executable}
import os, time
os.write(1, bytes(16000))
time.sleep(2.5)
for _ in range(5):
    os.write(1, bytes(3200))
    time.sleep(0.1)
time.sleep(60)
""")

    ran = subprocess.run([str(APP), "--record", str(tmp_path / "r.ogg"), "4"], capture_output=True, text=True,
                         timeout=30, env=env)

    import soundfile
    got, lost, times, gone = ran.stdout.split()
    heard, lost, saved = int(got) / 32000, float(lost), soundfile.info(str(tmp_path / "r.ogg")).duration
    assert 1.9 <= lost <= 2.6 and times == "1" and gone == "false", ran.stderr  # (short by up to a second)
    assert heard == pytest.approx(1.0 + lost, abs=0.01) and saved == pytest.approx(heard, abs=0.05)


def test_a_recording_says_so_if_the_recorder_stops_by_itself(tmp_path):
    env = stand_in(tmp_path, "#!/bin/sh\nsleep 0.3\n")

    ran = subprocess.run([str(APP), "--record", str(tmp_path / "r.ogg"), "1.5"], capture_output=True, text=True,
                         timeout=30, env=env)

    assert ran.stdout.split()[3] == "true", ran.stderr


@needs_session
def test_the_gtk_4_app_built_here_runs_here():
    """A GTK 4 program built in the build container shows a window on this machine's GTK 4, where it's told to."""
    ran = subprocess.run([str(APP), "--once"], capture_output=True, text=True, timeout=20)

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
    assert Path(exec_line[5:].strip('"')) == APP  # the program itself
    icon = next(line for line in entry.read_text().splitlines() if line.startswith("Icon="))[5:]
    assert icon == str(ROOT / "app/icon.png") and Path(icon).exists()  # Dictate's own icon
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
        result = subprocess.run([str(APP)], cwd=ROOT, capture_output=True, text=True, timeout=60,
                                env={**os.environ, "HOME": str(tmp_path), "DICTATE_DATA": str(tmp_path)})
    finally:
        holder.close()
    assert result.returncode == 1 and "Dictate is already running." in result.stderr
