//! `dictate --gallery out.png`: one window with every component of the design system in it, saved as a picture,
//! to check the design by eye against docs/design/DESIGN.md (`--light` for the light scheme). Then it shows a
//! real toast and a real HUD, and says where they went and whether the toast left the keyboard's focus alone
//! (tests/test_gtk4_design.py reads that).
use std::path::{Path, PathBuf};
use std::time::Duration;

use gtk::prelude::*;
use gtk::{glib, graphene};

use crate::design::{self, Btn, Hud, Icon, Kind, Text, Toast, classes, text, text_with};
use crate::xwin;

const HEARD: &str = "so I think we should like move the the Tuesday stand up to ten thirty because uh half the team \
                     is in the other time zone sorry Tuesday's stand up not every day";
const CLEANED: &str = "So I think we should move the Tuesday stand up to ten thirty because half the team is in the \
                       other time zone.";
const REWRITTEN: &str = "Proposal: Tuesday's meeting moves to 10:30. Reason: time zones.";

/// Show the gallery, save its picture to out, try a toast and a HUD, and quit.
pub fn run(app: &gtk::Application, out: PathBuf) {
    let window = gtk::ApplicationWindow::builder().application(app).title("Dictate design gallery").build();
    window.set_default_size(1240, 760);
    window.add_css_class("dictate");
    let content = build();
    window.set_child(Some(&design::scrolled(&content, true))); // (the picture is of all of it, scrolled or not)
    window.present();
    let app = app.clone();
    // (once it's laid out and the hover colours have settled)
    glib::timeout_add_local_once(Duration::from_millis(800), move || {
        match save(&window, &content, &out) {
            Ok(()) => println!("{}", out.display()),
            Err(why) => eprintln!("gallery: {why}"),
        }
        let toast = Toast::new("Copied, not pasted", (600, 40, 36, 36)).body("Press Ctrl+V where you want it.").icon("copy").show();
        glib::timeout_add_local_once(Duration::from_millis(600), move || {
            let at = toast.window().and_then(|win| xwin::position(&win));
            println!("toast at {at:?}, open {}, the gallery kept the focus {}", toast.is_open(), window.is_active());
            toast.close();
            let hud = Hud::new("Delete this dictation?", Hud::WIDTH, None, false);
            hud.heading("Delete this dictation?", None, false);
            hud.buttons(&[&design::button("Cancel", Kind::Secondary, || ()), &design::button("Delete", Kind::Danger, || ())]);
            hud.show(None);
            glib::timeout_add_local_once(Duration::from_millis(600), move || {
                println!("hud at {:?}, {} by {}, open {}", xwin::position(&hud.win), hud.win.width(), hud.win.height(), hud.is_open());
                hud.close();
                app.quit();
            });
        });
    });
}

/// A picture of all of content, drawn by the window's own renderer.
fn save(window: &gtk::ApplicationWindow, content: &gtk::Box, out: &Path) -> Result<(), String> {
    let (width, height) = (content.width() as f32, content.height() as f32);
    let snapshot = gtk::Snapshot::new();
    gtk::WidgetPaintable::new(Some(content)).snapshot(&snapshot, width.into(), height.into());
    let node = snapshot.to_node().ok_or("nothing was drawn")?;
    let renderer = window.renderer().ok_or("the window has no renderer")?;
    let texture = renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, width, height)));
    texture.save_to_png(out).map_err(|why| why.to_string())
}

/// Look hovered, focused and so on without a pointer or a keyboard.
fn state<W: IsA<gtk::Widget>>(widget: W, flags: gtk::StateFlags) -> W {
    widget.set_state_flags(flags, false);
    widget
}

