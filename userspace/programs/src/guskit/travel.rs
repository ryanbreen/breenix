//! Going about on the endless canvas: the wheel, the space bar with a drag, the keys, and the zoom's control in the status
//! line; a hand that draws on past the view's edge; and the arrow that points back to the drawing.
//!
//! None of it changes the drawing. What moves by itself does so a frame at a time (`App::go_on`), by the time that passed.
use super::{change_panel, cursors::{around, draw_arrow, INSET}, dispatch_input, draw_label, invalidate, label_width, layout::Layout, libgfx, shapes, text, union, App, CachedFont, Clip, Color, Event, Handled, MenuBar, Panel, Point, Polygon, Rect, Surface, Theme};
use breengel::tree::{Flag, Node, Role};
use libbui::{pointer::{want, Shape}, Key};
use libcollab::wire::{Area, Sight};
use std::time::{Duration, Instant};

/// The keycode of the space bar.
pub const SPACE: u32 = 57;
/// How soon the next frame of a view that moves may be: the window waits for the screen itself.
const FRAME: Duration = Duration::from_millis(8);
/// How long the pointer rests at the edge until a polygon, whose button is up, goes on there.
const REST: Duration = Duration::from_millis(300);
/// The size of the zoom's type, in logical units.
const TYPE: f32 = 13.0;
/// The commands of the View menu.
pub const GO_THERE: u16 = 20;
pub const SHOW_ALL: u16 = 21;
pub const NEARER: u16 = 22;
pub const FARTHER: u16 = 23;
pub const TRUE_SIZE: u16 = 24;

/// An arrow at the view's edge: its middle, and the way it points.
type Arrow = ((i32, i32), (f32, f32));

#[derive(Default)]
pub struct Travel {
    /// Whether the space bar is down, with which a drag moves the view.
    space: bool,
    /// Where the pointer was last in such a drag.
    pan: Option<(i32, i32)>,
    /// The part of the zoom's control under the pointer, and the one that a press holds.
    over: Option<usize>,
    held: Option<usize>,
    /// Whether the hand that draws may move the view: it was off the edge once, or went out past it. Since when it has
    /// been at the edge, and when that moved the view last.
    free: bool,
    since: Option<Instant>,
    pulled: Option<Instant>,
    /// When the view moved last by itself.
    went: Option<Instant>,
    /// The arrow to the drawing, as the last frame showed it.
    back: Option<Arrow>,
    /// Where the view stood when somebody else began the drawing, until there is something on it.
    waits: Option<super::view::Look>,
}
impl Travel {
    /// Whether a press belongs to the view's own moves.
    pub fn holds(&self) -> bool { self.pan.is_some() || self.held.is_some() }
}
/// The part of the window that the zoom's control takes.
fn control(l: &Layout) -> Clip { let r = l.zoom_control(); Clip::new(r.x, r.y, r.w, r.h) }
/// The pointer is not on the control any more, and no press of its goes on.
fn leave(app: &mut App, redraw: &mut bool) {
    app.travel.pan = None;
    if app.travel.over.take().is_some() | app.travel.held.take().is_some() { let part = control(&app.layout); invalidate(app, redraw, Some(part)); }
}

