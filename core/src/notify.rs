//! Desktop notifications, through the freedesktop Notifications service on the session bus. With buttons, one
//! stays until it's dismissed; without any, it goes after NOTICE. If there's no such service it's only logged.
//! Each is forgotten once it's closed, however.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zbus::zvariant::Value;

pub const NOTICE: i32 = 8000; // ms a notification without buttons stays (one with buttons asks you to do something: it stays)
const SERVICE: &str = "org.freedesktop.Notifications"; // the service's name, and its interface's
const PATH: &str = "/org/freedesktop/Notifications";
const ANSWER_WITHIN: Duration = Duration::from_millis(2000); // how long the service may take to show one

/// What a button does: called with its key, once, on the thread that listens to the service.
pub type OnAction = Box<dyn FnOnce(&str) + Send>;
type Shown = Mutex<HashMap<u32, OnAction>>; // notification id: on_action, for those still showing

/// Dictate's own icon, shown beside each notification.
pub fn icon() -> PathBuf {
    crate::paths::root().join("dictate/icon.png")
}

/// A notification, as the service is asked to show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub icon: String,
    pub title: String,
    pub body: String,
    pub actions: Vec<String>, // key, label, key, label...
    pub image: Option<String>, // a PNG's path
    pub timeout: i32, // ms until it goes by itself; 0: it stays
}

/// The arguments of the service's Notify method: susssasa{sv}i.
pub type Arguments<'a> = (&'a str, u32, &'a str, &'a str, &'a str, Vec<&'a str>, HashMap<&'a str, Value<'a>>, i32);

impl Note {
    /// actions: [(key, label)], a button each.
    pub fn new(icon: &Path, title: &str, body: &str, actions: &[(&str, &str)], image: Option<&Path>) -> Self {
        Self {
            icon: icon.to_string_lossy().into_owned(),
            title: title.to_string(),
            body: body.to_string(),
            actions: actions.iter().flat_map(|(key, label)| [key.to_string(), label.to_string()]).collect(),
            image: image.map(|image| image.to_string_lossy().into_owned()),
            timeout: if actions.is_empty() { NOTICE } else { 0 },
        }
    }

    pub fn arguments(&self) -> Arguments<'_> {
        let hints = self.image.iter().map(|image| ("image-path", Value::from(image.as_str()))).collect();
        let actions = self.actions.iter().map(String::as_str).collect();
        ("Dictate", 0, &self.icon, &self.title, &self.body, actions, hints, self.timeout)
    }
}

/// What the service says became of a notification.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Clicked(u32, String), // its id, and the key of the button clicked
    Closed(u32),
}

/// What one of the service's signals says, if it's one of the two we listen for.
pub fn event(signal: &zbus::Message) -> Option<Event> {
    let header = signal.header();
    if header.message_type() != zbus::message::Type::Signal || header.interface()?.as_str() != SERVICE {
        return None;
    }
    match header.member()?.as_str() {
        "ActionInvoked" => signal.body().deserialize::<(u32, String)>().ok().map(|(id, key)| Event::Clicked(id, key)),
        "NotificationClosed" => signal.body().deserialize::<(u32, u32)>().ok().map(|(id, _reason)| Event::Closed(id)),
        _ => None,
    }
}

fn heard(shown: &Shown, event: Event) {
    let (id, key) = match event {
        Event::Clicked(id, key) => (id, Some(key)),
        Event::Closed(id) => (id, None),
    };
    let on_action = shown.lock().unwrap().remove(&id); // (let go of before it's called: it may notify too)
    if let (Some(on_action), Some(key)) = (on_action, key) {
        on_action(&key);
    }
}

/// Shows notifications, and remembers what the buttons of those still showing do.
pub struct Notifier {
    icon: PathBuf,
    shown: Arc<Shown>,
    send: Box<dyn Fn(&Note) -> Result<u32, String> + Send + Sync>,
}

impl Notifier {
    /// Through the session bus, connected to when the first is shown.
    pub fn desktop() -> Self {
        let shown = Arc::new(Shown::default());
        let desktop = Desktop { bus: Mutex::new(None), shown: shown.clone() };
        Self { icon: icon(), shown, send: Box::new(move |note| desktop.send(note).map_err(|err| err.to_string())) }
    }

