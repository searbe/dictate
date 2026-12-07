//! The capsule: Dictate's one always-present control (docs/design/DESIGN.md, "The capsule"). A 36 px dot while
//! idle; while you dictate it grows into a capsule with a recording dot, a live level meter and a timer; while
//! the model works, the meter dims and three dots pulse; while a call is transcribed, it shows a recording dot,
//! how long it's been going and the topic now.
//!
//! It's drawn in cairo inside one fixed, transparent window (resizing a window every frame jitters under
//! XWayland), growing away from the nearer screen edge; only the capsule's own shape takes clicks, the rest
//! passes through. It can be dragged anywhere; the app is told about clicks (interact()) and tells the capsule
//! what's happening (update()).
use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::io::{Read, Seek, SeekFrom};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use dictate_core::session::Session;
use dictate_core::transcripts;
use gtk::prelude::*;
use gtk::{cairo, gdk, glib};

use crate::design as d;
use crate::xwin;

pub const H: f64 = 36.0; // the capsule's height,
pub const DOT: f64 = 36.0; // and the idle dot's size
pub const PAD: f64 = 10.0; // around the capsule, for its shadow
pub const W: f64 = 280.0; // the window: room for the widest capsule
const BARS: usize = 11;
const BAR_W: f64 = 3.0;
const BAR_GAP: f64 = 2.0;
const PROFILE: [f64; BARS] = [0.35, 0.5, 0.65, 0.8, 0.92, 1.0, 0.92, 0.8, 0.65, 0.5, 0.35]; // the middle bars taller
const GLYPH: f64 = 12.0; // px: the icons of what it's at, while it works
const GLYPH_GAP: f64 = 6.0; // between the dots and them
const DRAG: f64 = 3.0; // px the pointer moves with the button down before it's a drag, not a click
const SETTLE: Duration = Duration::from_millis(500); // after the last move before it counts as put down

/// How loud the last 50 ms of a WAV being recorded are, 0-1 (roughly -55 to -15 dBFS).
pub fn wav_level(path: &std::path::Path) -> f64 {
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let size = file.metadata()?.len();
        if size < 44 + 1600 {
            return Ok(Vec::new());
        }
        file.seek(SeekFrom::Start((size - 1600).max(44) / 2 * 2))?;
        let mut data = Vec::new();
        file.take(1600).read_to_end(&mut data)?;
        Ok(data)
    };
    let data = read().unwrap_or_default();
    let samples: Vec<f64> = data.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f64 / 32768.0).collect();
    if samples.is_empty() {
        return 0.0;
    }
    let rms = (samples.iter().map(|x| x * x).sum::<f64>() / samples.len() as f64).sqrt();
    ((20.0 * rms.max(1e-6).log10() + 55.0) / 40.0).clamp(0.0, 1.0)
}

/// What Dictate's doing, as the capsule and the tray icon show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    /// Dictating.
    Rec,
    /// The model's working.
    Busy,
}

/// The call being transcribed, as much of it as the icons show.
#[derive(Clone, Default, PartialEq)]
pub struct Call {
    pub paused: bool,
    pub words: String, // how long it's been going, and the topic now
}

impl Call {
    pub fn of(session: &Session) -> Self {
        let (clock, topics) = (transcripts::clock(session.now()), session.topics());
        let words = topics.current().map_or(clock.clone(), |topic| format!("{clock} · {topic}"));
        Self { paused: session.paused(), words }
    }
}

struct Look {
    state: State,
    call: Option<Call>,
    since: Option<SystemTime>, // when the dictation started
    hovered: bool,
    flashing: bool, // the paused dot lit up (see flash)
    waiting: bool,  // a stopped call's final pass is waiting for the GPU: a sand timer, not the mic
    anchor_left: bool,
    width: f64,
    start_width: f64,
    target: f64,
    morph_at: Instant,
    loud: f64,
    step: Option<Steps>, // while it works: what at, after the three dots
}

