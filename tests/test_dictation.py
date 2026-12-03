"""Holding the hotkey, speaking and releasing: what ends up pasted, on the clipboard and in history."""
import os
import time

from conftest import needs_session
from harness.client import eventually, refinement

pytestmark = needs_session


def test_speech_is_cleaned_up_copied_and_pasted(start, model):
    model.rules({"prompt": "CLEANUP", "text": "um so the meeting", "reply": "So, the meeting is at three."})
    app = start(refinements=[])
    app.focus("org.kde.kate", "notes.txt — Kate")

    pasted = app.dictate("um so the meeting is at uh three")

    assert pasted == {"type": "pasted", "terminal": False, "text": "So, the meeting is at three."}
    assert app.send("clipboard")["text"] == "So, the meeting is at three."


def test_terminals_get_the_terminal_paste_shortcut(start):
    app = start(refinements=[])
    app.focus("org.kde.konsole", "~ : bash — Konsole")

    assert app.dictate("list the files")["terminal"] is True


def test_each_dictation_is_kept_in_history_with_what_was_done_to_it(start, model):
    model.rules({"prompt": "CLEANUP", "reply": "Hello there."}, {"prompt": "REFINEMENT:Chat", "reply": "hello there!"})
    app = start(refinements=[refinement("Chat", "c", apps="slack")])
    app.focus("Slack", "general - Acme - Slack")

    app.dictate("uh hello there")

    [entry] = app.dictations()
    assert entry["text"] == "hello there!" and entry["raw"] == "uh hello there"
    assert entry["cleaned"] == "Hello there."  # each step: heard, cleaned up, refined
    assert entry["refinement"] == "Chat" and entry["cleanup"] is True
    assert entry["app"] == "Slack" and entry["title"] == "general - Acme - Slack"
    assert (app.data / "audio" / entry["audio"]).exists()  # the recording is kept for playback


def test_saying_nothing_pastes_nothing_and_leaves_no_trace(start):
    app = start(refinements=[])

    assert app.dictate(None) is None
    assert app.dictations() == []
    assert list((app.data / "audio").glob("*.wav")) == []


def test_with_refinement_off_the_raw_transcript_is_pasted_without_asking_the_model(start, model):
    model.rules({"prompt": "CLEANUP", "reply": "Should not be used."})
    app = start(refinements=[], settings={"refine": False})

    assert app.dictate("um raw words")["text"] == "um raw words"
    assert model.requests() == []
    assert app.dictations()[0]["cleanup"] is False


def test_turning_refinement_off_from_the_menu_takes_effect_and_is_remembered(start, model):
    model.rules({"prompt": "CLEANUP", "reply": "Cleaned."})
    app = start(refinements=[])
    app.send("menu", path=["Refine text"])
    assert app.dictate("um words")["text"] == "um words"
    app.stop()

    again = start(refinements=[])
    assert {"label": "Refine text", "ticked": False} in again.send("menu_items")["items"]
    assert again.dictate("um words")["text"] == "um words"


def test_recordings_are_not_kept_when_set_to_dont_keep(start):
    app = start(refinements=[], settings={"keep_audio_hours": 0})

    app.dictate("hello")

    assert "audio" not in app.dictations()[0]
    assert list((app.data / "audio").glob("*.wav")) == []


def test_old_recordings_are_deleted_when_dictate_starts(start, tmp_path):
    audio = tmp_path / "data/audio"
    audio.mkdir(parents=True)
    old, new = audio / "old.wav", audio / "new.wav"
    old.write_bytes(b"RIFF"), new.write_bytes(b"RIFF")
    two_hours_ago = time.time() - 2 * 3600
    os.utime(old, (two_hours_ago, two_hours_ago))

    start(refinements=[], settings={"keep_audio_hours": 1})

    assert not old.exists() and new.exists()


def test_holding_the_keys_down_records_once(start):
    """Keyboards repeat a held key; that mustn't restart the recording."""
    app = start(refinements=[])
    mark = app.mark()
    app.send("say", text="one long thought")
    app.send("keys", down=["ctrl", "meta"])
    app.send("keys", down=["meta", "ctrl", "meta"])  # auto-repeat
    app.send("keys", up=["meta", "ctrl"])

    assert app.result(mark)["text"] == "one long thought"
    assert sum(ev["type"] == "recording" for ev in app.events[mark:]) == 1


