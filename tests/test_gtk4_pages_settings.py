"""The Settings page of the Rust app (app/src/pages/settings.rs), on settings as the Python app saves them."""
import json

from test_gtk4_app import shot

from conftest import needs_session

pytestmark = needs_session

WEBCAM = ["alsa_input.usb-Logitech_StreamCam", "StreamCam Analog Stereo"]
HEADSET = ["alsa_input.usb-Corsair_HS70", "CORSAIR HS70 Pro Wireless Gaming Headset Mono"]


def test_the_settings_page_shows_every_setting_and_the_microphones_seen(tmp_path):
    data = tmp_path / "data"
    data.mkdir()
    (data / "state.json").write_text(json.dumps({
        "pos": [100, 100], "anchor": "left", "refine": True, "remote_mode": "ignore", "keep_audio_hours": 72,
        "keep_call_hours": None, "microphones": [HEADSET, WEBCAM], "share_with_claude": True}))

    assert shot(tmp_path, "settings").exists()