/// What moves the view. An event that does not is left to `dispatch_input`.
pub fn travel(app: &mut App, menu: &mut MenuBar, delivered: &breengel::Delivered, redraw: &mut bool) -> Option<Handled> {
    if matches!(delivered.event, Event::FocusLost) { app.travel.space = false; app.picking.held = Default::default(); }
    if menu.is_open() || app.covered() {
        app.travel.space = false;
        leave(app, redraw);
        return None;
    }
    let (l, (px, py)) = (app.layout, app.pointed);
    let part = |x: i32, y: i32| l.zoom.iter().position(|r| r.contains(x, y));
    match delivered.event {
        Event::Scroll { delta_x, delta_y } => {
            // The open popover has the pointer, and a hand that draws keeps the drawing under it.
            if app.panel.is_open() || app.hand_is_down() || !app.view.has(px, py) { return Some(Handled::NoChange); }
            let held = app.picking.held;
            if held.primary { app.view.zoom_wheel(delta_y, (px, py)); }
            else if held.shift { app.view.wheel(delta_x.saturating_sub(delta_y), 0); }
            else { app.view.wheel(delta_x, delta_y.saturating_neg()); }
            // The loop goes on with it.
            Some(Handled::NoChange)
        }
        Event::MouseButton { button: breengel::buttons::LEFT, pressed: true, x, y } if !app.panel.is_open() => {
            if let Some(i) = part(x, y) { app.travel.held = Some(i); invalidate(app, redraw, Some(control(&l))); return Some(Handled::Redraw); }
            if app.follow_arrow((x, y)) { return Some(Handled::NoChange); }
            if !app.travel.space || !app.view.has(x, y) { return None; }
            app.travel.pan = Some((x, y));
            Some(Handled::NoChange)
        }
        Event::MouseButton { button: breengel::buttons::LEFT, pressed: false, x, y } => {
            if app.travel.pan.take().is_some() { return Some(Handled::NoChange); }
            let held = app.travel.held.take()?;
            if part(x, y) == Some(held) { let middle = app.outside(); app.look_about([FARTHER, TRUE_SIZE, NEARER][held], middle); }
            invalidate(app, redraw, Some(control(&l)));
            Some(Handled::Redraw)
        }
        Event::MouseMove { x, y } => {
            // What a press began elsewhere keeps the pointer.
            let free = !app.panel.is_open() && (!app.panel.down || app.travel.holds());
            let over = part(x, y).filter(|_| free);
            let turned = over != app.travel.over;
            if turned { app.travel.over = over; invalidate(app, redraw, Some(control(&l))); }
            if let Some((x0, y0)) = app.travel.pan {
                app.view.slide(x0 - x, y0 - y);
                app.travel.pan = Some((x, y));
            }
            let grabs = app.travel.pan.is_some() || free && (app.travel.space && app.view.has(x, y) || app.is_on_arrow((x, y)));
            if grabs { want(Shape::Hand); }
            else if over.is_none() && app.travel.held.is_none() {
                if !turned { return None; }
                dispatch_input(app, menu, delivered, redraw);
                return Some(Handled::Redraw);
            }
            // A pointer that came here left the palette.
            let left = change_panel(app, redraw, Panel::leave);
            Some(if turned || left { Handled::Redraw } else { Handled::NoChange })
        }
        Event::KeyRelease { keycode: SPACE, .. } => { app.travel.space = false; None }
        Event::PointerLeave { .. } if !app.panel.down => { leave(app, redraw); None }
        Event::PointerCancel => { leave(app, redraw); None }
        _ => None,
    }
}

impl App {
    /// Whether the button is down for something that is drawn, moved, or pulled.
    fn hand_is_down(&self) -> bool { self.stroke.is_some() || self.select.drags() || self.jiggle.held.is_some() || self.text.as_ref().is_some_and(text::Text::is_held) }
    /// The place of the view that is nearest to one of the window.
    pub fn at_edge(&self, (x, y): (i32, i32)) -> (i32, i32) {
        let w = self.view.window;
        (x.clamp(w.x, w.x + (w.w - 1).max(0)), y.clamp(w.y, w.y + (w.h - 1).max(0)))
    }
    /// The pixel of the drawing there.
    pub fn nearest_place(&self, at: (i32, i32)) -> Point { let (x, y) = self.at_edge(at); self.view.place(x, y) }
    /// Where the user looks at a new drawing: at its middle, or for the test suites at a part that they name.
    pub fn look_home(&mut self) { if self.stage.is_some() { self.view.start_at((0, 0)); } else { self.view.home(); } }
    /// Somebody else began a new drawing.
    pub fn wait_at_home(&mut self) { self.look_home(); self.travel.waits = Some(self.view.look()); }
    /// Its first things show wherever they lie, as a whole template may, unless this user looks about already.
    pub fn see_first(&mut self) {
        let Some(home) = self.travel.waits else { return };
        let Some(used) = self.whole().used() else { return };
        self.travel.waits = None;
        if self.stage.is_none() && self.view.look() == home && !self.hand_is_down() && self.view.area().shared(used) != used { self.view.go_to(used, true); }
    }
    /// Where this user looks, for a file and for who joins.
    pub fn sight(&self) -> Sight { let (at, percent) = self.view.middle(); Sight { at, zoom: (percent * 2.56).round() as u32 } }
    pub fn look_from(&mut self, Sight { at, zoom }: Sight) { self.view.show(at, f64::from(zoom) / 2.56); }

