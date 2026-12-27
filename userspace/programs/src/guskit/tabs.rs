//! The open drawings, a tab for each: this user's own, and those of other members that are visited.
//!
//! The drawing in front has its canvas, view, undo, file, and session in the `App` itself, where all that draws and is drawn
//! on finds them. Each other one keeps them in its `Page` and rests: it takes in what others send and does nothing else.
use super::{collab::{Core, Session}, change_panel, file_io::{Known, Look}, invalidate, part_of, restore::Load, sidebar::Place, unsaved, window_title, App, Clip, Drawing, Event, Handled, History, InputState, MenuBar, Panel, Rect, Theme, View, SELECT};
use libbui::widget::{tab_bar::{TabBar, TabEvent}, Widget};
use libcollab::{line, wire::{Id, Presence, Sight, BEFORE}};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const UNTITLED: &str = "Untitled";
/// How long the status line has news of a drawing that is not in front.
const NEWS: Duration = Duration::from_secs(8);
/// How long a drawing that closes waits at most for its owner's answer.
const MOMENT: Duration = Duration::from_millis(200);
/// How a line ends that says what became of another's drawing.
pub const YOURS: &str = "This copy is yours, not saved yet";

/// Another member's drawing: whose it is, and which visit it is on the line there.
#[derive(Clone)]
pub struct Visit { pub place: Place, pub member: String, pub drawing: String, pub link: u32, pub number: u32 }
impl Visit {
    pub fn on_line(&self) -> line::Visit { line::Visit { mine: false, visit: self.number, drawing: self.place.1 } }
}

pub struct Page {
    /// Its number for the others, which no other drawing of this run gets.
    pub id: u32,
    /// What it is called while it has no file.
    pub name: String,
    pub visit: Option<Visit>,
    /// A drawing from the last run that is not here yet.
    pub load: Load,
    /// The thing that was selected when another tab came to the front.
    picked: Option<Id>,
    /// What the drawing in front has in the `App`.
    rest: Option<Rest>,
}
struct Rest { view: View, history: History<Drawing>, clean: [u8; 32], file: Option<PathBuf>, known: Option<Known>, message: String, session: Option<Session> }
/// The same of any drawing, wherever it is.
struct Parts<'a> { view: &'a mut View, history: &'a mut History<Drawing>, clean: &'a mut [u8; 32], file: &'a mut Option<PathBuf>, known: &'a mut Option<Known>, message: &'a mut String, session: &'a mut Option<Session> }

pub struct Tabs {
    pub pages: Vec<Page>,
    pub front: usize,
    pub bar: TabBar,
    last: u32,
    /// Whether a press on the strip has the pointer.
    down: bool,
    /// The drawing that Host Session opened to everybody.
    pub hosted: Option<u32>,
    /// The drawing that the file worker saves.
    pub saves: u32,
    /// Whether the strip has other tabs, or another one in front, than the last frame showed.
    turned: bool,
    /// What happened to a drawing that is not in front.
    news: Option<(String, Instant)>,
    /// Whether the user closed the last one, so that the next run has none of them.
    pub closed: bool,
}
impl Default for Tabs {
    fn default() -> Self {
        let bar = TabBar::new(Rect::new(0, 0, 0, 0), vec![UNTITLED.as_bytes()], Theme::active()).closable().movable().with_add();
        Self { pages: vec![Page { id: 1, name: UNTITLED.into(), visit: None, load: Load::Done, picked: None, rest: None }], front: 0, bar, last: 1, down: false, hosted: None, saves: 1, turned: false, news: None, closed: false }
    }
}
impl Tabs {
    /// Number the drawings from there on. Only a run that has not begun to open any can.
    pub fn number_from(&mut self, id: u32) { (self.pages[0].id, self.last) = (id, id); }
    /// The tab of the drawing with that number, and the one with a drawing of another member.
    pub fn at(&self, id: u32) -> Option<usize> { self.pages.iter().position(|page| page.id == id) }
    pub fn visit_of(&self, place: Place) -> Option<usize> { self.pages.iter().position(|page| page.visit.as_ref().is_some_and(|visit| visit.place == place)) }
}
fn at_home(path: &Path) -> PathBuf { std::fs::canonicalize(path).unwrap_or_else(|_| path.into()) }
/// A drawing's name without the ending of its file.
pub fn stem(name: &str) -> &str { name.rsplit_once('.').filter(|(stem, ending)| !stem.is_empty() && ["gus", "png", "bmp"].iter().any(|e| ending.eq_ignore_ascii_case(e))).map_or(name, |(stem, _)| stem) }
fn file_name(file: Option<&Path>) -> Option<String> { file.and_then(Path::file_name).map(|name| super::group::plain(&name.to_string_lossy())) }

