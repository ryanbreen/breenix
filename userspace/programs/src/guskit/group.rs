//! What the user group (`members`) has open, and going from one drawing to another.
//!
//! While Gus Kit runs, the other members can open the user's own drawings, over one line to each (`lines`). A drawing's
//! session begins with the first who opens it. A click in the `sidebar` goes to a drawing's tab, or opens another's in a new
//! one. Everybody hears which drawing the others look at, and the sidebar has their avatars on it.
use super::{collab::{Core, Session}, cursors::{color_at, Cursors}, door::Door, joining::Joining, lines::Lines, members::{self, Asker, Member, Said}, restore::Load, settings, sidebar::{Face, Item, Place, Row, Sidebar}, tabs::Visit,
    App, Clip, Event, Handled, InputState, Layout, MenuBar, Panel, Rect, Theme};
use libbreenix::{io::{poll_events::POLLIN, PollFd}, types::Fd};
use libcollab::{endpoint::COLLAB_PORT, host::VERSION, wire::{Id, Looks, Open, BEFORE, MAX_NAME, MAX_OPEN}};
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The sidebar goes where it would leave the image less room than this, in logical units.
const ROOM: i32 = 480;

pub struct Group {
    pub members: Vec<Member>,
    pub asker: Asker,
    pub door: Door,
    /// The connections to the others.
    pub lines: Lines,
    pub bar: Sidebar,
    /// Whether the user wants the sidebar, which Gus Kit remembers in that file.
    pub shown: bool,
    settings: PathBuf,
}
impl Group {
    /// The user's group, if a file names somebody else.
    pub fn of(home: &Path) -> Option<Self> {
        let members = members::read(home);
        // A number that no other running Gus Kit has.
        let key = RandomState::new().hash_one(std::process::id()).max(1);
        members.iter().any(|m| !m.is_own()).then(|| { let asker = Asker::start(&members, key, own_name(&members)); Self::new(members, asker, key, home.join(settings::FILE)) })
    }
    fn new(members: Vec<Member>, asker: Asker, key: u64, settings: PathBuf) -> Self {
        let port = members.iter().find(|m| m.is_own()).map_or(COLLAB_PORT, |m| m.port);
        let shown = settings::get(&settings, "sidebar").as_deref() != Some("off");
        Self { members, asker, door: Door::new(port), lines: Lines::new(key), bar: Sidebar::default(), shown, settings }
    }
    /// The user's own place in the file, past its end if no line has it.
    fn own(&self) -> usize { self.members.iter().position(Member::is_own).unwrap_or(self.members.len()) }
    /// What the others know the user by.
    pub fn name(&self) -> &str { own_name(&self.members) }
    /// Each member's color, the same on every computer whose file has the same names.
    pub fn colors(&self) -> Vec<(String, [u8; 3])> {
        let mut names: Vec<_> = self.members.iter().map(|m| m.name.clone()).collect();
        names.sort();
        names.dedup();
        names.into_iter().enumerate().map(|(i, name)| (name, color_at(i))).collect()
    }
    /// The layout of a client of that size, with the sidebar if it is wanted and leaves the image enough room.
    pub fn layout(group: Option<&Self>, scale: u32, width: u32, height: u32) -> Layout {
        let with = |people| Layout::with_people(scale, Theme::active(), people, width, height);
        group.filter(|g| g.shown).map(|_| with(Theme::active().sidebar.width)).filter(|l| l.view.w >= ROOM * l.scale).unwrap_or_else(|| with(0))
    }
    /// Who comes from an address: of members that share one, as guests of the same computer do, the one of that name.
    fn who(&self, address: [u8; 4], name: &[u8]) -> Option<usize> {
        let there = self.asker.at(address);
        there.iter().copied().find(|&i| self.members[i].name.as_bytes() == name).or_else(|| there.first().copied()).filter(|&i| i != self.own())
    }
}
fn own_name(members: &[Member]) -> &str { members.iter().find(|m| m.is_own()).map_or("Somebody", |m| &m.name) }
/// The title of a window with another's drawing: its name, and whose it is. Where both are too long for a title, each
/// keeps about half of it.
pub fn title_of(drawing: &str, member: &str) -> String {
    let room = libbreenix::window::abi::limits::MAX_TITLE - " ()".len();
    let member = super::cut(member, room.saturating_sub(drawing.len()).max(room / 2));
    format!("{} ({member})", super::cut(drawing, room - member.len()))
}
/// A name as a line shows it and an answer has it.
pub fn plain(name: &str) -> String {
    let mut name = name.replace(char::is_control, "\u{fffd}");
    while name.len() > MAX_NAME { name.pop(); }
    name
}
fn text(bytes: &[u8]) -> String { plain(&String::from_utf8_lossy(bytes)) }