    /// A command of the View menu, or of a key: `at` is where the pointer is, for a zoom toward it. Returns whether it was
    /// one of these.
    pub fn look_about(&mut self, action: u16, at: (i32, i32)) -> bool {
        match action {
            GO_THERE => self.go_there(),
            SHOW_ALL => match self.whole().used() {
                Some(all) => {
                    self.view.go_to(all, true);
                    // One that is too wide for the farthest zoom may have nothing in its middle.
                    if !self.whole().reaches(self.view.area()) { self.go_there(); }
                }
                None => self.look_home(),
            },
            NEARER | FARTHER => self.view.zoom_step(action == NEARER, at),
            TRUE_SIZE => self.view.zoom_to(100.0, at),
            _ => return false,
        }
        true
    }
    /// Go to the drawing: to the middle of all that is drawn if that fits the view, and else to what is nearest.
    fn go_there(&mut self) {
        let (whole, area) = (self.whole(), self.view.area());
        let all = whole.used().filter(|all| all.w <= area.w && all.h <= area.h);
        match all.or_else(|| whole.nearest(self.view.middle().0)) { Some(to) => self.view.go_to(to, false), None => self.look_home() }
    }
    /// A key that moves the view, when nothing else takes it. Returns whether it was one.
    pub fn travel_key(&mut self, input: &libbui::KeyInput<'_>) -> bool {
        if input.primary() || input.alt { return false; }
        let page = (self.view.window.h * 7 / 8 / self.view.scale / 40).max(1);
        match input.key {
            Key::Space => self.travel.space = true,
            Key::Left => self.view.wheel(-1, 0),
            Key::Right => self.view.wheel(1, 0),
            Key::Up => self.view.wheel(0, -1),
            Key::Down => self.view.wheel(0, 1),
            Key::PageUp => self.view.wheel(0, -page),
            Key::PageDown => self.view.wheel(0, page),
            Key::Home => self.go_there(),
            _ => return false,
        }
        true
    }

    // ---- What moves by itself ----

    /// Let the view go on to `now`, and with it what the hand draws. Returns whether it moved.
    pub fn go_on(&mut self, now: Instant) -> bool {
        let before = self.view.look();
        self.view.step(now);
        self.pull_view(now);
        if self.view.look() == before { return false; }
        self.travel.went = Some(now);
        self.follow_hand();
        true
    }
    /// How long until the view goes on, while it does.
    pub fn go_wake(&self, now: Instant) -> Option<Duration> {
        let rest = self.travel.since.filter(|_| self.travel.pulled.is_none()).map(|since| since + REST);
        let next = (self.view.moves() || self.travel.pulled.is_some()).then(|| self.travel.went.map_or(now, |went| went + FRAME));
        rest.into_iter().chain(next).min().map(|due| due.saturating_duration_since(now))
    }
    /// A hand that draws or drags at the edge of the view moves that on.
    fn pull_view(&mut self, now: Instant) {
        let polygon = self.polygon.is_some();
        let held = self.stroke.is_some() || self.select.drags() || self.text.as_ref().is_some_and(text::Text::is_held) || self.polygon.as_ref().is_some_and(Polygon::is_held);
        let (at, travel) = (self.pointed, &mut self.travel);
        let on = self.view.has(at.0, at.1);
        if !held && !(polygon && on) || self.picker.is_some() { (travel.free, travel.since, travel.pulled) = Default::default(); return; }
        // A stroke that begins at the edge does not move it at once.
        let inside = self.view.is_inside(at);
        travel.free |= inside || held && !on;
        if inside || !travel.free { (travel.since, travel.pulled) = Default::default(); return; }
        let since = *travel.since.get_or_insert(now);
        if !held && now.duration_since(since) < REST { return; }
        let time = travel.pulled.replace(now).map_or(FRAME, |last| now.duration_since(last)).min(Duration::from_millis(50));
        let (dx, dy) = self.view.pull(at, time);
        self.view.slide(dx, dy);
    }
    /// The view moved under the pointer: what is in hand goes on to the place that is there now.
    fn follow_hand(&mut self) {
        let (at, on) = (self.nearest_place(self.pointed), self.view.has(self.pointed.0, self.pointed.1));
        if self.stroke.is_some() { self.reach(at); }
        let (shift, reach) = (self.picking.regular, self.polygon_reach());
        if let Some(polygon) = self.polygon.as_mut().filter(|p| on || p.is_held()) { polygon.aim(at, shift, reach); }
        if self.select.drags() {
            self.aim = at;
            self.select.go(at, shift, &self.view);
        }
        if let Some((_, to)) = &mut self.jiggle.held { *to = at; }
        let near = self.view.units(text::DRAG);
        if let Some(text) = &mut self.text { text.drag(at, &self.faces, near); }
        self.bring_up();
    }

    // ---- Arrows ----

