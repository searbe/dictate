//! Dictate, the app, in GTK 4. So far: a window that's put somewhere and says where it is, to prove a GTK 4
//! program built here runs here and can place its windows (tests/test_running_dictate.py); the Python app is
//! still the one that's used.
mod harness;
#[allow(dead_code)] // (until the capsule and the tray are here to show it)
mod menu;
#[allow(dead_code)] // (until the app is here to use them)
mod ports;
#[allow(dead_code)] // (until the app is here to start it)
mod tray;
mod xwin;

use gtk::prelude::*;
use gtk::{Application, ApplicationWindow, Label, glib};

fn main() -> glib::ExitCode {
    // KDE Wayland: under XWayland a window can be positioned and kept on top (the capsule needs both).
    unsafe { std::env::set_var("GDK_BACKEND", "x11") };
    let app = Application::builder().application_id("uk.dictate.Dictate").build();
    app.connect_activate(|app| {
        let window = ApplicationWindow::builder().application(app).title("Dictate").default_width(320).decorated(false).build();
        window.set_child(Some(&Label::new(Some("Dictate, in GTK 4"))));
        WidgetExt::realize(&window);
        xwin::hints(&window, "UTILITY", true, true);
        xwin::move_to(&window, 300, 200);
        window.present();
        window.connect_map(|window| xwin::keep_above(window, true, true));
        xwin::keep_above(&window, true, true);
        println!("shown with GTK {}.{}.{}", gtk::major_version(), gtk::minor_version(), gtk::micro_version());
        if std::env::args().any(|arg| arg == "--once") {
            let (app, window) = (app.clone(), window.clone());
            glib::timeout_add_local_once(std::time::Duration::from_millis(500), move || {
                println!("at {:?}", xwin::position(&window));
                xwin::move_to(&window, 420, 260);
                // another app's window, opened and brought forward after ours: ours stays above it
                let other = gtk::Window::builder().title("Another window").default_width(600).default_height(400).build();
                other.present();
                std::mem::forget(other);
                let (app, window) = (app.clone(), window.clone());
                glib::timeout_add_local_once(std::time::Duration::from_millis(300), move || {
                    println!("moved to {:?}", xwin::position(&window));
                    println!("on top: {:?}", xwin::on_top(&window));
                    println!("states: {:?}", xwin::states(&window));
                    app.quit();
                });
            });
        }
    });
    app.run_with_args(&[] as &[&str])
}
