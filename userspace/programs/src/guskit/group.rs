//! What the user group (`members`) has open, and going from one drawing to another.
//!
//! While Gus Kit runs, the other members can join the user's own drawing at the `door`. Its session begins with the
//! first of them. A click in the `sidebar` joins another's drawing, which the window then shows. The own one is put
//! aside meanwhile, with its steps of undo and with those who are in it, and a click brings it back. An answer and the
//! sidebar have a list of drawings for each member, though there is only one today.
use super::{collab::{Core, Session}, cursors::{color_at, Cursors}, door::{Door, Visitor}, file_io, joining::Joining, members::{self, Asker, Member, Said}, settings, sidebar::{Face, Item, Place, Row, Sidebar},
    view::View, App, Clip, Drawing, Event, Handled, History, InputState, Layout, MenuBar, Panel, Rect, Theme};
use libbreenix::{io::{poll_events::POLLIN, PollFd}, types::Fd};
use libcollab::{endpoint::COLLAB_PORT, host::VERSION, wire::{Id, Open, Presence, BEFORE, MAX_HERE, MAX_NAME}};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The number of a member's one drawing, and in the own group that of a copy of another's that stayed.
const OWN: u32 = 1;
const COPY: u32 = 2;
/// The sidebar goes where it would leave the image less room than this, in logical units.
const ROOM: i32 = 480;
const UNTITLED: &str = "Untitled";
/// What the status line says once a copy of another's drawing went for the own one.
pub const KEPT: &str = "A copy is in \u{201c}Gus Kit Versions\u{201d}";

/// The user's own drawing, while the window shows another's.
struct Aside { history: History<Drawing>, session: Option<Session>, file: Option<PathBuf>, known: Option<file_io::Known>, clean: [u8; 32], view: View }
/// The drawing of another member that the window shows, or that is on its way.
#[derive(Clone)]
struct Visit { place: Place, member: String, drawing: String, over: String }
impl Visit {
    fn new(place: Place, member: &str, drawing: String) -> Self { Self { place, member: member.into(), drawing, over: format!("{member} left. This copy is yours.") } }
}

pub struct Group {
    members: Vec<Member>,
    asker: Asker,
    pub door: Door,
    pub bar: Sidebar,
    /// Whether the user wants the sidebar, which Gus Kit remembers in that file.
    pub shown: bool,
    settings: PathBuf,
    aside: Option<Aside>,
    visit: Option<Visit>,
    coming: Option<Visit>,
}
impl Group {
    /// The user's group, if a file names somebody else.
    pub fn of(home: &Path) -> Option<Self> {
        let members = members::read(home);
        members.iter().any(|m| !m.is_own()).then(|| { let asker = Asker::start(&members); Self::new(members, asker, home.join(settings::FILE)) })
    }
    fn new(members: Vec<Member>, asker: Asker, settings: PathBuf) -> Self {
        let port = members.iter().find(|m| m.is_own()).map_or(COLLAB_PORT, |m| m.port);
        let shown = settings::get(&settings, "sidebar").as_deref() != Some("off");
        Self { members, asker, door: Door::new(port), bar: Sidebar::default(), shown, settings, aside: None, visit: None, coming: None }
    }
    /// The user's own place in the file, past its end if no line has it.
    fn own(&self) -> usize { self.members.iter().position(Member::is_own).unwrap_or(self.members.len()) }
    /// What the others know the user by.
    pub fn name(&self) -> &str { self.members.get(self.own()).map_or("Somebody", |m| &m.name) }
    /// Each member's color, the same on every computer whose file has the same names.
    pub fn colors(&self) -> Vec<(String, [u8; 3])> {
        let mut names: Vec<_> = self.members.iter().map(|m| m.name.clone()).collect();
        names.sort();
        names.dedup();
        names.into_iter().enumerate().map(|(i, name)| (name, color_at(i))).collect()
    }
    /// Another's drawing did not come.
    pub fn stay(&mut self) { self.coming = None; }
    /// The layout of a client of that size, with the sidebar if it is wanted and leaves the image enough room.
    pub fn layout(group: Option<&Self>, scale: u32, width: u32, height: u32) -> Layout {
        let with = |people| Layout::with_people(scale, Theme::active(), people, width, height);
        group.filter(|g| g.shown).map(|_| with(Theme::active().sidebar.width)).filter(|l| l.view.w >= ROOM * l.scale).unwrap_or_else(|| with(0))
    }
}
/// The title of a window with another's drawing: its name, and whose it is. Where both are too long for a title, each
/// keeps about half of it.
fn title_of(drawing: &str, member: &str) -> String {
    let room = libbreenix::window::abi::limits::MAX_TITLE - " ()".len();
    let member = super::cut(member, room.saturating_sub(drawing.len()).max(room / 2));
    format!("{} ({member})", super::cut(drawing, room - member.len()))
}
/// A name as a line shows it and an answer has it.
fn plain(name: &str) -> String {
    let mut name = name.replace(char::is_control, "\u{fffd}");
    while name.len() > MAX_NAME { name.pop(); }
    name
}
fn file_name(file: Option<&Path>) -> Option<String> { file.and_then(Path::file_name).map(|name| plain(&name.to_string_lossy())) }