impl App {
    /// Have the user group. Two Gus Kits of one member can run on one computer, and the others tell a member's drawings
    /// apart by their numbers alone, so each run begins at another one.
    pub fn have_group(&mut self, group: Option<Group>) {
        if let Some(key) = group.as_ref().map(|group| group.lines.key()) { self.tabs.number_from((key ^ key >> 32) as u32); }
        self.group = group;
    }
    pub fn fresh_cursors(&self) -> Cursors { Cursors::of(self.group.as_ref().map(Group::colors).unwrap_or_default()) }
    /// What a session has this user as.
    pub fn my_name(&self) -> String { self.group.as_ref().map_or("Somebody", Group::name).to_owned() }
    /// Whether Host Session has something to do: it opens the drawing in front to everybody, one drawing at a time.
    pub fn can_host(&self) -> bool { !self.is_visit(self.tabs.front) && self.page().load == Load::Done && self.tabs.hosted.is_none() }
    pub fn can_join(&self) -> bool { self.joining.is_none() }

    /// What this user has open, for the other members. A drawing that could not be opened again is none.
    pub fn open_here(&self) -> Vec<Open> {
        let own = (0..self.tabs.pages.len()).filter(|&i| !self.is_visit(i) && self.tabs.pages[i].visit.is_none() && !matches!(self.tabs.pages[i].load, Load::Failed(_)));
        own.take(MAX_OPEN).map(|i| Open { id: self.tabs.pages[i].id, name: plain(&self.name_at(i)).into_bytes() }).collect()
    }
    /// The drawing that this user looks at, if a member has it: by whose it is, and its number there.
    fn looked_at(&self) -> Option<Place> {
        let own = self.group.as_ref()?.own();
        if self.hidden { return None; }
        match &self.page().visit { Some(visit) => Some(visit.place), None => (!self.is_visit(self.tabs.front)).then_some((own, self.page().id)) }
    }
    /// The same as that member hears it.
    pub fn looks_for(&self, member: usize) -> Looks {
        let (Some(group), Some((of, id))) = (&self.group, self.looked_at()) else { return Looks::Nowhere };
        if of == group.own() { Looks::Mine(id) } else if of == member { Looks::Yours(id) } else { Looks::Of(group.members[of].name.clone().into_bytes(), id) }
    }
    /// The sidebar's rows: this user, and then the others as the file has them.
    fn people(&self) -> Vec<Row> {
        let Some(group) = &self.group else { return Vec::new() };
        let (colors, own, said, now_at) = (group.colors(), group.own(), group.asker.said(), self.looked_at());
        let face = |name: String| Face { color: colors.iter().find(|(known, _)| *known == name).map_or([104, 104, 112], |(_, color)| *color), name };
        // Everybody with the drawing that they look at, oneself first.
        let mut here: Vec<(Place, String)> = now_at.map(|at| (at, group.name().into())).into_iter().collect();
        for (i, member) in group.members.iter().enumerate().filter(|(i, _)| *i != own) {
            let at = match group.lines.told(i).map(|(looks, _)| looks) {
                Some(Looks::Mine(id)) => Some((i, *id)),
                Some(Looks::Yours(id)) => Some((own, *id)),
                Some(Looks::Of(name, id)) => group.members.iter().position(|m| m.name.as_bytes() == name).map(|of| (of, *id)),
                Some(Looks::Nowhere) | None => None,
            };
            here.extend(at.map(|at| (at, member.name.clone())));
        }
        let shown = match &self.page().visit { Some(visit) => visit.place, None => (own, self.page().id) };
        let row = |member: usize, open: &Open, strangers: Vec<String>| {
            let place = (member, open.id);
            let faces = here.iter().filter(|(at, _)| *at == place).map(|(_, name)| name.clone()).chain(strangers).map(face).collect();
            Row::new(Item::Drawing { place, faces, shown: shown == place }, text(&open.name))
        };
        let mut rows = vec![Row::new(Item::Member, if own < group.members.len() { group.name() } else { "You" })];
        for open in self.open_here() {
            // Whoever joined by the address of this computer is in no file, and has no line to say more on.
            let guests = self.tabs.at(open.id).map_or_else(Vec::new, |i| self.guests_at(i));
            rows.push(row(own, &open, guests.into_iter().filter(|name| group.members.iter().all(|m| m.name != *name)).collect()));
        }
        if !group.door.listens() { rows.push(Row::new(Item::Note, "Another Gus Kit is open here. The others reach that one first.")); }
        for (i, member) in group.members.iter().enumerate().filter(|(_, m)| !m.is_own()) {
            let name = &member.name;
            if let Some((_, drawings)) = group.lines.told(i) {
                rows.push(Row::new(Item::Member, name));
                rows.extend(drawings.iter().map(|open| row(i, open, Vec::new())));
                continue;
            }
            match said.get(i).unwrap_or(&Said::Away) {
                Said::Away => rows.push(Row::new(Item::Away, format!("{name} is away"))),
                Said::Other(version) => {
                    let what = if *version > VERSION { format!("{name} has a newer Gus Kit. Update this one to draw together.") } else { format!("{name} has an older Gus Kit, which needs an update to draw together.") };
                    rows.extend([Row::new(Item::Member, name), Row::new(Item::Note, what)]);
                }
            }
        }
        rows
    }