/// What the capsule shows of a dictation being worked on, after its three dots: the step's icon (transcript:
/// transcribing the rest; hourglass: waiting for the language model to load; tidy: cleanup; refinements: a
/// refinement), and where the model runs (gpu or cpu), for the steps that use it.
#[derive(Clone, PartialEq, Debug)]
pub struct Steps {
    pub icon: &'static str,
    pub place: Option<&'static str>,
}

pub struct Capsule {
    pub win: gtk::Window,
    area: gtk::DrawingArea,
    look: RefCell<Look>,
    session: RefCell<Option<Arc<Session>>>,
    level: RefCell<Box<dyn Fn() -> f64>>,
    t0: Instant,
    ticking: RefCell<Option<glib::SourceId>>,
    on_settled: RefCell<Box<dyn Fn()>>,
}

impl Capsule {
    pub fn new() -> Rc<Self> {
        let win = gtk::Window::builder().decorated(false).resizable(false).title("Dictate capsule").build();
        win.add_css_class("capsule-window");
        let area = gtk::DrawingArea::builder().content_width(W as i32).content_height((H + 2.0 * PAD) as i32).build();
        win.set_child(Some(&d::grayscale(area.clone())));
        let now = Instant::now();
        let capsule = Rc::new(Self {
            win,
            area,
            look: RefCell::new(Look {
                state: State::Idle,
                call: None,
                since: None,
                hovered: false,
                flashing: false,
                waiting: false,
                anchor_left: true,
                width: DOT,
                start_width: DOT,
                target: DOT,
                morph_at: now,
                loud: 0.0,
                step: None,
            }),
            session: RefCell::new(None),
            level: RefCell::new(Box::new(|| 0.0)),
            t0: now,
            ticking: RefCell::new(None),
            on_settled: RefCell::new(Box::new(|| {})),
        });
        let drawn = Rc::downgrade(&capsule);
        capsule.area.set_draw_func(move |_, cr, _, _| {
            if let Some(capsule) = drawn.upgrade() {
                capsule.draw(cr, true);
            }
        });
        let shaped = Rc::downgrade(&capsule);
        capsule.win.connect_map(move |win| {
            xwin::keep_above(win, true, true);
            if let Some(capsule) = shaped.upgrade() {
                capsule.shape();
            }
        });
        let redrawn = Rc::downgrade(&capsule);
        d::on_scheme(move || {
            if let Some(capsule) = redrawn.upgrade() {
                capsule.area.queue_draw();
            }
        });
        capsule
    }

    // --- what it shows ---
    /// Light the paused dot up (on) or not: flashed on and off to draw attention to something.
    pub fn flash(&self, on: bool) {
        self.look.borrow_mut().flashing = on;
        self.area.queue_draw();
    }

    pub fn flashing(&self) -> bool {
        self.look.borrow().flashing
    }

    pub fn waiting(&self) -> bool {
        self.look.borrow().waiting
    }

    pub fn set_waiting(&self, waiting: bool) {
        if std::mem::replace(&mut self.look.borrow_mut().waiting, waiting) != waiting {
            self.area.queue_draw();
        }
    }

    /// What's happening: session, the call being transcribed, if one is; since, when the dictation started;
    /// level(): the microphone's loudness now.
    pub fn update(self: &Rc<Self>, state: State, session: Option<Arc<Session>>, since: Option<SystemTime>, level: Option<Box<dyn Fn() -> f64>>) {
        {
            let mut look = self.look.borrow_mut();
            (look.state, look.since) = (state, since);
            look.call = session.as_deref().map(Call::of);
        }
        *self.session.borrow_mut() = session;
        if let Some(level) = level {
            *self.level.borrow_mut() = level;
        }
        self.retarget();
        self.tick_on();
    }

    fn retarget(&self) {
        let target = self.wanted();
        let mut look = self.look.borrow_mut();
        if (target - look.target).abs() > 0.5 {
            (look.start_width, look.target, look.morph_at) = (look.width, target, Instant::now());
            if !d::animations() {
                look.width = target;
            }
            drop(look);
            self.shape();
        }
    }

