# Porting Dictate to Rust

Working notes for whoever is porting a piece. Delete this file when the Python is gone.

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