    /// Through send, which gives the id of the notification it showed (the tests' stand-in for the service).
    pub fn through(icon: PathBuf, send: impl Fn(&Note) -> Result<u32, String> + Send + Sync + 'static) -> Self {
        Self { icon, shown: Arc::default(), send: Box::new(send) }
    }

    /// A desktop notification, with buttons (actions: [(key, label)]): it stays until it's dismissed; without
    /// any, it goes after NOTICE. on_action(key) runs when one's clicked, on the thread that listens to the
    /// service; image: a PNG's path.
    pub fn notify(&self, title: &str, body: &str, actions: &[(&str, &str)], on_action: OnAction, image: Option<&Path>) {
        crate::log!("notification: {title} - {body}");
        let note = Note::new(&self.icon, title, body, actions, image);
        let mut shown = self.shown.lock().unwrap(); // (held, so a click can't come before it's remembered)
        match (self.send)(&note) {
            Ok(id) if !actions.is_empty() => drop(shown.insert(id, on_action)),
            Ok(_) => {}
            Err(err) => crate::log!("notification: couldn't show it: {err}"),
        }
    }

    /// One without buttons.
    pub fn say(&self, title: &str, body: &str) {
        self.notify(title, body, &[], Box::new(|_| {}), None);
    }

    /// The service said this of one of them.
    pub fn heard(&self, event: Event) {
        heard(&self.shown, event);
    }

    /// How many notifications' buttons are remembered: those still showing.
    pub fn showing(&self) -> usize {
        self.shown.lock().unwrap().len()
    }
}

/// The real service.
struct Desktop {
    bus: Mutex<Option<zbus::blocking::Connection>>, // the session bus, once listening for clicks and closes
    shown: Arc<Shown>,                              // (once: not again for every notification)
}

impl Desktop {
    fn send(&self, note: &Note) -> zbus::Result<u32> {
        let mut bus = self.bus.lock().unwrap();
        let bus = match &*bus {
            Some(bus) => bus.clone(),
            None => bus.insert(self.connect()?).clone(),
        };
        bus.call_method(Some(SERVICE), PATH, Some(SERVICE), "Notify", &note.arguments())?.body().deserialize()
    }

    fn connect(&self) -> zbus::Result<zbus::blocking::Connection> {
        let bus = zbus::blocking::connection::Builder::session()?.method_timeout(ANSWER_WITHIN).build()?;
        let signals = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender(SERVICE)?
            .interface(SERVICE)?
            .path(PATH)?
            .build();
        let signals = zbus::blocking::MessageIterator::for_match_rule(signals, &bus, None)?;
        let shown = self.shown.clone();
        std::thread::spawn(move || {
            for said in signals.flatten().filter_map(|signal| event(&signal)) {
                heard(&shown, said);
            }
        });
        Ok(bus)
    }
}

#[cfg(test)]
mod tests {
    //! With a stand-in for the desktop's notification service: it remembers each notification it's asked to
    //! show, and the tests close one or click its button, as the desktop would.
    use super::*;
    use zbus::zvariant::OwnedValue;

    type Asked = Arc<Mutex<Vec<Note>>>;

    fn notifier() -> (Notifier, Asked) {
        let asked = Asked::default();
        let service = asked.clone();
        let send = move |note: &Note| {
            service.lock().unwrap().push(note.clone());
            Ok(service.lock().unwrap().len() as u32)
        };
        (Notifier::through("/dictate/icon.png".into(), send), asked)
    }

    fn signal(name: &str, body: &(impl zbus::export::serde::Serialize + zbus::zvariant::DynamicType)) -> zbus::Message {
        zbus::Message::signal(PATH, SERVICE, name).unwrap().build(body).unwrap()
    }

    #[test]
    fn desktop_notifications_go_by_themselves_unless_they_ask_something() {
        let (notifier, asked) = notifier();

        notifier.say("Copied, not pasted", "It's on the clipboard.");
        notifier.notify("Still transcribing", "Stop it?", &[("stop", "Stop now")], Box::new(|_| {}), None);

        let asked = asked.lock().unwrap();
        assert!(asked[0].timeout == NOTICE && NOTICE > 0);
        assert_eq!(asked[1].timeout, 0); // (stays until it's answered)
        assert_eq!(asked[1].actions, ["stop", "Stop now"]);
        assert_eq!(notifier.showing(), 1); // (nothing's kept for one without buttons)
    }

