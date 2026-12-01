//! The components every surface is built from (docs/design/DESIGN.md, Components): plain functions that return
//! GTK widgets with the stylesheet's classes on them.
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{cairo, glib, pango};

use super::diff::{REWRITE, diff_markup, similarity};
use super::icons::{Icon, source};
use super::tokens::type_style;

/// Add CSS classes to a widget (empty names are skipped), and hand it back.
pub fn classes<W: IsA<gtk::Widget>>(widget: W, names: &[&str]) -> W {
    for name in names.iter().filter(|name| !name.is_empty()) {
        widget.add_css_class(name);
    }
    widget
}

/// Mark a widget chosen or not (the "on" class: a step chip, an icon button that's a toggle).
pub fn set_on(widget: &impl IsA<gtk::Widget>, on: bool) {
    if on { widget.add_css_class("on") } else { widget.remove_css_class("on") }
}

/// How a label is laid out: text_with(label, kind, Text { wrap: true, ..Text::default() }).
#[derive(Clone, Copy)]
pub struct Text {
    pub wrap: bool,
    pub xalign: f32,
    pub selectable: bool,
    /// End in "…" when there's no room.
    pub ellipsize: bool,
    /// Its natural width in characters (-1: as wide as its words).
    pub max_chars: i32,
}

impl Default for Text {
    fn default() -> Self {
        Text { wrap: false, xalign: 0.0, selectable: false, ellipsize: false, max_chars: -1 }
    }
}

/// A label in a type style: headline, title, body, strong, small or caption.
pub fn text(label: &str, kind: &str) -> gtk::Label {
    text_with(label, kind, Text::default())
}

pub fn text_with(label: &str, kind: &str, how: Text) -> gtk::Label {
    let lab = gtk::Label::builder().label(label).xalign(how.xalign).wrap(how.wrap).selectable(how.selectable).build();
    lab.set_max_width_chars(how.max_chars);
    if how.wrap {
        lab.set_wrap_mode(pango::WrapMode::WordChar);
        if how.xalign == 0.5 {
            lab.set_justify(gtk::Justification::Center); // (each line centred, not only the block)
        }
    }
    if how.ellipsize {
        lab.set_ellipsize(pango::EllipsizeMode::End);
    }
    classes(lab, &[kind])
}

/// What a button is for: the one primary action of a view, a secondary one, a quiet one (transparent until
/// hovered) or a destructive one (danger text; it always asks first).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    Primary,
    #[default]
    Secondary,
    Quiet,
    Danger,
}

impl Kind {
    fn class(self) -> &'static str {
        match self {
            Kind::Primary => "primary",
            Kind::Secondary => "",
            Kind::Quiet => "quiet",
            Kind::Danger => "danger",
        }
    }
}

/// What else a button has: button_with(label, kind, Btn { icon: Some("plus"), ..Btn::default() }, cb).
#[derive(Clone, Copy, Default)]
pub struct Btn<'a> {
    /// An icon before the label.
    pub icon: Option<&'a str>,
    /// A key hint after it ("⏎", "Esc").
    pub keyhint: Option<&'a str>,
    /// 24 high instead of 28.
    pub small: bool,
    pub tooltip: Option<&'a str>,
}

/// A button of a kind, with a label.
pub fn button(label: &str, kind: Kind, cb: impl Fn() + 'static) -> gtk::Button {
    button_with(label, kind, Btn::default(), cb)
}

/// A button with an icon before the label, a key hint after it, small, or with a tooltip.
pub fn button_with(label: &str, kind: Kind, with: Btn, cb: impl Fn() + 'static) -> gtk::Button {
    let b = classes(gtk::Button::new(), &["btn", kind.class(), if with.small { "small" } else { "" }]);
    b.set_tooltip_text(with.tooltip);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    content.set_halign(gtk::Align::Center);
    if let Some(icon) = with.icon {
        content.append(&Icon::new(icon, 16));
    }
    content.append(&gtk::Label::new(Some(label)));
    if let Some(keyhint) = with.keyhint {
        content.append(&classes(gtk::Label::new(Some(keyhint)), &["keyhint"]));
    }
    b.set_child(Some(&content));
    b.connect_clicked(move |_| cb());
    b
}

/// The label of a button made by button(): not its key hint.
fn button_label(button: &gtk::Button) -> Option<gtk::Label> {
    let mut child = button.child()?.first_child();
    while let Some(widget) = child {
        if let Some(label) = widget.downcast_ref::<gtk::Label>().filter(|label| !label.has_css_class("keyhint")) {
            return Some(label.clone());
        }
        child = widget.next_sibling();
    }
    None
}

/// Change the words on a button made by button().
pub fn set_label(button: &gtk::Button, label: &str) {
    if let Some(words) = button_label(button) {
        words.set_text(label);
    }
}