    /// The drawing that somebody gets who joins by this computer's address: the one that is open to all, or the one in
    /// front, or else the first of this user's own.
    fn for_strangers(&self) -> Option<u32> {
        let own = |i: usize| self.lets_in(self.tabs.pages[i].id).is_some();
        self.tabs.hosted.or_else(|| std::iter::once(self.tabs.front).chain(0..self.tabs.pages.len()).find(|&i| own(i)).map(|i| self.tabs.pages[i].id))
    }
    /// The members' turn in the window's loop: take in who comes, and who was found.
    pub fn attend(&mut self, now: Instant) {
        let to = self.for_strangers();
        let ready = to.is_some_and(|id| self.lets_in(id) == Some(true));
        let Some(group) = &mut self.group else { return };
        group.door.listen(now);
        let mut joining = Vec::new();
        for visitor in group.door.turn(now, ready, |address| !group.asker.at(address).is_empty()) {
            let Some(asks) = visitor.line else { joining.push(visitor); continue };
            let Some(member) = group.who(asks.address, &asks.name) else { continue };
            // SAFETY: the number is of a connection that the door owned and gave away here, so nothing else closes it.
            let socket = unsafe { std::net::TcpStream::from_raw_fd(visitor.fd.into_raw().raw() as i32) };
            group.lines.add(socket, member, false, asks.key, &visitor.bytes, now);
        }
        for member in 0..group.members.len() { if let Some(found) = group.asker.take(member) { group.lines.found(member, found, now); } }
        let Some(to) = to else { return };
        for visitor in joining {
            self.share_page(to);
            if let Some(session) = self.session_of(to) { session.adopt(visitor.fd, &visitor.bytes); }
        }
    }
    /// Bring the sidebar up to date; returns whether it changed.
    pub fn follow_people(&mut self) -> bool {
        let (rows, r) = (self.people(), self.sidebar());
        self.group.as_mut().is_some_and(|group| group.bar.show(rows, r, Theme::active()))
    }
    /// Whether there is more to wait for than the window's events.
    pub fn has_sockets(&self) -> bool { self.group.is_some() || self.joining.is_some() || (0..self.tabs.pages.len()).any(|i| self.session_at(i).is_some()) }
    /// What the window's loop waits for: its events, the members, and the sockets of the sessions that have some.
    pub fn waits(&self, window: Fd) -> Vec<PollFd> {
        let mut fds = vec![PollFd::new(window, POLLIN)];
        fds.extend(self.group.iter().flat_map(|group| group.door.waits()));
        fds.extend(self.group.iter().flat_map(|group| group.lines.waits()));
        fds.extend((0..self.tabs.pages.len()).filter_map(|i| self.session_at(i)).chain(self.joining.iter().map(|joining| &joining.session)).flat_map(Session::waits));
        fds
    }
    /// Begin the session of the drawing in front, unless it has one, as `name` or else as the file does. The user need not
    /// notice: what is in hand stays there, and so does what is selected.
    pub fn share(&mut self, name: Option<&str>) {
        self.own_again();
        if self.session.is_some() { return; }
        self.commit();
        let selected = self.select.id.and_then(|id| self.canvas().number(id));
        self.deselect();
        let name = name.map_or_else(|| self.my_name(), str::to_owned);
        self.session = Some(Session::among(Core::host(&name, self.canvas().clone())));
        self.cursors = self.fresh_cursors();
        // The things have other numbers from now on.
        if let Some(local) = selected { self.select_thing(Id { peer: BEFORE, local }); }
    }
    /// A click in the sidebar: go to that drawing's tab, or open one for it.
    pub fn go_to(&mut self, place: Place) {
        if self.covered() { return; }
        if self.file_busy() { self.message = format!("{}: file operation already in progress", self.file_io.status().unwrap_or("File operation")); return; }
        let Some(group) = &mut self.group else { return };
        let to = if place.0 == group.own() { self.tabs.at(place.1) } else { self.tabs.visit_of(place) };
        if let Some(i) = to { self.leave_join(); self.turn_to(i); return; }
        if self.joining.as_ref().and_then(|joining| joining.visit.as_ref()).is_some_and(|visit| visit.place == place) { return; }
        let open = group.lines.told(place.0).and_then(|(_, all)| all.iter().find(|open| open.id == place.1)).map(|open| text(&open.name));
        let (Some(drawing), Some((link, number))) = (open, group.lines.visit(place.0, place.1)) else { return };
        let (visit, name) = (Visit { place, member: group.members[place.0].name.clone(), drawing, link, number }, group.name().to_owned());
        self.leave_join();
        self.message.clear();
        self.joining = Some(Joining::visit(Session::among(Core::join(&name)), visit, Instant::now()));
    }
    /// The user wants another drawing than the one that is on its way, or it does not come. Its owner hears so, and lets
    /// nobody in later.
    pub fn leave_join(&mut self) {
        let Some(Joining { mut session, visit: Some(visit), .. }) = self.joining.take_if(|joining| joining.visit.is_some()) else { return };
        session.finish();
        self.say_goodbye(0, Some(&visit), &mut session.core);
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
pub(super) mod tests {
    use super::{super::{keeper::Keeper, layout, tabs::UNTITLED, tests::canvas_area_app, unsaved, versions, StatusKind, CLOSE, NEW, SELECT, UNDO}, *};
    use libbui::widget::dialog::{unsaved as buttons, DialogEvent};
    use libcollab::wire::DrawOp;
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    const PAINT: super::super::canvas::textures::Paint = super::super::canvas::textures::Paint { texture: 0, color: [200, 30, 40] };
    pub fn line(from: (i32, i32), to: (i32, i32)) -> Vec<DrawOp> { super::super::collab::stroke(2, 5, super::super::Style::Outline, PAINT, &[from, to]) }
    /// A member's Gus Kit, where the file names Alex, Sam, Kim, and Pat, whose addresses are all the same, and `said` what
    /// each of those is known to be.
    fn member(name: &str, key: u64, said: [Said; 4]) -> App {
        let mut app = canvas_area_app(1);
        app.stage = None;
        let of = |other: &str| if other == name { format!("{name} localhost") } else { format!("{other} {}-mac.local", other.to_lowercase()) };
        let (members, _) = members::parse(&["Alex", "Sam", "Kim", "Pat"].map(of).join("\n"));
        let asker = Asker::told(said.into_iter().zip([[192, 0, 2, 1]; 4]).collect());
        app.have_group(Some(Group::new(members, asker, key, PathBuf::new())));
        app.resize_view(1400, 900);
        app
    }
    fn alone(name: &str, key: u64) -> App { member(name, key, [Said::Away; 4]) }
    const NAMES: [&str; 4] = ["Alex", "Sam", "Kim", "Pat"];
    /// Connect two of them by a line that the first one began.
    fn connect(from: &mut App, to: &mut App) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let there = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (here, now) = (listener.accept().unwrap().0, Instant::now());
        let place = |app: &App| NAMES.iter().position(|name| *name == app.my_name()).unwrap();
        let (a, b) = (place(from), place(to));
        let key = |app: &App| app.group.as_ref().unwrap().lines.key();
        let (from_key, to_key) = (key(from), key(to));
        from.group.as_mut().unwrap().lines.add(there, b, true, to_key, &[], now);
        to.group.as_mut().unwrap().lines.add(here, a, false, from_key, &[], now);
    }
    /// What each one's window does in a turn of its loop, but for the frame.
    fn turn(app: &mut App, now: Instant) {
        app.tell(now, app.pointed, false);
        app.converse(now);
        app.mind_the_rest(now);
        app.end_visits(now);
        app.join_on(now);
        app.follow_people();
        app.follow_tabs();
    }
    fn turns(apps: &mut [&mut App]) { for _ in 0..12 { for app in &mut *apps { turn(app, Instant::now()); } std::thread::sleep(Duration::from_millis(1)); } }
    /// Alex and Sam, with a line between them, and three drawings each: a line at another height on each.
    fn two() -> (App, App) {
        let (mut alex, mut sam) = (alone("Alex", 5), alone("Sam", 7));
        for (app, names, y) in [(&mut alex, ["boat", "cat", "sun"], 0), (&mut sam, ["fish", "dog", "moon"], 50)] {
            for (i, name) in (0..).zip(names) {
                if i > 0 { app.action(NEW); }
                app.page_mut().name = name.into();
                app.put(line((10, y + i * 10), (90, y + i * 10)));
            }
        }
        connect(&mut alex, &mut sam);
        turns(&mut [&mut alex, &mut sam]);
        (alex, sam)
    }
    fn texts(app: &App) -> Vec<String> { app.people().into_iter().filter(|row| row.item != Item::Note).map(|row| row.text).collect() }
    /// The avatars on each drawing in the sidebar that has some.
    fn faces(app: &App) -> Vec<(String, Vec<String>)> {
        app.people().into_iter().filter_map(|row| match row.item { Item::Drawing { faces, .. } if !faces.is_empty() => Some((row.text, faces.into_iter().map(|face| face.name).collect())), _ => None }).collect()
    }
    fn on(drawing: &str, names: &[&str]) -> (String, Vec<String>) { (drawing.into(), names.iter().map(|name| (*name).into()).collect()) }
    /// A click on a drawing in the sidebar.
    fn click(app: &mut App, name: &str) {
        let place = app.people().into_iter().find_map(|row| match row.item { Item::Drawing { place, .. } if row.text == name => Some(place), _ => None }).unwrap_or_else(|| panic!("no {name} in {:?}", texts(app)));
        app.go_to(place);
    }
    fn session_of<'a>(app: &'a App, name: &str) -> Option<&'a Session> { app.session_at((0..app.tabs.pages.len()).find(|&i| app.name_at(i) == name)?) }