    /// The capsule's width for what it's showing now.
    fn wanted(&self) -> f64 {
        let look = self.look.borrow();
        if look.state != State::Idle {
            let bars = 12.0 + 8.0 + 8.0 + BARS as f64 * BAR_W + (BARS - 1) as f64 * BAR_GAP + 10.0;
            let after = match &look.step {
                // the dots, then the step's icon and (maybe) where
                Some(step) if look.state == State::Busy => 24.0 + GLYPH_GAP + GLYPH + step.place.map_or(0.0, |_| 3.0 + GLYPH),
                _ => measure("0:00"),
            };
            return bars + after.max(measure("0:00")) + 14.0;
        }
        match &look.call {
            Some(call) => (16.0 + 8.0 + 8.0 + measure(&call.words) + 16.0).min(W - 2.0 * PAD),
            None => DOT,
        }
    }

    /// Redraw every frame while something moves (a morph, the meter, the pulse), every second while a call's
    /// timer runs, and not at all while idle.
    fn tick_on(self: &Rc<Self>) {
        let look = self.look.borrow();
        let moving = look.state != State::Idle || look.call.is_some() || look.width != look.target;
        if self.ticking.borrow().is_none() && moving {
            drop(look);
            self.tick_in(Duration::from_millis(16));
        }
    }

    fn tick_in(self: &Rc<Self>, after: Duration) {
        let capsule = Rc::downgrade(self);
        let source = glib::timeout_add_local_once(after, move || {
            if let Some(capsule) = capsule.upgrade() {
                capsule.ticking.borrow_mut().take();
                capsule.tick();
            }
        });
        *self.ticking.borrow_mut() = Some(source);
    }