/// A 28×28 quiet button with an icon; tooltip names the action (and is how tests find it).
pub fn icon_button(icon: &str, tooltip: &str, danger: bool, cb: impl Fn() + 'static) -> gtk::Button {
    let b = classes(gtk::Button::new(), &["btn", "icon", if danger { "danger" } else { "" }]);
    b.set_tooltip_text(Some(tooltip));
    b.set_child(Some(&Icon::new(icon, 16)));
    b.connect_clicked(move |_| cb());
    b
}

/// Show done on a button for a moment (e.g. "Copied"), then put it back: label on a button(); on an
/// icon_button(), a check mark with done as its tooltip, then icon and label again.
pub fn flash(btn: &gtk::Button, done: &str, label: &str, icon: Option<&str>) {
    let moment = Duration::from_millis(1200);
    if let Some(words) = button_label(btn) {
        words.set_text(done);
        let label = label.to_string();
        glib::timeout_add_local_once(moment, move || words.set_text(&label));
    } else if let Some(mark) = btn.child().and_downcast::<Icon>() {
        mark.set_icon("check");
        btn.set_tooltip_text(Some(done));
        let (btn, label, icon) = (btn.clone(), label.to_string(), icon.unwrap_or("check").to_string());
        glib::timeout_add_local_once(moment, move || {
            mark.set_icon(&icon);
            btn.set_tooltip_text(Some(&label));
        });
    }
}

pub fn chip(label: &str, accent: bool) -> gtk::Label {
    let chip = classes(gtk::Label::new(Some(label)), &["chip", if accent { "accent" } else { "" }]);
    chip.set_valign(gtk::Align::Center);
    chip
}

/// A segmented control: one button per option (label), chosen marked; on_choose(label) when one is clicked.
/// segmented_choose marks another.
pub fn segmented(options: &[&str], chosen: &str, on_choose: impl Fn(&str) + 'static) -> gtk::Box {
    let track = classes(gtk::Box::new(gtk::Orientation::Horizontal, 2), &["segmented"]);
    track.set_homogeneous(true);
    let on_choose = Rc::new(on_choose);
    for &label in options {
        let b = classes(gtk::Button::with_label(label), &["segment"]);
        b.set_hexpand(true);
        let (on_choose, label) = (on_choose.clone(), label.to_string());
        b.connect_clicked(move |b| {
            if let Some(track) = b.parent().and_downcast::<gtk::Box>() {
                segmented_choose(&track, &label);
            }
            on_choose(&label);
        });
        track.append(&b);
    }
    segmented_choose(&track, chosen);
    track
}

/// Mark the option of a segmented control that's labelled label as the chosen one.
pub fn segmented_choose(track: &gtk::Box, label: &str) {
    let mut child = track.first_child();
    while let Some(widget) = child {
        if let Some(b) = widget.downcast_ref::<gtk::Button>() {
            set_on(b, b.label().as_deref() == Some(label));
        }
        child = widget.next_sibling();
    }
}

/// A chip that can be clicked (e.g. a dictation's step, to see what it did); set_on marks it chosen.
pub fn step_chip(label: &str, tooltip: Option<&str>, cb: impl Fn() + 'static) -> gtk::Button {
    let b = classes(gtk::Button::with_label(label), &["chip"]);
    b.set_tooltip_text(tooltip);
    b.set_valign(gtk::Align::Center);
    b.connect_clicked(move |_| cb());
    b
}

/// What one step did to some text: a heading, then after marked up against before (diff_markup); or, if the
/// step rewrote it (word-by-word marks would be unreadable), before and after, one above the other.
pub fn step_card(title: &str, before: &str, after: &str) -> gtk::Box {
    let card = classes(gtk::Box::new(gtk::Orientation::Vertical, 6), &["step"]);
    card.append(&classes(text(title, "caption"), &["label-strong"]));
    let words = Text { wrap: true, selectable: true, ..Text::default() };
    if before == after {
        card.append(&text("Nothing changed.", "small"));
    } else if similarity(before, after) < REWRITE {
        for (label, said, kind) in [("Before", before, "small"), ("After", after, "body")] {
            let heading = text(label, "caption");
            heading.set_margin_top(4);
            card.append(&heading);
            card.append(&text_with(said, kind, words));
        }
    } else {
        let marked = text_with("", "body", words);
        marked.set_markup(&diff_markup(before, after));
        card.append(&marked);
    }
    card
}

pub fn key_badge(key: &str) -> gtk::Label {
    let badge = classes(gtk::Label::new(Some(&key.to_uppercase())), &["key"]);
    badge.set_valign(gtk::Align::Center);
    badge
}