    #[test]
    fn the_sidebar_has_oneself_first_and_a_line_for_whoever_is_away() {
        let app = member("Alex", 5, [Said::Away, Said::Away, Said::Other(VERSION - 1), Said::Other(VERSION + 1)]);
        assert_eq!(texts(&app), ["Alex", UNTITLED, "Sam is away", "Kim", "Pat"]);
        assert_eq!(faces(&app), [on(UNTITLED, &["Alex"])]);
        let notes: Vec<_> = app.people().into_iter().filter(|row| row.item == Item::Note).map(|row| row.text).collect();
        assert!(notes[1].contains("Kim has an older Gus Kit") && notes[2].contains("Pat has a newer Gus Kit") && notes.len() == 3, "{notes:?}");
        // Everybody has a color of their own, by the names alone.
        let colors = app.group.as_ref().unwrap().colors();
        assert_eq!(colors.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["Alex", "Kim", "Pat", "Sam"]);
        assert!((1..4).all(|i| colors[..i].iter().all(|(_, color)| *color != colors[i].1)));
    }
    /// Both have all six drawings in the sidebar, with the avatar of each on the one in front there.
    #[test]
    fn everybody_sees_all_drawings_and_who_looks_at_which() {
        let (mut alex, mut sam) = two();
        assert_eq!(texts(&alex), ["Alex", "boat", "cat", "sun", "Sam", "fish", "dog", "moon", "Kim is away", "Pat is away"]);
        assert_eq!(texts(&sam), ["Sam", "fish", "dog", "moon", "Alex", "boat", "cat", "sun", "Kim is away", "Pat is away"]);
        assert_eq!(faces(&alex), [on("sun", &["Alex"]), on("moon", &["Sam"])]);
        assert_eq!(faces(&sam), [on("moon", &["Sam"]), on("sun", &["Alex"])]);
        // Nobody opened another's, so there is no session, and nothing of any drawing went over the line.
        assert!((0..3).all(|i| alex.session_at(i).is_none() && sam.session_at(i).is_none()));
        // Another tab, and then somebody else's drawing, where both stand side by side.
        alex.turn_to(0);
        turns(&mut [&mut alex, &mut sam]);
        assert_eq!(faces(&sam), [on("moon", &["Sam"]), on("boat", &["Alex"])]);
        click(&mut alex, "moon");
        turns(&mut [&mut alex, &mut sam]);
        assert_eq!((faces(&alex), faces(&sam)), (vec![on("moon", &["Alex", "Sam"])], vec![on("moon", &["Sam", "Alex"])]));
        assert_eq!((alex.tabs.pages.len(), alex.title(), alex.drawing_name()), (4, "moon (Sam)".into(), "moon".into()));
        // A hidden window looks at nothing.
        alex.hidden = true;
        turns(&mut [&mut alex, &mut sam]);
        assert_eq!(faces(&sam), [on("moon", &["Sam"])]);
        // A tab that closes is gone there too, and a new one is there.
        sam.close_page(0);
        sam.action(NEW);
        turns(&mut [&mut alex, &mut sam]);
        assert_eq!(texts(&alex)[4..8], ["Sam", "dog", "moon", UNTITLED]);
    }
    /// Many drawings are live over the one connection, each apart from the others, also behind another tab, and a click on
    /// one that is open goes to its tab.
    #[test]
    fn drawings_of_one_line_are_live_each_on_its_own() {
        let (mut alex, mut sam) = two();
        for name in ["fish", "dog", "moon"] { click(&mut alex, name); turns(&mut [&mut alex, &mut sam]); }
        click(&mut sam, "boat");
        turns(&mut [&mut alex, &mut sam]);
        assert_eq!((alex.tabs.pages.len(), sam.tabs.pages.len(), alex.tabs.front), (6, 4, 5));
        assert!(session_of(&alex, "cat").is_none() && session_of(&alex, "sun").is_none(), "nobody opened these");
        // Alex draws on each, and Sam on another one of them, which none has in front.
        for name in ["fish", "dog", "moon"] {
            click(&mut alex, name);
            alex.put(line((10, 300), (200, 300)));
            assert!(!alex.dirty() && alex.tabs.pages.len() == 6);
        }
        click(&mut sam, "dog");
        sam.put(line((10, 400), (200, 400)));
        turns(&mut [&mut alex, &mut sam]);
        for name in ["fish", "dog", "moon", "boat"] {
            let (one, other) = (session_of(&alex, name).unwrap(), session_of(&sam, name).unwrap());
            assert!(one.core.model.canvas.state() == other.core.model.canvas.state(), "{name}");
            assert_eq!(one.core.model.peer.log().len(), match name { "dog" => 2, "boat" => 0, _ => 1 }, "{name}");
        }
        // One takes back only what is theirs, and only there.
        alex.turn_to(alex.tabs.visit_of((1, sam.tabs.pages[1].id)).unwrap());
        alex.action(UNDO);
        turns(&mut [&mut alex, &mut sam]);
        assert!(sam.canvas().shows((100, 400), 3).is_some() && sam.canvas().shows((100, 300), 3).is_none());
        // To leave a drawing ends its session there alone.
        alex.close_page(alex.tabs.front);
        turns(&mut [&mut alex, &mut sam]);
        assert!(sam.guests_at(1).is_empty() && sam.guests_at(0) == ["Alex"] && alex.tabs.pages.len() == 5 && alex.confirm.is_none());
    }
    /// The pointer of another shows on the drawing that both look at, and goes when either looks elsewhere.
    #[test]
    fn a_pointer_shows_only_where_both_look() {
        let (mut alex, mut sam) = two();
        click(&mut alex, "moon");
        turns(&mut [&mut alex, &mut sam]);
        let points = |app: &App| app.session.as_ref().map_or(0, |s| s.core.model.pointers.values().filter(|p| p.at.is_some()).count());
        let r = alex.layout.view;
        let move_to = |app: &mut App, x: i32| { app.pointed = (r.x + x, r.y + 90); std::thread::sleep(Duration::from_millis(34)); };
        move_to(&mut alex, 100);
        turns(&mut [&mut alex, &mut sam]);
        assert_eq!(points(&sam), 1);
        alex.turn_to(0);
        turns(&mut [&mut alex, &mut sam]);
        assert_eq!(points(&sam), 0, "the pointer left with its user");
        move_to(&mut alex, 200);
        turns(&mut [&mut alex, &mut sam]);
        assert_eq!(points(&sam), 0);
    }
    /// What a closed or lost drawing leaves with the others is an unsaved drawing of theirs, which says so, and can be taken
    /// back step by step.
    #[test]
    fn a_drawing_that_its_owner_closes_or_loses_stays_with_the_others() {
        let dir = std::env::temp_dir().join(format!("guskit-ended-visit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (mut alex, mut sam) = two();
        alex.keeper = Keeper::new(dir.join(versions::FOLDER));
        for name in ["fish", "moon"] { click(&mut alex, name); turns(&mut [&mut alex, &mut sam]); alex.put(line((10, 300), (200, 300))); }
        turns(&mut [&mut alex, &mut sam]);
        let state = |app: &App, name: &str| session_of(app, name).unwrap().core.model.canvas.state();
        let (fish, moon) = (state(&sam, "fish"), state(&sam, "moon"));
        // Whoever closes one that others have open hears so first, also with nothing unsaved.
        sam.turn_to(2);
        sam.clean = sam.whole().state();
        sam.action(CLOSE);
        let says = format!("{:?}", sam.confirm.as_ref().unwrap().dialog.tree_nodes("confirm", None, sam.logical_window()));
        assert!(says.contains("Alex has \u{201c}moon\u{201d} open, and keeps a copy.") && says.contains("Close this drawing?"), "{says}");
        sam.answer(DialogEvent::Chose(buttons::CANCEL));
        assert!(sam.tabs.pages.len() == 3 && alex.is_visit(alex.tabs.front));
        sam.action(CLOSE);
        sam.answer(DialogEvent::Chose(buttons::DONT_SAVE));
        turns(&mut [&mut alex, &mut sam]);
        assert_eq!((sam.tabs.pages.len(), alex.drawing_name(), alex.dirty(), alex.whole().state() == moon), (2, "moon (copy)".into(), true, true));
        assert_eq!((alex.status(), alex.status_kind()), ("Sam closed this drawing. This copy is yours, not saved yet", StatusKind::Note));
        assert_eq!(faces(&alex)[0], on("moon (copy)", &["Alex"]));
        alex.action(super::super::SAVE_AS);
        assert_eq!(alex.picker.take().unwrap().name(), "moon (copy).gus");
        alex.action(UNDO);
        assert!(alex.whole().state() != moon && alex.can_undo() == (alex.undo_depth() > 0));
        // The computer of the other goes, and what is behind another tab stays as well.
        drop(sam);
        turns(&mut [&mut alex]);
        let i = (0..alex.tabs.pages.len()).find(|&i| alex.name_at(i) == "fish (copy)").unwrap();
        assert!(alex.unsaved_at(i) && alex.whole_at(i).state() == fish);
        assert!(texts(&alex).contains(&"Sam is away".into()) && alex.group.as_ref().unwrap().lines.told(1).is_none());
        alex.keeper.finish().unwrap();
        assert!(std::fs::read_dir(dir.join(versions::FOLDER)).unwrap().count() >= 2);
        std::fs::remove_dir_all(dir).unwrap();
    }
    /// A line on which nothing came for long is lost, as when a computer is switched off, and one of a lost network.
    #[test]
    fn a_silent_line_is_lost() {
        let (mut alex, mut sam) = two();
        click(&mut alex, "moon");
        turns(&mut [&mut alex, &mut sam]);
        let later = |s: u64| Instant::now() + Duration::from_secs(s);
        turn(&mut alex, later(11));
        assert!(alex.is_visit(3));
        turn(&mut alex, later(13));
        assert!(!alex.is_visit(3) && alex.unsaved_at(3) && alex.status().starts_with("Sam is away."), "{}", alex.status());
    }
    /// Two Gus Kits run on Sam's computer, and the sidebar has the drawings of the first. A click opens the
    /// drawing that it names all the same.
    #[test]
    fn a_click_opens_the_drawing_that_it_names_of_two_gus_kits_there() {
        let (mut alex, mut sam) = two();
        let mut other = alone("Sam", 9);
        other.page_mut().name = "whale".into();
        connect(&mut alex, &mut other);
        for _ in 0..2 { turns(&mut [&mut alex, &mut sam, &mut other]); }
        assert_eq!(texts(&alex)[4..8], ["Sam", "fish", "dog", "moon"]);
        click(&mut alex, "fish");
        turns(&mut [&mut alex, &mut sam, &mut other]);
        assert_eq!((alex.drawing_name(), sam.guests_at(0), other.guests_at(0).len()), ("fish".into(), vec!["Alex".into()], 0));
        assert!(alex.whole().state() == sam.whole_at(0).state());
    }
    /// What this user did on another's drawing just before it closes, and its owner never answers, is kept here.
    #[test]
    fn work_that_the_owner_did_not_answer_is_kept_when_the_drawing_closes() {
        let dir = std::env::temp_dir().join(format!("guskit-unanswered-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (mut alex, mut sam) = two();
        for name in ["fish", "dog", "moon"] { click(&mut alex, name); turns(&mut [&mut alex, &mut sam]); alex.put(line((10, 300), (200, 300))); turns(&mut [&mut alex, &mut sam]); }
        // All of it is there, so nothing stays here.
        alex.keeper = Keeper::new(dir.join(versions::FOLDER));
        alex.close_page(5);
        alex.keeper.finish().unwrap();
        assert!(alex.news().is_none() && !dir.exists());
        // Sam's computer says nothing any more, and nobody knows that yet.
        for i in [3, 4] { alex.turn_to(i); alex.put(line((10, 400), (200, 400))); }
        let (fish, dog) = (alex.whole_at(3).state(), alex.whole_at(4).state());
        assert!(!alex.unsaved_at(4));
        alex.close_page(4);
        assert_eq!(alex.news(), Some("Your last work on \u{201c}dog\u{201d} may not have arrived. A copy is in \u{201c}Gus Kit Versions\u{201d}"));
        alex.keeper.finish().unwrap();
        let kept: Vec<_> = std::fs::read_dir(dir.join(versions::FOLDER)).unwrap().map(|e| super::super::file_io::open_copy(e.unwrap().path()).unwrap()).collect();
        let [(super::super::file_io::Completion::Opened { image, .. }, true)] = &kept[..] else { panic!("{} copies", kept.len()) };
        assert!(image.state() == dog);
        // Gus Kit ends: that one is open again the next time.
        alex.hear_out(0..4);
        alex.leave_page(3);
        assert_eq!((alex.name_at(3), alex.unsaved_at(3), alex.whole_at(3).state()), ("fish (copy)".into(), true, fish));
        alex.keeper.finish().unwrap();
        assert!(alex.keeper.copy(alex.tabs.pages[3].id).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }
    /// Whoever gives up on a drawing that its owner still reads from a file is no guest of it afterwards.
    #[test]
    fn who_gives_up_is_not_let_in_later() {
        let (mut alex, mut sam) = two();
        sam.tabs.pages[0].load = Load::Waits(Default::default());
        click(&mut alex, "fish");
        turns(&mut [&mut alex, &mut sam]);
        assert!(alex.joining.is_some() && alex.join_on(Instant::now() + super::super::joining::PATIENCE));
        assert!(alex.joining.is_none() && alex.status().starts_with("Could not open \u{201c}fish\u{201d}"), "{}", alex.status());
        turns(&mut [&mut alex, &mut sam]);
        sam.tabs.pages[0].load = Load::Done;
        turns(&mut [&mut alex, &mut sam]);
        assert!(sam.session_at(0).is_none() && sam.guests_at(0).is_empty());
        // The next try is let in.
        click(&mut alex, "fish");
        turns(&mut [&mut alex, &mut sam]);
        assert_eq!((sam.guests_at(0), alex.drawing_name()), (vec!["Alex".into()], "fish".into()));
    }
    /// A session whose queue is full on either side ends on both, and the others on the line go on.
    #[test]
    fn a_full_queue_ends_a_visit_on_both_sides() {
        use libcollab::queue::QUEUE_LIMIT;
        for of_sam in [true, false] {
            let (mut alex, mut sam) = two();
            for name in ["fish", "moon"] { click(&mut alex, name); turns(&mut [&mut alex, &mut sam]); }
            let (app, conn) = if of_sam { (&mut sam, super::super::collab::OVER_LINES + 2) } else { (&mut alex, 1) };
            app.session.as_mut().unwrap().core.queues.enqueue(conn, &vec![0; QUEUE_LIMIT]).unwrap();
            app.put(line((10, 300), (200, 300)));
            turns(&mut [&mut alex, &mut sam]);
            assert!(sam.guests_at(2).is_empty() && sam.guests_at(0) == ["Alex"], "of Sam: {of_sam}");
            assert_eq!((alex.drawing_name(), alex.dirty(), alex.is_visit(3)), ("moon (copy)".into(), true, true));
            assert_eq!((alex.status(), alex.status_kind()), ("\u{201c}moon\u{201d} is not live any more: the network is too slow for it. This copy is yours, not saved yet", StatusKind::Note));
        }
    }
    /// Both began a line at the same moment, and both visit already: each goes on, and the spare one goes when it is free.
    #[test]
    fn of_two_lines_between_the_same_two_one_stays() {
        let (mut alex, mut sam) = two();
        connect(&mut sam, &mut alex);
        for _ in 0..3 { turns(&mut [&mut alex, &mut sam]); }
        let lines = |app: &App| app.group.as_ref().unwrap().lines.waits().count();
        assert_eq!((lines(&alex), lines(&sam)), (1, 1));
        click(&mut alex, "fish");
        click(&mut sam, "boat");
        turns(&mut [&mut alex, &mut sam]);
        assert!(session_of(&alex, "fish").is_some() && session_of(&sam, "boat").is_some());
        assert_eq!(texts(&alex)[4..8], ["Sam", "fish", "dog", "moon"]);
    }
    /// The question before Gus Kit ends names everything unsaved and whoever has a drawing open, and another's drawing is
    /// neither.
    #[test]
    fn a_quit_asks_once_about_all_that_is_unsaved() {
        let (mut alex, mut sam) = two();
        click(&mut alex, "moon");
        click(&mut sam, "cat");
        turns(&mut [&mut alex, &mut sam]);
        alex.request_quit();
        let question = alex.confirm.as_ref().expect("a question");
        let says = format!("{:?}", question.dialog.tree_nodes("confirm", None, alex.logical_window()));
        assert_eq!(question.dialog.title(), "Save changes to 3 drawings?");
        assert!(says.contains("\u{201c}boat\u{201d}, \u{201c}cat\u{201d}, and \u{201c}sun\u{201d} are not saved.") && says.contains("Sam has \u{201c}cat\u{201d} open"), "{says}");
        alex.step(unsaved::Step::Proceed(unsaved::Pending::Quit));
        assert!(alex.quit);
        for i in 0..alex.tabs.pages.len() { alex.leave_page(i); }
        alex.group.as_mut().unwrap().lines.finish();
        turns(&mut [&mut sam]);
        assert!(sam.status().starts_with("Alex closed this drawing."), "{}", sam.status());
    }
    #[test]
    fn the_sidebar_moves_all_the_rest_to_the_right_and_goes_where_the_drawing_needs_the_room() {
        let app = alone("Alex", 5);
        let (with, people) = (app.layout, app.layout.people.w);
        let without = Layout::new(1, 1400 - people as u32, 900);
        let moved = |r: Rect| Rect::new(r.x + people, r.y, r.w, r.h);
        assert!(people > 0 && with.people.right() == with.sidebar.x);
        for (a, b) in [(without.well, with.well), (without.popover, with.popover), (without.sv, with.sv), (without.controls(), with.controls()), (without.size_card, with.size_card), (without.view, with.view), (without.tabs, with.tabs), (without.zoom[2], with.zoom[2]), (without.client, with.client)] { assert_eq!(moved(a), b); }
        assert_eq!(with.open_popover(super::super::Well::Texture, Theme::active()).rect(), with.texture_popover);
        assert!(layout::Layout::new(1, 1400, 900).people.w == 0);
        let narrow = |width| Group::layout(app.group.as_ref(), 1, width, 900);
        assert!(narrow(800).people.w == 0 && narrow(1000).people.w == people && narrow(1000).view.w >= ROOM);
    }
    /// The first who joins begins the session, and the user at the drawing need not notice.
    #[test]
    fn a_session_begins_and_ends_under_the_drawing_without_a_trace() {
        let mut app = alone("Alex", 5);
        for ops in [line((5, 5), (50, 60)), line((100, 5), (150, 60)), line((200, 5), (250, 60))] { app.put(ops); }
        app.clean = app.whole().state();
        let second = app.canvas().shows((125, 32), 3).unwrap();
        app.tool = SELECT;
        app.select_thing(second);
        let place = app.shown(second).unwrap().place();
        app.share(None);
        assert_eq!((app.session.as_ref().unwrap().core.model.name.as_str(), app.dirty(), app.title()), ("Alex", false, "Gus Kit".into()));
        assert_eq!(app.shown(app.selected().unwrap()).unwrap().place(), place);
        // Behind another tab it goes on, and what was selected is so again.
        app.action(NEW);
        app.turn_to(0);
        assert_eq!(app.shown(app.selected().unwrap()).unwrap().place(), place);
        app.put(line((5, 200), (90, 200)));
        let state = app.whole().state();
        app.leave_page(0);
        assert!(app.session.is_none() && app.whole().state() == state && app.dirty());
    }
    /// A drawing goes on where its user looked, with its steps of undo and its selection, and the tools stay as they are.
    #[test]
    fn a_tab_has_all_that_is_its_drawing_s_and_the_tools_are_everybody_s() {
        let mut app = alone("Alex", 5);
        app.put(line((5, 5), (50, 60)));
        app.put(line((9, 80), (50, 60)));
        (app.file, app.clean) = (Some("boat.gus".into()), app.whole().state());
        app.view.show((40, -3000), 50.0);
        let (own, look) = (app.whole().state(), app.sight());
        app.action(NEW);
        (app.tool, app.selected_color) = (3, Some([1, 2, 3]));
        assert_eq!((app.drawing_name(), app.view.percent(), app.undo_depth(), app.file.is_none()), (UNTITLED.into(), 100, 0, true));
        app.turn_to(0);
        assert_eq!((app.whole().state(), app.sight(), app.undo_depth(), app.drawing_name(), app.dirty()), (own, look, 2, "boat.gus".into(), false));
        assert_eq!((app.tool, app.selected_color), (3, Some([1, 2, 3])));
    }
    /// The kernel refuses a longer title, and Gus Kit ends then.
    #[test]
    fn a_title_has_room_for_the_drawing_and_for_whose_it_is() {
        let most = libbreenix::window::abi::limits::MAX_TITLE;
        let long = "\u{e9}".repeat(MAX_NAME / 2);
        assert_eq!(title_of(&"x".repeat(60), "Sam"), format!("{} (Sam)", "x".repeat(58)));
        assert_eq!(title_of("a.gus", &long[..56]), format!("a.gus ({})", &long[..56]));
        for (drawing, member) in [(&long[..], &long[..]), (&long, "Sam"), ("fish.gus", &long), ("", &long)] {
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
