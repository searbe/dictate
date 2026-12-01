//! Finding things on screen the way a user would, for the tests (tests/harness): by a window's title and the
//! text that's shown, never by how the code builds it.
use gtk::prelude::*;
use gtk::{gdk, glib};

/// Windows that are shown now.
pub fn windows() -> Vec<gtk::Window> {
    gtk::Window::list_toplevels().into_iter().filter_map(|w| w.downcast::<gtk::Window>().ok()).filter(|w| w.is_mapped()).collect()
}

/// A question or notice that waits for an answer (a confirmation, a name to give): marked by its "dialog" class.
pub fn is_dialog(window: &gtk::Window) -> bool {
    window.has_css_class("dialog")
}

/// The open window with this title; None means the open dialog.
pub fn window(title: Option<&str>) -> Result<gtk::Window, String> {
    let open = windows();
    let found = open.iter().find(|w| match title {
        Some(title) => w.title().is_some_and(|t| t == title),
        None => is_dialog(w),
    });
    found.cloned().ok_or_else(|| {
        let titles: Vec<String> = open.iter().filter_map(|w| w.title().map(String::from)).collect();
        format!("no window {title:?} open: {titles:?}")
    })
}

/// widget and everything inside it, including parts GTK builds itself (header bars, button labels).
pub fn descendants(widget: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    fn walk(parent: &gtk::Widget, all: &mut Vec<gtk::Widget>) {
        all.push(parent.clone());
        let (mut children, mut child) = (Vec::new(), parent.first_child());
        while let Some(widget) = child {
            child = widget.next_sibling();
            children.push(widget);
        }
        if parent.is::<gtk::ListBox>() {
            // (a list's headers aren't among its rows in the order they're shown: top to bottom, then)
            let top = |widget: &gtk::Widget| widget.compute_bounds(parent).map_or(0.0, |bounds| bounds.y());
            children.sort_by(|a, b| top(a).total_cmp(&top(b)));
        }
        for child in &children {
            walk(child, all);
        }
    }
    let mut all = Vec::new();
    walk(widget.upcast_ref(), &mut all);
    all
}

/// Everything inside widget of one kind, that's shown.
pub fn of_kind<T: IsA<gtk::Widget>>(widget: &impl IsA<gtk::Widget>) -> Vec<T> {
    descendants(widget).into_iter().filter(|w| w.is_mapped()).filter_map(|w| w.downcast::<T>().ok()).collect()
}

fn entry_text(widget: &gtk::Widget) -> Option<String> {
    // (an entry's own text is a child of it: gtk::Text; counted once, as the entry's)
    let editable = widget.downcast_ref::<gtk::Entry>().map(|e| e.text()).or_else(|| widget.downcast_ref::<gtk::SearchEntry>().map(|e| e.text()));
    editable.map(String::from).filter(|text| !text.is_empty())
}

/// What can be read: labels, entries' text, and icon buttons' tooltips (what hovering one says).
pub fn texts(root: &impl IsA<gtk::Widget>) -> Vec<String> {
    let mut out = Vec::new();
    for widget in descendants(root) {
        if !widget.is_mapped() {
            continue;
        }
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            if !label.text().is_empty() {
                out.push(label.text().to_string());
            }
        } else if let Some(text) = entry_text(&widget) {
            out.push(text);
        } else if let Some(button) = widget.downcast_ref::<gtk::Button>() {
            let words = descendants(button).iter().any(|w| w.is::<gtk::Label>());
            if let Some(tip) = button.tooltip_text().filter(|_| !words) {
                out.push(tip.to_string());
            }
        }
    }
    out
}

/// Shown widgets of a kind whose own text, tooltip, or any text inside them, is label.
pub fn labelled<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, label: &str) -> Vec<T> {
    of_kind::<T>(root)
        .into_iter()
        .filter(|w| w.tooltip_text().is_some_and(|tip| tip == label) || texts(w).iter().any(|text| text == label))
        .collect()
}

/// An input by what the user sees next to it: its placeholder, the label above it (design::field gives the
/// two a parent named for the label), or "text" for the big text box.
pub fn field(root: &impl IsA<gtk::Widget>, name: &str) -> Result<gtk::Widget, String> {
    if name == "text" {
        return of_kind::<gtk::TextView>(root).into_iter().next().map(|w| w.upcast()).ok_or_else(|| "no text box".to_string());
    }
    for widget in descendants(root).into_iter().filter(|w| w.is_mapped()) {
        let placeholder = widget.downcast_ref::<gtk::Entry>().and_then(|e| e.placeholder_text());
        if placeholder.is_some_and(|text| text == name) {
            return Ok(widget);
        }
        if widget.widget_name() == format!("field:{name}") {
            let input = descendants(&widget).into_iter().find(|w| w.is::<gtk::Entry>() || w.is::<gtk::TextView>());
            return input.ok_or_else(|| format!("the field {name:?} has no input"));
        }
    }
    Err(format!("no field {name:?}"))
}

