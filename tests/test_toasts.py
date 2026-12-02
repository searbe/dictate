"""Toasts: a moment's notice from the capsule (e.g. a dictation copied, not pasted), in a small card beside it with a
pointer at it, that doesn't take focus and goes by itself; a desktop notification if the capsule isn't on screen.
Desktop notifications: without buttons they go by themselves; with buttons they stay; each is forgotten once
closed."""

from conftest import needs_session
from harness.client import eventually

pytestmark = needs_session


def copied_not_pasted(app, speech="a thought cut short"):
    """Dictate, then press another key with Ctrl+Win: a toast says it was copied, not pasted."""
    mark = app.mark()
    app.send("say", text=speech)
    app.send("keys", down=["ctrl", "meta"])
    app.wait_for("recording", after=mark)
    app.send("keys", down=["right"], up=["right"])
    app.send("keys", up=["meta", "ctrl"])
    return mark


def test_a_toast_points_at_the_capsule_without_taking_focus(start):
    app = start(refinements=[], settings={"refine": False})

    copied_not_pasted(app)

    eventually(lambda: app.send("toast")["open"])
    toast = app.send("toast")
    (x, y, w, h), (tx, ty) = toast["dot"], toast["tip"]
    assert x <= tx <= x + w  # the pointer's over (or under) the dot
    assert 0 < (ty - (y + h) if toast["side"] == "top" else y - ty) <= 8  # and just off it
    assert not toast["focus"]
    assert "Another key was pressed with Ctrl+Win" in " ".join(app.read("Copied, not pasted"))


def test_a_toast_goes_by_itself(start):
    app = start(refinements=[], settings={"refine": False}, env={"DICTATE_TEST_TOAST": "1"})
    copied_not_pasted(app)
    eventually(lambda: app.send("toast")["open"])

    eventually(lambda: not app.send("toast")["open"], timeout=4)
    assert "Copied, not pasted" not in app.send("windows")["titles"]


def test_without_the_capsule_on_screen_it_is_a_desktop_notification(start):
    app = start(refinements=[], settings={"refine": False})
    app.send("hide_icon")

    mark = copied_not_pasted(app)

    note = app.wait_for("notified", after=mark)
    assert note["title"] == "Copied, not pasted" and note["actions"] == []
    assert not app.send("toast")["open"]
