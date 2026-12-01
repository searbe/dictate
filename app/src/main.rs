//! Dictate, the app, in GTK 4. So far: a window that's put somewhere and says where it is, to prove a GTK 4
//! program built here runs here and can place its windows (tests/test_running_dictate.py), and the design
//! system every surface will be built from, shown by `--gallery out.png` (`--light` for the light scheme;
//! tests/test_gtk4_design.py). The Python app is still the one that's used.
#[allow(dead_code)] // (until the app is here to show it)
mod capsule;
mod design;
mod gallery;
mod harness;
#[allow(dead_code)] // (until the capsule and the tray are here to show it)
mod menu;
#[allow(dead_code)] // (until the app is here to use them)
mod ports;
#[allow(dead_code)] // (until the app is here to start it)
mod tray;
mod xwin;

use std::path::PathBuf;

use gtk::prelude::*;
use gtk::{Application, ApplicationWindow, Label, gio, glib};

fn main() -> glib::ExitCode {
    // KDE Wayland: under XWayland a window can be positioned and kept on top (the capsule needs both).
    unsafe { std::env::set_var("GDK_BACKEND", "x11") };
    let args: Vec<String> = std::env::args().collect();
    let light = args.iter().any(|arg| arg == "--light");
    let gallery = args.iter().position(|arg| arg == "--gallery").and_then(|at| args.get(at + 1)).map(PathBuf::from);
    // (the gallery is a program of its own: it never hands over to a Dictate that's already running)
    let flags = if gallery.is_some() { gio::ApplicationFlags::NON_UNIQUE } else { gio::ApplicationFlags::empty() };
    let app = Application::builder().application_id("uk.dictate.Dictate").flags(flags).build();
    // The gallery is in the dark scheme unless told, whatever the desktop's; the app follows the desktop.
    let scheme = if light { Some(design::Scheme::Light) } else { gallery.as_ref().map(|_| design::Scheme::Dark) };
    app.connect_startup(move |_| design::install(scheme));
    app.connect_activate(move |app| {
        if let Some(out) = &gallery {
            return gallery::run(app, out.clone());
        }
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
                    app.quit();
                });
            });
        }
    });
    app.run_with_args(&[] as &[&str])
}
