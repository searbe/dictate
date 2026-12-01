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