pub fn hairline(vertical: bool) -> gtk::Box {
    let line = classes(gtk::Box::new(gtk::Orientation::Horizontal, 0), &["hairline"]);
    line.set_hexpand(!vertical);
    line.set_vexpand(vertical);
    line
}

pub fn group_header(label: &str) -> gtk::Label {
    text(label, "group-header")
}

/// A labelled input: the label is above widget, help under it.
pub fn field(label: &str, widget: &impl IsA<gtk::Widget>, help: Option<&str>) -> gtk::Box {
    let column = gtk::Box::new(gtk::Orientation::Vertical, 6);
    column.set_widget_name(&format!("field:{label}")); // (how the tests find an input: by the label above it)
    column.append(&text(label, "field-label"));
    column.append(widget);
    if let Some(help) = help {
        column.append(&classes(text_with(help, "small", Text { wrap: true, ..Text::default() }), &["field-help"]));
    }
    column
}

/// Title and description at left, the control at right.
pub fn setting_row(title: &str, description: Option<&str>, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = classes(gtk::Box::new(gtk::Orientation::Horizontal, 16), &["setting"]);
    let words = gtk::Box::new(gtk::Orientation::Vertical, 2);
    words.set_hexpand(true);
    words.set_valign(gtk::Align::Center);
    words.append(&text(title, "body"));
    if let Some(description) = description {
        words.append(&text_with(description, "small", Text { wrap: true, max_chars: 60, ..Text::default() }));
    }
    row.append(&words);
    control.set_valign(gtk::Align::Center);
    row.append(control);
    row
}

/// For a page with nothing on it yet: a 32 px icon, one sentence and a hint of what to do, centred.
pub fn empty_state(icon: &str, sentence: &str, hint: Option<&str>) -> gtk::Box {
    let column = classes(gtk::Box::new(gtk::Orientation::Vertical, 8), &["empty-state"]);
    column.set_halign(gtk::Align::Center);
    column.set_valign(gtk::Align::Center);
    column.set_vexpand(true);
    column.append(&classes(Icon::new(icon, 32), &["faint"]));
    let centred = Text { xalign: 0.5, wrap: true, max_chars: 50, ..Text::default() };
    column.append(&classes(text_with(sentence, "body", centred), &["muted"]));
    if let Some(hint) = hint {
        column.append(&classes(text_with(hint, "small", centred), &["faint"]));
    }
    column
}

pub fn warning_strip(message: &str) -> gtk::Box {
    let strip = classes(gtk::Box::new(gtk::Orientation::Horizontal, 8), &["warning-strip"]);
    strip.append(&Icon::new("warning", 16));
    let words = gtk::Label::builder().label(message).xalign(0.0).wrap(true).max_width_chars(40).hexpand(true).build();
    strip.append(&words);
    strip
}

/// ● Recording · 12:34: a pill with a recording (or paused) dot. status_pill_set changes what it says.
pub fn status_pill(label: &str, paused: bool) -> gtk::Box {
    let pill = classes(gtk::Box::new(gtk::Orientation::Horizontal, 6), &["pill"]);
    let dot = classes(gtk::Box::new(gtk::Orientation::Horizontal, 0), &["status-dot"]);
    dot.set_valign(gtk::Align::Center);
    pill.append(&dot);
    pill.append(&classes(gtk::Label::new(None), &["tabular"]));
    status_pill_set(&pill, label, paused);
    pill
}

