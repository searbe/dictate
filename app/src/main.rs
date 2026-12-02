//! Dictate, the app, in GTK 4: its capsule, tray icon and window (app.rs), on the engine (dictate_core).
//!
//! Also: `--gallery out.png` shows the design system every surface is built from (`--light` for the light
//! scheme; tests/test_gtk4_design.py), and `--once` puts a window somewhere and says where it is, to prove a
//! GTK 4 program built here runs here and can place its windows (tests/test_running_dictate.py).
#![allow(dropping_copy_types)] // (drop(option.map(...)): run it if it's there, and nothing to keep)
#![allow(dead_code)] // (while the app's pages are still being moved over: some of it isn't called yet)
mod app;
mod capsule;
mod design;
mod gallery;
mod harness;
mod hub;
mod huds;
mod menu;
mod pages;
mod ports;
mod share_window;
mod tray;
mod xwin;

use std::path::PathBuf;
use std::sync::Arc;

use dictate_core::{hotkey, paths, refinements};
use gtk::prelude::*;
use gtk::{Application, ApplicationWindow, Label, gio, glib};

const LOCK_PORT: u16 = 47613; // held by the running Dictate (only_instance)

/// Claim a fixed local port: only one process can hold it, and the OS frees it even after a crash. Two copies
/// would both hear the hotkey and paste everything twice.
fn only_instance() -> std::net::TcpListener {
    // ($DICTATE_LOCK_PORT: another port, for a test that starts it for real beside the Dictate you're using)
    let port = std::env::var("DICTATE_LOCK_PORT").ok().and_then(|port| port.parse().ok()).unwrap_or(LOCK_PORT);
    std::net::TcpListener::bind(("127.0.0.1", port)).unwrap_or_else(|_| {
        eprintln!("Dictate is already running.");
        std::process::exit(1);
    })
}

fn main() -> glib::ExitCode {
    // KDE Wayland: under XWayland a window can be positioned and kept on top (the capsule needs both).
    unsafe { std::env::set_var("GDK_BACKEND", "x11") };
    // SteamOS's own input method for GTK 4 opens Steam's on-screen keyboard whenever a text box takes the
    // keyboard (it runs `steam steam://open/keyboard`): GTK's plain one doesn't.
    unsafe { std::env::set_var("GTK_IM_MODULE", "gtk-im-context-simple") };
    let args: Vec<String> = std::env::args().collect();
    if let Some(at) = args.iter().position(|arg| arg == "--record") {
        return record(&args[at + 1..]);
    }
    let light = args.iter().any(|arg| arg == "--light");
    let once = args.iter().any(|arg| arg == "--once");
    let gallery = args.iter().position(|arg| arg == "--gallery").and_then(|at| args.get(at + 1)).map(PathBuf::from);
    let testing = std::env::var_os("DICTATE_TEST").is_some();
    let shot = args.iter().position(|arg| arg == "--shot").and_then(|at| Some((args.get(at + 1)?.clone(), args.get(at + 2)?.clone())));
    let _lock = (!once && gallery.is_none() && !testing && shot.is_none()).then(only_instance);
    glib::set_prgname(Some("dictate")); // its windows' class: for the desktop's icon and name
    glib::set_application_name("Dictate");
    // (never handed over to a Dictate that's already running: the port says whether one is)
    let app = Application::builder().application_id("uk.dictate.Dictate").flags(gio::ApplicationFlags::NON_UNIQUE).build();
    // The gallery is in the dark scheme unless told, whatever the desktop's; the app follows the desktop.
    let scheme = if light { Some(design::Scheme::Light) } else { gallery.as_ref().map(|_| design::Scheme::Dark) };
    app.connect_startup(move |_| design::install(scheme));
    app.connect_activate(move |app| {
        if let Some(out) = &gallery {
            return gallery::run(app, out.clone());
        }
        if once {
            return proof(app);
        }
        if testing {
            return harness::run(app);
        }
        if let Some((page, out)) = &shot {
            return shoot(app, page, out);
        }
        let ports = ports::real(paths::root(), |playing| {
            // a recording played back isn't to be transcribed off the speakers
            app::on_main(move |app| drop(app.session().map(|session| session.mute("them", playing))));
        });
        let dictate = app::App::start(app, paths::data(), ports, app::Pace::default());
        let data = dictate.data.clone();
        let keys = hotkey::Hotkey::start(
            Box::new(|event| app::on_main(move |app| app.on_hotkey(event))),
            Some(Box::new(move |letter| refinements::letters(&data).contains(&letter.to_string()))),
        );
        dictate.set_keys(Arc::new(keys));
        dictate.ports.keyboard.prepare();
    });
    app.run_with_args(&[] as &[&str])
}

