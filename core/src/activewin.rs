//! Knows which window has focus, so text can be refined for (and pasted into) the right app.
//!
//! KDE: a tiny KWin script (kwin_active.js), loaded at runtime, reports each activation over D-Bus, to the
//! object Dictate serves there. Dictate's own windows are ignored, so this stays the app you were typing in.
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub const SCRIPT: &str = include_str!("kwin_active.js");
pub const PLUGIN: &str = "dictate-active"; // the script's name, in KWin
const NAME: &str = "local.dictate"; // our name on the session bus, which the script calls
const KWIN: (&str, &str, &str) = ("org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting");

/// Where a dictation's text goes: an app here (its window class and title), or another computer (remote: your
/// keyboard is driving it through Synergy or similar, so its apps can't be seen).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Window {
    pub cls: String,
    pub title: String,
    pub remote: bool,
}

impl Window {
    pub fn new(cls: &str, title: &str) -> Self {
        Self { cls: cls.to_string(), title: title.to_string(), remote: false }
    }

    /// The other computer your keyboard is driving.
    pub fn other_computer() -> Self {
        Self { remote: true, ..Self::default() }
    }

    /// e.g. 'general - Acme - Slack (Slack)', for the model's context; empty if unknown.
    pub fn describe(&self) -> String {
        if self.cls.is_empty() { String::new() } else { format!("{} ({})", self.title, self.cls) }
    }

    /// What per-app refinements are matched against.
    pub fn matches(&self) -> String {
        format!("{} {}", self.cls, self.title)
    }

    /// Whether any of a refinement's comma-separated "apps" keywords appears in the window's class or title.
    pub fn mentions(&self, apps: &str) -> bool {
        let app = self.matches().to_lowercase();
        apps.split(',').map(str::trim).any(|keyword| !keyword.is_empty() && app.contains(&keyword.to_lowercase()))
    }
}

type OnSwitch = Arc<dyn Fn() + Send + Sync>;

/// The window that has focus, as KWin last reported it.
pub struct Focus {
    pid: u32,                                        // ours: our own windows don't count
    current: Mutex<(String, String)>,                // class, title
    on_switch: Mutex<Vec<OnSwitch>>,                 // run when another app gets focus
    kwin: Mutex<Option<zbus::blocking::Connection>>, // the session bus, while the script's loaded
}

impl Default for Focus {
    fn default() -> Self {
        Self::of(std::process::id())
    }
}

impl Focus {
    /// For the program whose process is pid (its own windows are ignored).
    pub fn of(pid: u32) -> Self {
        Self { pid, current: Mutex::default(), on_switch: Mutex::default(), kwin: Mutex::new(None) }
    }

    pub fn snapshot(&self) -> Window {
        let current = self.current.lock().unwrap();
        Window::new(&current.0, &current.1)
    }

    /// callback runs whenever another app gets focus, on the thread the report came on: it mustn't wait.
    pub fn on_switch(&self, callback: impl Fn() + Send + Sync + 'static) {
        self.on_switch.lock().unwrap().push(Arc::new(callback));
    }

    /// The script's report: the window of process pid, with this class and title, has focus. switched: focus
    /// moved here, not just a new title.
    pub fn active(&self, cls: &str, title: &str, pid: i32, switched: bool) {
        if i64::from(pid) == i64::from(self.pid) {
            return;
        }
        *self.current.lock().unwrap() = (cls.to_string(), title.to_string());
        if switched {
            let callbacks = self.on_switch.lock().unwrap().clone(); // (let go of before they're called)
            for callback in callbacks {
                callback();
            }
        }
    }

    /// Take our name on the session bus, serve the object the script calls, and load the script into KWin.
    /// Not KDE, or KWin scripting unavailable: just no app context.
    pub fn start(self: &Arc<Self>) {
        if let Err(err) = self.watch() {
            crate::log!("activewin: unavailable: {err}");
        }
    }

    fn watch(self: &Arc<Self>) -> zbus::Result<()> {
        let reports = Reports(Arc::downgrade(self));
        let bus = zbus::blocking::connection::Builder::session()?.name(NAME)?.serve_at("/", reports)?.build()?;
        *self.kwin.lock().unwrap() = Some(bus.clone());
        let script = script_file();
        crate::store::write_text(&script, SCRIPT)?;
        let loaded: bool = kwin(&bus, "isScriptLoaded", &(PLUGIN,))?.body().deserialize()?;
        if loaded {
            kwin(&bus, "unloadScript", &(PLUGIN,))?; // left over from a crash
        }
        kwin(&bus, "loadScript", &(script.to_string_lossy().as_ref(), PLUGIN))?;
        kwin(&bus, "start", &())?;
        Ok(())
    }

