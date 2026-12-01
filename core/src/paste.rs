//! Pasting and typing through a uinput virtual keyboard (works on Wayland): the paste shortcut, or whole text
//! key by key on this computer's keyboard layout. What keys to press is worked out by plain functions
//! (paste_keys, typing); the Keyboard trait presses them.
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use evdev::uinput::VirtualDevice;
use evdev::{AttributeSet, BusType, EventType, InputEvent, InputId, KeyCode};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::canonical_combining_class;

use crate::hotkey::{LETTERS, VIRTUAL};

/// char -> (key code, needs Shift)
pub type Keymap = HashMap<char, (u16, bool)>;

/// A key pressed (true) or let go, by its evdev code.
pub type Press = (u16, bool);

/// Text that a plain keyboard can type: typographic quotes/dashes become ASCII, accents are dropped.
pub fn plain(text: &str) -> String {
    let mut ascii = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\u{2018}' | '\u{2019}' => ascii.push('\''),
            '\u{201c}' | '\u{201d}' => ascii.push('"'),
            '\u{2013}' | '\u{2014}' | '\u{2022}' => ascii.push('-'),
            '\u{2026}' => ascii.push_str("..."),
            '\u{00a0}' => ascii.push(' '),
            _ => ascii.push(c),
        }
    }
    ascii.nfkd().filter(|c| canonical_combining_class(*c) == 0).collect()
}

/// The first keyboard layout KDE is set to (e.g. "gb"), else "us".
pub fn layout() -> String {
    layout_in(Path::new(&std::env::var_os("HOME").unwrap_or_default()))
}

/// The same, for the user whose home folder this is.
pub fn layout_in(home: &Path) -> String {
    let settings = crate::store::read_text(&home.join(".config/kxkbrc"));
    let list = settings.lines().find_map(|line| line.strip_prefix("LayoutList="));
    let first = list.and_then(|list| list.split(',').next()).map(str::trim).unwrap_or_default();
    if first.is_empty() { "us".to_string() } else { first.to_string() }
}

/// char -> (key code, needs Shift) for typing on this machine's layout (US, with UK differences).
pub fn keymap(layout: &str) -> Keymap {
    use KeyCode as K;
    let mut keys = Keymap::new();
    for (key, c) in LETTERS.iter().zip('a'..='z') {
        keys.insert(c, (key.code(), false));
        keys.insert(c.to_ascii_uppercase(), (key.code(), true));
    }
    let digits = [K::KEY_1, K::KEY_2, K::KEY_3, K::KEY_4, K::KEY_5, K::KEY_6, K::KEY_7, K::KEY_8, K::KEY_9, K::KEY_0];
    let marks = [
        K::KEY_MINUS, K::KEY_EQUAL, K::KEY_LEFTBRACE, K::KEY_RIGHTBRACE, K::KEY_SEMICOLON, K::KEY_APOSTROPHE,
        K::KEY_COMMA, K::KEY_DOT, K::KEY_SLASH, K::KEY_GRAVE, K::KEY_BACKSLASH,
    ];
    let rows: [(&[KeyCode], &str, &str); 2] =
        [(&digits, "1234567890", "!@#$%^&*()"), (&marks, "-=[];',./`\\", "_+{}:\"<>?~|")];
    for (row, unshifted, shifted) in rows {
        for ((key, plain_c), shift_c) in row.iter().zip(unshifted.chars()).zip(shifted.chars()) {
            keys.insert(plain_c, (key.code(), false));
            keys.insert(shift_c, (key.code(), true));
        }
    }
    if layout == "gb" {
        // where UK keyboards differ from US ones
        keys.extend([
            ('"', (K::KEY_2.code(), true)),
            ('@', (K::KEY_APOSTROPHE.code(), true)),
            ('#', (K::KEY_BACKSLASH.code(), false)),
            ('~', (K::KEY_BACKSLASH.code(), true)),
            ('\\', (K::KEY_102ND.code(), false)),
            ('|', (K::KEY_102ND.code(), true)),
            ('\u{00a3}', (K::KEY_3.code(), true)),
            ('\u{00ac}', (K::KEY_GRAVE.code(), true)),
        ]);
    }
    keys.insert(' ', (K::KEY_SPACE.code(), false));
    keys.insert('\t', (K::KEY_TAB.code(), false));
    keys.insert('\n', (K::KEY_ENTER.code(), true)); // Enter is Shift+Enter: a new line without sending a chat message
    keys
}