    fn tick(self: &Rc<Self>) {
        let now = Instant::now();
        let reshape = {
            let mut look = self.look.borrow_mut();
            let morphing = look.width != look.target;
            if morphing {
                let p = (now - look.morph_at).as_secs_f64() / d::MORPH;
                look.width = if p >= 1.0 { look.target } else { look.start_width + (look.target - look.start_width) * d::ease(p) };
            }
            if look.state == State::Rec {
                let level = (self.level.borrow())();
                look.loud = if level > look.loud { level } else { look.loud * 0.85 + level * 0.15 }; // quick to rise, slow to fall
            }
            morphing
        };
        if reshape {
            self.shape();
        }
        let call = self.session.borrow().as_deref().map(Call::of);
        if call.is_some() && self.look.borrow().state == State::Idle {
            self.look.borrow_mut().call = call;
            self.retarget(); // the timer's text grows
        }
        self.area.queue_draw();
        let look = self.look.borrow();
        if look.width != look.target || look.state != State::Idle {
            drop(look);
            self.tick_in(Duration::from_millis(16));
        } else if look.call.is_some() {
            drop(look);
            let into_second = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |t| t.subsec_millis());
            self.tick_in(Duration::from_millis(1000 - into_second as u64 % 1000)); // once a second is enough for a timer
        }
    }

    // --- moving it, and clicks on it ---
    /// Take the window's events: drag to move it (on_settled() once it's been put down), click it (on_click()),
    /// or right-click it (on_menu()).
    pub fn interact(self: &Rc<Self>, on_click: impl Fn() + 'static, on_menu: impl Fn() + 'static, on_settled: impl Fn() + 'static) {
        *self.on_settled.borrow_mut() = Box::new(on_settled);
        let menu = gtk::GestureClick::builder().button(3).build();
        menu.connect_pressed(move |_, _, _, _| on_menu());
        self.area.add_controller(menu);

        let (drag, dragged) = (gtk::GestureDrag::builder().button(1).build(), Rc::new(Cell::new(false)));
        let (started, capsule) = (dragged.clone(), Rc::downgrade(self));
        drag.connect_drag_begin(move |_, _, _| started.set(false));
        let moved = dragged.clone();
        drag.connect_drag_update(move |gesture, dx, dy| {
            let Some(capsule) = capsule.upgrade() else { return };
            if moved.get() || dx.abs().max(dy.abs()) <= DRAG {
                return;
            }
            moved.set(true);
            let (Some(surface), Some(device), Some((x, y))) = (capsule.win.surface(), gesture.device(), gesture.start_point()) else { return };
            if let Ok(toplevel) = surface.downcast::<gdk::Toplevel>() {
                toplevel.begin_move(&device, 1, x, y, gesture.current_event_time());
                capsule.watch_move();
            }
        });
        drag.connect_drag_end(move |_, _, _| {
            if !dragged.get() {
                on_click(); // didn't move: a click
            }
        });
        self.area.add_controller(drag);

        let hover = gtk::EventControllerMotion::new();
        let (over, off) = (Rc::downgrade(self), Rc::downgrade(self));
        hover.connect_enter(move |_, _, _| {
            if let Some(capsule) = over.upgrade() {
                capsule.hover(true);
            }
        });
        hover.connect_leave(move |_| {
            if let Some(capsule) = off.upgrade() {
                capsule.hover(false);
            }
        });
        self.area.add_controller(hover);
    }

    /// While it works: what at (see Steps); None: nothing after the dots.
    pub fn set_step(&self, step: Option<Steps>) {
        let changed = self.look.borrow().step != step;
        if changed {
            self.look.borrow_mut().step = step;
            self.retarget();
            self.area.queue_draw();
        }
    }

    pub fn step(&self) -> Option<Steps> {
        self.look.borrow().step.clone()
    }

    /// What hovering over it says (None: nothing).
    pub fn set_tooltip(&self, words: Option<&str>) {
        if self.area.tooltip_text().as_deref() != words {
            self.area.set_tooltip_text(words);
        }
    }

    pub fn tooltip(&self) -> Option<String> {
        self.area.tooltip_text().map(String::from)
    }

    fn hover(&self, on: bool) {
        self.look.borrow_mut().hovered = on;
        self.area.queue_draw();
    }

    /// While it's being dragged (the window manager moves it, and GTK 4 doesn't say where to): watch where it
    /// is, and once it's stayed put for SETTLE, it's been put down.
    fn watch_move(self: &Rc<Self>) {
        let (capsule, began) = (Rc::downgrade(self), Instant::now());
        let (mut at, mut since) = (xwin::position(&self.win), Instant::now());
        glib::timeout_add_local(Duration::from_millis(50), move || {
            let Some(capsule) = capsule.upgrade() else { return glib::ControlFlow::Break };
            let now = xwin::position(&capsule.win);
            if now != at {
                (at, since) = (now, Instant::now());
            } else if since.elapsed() >= SETTLE && (since > began || began.elapsed() > Duration::from_secs(3)) {
                capsule.settle(); // grow away from the nearer edge,
                (capsule.on_settled.borrow())(); // and say where it is now
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }

    // --- where it is ---
    /// Put it where it was left: the window at pos, its dot at the anchor end. (Before it's shown.)
    pub fn place(&self, pos: (i32, i32), anchor: &str) {
        self.look.borrow_mut().anchor_left = anchor != "right";
        WidgetExt::realize(&self.win);
        xwin::hints(&self.win, "UTILITY", true, true);
        xwin::move_to(&self.win, pos.0, pos.1);
    }

    pub fn position(&self) -> (i32, i32) {
        xwin::position(&self.win).unwrap_or((0, 0))
    }

    pub fn anchor(&self) -> &'static str {
        if self.look.borrow().anchor_left { "left" } else { "right" }
    }

    /// Whether it's shown, on one of the screens.
    pub fn on_screen(&self) -> bool {
        if !self.win.is_mapped() {
            return false;
        }
        let (x, y, w, h) = self.dot_rect();
        monitors().iter().any(|area| inside(area, x + w / 2, y + h / 2))
    }

    /// The capsule's x within the window.
    fn left(&self) -> f64 {
        let look = self.look.borrow();
        if look.anchor_left { PAD } else { W - PAD - look.width }
    }

    /// Where the dot (the capsule's fixed end) is on screen.
    pub fn dot_rect(&self) -> d::Rect {
        let (x, y) = self.position();
        let left = if self.look.borrow().anchor_left { PAD } else { W - PAD - DOT };
        (x + left as i32, y + PAD as i32, DOT as i32, H as i32)
    }

    /// Where the whole capsule is on screen now.
    pub fn rect(&self) -> d::Rect {
        let (x, y) = self.position();
        (x + self.left() as i32, y + PAD as i32, self.look.borrow().width as i32, H as i32)
    }

    /// After a move: grow away from the nearer screen edge (the dot stays where it was put).
    fn settle(&self) {
        let ((x, y), (dx, dy, dw, dh)) = (self.position(), self.dot_rect());
        let Some(area) = monitors().into_iter().find(|area| inside(area, dx + dw / 2, dy + dh / 2)) else { return };
        let right = (dx + dw / 2) > area.0 + area.2 / 2;
        if right == self.look.borrow().anchor_left {
            self.look.borrow_mut().anchor_left = !right;
            let shift = (W - 2.0 * PAD - DOT) as i32;
            xwin::move_to(&self.win, if right { x - shift } else { x + shift }, y);
            self.shape();
            self.area.queue_draw();
        }
    }

    /// Only the capsule takes clicks; the rest of the window passes them through.
    fn shape(&self) {
        if let Some(surface) = self.win.surface() {
            let rect = cairo::RectangleInt::new(self.left() as i32, PAD as i32, self.look.borrow().width.ceil() as i32, H as i32);
            surface.set_input_region(Some(&cairo::Region::create_rectangle(&rect)));
        }
    }

    // --- drawing ---
    /// Draw the capsule (on a cleared window, unless not clear: e.g. over a picture of a desktop).
    pub fn draw(&self, cr: &cairo::Context, clear: bool) {
        if clear {
            cr.set_operator(cairo::Operator::Source);
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.0);
            let _ = cr.paint();
            cr.set_operator(cairo::Operator::Over);
        }
        let look = self.look.borrow();
        let (x, y, w) = (if look.anchor_left { PAD } else { W - PAD - look.width }, PAD, look.width);
        let t = self.t0.elapsed().as_secs_f64();
        let fill = |cr: &cairo::Context, colour: gdk::RGBA| {
            cr.set_source_rgba(colour.red() as f64, colour.green() as f64, colour.blue() as f64, colour.alpha() as f64);
            let _ = cr.fill();
        };
        for i in 0..6 {
            // a soft shadow
            let spread = (6 - i) as f64;
            d::round_rect(cr, x - spread / 2.0, y + 3.0 - spread / 2.0 + 1.0, w + spread, H + spread, (H + spread) / 2.0);
            cr.set_source_rgba(0.0, 0.0, 0.0, if d::scheme() == d::Scheme::Dark { 0.035 } else { 0.02 });
            let _ = cr.fill();
        }
        d::round_rect(cr, x + 0.5, y + 0.5, w - 1.0, H - 1.0, (H - 1.0) / 2.0);
        let body = d::rgba_alpha("surface-1", 0.94);
        cr.set_source_rgba(body.red() as f64, body.green() as f64, body.blue() as f64, body.alpha() as f64);
        let _ = cr.fill_preserve();
        let line = d::rgba("line-strong");
        cr.set_source_rgba(line.red() as f64, line.green() as f64, line.blue() as f64, line.alpha() as f64);
        cr.set_line_width(1.0);
        let _ = cr.stroke();
        if look.hovered && look.state == State::Idle {
            d::round_rect(cr, x + 0.5, y + 0.5, w - 1.0, H - 1.0, (H - 1.0) / 2.0);
            fill(cr, d::rgba_alpha("text", 0.05));
        }

        let grown = if look.target > DOT { ((w - DOT) / (look.target - DOT).max(1.0)).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let cy = y + H / 2.0;
        let dot = |cr: &cairo::Context, cx: f64, colour: &str, alpha: f32| {
            cr.arc(cx, cy, 4.0, 0.0, 2.0 * PI);
            fill(cr, d::rgba_alpha(colour, alpha));
        };
        let words = |cr: &cairo::Context, words: &str, x: f64, colour: &str, alpha: f32| {
            let (layout, _, h) = d::layout(cr, words, "caption", true);
            let c = d::rgba_alpha(colour, alpha);
            cr.set_source_rgba(c.red() as f64, c.green() as f64, c.blue() as f64, c.alpha() as f64);
            cr.move_to(x, cy - h as f64 / 2.0);
            pangocairo::functions::show_layout(cr, &layout);
        };
        if look.state != State::Idle {
            let rec = look.state == State::Rec;
            dot(cr, x + 16.0, "record", if rec { 1.0 } else { 0.4 });
            let bx = x + 28.0;
            for (i, profile) in PROFILE.iter().enumerate() {
                let wobble = 0.7 + 0.3 * (t * 7.0 + i as f64 * 1.3).sin();
                let level = if rec { look.loud } else { 0.15 };
                let h = 4.0 + 16.0 * level * profile * wobble;
                d::round_rect(cr, bx + i as f64 * (BAR_W + BAR_GAP), cy - h / 2.0, BAR_W, h, BAR_W / 2.0);
                fill(cr, d::rgba_alpha("text", (if rec { 0.85 } else { 0.3 }) * grown));
            }
            let tx = bx + BARS as f64 * BAR_W + (BARS - 1) as f64 * BAR_GAP + 10.0;
            if rec {
                let seconds = look.since.and_then(|since| since.elapsed().ok()).map_or(0, |gone| gone.as_secs());
                words(cr, &format!("{}:{:02}", seconds / 60, seconds % 60), tx, "text-2", grown);
            } else {
                for k in 0..3 {
                    // three dots, pulsing in turn
                    let a = 0.35 + 0.65 * (0.5 + 0.5 * (t * 2.0 * PI / d::PULSE * 1.5 - k as f64 * 0.9).sin());
                    cr.arc(tx + 4.0 + k as f64 * 8.0, cy, 1.8, 0.0, 2.0 * PI);
                    fill(cr, d::rgba_alpha("text-2", a as f32 * grown));
                }
                // what it's at, and where the model runs: glanced at, not read (the tooltip says it in words)
                if let Some(step) = &look.step {
                    let gx = tx + 24.0 + GLYPH_GAP;
                    let colour = d::rgba_alpha("text-2", grown);
                    d::draw_icon(cr, step.icon, gx, cy - GLYPH / 2.0, GLYPH, &colour);
                    if let Some(place) = step.place {
                        let faint = d::rgba_alpha("text-3", grown);
                        d::draw_icon(cr, place, gx + GLYPH + 3.0, cy - GLYPH / 2.0, GLYPH, &faint);
                    }
                }
            }
        } else if let Some(call) = &look.call {
            dot(cr, x + 18.0, if call.paused && !look.flashing { "text-3" } else { "record" }, 1.0);
            let _ = cr.save();
            cr.rectangle(x, y, w - 14.0, H);
            cr.clip();
            words(cr, &call.words, x + 30.0, "text-2", grown);
            let _ = cr.restore();
        } else {
            let colour = d::rgba(if look.hovered { "text" } else { "text-2" });
            d::draw_icon(cr, if look.waiting { "hourglass" } else { "mic" }, x + (DOT - 16.0) / 2.0, y + (H - 16.0) / 2.0, 16.0, &colour);
        }
    }

    /// The capsule as it looks now, as a picture (e.g. to show in the still-transcribing reminder).
    pub fn picture(&self) -> Option<gdk::Texture> {
        let (left, width) = (self.left(), self.look.borrow().width);
        let (w, h) = ((width + 2.0 * PAD) as i32, (H + 2.0 * PAD) as i32);
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
        {
            let cr = cairo::Context::new(&surface).ok()?;
            cr.translate(-(left - PAD), 0.0);
            self.draw(&cr, true);
        }
        texture(surface)
    }
}

/// A cairo picture as GTK shows one.
pub fn texture(mut surface: cairo::ImageSurface) -> Option<gdk::Texture> {
    let (w, h, stride) = (surface.width(), surface.height(), surface.stride());
    let bytes = glib::Bytes::from(&*surface.data().ok()?);
    Some(gdk::MemoryTexture::new(w, h, gdk::MemoryFormat::B8g8r8a8Premultiplied, &bytes, stride as usize).upcast())
}

fn measure(words: &str) -> f64 {
    let Ok(surface) = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1) else { return 0.0 };
    cairo::Context::new(&surface).map_or(0.0, |cr| d::layout(&cr, words, "caption", true).1 as f64)
}