    /// Unload the script from KWin and leave the bus: call it as Dictate quits.
    pub fn stop(&self) {
        if let Some(bus) = self.kwin.lock().unwrap().take() {
            let _ = kwin(&bus, "unloadScript", &(PLUGIN,));
            let _ = std::fs::remove_file(script_file());
        }
    }
}

/// Where the script is put for KWin to load (KWin loads a file): ours alone, gone at logout.
fn script_file() -> PathBuf {
    let folder = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
    folder.join(format!("dictate-kwin-active-{}.js", std::process::id()))
}

fn kwin<B>(bus: &zbus::blocking::Connection, method: &str, arguments: &B) -> zbus::Result<zbus::Message>
where
    B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType,
{
    bus.call_method(Some(KWIN.0), KWIN.1, Some(KWIN.2), method, arguments)
}

/// The object the script calls: local.dictate's Active(class, title, pid, switched), at "/".
struct Reports(std::sync::Weak<Focus>);

#[zbus::interface(name = "local.dictate")]
impl Reports {
    fn active(&self, cls: &str, title: &str, pid: i32, switched: bool) {
        if let Some(focus) = self.0.upgrade() {
            focus.active(cls, title, pid, switched);
        }
    }
}

#[cfg(test)]
mod tests {
    //! The script's reports, made here as KWin would make them.
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const GMAIL: &str = "Inbox - me@gmail.com - Gmail — Mozilla Firefox";

    fn counting(focus: &Focus) -> Arc<AtomicUsize> {
        let switches = Arc::new(AtomicUsize::new(0));
        let counted = switches.clone();
        focus.on_switch(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        switches
    }

    #[test]
    fn a_window_is_described_by_its_title_and_app() {
        assert_eq!(Window::new("Slack", "general - Acme - Slack").describe(), "general - Acme - Slack (Slack)");
        assert_eq!(Window::default().describe(), ""); // (unknown)
        assert_eq!(Window::other_computer().describe(), "");
        assert_eq!(Window::new("firefox", GMAIL).matches(), format!("firefox {GMAIL}"));
    }

    #[test]
    fn a_window_matches_a_refinement_whose_keyword_is_in_its_app_or_title() {
        let (chat, mail) = ("whatsapp, slack", "gmail, thunderbird");
        assert!(Window::new("firefox", GMAIL).mentions(mail));
        assert!(!Window::new("firefox", GMAIL).mentions(chat));
        assert!(Window::new("firefox", "WhatsApp — Mozilla Firefox").mentions(chat));
        assert!(Window::new("thunderbird", "Write: a draft").mentions(mail)); // (by its app, whatever its title)
        assert!(Window::new("Slack", "general - Slack").mentions(" SLACK "));
        assert!(!Window::new("firefox", GMAIL).mentions("")); // (a refinement for no app in particular)
        assert!(!Window::new("firefox", GMAIL).mentions(" , "));
    }

    #[test]
    fn the_focused_window_is_the_one_last_reported() {
        let focus = Focus::of(100);
        assert_eq!(focus.snapshot(), Window::default());

        focus.active("firefox", GMAIL, 200, true);
        assert_eq!(focus.snapshot(), Window::new("firefox", GMAIL));

        focus.active("thunderbird", "Write: Gmail draft", 300, true);
        assert_eq!(focus.snapshot(), Window::new("thunderbird", "Write: Gmail draft"));
    }

    /// The bug that refined a WhatsApp message as an email: the tab changed, the window didn't.
    #[test]
    fn switching_browser_tab_changes_the_title_without_refocusing() {
        let focus = Focus::of(100);
        let switches = counting(&focus);
        focus.active("firefox", GMAIL, 200, true);

        focus.active("firefox", "WhatsApp — Mozilla Firefox", 200, false);

        assert!(focus.snapshot().mentions("whatsapp") && !focus.snapshot().mentions("gmail"));
        assert_eq!(switches.load(Ordering::SeqCst), 1); // (the first: a new title isn't another app getting focus)
    }

    /// Opening Dictations mustn't make Dictate think the text is going into it.
    #[test]
    fn dictates_own_windows_are_ignored() {
        let focus = Focus::of(100);
        let switches = counting(&focus);
        focus.active("firefox", "WhatsApp — Mozilla Firefox", 200, true);

        focus.active("dictate", "Dictations", 100, true);

        assert_eq!(focus.snapshot(), Window::new("firefox", "WhatsApp — Mozilla Firefox"));
        assert_eq!(switches.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn the_script_reports_to_the_object_dictate_serves() {
        assert!(SCRIPT.contains(&format!("callDBus(\"{NAME}\", \"/\", \"{NAME}\", \"Active\"")));
        assert!(SCRIPT.contains("workspace.windowActivated.connect(activated)"));
    }
}