/// The keys that type text on a keyboard with this keymap, in order. Skips untypeable characters.
pub fn typing(text: &str, keys: &Keymap) -> Vec<Press> {
    let shift = KeyCode::KEY_LEFTSHIFT.code();
    let mut presses = Vec::new();
    for c in plain(text).chars() {
        let Some(&(code, shifted)) = keys.get(&c) else { continue };
        if shifted {
            presses.push((shift, true));
        }
        presses.extend([(code, true), (code, false)]);
        if shifted {
            presses.push((shift, false));
        }
    }
    presses
}

/// The keys of the paste shortcut: Ctrl+V, or for terminals Ctrl+Shift+V.
pub fn paste_keys(terminal: bool) -> Vec<Press> {
    let (ctrl, shift, v) = (KeyCode::KEY_LEFTCTRL.code(), KeyCode::KEY_LEFTSHIFT.code(), KeyCode::KEY_V.code());
    let mods = if terminal { vec![ctrl, shift] } else { vec![ctrl] };
    let mut presses: Vec<Press> = mods.iter().map(|key| (*key, true)).collect();
    presses.extend([(v, true), (v, false)]);
    presses.extend(mods.iter().rev().map(|key| (*key, false)));
    presses
}

/// Something that presses keys: the uinput virtual keyboard, or a test's stand-in that remembers them.
pub trait Keyboard: Send {
    /// Press (down) or let go of the key with this evdev code, and report it at once.
    fn key(&mut self, code: u16, down: bool) -> io::Result<()>;
}

/// The uinput virtual keyboard, named VIRTUAL so that Hotkey doesn't watch it.
pub struct Uinput(VirtualDevice);

impl Uinput {
    /// Create the virtual keyboard: one with every key (and button), as python-evdev's made it, which every
    /// desktop tried took for a keyboard.
    pub fn new() -> io::Result<Uinput> {
        let mut keys = AttributeSet::<KeyCode>::new();
        for code in 1..=0x2ff {
            keys.insert(KeyCode::new(code));
        }
        let id = InputId::new(BusType::BUS_USB, 1, 1, 1);
        Ok(Uinput(VirtualDevice::builder()?.name(VIRTUAL).input_id(id).with_keys(&keys)?.build()?))
    }
}

impl Keyboard for Uinput {
    fn key(&mut self, code: u16, down: bool) -> io::Result<()> {
        self.0.emit(&[InputEvent::new(EventType::KEY.0, code, down as i32)]) // (emit ends it with a SYN_REPORT)
    }
}

/// Types the paste shortcut (or whole text) through a virtual keyboard. One thing at a time: a paste asked for
/// while text is being typed waits for it.
pub struct Paster {
    keyboard: Mutex<Box<dyn Keyboard>>,
    keys: Keymap,
    pause: Duration,
}

impl Paster {
    /// Between the keys of typed text: lets the forwarding (e.g. Synergy over the network) keep up.
    pub const PAUSE: Duration = Duration::from_millis(3);

    /// With a new virtual keyboard, on the layout KDE is set to. Create it after Hotkey has started.
    pub fn new() -> io::Result<Paster> {
        Ok(Paster::with(Box::new(Uinput::new()?), &layout(), Self::PAUSE))
    }

    /// With this keyboard, on this layout ("gb", or anything else for US), waiting pause after each key typed.
    pub fn with(keyboard: Box<dyn Keyboard>, layout: &str, pause: Duration) -> Paster {
        Paster { keyboard: Mutex::new(keyboard), keys: keymap(layout), pause }
    }

    /// Type text key by key (e.g. into another computer through Synergy). Skips untypeable characters.
    /// Slow (PAUSE for every key): not on the app's main thread.
    pub fn type_text(&self, text: &str) -> io::Result<()> {
        let mut keyboard = self.keyboard.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        for (code, down) in typing(text, &self.keys) {
            keyboard.key(code, down)?;
            if !self.pause.is_zero() {
                std::thread::sleep(self.pause);
            }
        }
        Ok(())
    }

    /// Press the paste shortcut. terminal: the focused window is a terminal (Ctrl+Shift+V).
    pub fn paste(&self, terminal: bool) -> io::Result<()> {
        let mut keyboard = self.keyboard.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        paste_keys(terminal).into_iter().try_for_each(|(code, down)| keyboard.key(code, down))
    }
}