impl App {
    // ---- What each has ----

    pub fn page(&self) -> &Page { &self.tabs.pages[self.tabs.front] }
    pub fn page_mut(&mut self) -> &mut Page { &mut self.tabs.pages[self.tabs.front] }
    fn parts(&mut self, i: usize) -> Parts<'_> {
        match &mut self.tabs.pages[i].rest {
            Some(Rest { view, history, clean, file, known, message, session }) => Parts { view, history, clean, file, known, message, session },
            None => Parts { view: &mut self.view, history: &mut self.history, clean: &mut self.clean, file: &mut self.file, known: &mut self.known, message: &mut self.message, session: &mut self.session },
        }
    }
    fn has(&self, i: usize) -> (&History<Drawing>, Option<&Session>, Option<&Path>, &[u8; 32]) {
        match &self.tabs.pages[i].rest {
            Some(rest) => (&rest.history, rest.session.as_ref(), rest.file.as_deref(), &rest.clean),
            None => (&self.history, self.session.as_ref(), self.file.as_deref(), &self.clean),
        }
    }
    pub fn session_at(&self, i: usize) -> Option<&Session> { self.has(i).1 }
    pub fn known_at(&self, i: usize) -> Option<Known> { self.tabs.pages[i].rest.as_ref().map_or(self.known, |rest| rest.known) }
    /// Where the user looks on a drawing, or did, as a file has it.
    pub fn look_kept_at(&self, i: usize) -> Look {
        let (at, percent) = self.tabs.pages[i].rest.as_ref().map_or(&self.view, |rest| &rest.view).middle();
        Look { at, zoom: (percent * 2.56).round() as u32 }
    }
    pub fn set_file(&mut self, i: usize, file: Option<PathBuf>) { *self.parts(i).file = file; }
    pub fn set_message(&mut self, i: usize, message: String) { *self.parts(i).message = message; }
    /// A drawing was saved there, as it was then.
    pub fn has_saved(&mut self, i: usize, path: PathBuf, state: [u8; 32], now: Known) {
        let Parts { file, clean, known, .. } = self.parts(i);
        (*file, *clean, *known) = (Some(path), state, Some(now));
    }
    /// A tab gets the drawing that it is for.
    pub fn set_drawing(&mut self, i: usize, history: History<Drawing>, clean: [u8; 32], known: Option<Known>) {
        let parts = self.parts(i);
        (*parts.history, *parts.clean, *parts.known) = (history, clean, known);
    }
    pub fn look_at(&mut self, i: usize, Sight { at, zoom }: Sight) {
        if self.stage.is_none() { self.parts(i).view.show(at, f64::from(zoom) / 2.56); }
    }
    pub fn file_at(&self, i: usize) -> Option<&Path> { self.has(i).2 }
    /// All of a drawing, also what this user did that its host has not answered yet.
    pub fn whole_at(&self, i: usize) -> &Drawing {
        let (history, session, ..) = self.has(i);
        session.map_or_else(|| history.canvas(), |s| s.core.model.whole())
    }
    /// Whether a drawing is another's, and live. Nothing of it is this user's to save.
    pub fn is_visit(&self, i: usize) -> bool { self.session_at(i).is_some_and(|s| s.core.model.role == "peer" && s.core.model.state != "disconnected") }
    /// Whether its owner has not answered all that this user did there yet, so that it may never have come.
    fn unanswered_at(&self, i: usize) -> bool { self.is_visit(i) && self.session_at(i).is_some_and(|s| s.core.model.waits()) }
    /// Whether there is work of this user's to lose.
    pub fn unsaved_at(&self, i: usize) -> bool {
        let (.., file, clean) = self.has(i);
        let whole = self.whole_at(i);
        !self.is_visit(i) && whole.state() != *clean && (file.is_some() || !whole.is_bare())
    }
    pub fn name_at(&self, i: usize) -> String {
        let page = &self.tabs.pages[i];
        page.visit.as_ref().map(|visit| visit.drawing.clone()).or_else(|| file_name(self.file_at(i))).unwrap_or_else(|| page.name.clone())
    }
    /// The name of the drawing in front.
    #[cfg(test)]
    pub fn drawing_name(&self) -> String { self.name_at(self.tabs.front) }
    /// What its tab says: the name, and of another's whose it is, for which the ending makes room.
    fn label_at(&self, i: usize) -> String {
        let name = self.name_at(i);
        match &self.tabs.pages[i].visit { Some(visit) => super::group::title_of(stem(&name), &visit.member), None => name }
    }
    /// Those who have a drawing of this user's open, by name.
    pub fn guests_at(&self, i: usize) -> Vec<String> {
        self.session_at(i).filter(|s| s.core.model.role == "host" && s.core.model.state != "disconnected").map_or_else(Vec::new, |s| s.core.model.peers.values().cloned().collect())
    }
    pub fn session_of(&mut self, id: u32) -> Option<&mut Session> { let i = self.tabs.at(id)?; self.parts(i).session.as_mut() }
    /// The session of a visit over a line, also of one that is on its way.
    pub fn visit_on(&mut self, link: u32, number: u32) -> Option<&mut Session> {
        let is = |visit: &Visit| visit.link == link && visit.number == number;
        if self.joining.as_ref().is_some_and(|joining| joining.visit.as_ref().is_some_and(is)) { return self.joining.as_mut().map(|joining| &mut joining.session); }
        let i = self.tabs.pages.iter().position(|page| page.visit.as_ref().is_some_and(is))?;
        self.parts(i).session.as_mut()
    }
    /// Go through the visits over a line.
    pub fn each_visit(&mut self, link: u32, mut act: impl FnMut(&Visit, &mut Core)) {
        if let Some(joining) = &mut self.joining { if let Some(visit) = joining.visit.as_ref().filter(|visit| visit.link == link) { act(visit, &mut joining.session.core); } }
        for page in &mut self.tabs.pages {
            let session = match &mut page.rest { Some(rest) => &mut rest.session, None => &mut self.session };
            if let (Some(visit), Some(session)) = (page.visit.as_ref().filter(|visit| visit.link == link), session) { act(visit, &mut session.core); }
        }
    }
    pub fn visits_over(&self, link: u32) -> bool {
        self.tabs.pages.iter().filter_map(|page| page.visit.as_ref()).chain(self.joining.iter().filter_map(|joining| joining.visit.as_ref())).any(|visit| visit.link == link)
    }
    /// A line is gone, and with it whose drawings were visited over it.
    pub fn lose_visits(&mut self, link: u32) { self.each_visit(link, |_, core| core.closed(1, "receive")); }

    // ---- To another tab, a new one, and one less ----

    /// Bring a drawing to the front. What is in hand becomes a part of the one that it was begun on, and if a text cannot, that
    /// one stays in front.
    pub fn turn_to(&mut self, i: usize) -> bool {
        if i == self.tabs.front { return true; }
        if !self.place_all() { self.tabs.bar.set_selected(self.tabs.front); self.tabs.turned = true; return false; }
        self.page_mut().picked = self.select.id.filter(|_| self.tool == SELECT);
        self.deselect();
        // The pointer leaves the drawing with its user.
        let sight = self.sight();
        if let Some(session) = &mut self.session { session.core.look(sight); session.core.show(Presence::default()); }
        self.keep();
        self.swap(i);
        self.come_to_front();
        true
    }
    /// Put what the App has of the drawing in front into its page, and take the same of another one.
    fn swap(&mut self, i: usize) {
        let Some(new) = self.tabs.pages[i].rest.take() else { return };
        let Rest { view, history, clean, file, known, message, session } = new;
        let old = Rest {
            view: std::mem::replace(&mut self.view, view), history: std::mem::replace(&mut self.history, history), clean: std::mem::replace(&mut self.clean, clean),
            file: std::mem::replace(&mut self.file, file), known: std::mem::replace(&mut self.known, known), message: std::mem::replace(&mut self.message, message), session: std::mem::replace(&mut self.session, session),
        };
        self.page_mut().rest = Some(old);
        self.tabs.front = i;
        self.tabs.bar.set_selected(i);
        self.tabs.turned = true;
    }
    /// Everything that is about the drawing in front alone begins anew.
    fn come_to_front(&mut self) {
        // The window can have another size by now.
        self.view.set_window(part_of(self.layout.view));
        (self.travel, self.jiggle, self.slosh, self.progress) = Default::default();
        self.hands = Vec::new();
        self.cursors = self.fresh_cursors();
        self.screen.turn();
        // The others point where they last did.
        if let Some(model) = self.session.as_mut().map(|s| &mut s.core.model) { model.moved = model.pointers.keys().copied().collect(); }
        if let Some(id) = self.page_mut().picked.take().filter(|id| self.tool == SELECT && self.whole().thing(*id).is_some()) { self.select_thing(id); }
        self.bring_up();
        self.load_again();
        self.tree_stale = true;
    }
    /// Whether the tab in front has nothing that anybody could miss.
    fn is_pristine(&self) -> bool { self.file.is_none() && self.session.is_none() && self.page().load == Load::Done && self.history.undo_depth() == 0 && self.history.redo_depth() == 0 && self.whole().is_bare() }
    /// A name that no other drawing has.
    pub fn free_name(&self, name: &str) -> String {
        let taken = |name: &str| (0..self.tabs.pages.len()).any(|i| self.name_at(i) == name);
        std::iter::once(name.to_owned()).chain((2..).map(|n| format!("{name} {n}"))).find(|name| !taken(name)).unwrap_or_default()
    }
    /// A tab with a bare drawing after the others, which stays behind.
    pub fn add_page(&mut self, name: String) -> usize {
        self.tabs.last = self.tabs.last.wrapping_add(1);
        self.tabs.turned = true;
        let drawing = Drawing::default();
        let mut view = View::new(part_of(self.layout.view), self.layout.scale);
        if self.stage.is_some() { view.start_at((0, 0)); }
        let rest = Rest { view, clean: drawing.state(), history: History::new(drawing), file: None, known: None, message: String::new(), session: None };
        self.tabs.bar.add_tab(&name);
        self.tabs.pages.push(Page { id: self.tabs.last, name, visit: None, load: Load::Done, picked: None, rest: Some(rest) });
        self.tabs.pages.len() - 1
    }
    /// Have a tab in front for a drawing that comes: a new one, or the one in front if nothing was ever done there and `reuse`
    /// allows it.
    pub fn new_page(&mut self, reuse: bool) -> bool {
        if reuse && self.is_pristine() { self.message.clear(); self.look_home(); return self.place_all(); }
        let name = self.free_name(UNTITLED);
        let i = self.add_page(name);
        self.turn_to(i)
    }
    /// Bring the drawing to the front that has that file, if one does.
    pub fn show_file(&mut self, path: &Path) -> bool {
        let path = at_home(path);
        let found = (0..self.tabs.pages.len()).find(|&i| self.tabs.pages[i].visit.is_none() && self.file_at(i).is_some_and(|file| at_home(file) == path));
        found.is_some_and(|i| self.turn_to(i))
    }
    /// Close a tab, or ask first: about unsaved work, and when somebody else has the drawing open.
    pub fn request_close(&mut self, i: usize) {
        if self.confirm.is_some() || self.asking.is_some() || i >= self.tabs.pages.len() { return; }
        if i == self.tabs.front && !self.place_all() { return; }
        if !self.unsaved_at(i) && self.guests_at(i).is_empty() { return self.close_page(i); }
        // The question is about the drawing that one sees.
        if self.turn_to(i) { self.ask(unsaved::Pending::Close); }
    }
    /// Close a tab now. Whoever has the drawing open is told, and with the last tab the window closes.
    pub fn close_page(&mut self, i: usize) {
        self.hear_out(i..i + 1);
        if i == self.tabs.front {
            if self.tabs.pages.len() == 1 { self.keep(); self.leave_page(0); (self.tabs.closed, self.quit) = (true, true); return; }
            if !self.turn_to(if i + 1 < self.tabs.pages.len() { i + 1 } else { i - 1 }) { return; }
        }
        self.leave_page(i);
        self.keep_at(i);
        self.keeper.forget(self.tabs.pages[i].id);
        self.tabs.turned = true;
        self.tabs.pages.remove(i);
        self.tabs.bar.remove_tab(i);
        if i < self.tabs.front { self.tabs.front -= 1; }
    }
    /// End the session of a drawing, for whoever has it open or whoever's it is.
    pub fn leave_page(&mut self, i: usize) {
        self.own_again_at(i);
        let (name, unanswered) = (self.name_at(i), self.unanswered_at(i));
        let (id, visit) = (self.tabs.pages[i].id, self.tabs.pages[i].visit.take());
        let parts = self.parts(i);
        if let Some(mut session) = parts.session.take() {
            // Another's drawing goes with its session, but for work that may be nowhere else.
            if session.core.model.role == "host" || unanswered { *parts.history = History::new(session.core.model.whole().clone()); }
            session.finish();
            self.say_goodbye(id, visit.as_ref(), &mut session.core);
        }
        if unanswered {
            self.have_copy(i, &name);
            self.tabs.news = Some((format!("Your last work on \u{201c}{name}\u{201d} may not have arrived. A copy is in \u{201c}{}\u{201d}", super::versions::FOLDER), Instant::now()));
        }
        if self.tabs.hosted == Some(id) { self.end_hosting(); }
    }
    /// What was another's drawing is an unsaved one of this user's.
    fn have_copy(&mut self, i: usize, drawing: &str) {
        self.tabs.pages[i].name = self.free_name(&format!("{} (copy)", stem(drawing)));
        let blank = Drawing::default().state();
        let Parts { file, clean, .. } = self.parts(i);
        // One that this user saved is as far from its file as it was.
        if file.is_none() { *clean = blank; }
        self.keep_at(i);
    }
    /// Give the owners of some of the drawings a moment to answer what this user did last, before these close.
    pub fn hear_out(&mut self, pages: std::ops::Range<usize>) {
        let until = Instant::now() + MOMENT;
        while pages.clone().any(|i| self.unanswered_at(i)) && Instant::now() < until {
            self.converse(Instant::now());
            for i in pages.clone() { if let Some(session) = self.parts(i).session.as_mut() { session.poll(0); } }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.end_visits(Instant::now());
    }
    pub fn end_hosting(&mut self) {
        self.tabs.hosted = None;
        if let Some(group) = &mut self.group { group.door.open = false; }
    }

    // ---- Sessions ----

    /// Whether somebody can join a drawing now, if it is this user's and still here. A shape in the hand and a file on its way
    /// are about the drawing without a session.
    pub fn lets_in(&self, id: u32) -> Option<bool> {
        let i = self.tabs.at(id).filter(|&i| self.tabs.pages[i].visit.is_none() && !self.is_visit(i))?;
        match self.tabs.pages[i].load { Load::Done => {} Load::Waits(_) => return Some(false), Load::Failed(_) => return None }
        Some(i != self.tabs.front || self.live().is_some() || !self.select.drags() && !self.file_busy())
    }
    /// Begin the session of a drawing, unless it has one.
    pub fn share_page(&mut self, id: u32) {
        let Some(i) = self.tabs.at(id) else { return };
        if i == self.tabs.front { return self.share(None); }
        self.own_again_at(i);
        let name = self.my_name();
        let page = &mut self.tabs.pages[i];
        let Some(rest) = page.rest.as_mut().filter(|rest| rest.session.is_none()) else { return };
        let old = std::mem::replace(&mut rest.history, History::new(Drawing::default()));
        // The things have other numbers from now on.
        page.picked = page.picked.and_then(|id| old.canvas().number(id)).map(|local| Id { peer: BEFORE, local });
        let mut core = Core::host(&name, old.canvas().clone());
        let (at, percent) = rest.view.middle();
        core.look(Sight { at, zoom: (percent * 2.56).round() as u32 });
        rest.session = Some(Session::among(core));
    }
    /// A drawing whose session has ended is this user's own, with what can be taken back of it.
    pub fn own_again_at(&mut self, i: usize) {
        let Parts { history, session, .. } = self.parts(i);
        let Some(ended) = session.take_if(|s| s.core.model.state == "disconnected") else { return };
        *history = ended.core.into_history();
        if i == self.tabs.front { self.cursors = self.fresh_cursors(); }
    }
    pub fn own_again(&mut self) { self.own_again_at(self.tabs.front); }
    /// What stays of a visit that its owner ended, or that a lost computer did: an unsaved drawing of this user's. Returns
    /// whether there was one.
    pub fn end_visits(&mut self, now: Instant) -> bool {
        let ended: Vec<usize> = (0..self.tabs.pages.len()).filter(|&i| self.tabs.pages[i].visit.is_some() && !self.is_visit(i)).collect();
        for &i in &ended {
            let Some(visit) = self.tabs.pages[i].visit.take() else { continue };
            let mut why = Some("disconnected".to_owned());
            if let Some(mut session) = self.parts(i).session.take() {
                why.clone_from(&session.core.model.reason);
                // The owner has to hear of an end that began here, or of one that only this session had.
                self.say_goodbye(0, Some(&visit), &mut session.core);
                *self.parts(i).session = Some(session);
            }
            let Visit { member, drawing, .. } = visit;
            self.own_again_at(i);
            let (what, news) = match why.as_deref() {
                Some("disconnected") => (format!("{member} closed this drawing"), format!("{member} closed \u{201c}{drawing}\u{201d}. A copy is in its tab")),
                None | Some("receive" | "send") => (format!("{member} is away"), format!("{member} is away. A copy of \u{201c}{drawing}\u{201d} is in its tab")),
                Some(why) => { let what = format!("\u{201c}{drawing}\u{201d} is not live any more: {}", super::collab::plain(why)); (what.clone(), format!("{what}. A copy is in its tab")) }
            };
            self.have_copy(i, &drawing);
            let Parts { file, message, .. } = self.parts(i);
            *message = if file.is_none() { format!("{what}. {YOURS}") } else { what };
            if i != self.tabs.front { self.tabs.news = Some((news, now)); }
        }
        !ended.is_empty()
    }
    /// The news of a drawing that is not in front, for a while.
    pub fn news(&self) -> Option<&str> { self.tabs.news.as_ref().map(|(text, _)| text.as_str()) }
    /// Take in what the sessions of the other tabs have: their own sockets, if they have some. Returns whether the news in the
    /// status line are old.
    pub fn mind_the_rest(&mut self, now: Instant) -> bool {
        for page in &mut self.tabs.pages { if let Some(session) = page.rest.as_mut().and_then(|rest| rest.session.as_mut()) { session.poll(0); } }
        self.tabs.news.take_if(|(_, at)| now.duration_since(*at) >= NEWS).is_some()
    }

    // ---- The strip ----

    /// The strip with its labels and marks as they are now; returns the part of the window to draw again for it.
    pub fn follow_tabs(&mut self) -> Option<Clip> {
        let turned = std::mem::take(&mut self.tabs.turned);
        let mut changed = turned;
        for i in 0..self.tabs.pages.len() {
            let (label, mark) = (self.label_at(i), self.unsaved_at(i));
            changed |= self.tabs.bar.set_label(i, label) | self.tabs.bar.set_mark(i, mark);
        }
        // The drawing that came to the front has a zoom of its own too.
        changed.then(|| if turned { super::union(self.tabs_damage(), part_of(self.layout.zoom_control())) } else { self.tabs_damage() })
    }
    pub fn lay_out_tabs(&mut self) {
        let r = self.layout.logical(self.layout.tabs);
        self.tabs.bar.set_rect(r);
        self.tabs.bar.layout(Theme::active());
    }
    fn tab_event(&mut self, event: TabEvent) {
        match event {
            TabEvent::None => {}
            TabEvent::Selected(i) => { self.turn_to(i); }
            TabEvent::Close(i) => self.request_close(i),
            TabEvent::Add => self.action(super::NEW),
            TabEvent::Moved { from, to } => {
                self.tabs.pages.swap(from, to);
                self.tabs.front = self.tabs.bar.selected();
            }
        }
    }
    /// A key that goes to another tab, or that makes one; returns whether it was one.
    pub fn tab_key(&mut self, input: &libbui::KeyInput<'_>) -> bool {
        use libbui::Key;
        if input.key == Key::Tab && input.ctrl {
            let event = self.tabs.bar.key(input);
            self.tab_event(event);
            return true;
        }
        if input.key != Key::Char || !input.primary() || input.alt || input.shift { return false; }
        let to = match input.text.as_bytes() {
            [b't' | b'T'] => { self.action(super::NEW); None }
            [b'9'] => Some(self.tabs.pages.len() - 1),
            [n @ b'1'..=b'8'] => Some(usize::from(n - b'1')).filter(|&i| i < self.tabs.pages.len()),
            _ => return false,
        };
        if let Some(i) = to { self.turn_to(i); }
        // bwm sends the letter again as typed text.
        self.picking.chord = Some(input.text.into());
        true
    }
    pub fn tab_nodes(&self) -> Vec<breengel::tree::Node> { self.tabs.bar.tree_nodes("tabs", Some("root"), self.logical_window(), Theme::active()) }
    pub fn draw_tabs(&self, fb: &mut super::Surface, theme: &Theme) { self.tabs.bar.draw(fb, theme); }
    pub fn tabs_damage(&self) -> Clip { part_of(self.layout.tabs) }
}

