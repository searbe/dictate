# Porting Dictate to Rust

Working notes for whoever is porting a piece. Delete this file when the Python is gone.

## Where it stands

The Rust app is whole: `target/release/dictate` is Dictate, in one program, with GTK 4. The Python app is
still in the tree, untouched by the Rust one, as the specification and to fall back on.

- **Run the Rust app:** `./cargo.sh build --release`, quit the Python Dictate, then
  `DICTATE_DATA=<your data folder> target/release/dictate`. It refuses to start while another Dictate runs.
- **The same behaviour tests describe both.** `python scripts/test.py` runs them against the Python app;
  `DICTATE_TEST_APP=rust python scripts/test.py` against the Rust one (it stands in for the hardware itself:
  `app/src/harness/`).
- **Pictures of the Rust app:** `docs/design/rust/`, retaken by
  `DICTATE_SHOTS=docs/design/rust DICTATE_TEST_APP=rust python scripts/test.py tests/test_gtk4_tour.py tests/test_gtk4_capsule.py`.
- **Never yet run for real:** the tests stand in for the microphone, the speakers, the keyboard (the hotkey's
  devices and the virtual keyboard that pastes), `pw-play` and desktop notifications. Those five are only
  unit-tested with stand-ins, and a real call has not been transcribed by it.
- **Still to do once it has been tried:** make `setup.sh` and the desktop entry start the Rust program, move
  `dictate/icon.png` out of the Python package, delete `dictate/`, `dictate.py`, `tests/harness/app.py` and the
  Python-only tests, and rewrite `README.md` and `docs/TECHNICAL.md` for it.

## Where things go

- `core/` - the engine, a library (`dictate_core`) with no GTK in it. One file per subject in `core/src/`,
  declared in `core/src/lib.rs`. Also builds `dictate-core`, the program the Python app still talks to.
- `app/` - the app (`dictate`): GTK 4 (`gtk4` crate, imported as `gtk`), using `dictate_core` directly.
- `dictate/*.py` - the Python app. It is the specification: port what it does, including the lessons in its
  comments. Do not edit it.
- `tests/` - the behaviour tests (pytest). They say what the user sees. Do not edit them.
- `docs/design/DESIGN.md` - how the UI looks and behaves.

## Rules for a ported module

1. **Same behaviour.** Port every constant, threshold and edge case. Where the Python has a comment that
   explains a number or a choice, carry the comment over in the same plain style.
2. **Linux only.** Drop macOS and Windows branches (`docs/PLATFORMS.md` records them).
3. **Tests in the same file** (`#[cfg(test)] mod tests`), named as sentences like the Python ones. Translate
   every test of the Python module that does not need the GUI. Where behaviour is only covered by a GUI test,
   write a unit test for the logic underneath it.
4. **No GTK, no GLib in `core/`.** Threads and channels, not main-loop callbacks. A module that reports
   changes takes a callback (`Box<dyn Fn(...) + Send + Sync>`) or returns values.
5. **The language model** is reached through `dictate_core::llm::Model` (a trait), so tests use a stand-in.
6. **Files** are read and written through `dictate_core::store` (writes replace the file whole). Paths come
   from `dictate_core::paths` (`root()`, `data()`, `models()`), never hard-coded.
7. **Errors:** return `Result` or `Option`; never panic on bad input or a missing file. A log line is
   `dictate_core::log!("subject: what happened")`.
8. **Dependencies:** `serde_json` is there. Add a crate only when the standard library would mean writing a
   parser or a protocol by hand (for example `regex`, `chrono`, `zbus`, `evdev`). Say which you added.
9. **Style:** `cargo fmt` is not enforced; lines up to 120 columns; British spelling in comments; hyphens, not
   em dashes. Comments say what and why, in plain words.

## Building and testing

SteamOS has no C compiler, so cargo runs in a container:

    ./cargo.sh test --release -p dictate-core <module>::     # one module's tests
    ./cargo.sh build --release                               # everything

The first build in a fresh checkout takes a few minutes. Tests that need the speech models find them through
`dictate_core::paths::models()`; set `DICTATE_ROOT` to a checkout that has `models/`, or skip the test when
the folder is missing.

## Rules for the app's windows (app/)

Read `app/src/app.rs` (the app: its state and what it can be asked), `app/src/hub.rs` (the Dictate window and
the `Page` trait), `app/src/design.rs` and `app/src/design/*.rs` (every widget is made with these helpers),
`docs/design/DESIGN.md` and `docs/design/gallery-dark.png` (what the helpers look like) first.

1. **GTK thread only.** Everything in `app/` runs on the GTK thread. What the engine tells from another thread
   comes through `app::on_main(|app| ...)`. Inside a callback with no `Rc<App>` to hand, `app::current()`.
2. **No blocking dialogs.** GTK 4 has none. A question takes a `then` closure and calls it once with the answer
   (see the questions at the end of `app/src/huds.rs`).
3. **Use the design helpers and the stylesheet's classes** (`app/src/style.css`); add a class there when a page
   needs one, with the tokens, never a raw colour or size.
4. **The behaviour tests find things as a user does**, so keep what they look for:
   - a window by its title; a question or notice that waits for an answer has the CSS class `dialog`;
   - a button by its label or tooltip; a switch by the title of its `design::setting_row`;
   - an input by its placeholder, or by the label of its `design::field`; the big text box is the window's
     first `gtk::TextView`;
   - a list is a `gtk::ListBox`; a dropdown is `design::combo`; a checkbox is a `gtk::CheckButton`.
5. **Port the page whole**, including the lessons in the Python's comments; where GTK 4 does a thing
   differently (event controllers instead of event signals, `append` and `set_child`, no `show_all`), do it
   the GTK 4 way and keep the behaviour.
6. **Look at it.** `target/release/dictate --shot <page> <out.png>` (see `shoot` in `app/src/main.rs`) starts
   the app on the data folder in `$DICTATE_DATA` and saves a picture of the Dictate window on that page. Run
   it only inside the tests' isolated desktop: write a pytest test (marked `needs_session`, in a new
   `tests/test_gtk4_<name>.py`) that fills a temporary data folder as the Python app would have left it, runs
   the shot and checks the PNG, run it with `.venv/bin/python scripts/test.py <file>`, then open the PNG and
   compare it with the GTK 3 app's screenshots in `docs/` and with DESIGN.md. Never start the app on the
   user's own desktop.
