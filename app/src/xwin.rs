//! What GTK 4 no longer does for a window, done through X11 (Dictate runs under XWayland on KDE: only there can
//! a window say where it is, stay above the others and keep out of the taskbar): where it is, moving it, and
//! the hints the window manager reads.
use std::ffi::CString;

use gdk_x11::{X11Display, X11Surface};
use gtk::prelude::*;
use x11::xlib;

/// The window's X11 display and id, once it's realised (None before then, or not under X11).
fn handle(window: &impl IsA<gtk::Native>) -> Option<(*mut xlib::Display, xlib::Window)> {
    let surface = window.surface()?.downcast::<X11Surface>().ok()?;
    let display = surface.display().downcast::<X11Display>().ok()?;
    Some((unsafe { display.xdisplay() }.cast(), surface.xid()))
}

fn atom(display: *mut xlib::Display, name: &str) -> xlib::Atom {
    let name = CString::new(name).unwrap();
    unsafe { xlib::XInternAtom(display, name.as_ptr(), xlib::False) }
}

/// Before it's shown (but realised): what kind of window it is ("UTILITY", "DIALOG", "NOTIFICATION"), and
/// whether it stays above the others and out of the taskbar and the pager.
pub fn hints(window: &impl IsA<gtk::Native>, kind: &str, above: bool, skip: bool) {
    let Some((display, id)) = handle(window) else { return };
    let mut states = Vec::new();
    if above {
        states.push(atom(display, "_NET_WM_STATE_ABOVE"));
    }
    if skip {
        states.extend([atom(display, "_NET_WM_STATE_SKIP_TASKBAR"), atom(display, "_NET_WM_STATE_SKIP_PAGER")]);
    }
    let kind = [atom(display, &format!("_NET_WM_WINDOW_TYPE_{kind}"))];
    unsafe {
        let set = |property: &str, atoms: &[xlib::Atom]| {
            xlib::XChangeProperty(
                display, id, atom(display, property), xlib::XA_ATOM, 32, xlib::PropModeReplace,
                atoms.as_ptr().cast(), atoms.len() as i32,
            );
        };
        set("_NET_WM_WINDOW_TYPE", &kind);
        set("_NET_WM_STATE", &states);
        xlib::XFlush(display);
    }
}

/// Put the window's top left corner at (x, y) on the screen.
pub fn move_to(window: &impl IsA<gtk::Native>, x: i32, y: i32) {
    let Some((display, id)) = handle(window) else { return };
    unsafe {
        // (so the window manager takes the position as the user's, and doesn't place it itself when it's shown)
        let mut size: xlib::XSizeHints = std::mem::zeroed();
        size.flags = xlib::USPosition | xlib::PPosition;
        (size.x, size.y) = (x, y);
        xlib::XSetWMNormalHints(display, id, &mut size);
        xlib::XMoveWindow(display, id, x, y);
        xlib::XFlush(display);
    }
}

/// Where the window's top left corner is on the screen.
pub fn position(window: &impl IsA<gtk::Native>) -> Option<(i32, i32)> {
    let (display, id) = handle(window)?;
    let (mut x, mut y, mut child) = (0, 0, 0);
    unsafe {
        let root = xlib::XDefaultRootWindow(display);
        (xlib::XTranslateCoordinates(display, id, root, 0, 0, &mut x, &mut y, &mut child) != 0).then_some((x, y))
    }
}

/// Whether the window is above every other window on the screen now (as the window manager stacks them).
pub fn on_top(window: &impl IsA<gtk::Native>) -> Option<bool> {
    let (display, id) = handle(window)?;
    unsafe {
        let (mut kind, mut format, mut count, mut left, mut data) = (0, 0, 0, 0, std::ptr::null_mut());
        let root = xlib::XDefaultRootWindow(display);
        let read = xlib::XGetWindowProperty(
            display, root, atom(display, "_NET_CLIENT_LIST_STACKING"), 0, 4096, xlib::False, xlib::XA_WINDOW,
            &mut kind, &mut format, &mut count, &mut left, &mut data,
        );
        if read != 0 || data.is_null() || count == 0 {
            return None;
        }
        let stacked = std::slice::from_raw_parts(data as *const xlib::Window, count as usize).to_vec(); // bottom first
        xlib::XFree(data.cast());
        // (the window manager may have put ours inside a frame of its own: ours is then the frame's child)
        let ours = |candidate: xlib::Window| candidate == id || {
            let (mut root, mut parent, mut children, mut n) = (0, 0, std::ptr::null_mut(), 0);
            xlib::XQueryTree(display, id, &mut root, &mut parent, &mut children, &mut n);
            if !children.is_null() {
                xlib::XFree(children.cast());
            }
            parent == candidate
        };
        stacked.last().map(|top| ours(*top))
    }
}

