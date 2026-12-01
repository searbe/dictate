"""The window asking which transcripts to give Claude Code, in the Rust app (app/src/share_window.rs): a picture
of it on a sample request ("the demo budget", 19 to 23 October 2026), with saved transcripts to choose from. What
it does is in tests/test_sharing_with_claude.py."""
import json
import os
import subprocess
from pathlib import Path

from conftest import ROOT, needs_session

pytestmark = needs_session
APP = ROOT / "target/release/dictate"
BUDGET = """# Transcript, Monday 19 October 2026, 10:00

Lasted 27 min, until 10:27.

## Summary

### Overview
They went through the demo budget.

## Topics

- **Demo budget** (Speaker 1, Me): Budget first.

## Transcript

**10:00:05 Speaker 1:** Shall we go through the demo budget?

**10:00:09 Me:** Yes, the budget first.
"""
WEATHER = """# Transcript, Tuesday 20 October 2026, 16:30

Lasted 5 min, until 16:35.

**16:30:02 Speaker 1:** Lovely weather today.
"""


def test_the_share_window_lists_the_transcripts_to_choose_from(tmp_path):
    folder = tmp_path / "data" / "transcripts"
    folder.mkdir(parents=True)
    (folder / "2026-10-19 10.00.00.md").write_text(BUDGET)
    (folder / "2026-10-19 10.00.00 summary.json").write_text(json.dumps(
        {"text": "## Overview\nThey went through the demo budget.", "final": True}))
    (folder / "2026-10-19 10.00.00 topics.json").write_text(json.dumps(
        {"topics": [{"title": "Demo budget", "points": ["Budget first."]}], "of": [[0, 0], [1, 0]]}))
    (folder / "2026-10-20 16.30.00.md").write_text(WEATHER)
    for day in range(1, 9):  # (enough to scroll)
        (folder / f"2026-09-{day:02d} 09.00.00.md").write_text(
            f"# Transcript\n\n**09:00:00 Speaker 1:** Notes for day {day}.\n")
    out = tmp_path / "share.png"
    env = {**os.environ, "DICTATE_DATA": str(tmp_path / "data"), "HOME": str(tmp_path), "DICTATE_ROOT": str(ROOT),
           "GTK_IM_MODULE": "gtk-im-context-simple"}  # (SteamOS has one that starts Steam for its keyboard)

    ran = subprocess.run([str(APP), "--shot", "share", str(out)], capture_output=True, text=True, timeout=30, env=env)

    assert ran.returncode == 0 and out.exists() and out.stat().st_size > 2000, ran.stderr[-2000:]
    if os.environ.get("DICTATE_SHOTS"):  # keep the picture there, to look at
        os.makedirs(os.environ["DICTATE_SHOTS"], exist_ok=True)
        (Path(os.environ["DICTATE_SHOTS"]) / out.name).write_bytes(out.read_bytes())