    /// The arrow to the drawing, while the view shows nothing of it.
    fn way_back(&self) -> Option<Arrow> {
        let whole = self.whole();
        if whole.reaches(self.view.area()) { return None; }
        let to = whole.nearest(self.view.middle().0)?;
        self.view.beside(self.view.exact_spot((to.x as f32 + to.w as f32 / 2.0, to.y as f32 + to.h as f32 / 2.0)), INSET * self.view.scale)
    }
    /// Bring that arrow up to date. Returns the part of the window that this changed.
    pub fn point_back(&mut self) -> Option<Clip> {
        let next = self.way_back();
        let old = std::mem::replace(&mut self.travel.back, next);
        if old == next { return None; }
        old.into_iter().chain(next).map(|(at, _)| around(at, self.view.scale)).reduce(union)
    }
    fn is_on_back(&self, (x, y): (i32, i32)) -> bool {
        self.travel.back.is_some_and(|(at, _)| { let r = around(at, self.view.scale); Rect::new(r.x, r.y, r.w, r.h).contains(x, y) })
    }
    fn is_on_arrow(&self, at: (i32, i32)) -> bool { self.view.has(at.0, at.1) && (self.is_on_back(at) || self.cursors.pointed(at).is_some()) }
    /// A press on an arrow goes where it points. Returns whether there is one.
    fn follow_arrow(&mut self, at: (i32, i32)) -> bool {
        if !self.view.has(at.0, at.1) { return false; }
        if let Some((x, y)) = self.cursors.pointed(at) { self.view.go_to(Area::new(x, y, 1, 1), false); return true; }
        let back = self.is_on_back(at);
        if back { self.go_there(); }
        back
    }
    pub fn draw_way_back(&self, fb: &mut Surface, color: Color) { if let Some((at, way)) = self.travel.back { draw_arrow(fb, at, way, self.view.scale, color); } }

    /// Draw the zoom's control.
    pub fn draw_zoom(&self, fb: &mut Surface, mut font: Option<&mut CachedFont>, theme: &Theme, (strong, quiet): (Color, Color)) {
        let (s, percent) = (self.layout.scale, self.view.percent());
        for (i, r) in self.layout.zoom.into_iter().enumerate() {
            let on = self.travel.over == Some(i);
            if on || self.travel.held == Some(i) {
                let back = if on && self.travel.held == Some(i) { theme.selected_soft } else { theme.group.back };
                libgfx::smooth::rounded_rect(fb, r.x, r.y + s, r.w, r.h - 2 * s, theme.launcher.inner_radius * s, back);
            }
            if i == 1 {
                let words = format!("{percent}%");
                let wide = label_width(font.as_deref_mut(), TYPE, s, &words);
                draw_label(fb, font.as_deref_mut(), TYPE, &words, r.x + (r.w - wide) / 2, Clip::new(r.x, r.y, r.w, r.h), strong);
                continue;
            }
            let color = if if i == 0 { percent <= 5 } else { percent >= 1600 } { quiet } else { strong };
            let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
            shapes::fill_rect(fb, x - 6 * s, y - s, 12 * s, 2 * s, color);
            if i == 2 { shapes::fill_rect(fb, x - s, y - 6 * s, 2 * s, 12 * s, color); }
        }
    }
    /// The nodes of the zoom's control and of the arrows, in device pixels.
    pub fn travel_nodes(&self) -> Vec<Node> {
        let node = |key: String, name: &str, value: serde_json::Value, bounds: [i64; 4]| Node { key, parent: Some("root".into()), role: Role::Button, name: name.into(), value, bounds, clip: bounds, flags: vec![Flag::Enabled, Flag::Visible] };
        let mut nodes: Vec<Node> = [("zoom-out", "Zoom Out"), ("zoom", "Actual Size"), ("zoom-in", "Zoom In")].into_iter().zip(self.layout.zoom)
            .map(|((key, name), r)| node(key.into(), name, serde_json::json!({"percent": self.view.percent()}), r.as_tree_rect())).collect();
        let rect = |r: Clip| [r.x, r.y, r.w, r.h].map(i64::from);
        nodes.extend(self.travel.back.map(|(at, _)| node("arrow-drawing".into(), "Go to Drawing", serde_json::Value::Null, rect(around(at, self.view.scale)))));
        nodes.extend(self.cursors.arrows().enumerate().map(|(i, (name, r))| node(format!("arrow-{i}"), name, serde_json::Value::Null, rect(r))));
        nodes
    }
}