/// Once it's shown: ask the window manager to keep the window above the others (or not), and out of the
/// taskbar and the pager. (Before it's shown, hints() says so; GTK writes its own state when it shows it.)
pub fn keep_above(window: &impl IsA<gtk::Native>, above: bool, skip: bool) {
    let Some((display, id)) = handle(window) else { return };
    let ask = |add: bool, first: &str, second: Option<&str>| unsafe {
        let mut event: xlib::XClientMessageEvent = std::mem::zeroed();
        event.type_ = xlib::ClientMessage;
        event.window = id;
        event.message_type = atom(display, "_NET_WM_STATE");
        event.format = 32;
        event.data.set_long(0, add as i64); // 1: add, 0: remove
        event.data.set_long(1, atom(display, first) as i64);
        event.data.set_long(2, second.map_or(0, |name| atom(display, name)) as i64);
        event.data.set_long(3, 1); // from an application
        let mask = xlib::SubstructureRedirectMask | xlib::SubstructureNotifyMask;
        let mut event = xlib::XEvent { client_message: event };
        xlib::XSendEvent(display, xlib::XDefaultRootWindow(display), xlib::False, mask, &mut event);
    };
    ask(above, "_NET_WM_STATE_ABOVE", None);
    ask(skip, "_NET_WM_STATE_SKIP_TASKBAR", Some("_NET_WM_STATE_SKIP_PAGER"));
    unsafe { xlib::XFlush(display) };
}

/// The names of the states the window manager has the window in (for the log, and the tests).
pub fn states(window: &impl IsA<gtk::Native>) -> Vec<String> {
    let Some((display, id)) = handle(window) else { return Vec::new() };
    unsafe {
        let (mut kind, mut format, mut count, mut left, mut data) = (0, 0, 0, 0, std::ptr::null_mut());
        let read = xlib::XGetWindowProperty(
            display, id, atom(display, "_NET_WM_STATE"), 0, 64, xlib::False, xlib::XA_ATOM, &mut kind, &mut format,
            &mut count, &mut left, &mut data,
        );
        if read != 0 || data.is_null() {
            return Vec::new();
        }
        let atoms = std::slice::from_raw_parts(data as *const xlib::Atom, count as usize).to_vec();
        xlib::XFree(data.cast());
        atoms
            .into_iter()
            .map(|atom| {
                let name = xlib::XGetAtomName(display, atom);
                let text = std::ffi::CStr::from_ptr(name).to_string_lossy().into_owned();
                xlib::XFree(name.cast());
                text
            })
            .collect()
    }
}

/// Before it's shown: the window manager resizes it without waiting for it (no _NET_WM_SYNC_REQUEST among its
/// protocols, and no counter). With it, on KWin under XWayland, a resize by the edge went a few steps and
/// stopped, the window frozen at the size it had reached, though the app was idle and answering.
pub fn no_sync(window: &impl IsA<gtk::Native>) {
    let Some((display, id)) = handle(window) else { return };
    unsafe {
        let (mut protocols, mut count) = (std::ptr::null_mut(), 0);
        if xlib::XGetWMProtocols(display, id, &mut protocols, &mut count) != 0 && !protocols.is_null() {
            let sync = atom(display, "_NET_WM_SYNC_REQUEST");
            let all = std::slice::from_raw_parts(protocols, count as usize);
            let mut kept: Vec<xlib::Atom> = all.iter().copied().filter(|&protocol| protocol != sync).collect();
            xlib::XSetWMProtocols(display, id, kept.as_mut_ptr(), kept.len() as i32);
            xlib::XFree(protocols.cast());
        }
        xlib::XDeleteProperty(display, id, atom(display, "_NET_WM_SYNC_REQUEST_COUNTER"));
    }
}