impl App {
    /// Whether the drawing in the window is another's, and live. Nothing of it is this user's to save.
    pub fn visiting(&self) -> bool { self.group.is_some() && self.live().is_some_and(|s| s.core.model.role == "peer") }
    fn aside(&self) -> Option<&Aside> { self.group.as_ref()?.aside.as_ref() }
    /// Whether the user's own drawing is not the one in the window.
    pub fn is_away(&self) -> bool { self.aside().is_some() }
    /// The name of the drawing in the window.
    pub fn drawing_name(&self) -> String {
        let visit = self.group.as_ref().and_then(|g| g.visit.as_ref()).filter(|_| self.is_away());
        file_name(self.file.as_deref()).or_else(|| visit.map(|v| v.drawing.clone())).unwrap_or_else(|| UNTITLED.into())
    }
    /// The window's title among the members: the drawing's name, and whose it is.
    pub fn title_among(&self) -> Option<String> {
        let group = self.group.as_ref()?;
        if self.visiting() { return group.visit.as_ref().map(|v| title_of(&v.drawing, &v.member)); }
        (!group.door.open).then(|| super::window_title(None, self.file.as_deref()))
    }
    /// What the status line says of another's drawing whose owner is gone.
    pub fn visit_over(&self) -> Option<&str> {
        let visit = self.group.as_ref()?.visit.as_ref()?;
        (self.is_away() && self.session.is_some() && !self.visiting()).then_some(&visit.over)
    }
    pub fn fresh_cursors(&self) -> Cursors { Cursors::of(self.group.as_ref().map(Group::colors).unwrap_or_default()) }
    /// Whether Host Session and Join Session have something to do. Among the members the first opens the door to all.
    pub fn can_host(&self) -> bool { self.can_start_session() || self.joining.is_none() && !self.visiting() && self.group.as_ref().is_some_and(|g| !g.door.open) }
    pub fn can_join(&self) -> bool { self.can_start_session() || self.joining.is_none() && self.group.is_some() }

    /// What this user has open, for who asks.
    fn open_here(&self) -> Vec<Open> {
        let Some(group) = &self.group else { return Vec::new() };
        let (file, session, away) = match &group.aside { Some(aside) => (&aside.file, &aside.session, true), None => (&self.file, &self.session, false) };
        let own = (!away).then(|| group.name().to_owned());
        let here = own.into_iter().chain(session.iter().flat_map(|s| s.core.model.peers.values().cloned()));
        let name = file_name(file.as_deref()).unwrap_or_else(|| UNTITLED.into());
        vec![Open { id: OWN, name: name.into_bytes(), here: here.take(MAX_HERE).map(|name| plain(&name).into_bytes()).collect() }]
    }
    /// The sidebar's rows: this user, and then the others as the file has them.
    fn people(&self) -> Vec<Row> {
        let Some(group) = &self.group else { return Vec::new() };
        let (colors, own, said) = (group.colors(), group.own(), group.asker.said());
        let face = |name: String| Face { color: colors.iter().find(|(known, _)| *known == name).map_or([104, 104, 112], |(_, color)| *color), name };
        let text = |bytes: &[u8]| plain(&String::from_utf8_lossy(bytes));
        // This window knows at once where its user is, and an answer from elsewhere can be old.
        let visited = group.visit.as_ref().filter(|_| self.visiting()).map(|v| v.place);
        let row = |member: usize, open: &Open| {
            let place = (member, open.id);
            let shown = if member == own { !self.is_away() } else { visited == Some(place) };
            let mut here: Vec<String> = open.here.iter().map(|name| text(name)).filter(|name| member == own || name != group.name()).collect();
            if shown && member != own { here.push(group.name().into()); }
            Row::new(Item::Drawing { place, faces: here.into_iter().map(face).collect(), shown }, text(&open.name))
        };
        let mut rows = vec![Row::new(Item::Member, if own < group.members.len() { group.name() } else { "You" })];
        rows.extend(self.open_here().iter().map(|open| row(own, open)));
        if self.is_away() && !self.visiting() {
            rows.push(Row::new(Item::Drawing { place: (own, COPY), faces: vec![face(group.name().into())], shown: true }, format!("{} (copy)", self.drawing_name())));
        }
        if !group.door.listens() { rows.push(Row::new(Item::Note, "The others see the drawing of another Gus Kit that is open here.")); }
        for (i, member) in group.members.iter().enumerate().filter(|(_, m)| !m.is_own()) {
            let name = &member.name;
            match said.get(i).unwrap_or(&Said::Away) {
                Said::Away => rows.push(Row::new(Item::Away, format!("{name} is away"))),
                Said::Other(version) => {
                    let what = if *version > VERSION { format!("{name} has a newer Gus Kit. Update this one to draw together.") } else { format!("{name} has an older Gus Kit, which needs an update to draw together.") };
                    rows.extend([Row::new(Item::Member, name), Row::new(Item::Note, what)]);
                }
                Said::Open(drawings) => {
                    rows.push(Row::new(Item::Member, name));
                    rows.extend(drawings.iter().map(|open| row(i, open)));
                }
            }
        }
        rows
    }

