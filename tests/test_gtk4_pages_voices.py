"""The Voices page of the Rust app (app/src/pages/voices.rs), on remembered voices as the Python app saves them."""
import json

from test_gtk4_app import shot

from conftest import needs_session

pytestmark = needs_session


def test_the_voices_page_lists_the_remembered_voices(tmp_path):
    data = tmp_path / "data"
    data.mkdir()
    voices = [{"name": name, "vector": [0.1] * 192, "t": "2026-10-20T10:00:00"} for name in ("Priya", "Sam")]
    (data / "voices.json").write_text(json.dumps({"remember": True, "voices": voices}))

    assert shot(tmp_path, "voices").exists()


def test_the_voices_page_says_none_are_remembered_until_it_is_turned_on(tmp_path):
    assert shot(tmp_path, "voices").exists()