/// Right after it's shown: the window never takes the keyboard's focus, shown or clicked (a toast). It says so
/// three ways, as window managers differ in which they read: no input in WM_HINTS, no WM_TAKE_FOCUS among its
/// protocols, and a user time of 0 ("not shown by anything the user just did").
pub fn no_focus(window: &impl IsA<gtk::Native>) {
    let Some((display, id)) = handle(window) else { return };
    unsafe {
        let had = xlib::XGetWMHints(display, id);
        let mut wm: xlib::XWMHints = if had.is_null() { std::mem::zeroed() } else { *had };
        if !had.is_null() {
            xlib::XFree(had.cast());
        }
        wm.flags |= xlib::InputHint;
        wm.input = xlib::False;
        xlib::XSetWMHints(display, id, &mut wm);
        let (mut protocols, mut count) = (std::ptr::null_mut(), 0);
        if xlib::XGetWMProtocols(display, id, &mut protocols, &mut count) != 0 && !protocols.is_null() {
            let take_focus = atom(display, "WM_TAKE_FOCUS");
            let all = std::slice::from_raw_parts(protocols, count as usize);
            let mut kept: Vec<xlib::Atom> = all.iter().copied().filter(|&protocol| protocol != take_focus).collect();
            xlib::XSetWMProtocols(display, id, kept.as_mut_ptr(), kept.len() as i32);
            xlib::XFree(protocols.cast());
        }
    }
    set_cardinals(window, "_NET_WM_USER_TIME", &[0]);
}

/// Set the window's property name to values, CARDINALs.
pub fn set_cardinals(window: &impl IsA<gtk::Native>, name: &str, values: &[i64]) {
    let Some((display, id)) = handle(window) else { return };
    // (format 32 is C longs)
    let data: Vec<std::ffi::c_long> = values.iter().map(|&value| value as std::ffi::c_long).collect();
    unsafe {
        xlib::XChangeProperty(
            display, id, atom(display, name), xlib::XA_CARDINAL, 32, xlib::PropModeReplace, data.as_ptr().cast(),
            data.len() as i32,
        );
        xlib::XFlush(display);
    }
}

/// Where the pointer is on the screen.
pub fn pointer(window: &impl IsA<gtk::Native>) -> Option<(i32, i32)> {
    let (display, _) = handle(window)?;
    let (mut root, mut child, mut x, mut y, mut wx, mut wy, mut mask) = (0, 0, 0, 0, 0, 0, 0);
    unsafe {
        let screen = xlib::XDefaultRootWindow(display);
        let found = xlib::XQueryPointer(display, screen, &mut root, &mut child, &mut x, &mut y, &mut wx, &mut wy, &mut mask);
        (found != 0).then_some((x, y))
    }
}

/// The room for windows (x, y, width, height: without the desktop's panels) on the monitor that has the point
/// (x, y) of the screen, else on the first one; a huge area if GDK knows of no monitor.
pub fn workarea(x: i32, y: i32) -> (i32, i32, i32, i32) {
    use gtk::gdk;
    let monitors: Vec<gdk::Monitor> = match gdk::Display::default() {
        Some(display) => display.monitors().iter::<gdk::Monitor>().flatten().collect(),
        None => Vec::new(),
    };
    // (GDK counts in its own pixels: the screen's, divided by the monitor's scale)
    let on_screen = |monitor: &gdk::Monitor, r: gdk::Rectangle| {
        let s = monitor.scale_factor();
        (r.x() * s, r.y() * s, r.width() * s, r.height() * s)
    };
    let has_point = |monitor: &&gdk::Monitor| {
        let (mx, my, mw, mh) = on_screen(monitor, monitor.geometry());
        (mx..mx + mw).contains(&x) && (my..my + mh).contains(&y)
    };
    let Some(monitor) = monitors.iter().find(has_point).or(monitors.first()) else { return (0, 0, 1 << 20, 1 << 20) };
    let area = monitor.downcast_ref::<gdk_x11::X11Monitor>().map_or(monitor.geometry(), |monitor| monitor.workarea());
    on_screen(monitor, area)
}