pub fn field_text(widget: &gtk::Widget) -> String {
    if let Some(view) = widget.downcast_ref::<gtk::TextView>() {
        let buffer = view.buffer();
        return buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).replace('\t', " ");
    }
    widget.downcast_ref::<gtk::Entry>().map(|e| e.text().to_string()).unwrap_or_default()
}

pub fn fill(widget: &gtk::Widget, text: &str) {
    if let Some(view) = widget.downcast_ref::<gtk::TextView>() {
        view.buffer().set_text(text);
    } else if let Some(entry) = widget.downcast_ref::<gtk::Entry>() {
        entry.set_text(text);
    }
}

/// Click the nth button with this label (or tooltip); or flip the switch of the setting with this title.
pub fn click(root: &impl IsA<gtk::Widget>, label: &str, nth: usize) -> Result<(), String> {
    let buttons = labelled::<gtk::Button>(root, label);
    if let Some(button) = buttons.get(nth) {
        button.emit_clicked();
        return Ok(());
    }
    if let Some(check) = labelled::<gtk::CheckButton>(root, label).first() {
        check.set_active(!check.is_active());
        return Ok(());
    }
    // a setting's row: the innermost box that has both the title and a switch
    if let Some(switch) = setting::<gtk::Switch>(root, Some(label)).ok().and_then(|row| of_kind::<gtk::Switch>(&row).into_iter().next()) {
        switch.set_active(!switch.is_active());
        return Ok(());
    }
    Err(format!("nothing to click called {label:?}: {:?}", texts(root)))
}

/// Press a key in the window, as the keyboard would: given to the key handlers of whatever has the focus, then
/// of everything above it, until one takes it.
pub fn press(window: &gtk::Window, key: &str) -> Result<(), String> {
    let key = gdk::Key::from_name(key).ok_or_else(|| format!("no key called {key:?}"))?;
    let mut at = gtk::prelude::GtkWindowExt::focus(window).or_else(|| Some(window.clone().upcast::<gtk::Widget>()));
    while let Some(widget) = at {
        let controllers = widget.observe_controllers();
        for i in 0..controllers.n_items() {
            let Some(keys) = controllers.item(i).and_then(|c| c.downcast::<gtk::EventControllerKey>().ok()) else { continue };
            let taken: bool = keys.emit_by_name("key-pressed", &[&key, &0u32, &gdk::ModifierType::empty()]);
            if taken {
                return Ok(());
            }
        }
        at = widget.parent();
    }
    Ok(())
}

/// What the window looks like now, as a PNG.
pub fn screenshot(window: &gtk::Window, path: &str) -> Result<(), String> {
    let (width, height) = (window.width().max(1), window.height().max(1));
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, width as f64, height as f64);
    let node = snapshot.to_node().ok_or("nothing is drawn")?;
    let renderer = window.native().and_then(|native| native.renderer()).ok_or("the window isn't shown")?;
    renderer.render_texture(&node, None).save_to_png(path).map_err(|err| err.to_string())
}

/// Let GTK catch up with what's just been done (as the tests' Python side waits for things to settle).
pub fn pump() {
    // (for a moment at most: with something always waiting, a timer or the next frame, it would never end)
    let (context, until) = (glib::MainContext::default(), std::time::Instant::now() + std::time::Duration::from_millis(5));
    while context.pending() && std::time::Instant::now() < until {
        context.iteration(false);
    }
}

/// Select the row that says this in whichever list has it.
pub fn select(root: &impl IsA<gtk::Widget>, row: &str) -> Result<(), String> {
    for list in of_kind::<gtk::ListBox>(root) {
        if let Some(found) = labelled::<gtk::ListBoxRow>(&list, row).first() {
            list.select_row(Some(found));
            return Ok(());
        }
    }
    Err(format!("no row {row:?}: {:?}", texts(root)))
}