    /// Whether somebody can join the own drawing now. A shape in the hand and a file on its way are about the drawing
    /// without a session. A join of this user's own is no reason to wait: two who open each other's drawing at the same
    /// moment would wait for one another.
    fn lets_in(&self) -> bool { self.is_away() || self.session.is_some() || !self.select.drags() && !self.file_busy() }
    /// The members' turn in the window's loop: answer who asks, let in who joins, and go on with the drawing that is
    /// put aside. Returns whether the sidebar changed.
    pub fn attend(&mut self, now: Instant) -> bool {
        if self.group.is_none() { return false; }
        let open = self.open_here();
        let ready = self.lets_in();
        let Some(group) = &mut self.group else { return false };
        group.door.listen(now);
        let visitors = group.door.turn(now, ready, |address| group.asker.knows(address), || open);
        for visitor in visitors { self.welcome(visitor); }
        self.mind_aside(now);
        let (rows, r) = (self.people(), self.sidebar());
        self.group.as_mut().is_some_and(|group| group.bar.show(rows, r, Theme::active()))
    }
    /// What the window's loop waits for beside the session in the window, or the one that is being joined: its events, and
    /// the members.
    pub fn others_wait(&self, window: Fd) -> Vec<PollFd> {
        let mut fds = vec![PollFd::new(window, POLLIN)];
        let Some(group) = &self.group else { return fds };
        fds.extend(group.aside.iter().filter_map(|aside| aside.session.as_ref()).flat_map(|s| s.waits(window)));
        // Somebody can join the drawing that is still here.
        fds.extend(self.session.iter().filter(|_| self.joining.is_some()).flat_map(|s| s.waits(window)));
        fds.extend(group.door.waits());
        fds
    }
    /// Somebody joins the user's own drawing.
    fn welcome(&mut self, (fd, bytes): Visitor) {
        if !self.is_away() { self.share(None); }
        let Some(group) = &mut self.group else { return };
        let name = group.name().to_owned();
        let session = match &mut group.aside {
            Some(aside) => aside.session.get_or_insert_with(|| Session::among(Core::host(&name, aside.history.canvas().clone()))),
            None => match &mut self.session { Some(session) => session, None => return },
        };
        session.adopt(fd, &bytes);
    }
    /// Begin the session of the own drawing in the window, unless it has one, as `name` or else as the file does. The
    /// user need not notice: what is in hand stays there, and so does what is selected.
    pub fn share(&mut self, name: Option<&str>) {
        if self.session.is_some() { return; }
        self.commit();
        let selected = self.select.id.and_then(|id| self.canvas().number(id));
        self.deselect();
        let name = name.map_or_else(|| self.group.as_ref().map_or("Somebody", Group::name).to_owned(), str::to_owned);
        self.session = Some(Session::among(Core::host(&name, self.canvas().clone())));
        self.cursors = self.fresh_cursors();
        // The things have other numbers from now on.
        if let Some(local) = selected { self.select_thing(Id { peer: BEFORE, local }); }
    }
    /// End the session of the drawing in the window, which stays as it is. The others keep a copy each.
    pub fn close_session(&mut self) {
        let Some(mut session) = self.session.take() else { return };
        session.finish();
        self.history = History::new(session.core.model.whole().clone());
        self.cursors = self.fresh_cursors();
        if let Some(group) = &mut self.group { group.door.open = false; }
    }
    /// Go on with the session of the drawing that is put aside. One that somebody cleared for a new one there is kept.
    fn mind_aside(&mut self, now: Instant) {
        let Some(aside) = self.group.as_mut().and_then(|g| g.aside.as_mut()) else { return };
        let Some(session) = &mut aside.session else { return };
        session.poll(0);
        for (_, image) in std::mem::take(&mut session.core.model.cleared) {
            self.keeper.next_drawing();
            let (at, percent) = aside.view.middle();
            if image.state() != aside.clean { self.keeper.keep(&image, file_io::Look { at, zoom: (percent * 2.56) as u32 }, aside.file.as_deref(), now); }
            self.keeper.next_drawing();
            (aside.file, aside.known) = (None, None);
        }
    }
    /// Put the own drawing aside, as another's comes into the window. `keep` has made its copy.
    pub fn put_aside(&mut self) {
        if let Some(session) = self.session.as_mut().filter(|s| s.core.model.role == "peer") { return session.finish(); }
        let Some(group) = self.group.as_mut().filter(|g| g.aside.is_none()) else { return };
        // The pointer leaves the image with its user.
        if let Some(session) = &mut self.session { session.core.show(Presence::default()); }
        group.aside = Some(Aside { history: std::mem::replace(&mut self.history, History::new(Drawing::default())), session: self.session.take(), file: self.file.take(), known: self.known.take(), clean: self.clean, view: self.view });
    }
    /// The drawing that was on its way is here.
    pub fn arrived(&mut self) { if let Some(group) = &mut self.group { group.visit = group.coming.take(); } }
    /// Show the own drawing again, as it is by now. A copy of the other one stays among the versions.
    pub fn come_back(&mut self) {
        let Some(aside) = self.group.as_mut().and_then(|g| g.aside.take()) else { return };
        let kept = !self.visiting() && self.dirty();
        self.keep();
        self.keeper.next_drawing();
        self.leave_save(&self.whole().clone());
        self.deselect();
        if let Some(session) = &mut self.session { session.finish(); }
        if let Some(group) = &mut self.group { group.visit = None; }
        (self.history, self.session, self.file, self.known, self.clean) = (aside.history, aside.session, aside.file, aside.known, aside.clean);
        self.cursors = self.fresh_cursors();
        self.message = if kept { KEPT } else { "" }.into();
        // The user looks where it was left. The window can have another size by now.
        self.view = aside.view;
        self.resize_view(self.window.0, self.window.1);
    }
    /// A click in the sidebar: show that drawing.
    pub fn go_to(&mut self, place: Place) {
        if self.joining.is_some() || self.covered() { return; }
        if self.file_busy() { self.message = format!("{}: file operation already in progress", self.file_io.status().unwrap_or("File operation")); return; }
        let Some(group) = &self.group else { return };
        if place.0 == group.own() {
            if place.1 == OWN && self.is_away() && self.place_all() { self.come_back(); }
            return;
        }
        if self.visiting() && group.visit.as_ref().is_some_and(|v| v.place == place) { return; }
        let (Some(member), Some(address)) = (group.members.get(place.0), group.asker.address(place.0)) else { return };
        let drawing = match group.asker.said().get(place.0) { Some(Said::Open(all)) => all.iter().find(|open| open.id == place.1).map(|open| plain(&String::from_utf8_lossy(&open.name))), _ => None };
        let Some(drawing) = drawing else { return };
        let (visit, port, name) = (Visit::new(place, &member.name, drawing), member.port, group.name().to_owned());
        // What is in hand is a part of the drawing that it was begun on.
        if !self.place_all() { return; }
        match Session::join(address, port, &name) {
            Ok(session) => {
                self.message.clear();
                self.joining = Some(Joining::new(session, Instant::now()));
                if let Some(group) = &mut self.group { group.coming = Some(visit); }
            }
            Err(e) => self.message = format!("Could not open {}\u{2019}s drawing: {e}", visit.member),
        }
    }
    /// View > Sidebar.
    pub fn turn_sidebar(&mut self) {
        let Some(group) = &mut self.group else { return };
        group.shown = !group.shown;
        if let Err(e) = settings::put(&group.settings, "sidebar", if group.shown { "on" } else { "off" }) { self.message = format!("Sidebar: this choice was not saved: {e}"); }
        self.resize_view(self.window.0, self.window.1);
    }