def test_the_keys_can_be_pressed_in_either_order(start):
    app = start(refinements=[])
    mark = app.mark()
    app.send("say", text="win first")
    app.send("keys", down=["meta"])
    app.send("keys", down=["ctrl"])
    app.send("keys", up=["ctrl", "meta"])

    assert app.result(mark)["text"] == "win first"


def test_win_alone_or_ctrl_alone_does_nothing(start):
    app = start(refinements=[])
    mark = app.mark()

    for key in ("meta", "ctrl"):
        app.send("keys", down=[key])
        app.send("keys", up=[key])

    assert not app.happened("recording", after=mark)


def test_another_key_with_ctrl_win_ends_it_unpasted_but_keeps_and_copies_what_was_said(start):
    """e.g. Ctrl+Win+→ switches desktop, or a key touched by accident: nothing's pasted, but nothing said is lost."""
    app = start(refinements=[], settings={"refine": False})
    mark = app.mark()
    app.send("say", text="and then we talked about the budget")
    app.send("keys", down=["ctrl", "meta"])
    app.wait_for("recording", after=mark)

    app.send("keys", down=["right"], up=["right"])

    eventually(lambda: app.send("toast")["open"])  # (ended at once, without waiting for Ctrl+Win to be let go)
    assert app.send("toast")["title"] == "Copied, not pasted"
    app.send("keys", up=["meta", "ctrl"])
    time.sleep(0.8)
    assert not app.happened("pasted", after=mark) and not app.happened("typed", after=mark)
    assert app.send("clipboard")["text"] == "and then we talked about the budget"
    assert app.dictations()[0]["text"] == "and then we talked about the budget"


def test_another_apps_shortcut_with_nothing_said_leaves_no_trace(start):
    app = start(refinements=[])
    mark = app.mark()
    app.send("say", text=None)
    app.send("keys", down=["ctrl", "meta"])
    app.wait_for("recording", after=mark)

    app.send("keys", down=["right"], up=["right"])
    app.send("keys", up=["meta", "ctrl"])

    app.wait_for("icon", after=mark, state="idle")
    time.sleep(0.8)
    assert not app.send("toast")["open"] and not app.happened("pasted", after=mark)
    assert app.dictations() == []
    assert list((app.data / "audio").glob("*.wav")) == []


def test_shift_touched_while_dictating_ends_it_like_any_other_key_keeping_what_was_said(start):
    """Shift with Ctrl+Win may be another app's shortcut, so it isn't pasted; touched by accident, nothing's lost."""
    app = start(refinements=[], settings={"refine": False})
    mark = app.mark()
    app.send("say", text="an accidental shift")
    app.send("keys", down=["ctrl", "meta"])
    app.wait_for("recording", after=mark)

    app.send("keys", down=["shift"], up=["shift"])
    app.send("keys", up=["meta", "ctrl"])

    eventually(lambda: app.send("toast")["open"])
    time.sleep(0.8)
    assert not app.happened("pasted", after=mark)
    assert app.send("clipboard")["text"] == "an accidental shift"
    assert app.dictations()[0]["text"] == "an accidental shift"


def test_after_another_apps_shortcut_win_again_is_an_ordinary_dictation(start):
    """Ctrl+Win+→, lift Win, Win again (Ctrl held): not the gesture that starts transcribing."""
    app = start(refinements=[])
    app.send("keys", down=["ctrl", "meta", "right"], up=["right", "meta"])
    mark = app.mark()
    app.send("say", text="just a note")

    app.send("keys", down=["meta"])
    app.send("keys", up=["meta", "ctrl"])

    assert app.result(mark)["text"] == "just a note"
    assert "Transcripts" not in app.send("windows")["titles"]


def hands_free(app, speech):
    """Ctrl+Win+Space, say speech, let go: still dictating. Returns the mark it started at."""
    mark = app.mark()
    app.send("say", text=speech)
    app.send("keys", down=["ctrl", "meta"])
    app.wait_for("recording", after=mark)
    app.send("keys", down=["space"], up=["space"])
    app.send("keys", up=["meta", "ctrl"])
    return mark


def ctrl_win_space(app):
    app.send("keys", down=["ctrl", "meta", "space"])
    app.send("keys", up=["space", "meta", "ctrl"])