/// The row of the setting with this title that has a control of kind T (the last such box: the innermost);
/// root itself if no setting is named.
fn setting<T: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>, title: Option<&str>) -> Result<gtk::Widget, String> {
    let Some(title) = title else { return Ok(root.clone().upcast()) };
    let rows = of_kind::<gtk::Box>(root).into_iter().filter(|row| texts(row).iter().any(|text| text == title) && !of_kind::<T>(row).is_empty());
    rows.last().map(|row| row.upcast()).ok_or_else(|| format!("no setting {title:?}"))
}

/// Choose option in the dropdown (of the setting with this title, if there are several).
pub fn choose(root: &impl IsA<gtk::Widget>, option: &str, title: Option<&str>) -> Result<(), String> {
    let within = setting::<gtk::DropDown>(root, title)?;
    let dropdown = of_kind::<gtk::DropDown>(&within).into_iter().next().ok_or("no dropdown")?;
    let model = dropdown.model().ok_or("the dropdown is empty")?;
    let options: Vec<String> = (0..model.n_items())
        .filter_map(|i| model.item(i).and_then(|item| item.downcast::<gtk::StringObject>().ok()).map(|item| item.string().to_string()))
        .collect();
    let at = options.iter().position(|label| label == option).ok_or_else(|| format!("no option {option:?}: {options:?}"))?;
    dropdown.set_selected(at as u32);
    Ok(())
}

/// Tick or untick the checkbox with this label (in the row with this text, if there are several).
pub fn tick(root: &impl IsA<gtk::Widget>, label: &str, title: Option<&str>) -> Result<(), String> {
    let within = setting::<gtk::CheckButton>(root, title)?;
    let check = of_kind::<gtk::CheckButton>(&within).into_iter().find(|check| check.label().is_some_and(|l| l == label)).ok_or_else(|| format!("no checkbox {label:?}"))?;
    if check.is_sensitive() {
        check.set_active(!check.is_active()); // (as clicking it: one greyed out can't be)
    }
    Ok(())
}

/// The labels of the ticked checkboxes (in the row with this text, if given).
pub fn ticked(root: &impl IsA<gtk::Widget>, title: Option<&str>) -> Result<Vec<String>, String> {
    let within = setting::<gtk::CheckButton>(root, title)?;
    Ok(of_kind::<gtk::CheckButton>(&within).into_iter().filter(|check| check.is_active()).filter_map(|check| check.label().map(String::from)).collect())
}

fn row_of(widget: &impl IsA<gtk::Widget>) -> Option<gtk::ListBoxRow> {
    let mut at = widget.parent();
    while let Some(widget) = at {
        if let Ok(row) = widget.clone().downcast::<gtk::ListBoxRow>() {
            return Some(row);
        }
        at = widget.parent();
    }
    None
}

/// Hover the list row the widget is in (or stop hovering it), as the pointer would.
pub fn hover_row(widget: &impl IsA<gtk::Widget>, hover: Option<bool>) {
    if let (Some(row), Some(hover)) = (row_of(widget), hover) {
        if hover {
            row.set_state_flags(gtk::StateFlags::PRELIGHT, false);
        } else {
            row.unset_state_flags(gtk::StateFlags::PRELIGHT);
        }
    }
}

/// How opaque the widget looks, 0-1: GTK 4 doesn't say what the stylesheet makes of it, so this goes by the
/// stylesheet's one rule that hides things: a row's actions (in a box of class "actions", in a "row-item") show
/// only while the row is hovered, or the keyboard is inside it.
pub fn opacity(widget: &impl IsA<gtk::Widget>) -> f64 {
    let mut shown = widget.opacity();
    let (mut at, mut actions) = (widget.parent(), false);
    while let Some(parent) = at {
        shown *= parent.opacity();
        actions |= parent.has_css_class("actions") && !parent.has_css_class("shown");
        at = parent.parent();
    }
    let lit = row_of(widget).is_some_and(|row| row.state_flags().intersects(gtk::StateFlags::PRELIGHT | gtk::StateFlags::FOCUS_WITHIN));
    if actions && !lit { 0.0 } else { shown }
}

/// Scroll the window's first scrolled list to its end, or its top, as dragging its scroll bar there would.
pub fn scroll_list(root: &impl IsA<gtk::Widget>, end: bool) -> Result<(), String> {
    let scroll = of_kind::<gtk::ScrolledWindow>(root).into_iter().next().ok_or("nothing scrolls here")?;
    let bar = scroll.vadjustment();
    bar.set_value(if end { bar.upper() - bar.page_size() } else { 0.0 });
    Ok(())
}