    /// The sidebar in logical units, down to the window's foot.
    fn sidebar(&self) -> Rect {
        let (l, window) = (&self.layout, self.logical_window());
        let r = l.logical(l.people);
        Rect::new(r.x, r.y, r.w, window.h - r.y)
    }
    /// The sidebar has another size or other type.
    pub fn lay_out_people(&mut self) {
        let r = self.sidebar();
        if let Some(group) = self.group.as_mut() { group.bar.lay_out(r, Theme::active()); }
    }
    pub fn draw_people(&self, fb: &mut super::Surface, theme: &Theme) {
        if let Some(group) = self.group.as_ref().filter(|_| self.layout.people.w > 0) { group.bar.draw(fb, self.sidebar(), theme); }
    }
    pub fn people_nodes(&self) -> Vec<breengel::tree::Node> {
        self.group.as_ref().filter(|_| self.layout.people.w > 0).map_or_else(Vec::new, |group| group.bar.nodes(self.sidebar(), Theme::active()))
    }
    /// The part of the window that the sidebar has, to draw again.
    pub fn people_damage(&self) -> Option<Clip> {
        let r = self.layout.device(self.sidebar());
        (r.w > 0).then(|| Clip::new(r.x, r.y, r.w, r.h))
    }
}

/// The pointer over the sidebar. Returns `None` for what is not the sidebar's.
pub fn pointer(app: &mut App, menu: &MenuBar, delivered: &breengel::Delivered, redraw: &mut bool) -> Option<Handled> {
    let (r, s, theme) = (app.sidebar(), app.layout.scale, Theme::active());
    if r.w == 0 { return None; }
    // What a press began elsewhere keeps the pointer until its release.
    let free = !(menu.is_open() || app.covered() || app.panel.is_open() || app.panel.down || app.stroke.is_some() || app.select.drags() || app.jiggle.held.is_some() || app.travel.holds());
    let bar = &mut app.group.as_mut()?.bar;
    let now = delivered.time_ns / 1_000_000;
    // The sidebar's own scroll bar and the wheel over it, which moves nothing of the drawing.
    let dragged = bar.scroll.held();
    let (taken, moved) = match delivered.event {
        Event::Scroll { delta_y, .. } if free && bar.is_under() => (true, bar.wheel(r, delta_y, theme)),
        Event::Timer { id: super::PEOPLE, .. } => (true, bar.scroll.tick(now)),
        Event::MouseButton { button: breengel::buttons::LEFT, pressed, x, y } if free || dragged => bar.slide(&InputState::from_raw(x / s, y / s, u32::from(pressed), u32::from(!pressed), now)),
        Event::MouseMove { x, y } if free || dragged => bar.slide(&InputState::from_raw(x / s, y / s, u32::from(dragged), u32::from(dragged), now)),
        Event::PointerLeave { .. } if dragged => (true, false),
        Event::MouseMove { .. } | Event::PointerLeave { .. } | Event::PointerCancel => bar.slide(&InputState::from_raw(-1, -1, 0, u32::from(dragged), now)),
        _ => (false, false),
    };
    if moved { let part = app.people_damage(); super::invalidate(app, redraw, part); }
    if taken { return Some(if moved { Handled::Redraw } else { Handled::NoChange }); }
    let bar = &mut app.group.as_mut()?.bar;
    let mut click = None;
    let (at, holds) = match delivered.event {
        Event::MouseMove { x, y } | Event::MouseButton { button: breengel::buttons::LEFT, x, y, .. } => (Some((x / s, y / s)).filter(|&(x, y)| free && r.contains(x, y)), bar.holds()),
        Event::PointerLeave { .. } | Event::PointerCancel => { bar.press(r, (-1, -1), theme); (None, false) }
        _ => return None,
    };
    let hovers = bar.hover(r, at, theme);
    if let Event::MouseButton { pressed, x, y, .. } = delivered.event {
        if pressed && at.is_some() { bar.press(r, (x / s, y / s), theme); }
        if !pressed { click = bar.release(r, (x / s, y / s), theme); }
    }
    if hovers { let part = app.people_damage(); super::invalidate(app, redraw, part); }
    if let Some(place) = click { app.go_to(place); super::invalidate(app, redraw, None); }
    if at.is_none() && !holds { return None; }
    // A pointer that came here left the palette, and its tooltip.
    let left = super::change_panel(app, redraw, Panel::leave);
    Some(if moved || hovers || left || click.is_some() { Handled::Redraw } else { Handled::NoChange })
}