def test_ctrl_win_space_dictates_hands_free_until_ctrl_win_space_again(start):
    app = start(refinements=[], settings={"refine": False})
    mark = hands_free(app, "no hands needed")

    time.sleep(0.8)
    assert not app.happened("icon", after=mark + 1, state="idle")  # let go of Ctrl+Win: still dictating
    ctrl_win_space(app)

    assert app.result(mark)["text"] == "no hands needed"


def test_hands_free_ctrl_win_alone_or_another_apps_shortcut_does_not_end_it(start):
    app = start(refinements=[], settings={"refine": False})
    mark = hands_free(app, "still going")

    app.send("keys", down=["ctrl", "meta"], up=["meta", "ctrl"])
    app.send("keys", down=["ctrl", "meta", "right"], up=["right", "meta", "ctrl"])  # e.g. switching desktops
    time.sleep(0.8)
    assert not app.happened("icon", after=mark + 1, state="idle")
    ctrl_win_space(app)

    assert app.result(mark)["text"] == "still going"


def test_hands_free_alt_and_a_letter_choose_its_refinement_as_usual(start, model):
    model.rules({"prompt": "CLEANUP", "reply": "Hi all."}, {"prompt": "REFINEMENT:Chat", "reply": "hi all!"})
    app = start(refinements=[refinement("Chat", "c")])
    mark = hands_free(app, "hi all")

    app.send("keys", down=["ctrl", "meta", "space", "alt", "c"])
    app.send("keys", up=["c", "alt", "space", "meta", "ctrl"])

    assert app.result(mark)["text"] == "hi all!"


def test_two_dictations_waiting_for_the_model_are_both_pasted_in_turn(start):
    """The first after starting, with the model read from a cold disk: slow, so you dictate again meanwhile.
    Both finish together; each paste reads the clipboard as it is when its keys arrive, so the second was pasted
    twice and the first lost."""
    app = start(refinements=[], env={"FAKE_LLAMA_LOAD": "4"})
    app.focus("org.kde.kate", "notes.txt — Kate")

    app.dictate("the first thing", wait=False)
    time.sleep(1.5)  # nothing pasted yet: the model's still loading
    app.dictate("the second thing", wait=False)

    pasted = lambda: [ev["text"] for ev in app.events if ev["type"] == "pasted"]
    eventually(lambda: len(pasted()) == 2, timeout=15)
    assert pasted() == ["the first thing", "the second thing"]
    assert [d["text"] for d in app.dictations()] == ["the first thing", "the second thing"]


def test_hovering_over_the_capsule_while_it_works_says_what_it_is_doing(start):
    """The capsule's three dots look the same whatever it's doing: its tooltip (and the tray's) says which."""
    slow = {"FAKE_LLAMA_LOAD": "2", "FAKE_LLAMA_SLOW": "2"}  # (to load, and to answer)
    app = start(refinements=[refinement("Notes", "n", apps="kate")], env=slow)
    app.focus("org.kde.kate", "notes.txt — Kate")
    said = lambda: app.send("icon")["tooltip"] or ""

    mark = app.dictate("the first thing", wait=False)

    eventually(lambda: said().startswith("Transcribed. Waiting for the language model to load on the"), timeout=5)
    assert app.send("icon")["status"] == said()  # (the tray's says the same)
    eventually(lambda: said().startswith("Transcribed. Tidying it up on the"), timeout=6)
    eventually(lambda: said().startswith("Applying the “Notes” refinement on the"), timeout=6)
    assert said().endswith(" s")  # (and for how long)
    app.result(mark, timeout=10)
    assert said() == ""  # done: nothing to say


def test_dictate_has_a_bigger_share_of_the_processor_only_while_it_turns_a_dictation_into_text(start):
    """(So a busy app in front, a virtual machine say, doesn't make it crawl; and it doesn't stand up to a game
    the rest of the time.)"""
    app = start(refinements=[], env={"FAKE_LLAMA_SLOW": "1"})
    asked = lambda: app.send("priority")["asked"]

    mark = app.dictate("the first thing", wait=False)
    eventually(lambda: asked() == [True])  # while it's tidied up
    app.result(mark)
    assert asked() == [True, False]  # and normal again after

    app.dictate("the second thing")
    assert asked() == [True, False, True, False]
