"""The Dictations page of the Rust app (app/src/pages/dictations.rs), on a data folder as the Python app leaves
it: dictations over two days, some with their recordings."""
import json
import wave
from datetime import datetime

from test_gtk4_app import shot

from conftest import needs_session

pytestmark = needs_session

SAMPLE = [  # (time, text, what was heard, app, refinement, has a recording): oldest first
    ("09:12:04", "Morning! Can you send me the slides before the 10 o'clock?",
     "um morning can you can you send me the slides before the uh ten o'clock", "Slack", "Slack", True),
    ("11:40:31", "For the release, we need to:\n- fix the login bug\n- write the release notes\n- tell marketing",
     "so for the release we need to uh fix the login bug write the release notes and then tell marketing",
     "Slack", "Slack", True),
    ("14:05:12", "Run the tests with `pytest -k login` and tell me what fails.",
     "run the tests with pytest dash k login and tell me what fails", "other computer", "AI agent", True),
    ("15:22:47", "running about ten minutes late sorry", None, "firefox", None, False),
    ("15:48:10", "I think we should move the Tuesday stand-up to 10:30 because half the team is in a different "
                 "time zone.",
     "so I think we should like move the the stand up to ten thirty because uh half the team is in the other time zone "
     "sorry Tuesday's stand up not every day", "Slack", "Slack", True),
]
CLEANED = {"15:48:10": "So I think we should move the Tuesday stand up to ten thirty because half the team is in the "
                       "other time zone."}


def dictated(data):
    """Fill data with SAMPLE: the morning's on 20 Oct 2026, the afternoon's today."""
    (data / "audio").mkdir(parents=True)
    today, lines = datetime.now().strftime("%Y-%m-%d"), []
    for when, text, raw, app, refinement, has_audio in SAMPLE:
        entry = {"t": f"{today if when > '12' else '2026-10-20'}T{when}", "text": text, "app": app,
                 "cleanup": raw is not None}
        if raw:
            entry["raw"] = raw
        if refinement:
            entry["refinement"] = refinement
        if when in CLEANED:
            entry["cleaned"] = CLEANED[when]
        if has_audio:
            entry["audio"] = f"{when}.wav"
            with wave.open(str(data / "audio" / entry["audio"]), "wb") as w:  # a silent placeholder recording
                w.setnchannels(1), w.setsampwidth(2), w.setframerate(16000), w.writeframes(bytes(3200))
        lines.append(json.dumps(entry))
    (data / "dictations.jsonl").write_text("\n".join(lines) + "\n")


def test_the_dictations_page_lists_two_days_of_dictations(tmp_path):
    dictated(tmp_path / "data")

    assert shot(tmp_path, "dictations").exists()


def test_the_dictations_page_says_how_to_start_when_nothing_is_dictated(tmp_path):
    assert shot(tmp_path, "dictations").exists()