/// `--record <out.ogg> <seconds> [busy]`: record as a call is recorded (pw-record, whichever is first on the
/// path: the tests put a stand-in there), for that long, and say what came of it: the seconds passed on, the
/// seconds that never arrived, how many times that was said, and whether the recorder stopped by itself.
/// busy: nothing is read for the first second. No window, no display.
fn record(args: &[String]) -> glib::ExitCode {
    use dictate_core::{capture, record};
    use std::sync::Mutex;
    let (Some(out), Some(seconds)) = (args.first(), args.get(1).and_then(|s| s.parse::<f64>().ok())) else {
        eprintln!("usage: dictate --record <out.ogg> <seconds> [busy]");
        return glib::ExitCode::FAILURE;
    };
    let busy = args.get(2).is_some_and(|arg| arg == "busy");
    let heard = Arc::new(Mutex::new((0usize, 0.0f64, 0usize, false, busy)));
    let told = heard.clone();
    let recording = record::start(record::Settings {
        program: capture::Capture::microphone(None, false).program(),
        path: out.clone(),
        ear: None,
        chunks: true,
        call: None,
        events: Box::new(move |event| {
            let wait = std::mem::take(&mut told.lock().unwrap().4);
            if wait {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            let mut heard = told.lock().unwrap();
            match event {
                record::Event::Audio(samples) => heard.0 += samples.len(),
                record::Event::Lost(seconds) => (heard.1, heard.2) = (heard.1 + seconds, heard.2 + 1),
                record::Event::Gone => heard.3 = true,
                record::Event::Sound => {}
            }
        }),
    });
    let recording = match recording {
        Ok(recording) => recording,
        Err(err) => {
            eprintln!("can't record: {err}");
            return glib::ExitCode::FAILURE;
        }
    };
    std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
    recording.stop();
    let heard = heard.lock().unwrap();
    println!("{} {} {} {}", heard.0, heard.1, heard.2, heard.3);
    glib::ExitCode::SUCCESS
}

/// `--shot <page> <out.png>`: the app, started on the data in $DICTATE_DATA (with no hotkey, and no speech model
/// loaded), with the Dictate window open on page (dictations, transcripts, refinements, voices or settings);
/// or `share`: the window asking which transcripts to give Claude Code; or `hud:<name>`: that HUD with sample
/// content (huds::sample: picker, paused, asked, waiting, still, confirm, message, save or name). A picture of
/// that window is saved to out.png, and it quits. For looking at a page while working on it, in the tests'
/// isolated desktop: never on your own.
fn shoot(app: &Application, page: &str, out: &str) {
    unsafe { std::env::set_var("DICTATE_NO_LOAD", "1") };
    let dictate = app::App::start(app, paths::data(), ports::real(paths::root(), |_| {}), app::Pace::default());
    // (not a page, but a window of its own, on a sample)
    let other = match page.strip_prefix("hud:") {
        Some(name) => Some(huds::sample(&dictate, name)),
        None => (page == "share").then(|| Some(share_window::sample(&dictate))),
    };
    if other.is_none() {
        dictate.open_hub(page, true, hub::Args::default());
    }
    let (app, out) = (app.clone(), out.to_string());
    glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
        let window = other.unwrap_or_else(|| dictate.hub.borrow().as_ref().map(|hub| hub.win.clone()));
        match window.map(|window| harness::widgets::screenshot(&window, &out)) {
            Some(Ok(())) => println!("{out}"),
            other => eprintln!("no picture: {other:?}"),
        }
        app.quit();
    });
}

/// A window put somewhere, that says where it is and whether it stays on top.
fn proof(app: &Application) {
    let window = ApplicationWindow::builder().application(app).title("Dictate").default_width(320).decorated(false).build();
    window.set_child(Some(&Label::new(Some("Dictate, in GTK 4"))));
    WidgetExt::realize(&window);
    xwin::hints(&window, "UTILITY", true, true);
    xwin::move_to(&window, 300, 200);
    window.present();
    window.connect_map(|window| xwin::keep_above(window, true, true));
    xwin::keep_above(&window, true, true);
    println!("shown with GTK {}.{}.{}", gtk::major_version(), gtk::minor_version(), gtk::micro_version());
    {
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
}