/// The pointer over the strip. Returns `None` for what is not the strip's.
pub fn pointer(app: &mut App, menu: &MenuBar, delivered: &breengel::Delivered, redraw: &mut bool) -> Option<Handled> {
    let (r, s) = (app.layout.logical(app.layout.tabs), app.layout.scale);
    // What a key opened or began since a press on the strip is about the drawing that was in front then, so the press ends.
    let taken = menu.is_open() || app.covered() || app.file_busy();
    if taken && std::mem::take(&mut app.tabs.down) {
        app.tabs.bar.update(&InputState::from_raw(-1, -1, 0, 0, delivered.time_ns / 1_000_000));
        let part = app.tabs_damage();
        invalidate(app, redraw, Some(part));
    }
    // What a press began elsewhere keeps the pointer until its release.
    let free = !(taken || app.panel.is_open() || app.hand_is_down() || app.travel.holds() || app.panel.down && !app.tabs.down);
    let now = delivered.time_ns / 1_000_000;
    let (event, over) = match delivered.event {
        Event::MouseButton { button: breengel::buttons::LEFT, pressed, x, y } => {
            let (x, y) = (x / s, y / s);
            if pressed { app.tabs.down = free && r.contains(x, y); }
            if !app.tabs.down { return None; }
            app.tabs.down = pressed;
            (app.tabs.bar.update(&InputState::from_raw(x, y, u32::from(pressed), u32::from(!pressed), now)), true)
        }
        Event::MouseMove { x, y } => {
            let (x, y, down) = (x / s, y / s, u32::from(app.tabs.down));
            let over = app.tabs.down || free && r.contains(x, y);
            let (x, y) = if over { (x, y) } else { (-1, -1) };
            (app.tabs.bar.update(&InputState::from_raw(x, y, down, down, now)), over)
        }
        Event::Scroll { delta_x, delta_y } if free && r.contains(app.pointed.0 / s, app.pointed.1 / s) => {
            app.tabs.bar.scroll_by(if delta_x != 0 { delta_x } else { -delta_y });
            (TabEvent::None, true)
        }
        Event::PointerLeave { .. } if app.tabs.down => return Some(Handled::NoChange),
        Event::PointerLeave { .. } | Event::PointerCancel => {
            app.tabs.down = false;
            (app.tabs.bar.update(&InputState::from_raw(-1, -1, 0, 0, now)), false)
        }
        _ => return None,
    };
    let shows = app.tabs.bar.last_update_redraw();
    app.tab_event(event);
    if event != TabEvent::None { invalidate(app, redraw, None); } else if shows { let part = app.tabs_damage(); invalidate(app, redraw, Some(part)); }
    if !over { return None; }
    // A pointer that came here left the palette, and its tooltip.
    let left = change_panel(app, redraw, Panel::leave);
    Some(if shows || left || event != TabEvent::None { Handled::Redraw } else { Handled::NoChange })
}

/// The window's title for a drawing without a session of its own name.
pub fn title(app: &App) -> Option<String> {
    let page = app.page();
    if let Some(visit) = &page.visit { return Some(super::group::title_of(&visit.drawing, &visit.member)); }
    let own = app.session.as_ref().is_none_or(|s| s.core.model.role == "host");
    (own && app.group.is_some() && app.tabs.hosted != Some(page.id)).then(|| window_title(None, app.file.as_deref()))
}
