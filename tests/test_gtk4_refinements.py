"""The Refinements page of the Rust app (app/src/pages/refinements.rs): a picture of it, on a data folder with
refinements in it, to look at beside docs/refinements.png. What it does is in tests/test_refinements_page.py."""
import json
import os
import subprocess
from pathlib import Path

from conftest import ROOT, needs_session

pytestmark = needs_session
APP = ROOT / "target/release/dictate"
REFINEMENTS = [
    {"name": "Slack", "key": "s", "apps": "slack", "prompt": "Rewrite it as a short, friendly chat message."},
    {"name": "Email", "key": "e", "apps": "gmail, outlook, thunderbird", "prompt": "Rewrite it as an email.",
     "default": True},
    {"name": "AI agent", "key": "a", "apps": "claude, chatgpt", "prompt": "Rewrite it as a prompt for an AI agent."},
]


def test_the_refinements_page_lists_the_prompts_and_the_refinements(tmp_path):
    data = tmp_path / "data"
    data.mkdir()
    (data / "refinements.json").write_text(json.dumps(
        {"cleanup": "Make the minimal edits needed to turn dictated speech into clean text.",
         "refinements": REFINEMENTS, "remote_default": "Slack"}))
    (data / "vocab.txt").write_text("Synergy\nDeskflow\n")
    out = tmp_path / "refinements.png"
    env = {**os.environ, "DICTATE_DATA": str(data), "HOME": str(tmp_path), "DICTATE_ROOT": str(ROOT),
           "GTK_IM_MODULE": "gtk-im-context-simple"}  # (SteamOS has one that starts Steam for its keyboard)

    ran = subprocess.run([str(APP), "--shot", "refinements", str(out)], capture_output=True, text=True, timeout=30,
                         env=env)

    assert ran.returncode == 0 and out.exists() and out.stat().st_size > 2000, ran.stderr[-2000:]
    saved = json.loads((data / "refinements.json").read_text())  # (looking at the page changes nothing)
    assert [s["name"] for s in saved["refinements"]] == ["Slack", "Email", "AI agent"]
    if os.environ.get("DICTATE_SHOTS"):  # keep the picture there, to look at
        os.makedirs(os.environ["DICTATE_SHOTS"], exist_ok=True)
        (Path(os.environ["DICTATE_SHOTS"]) / out.name).write_bytes(out.read_bytes())