fn row(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

fn column(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

/// A titled part of the gallery: what's put in the box it returns is under the title.
fn section(into: &gtk::Box, title: &str) -> gtk::Box {
    let heading = text(title, "title");
    heading.set_margin_top(28);
    heading.set_margin_bottom(4);
    into.append(&heading);
    let part = column(8);
    into.append(&part);
    part
}

/// widgets side by side, each as big as it wants to be, with a caption before them.
fn line(into: &gtk::Box, caption: &str, widgets: &[&gtk::Widget]) {
    let across = row(8);
    let label = text(caption, "caption");
    label.set_width_request(56);
    across.append(&label);
    for widget in widgets {
        widget.set_valign(gtk::Align::Center);
        widget.set_halign(gtk::Align::Start);
        across.append(*widget);
    }
    into.append(&across);
}

/// A list item as the pages build them: text first with a caption meta line over it, its actions at the right.
fn row_item(meta: &str, chips: &[&gtk::Widget], words: &str) -> gtk::Box {
    let item = classes(row(8), &["row-item"]);
    let said = column(4);
    said.set_hexpand(true);
    let top = row(6);
    top.append(&text(meta, "caption"));
    for chip in chips {
        top.append(*chip);
    }
    said.append(&top);
    said.append(&text_with(words, "body", Text { wrap: true, ..Text::default() }));
    item.append(&said);
    let actions = classes(row(2), &["actions"]);
    actions.set_valign(gtk::Align::Start);
    actions.append(&design::icon_button("play", "Play", false, || ()));
    actions.append(&design::icon_button("copy", "Copy", false, || ()));
    actions.append(&design::icon_button("trash", "Delete", true, || ()));
    item.append(&actions);
    item
}

fn build() -> gtk::Box {
    let hover = gtk::StateFlags::PRELIGHT;
    let focus = gtk::StateFlags::FOCUSED | gtk::StateFlags::FOCUS_VISIBLE | gtk::StateFlags::FOCUS_WITHIN;
    let page = design::page_box();
    let bar = gtk::HeaderBar::new();
    bar.set_title_widget(Some(&text("Dictate", "title")));
    page.append(&bar);
    let pill = design::status_pill("Recording · 12:34", false);
    pill.set_halign(gtk::Align::Start);
    let open = design::button_with("Open folder", Kind::Quiet, Btn { icon: Some("folder"), ..Btn::default() }, || ());
    let new = design::button_with("New refinement…", Kind::Primary, Btn { icon: Some("plus"), ..Btn::default() }, || ());
    page.append(&design::page_header("Design gallery", &[open.upcast_ref(), new.upcast_ref()], Some(pill.upcast_ref()), None));
    let columns = row(48);
    columns.set_margin_start(24);
    columns.set_margin_end(24);
    columns.set_margin_bottom(24);
    page.append(&columns);
    let (left, right) = (column(0), column(0));
    left.set_width_request(560);
    right.set_width_request(560);
    columns.append(&left);
    columns.append(&right);

    let part = section(&left, "Type");
    for (kind, sample) in [
        ("headline", "Headline 20, page titles"), ("title", "Title 15, section and card titles"),
        ("body", "Body 13, everything by default"), ("strong", "Body strong 13, names and the selected item"),
        ("small", "Small 12, secondary text and descriptions"), ("caption", "Caption 11, timestamps and meta lines"),
    ] {
        part.append(&text(sample, kind));
    }
    let timer = classes(text("Tabular figures 12:34 · 11:11", "body"), &["tabular"]);
    let (accent, danger, warning) = (text("accent", "body"), text("danger", "body"), text("warning", "body"));
    accent.add_css_class("accent-text");
    danger.add_css_class("danger-text");
    warning.add_css_class("warning-text");
    line(&part, "", &[timer.upcast_ref(), accent.upcast_ref(), danger.upcast_ref(), warning.upcast_ref()]);

    let part = section(&left, "Buttons");
    let kinds = |flags: gtk::StateFlags| -> Vec<gtk::Widget> {
        let primary = design::button_with("Paste as is", Kind::Primary, Btn { keyhint: Some("Enter"), ..Btn::default() }, || ());
        let quiet = design::button_with("New refinement…", Kind::Quiet, Btn { icon: Some("plus"), ..Btn::default() }, || ());
        let made = [
            primary, design::button("Keep going", Kind::Secondary, || ()), quiet,
            design::button("Clear all…", Kind::Danger, || ()),
            design::button_with("Undo", Kind::Secondary, Btn { small: true, ..Btn::default() }, || ()),
        ];
        made.into_iter().map(|b| state(b, flags).upcast()).collect()
    };
    for (caption, flags) in [("Rest", gtk::StateFlags::NORMAL), ("Hover", hover), ("Focus", focus)] {
        let made = kinds(flags);
        line(&part, caption, &made.iter().collect::<Vec<_>>());
    }
    let off = design::button("Stop now", Kind::Primary, || ());
    let off2 = design::button("Keep going", Kind::Secondary, || ());
    off.set_sensitive(false);
    off2.set_sensitive(false);
    line(&part, "Disabled", &[off.upcast_ref(), off2.upcast_ref()]);
    let on = design::icon_button("play", "Play", false, || ());
    design::set_on(&on, true);
    let icons: Vec<gtk::Widget> = vec![
        design::icon_button("copy", "Copy", false, || ()).upcast(),
        design::icon_button("play", "Play", false, || ()).upcast(),
        design::icon_button("trash", "Delete", true, || ()).upcast(),
        state(design::icon_button("copy", "Copy", false, || ()), hover).upcast(),
        state(design::icon_button("trash", "Delete", true, || ()), hover).upcast(),
        on.upcast(),
        state(design::icon_button("undo", "The original text", false, || ()), focus).upcast(),
    ];
    line(&part, "Icon", &icons.iter().collect::<Vec<_>>());

    let part = section(&left, "Chips, key badges, pills");
    let chosen = design::step_chip("Cleanup", None, || ());
    design::set_on(&chosen, true);
    let chips: Vec<gtk::Widget> = vec![
        design::chip("Slack", false).upcast(), design::chip("Cleanup", true).upcast(),
        design::step_chip("Raw transcript", Some("What this step changed"), || ()).upcast(),
        state(design::step_chip("AI agent", None, || ()), hover).upcast(), chosen.upcast(),
    ];
    line(&part, "Chip", &chips.iter().collect::<Vec<_>>());
    let keys: Vec<gtk::Widget> = ["s", "w", "Esc", "Ctrl"].iter().map(|key| design::key_badge(key).upcast()).collect();
    line(&part, "Key", &keys.iter().collect::<Vec<_>>());
    let pills = [design::status_pill("Recording · 12:34", false), design::status_pill("Paused · 03:07", true)];
    line(&part, "Pill", &[pills[0].upcast_ref(), pills[1].upcast_ref()]);

    let part = section(&left, "Segmented control");
    let two = design::segmented(&["Topics", "Summary"], "Topics", |_| ());
    let three = design::segmented(&["Day", "Week", "Month"], "Week", |_| ());
    line(&part, "", &[two.upcast_ref(), three.upcast_ref()]);

    let part = section(&left, "Step card");
    part.append(&design::step_card("What cleanup changed", HEARD, CLEANED));
    part.append(&design::step_card("What Email changed", HEARD, REWRITTEN));
    part.append(&design::step_card("What Slack changed", CLEANED, CLEANED));

    let part = section(&left, "Rows");
    part.set_spacing(0);
    part.append(&design::group_header("Today"));
    let cleanup = design::step_chip("Cleanup", None, || ());
    let slack = design::step_chip("Slack", None, || ());
    part.append(&row_item("15:48 · Slack", &[cleanup.upcast_ref(), slack.upcast_ref()], CLEANED));
    let raw = design::chip("Raw transcript", false);
    part.append(&state(row_item("15:22 · firefox (hovered)", &[raw.upcast_ref()], "running about ten minutes late sorry"), hover));
    part.append(&design::group_header("Yesterday"));
    part.append(&row_item("14:05 · other computer", &[], "Run the tests with `pytest -k login` and tell me what fails."));

    let part = section(&left, "Sidebar");
    let sidebar = classes(column(0), &["sidebar"]);
    sidebar.set_width_request(200);
    sidebar.set_halign(gtk::Align::Start);
    let name = text("Dictate", "app-name");
    name.set_margin_top(12);
    sidebar.append(&name);
    let nav = classes(gtk::ListBox::new(), &["nav"]);
    for (icon, label) in [("history", "Dictations"), ("transcript", "Transcripts"), ("refinements", "Refinements"), ("voices", "Voices"), ("settings", "Settings")] {
        let item = row(10);
        item.append(&Icon::new(icon, 16));
        item.append(&gtk::Label::new(Some(label)));
        nav.append(&item);
    }
    nav.select_row(nav.row_at_index(0).as_ref());
    if let Some(hovered) = nav.row_at_index(2) {
        state(hovered, hover);
    }
    nav.set_margin_bottom(12);
    sidebar.append(&nav);
    part.append(&sidebar);

    let part = section(&right, "Fields");
    let entry = gtk::Entry::builder().placeholder_text("A name for this refinement").build();
    part.append(&design::field("Name", &entry, Some("Shown in the picker and on a dictation's chip.")));
    let focused = state(gtk::Entry::builder().text("Slack").build(), focus);
    part.append(&design::field("Name (focused)", &focused, None));
    let search = gtk::SearchEntry::builder().placeholder_text("Search").build();
    part.append(&design::field("Search", &search, None));

    let part = section(&right, "Setting rows");
    part.set_spacing(0);
    part.append(&design::setting_row(
        "Refine text",
        Some("Cleanup, then the refinement for the app you're dictating into (or the default), with a local model."),
        &design::switch(true, |_| ()),
    ));
    part.append(&design::hairline(false));
    part.append(&design::setting_row("Run at startup", None, &design::switch(false, |_| ())));
    part.append(&design::hairline(false));
    let kept = design::combo(&[("1d", "1 day"), ("1w", "1 week"), ("forever", "Until you delete them")], "1w", |_| ());
    part.append(&design::setting_row(
        "Keep dictation recordings", Some("How long each dictation's audio is kept, to play back from Dictations."), &kept,
    ));
    part.append(&design::hairline(false));
    let check = gtk::CheckButton::builder().active(true).build();
    part.append(&design::setting_row("Share with Claude Code", Some("A checked box, hovered dropdown:"), &check));
    part.append(&design::hairline(false));
    let hovered = state(design::combo(&[("a", "Type the text there")], "a", |_| ()), hover);
    part.append(&design::setting_row("When it has the keyboard", None, &hovered));

    let part = section(&right, "Warning strip");
    part.append(&design::warning_strip("The microphone is muted: nothing you say is heard until you unmute it."));

    let part = section(&right, "Empty state");
    let empty = design::empty_state("history", "Nothing dictated yet.", Some("Hold Ctrl+Win and speak."));
    empty.set_vexpand(false);
    part.append(&empty);

    let part = section(&right, "Icons");
    for (class, names) in [("muted", &design::ICONS[..12]), ("muted", &design::ICONS[12..]), ("", &design::ICONS[..12]), ("accent-text", &design::ICONS[12..])] {
        let icons = classes(row(16), &[class]);
        for name in names {
            let icon = Icon::new(name, 16);
            icon.set_tooltip_text(Some(name));
            icons.append(&icon);
        }
        part.append(&icons);
    }
    let big = classes(row(16), &["faint"]);
    for name in ["mic", "history", "settings", "warning"] {
        big.append(&Icon::new(name, 32));
    }
    part.append(&big);
    let app_icons = row(12);
    for px in design::ICON_SIZES.iter().filter(|&&px| px <= 128) {
        let picture = gtk::Image::from_paintable(design::app_icon(*px).as_ref());
        picture.set_pixel_size(*px);
        picture.set_valign(gtk::Align::End);
        app_icons.append(&picture);
    }
    part.append(&app_icons);

    let part = section(&right, "Topic colours");
    let topics = row(8);
    for n in 0..8 {
        let topic = classes(text(&format!("Topic {n}"), "caption"), &[&format!("topic-edge-{n}"), &format!("topic-text-{n}"), "label-strong"]);
        topics.append(&topic);
    }
    part.append(&topics);

    let part = section(&right, "HUD card");
    part.set_spacing(0);
    let hud = Hud::new("Still transcribing", 340, None, true);
    hud.heading("Still transcribing", Some("warning"), true);
    let said = "Closing the window doesn't stop it: everything said through this computer's speakers and microphone is still being written down.";
    hud.card.append(&text_with(said, "body", Text { wrap: true, max_chars: 40, ..Text::default() }));
    hud.buttons(&[&design::button("Keep going", Kind::Secondary, || ()), &design::button("Stop now", Kind::Primary, || ())]);
    take(&hud.win, &part);
    let picker = Hud::new("Pick a refinement", 340, None, false);
    picker.heading("Pick a refinement", Some("refinements"), false);
    let quote = text_with("So for the release, we need to fix the login bug.", "body", Text { wrap: true, max_chars: 40, ..Text::default() });
    picker.card.append(&classes(quote, &["quote"]));
    for (n, (key, label)) in [("s", "Slack"), ("e", "Email")].into_iter().enumerate() {
        let choice = classes(gtk::Button::new(), &["choice"]);
        let inside = row(12);
        inside.append(&design::key_badge(key));
        inside.append(&text(label, "body"));
        choice.set_child(Some(&inside));
        picker.card.append(&if n == 1 { state(choice, hover) } else { choice });
    }
    picker.card.append(&gtk::Entry::builder().placeholder_text("A field in a HUD").build());
    let paste = design::button_with("Paste as is", Kind::Primary, Btn { keyhint: Some("Enter"), ..Btn::default() }, || ());
    picker.buttons(&[&design::button("New refinement…", Kind::Quiet, || ()), &paste]);
    take(&picker.win, &part);

    let part = section(&right, "Toast");
    part.set_spacing(0);
    let notice = Toast::new("Copied, not pasted", (600, 40, 36, 36)).body("Press Ctrl+V where you want it.").icon("copy").build();
    let asks = Toast::new("The microphone is muted", (1100, 700, 36, 36))
        .body("Nothing you say is heard until you unmute it: this toast asks, so it stays until answered.")
        .icon("warning")
        .warning(true)
        .button("Not now", Kind::Quiet, || ())
        .button("Unmute", Kind::Primary, || ())
        .build();
    for toast in [notice, asks] {
        if let Some(win) = toast.window() {
            take(&win, &part);
        }
    }
    page
}

/// Move a HUD window's content into the gallery (and be done with the window).
fn take(win: &gtk::Window, into: &gtk::Box) {
    if let Some(whole) = win.child() {
        win.set_child(None::<&gtk::Widget>);
        whole.set_halign(gtk::Align::Start);
        into.append(&whole);
    }
    win.destroy();
}