#[cfg(test)]
mod tests {
    use super::{super::{collab, keeper::Keeper, layout, tests::{canvas_area_app, carry}, unsaved, versions, SELECT}, *};
    use libcollab::wire::{DrawOp, Sight};

    const PAINT: super::super::canvas::textures::Paint = super::super::canvas::textures::Paint { texture: 0, color: [200, 30, 40] };
    fn line(from: (i32, i32), to: (i32, i32)) -> Vec<DrawOp> { collab::stroke(2, 5, super::super::Style::Outline, PAINT, &[from, to]) }
    fn open(name: &str, here: &[&str]) -> Said { Said::Open(vec![Open { id: OWN, name: name.into(), here: here.iter().map(|name| name.as_bytes().to_vec()).collect() }]) }
    /// Alex's Gus Kit, where the file names Sam, Kim, and Pat too, and what they said.
    fn alex(said: [Said; 3]) -> App {
        let mut app = canvas_area_app(1);
        let (members, _) = members::parse("Sam sams-mac.local\nAlex localhost\nKim kims-mac.local\nPat pats-mac.local");
        let [sam, kim, pat] = said;
        let asker = Asker::told([sam, Said::Away, kim, pat].into_iter().zip([[192, 0, 2, 1]; 4]).collect());
        app.group = Some(Group::new(members, asker, PathBuf::new()));
        app.resize_view(1400, 900);
        app
    }
    /// Carry what each side has to say to the other.
    fn exchange(app: &mut App, host: &mut Core) { trade(&mut app.session.as_mut().unwrap().core, 1, host, 7); }
    fn trade(one: &mut Core, to: u32, other: &mut Core, back: u32) {
        for _ in 0..3 { carry(one, to, other, back); carry(other, back, one, to); }
    }
    /// Show Sam's drawing, as a click on it does once all of it is here.
    fn visit(app: &mut App) -> Core {
        let mut drawing = Drawing::default();
        for op in line((10, 10), (200, 90)) { drawing.act_alone(&op); }
        let mut host = Core::host("Sam", drawing);
        host.look(Sight { at: (-700, 90), zoom: 512 });
        host.connect(7);
        let own = app.session.replace(collab::session_fixture(Core::join("Alex")));
        exchange(app, &mut host);
        let session = std::mem::replace(&mut app.session, own).unwrap();
        app.group.as_mut().unwrap().coming = Some(Visit::new((0, OWN), "Sam", "fish.png".into()));
        app.attach_session(session, false);
        host
    }
    fn texts(app: &App) -> Vec<String> { app.people().into_iter().filter(|row| row.item != Item::Note).map(|row| row.text).collect() }
    fn faces(app: &App, i: usize) -> Vec<String> {
        app.people().into_iter().filter_map(|row| match row.item { Item::Drawing { faces, .. } => Some(faces.into_iter().map(|face| face.name).collect()), _ => None }).nth(i).unwrap()
    }