fn inside(area: &d::Rect, x: i32, y: i32) -> bool {
    area.0 <= x && x < area.0 + area.2 && area.1 <= y && y < area.1 + area.3
}

/// Where each screen is, in the screen's (X11) pixels, as xwin's positions are.
pub fn monitors() -> Vec<d::Rect> {
    let Some(display) = gdk::Display::default() else { return Vec::new() };
    let monitors = display.monitors();
    (0..monitors.n_items())
        .filter_map(|i| monitors.item(i).and_then(|monitor| monitor.downcast::<gdk::Monitor>().ok()))
        .map(|monitor| {
            let (area, scale) = (monitor.geometry(), monitor.scale_factor());
            (area.x() * scale, area.y() * scale, area.width() * scale, area.height() * scale)
        })
        .collect()
}

/// The tray icon, px by px, as a cairo picture's bytes: the app icon while idle (a dot with a sand timer, while
/// a call's final pass waits for the GPU); a dot with the mic, red while recording, ringed in the accent while
/// transcribing a call (grey while it's paused, red when flashing).
pub fn draw_tray(px: i32, state: State, call: Option<&Call>, flashing: bool, waiting: bool, spin: f64) -> Option<Vec<u8>> {
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, px, px).ok()?;
    {
        let cr = cairo::Context::new(&surface).ok()?;
        let solid = |cr: &cairo::Context, colour: gdk::RGBA| cr.set_source_rgba(colour.red() as f64, colour.green() as f64, colour.blue() as f64, 1.0);
        if state == State::Idle && call.is_none() && !waiting {
            d::draw_app_icon(&cr, px as f64);
        } else {
            cr.scale(px as f64 / 32.0, px as f64 / 32.0);
            let dark = d::scheme() == d::Scheme::Dark;
            solid(&cr, if state == State::Rec { d::rgba("record") } else if dark { d::rgba("surface-3") } else { d::rgba("#2a2c33") });
            cr.arc(16.0, 16.0, 13.0, 0.0, 2.0 * PI);
            let _ = cr.fill();
            if let Some(call) = call {
                solid(&cr, d::rgba(if flashing { "record" } else if call.paused { "text-3" } else { "accent" }));
                cr.arc(16.0, 16.0, 14.5, 0.0, 2.0 * PI);
                cr.set_line_width(3.0);
                let _ = cr.stroke();
            }
            if state == State::Busy {
                solid(&cr, d::rgba("accent"));
                cr.arc(16.0, 16.0, 10.0, spin, spin + 2.4);
                cr.set_line_width(2.5);
                cr.set_line_cap(cairo::LineCap::Round);
                let _ = cr.stroke();
            }
            let icon = if waiting && state == State::Idle && call.is_none() { "hourglass" } else { "mic" };
            d::draw_icon(&cr, icon, 8.0, 8.0, 16.0, &gdk::RGBA::new(1.0, 1.0, 1.0, 0.95));
        }
    }
    surface.flush();
    surface.data().ok().map(|data| data.to_vec())
}