pub fn status_pill_set(pill: &gtk::Box, label: &str, paused: bool) {
    if let Some(dot) = pill.first_child() {
        if paused { dot.add_css_class("paused") } else { dot.remove_css_class("paused") }
    }
    if let Some(words) = pill.last_child().and_downcast::<gtk::Label>() {
        words.set_text(label);
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Clamp {
        pub maximum: Cell<i32>,
        pub child: RefCell<Option<gtk::Widget>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Clamp {
        const NAME: &'static str = "DictateClamp";
        type Type = super::Clamp;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Clamp {
        fn dispose(&self) {
            if let Some(child) = self.child.take() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Clamp {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let child = self.child.borrow();
            let Some(child) = child.as_ref() else { return (0, 0, -1, -1) };
            let (least, natural, ..) = child.measure(gtk::Orientation::Horizontal, -1);
            if orientation == gtk::Orientation::Horizontal {
                return (least, least.max(natural.min(self.maximum.get())), -1, -1);
            }
            let width = if for_size < 0 { -1 } else { for_size.min(self.maximum.get()).max(least) };
            let (least, natural, ..) = child.measure(gtk::Orientation::Vertical, width);
            (least, natural, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let child = self.child.borrow();
            let Some(child) = child.as_ref() else { return };
            let least = child.measure(gtk::Orientation::Horizontal, -1).0;
            let across = width.min(self.maximum.get()).max(least);
            let room = gtk::Allocation::new(((width - across) / 2).max(0), 0, across.min(width).max(least), height);
            child.size_allocate(&room, baseline);
        }
    }
}

glib::wrapper! {
    /// Its child at most maximum px wide, centred in whatever room there is; narrower if there's less (down to
    /// what the child needs). So a page reads well in a wide window and still fits a narrow one.
    pub struct Clamp(ObjectSubclass<imp::Clamp>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Clamp {
    pub fn new(child: &impl IsA<gtk::Widget>, maximum: i32) -> Self {
        let clamp: Self = glib::Object::builder().build();
        clamp.set_hexpand(true);
        clamp.imp().maximum.set(maximum);
        child.set_parent(&clamp);
        clamp.imp().child.replace(Some(child.clone().upcast()));
        clamp
    }
}

/// child in a scrolled window that scrolls down (and across, with h).
pub fn scrolled(child: &impl IsA<gtk::Widget>, h: bool) -> gtk::ScrolledWindow {
    let across = if h { gtk::PolicyType::Automatic } else { gtk::PolicyType::Never };
    gtk::ScrolledWindow::builder().hscrollbar_policy(across).vexpand(true).hexpand(true).child(child).build()
}

// --- drawing text in cairo (the capsule) ---
/// A Pango layout of words in a type style, for drawing with cairo (draw_layout): the layout, its width and
/// its height. tabular: figures all one width, for numbers that change.
pub fn layout(cr: &cairo::Context, words: &str, kind: &str, tabular: bool) -> (pango::Layout, i32, i32) {
    let lay = pangocairo::functions::create_layout(cr);
    let (size, weight) = type_style(kind);
    let mut font = pango::FontDescription::new();
    font.set_family("Inter,Noto Sans,Cantarell,sans-serif");
    font.set_absolute_size(f64::from(size * pango::SCALE));
    font.set_weight(if weight >= 600 { pango::Weight::Semibold } else { pango::Weight::Normal });
    lay.set_font_description(Some(&font));
    if tabular {
        let attrs = pango::AttrList::new();
        attrs.insert(pango::AttrFontFeatures::new("tnum"));
        lay.set_attributes(Some(&attrs));
    }
    lay.set_text(words);
    let (width, height) = lay.pixel_size();
    (lay, width, height)
}

/// Draw a layout() with its top left corner at (x, y), in a token's colour (or any CSS colour).
pub fn draw_layout(cr: &cairo::Context, lay: &pango::Layout, x: f64, y: f64, colour: &str) {
    source(cr, colour);
    cr.move_to(x, y);
    pangocairo::functions::show_layout(cr, lay);
}

// --- the Dictate window's pages ---
pub fn page_box() -> gtk::Box {
    classes(gtk::Box::new(gtk::Orientation::Vertical, 0), &["page"])
}

/// The page's headline at left, its actions at right (in the order given), a status line (subtitle) under the
/// headline; at most clamp px wide (the page's column), centred.
pub fn page_header(title: &str, actions: &[&gtk::Widget], subtitle: Option<&gtk::Widget>, clamp: Option<i32>) -> gtk::Widget {
    let row = classes(gtk::Box::new(gtk::Orientation::Horizontal, 8), &["page-header"]);
    let words = gtk::Box::new(gtk::Orientation::Vertical, 2);
    words.set_hexpand(true);
    words.append(&text_with(title, "headline", Text { ellipsize: true, ..Text::default() }));
    if let Some(subtitle) = subtitle {
        words.append(subtitle);
    }
    row.append(&words);
    for action in actions {
        action.set_valign(gtk::Align::Center);
        row.append(*action);
    }
    match clamp {
        Some(maximum) => Clamp::new(&row, maximum).upcast(),
        None => row.upcast(),
    }
}

pub fn switch(on: bool, changed: impl Fn(bool) + 'static) -> gtk::Switch {
    let s = gtk::Switch::builder().active(on).build();
    s.connect_active_notify(move |s| changed(s.is_active()));
    s
}

/// A dropdown of options (value, label) with current chosen; changed(value) when another is.
pub fn combo(options: &[(&str, &str)], current: &str, changed: impl Fn(&str) + 'static) -> gtk::DropDown {
    let labels: Vec<&str> = options.iter().map(|(_, label)| *label).collect();
    let values: Vec<String> = options.iter().map(|(value, _)| value.to_string()).collect();
    let c = gtk::DropDown::from_strings(&labels);
    c.set_selected(values.iter().position(|value| value == current).unwrap_or(0) as u32);
    c.connect_selected_notify(move |c| {
        if let Some(value) = values.get(c.selected() as usize) {
            changed(value);
        }
    });
    c
}