#[cfg(test)]
mod tests {
    //! The keys Dictate presses to paste, or to type text on another computer. The virtual keyboard is
    //! replaced by one that records key presses; the expected keys come from the standard US and UK layouts,
    //! written out independently here.
    use super::*;
    use std::sync::Arc;

    // (evdev's key codes, from linux/input-event-codes.h)
    const ENTER: u16 = 28;
    const CTRL: u16 = 29;
    const SHIFT: u16 = 42;
    const V: u16 = 47;
    const ROWS: [(u16, &str, &str); 6] = [
        (2, "1234567890-=", "!@#$%^&*()_+"),
        (16, "qwertyuiop[]", "QWERTYUIOP{}"),
        (30, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
        (43, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
        (57, " ", " "),
        (15, "\t", "\t"),
    ];

    /// (key code, shift) -> character, for a US or UK keyboard.
    fn keyboard_layout(uk: bool) -> HashMap<(u16, bool), char> {
        let mut keys = HashMap::new();
        for (first, unshifted, shifted) in ROWS {
            for (code, (c, s)) in (first..).zip(unshifted.chars().zip(shifted.chars())) {
                keys.insert((code, false), c);
                keys.insert((code, true), s);
            }
        }
        if uk {
            let changes = [(3, true, '"'), (40, true, '@'), (4, true, '£'), (43, false, '#'), (43, true, '~')];
            for (code, shift, c) in changes.into_iter().chain([(86, false, '\\'), (86, true, '|'), (41, true, '¬')]) {
                keys.insert((code, shift), c);
            }
        }
        keys
    }

    /// Stands in for the uinput keyboard: remembers every key event.
    #[derive(Clone, Default)]
    struct Recorded(Arc<Mutex<Vec<Press>>>);

    impl Keyboard for Recorded {
        fn key(&mut self, code: u16, down: bool) -> io::Result<()> {
            self.0.lock().unwrap().push((code, down));
            Ok(())
        }
    }

    impl Recorded {
        fn events(&self) -> Vec<Press> {
            self.0.lock().unwrap().clone()
        }

        /// What these key presses produce on a US or UK keyboard (Shift+Enter shows as "⇧⏎").
        fn typed(&self, uk: bool) -> String {
            let (keys, mut shift, mut out) = (keyboard_layout(uk), false, String::new());
            for (code, down) in self.events() {
                if code == SHIFT {
                    shift = down;
                } else if down && code == ENTER {
                    out.push_str(if shift { "⇧⏎" } else { "⏎" });
                } else if down {
                    out.push(keys[&(code, shift)]);
                }
            }
            out
        }
    }

    /// A home folder of the test's own, whose KDE keyboard layout is set to kde_layout (None: not set).
    fn home(name: &str, kde_layout: Option<&str>) -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!("dictate-paste-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join(".config")).unwrap();
        if let Some(kde_layout) = kde_layout {
            let settings = format!("[Layout]\nLayoutList={kde_layout},us\nUse=true\n");
            std::fs::write(home.join(".config/kxkbrc"), settings).unwrap();
        }
        home
    }

    /// Dictate's paster, on a computer whose KDE keyboard layout is kde_layout; default US.
    fn paster(name: &str, kde_layout: Option<&str>) -> (Paster, Recorded) {
        let (home, keyboard) = (home(name, kde_layout), Recorded::default());
        let paster = Paster::with(Box::new(keyboard.clone()), &layout_in(&home), Duration::ZERO);
        let _ = std::fs::remove_dir_all(&home);
        (paster, keyboard)
    }

    #[test]
    fn text_is_typed_exactly_on_a_us_keyboard() {
        let (p, keyboard) = paster("us", None);
        p.type_text("Hi Sam, it's 5:30 @ \"Joe's\" (cost: $12.50) - ok? #1 ~/x|y\\z").unwrap();
        assert_eq!(keyboard.typed(false), "Hi Sam, it's 5:30 @ \"Joe's\" (cost: $12.50) - ok? #1 ~/x|y\\z");
    }

    #[test]
    fn text_is_typed_exactly_on_a_uk_keyboard() {
        let (p, keyboard) = paster("uk", Some("gb"));
        p.type_text("Email me@example.com \"now\", it's £5 #2 ~ back\\slash | pipe").unwrap();
        assert_eq!(keyboard.typed(true), "Email me@example.com \"now\", it's £5 #2 ~ back\\slash | pipe");
    }

    #[test]
    fn every_typeable_character_comes_out_as_itself_on_both_keyboards() {
        let all: String = (' '..='~').chain(['\t']).collect();
        for (uk, extra) in [(false, ""), (true, "£¬")] {
            let (p, keyboard) = paster(if uk { "all-uk" } else { "all-us" }, uk.then_some("gb"));
            p.type_text(&format!("{all}{extra}")).unwrap();
            assert_eq!(keyboard.typed(uk), format!("{all}{extra}"));
        }
    }

    #[test]
    fn new_lines_are_shift_enter_so_chat_apps_dont_send_early() {
        let (p, keyboard) = paster("lines", None);
        p.type_text("line one\nline two").unwrap();
        assert_eq!(keyboard.typed(false), "line one⇧⏎line two");
    }

    #[test]
    fn typographic_punctuation_and_accents_are_typed_as_plain_characters() {
        let (p, keyboard) = paster("typographic", None);
        p.type_text("“Quote” — it’s a café… ok").unwrap();
        assert_eq!(keyboard.typed(false), "\"Quote\" - it's a cafe... ok");
    }

    #[test]
    fn characters_the_keyboard_cannot_type_are_skipped() {
        let (p, keyboard) = paster("untypeable", None);
        p.type_text("see you 🍺 soon €").unwrap();
        assert_eq!(keyboard.typed(false), "see you  soon ");
    }

    #[test]
    fn a_us_keyboard_skips_the_pound_sign() {
        let (p, keyboard) = paster("pound", None);
        p.type_text("£5").unwrap();
        assert_eq!(keyboard.typed(false), "5");
    }

    #[test]
    fn every_key_pressed_is_released() {
        let (p, keyboard) = paster("released", Some("gb"));
        p.type_text("Mixed CASE @ £ text\nend").unwrap();
        let mut held = std::collections::BTreeSet::new();
        for (code, down) in keyboard.events() {
            if down { held.insert(code) } else { held.remove(&code) };
        }
        assert!(held.is_empty());
    }

    #[test]
    fn paste_presses_ctrl_v() {
        let (p, keyboard) = paster("paste", None);
        p.paste(false).unwrap();
        assert_eq!(keyboard.events(), [(CTRL, true), (V, true), (V, false), (CTRL, false)]);
    }

    #[test]
    fn paste_into_a_terminal_presses_ctrl_shift_v() {
        let (p, keyboard) = paster("terminal", None);
        p.paste(true).unwrap();
        let expected = [(CTRL, true), (SHIFT, true), (V, true), (V, false), (SHIFT, false), (CTRL, false)];
        assert_eq!(keyboard.events(), expected);
    }

    #[test]
    fn a_keyboard_that_cannot_be_typed_on_says_so() {
        struct Broken;
        impl Keyboard for Broken {
            fn key(&mut self, _code: u16, _down: bool) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        let p = Paster::with(Box::new(Broken), "us", Duration::ZERO);
        assert!(p.paste(false).is_err() && p.type_text("hello").is_err());
    }

    #[test]
    fn the_layout_is_the_first_one_kde_is_set_to() {
        assert_eq!(layout_in(&home("layout-gb", Some("gb"))), "gb");
        assert_eq!(layout_in(&home("layout-de", Some(" de "))), "de");
        assert_eq!(layout_in(&home("layout-unset", None)), "us");
        assert_eq!(layout_in(&home("layout-empty", Some(""))), "us");
        assert_eq!(layout_in(Path::new("/nonexistent/dictate-home")), "us");
        let other = home("layout-other", None);
        std::fs::write(other.join(".config/kxkbrc"), "[Layout]\nUse=true\nOptions=LayoutList=gb\n").unwrap();
        assert_eq!(layout_in(&other), "us");
        for name in ["gb", "de", "unset", "empty", "other"] {
            let _ = std::fs::remove_dir_all(home(&format!("layout-{name}"), None));
        }
    }

    #[test]
    fn plain_text_keeps_what_a_keyboard_types_and_simplifies_the_rest() {
        assert_eq!(plain("‘a’ “b” – — … • x\u{a0}y"), "'a' \"b\" - - ... - x y");
        assert_eq!(plain("naïve résumé Ångström"), "naive resume Angstrom");
        assert_eq!(plain("ﬁne ½ ²"), "fine 1\u{2044}2 2"); // (compatibility forms are spelt out)
        assert_eq!(plain("plain £5 text\n"), "plain £5 text\n");
    }
}