    #[test]
    fn a_button_works_once_and_closed_notifications_are_forgotten() {
        let (notifier, _) = notifier();
        let clicked = Arc::new(Mutex::new(Vec::new()));
        for i in 0..3 {
            let clicked = clicked.clone();
            let on_action: OnAction = Box::new(move |key| clicked.lock().unwrap().push(key.to_string()));
            notifier.notify(&format!("Asking {i}"), "Stop it?", &[("stop", "Stop now")], on_action, None);
        }

        notifier.heard(Event::Closed(1));
        notifier.heard(Event::Clicked(2, "stop".into()));
        notifier.heard(Event::Closed(2));
        notifier.heard(Event::Clicked(2, "stop".into())); // (again: it's gone)
        notifier.heard(Event::Closed(3));

        assert_eq!(*clicked.lock().unwrap(), ["stop"]);
        assert_eq!(notifier.showing(), 0); // nothing kept for notifications that are gone
    }

    #[test]
    fn a_notification_that_could_not_be_shown_is_not_remembered() {
        let notifier = Notifier::through("/icon.png".into(), |_| Err("no notification service".into()));

        notifier.notify("Still transcribing", "Stop it?", &[("stop", "Stop now")], Box::new(|_| {}), None);

        assert_eq!(notifier.showing(), 0);
    }

    #[test]
    fn a_button_may_show_another_notification() {
        let (notifier, asked) = notifier();
        let notifier = Arc::new(notifier);
        let again = notifier.clone();
        notifier.notify("Still transcribing", "Stop it?", &[("stop", "Stop now")], Box::new(move |_| again.say("Stopped", "")), None);

        notifier.heard(Event::Clicked(1, "stop".into()));

        assert_eq!(asked.lock().unwrap()[1].title, "Stopped");
    }

    #[test]
    fn the_service_is_asked_as_it_expects() {
        let note = Note::new(Path::new("/dictate/icon.png"), "Still transcribing", "Stop it?", &[("stop", "Stop now")], Some(Path::new("/tmp/capsule.png")));
        let call = zbus::Message::method_call(PATH, "Notify").unwrap().interface(SERVICE).unwrap().build(&note.arguments()).unwrap();

        assert_eq!(call.body().signature().to_string().trim_matches(['(', ')']), "susssasa{sv}i");
        type Got = (String, u32, String, String, String, Vec<String>, HashMap<String, OwnedValue>, i32);
        let (app, replaces, icon, title, body, actions, hints, timeout): Got = call.body().deserialize().unwrap();
        assert_eq!((app.as_str(), replaces, icon.as_str()), ("Dictate", 0, "/dictate/icon.png"));
        assert_eq!((title.as_str(), body.as_str(), timeout), ("Still transcribing", "Stop it?", 0));
        assert_eq!(actions, ["stop", "Stop now"]);
        assert_eq!(String::try_from(hints["image-path"].clone()).unwrap(), "/tmp/capsule.png");
        assert_eq!(hints.len(), 1);
        assert!(Note::new(Path::new("/i.png"), "Copied", "", &[], None).arguments().6.is_empty()); // (no image: no hint)
    }

    #[test]
    fn the_services_signals_say_what_was_clicked_and_what_closed() {
        assert_eq!(event(&signal("ActionInvoked", &(7u32, "stop"))), Some(Event::Clicked(7, "stop".into())));
        assert_eq!(event(&signal("NotificationClosed", &(7u32, 2u32))), Some(Event::Closed(7)));
        assert_eq!(event(&signal("ActivationToken", &(7u32, "token"))), None);
        assert_eq!(event(&signal("ActionInvoked", &("not an id",))), None);
        let elsewhere = zbus::Message::signal(PATH, "org.example.Other", "NotificationClosed").unwrap().build(&(7u32, 2u32));
        assert_eq!(event(&elsewhere.unwrap()), None);
    }
}
