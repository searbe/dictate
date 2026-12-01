//! Dictate, the app, in GTK 4. So far: a window, to prove a GTK 4 program built here runs here
//! (tests/test_running_dictate.py); the Python app is still the one that's used.
use gtk::prelude::*;
use gtk::{Application, ApplicationWindow, Label, glib};

fn main() -> glib::ExitCode {
    let app = Application::builder().application_id("uk.dictate.Dictate").build();
    app.connect_activate(|app| {
        let window = ApplicationWindow::builder().application(app).title("Dictate").default_width(320).build();
        window.set_child(Some(&Label::new(Some("Dictate, in GTK 4"))));
        window.present();
        println!("shown with GTK {}.{}.{}", gtk::major_version(), gtk::minor_version(), gtk::micro_version());
        if std::env::args().any(|arg| arg == "--once") {
            let app = app.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || app.quit());
        }
    });
    app.run_with_args(&[] as &[&str])
}