    #[test]
    fn the_sidebar_has_oneself_first_and_a_line_for_whoever_is_away() {
        let app = alex([open("fish.png", &["Sam", "Lee"]), Said::Away, Said::Other(VERSION + 1)]);
        assert_eq!(texts(&app), ["Alex", UNTITLED, "Sam", "fish.png", "Kim is away", "Pat"]);
        assert_eq!((faces(&app, 0), faces(&app, 1)), (vec!["Alex".into()], vec!["Sam".into(), "Lee".into()]));
        let notes: Vec<_> = app.people().into_iter().filter(|row| row.item == Item::Note).map(|row| row.text).collect();
        assert!(notes[1].contains("Pat has a newer Gus Kit") && notes.len() == 2, "{notes:?}");
        // Everybody has a color of their own, by the names alone.
        let colors = app.group.as_ref().unwrap().colors();
        assert_eq!(colors.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["Alex", "Kim", "Pat", "Sam"]);
        assert!((1..4).all(|i| colors[..i].iter().all(|(_, color)| *color != colors[i].1)));
        assert_eq!(app.open_here(), [Open { id: OWN, name: UNTITLED.into(), here: vec![b"Alex".to_vec()] }]);
    }
    #[test]
    fn the_sidebar_moves_all_the_rest_to_the_right_and_goes_where_the_drawing_needs_the_room() {
        let app = alex([Said::Away, Said::Away, Said::Away]);
        let (with, people) = (app.layout, app.layout.people.w);
        let without = Layout::new(1, 1400 - people as u32, 900);
        let moved = |r: Rect| Rect::new(r.x + people, r.y, r.w, r.h);
        assert!(people > 0 && with.people.right() == with.sidebar.x);
        for (a, b) in [(without.well, with.well), (without.popover, with.popover), (without.sv, with.sv), (without.controls(), with.controls()), (without.size_card, with.size_card), (without.view, with.view), (without.zoom[2], with.zoom[2]), (without.client, with.client)] { assert_eq!(moved(a), b); }
        assert_eq!(with.open_popover(super::super::Well::Texture, Theme::active()).rect(), with.texture_popover);
        assert!(layout::Layout::new(1, 1400, 900).people.w == 0);
        let narrow = |width| Group::layout(app.group.as_ref(), 1, width, 900);
        assert!(narrow(800).people.w == 0 && narrow(1000).people.w == people && narrow(1000).view.w >= ROOM);
    }
    /// The own drawing waits with its name, its steps of undo, and where its user looked, and comes back with them. What
    /// came of the other one after its owner left is a copy, which is kept.
    #[test]
    fn a_visit_puts_the_own_drawing_aside_and_a_click_brings_it_back() {
        let dir = std::env::temp_dir().join(format!("guskit-visit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut app = alex([open("fish.png", &["Sam"]), Said::Away, Said::Away]);
        app.keeper = Keeper::new(dir.join(versions::FOLDER));
        app.put(line((5, 5), (50, 60)));
        app.put(line((9, 80), (50, 60)));
        (app.file, app.clean) = (Some("boat.png".into()), app.whole().state());
        app.stage = None;
        app.view.show((40, -3000), 50.0);
        let (own, look) = (app.whole().state(), app.sight());
        let mut host = visit(&mut app);
        assert!(app.visiting() && app.is_away() && app.whole().state() != own && app.sight().at == (-700, 90) && app.view.percent() == 200);
        assert_eq!((app.title(), app.drawing_name()), ("fish.png (Sam)".into(), "fish.png".into()));
        assert_eq!((texts(&app)[..4].to_vec(), faces(&app, 0), faces(&app, 1)), (["Alex", "boat.png", "Sam", "fish.png"].map(String::from).to_vec(), vec![], vec!["Sam".into(), "Alex".into()]));
        // The others can still open the own one, and see that nobody is there.
        assert_eq!(app.open_here(), [Open { id: OWN, name: b"boat.png".to_vec(), here: Vec::new() }]);
        // Both draw, and to leave asks nothing.
        app.put(line((30, 300), (90, 300)));
        exchange(&mut app, &mut host);
        assert_eq!(app.canvas().state(), host.model.canvas.state());
        app.go_to((1, OWN));
        assert!(!app.is_away() && !app.dirty() && app.session.is_none() && app.confirm.is_none());
        assert_eq!((app.whole().state(), app.sight(), app.undo_depth(), app.title(), app.message.as_str()), (own, look, 2, "boat.png".into(), ""));

        // Sam's computer goes away.
        let mut host = visit(&mut app);
        app.put(line((30, 300), (90, 300)));
        exchange(&mut app, &mut host);
        app.session.as_mut().unwrap().core.closed(1, "disconnected");
        app.keep_session();
        assert_eq!((texts(&app)[..3].to_vec(), app.dirty(), app.canvas().state()), (["Alex", "boat.png", "fish.png (copy)"].map(String::from).to_vec(), true, host.model.canvas.state()));
        assert_eq!(app.status(), "Sam left. This copy is yours.");
        // A close asks about the copy, and then the own drawing is there.
        app.request_quit();
        assert!(app.confirm.is_some() && !app.quit);
        app.step(unsaved::Step::Dismiss);
        app.go_to((1, OWN));
        assert!(app.message == KEPT && KEPT.contains(versions::FOLDER) && app.whole().state() == own);
        assert!(app.status_kind() == super::super::StatusKind::Note);
        app.keeper.finish().unwrap();
        assert!(std::fs::read_dir(dir.join(versions::FOLDER)).unwrap().count() >= 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn a_close_from_another_s_drawing_asks_about_the_own_one() {
        let mut app = alex([open("fish.png", &["Sam"]), Said::Away, Said::Away]);
        app.put(line((5, 5), (50, 60)));
        let own = app.whole().state();
        let _host = visit(&mut app);
        app.request_quit();
        assert!(app.confirm.is_some() && !app.quit && !app.is_away() && app.whole().state() == own);
        app.step(unsaved::Step::Proceed(unsaved::Pending::Quit));
        assert!(app.quit);
    }
    /// The first who joins begins the session, and the user at the drawing need not notice.
    #[test]
    fn a_session_begins_and_ends_under_the_drawing_without_a_trace() {
        let mut app = alex([Said::Away, Said::Away, Said::Away]);
        for ops in [line((5, 5), (50, 60)), line((100, 5), (150, 60)), line((200, 5), (250, 60))] { app.put(ops); }
        app.clean = app.whole().state();
        let second = app.canvas().shows((125, 32), 3).unwrap();
        app.tool = SELECT;
        app.select_thing(second);
        let place = app.shown(second).unwrap().place();
        app.share(None);
        assert_eq!((app.session.as_ref().unwrap().core.model.name.as_str(), app.dirty(), app.title()), ("Alex", false, "Gus Kit".into()));
        assert_eq!(app.shown(app.selected().unwrap()).unwrap().place(), place);
        app.put(line((5, 200), (90, 200)));
        let state = app.whole().state();
        app.close_session();
        assert!(app.session.is_none() && app.whole().state() == state && app.dirty());
    }
    /// Two members click each other's drawing at the same moment. Each lets the other in while its own join is on its way,
    /// and then each looks at the other's drawing.
    #[test]
    fn two_who_open_each_other_s_drawing_do_not_wait_for_one_another() {
        let mut app = alex([open("fish.png", &["Sam"]), Said::Away, Said::Away]);
        app.put(line((5, 5), (50, 60)));
        let own = app.whole().state();
        app.joining = Some(Joining::new(collab::session_fixture(Core::join("Alex")), Instant::now()));
        assert!(app.lets_in());
        // Sam joins, as `welcome` has it.
        app.share(None);
        let mut sam = Core::join("Sam");
        app.session.as_mut().unwrap().core.connect(1);
        trade(&mut app.session.as_mut().unwrap().core, 1, &mut sam, 1);
        assert!(sam.model.complete && sam.model.canvas.state() == own && app.joining.is_some() && !app.is_away());
        // Then Sam's drawing is here. The own one is aside, with Sam in it.
        app.joining = None;
        visit(&mut app);
        assert!(app.visiting() && app.open_here()[0].here == [b"Sam".to_vec()]);
        app.go_to((1, OWN));
        assert!(app.whole().state() == own && app.live().is_some());
    }
    /// A visitor's New is a drawing without a name, and the others hear that of it at once.
    #[test]
    fn a_visitor_s_new_drawing_is_listed_without_the_old_name() {
        let mut app = alex([Said::Away, Said::Away, Said::Away]);
        app.put(line((5, 5), (50, 60)));
        (app.file, app.clean) = (Some("boat.png".into()), app.whole().state());
        app.share(None);
        let mut sam = Core::join("Sam");
        app.session.as_mut().unwrap().core.connect(1);
        trade(&mut app.session.as_mut().unwrap().core, 1, &mut sam, 1);
        assert_eq!(app.open_here()[0].name, b"boat.png");
        sam.begin(Vec::new());
        trade(&mut app.session.as_mut().unwrap().core, 1, &mut sam, 1);
        assert!(app.keep_session() && app.canvas().is_empty());
        assert_eq!((app.open_here()[0].name.as_slice(), app.title()), (UNTITLED.as_bytes(), "Gus Kit".into()));
    }
    /// The kernel refuses a longer title, and Gus Kit ends then.
    #[test]
    fn a_title_has_room_for_the_drawing_and_for_whose_it_is() {
        let most = libbreenix::window::abi::limits::MAX_TITLE;
        let long = "\u{e9}".repeat(MAX_NAME / 2);
        assert_eq!(title_of(&"x".repeat(60), "Sam"), format!("{} (Sam)", "x".repeat(58)));
        assert_eq!(title_of("a.png", &long[..56]), format!("a.png ({})", &long[..56]));
        for (drawing, member) in [(&long[..], &long[..]), (&long, "Sam"), ("fish.png", &long), ("", &long)] {
            let title = title_of(drawing, member);
            assert!(title.len() <= most && title.len() + 4 > most, "{title}: {}", title.len());
        }
    }
    #[test]
    fn a_setting_leaves_the_others_as_they_are() {
        let dir = std::env::temp_dir().join(format!("guskit-settings-{}", std::process::id()));
        let file = dir.join("deep/guskit");
        for (key, value) in [("sounds", "off"), ("sidebar", "on"), ("sidebar", "off")] { settings::put(&file, key, value).unwrap(); }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "sounds=off\nsidebar=off\n");
        assert_eq!((settings::get(&file, "sounds").as_deref(), settings::get(&file, "color")), (Some("off"), None));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
