//! Gus Kit drawing window.
use breengel::{Color, Event, Handled, Surface, Window};
use libbui::{InputState, Rect, Theme, pointer::Followed, shortcut::Shortcut, widget::menu_bar::{Menu, MenuBar, MenuEvent, MenuItem}};
use libgfx;
use libgfx::{bitmap_font, shapes, ttf_font::{self, CachedFont}, surface::Rect as Clip};
use libbui::widget::{file_browser::Held, file_picker::{FileKind, FilePicker, PickerEvent}, status_line::StatusKind};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[path = "guskit/canvas.rs"] mod canvas;
#[path = "guskit/scene.rs"] mod scene;
use scene::{Drawing, Thing};
#[path = "guskit/collab.rs"] mod collab;
use libcollab::wire::{Change, DrawOp, Id, Presence};
#[path = "guskit/stroke.rs"] mod stroke;
#[path = "guskit/cursors.rs"] mod cursors;
use cursors::Cursors;
#[path = "guskit/node.rs"] mod node;
#[path = "guskit/session_dialog.rs"] mod session_dialog;
#[path = "guskit/members.rs"] mod members;
#[path = "guskit/door.rs"] mod door;
#[path = "guskit/sidebar.rs"] mod sidebar;
#[path = "guskit/group.rs"] mod group;
use group::Group;
#[path = "guskit/joining.rs"] mod joining;
use joining::Joining;
#[path = "guskit/unsaved.rs"] mod unsaved;
use libbui::widget::{dialog::{replace, Dialog, DialogEvent, Kind}, form::{Form, Row, Section}};
#[path = "guskit/save_barrier.rs"] mod save_barrier;
#[path = "no_replace.rs"] mod no_replace;
#[path = "guskit/versions.rs"] mod versions;
#[path = "guskit/file_io.rs"] mod file_io;
#[path = "guskit/keeper.rs"] mod keeper;
use file_io::Over;
use keeper::Keeper;
use versions::Seen;
use canvas::{textures::TEXTURES, Canvas, History, Point};

/// As much of a name as has room in a title.
fn cut(name: &str, room: usize) -> &str {
    let mut end = name.len().min(room);
    while !name.is_char_boundary(end) { end -= 1; }
    &name[..end]
}
/// The window's title: the session's name while there is one, else the drawing's file name.
fn window_title(session: Option<&str>, file: Option<&Path>) -> String {
    let room = libbreenix::window::abi::limits::MAX_TITLE;
    if let Some(name) = session { return format!("Gus Kit ({})", cut(name, room - "Gus Kit ()".len())); }
    // A control character in a file's name is not part of a title.
    let name = file.and_then(Path::file_name).map(|n| n.to_string_lossy().replace(char::is_control, "\u{fffd}"));
    name.map_or_else(|| "Gus Kit".into(), |n| cut(&n, room).into())
}

/// Why a session on `port` could not start.
fn session_trouble(port: u16, error: libbreenix::error::Error) -> String {
    match error {
        libbreenix::error::Error::Os(libbreenix::errno::Errno::EADDRINUSE) =>
            format!("Another program on this machine is using port {port}, perhaps another Gus Kit that hosts. Close it and try again."),
        error => format!("Session: {error}"),
    }
}

/// Give the window the title `next`, if it does not have it.
fn retitle<E>(title: &mut String, next: String, window: u64, set_title: impl FnOnce(u64, &[u8]) -> Result<u64, E>) -> Result<(), E> {
    if next != *title {
        set_title(window, next.as_bytes())?;
        *title = next;
    }
    Ok(())
}

#[path = "guskit/dimensions.rs"] mod dimensions;
// bwm's look, of which Gus Kit reads only the room its bars and a window's frame take.
#[allow(dead_code)]
#[path = "bwm/look.rs"] mod look;
#[path = "guskit/room.rs"] mod room;
/// The room bwm's chrome takes in the look the session chose, once `breengel::look::apply`
/// has run.
fn chrome_room() -> [u32; 2] {
    chrome().chrome_room()
}
/// bwm's look in the session's choice: the chrome's tones, accent, hairline and type, which
/// Gus Kit's palette continues.
fn chrome() -> &'static look::Look {
    look::Look::named(Theme::active_name()).unwrap_or(&look::Look::CURRENT)
}
#[path = "guskit/layout.rs"] mod layout;
use layout::Layout;
#[path = "guskit/status_row.rs"] mod status_row;
use status_row::StatusRow;
#[path = "guskit/panel.rs"] mod panel;
use panel::{Choice, Panel, Well};
#[path = "guskit/living.rs"] mod living;
use living::Living;
#[path = "guskit/piece.rs"] mod piece;
#[path = "guskit/lattice.rs"] mod lattice;
#[path = "guskit/bend.rs"] mod bend;
#[path = "guskit/jiggle.rs"] mod jiggle;
use jiggle::Jiggle;
#[path = "guskit/settings.rs"] mod settings;
#[path = "guskit/sounds.rs"] mod sounds;
use sounds::Sounds;
#[path = "guskit/polygon.rs"] mod polygon;
use polygon::{Polygon, Step};
#[path = "guskit/select.rs"] mod select;
use select::Select;
#[path = "guskit/letters.rs"] mod letters;
#[path = "guskit/text.rs"] mod text;
use text::{Faces, Text, Wrote};
#[path = "guskit/easel.rs"] mod easel;
#[path = "guskit/templates.rs"] mod templates;
#[path = "guskit/sheet.rs"] mod sheet;
use sheet::{Answer, Sheet};
#[path = "guskit/shelf.rs"] mod shelf;
use shelf::Errand;
use canvas::shape::{regular, Style, POLYGON};
use panel::Chosen;
const NAMES: [&str; 11] = ["pencil", "brush", "line", "rectangle", "circle", "fill", "eraser", "text", "pull", "polygon", "select"];
/// How wide each tool's line is until somebody chooses another width.
const FIRST_WIDTHS: [i32; 11] = [1, layout::LINES[0], 1, 1, 1, 1, layout::LINES[0], 1, 1, 1, 1];
/// The tool that writes, by its place in `NAMES`.
const TEXT: usize = 7;
/// The hand that pulls slime and lava, and paints nothing.
const PULL: usize = 8;
/// The arrow, which takes, moves, and resizes what is on the drawing.
const SELECT: usize = 10;
/// What the status line says while a polygon is drawn.
const CORNERS: &str = "Click the first corner or press Return to close it; Backspace takes back a corner";
const NEW: u16 = 1;
const QUIT: u16 = 2;
const UNDO: u16 = 3;
const REDO: u16 = 4;
const OPEN: u16 = 5;
const SAVE: u16 = 6;
const SAVE_AS: u16 = 7;
const HOST_SESSION: u16 = 8;
const JOIN_SESSION: u16 = 9;
const OPEN_VERSION: u16 = 10;
const FROM_TEMPLATE: u16 = 11;
const SOUNDS: u16 = 12;
const SIDEBAR: u16 = 13;
const SAVE_AS_TEMPLATE: u16 = 14;
/// What the status line says after a save, until the drawing changes again.
const SAVED: &str = "Saved";
const SAVED_STILL: &str = "Saved as a still picture; a PNG keeps lava and slime moving";
/// The timer a held press on a scroll bar's track scrolls on by.
const SCROLL: u64 = 1;
/// The timer that shows a tooltip once the pointer has rested.
const TIP: u64 = 2;
/// `SCROLL`, for the sidebar's own scroll bar.
const PEOPLE: u64 = 3;
/// `SCROLL`, for the sheet of templates.
const CARDS: u64 = 4;

/// Host Session and Join Session (ruling DEV-650 (4)): the toolkit's dialog around a form, its
/// fields checked by `session_dialog`'s model.
struct SessionDialog {
    model: session_dialog::Dialog,
    dialog: Dialog,
}
impl SessionDialog {
    const CANCEL: u32 = 0;
    const START: u32 = 1;
    /// The form's rows, which the published nodes are named after too.
    const ADDRESS: &str = "session-address";
    const NAME: &str = "session-name";
    fn new(mode: session_dialog::Mode, window: Rect) -> Self {
        let join = mode == session_dialog::Mode::Join;
        let (title, message) = if join {
            ("Join a Session", "Enter the address of the computer hosting the drawing.")
        } else {
            ("Host a Session", "Others on your network can join this drawing with its address.")
        };
        let mut form = Form::new(Rect::new(0, 0, 0, 0));
        let address = join.then(|| Row::field(Self::ADDRESS, "Address", 64));
        form.set_sections(vec![Section::new("").rows(address.into_iter().chain([Row::field(Self::NAME, "Your name", 64)]))]);
        let dialog = Dialog::new(title, message).with_form(form)
            .button(Self::CANCEL, "Cancel", Kind::Cancel)
            .button(Self::START, if join { "Join" } else { "Host" }, Kind::Default)
            .open(window, Theme::active());
        Self { model: session_dialog::Dialog::new(mode), dialog }
    }
    fn text(&self, key: &str) -> &str { self.dialog.form().map_or("", |form| form.text(key)) }
    fn address(&self) -> &str { self.text(Self::ADDRESS) }
    fn name(&self) -> &str { self.text(Self::NAME) }
    /// The model's verdict on an answer, its reason shown in the dialog when it refuses one.
    fn answer(&mut self, event: DialogEvent) -> Option<session_dialog::Outcome> {
        let outcome = match event {
            DialogEvent::Chose(Self::CANCEL) => self.model.cancel(),
            DialogEvent::Chose(Self::START) => self.model.submit(&self.address().to_owned(), &self.name().to_owned()),
            _ => return None,
        };
        if outcome == session_dialog::Outcome::Invalid { self.dialog.set_error(Some(self.model.status())); }
        Some(outcome)
    }
    /// The published nodes: `session-dialog`, whose status is the reason a start was refused,
    /// and its `session-address` and `session-name` fields.
    fn nodes(&self, message: &str, window: Rect, scale: i32) -> Vec<breengel::tree::Node> {
        let status = if self.model.status().is_empty() { message } else { self.model.status() };
        node::dialog(self.dialog.tree_nodes("session-dialog", Some("root"), window), "session-dialog", &[Self::ADDRESS, Self::NAME], serde_json::json!({"status": status}), scale)
    }
}
/// What the file picker keeps between uses in a run: the reader that lists and makes folders off
/// the drawing thread, the last folder shown, and what the pointer's events do not carry (the
/// modifiers last reported, whether their Shift keeps what is drawn regular, and whether the left button
/// is held), and the text of a Command chord the picker took, which bwm sends again as typed text.
#[derive(Default)]
struct Picking { files: breengel::folders::Reader, last: Option<Vec<u8>>, held: Held, regular: bool, down: bool, chord: Option<String> }
/// The images Gus Kit opens, and the kinds it saves.
fn image_kinds() -> Vec<FileKind> { vec![FileKind::new("Images", &["png", "bmp"])] }
fn save_kinds() -> Vec<FileKind> { vec![FileKind::new("PNG image", &["png"]), FileKind::new("BMP image", &["bmp"])] }
/// The colours the colour popover shows: the hue, the saturation and the value chosen, the
/// chosen swatch, the recent colors, and the texture; and the letters' font and size.
type Colors = (u16, u8, u8, Option<[u8; 3]>, [[u8; 3]; 8], u8, (usize, usize));
struct App {
    layout: Layout,
    /// The window's size: only its view of the image takes the pointer.
    window: (u32, u32),
    damage: Option<Clip>,
    width: usize, height: usize, history: History<Drawing>, clean: [u8; 32],
    tool: usize, hue: u16, sat: u8, val: u8,
    /// How wide each tool's line is, and the style of its shapes, once somebody chose one.
    widths: [i32; NAMES.len()], styles: [Option<Style>; NAMES.len()],
    /// A number in `TEXTURES`.
    texture: u8,
    /// The text that is being written, the fonts, and the one and the size chosen, by their places in
    /// the popover.
    text: Option<Text>, faces: Faces, font: usize, letters: usize,
    /// The stroke between a press and its release: a path, or the two points of a line or a shape,
    /// whose second one Shift may keep away from `aim`, where the pointer is.
    stroke: Option<Vec<Point>>, aim: Point,
    /// The polygon that is being drawn, from its first corner until it is closed.
    polygon: Option<Polygon>,
    selected_color: Option<[u8; 3]>, recent: [[u8; 3]; 8], quit: bool,
    /// The templates to start from, while they are shown, and their pictures, with one's own templates.
    sheet: Option<Sheet>, pictures: sheet::Pictures,
    /// The unsaved-changes question, while one is open.
    confirm: Option<unsaved::Question>,
    /// The palette's buttons, the colour well's popover, and the tooltip.
    panel: Panel,
    file: Option<PathBuf>,
    /// What `file` held when this window last opened or saved it: Save over that asks nothing. A
    /// session that ends leaves the drawing and its file as they are, so this stays too.
    known: Option<file_io::Known>,
    message: String, picker: Option<FilePicker>, picking: Picking,
    file_io: file_io::State,
    /// Save's question about another file at the drawing's name, and that name.
    asking: Option<(Dialog, PathBuf)>,
    /// Whether the picker named the save under way, which it then asks about.
    picked: bool,
    /// The file the open question is about: Replace is about this one alone.
    seen: Option<(PathBuf, Seen)>,
    /// Keeps the drawings nobody saved.
    keeper: Keeper,
    palette: Option<(u16, Surface)>,
    /// The palette's retained controls, and the choices they show.
    controls: Option<(panel::Controls, Surface)>,
    canvas_surface: Option<(Canvas, Surface)>,
    /// What moves on the screen, and its moment that `canvas_surface` shows.
    living: Living, shown: u32,
    /// The slime and the lava that somebody pulls or that still wobbles.
    jiggle: Jiggle,
    sounds: Sounds,
    /// What the Select tool chose, and the picture with what is in hand.
    select: Select,
    session: Option<collab::Session>,
    /// The session that is being joined, while the window still has its own drawing.
    joining: Option<Joining>,
    /// Where the others in the session point.
    cursors: Cursors,
    /// Whether anything but `cursors` changed since the window's tree was last published.
    tree_stale: bool,
    session_dialog: Option<SessionDialog>,
    /// The people who draw together, if a file names any: what they have open, and the way there.
    group: Option<Group>,
}
impl App {
    fn resize_view(&mut self, width: u32, height: u32) {
        self.window = (width, height);
        // The picker is laid out inside the client, so a resize lays it out again. The image
        // stays scrolled as far as the new view lets it.
        let (across, down) = self.layout.scroll.offset();
        self.layout = Group::layout(self.group.as_ref(), self.layout.scale as u32, width, height);
        self.layout.scroll.set_content(self.width as i32, self.height as i32);
        self.layout.scroll.set_offset(across, down);
        self.panel.lay_out(&self.layout, Theme::active());
        self.lay_out_people();
        self.cursors.measure_again();
        let window = self.logical_window();
        if let Some(p) = &mut self.picker { p.set_window(window, Theme::active()); }
        if let Some(d) = &mut self.session_dialog { d.dialog.layout(window); }
        if let Some(q) = &mut self.confirm { q.dialog.layout(window); }
        if let Some(sheet) = &mut self.sheet { sheet.lay_out(window, &self.pictures.own, Theme::active()); }
        if let Some((d, _)) = &mut self.pictures.own.asking { d.layout(window); }
        if let Some((d, _)) = &mut self.asking { d.layout(window); }
        if self.session.is_some() { return; }
        let (width, height) = self.layout.content_size(width, height);
        self.width = self.width.max(width);
        self.height = self.height.max(height);
        if let Some(clean) = self.history.clean_after_grow(self.width, self.height, self.clean) { self.clean = clean; }
        self.history.grow(self.width, self.height);
    }
    // The retained canvas is the last rendered image. Session metadata alone
    // changes status; Apply/Undo add only rows whose pixels actually changed.
    fn content_damage(&self) -> Clip {
        let l = self.layout;
        let r = l.status;
        let mut damage = Clip::new(r.x,r.y,r.w,r.h);
        if let Some((previous,_)) = &self.canvas_surface {
            let (old_w,old_h) = previous.dimensions();
            let (new_w,new_h) = self.picture().dimensions();
            if (old_w,old_h) != (new_w,new_h) {
                // Both images' frames, which lie a hairline outside them, move too.
                let r = l.canvas(old_w.max(new_w),old_h.max(new_h));
                damage = union(damage,Clip::new(r.x-l.line,r.y-l.line,r.w+2*l.line,r.h+2*l.line));
            } else {
                self.picture().render_changes(previous, |x,y,w,_| {
                    let r = l.canvas_part(x as i32, y as i32, w as i32, 1);
                    damage = union(damage,Clip::new(r.x,r.y,r.w,r.h));
                });
            }
        } else {
            let r = l.canvas(self.width,self.height);
            damage = union(damage,Clip::new(r.x-l.line,r.y-l.line,r.w+2*l.line,r.h+2*l.line));
        }
        if let Some(r) = self.stroke_bounds().into_iter().chain(self.marks_damage()).reduce(union) {
            let r = l.canvas_part(r.x, r.y, r.w, r.h);
            damage = union(damage,Clip::new(r.x,r.y,r.w,r.h));
        }
        damage
    }
    /// The part of the image where the box round the selected thing changed since the last frame.
    fn marks_damage(&self) -> Option<Clip> {
        let now = self.marks_bounds();
        // It can be another thing with the same box, whose handles are others.
        if now == self.select.marked && self.select.grip().is_none() { return now.filter(|_| self.select.changed.is_some()); }
        self.select.marked.into_iter().chain(now).reduce(union)
    }
    /// The drawing as the window shows it: with what is in somebody's hand, and with the text that is being written.
    fn picture(&self) -> &Canvas {
        self.text.as_ref().and_then(Text::picture).or_else(|| self.select.lift.as_ref().map(scene::lift::Lift::picture)).unwrap_or_else(|| self.canvas())
    }
    /// Bring the picture up to date, after the drawing, what is in hand, or the paint may have changed.
    fn bring_up(&mut self) {
        self.check_selection();
        let held = self.held();
        if self.select.lift.is_some() || !held.is_empty() {
            let old = self.select.lift.take();
            let (lift, changed) = self.canvas().lift(old, held);
            self.select.lift = lift;
            let (x, y) = (self.canvas().picture().x, self.canvas().picture().y);
            self.select.changed = self.select.changed.into_iter().chain(changed.into_iter().map(|a| Clip::new(a.x - x, a.y - y, a.w, a.h))).reduce(union);
        }
        let Some(mut text) = self.text.take() else { return };
        let paint = self.paint();
        text.show(self.select.lift.as_ref().map_or_else(|| self.canvas().canvas(), scene::lift::Lift::picture), paint);
        self.text = Some(text);
    }
    /// The things that this user and the others have in hand, as they are there. On one that two hands have, this user
    /// sees the own hand; on the drawing the last to let go wins.
    fn held(&self) -> Vec<(Id, Thing)> {
        let mine = self.select.hold.as_ref().and_then(|hold| {
            let thing = self.whole().thing(hold.id)?;
            Some((hold.id, if hold.sent.is_some() { (**thing).clone() } else { thing.changed(&hold.change)? }))
        });
        let own = mine.as_ref().map(|(id, _)| *id);
        let others = self.cursors.held().filter(|(id, _)| Some(*id) != own).filter_map(|(id, change)| Some((*id, self.canvas().thing(*id)?.changed(change)?)));
        others.chain(mine).collect()
    }
    /// The thing that is selected, while the Select tool is chosen.
    fn selected(&self) -> Option<Id> { self.select.id.filter(|_| self.tool == SELECT) }
    /// A thing as the window shows it.
    fn shown(&self, id: Id) -> Option<&Thing> { self.select.lift.as_ref().and_then(|lift| lift.thing(id)).or_else(|| self.whole().thing(id).map(|thing| &**thing)) }
    /// Let go of what is not there any more, and have the palette show the color of what is selected.
    fn check_selection(&mut self) {
        if let Some(sent) = self.select.hold.as_ref().and_then(|hold| hold.sent) {
            if self.session.as_ref().is_none_or(|s| !s.core.model.is_waiting(sent)) { self.select.hold = None; }
        }
        let Some(id) = self.select.id else { return };
        let Some(paint) = self.whole().thing(id).map(|thing| thing.paint()) else { return self.deselect() };
        if !matches!(self.select.changes(), Some((_, Change::Look(_)))) && paint != self.paint() {
            self.show_color(paint.color);
            self.texture = paint.texture;
        }
    }
    /// Select a thing. The palette shows its color until something else is chosen.
    fn select_thing(&mut self, id: Id) {
        self.deselect();
        self.select.own = Some((self.hue, self.sat, self.val, self.selected_color, self.texture));
        self.select.id = Some(id);
        self.check_selection();
    }
    /// Let go of the selected thing. This user's own color comes back, unless another one was chosen for the thing.
    fn deselect(&mut self) {
        if let Some((hue, sat, val, color, texture)) = self.select.own.take() { (self.hue, self.sat, self.val, self.selected_color, self.texture) = (hue, sat, val, color, texture); }
        self.select.id = None;
        self.select.put_back();
    }
    /// The hue bar and the square move to a color; a grey keeps the hue.
    fn show_color(&mut self, color: [u8; 3]) {
        let (hue, sat, val) = node::rgb_to_hsv(color);
        (self.hue, self.sat, self.val) = (hue.unwrap_or(self.hue), sat, val);
        self.selected_color = Some(color);
    }
    /// Take what the hand made of the selected thing out of it, as what does that to the drawing: nothing, if the thing
    /// is as it was on `drawing`.
    fn take_change(&mut self, drawing: &Drawing) -> Vec<DrawOp> {
        let Some((id, change)) = self.select.changes().map(|(id, change)| (id, change.clone())) else { return Vec::new() };
        self.select.hold = None;
        let Some(thing) = drawing.thing(id) else { return Vec::new() };
        if thing.changed(&change).is_none_or(|new| new.same(thing)) { return Vec::new(); }
        vec![DrawOp::Change { thing: id, change }]
    }
    /// The drawing takes what the hand made of the selected thing: one step of undo. In a session it stays in hand
    /// until the host has it, so that the thing does not jump back meanwhile.
    fn commit(&mut self) {
        let hold = self.select.hold.clone();
        let ops = self.take_change(&self.whole().clone());
        if ops.is_empty() {
            if hold.as_ref().is_some_and(|hold| hold.sent.is_some()) { self.select.hold = hold; }
            return;
        }
        self.put(ops);
        let sent = self.session.as_ref().and_then(|s| s.core.model.submitted.last().copied().filter(|&n| s.core.model.is_waiting(n)));
        self.select.hold = hold.zip(sent).map(|(hold, sent)| select::Hold { sent: Some(sent), ..hold });
    }
    /// Take the selected thing off the drawing.
    fn remove_selected(&mut self) {
        let Some(id) = self.select.id else { return };
        self.deselect();
        self.put(vec![DrawOp::Change { thing: id, change: Change::Remove }]);
    }
    /// The left button and the pointer over the image while the Select tool is chosen.
    fn select_at(&mut self, input: &InputState, x: i32, y: i32) {
        let (r, s, picture) = (self.layout.canvas(self.width, self.height), self.layout.scale, self.canvas().picture());
        let at = (picture.x + (x - r.x).div_euclid(s), picture.y + (y - r.y).div_euclid(s));
        let ready = self.takes_strokes();
        if input.mouse_pressed {
            if self.point(x, y).is_none() { return; }
            self.commit();
            // What was in hand is on the drawing now, and in a session it still shows.
            self.bring_up();
            let taken = ready.then(|| self.select.take(self.whole(), self.select.id.and_then(|id| self.shown(id)), at)).flatten();
            let Some((id, grip)) = taken else { return self.deselect() };
            if self.select.id != Some(id) { self.select_thing(id); }
            let Some(start) = self.shown(id).cloned() else { return };
            self.aim = at;
            let shows = self.whole().shows(at, 0);
            self.select.press(id, grip, at, start, shows);
        } else if self.select.drags() && (input.mouse_down || input.mouse_released) {
            self.aim = at;
            self.select.go(at, self.picking.regular, picture);
            if input.mouse_released {
                if let Some(over) = self.select.release() { self.select_thing(over); }
                self.commit();
            }
        }
        let over = || self.select.take(self.canvas(), self.select.id.and_then(|id| self.shown(id)), at).map(|(_, grip)| grip);
        if let Some(grip) = self.select.grip().or_else(|| if ready && self.point(x, y).is_some() { over() } else { None }) { libbui::pointer::want(grip.pointer()); }
    }
    /// A key for the selected thing; returns whether it took it.
    fn select_key(&mut self, input: &libbui::KeyInput<'_>) -> bool {
        use libbui::Key;
        if self.selected().is_none() || input.primary() { return false; }
        let by = match input.key {
            // What the hand did goes back first, and then the thing is let go.
            Key::Escape => { if !self.select.put_back() { self.deselect(); } return true; }
            Key::Backspace | Key::Delete => { if self.takes_strokes() { self.remove_selected(); } return true; }
            Key::Left => (-1, 0), Key::Right => (1, 0), Key::Up => (0, -1), Key::Down => (0, 1),
            _ => return false,
        };
        if !self.takes_strokes() || self.select.drags() { return true; }
        let far = if self.picking.held.shift { 10 } else { 1 };
        let picture = self.canvas().picture();
        if let Some(thing) = self.selected().and_then(|id| self.shown(id)).cloned() { self.select.nudge(&thing, (by.0 * far, by.1 * far), picture); }
        true
    }
    /// A choice in the palette while a thing is selected changes that thing. Returns whether it was one for it.
    fn dress(&mut self, choice: Choice) -> bool {
        let Some(id) = self.selected().filter(|_| self.takes_strokes()) else { return false };
        // Each is reckoned from how the thing is on the drawing, also while the hand goes on along the slider.
        let paint = self.paint();
        let Some(thing) = self.whole().thing(id).cloned() else { return false };
        let mut look = match choice {
            Choice::Size(i) => select::widened(&thing, layout::LINES[i]),
            Choice::Width(width) => select::widened(&thing, width),
            Choice::Style(style) => select::styled(&thing, style),
            Choice::Hue(_) | Choice::Shade(..) | Choice::Swatch(_) | Choice::Texture(_) => {
                self.select.own = None;
                select::painted(&thing, paint)
            }
            _ => return false,
        };
        // A texture shows on a line of some width alone.
        if look.line.is_some_and(|line| line.texture != 0) { look.width = look.width.max(layout::LINES[0] as u8); }
        self.select.dress(look);
        // One that no drag goes on with is done.
        if !self.panel.down { self.commit(); }
        true
    }
    fn canvas(&self) -> &Drawing { self.session.as_ref().map_or_else(|| self.history.canvas(), |s| &s.core.model.canvas) }
    fn undo_depth(&self) -> usize { self.session.as_ref().map_or_else(||self.history.undo_depth(),|s|s.core.model.undo_depth()) }
    /// Undo takes back a polygon's corner before anything on the drawing.
    fn can_undo(&self) -> bool { self.joining.is_none() && (self.select.changes().is_some() ||!self.can_start_session() || self.polygon.is_some() || self.undo_depth() > 0) }
    fn redo_depth(&self) -> usize { if self.session.is_some() || self.joining.is_some() {0} else {self.history.redo_depth()} }
    fn status(&self) -> &str {
        let holds = match self.message.as_str() { "" => false, SAVED | SAVED_STILL => !self.dirty(), shelf::SAVED => self.whole().state() == self.pictures.own.saved, _ => true };
        if holds { return &self.message; }
        if let Some(joining) = &self.joining { return &joining.status; }
        self.visit_over().or_else(|| Some(self.session.as_ref()?.core.model.status.as_str())).unwrap_or("")
    }
    /// What the status line's text is. A session's own news and work under way are notes; what is
    /// left is the reason something the user asked for did not happen.
    fn status_kind(&self) -> StatusKind {
        match self.status() {
            SAVED | shelf::SAVED => StatusKind::Success,
            SAVED_STILL | file_io::EARLIER_SAVED | file_io::EARLIER_KEPT | group::KEPT => StatusKind::Note,
            text if text == CORNERS || self.file_busy() || text != self.message => StatusKind::Note,
            _ => StatusKind::Error,
        }
    }
    // Keep the ended session’s drawing and status available until another starts.
    fn can_start_session(&self) -> bool { self.joining.is_none() && self.live().is_none() }
    /// The session, unless it has ended.
    fn live(&self) -> Option<&collab::Session> { self.session.as_ref().filter(|s| s.core.model.state != "disconnected") }
    /// The session that is being joined, else the present or the last one: what the window's tree tells of.
    fn told_session(&self) -> Option<&collab::Session> { self.joining.as_ref().map(|j| &j.session).or(self.session.as_ref()) }
    /// Whether something new can be begun on the drawing: not once its session has ended, and not while
    /// another drawing is on its way here.
    fn takes_strokes(&self) -> bool { self.joining.is_none() && self.session.as_ref().is_none_or(|s| s.core.model.state == "connected") }
    /// The drawing with what this user did that a session's host has not answered yet: what there is to
    /// save, and to lose.
    fn whole(&self) -> &Drawing { self.session.as_ref().map_or_else(|| self.history.canvas(), |s| s.core.model.whole()) }
    fn dirty(&self) -> bool { self.whole().state() != self.clean }
    /// Whether a picker or a dialog lies over the drawing.
    fn covered(&self) -> bool { self.picker.is_some() || self.session_dialog.is_some() || self.sheet.is_some() || self.confirm.is_some() || self.asking.is_some() || self.pictures.own.asking.is_some() }
    /// Keep the drawing's unsaved state, if it has one: before something takes its place, and while
    /// it is drawn on once a minute.
    fn keep(&mut self) {
        if !self.dirty() { return; }
        // Cloning a canvas shares its pixels.
        let image = self.whole().clone();
        self.keeper.keep(&image, self.file.as_deref(), Instant::now());
    }
    /// Keep each drawing that somebody in the session cleared for a new one, and the last state of a session that
    /// ended. What this user has in hand stays with the drawing it was begun on. Returns whether there was a new one.
    fn keep_session(&mut self) -> bool {
        let Some(session) = &mut self.session else { return false };
        let model = &mut session.core.model;
        let ended = model.state == "disconnected";
        let cleared = std::mem::take(&mut model.cleared);
        let new = !cleared.is_empty();
        // This window's drawing was the first that somebody else cleared after this user's own last New. With that
        // New still on its way to the host, nobody has cleared it.
        let mine = if model.begins() { cleared.len() } else { cleared.iter().rposition(|(by, _)| Some(*by) == model.id).map_or(0, |own| own + 1) };
        for (i, (_, mut image)) in cleared.into_iter().enumerate() {
            if i == mine {
                let (hand, _) = self.let_go(usize::MAX, &image);
                for op in hand.iter().flatten() { image.act_alone(op); }
                self.leave_save();
            }
            if image.state() != self.clean { self.keeper.keep(&image, self.file.as_deref(), Instant::now()); }
            self.keeper.next_drawing();
            // The file holds the drawing that was cleared: a save of the new one asks.
            self.known = None;
            // The other members are told the name of the drawing that is here now, which has none.
            if self.group.is_some() { self.file = None; }
        }
        if ended { self.keep(); }
        new
    }
    /// The minute's copy, and what the last one brought; whether the status line changed.
    fn keep_up(&mut self) -> bool {
        if self.keeper.due(Instant::now()) { self.keep(); }
        let Some(why) = self.keeper.poll() else { return false };
        self.message = why;
        true
    }
    fn request_quit(&mut self) {
        if self.place_all() { self.request(unsaved::Pending::Quit); }
    }
    /// The window in logical units, which a dialog centres itself over.
    fn logical_window(&self) -> Rect {
        let units = |device| libbui::layout::logical(device as usize, self.layout.scale as u32);
        Rect::new(0, 0, units(self.window.0), units(self.window.1))
    }
    /// A point outside the window, in device pixels.
    fn outside(&self) -> (i32, i32) { (-self.layout.scale, -self.layout.scale) }
    /// Do `pending` now, or first ask about the unsaved changes it would lose.
    fn request(&mut self, pending: unsaved::Pending) {
        // One question at a time: a close while one is open, or while the picker it opened
        // names the drawing, is already being answered.
        if self.confirm.is_some() || self.asking.is_some() { return; }
        if self.visiting() || !self.dirty() { return self.perform(pending); }
        // The question takes the session form's place, so the dialog shown is the one that
        // takes the keyboard and the pointer.
        (self.session_dialog, self.sheet) = (None, None);
        let name = self.file.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
        self.confirm = Some(unsaved::Question::ask(pending, name.as_deref(), self.logical_window(), Theme::active()));
    }
    fn perform(&mut self, pending: unsaved::Pending) {
        // What another member's drawing has no part in is done to the own one, which has its own question.
        let own = match pending { unsaved::Pending::Quit | unsaved::Pending::Open | unsaved::Pending::OpenVersion => true, unsaved::Pending::New | unsaved::Pending::Template(_) | unsaved::Pending::Own => !self.visiting(), unsaved::Pending::Join => false };
        if own && self.is_away() {
            self.come_back();
            return self.request(pending);
        }
        self.keep();
        match pending {
            unsaved::Pending::Quit => self.quit = true,
            unsaved::Pending::Open => self.open_picker(false),
            unsaved::Pending::OpenVersion => {
                let Some(folder) = self.keeper.folder().map(Path::to_path_buf) else { return };
                // Before the first copy there is no folder yet; the picker shows it empty.
                match std::fs::create_dir_all(&folder) {
                    Ok(()) => self.open_picker_in(false, folder.into_os_string().into_vec()),
                    Err(e) => self.message = format!("{}: {e}", versions::FOLDER),
                }
            }
            unsaved::Pending::New => self.begin(Vec::new()),
            unsaved::Pending::Template(i) => { self.faces.load(); self.begin(templates::TEMPLATES[i].ops((self.width, self.height), &self.faces)); }
            unsaved::Pending::Own => if let Some(path) = self.pictures.own.wanted.take() {
                if self.request_file(file_io::Request::Open(path)) { self.pictures.own.errand = Some(Errand::Open); }
            },
            unsaved::Pending::Join => self.session_dialog = Some(SessionDialog::new(session_dialog::Mode::Join, self.logical_window())),
        }
    }
    /// A new drawing with no name takes the place of the one there is: bare paper, and what `ops` draw on it.
    fn begin(&mut self, ops: Vec<DrawOp>) {
        let mut drawing = Drawing::new(self.width, self.height);
        for op in &ops { drawing.act_alone(op); }
        self.begin_with(drawing, ops);
    }
    /// A new drawing starts from a template of one's own. A session gets it in parts, and its paper keeps its size.
    fn begin_own(&mut self, mut image: Drawing) {
        if self.live().is_some() {
            let ops = collab::whole(&image, false);
            if ops.is_empty() { self.message = "This template is too large for a session".into(); } else { self.begin(ops); }
            return;
        }
        let (width, height) = image.dimensions();
        (self.width, self.height) = (self.width.max(width), self.height.max(height));
        image.grow(self.width, self.height);
        self.begin_with(image, Vec::new());
        self.history.grow(self.width, self.height);
    }
    /// That drawing, which `ops` draw on bare paper, takes the place of the one there is.
    fn begin_with(&mut self, drawing: Drawing, ops: Vec<DrawOp>) {
        self.deselect();
        // The drawing that a session left behind when it ended is this window's own again.
        if self.live().is_none() { if let Some(ended) = self.session.take() { (self.history, self.cursors) = (History::new(ended.core.model.whole().clone()), self.fresh_cursors()); } }
        // Nobody has drawn on it yet, so there is no work to lose.
        self.clean = drawing.state();
        if let Some(session) = &mut self.session {
            session.core.begin(ops);
        } else { self.history.push(drawing); }
        self.keeper.next_drawing();
        self.leave_save();
        self.file = None; self.known = None; self.message.clear();
        self.layout.scroll.set_offset(0, 0);
    }
    /// What a key or the pointer did in the sheet of templates.
    fn sheet_answer(&mut self, answer: Answer) {
        let (window, theme, own) = (self.logical_window(), Theme::active(), &mut self.pictures.own);
        match answer {
            Answer::Stay => {}
            Answer::Close => self.sheet = None,
            Answer::Open(i) => { self.sheet = None; self.request(unsaved::Pending::Template(i)); }
            Answer::Own(i) => if let Some(path) = own.opens(i) { (own.wanted, self.sheet) = (Some(path), None); self.request(unsaved::Pending::Own); },
            Answer::Rename(i) => own.ask_rename(i, window, theme),
            Answer::Delete(i) => own.ask_delete(i, window, theme),
        }
    }
    /// Lay the sheet out for the templates that there are now.
    fn lay_out_sheet(&mut self) {
        let window = self.logical_window();
        if let Some(sheet) = &mut self.sheet { sheet.lay_out(window, &self.pictures.own, Theme::active()); }
    }
    fn sheet_nodes(&self) -> Vec<breengel::tree::Node> { self.sheet.as_ref().map_or_else(Vec::new, |sheet| sheet.nodes(&self.pictures, Theme::active(), self.layout.scale)) }
    /// Take in what is known by now about one's own templates; returns whether the sheet changed.
    fn take_templates(&mut self) -> bool {
        let size = self.sheet.as_ref().map(|sheet| sheet.picture_size(self.layout.scale));
        let changed = self.pictures.own.fill(size) && self.sheet.is_some();
        if changed { self.lay_out_sheet(); }
        changed
    }
    /// The same, and draw the next picture for the sheet, while it is open and has not all of them.
    fn fill_sheet(&mut self) -> bool {
        let changed = self.take_templates() | self.pictures.own.upload();
        let Some(size) = self.sheet.as_ref().map(|sheet| sheet.picture_size(self.layout.scale)).filter(|size| !self.pictures.ready(*size)) else { return changed };
        if let Err(why) = self.pictures.draw_one(size, &self.faces) { (self.sheet, self.message) = (None, why); }
        true
    }
    /// Act on the unsaved-changes question's next step.
    fn step(&mut self, step: unsaved::Step) {
        match step {
            unsaved::Step::Wait => {}
            unsaved::Step::Dismiss => self.confirm = None,
            unsaved::Step::Proceed(pending) => { self.confirm = None; self.perform(pending); }
            unsaved::Step::Save => self.save(),
            unsaved::Step::Name => {
                self.open_picker(true);
                if self.picker.is_none() {
                    let step = self.confirm.as_mut().map_or(unsaved::Step::Wait, |q| q.naming_cancelled());
                    self.step(step);
                }
            }
        }
    }
    /// Once a save the question started has finished, do what was asked, or ask again with the
    /// reason it failed. A finished save leaves the drawing clean; a failed one leaves it
    /// dirty with the reason in the status line. Returns whether the question changed.
    fn settle_question(&mut self) -> bool {
        let saving = self.confirm.as_ref().is_some_and(|q| q.phase == unsaved::Phase::Saving);
        if !saving || self.file_busy() || self.asking.is_some() { return false; }
        let failed = self.dirty().then(|| self.message.clone());
        let step = self.confirm.as_mut().map_or(unsaved::Step::Wait, |q| q.saved(failed.as_deref().map_or(Ok(()), Err)));
        self.step(step);
        true
    }
    /// Take in what the file worker, the picker, and a finished save brought since the last frame,
    /// and give the scroll view the image's size, which they or a session can have changed.
    /// Returns whether the window changed.
    fn settle(&mut self) -> bool {
        let (read, picked) = (self.poll_file_io(), self.poll_picker());
        let asked = self.settle_question() | self.keep_up();
        self.layout.scroll.set_content(self.width as i32, self.height as i32);
        read || picked || asked
    }
    fn title(&self) -> String { self.title_among().unwrap_or_else(|| window_title(self.live().map(|s| s.core.model.name.as_str()), self.file.as_deref())) }
    /// An answer from the topmost dialog: the question about a file there, the unsaved-changes
    /// question, the session form, then one about a template.
    fn answer(&mut self, event: DialogEvent) {
        if self.asking.is_some() {
            let DialogEvent::Chose(choice) = event else { return };
            let Some((_, path)) = self.asking.take() else { return };
            return match choice {
                replace::REPLACE => self.replace(path, None),
                replace::KEEP_BOTH => self.save_named(path, Over::KeepBoth),
                _ => self.unnamed(),
            };
        }
        if self.confirm.as_ref().is_some_and(|q| q.shown()) {
            let named = self.file.is_some();
            let step = self.confirm.as_mut().map_or(unsaved::Step::Wait, |q| q.answer(event, named));
            return self.step(step);
        }
        if let Some(dialog) = &mut self.session_dialog {
            let result = dialog.answer(event);
            return self.dialog_result(result);
        }
        if let DialogEvent::Chose(choice) = event {
            if let Some((path, drawing, over)) = self.pictures.own.answer(choice) { self.save_template(path, drawing, over); }
            self.lay_out_sheet();
        }
    }
    /// Keep a drawing as a template, or the one that is open. That one, its name, and whether it counts as saved stay as they are.
    fn save_template(&mut self, path: PathBuf, drawing: Option<Drawing>, over: Over) {
        let image = drawing.unwrap_or_else(|| self.whole().clone());
        if let Some(Err(why)) = path.parent().map(std::fs::create_dir_all) { self.message = format!("{}: {why}", shelf::FOLDER); return; }
        let (width, height) = image.dimensions();
        if self.request_file(file_io::Request::Save { path: Some(path), image: image.clone(), width, height, over, known: None }) { self.pictures.own.errand = Some(Errand::Save(image)); }
    }
    /// Another drawing takes the place of the one here, which a save under way was for. The save of a template goes on as
    /// it is: whichever drawing is open, a taken name is asked about.
    fn leave_save(&mut self) {
        if !matches!(self.pictures.own.errand, Some(Errand::Save(_))) { self.file_io.leave(); }
    }
    /// The topmost dialog, which alone takes the keyboard and the pointer: the question about a
    /// file there, the unsaved-changes question while it asks (while its save runs, no dialog
    /// takes input), the session form, then one about a template. The picker's own questions are the picker's.
    fn dialog_mut(&mut self) -> Option<&mut Dialog> {
        if let Some((dialog, _)) = &mut self.asking { return Some(dialog); }
        if let Some(q) = self.confirm.as_mut().filter(|q| q.shown()) {
            return (q.phase == unsaved::Phase::Asking).then_some(&mut q.dialog);
        }
        self.session_dialog.as_mut().map(|d| &mut d.dialog).or(self.pictures.own.asking.as_mut().map(|(dialog, _)| dialog))
    }
    /// Draw the open dialogs over the window, which they dim, the topmost last.
    fn draw_modal(&self, fb: &mut Surface, theme: &Theme) {
        if let Some(sheet) = &self.sheet { sheet.draw(fb, &self.pictures, theme); }
        if let Some((d, _)) = &self.pictures.own.asking { d.draw(fb, theme); }
        if let Some(d) = &self.session_dialog { d.dialog.draw(fb, theme); }
        if let Some(q) = self.confirm.as_ref().filter(|q| q.shown()) { q.dialog.draw(fb, theme); }
        if let Some((d, _)) = &self.asking { d.draw(fb, theme); }
    }
    fn draw_bars(&self, fb: &mut Surface, theme: &Theme) { self.layout.scroll.draw(fb, theme); }
    /// The file's name and what last happened, up to the window's right edge.
    fn status_row(&self, theme: &Theme) -> StatusRow {
        let l = &self.layout;
        let row = l.logical(l.status);
        let right = self.logical_window().w - theme.space.l;
        StatusRow::new(Rect::new(row.x, row.y, right - row.x, row.h), 2 * l.grid.step, self.status_kind(), self.status())
    }
    /// The file's name as the status row has room for it, in the font and size `draw_label` draws.
    fn fit_name(&self, font: Option<&mut CachedFont>, size: f32, name: &str, theme: &Theme) -> String {
        let s = self.layout.scale;
        let (size, raster) = libbui::text::scaled_font(size, s as u32);
        let logical = |width: i32| (width + s - 1) / s;
        let row = self.status_row(theme);
        match font {
            Some(font) => row.name(name, "\u{2026}", theme, |text| logical(ttf_font::text_width(font, text, size))),
            // The bitmap font has no ellipsis.
            None => row.name(name, "...", theme, |text| logical((text.len() * bitmap_font::metrics_at(raster).char_width) as i32)),
        }.into_owned()
    }
    /// Say what last happened, after a name `name_w` pixels wide.
    fn draw_status(&self, fb: &mut Surface, name_w: i32, theme: &Theme) {
        let s = self.layout.scale;
        self.status_row(theme).draw(fb, (name_w + s - 1) / s, theme);
    }
    /// Draw the buttons and the slider on the palette's retained surface.
    fn draw_controls(&self, fb: &mut Surface, theme: &Theme) {
        let c = self.layout.logical(self.layout.controls());
        self.panel.draw_controls(fb, (c.x, c.y), self.chosen(), theme);
    }
    fn draw_popover(&self, fb: &mut Surface, theme: &Theme) { self.panel.draw_popover(fb, theme); }
    fn draw_tooltip(&self, fb: &mut Surface, theme: &Theme) { self.panel.tooltip.draw(fb, theme); }
    /// What a choice in the palette, or the pointer over it, changes on the screen.
    fn look(&self) -> panel::Look<Colors> {
        let colors = (self.hue, self.sat, self.val, self.selected_color, self.recent, self.texture, (self.font, self.letters));
        self.panel.look(self.panel.controls(self.chosen(), self.paint()), colors, self.layout.size_card, Theme::active())
    }
    fn action(&mut self, action: u16) {
        // Undo takes back a corner while a polygon is drawn, and what the hand does while it does it.
        if action == UNDO && self.polygon.is_some() { return self.take_back(); }
        if action == UNDO && self.select.put_back() { return; }
        // What a menu does is done to the drawing with what is in hand on it, and Undo takes that back.
        if !self.place_all() { return; }
        // The drawing stays as it is until the host's is here.
        if self.joining.is_some() && !matches!(action, SAVE | SAVE_AS | QUIT) { return; }
        match action {
            HOST_SESSION if self.can_host() => {
                self.come_back();
                self.session_dialog = Some(SessionDialog::new(session_dialog::Mode::Host, self.logical_window()));
            }
            // Joining shows the host's drawing in place of this one, so it asks first.
            JOIN_SESSION if self.can_join() => self.request(unsaved::Pending::Join),
            OPEN | OPEN_VERSION if self.session.is_some() && self.group.is_none() => self.message = "Open an image before starting a session".into(),
            OPEN => self.request(unsaved::Pending::Open),
            OPEN_VERSION => self.request(unsaved::Pending::OpenVersion),
            SAVE_AS => self.open_picker(true),
            SAVE => self.save(),
            NEW => self.request(unsaved::Pending::New),
            FROM_TEMPLATE => {
                self.faces.load();
                self.pictures.own.refresh();
                self.sheet = Some(Sheet::new(self.logical_window(), &self.pictures.own, Theme::active()));
            }
            SAVE_AS_TEMPLATE => { let window = self.logical_window(); self.pictures.own.ask_name(self.file.as_deref(), window, Theme::active()); }
            QUIT => self.request_quit(),
            UNDO => { if let Some(session)=&mut self.session { session.core.submit(DrawOp::Undo); } else { self.history.undo(); } },
            REDO => { if self.session.is_none() { self.history.redo(); } },
            _ => {}
        }
    }
    fn dialog_result(&mut self, result: Option<session_dialog::Outcome>) {
        match result {
            Some(session_dialog::Outcome::Cancelled) => self.session_dialog = None,
            Some(session_dialog::Outcome::Start(host, address, port, name)) => {
                match self.start_session((host, address, port, name)) {
                    Ok(()) => { self.session_dialog = None; self.message.clear(); }
                    Err(e) => {
                        self.message = session_trouble(port, e);
                        if let Some(d) = &mut self.session_dialog { d.dialog.set_error(Some(&self.message)); }
                    }
                }
            }
            _ => {}
        }
    }
    /// Host the drawing, or begin to join somebody else's.
    fn start_session(&mut self, (host, address, port, name): (bool, [u8; 4], u16, String)) -> Result<(), libbreenix::error::Error> {
        if host {
            // Among the members the port is open already: from now on to everybody.
            if let Some(group) = &mut self.group {
                group.door.listen(Instant::now());
                if group.door.listens() && group.door.port() == port {
                    group.door.open = true;
                    self.share(Some(&name));
                    return Ok(());
                }
                self.close_session();
            }
            let session = collab::Session::host(address, port, &name, self.canvas().clone())?;
            self.attach_session(session, true);
        } else {
            self.joining = Some(Joining::new(collab::Session::join(address, port, &name)?, Instant::now()));
        }
        Ok(())
    }
    /// Take the join on: the host's drawing takes this one's place once all of it is here, and a join that
    /// fails leaves the window as it was and says why. Returns whether the window changed.
    fn join_on(&mut self, now: Instant) -> bool {
        // A question, a picker, or a save is about the drawing that is here.
        let taken = self.covered() || self.file_busy();
        let Some(joining) = &mut self.joining else { return false };
        match joining.step(now) {
            joining::Step::Joined if !taken => {
                if let Some(Joining { session, .. }) = self.joining.take() { self.attach_session(session, false); }
            }
            joining::Step::Failed(why) => { self.joining = None; self.message = why; if let Some(group) = &mut self.group { group.stay(); } }
            _ => return false,
        }
        true
    }
    /// Show the session that started. A joined drawing is the host's, not the file this window
    /// had open, so no later Save writes the host's drawing over that file.
    fn attach_session(&mut self, session: collab::Session, host: bool) {
        // The things have other numbers from now on.
        self.deselect();
        self.select.lift = None;
        if !host {
            self.keep();
            self.keeper.next_drawing();
            if self.group.is_some() { self.put_aside(); self.arrived(); }
            self.file = None;
            self.known = None;
            let model = &session.core.model;
            (self.width, self.height) = (model.width(), model.height());
            // On an empty drawing nobody has any work to lose.
            if model.canvas.is_empty() { self.clean = model.canvas.state(); }
        }
        self.session = Some(session); self.cursors = self.fresh_cursors(); self.session_dialog = None; self.message.clear();
    }
    fn file_busy(&self) -> bool { self.file_io.busy() }
    /// Give the file worker something to do, for the drawing that is open unless an `Errand` says so. Returns whether it takes it.
    fn request_file(&mut self, request: file_io::Request) -> bool {
        let queued = self.file_io.queue(request);
        let taken = queued.is_ok();
        self.message = queued.map_or_else(|e| e, Into::into);
        taken
    }
    fn open_file(&mut self, path: PathBuf) { self.request_file(file_io::Request::Open(path)); }
    fn save_to(&mut self, path: Option<PathBuf>, over: Over) {
        let known = self.known.filter(|_| path == self.file);
        self.request_file(file_io::Request::Save { path, image: self.whole().clone(), width: self.width, height: self.height, over, known });
    }
    fn save(&mut self) {
        self.picked = false;
        self.save_to(self.file.clone(), Over::Ask);
    }
    /// Save to the name the picker or a question's answer gave, for the unsaved-changes question
    /// when that asked.
    fn save_named(&mut self, path: PathBuf, over: Over) {
        if let Some(q) = &mut self.confirm { q.named(); }
        self.save_to(Some(path), over);
    }
    /// The user agreed to replace the file at `path`: the one the save found there, or else the one
    /// the picker's listing showed.
    fn replace(&mut self, path: PathBuf, listed: Option<Seen>) {
        let found = self.seen.take().filter(|(at, _)| *at == path).map(|(_, seen)| seen);
        let over = found.or(listed).map_or(Over::Ask, Over::Replace);
        self.save_named(path, over);
    }
    /// The unsaved-changes question comes back if the save it asked for got no name.
    fn unnamed(&mut self) {
        let step = self.confirm.as_mut().map_or(unsaved::Step::Wait, |q| q.naming_cancelled());
        self.step(step);
    }
    /// A save found another file at `path`: ask about it, in the picker when that gave the name.
    fn ask_replace(&mut self, path: PathBuf, seen: Seen) {
        if let Some(q) = &mut self.confirm { q.renaming(); }
        self.message.clear();
        self.seen = Some((path.clone(), seen));
        if self.picked {
            self.open_picker(true);
            if let Some(picker) = &mut self.picker { picker.ask_replace(path.as_os_str().as_bytes()); }
        } else {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            self.asking = Some((Dialog::replace_existing(&name).open(self.logical_window(), Theme::active()), path));
        }
    }
    fn start_file_io(&mut self) -> bool {
        if let Err(e) = self.file_io.start() { self.pictures.own.errand = None; self.message = e; true } else { false }
    }
    fn apply_file_result(&mut self, result: Result<file_io::Completion, String>) {
        match (self.pictures.own.errand.take(), result) {
            (Some(Errand::Save(image)), Ok(file_io::Completion::Exists { path, seen })) => {
                self.message.clear();
                let window = self.logical_window();
                return self.pictures.own.ask_replace(path, seen, image, window, Theme::active());
            }
            (Some(Errand::Save(image)), Ok(file_io::Completion::Saved { .. })) => { self.pictures.own.refresh(); self.pictures.own.saved = image.state(); self.message = shelf::SAVED.into(); }
            (Some(Errand::Open), Ok(file_io::Completion::Opened { image, .. })) => { self.message.clear(); self.begin_own(image); }
            (_, result) => self.apply_drawing_result(result),
        }
    }
    fn apply_drawing_result(&mut self, result: Result<file_io::Completion, String>) {
        match result {
            Ok(file_io::Completion::Saved { path, clean, known, still }) => { self.clean = clean; self.file = Some(path); self.known = Some(known); self.message = if still { SAVED_STILL } else { SAVED }.into(); }
            Ok(file_io::Completion::Opened { path, mut image, message, known }) => {
                self.deselect();
                self.keep();
                self.keeper.next_drawing();
                self.close_session();
                let (width, height) = image.dimensions();
                self.width = self.width.max(width); self.height = self.height.max(height);
                image.grow(self.width, self.height);
                self.history.grow(self.width, self.height);
                self.clean = image.state(); self.history.push(image);
                self.file = Some(path); self.known = Some(known); self.message = message;
                self.layout.scroll.set_offset(0, 0);
            }
            Ok(file_io::Completion::Exists { path, seen }) => self.ask_replace(path, seen),
            // The drawing that is here now has no file by it.
            Ok(file_io::Completion::Earlier(what)) => self.message = what.into(),
            Err(e) => self.message = e,
        }
    }
    fn poll_file_io(&mut self) -> bool {
        if let Some(result) = self.file_io.poll() { self.apply_file_result(result); true } else { false }
    }
    /// An open drawing's own folder, else the home folder, which outlives a restart and an upgrade.
    /// A version's folder is for versions: the one it stands in is offered instead.
    fn start_directory(file: Option<&Path>, home: Option<std::ffi::OsString>) -> PathBuf {
        file.and_then(Path::parent).and_then(|p| if versions::is_folder(p) { p.parent() } else { Some(p) }).filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf)
            .or_else(|| home.filter(|h| !h.is_empty()).map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("."))
    }
    /// Open the picker for Open or Save As in the last folder used this run, else the open
    /// drawing's folder, else home.
    fn open_picker(&mut self, save_as: bool) {
        let home = breengel::folders::home();
        let start = self.picking.last.clone().unwrap_or_else(|| {
            let home = Some(std::ffi::OsString::from_vec(home.clone()));
            let dir = Self::start_directory(self.file.as_deref(), home);
            std::path::absolute(&dir).unwrap_or(dir).into_os_string().into_vec()
        });
        self.open_picker_in(save_as, start);
    }
    fn open_picker_in(&mut self, save_as: bool, start: Vec<u8>) {
        let home = breengel::folders::home();
        let places = breengel::folders::places(&home);
        let (window, theme) = (self.logical_window(), Theme::active());
        self.picker = Some(if save_as {
            let name = self.file.as_deref().and_then(Path::file_name).map_or_else(|| b"Untitled.png".to_vec(), |n| n.as_bytes().to_vec());
            FilePicker::save(window, "Save As", places, &home, &start, save_kinds(), &name, theme)
        } else {
            FilePicker::open(window, places, &home, &start, image_kinds(), theme)
        });
        self.poll_picker();
    }
    /// Hand the picker's reads and new folders to the reader and act on what came back; whether
    /// the picker changed.
    fn poll_picker(&mut self) -> bool {
        let Some(picker) = &mut self.picker else { return false };
        let event = picker.exchange(&mut self.picking.files);
        let changed = picker.take_redraw() || event != PickerEvent::None;
        self.picker_event(event);
        changed
    }
    fn picker_event(&mut self, event: PickerEvent) {
        if event == PickerEvent::None { return; }
        let Some(picker) = self.picker.take() else { return };
        let path = |p: Vec<u8>| PathBuf::from(std::ffi::OsString::from_vec(p));
        let folder = path(picker.folder().to_vec());
        // The next Open or Save As does not start among the versions.
        if !versions::is_folder(&folder) { self.picking.last = Some(folder.into_os_string().into_vec()); }
        self.picked = true;
        match event {
            PickerEvent::Open(p) => self.open_file(path(p)),
            PickerEvent::Save(p) => self.save_named(path(p), Over::Ask),
            PickerEvent::Replace(p) => {
                let (dir, name) = libbui::widget::file_browser::path::split(&p);
                let entry = picker.browser().listing(if dir.is_empty() { b"/".as_slice() } else { dir }).and_then(Result::ok)
                    .and_then(|entries| entries.iter().find(|e| e.name == name));
                let listed = entry.map(|e| Seen::Listed { size: e.size, modified: e.modified });
                self.replace(path(p), listed);
            }
            PickerEvent::KeepBoth(p) => self.save_named(path(p), Over::KeepBoth),
            // A picker the unsaved-changes question opened brings the question back.
            PickerEvent::Cancel | PickerEvent::None => self.unnamed(),
        }
    }
    /// The image's pixel under `(x, y)`, where the window shows it: the image past the view,
    /// which paint and the published tree both clip away, takes no stroke.
    fn point(&self, x: i32, y: i32) -> Option<Point> {
        let (w, h) = self.window;
        self.layout.view(w as i32, h as i32).contains(x, y).then_some(())?;
        self.layout.point(x, y, self.width, self.height)
    }
    /// Tell the others in the session where the pointer is, at a device pixel, and what is being
    /// drawn. While something lies `over` the image, it is not on it.
    fn tell(&mut self, now: Instant, (x, y): (i32, i32), over: bool) {
        if self.session.as_ref().is_none_or(|s| s.core.model.state != "connected") {
            self.cursors.news(now, Presence::default(), false);
            return;
        }
        let at = if over || self.covered() || self.panel.is_open() { None } else { self.point(x, y) };
        let hand = self.jiggle.held.map(|(press, at)| [press, at]);
        let points = collab::in_progress(self.tool, hand.as_ref().map_or_else(|| self.drawing().unwrap_or_default(), |hand| &hand[..]));
        let Chosen { width, style, .. } = self.chosen();
        // What this user has in hand, until the host answers that the drawing has it.
        let held = self.select.hold.as_ref().map(|hold| (hold.id, hold.change.clone()));
        let mine = if at.is_none() && points.is_empty() && held.is_none() { Presence::default() } else {
            Presence { at, tool: self.tool as u8, width: if self.tool == SELECT { 1 } else { width as u8 }, style: style as u8, paint: self.paint().into(), points, held }
        };
        let Some(session) = &mut self.session else { return };
        if let Some(news) = self.cursors.news(now, mine, !session.core.model.peers.is_empty()) { session.core.show(news); }
    }
    /// Move the others' pointers on; returns the part of the window that changed.
    fn follow(&mut self, now: Instant, font: &mut Option<CachedFont>) -> Option<Clip> {
        let pointers = self.follow_pointers(now, font);
        if self.select.lift.is_none() && self.cursors.held().next().is_none() { return pointers; }
        // What the others have in hand went on too.
        self.bring_up();
        let (l, (w, h)) = (self.layout, self.window);
        let hands = self.select.changed.take().into_iter().chain(self.marks_damage()).reduce(union).map(|r| l.canvas_part(r.x, r.y, r.w, r.h).intersection(l.view(w as i32, h as i32)));
        hands.map(|r| Clip::new(r.x, r.y, r.w, r.h)).filter(|r| !r.is_empty()).into_iter().chain(pointers).reduce(union)
    }
    fn follow_pointers(&mut self, now: Instant, font: &mut Option<CachedFont>) -> Option<Clip> {
        let session = self.session.as_mut()?;
        let (l, model) = (&self.layout, &mut session.core.model);
        let r = l.canvas(model.width(), model.height());
        let place = cursors::Place { image: (r.x, r.y), view: l.view(self.window.0 as i32, self.window.1 as i32), scale: l.scale };
        self.cursors.step(now, model, place, |name| {
            let (size, raster) = libbui::text::scaled_font(cursors::LABEL_SIZE, l.scale as u32);
            font.as_mut().map_or_else(|| (name.len() * bitmap_font::metrics_at(raster).char_width) as i32, |font| ttf_font::text_width(font, name, size))
        })
    }
    /// The left button and the pointer over the image while the Pull tool is chosen.
    fn pull_at(&mut self, input: &InputState, x: i32, y: i32) {
        let on = self.point(x, y);
        let slime = on.is_some_and(|(x, y)| self.canvas().materials().is_some_and(|m| m[y as usize * self.width + x as usize] != 0));
        if slime || self.jiggle.held.is_some() { libbui::pointer::want(libbui::pointer::Shape::Hand); }
        if input.mouse_pressed && self.takes_strokes() { self.jiggle.held = on.map(|at| (at, at)); }
        if !input.mouse_down { self.jiggle.held = None; }
        // A hand that leaves the image pulls along its edge.
        let r = self.layout.canvas(self.width, self.height);
        let to = |v: i32, origin: i32, size: usize| (v - origin).div_euclid(self.layout.scale).clamp(0, size as i32 - 1);
        if let Some((_, at)) = &mut self.jiggle.held { *at = (to(x, r.x, self.width), to(y, r.y, self.height)); }
    }
    /// Let the slime and the lava go on to `now`: to where the hands pull them, or back. Returns the part of the
    /// window to draw again.
    fn wobble(&mut self, now: Instant) -> Option<Clip> {
        let part = self.jiggle.advance(now, (self.width, self.height))?;
        let (w, h) = self.window;
        let (r, view) = (self.layout.canvas_part(part.x, part.y, part.w, part.h), self.layout.view(w as i32, h as i32));
        let shown = r.intersection(view);
        Some(Clip::new(shown.x, shown.y, shown.w, shown.h)).filter(|r| !r.is_empty())
    }
    /// Take in who pulls at what now.
    fn feel(&mut self, now: Instant) {
        if self.covered() { self.jiggle.held = None; }
        let picture = self.picture().clone();
        self.jiggle.follow(now, &picture, self.cursors.pulls());
    }
    /// The stroke goes on to `point`, or the shape's other end does, with Shift where it stays regular.
    fn reach(&mut self, point: Point) {
        self.aim = point;
        let (tool, shift, size) = (self.tool, self.picking.regular, (self.width, self.height));
        let Some(stroke) = &mut self.stroke else { return };
        if matches!(tool, 0 | 1 | 5 | 6) { return stroke.push(point); }
        stroke.truncate(1);
        stroke.push(if shift { regular(tool, stroke[0], point, size) } else { point });
    }
    /// Those keys are down now; returns whether what is being drawn follows them.
    fn hold(&mut self, held: Held) -> bool {
        // A Shift that comes with or after Command is a part of a shortcut. One that was down before goes on.
        self.picking.regular = held.shift && (self.picking.regular || !held.primary);
        self.picking.held = held;
        let before = self.drawing().map(<[Point]>::to_vec);
        if self.stroke.as_ref().is_some_and(|points| self.stroke_of(points).is_shape()) { self.reach(self.aim); }
        let (shift, size) = (self.picking.regular, (self.width, self.height));
        if let Some(polygon) = &mut self.polygon { polygon.turn(shift, size); }
        let hand = self.select.hold.clone();
        if self.select.drags() { self.select.go(self.aim, shift, self.canvas().picture()); }
        before.as_deref() != self.drawing() || hand != self.select.hold
    }
    /// What the tool draws with those points.
    fn ops(&self, points: &[Point]) -> Vec<DrawOp> {
        let Chosen { tool, width, style, .. } = self.chosen();
        collab::stroke(tool, width, style, self.paint(), points)
    }
    fn take_stroke(&mut self) -> Vec<DrawOp> { self.stroke.take().map_or_else(Vec::new, |points| self.ops(&points)) }
    /// The polygon as a part of the drawing, closed. One corner alone is none, and goes.
    fn take_polygon(&mut self) -> Vec<DrawOp> {
        let Some(polygon) = self.polygon.take() else { return Vec::new() };
        if self.message == CORNERS { self.message.clear(); }
        let corners = polygon.finished();
        if corners.len() > 1 { self.ops(&corners) } else { Vec::new() }
    }
    fn finish_stroke(&mut self) {
        let ops = self.take_stroke();
        self.put(ops);
        self.select.release();
        self.commit();
    }
    fn place_polygon(&mut self) { let ops = self.take_polygon(); self.put(ops); }
    /// Draw those on the drawing: one step of undo.
    fn put(&mut self, ops: Vec<DrawOp>) {
        if ops.is_empty() { return; }
        self.hear_put();
        if let Some(session) = &mut self.session { return session.core.submit_stroke(ops); }
        let mut image = self.canvas().clone();
        for op in &ops { image.act_alone(op); }
        // A thing can have moved without a trace, as white on white, and Undo takes that back too.
        if let [DrawOp::Change { change, .. }] = &ops[..] {
            self.history.push(image);
            if matches!(change, Change::Look(_)) { self.remember_color(); }
        } else { self.drew(image); }
    }
    /// The polygon's last corner goes, and with the first one the polygon.
    fn take_back(&mut self) {
        if self.polygon.as_mut().is_some_and(|p| p.back()) { return; }
        self.polygon = None;
        if self.message == CORNERS { self.message.clear(); }
    }
    /// Take what is in hand out of it, each thing as what draws it: a stroke whose button is still down, a
    /// polygon that is not closed, a change of a thing on `drawing`, and a text. Returns with them whether that is
    /// all: a text of more than `most` bytes stays in hand, and the status line says why. All that ends an edit goes through here, for
    /// the drawing (`place_all`) or for the one that somebody's New took away (`keep_session`), which is sent
    /// to nobody and takes a text of any size.
    fn let_go(&mut self, most: usize, drawing: &Drawing) -> (Vec<Vec<DrawOp>>, bool) {
        let mut hand = vec![self.take_stroke(), self.take_polygon(), self.take_change(drawing)];
        let text = self.text.as_ref().map_or(Ok(Vec::new()), |text| text.ops(self.paint(), most));
        match text {
            Ok(ops) => { self.text = None; hand.push(ops); (hand, true) }
            Err(why) => { self.message = why.into(); (hand, false) }
        }
    }
    /// What is in hand becomes a part of the drawing. Returns false if a text cannot; what was asked for
    /// must not go on without it.
    fn place_all(&mut self) -> bool {
        let (hand, all) = self.let_go(text::SENT, &self.whole().clone());
        for ops in hand { self.put(ops); }
        all
    }
    /// The left button and the pointer over the image while the Polygon tool is chosen.
    fn corner_at(&mut self, input: &InputState, x: i32, y: i32) {
        let (on, shift, size) = (self.point(x, y), self.picking.regular, (self.width, self.height));
        let Some(polygon) = &mut self.polygon else {
            let ready = self.takes_strokes();
            if let Some(point) = on.filter(|_| input.mouse_pressed && ready) {
                self.polygon = Some(Polygon::new(point, input.time_ms));
                self.message = CORNERS.into();
            }
            return;
        };
        if let Some(point) = on { polygon.aim(point, shift, size); }
        let step = if input.mouse_pressed && on.is_some() { polygon.press(input.time_ms) } else if input.mouse_released { polygon.release() } else { return };
        match step {
            Step::Open => {}
            Step::Close => self.place_polygon(),
            Step::Full => self.message = "A polygon has no more corners than this one; press Return to close it".into(),
        }
    }
    /// A key for the polygon that is being drawn; returns whether it took it.
    fn polygon_key(&mut self, input: &libbui::KeyInput<'_>) -> bool {
        if self.polygon.is_none() || input.primary() { return false; }
        match input.key {
            libbui::Key::Enter => self.place_polygon(),
            libbui::Key::Backspace | libbui::Key::Delete => self.take_back(),
            libbui::Key::Escape => while self.polygon.is_some() { self.take_back(); },
            _ => return false,
        }
        true
    }
    /// The drawing becomes `image`, which something painted with the color chosen. What it painted can be selected also
    /// where it looks like what it lies on.
    fn drew(&mut self, image: Drawing) {
        if image.state() != self.canvas().state() {
            self.history.push(image);
            self.remember_color();
        }
    }
    fn remember_color(&mut self) {
        let color = self.color();
        if color != [255; 3] && !self.recent.contains(&color) { self.recent.copy_within(0..7, 1); self.recent[0] = color; }
    }
    /// The left button and the pointer over the image while the Text tool is chosen. A press beside
    /// the text that is being written places it, and one with none there starts one.
    fn write_at(&mut self, input: &InputState, x: i32, y: i32) {
        let on = self.point(x, y);
        if on.is_some() { libbui::pointer::want(libbui::pointer::Shape::Text); }
        let r = self.layout.canvas(self.width, self.height);
        let at = ((x - r.x).div_euclid(self.layout.scale), (y - r.y).div_euclid(self.layout.scale));
        if !input.mouse_pressed {
            if let Some(text) = &mut self.text { if input.mouse_down { text.drag(at, &self.faces); } else { text.release(); } }
            return;
        }
        if on.is_none() { return; }
        let f = self.text.as_ref().map(Text::frame);
        let inside = f.map(|f| at.0 >= f.x && at.0 < f.x + f.w && at.1 >= f.y && at.1 < f.y + f.h);
        let ready = self.takes_strokes();
        match (&mut self.text, inside) {
            (Some(text), Some(true)) => text.press(input.time_ms, at, self.picking.held.shift),
            (Some(_), _) => { self.place_all(); }
            // A text goes on after the end of its session, and no other one begins.
            _ if !ready => {}
            _ => {
                self.text = Text::new(at, (self.width, self.height), &self.faces, self.font, self.letters);
                if self.text.is_none() { self.message = "This machine has none of Gus Kit's fonts".into(); }
            }
        }
    }
    /// A key for the text that is being written; returns whether it took it.
    fn write(&mut self, input: &libbui::KeyInput<'_>) -> bool {
        let Some(text) = &mut self.text else { return false };
        let clipboard = libbui::clipboard::connected();
        let wrote = text.key(input, &self.faces, || clipboard?.get(), |text| clipboard.is_some_and(|c| c.set(text)));
        if wrote == Wrote::GaveUp { self.text = None; }
        wrote != Wrote::NotMine
    }
    fn choose(&mut self, choice: Choice) {
        match choice {
            Choice::Tool(i) => {
                if i != self.tool {
                    // A stroke, a polygon, and a text are the tool's that began them.
                    if !self.place_all() { return; }
                    self.jiggle.held = None;
                    self.deselect();
                }
                self.tool = i;
                if i == TEXT { self.faces.load(); }
            }
            // The letters have sizes of their own.
            Choice::Size(_) if !self.chosen().has_width() => {}
            Choice::Size(_) | Choice::Width(_) | Choice::Style(_) if self.selected().is_some() => {}
            Choice::Size(i) => self.widths[self.tool] = layout::LINES[i],
            Choice::Width(width) => self.widths[self.tool] = width,
            Choice::Style(style) => self.styles[self.tool] = Some(style),
            Choice::Font(i) => if i < self.faces.list().len() { self.font = i; },
            Choice::Letters(i) => self.letters = i,
            Choice::Texture(i) => self.texture = i as u8,
            Choice::Hue(hue) => (self.hue, self.selected_color) = (hue, None),
            Choice::Shade(sat, val) => (self.sat, self.val, self.selected_color) = (sat, val, None),
            Choice::Swatch(i) => {
                let color = self.recent.get(i.wrapping_sub(self.layout.presets.len())).copied().unwrap_or_else(|| node::preset(i));
                self.show_color(color);
            }
        }
        if self.chosen().has_width() || !matches!(choice, Choice::Size(_)) { self.dress(choice); }
        self.panel.set_letters((self.tool == TEXT).then_some((self.font, self.letters)));
        if let Some(text) = &mut self.text { text.restyle(&self.faces, self.font, self.letters); }
    }
    /// The left button and the pointer, which no menu or dialog has, at a device pixel. A press
    /// on the image starts a stroke, unless the colour popover was open: that press only closes it.
    fn pointer(&mut self, input: &InputState, x: i32, y: i32) {
        let open = self.panel.is_open();
        let chosen = self.chosen();
        if let Some(choice) = self.panel.pointer(chosen, input, (x, y), &self.layout, Theme::active()) { self.choose(choice); }
        if open { return; }
        if self.tool == TEXT { return self.write_at(input, x, y); }
        if self.tool == PULL { return self.pull_at(input, x, y); }
        if self.tool == POLYGON { return self.corner_at(input, x, y); }
        if self.tool == SELECT { return self.select_at(input, x, y); }
        if !input.mouse_pressed { return; }
        if self.takes_strokes() { if let Some(point) = self.point(x, y) { (self.stroke, self.aim) = (Some(vec![point]), point); } }
    }
}
#[cfg(test)]
fn menu() -> MenuBar { menu_among(false) }
/// The menus; the sidebar has one while there are `members` to show in it.
fn menu_among(members: bool) -> MenuBar {
    let view = members.then(|| Menu { label: b"View", items: vec![MenuItem::new(b"Sidebar", SIDEBAR, Shortcut::NONE)] });
    let menus = vec![
        Menu { label: b"File", items: vec![MenuItem::new(b"New", NEW, Shortcut::cmd(b'N')), MenuItem::new(b"New from Template...", FROM_TEMPLATE, Shortcut::cmd_shift(b'N')), MenuItem::new(b"Open...", OPEN, Shortcut::cmd(b'O')), MenuItem::new(b"Open Version...", OPEN_VERSION, Shortcut::cmd_shift(b'O')), MenuItem::new(b"Save", SAVE, Shortcut::cmd(b'S')), MenuItem::new(b"Save As...", SAVE_AS, Shortcut::cmd_shift(b'S')), MenuItem::new(b"Save as Template...", SAVE_AS_TEMPLATE, Shortcut::NONE), MenuItem::separator(), MenuItem::new(b"Close Window", QUIT, Shortcut::cmd(b'W')), MenuItem::new(b"Quit", QUIT, Shortcut::cmd(b'Q'))] },
        Menu { label: b"Session", items: vec![MenuItem::new(b"Host Session...", HOST_SESSION, Shortcut::NONE), MenuItem::new(b"Join Session...", JOIN_SESSION, Shortcut::NONE)] },
        Menu { label: b"Edit", items: vec![MenuItem::disabled(b"Undo", UNDO, Shortcut::cmd(b'Z')), MenuItem::disabled(b"Redo", REDO, Shortcut::cmd_shift(b'Z')), MenuItem::separator(), MenuItem::new(b"Sounds", SOUNDS, Shortcut::NONE)] },
    ];
    let mut menu = MenuBar::new(Rect::new(0, 0, 800, 0), menus.into_iter().chain(view).collect());
    menu.layout(Theme::active()); menu
}
/// Draw one line of text of logical `size` from `x`, its capitals centred on `row`'s middle and
/// clipped to it; returns its width in device pixels.
fn draw_label(fb: &mut Surface, font: Option<&mut CachedFont>, size: f32, text: &str, x: i32, row: Clip, color: Color) -> i32 {
    let (s, logical) = (fb.ui_scale() as i32, size);
    let (size, raster) = libbui::text::scaled_font(size, fb.ui_scale());
    fb.push_clip(row);
    // Placed in logical units and then scaled, so scale two is exactly twice scale one.
    let middle = (row.y as f32 + row.h as f32 / 2.0) / s as f32;
    let width = if let Some(font) = font {
        // Capitals stand 0.729 em above the baseline in the sans faces Breenix ships.
        // Rounded once, so an odd row's half unit is not lost.
        let y = (middle + 0.3645 * logical) as i32 * s - font.metrics(size).ascender as i32;
        ttf_font::draw_text(fb, font, text, x, y, size, color)
    } else {
        let height = bitmap_font::metrics_at(raster).char_height as i32;
        bitmap_font::draw_text_at(fb, text.as_bytes(), x as usize, (middle as i32 * s - height / 2).max(0) as usize, color, raster);
        (text.len() * bitmap_font::metrics_at(raster).char_width) as i32
    };
    fb.pop_clip();
    width
}
fn union(a: Clip, b: Clip) -> Clip {
    let x = a.x.min(b.x); let y = a.y.min(b.y);
    Clip::new(x,y,(a.x+a.w).max(b.x+b.w)-x,(a.y+a.h).max(b.y+b.h)-y)
}
#[path = "guskit/paint.rs"]
mod paint;
use paint::render;

fn publish(win: &mut Window, app: &App, menu: &MenuBar, font_size: f32) {
    // The others' pointers alone are news for a reader, not for the page a later one starts from.
    if !app.tree_stale && win.tree_reader_count() == 0 { return; }
    use libbui::widget::Widget;
    use breengel::tree::{Flag, Node, Role, Tree};
    let bounds = [0, 0, i64::from(win.width()), i64::from(win.height())];
    let l = app.layout;
    let canvas = l.canvas(app.width, app.height);
    let canvas_bounds = canvas.as_tree_rect();
    let chosen = app.chosen();
    let size = layout::LINES.iter().position(|&w| w == chosen.width).map_or_else(|| chosen.width.to_string(), |i| ["small", "medium", "large"][i].into());
    let mut children = vec![node::canvas(canvas_bounds, app.width, app.height, app.canvas().canvas().digest()), node::status(l.status.as_tree_rect(), &node::Status { tool: NAMES[app.tool], size: &size, width: chosen.width, style: ["outline", "filled", "both"][chosen.style as usize], color: app.color(), undo: app.undo_depth(), redo: app.redo_depth(), dirty: app.dirty(), file: app.file.as_ref().and_then(|p| p.to_str()), message: app.status(), font_path: win.display_path(), font_size })];
    children[0].clip = canvas.intersection(l.view(win.width() as i32, win.height() as i32)).as_tree_rect();
    if let Some(session)=app.told_session() { children.push(node::collab(bounds,&session.core.model)); }
    let logical = app.logical_window();
    let scaled = |mut n: Node| { n.bounds = n.bounds.map(|v| v * i64::from(l.scale)); n.clip = n.clip.map(|v| v * i64::from(l.scale)); n };
    children.extend(l.scroll.bar_nodes("canvas", logical, Theme::active()).into_iter().map(scaled));
    children.extend(menu.tree_nodes("menu", Some("root"), logical, Theme::active()).into_iter().map(scaled));
    children.extend(app.panel.nodes(chosen, logical, Theme::active()).into_iter().map(scaled));
    children.push(node::well(l.well.as_tree_rect(), app.color(), app.panel.shows(Well::Color)));
    children.push(node::texture_well(l.texture_well.as_tree_rect(), TEXTURES[usize::from(app.texture)].name, app.panel.shows(Well::Texture)));
    if app.panel.shows(Well::Texture) {
        children.extend(TEXTURES.iter().zip(l.textures).enumerate().map(|(i, (t, r))| node::texture(r.as_tree_rect(), i, t.name, i == usize::from(app.texture))));
    }
    if app.tool == TEXT {
        let (list, open) = (app.faces.list(), app.panel.shows(Well::Letters));
        children.push(node::letters_well(l.letters_well.as_tree_rect(), list.get(app.font).map_or("", |f| f.name), layout::SIZES[app.letters], open));
        if open {
            children.extend(list.iter().zip(l.fonts).enumerate().map(|(i, (f, r))| node::letters(r.as_tree_rect(), &format!("font-{i}"), f.name, i == app.font)));
            children.extend(layout::SIZES.iter().zip(l.letters).enumerate().map(|(i, (n, r))| node::letters(r.as_tree_rect(), &format!("letters-{n}"), &n.to_string(), i == app.letters)));
        }
    }
    if let Some(polygon) = &app.polygon { children.push(node::polygon(canvas_bounds, polygon.corners(), polygon.closes())); }
    if let Some(text) = &app.text {
        let f = text.frame();
        children.push(node::text(l.canvas_part(f.x, f.y, f.w, f.h).as_tree_rect(), &text.text(), text.cursor(), text.selection()));
    }
    if let Some((thing, f)) = app.in_frame() {
        let (place, corner) = (thing.place(), app.canvas().picture());
        let part = |x: i32, y: i32, w: i32, h: i32| l.canvas_part(x - corner.x, y - corner.y, w, h);
        let handles: Vec<_> = select::handles(thing, f).into_iter().map(|((x, y), _)| { let r = part(x, y, 1, 1); (r.x, r.y) }).collect();
        children.push(node::selection(part(f.x, f.y, f.w, f.h).as_tree_rect(), NAMES[thing.tool()], [place.x, place.y, place.w, place.h], &thing.points().unwrap_or_default(), &handles));
    }
    if app.panel.shows(Well::Color) { children.push(node::hue(l.hue.as_tree_rect())); children.push(node::sv(l.sv.as_tree_rect())); }
    if let Some(p) = &app.picker {
        let key = if p.mode() == libbui::widget::file_picker::Mode::Save { "save-as" } else { "open" };
        children.extend(p.tree_nodes(key, Some("root"), logical).into_iter().map(scaled));
    }
    children.extend(app.people_nodes().into_iter().map(scaled));
    children.extend(app.sheet_nodes());
    if let Some(dialog) = &app.session_dialog { children.extend(dialog.nodes(&app.message, app.logical_window(), l.scale)); }
    if let Some(q) = app.confirm.as_ref().filter(|q| q.shown()) { children.extend(node::dialog(q.dialog.tree_nodes("confirm", Some("root"), app.logical_window()), "confirm", &[], serde_json::json!({"error": q.dialog.error()}), l.scale)); }
    if let Some((d, _)) = &app.pictures.own.asking { children.extend(node::dialog(d.tree_nodes("template", Some("root"), app.logical_window()), "template", &[], serde_json::json!({"error": d.error()}), l.scale)); }
    if let Some((d, _)) = &app.asking { children.extend(node::dialog(d.tree_nodes("replace", Some("root"), app.logical_window()), "replace", &[], serde_json::Value::Null, l.scale)); }
    win.set_tree(Tree { root: Node { key: "root".into(), parent: None, role: Role::Window, name: app.live().map_or_else(||"Gus Kit".into(),|s|format!("Gus Kit ({})",s.core.model.name)), value: serde_json::Value::Null, bounds, clip: bounds, flags: vec![Flag::Enabled, Flag::Visible] }, children });
}
/// The keys that only change what others mean: Control, Shift, Alt, and Command.
fn is_modifier(keycode: u32) -> bool { matches!(keycode, 29 | 42 | 54 | 56 | 97 | 100 | 125 | 126) }
fn handle(app: &mut App, menu: &mut MenuBar, delivered: &breengel::Delivered) -> Handled {
    // Shift keeps what is being drawn regular from the moment it goes down, and counts for a click in the
    // picker and for its next key, as Command does.
    let turned = match delivered.event {
        Event::KeyPress { keycode, modifiers, .. } => app.hold(Held {
            shift: modifiers.shift || matches!(keycode, 42 | 54), primary: modifiers.ctrl || modifiers.logo || matches!(keycode, 29 | 97 | 125 | 126),
        }),
        Event::KeyRelease { modifiers, .. } => app.hold(Held { shift: modifiers.shift, primary: modifiers.ctrl || modifiers.logo }),
        _ => false,
    };
    if app.file_busy() {
        let escape = delivered.event.key_input().is_some_and(|input| input.key == libbui::Key::Escape);
        if escape && app.file_io.cancel_open() {
            app.pictures.own.errand = None;
            app.message.clear();
            return Handled::Redraw;
        }
        return match delivered.event {
            Event::CloseRequested | Event::KeyPress { .. } | Event::MouseButton { pressed: true, .. } => {
                app.message = format!("{}: file operation already in progress", app.file_io.status().unwrap_or("File operation")); Handled::Redraw
            }
            Event::PointerCancel | Event::MouseButton { pressed: false, .. } => {
                let (before, drawn) = (app.look(), app.stroke.is_some());
                app.panel.leave();
                app.jiggle.held = None;
                app.finish_stroke();
                if drawn || before != app.look() { Handled::Redraw } else { Handled::NoChange }
            }
            _ => Handled::NoChange,
        };
    }
    match delivered.event {
        Event::CloseRequested => app.request_quit(),
        Event::KeyPress { ascii, keycode, modifiers, .. } => {
            app.picking.chord = None;
            if is_modifier(keycode) { return if turned { Handled::Redraw } else { Handled::NoChange }; }
            if let Some(dialog) = app.dialog_mut() {
                let Some(mut input) = delivered.event.key_input() else { return Handled::NoChange };
                // Typed text reaches a field as Event::Text; a press brings keys and shortcuts.
                if !input.primary() { input.text = ""; }
                // Space presses a focused button; in a field it is typed text.
                if input.key == libbui::Key::Space && dialog.focused_button().is_none() { input.key = libbui::Key::Char; }
                let event = dialog.key(&input);
                app.answer(event);
            } else if let Some(sheet) = &mut app.sheet {
                let Some(input) = delivered.event.key_input() else { return Handled::NoChange };
                let answer = sheet.key(&input, Theme::active());
                app.sheet_answer(answer);
            } else if let Some(picker) = &mut app.picker {
                let Some(input) = delivered.event.key_input() else { return Handled::NoChange };
                // Plain typing arrives again as Event::Text, which feeds it once.
                if matches!(input.key, libbui::Key::Char | libbui::Key::Space) {
                    if libbui::shortcut::types_text(&input) { return Handled::NoChange; }
                    app.picking.chord = Some(input.text.into());
                }
                picker.set_time(delivered.time_ns / 1_000_000);
                let event = picker.key(&input);
                app.picker_event(event);
            }
            // An open menu takes the keys, so Escape closes it before it closes the colour picker.
            else if menu.is_open() { if let MenuEvent::Activated(action) = delivered.event.key_input().map_or(MenuEvent::None, |input| menu.key(&input)) { app.command(action); } }
            else if delivered.event.key_input().is_some_and(|input| app.panel.key(&input)) {}
            else if delivered.event.key_input().is_some_and(|input| app.polygon_key(&input) || app.select_key(&input)) {
                if matches!(keycode, breengel::keys::UP | breengel::keys::DOWN | breengel::keys::LEFT | breengel::keys::RIGHT) { app.select.arrow = keycode; }
            }
            // A text has the keyboard while it is written: plain typing arrives again as Event::Text, and
            // so does a Command chord's letter, which is none.
            else if app.text.is_some() && delivered.event.key_input().is_some_and(|input| {
                if matches!(input.key, libbui::Key::Char | libbui::Key::Space) {
                    if libbui::shortcut::types_text(&input) { return false; }
                    app.picking.chord = Some(input.text.into());
                }
                app.write(&input)
            }) {}
            else if let Some(action) = delivered.event.key_input().and_then(|input| menu.match_key(&input)) { app.command(action); }
            else if app.text.is_some() { return Handled::NoChange; }
            else if !modifiers.ctrl && !modifiers.alt && !modifiers.logo { if let Some(choice) = panel::shortcut(ascii) { app.choose(choice); } }
        },
        Event::Text { ref text } if app.dialog_mut().is_some() => {
            // bwm also emits control text after Tab/Enter key actions.
            if text.chars().all(char::is_control) { return Handled::NoChange; }
            let input = libbui::KeyInput::text(text);
            let event = app.dialog_mut().map_or(DialogEvent::None, |d| d.key(&input));
            app.answer(event);
        },
        Event::Text { ref text } if app.picker.is_some() => {
            // Control text follows Tab, Return and Control chords, and a Command chord's letter
            // follows its key press: neither is typing.
            if app.picking.chord.take().is_some_and(|c| c == *text) || text.chars().all(char::is_control) { return Handled::NoChange; }
            let input = libbui::KeyInput::text(text);
            let event = app.picker.as_mut().unwrap().key(&input);
            app.picker_event(event);
        },
        Event::Text { ref text } if app.text.is_some() && !menu.is_open() => {
            if app.picking.chord.take().is_some_and(|c| c == *text) || text.chars().all(char::is_control) { return Handled::NoChange; }
            if !app.text.as_mut().is_some_and(|t| t.type_in(text, &app.faces)) { return Handled::NoChange; }
        },
        // An arrow key that is held moves the selected thing on in one step of undo, whatever Shift does meanwhile.
        Event::KeyRelease { keycode, .. } => {
            let nudged = keycode == app.select.arrow && app.select.changes().is_some() && !app.select.drags() && !app.panel.down;
            if nudged { app.commit(); }
            if !turned && !nudged { return Handled::NoChange; }
        }
        Event::Scroll { delta_y, .. } if app.picker.is_some() => {
            let picker = app.picker.as_mut().unwrap();
            let event = picker.wheel(delta_y);
            let changed = picker.take_redraw();
            app.picker_event(event);
            if !changed { return Handled::NoChange; }
        },
        Event::Scroll { delta_x, delta_y } if app.dialog_mut().is_some() => {
            let moved = app.dialog_mut().and_then(Dialog::form_mut).is_some_and(|form| form.wheel(delta_x, delta_y));
            if !moved { return Handled::NoChange; }
        },
        Event::Scroll { delta_x, delta_y } if app.sheet.is_some() => if !app.sheet.as_mut().is_some_and(|sheet| sheet.wheel(delta_x, delta_y)) { return Handled::NoChange; },
        Event::Timer { id: CARDS, .. } => if !app.sheet.as_mut().is_some_and(|sheet| sheet.tick(delivered.time_ns / 1_000_000)) { return Handled::NoChange; },
        Event::MouseButton { button: breengel::buttons::LEFT, pressed, x, y } => {
            let input = InputState::from_raw(x / app.layout.scale,y / app.layout.scale, u32::from(pressed), u32::from(!pressed), delivered.time_ns / 1_000_000);
            if let Some(dialog) = app.dialog_mut() { let event = dialog.update(&input); app.answer(event); return Handled::Redraw; }
            // While its save runs, a shown question ignores the pointer, and so does the window behind it.
            if app.confirm.as_ref().is_some_and(|q| q.shown()) { return Handled::NoChange; }
            if let Some(sheet) = &mut app.sheet { let answer = sheet.pointer(&input, Theme::active()); app.sheet_answer(answer); return Handled::Redraw; }
            if let Some(picker) = &mut app.picker {
                app.picking.down = pressed;
                let event = picker.pointer(&input, app.picking.held);
                app.picker_event(event);
                return Handled::Redraw;
            }
            // The open popover takes the press, even one on the menu bar.
            let was_open = menu.is_open();
            if !app.panel.is_open() { if let MenuEvent::Activated(action) = menu.update(&input, Theme::active()) { app.command(action); } }
            if !was_open && !menu.is_open() {
                app.pointer(&input, x, y);
                if !pressed { if let Some(point) = app.point(x, y) { app.reach(point); } app.finish_stroke(); }
            }
        },
        Event::MouseMove { x,y } => {
            let input = InputState::from_raw(x / app.layout.scale, y / app.layout.scale, 0, 0, delivered.time_ns / 1_000_000);
            let down = app.panel.down;
            if let Some(dialog) = app.dialog_mut() {
                // A drag keeps the button down, so it selects in a field.
                dialog.update(&InputState { mouse_down: down, ..input });
                return if dialog.last_update_redraw() { Handled::Redraw } else { Handled::NoChange };
            }
            if app.confirm.as_ref().is_some_and(|q| q.shown()) { return Handled::NoChange; }
            if let Some(sheet) = &mut app.sheet {
                sheet.pointer(&InputState { mouse_down: down, ..input }, Theme::active());
                return if sheet.redraw { Handled::Redraw } else { Handled::NoChange };
            }
            if let Some(picker) = &mut app.picker {
                // A drag keeps the button down, so the browser can drag-select its rows.
                let down = u32::from(app.picking.down);
                let input = InputState::from_raw(x / app.layout.scale,y / app.layout.scale,down,down,delivered.time_ns / 1_000_000);
                let event = picker.pointer(&input, app.picking.held);
                let changed = picker.take_redraw();
                app.picker_event(event);
                if !changed && app.picker.is_some() { return Handled::NoChange; }
            }
            else if menu.is_open() { let input = InputState::from_raw(x / app.layout.scale, y / app.layout.scale, 0, 0, delivered.time_ns / 1_000_000); menu.update(&input, Theme::active()); }
            else {
                let (before, down) = (app.look(), app.panel.down);
                let (text, corner) = (app.text.as_ref().map(Text::bounds), app.polygon.as_ref().map(Polygon::mark));
                let hand = app.select.hold.clone();
                app.pointer(&InputState { mouse_down: down, ..input }, x, y);
                // A fill is at its press alone.
                if app.tool == 5 && app.stroke.is_some() { return Handled::NoChange; }
                let drawn = app.point(x, y).filter(|_| app.stroke.is_some()).map(|point| app.reach(point)).is_some();
                let same = text == app.text.as_ref().map(Text::bounds) && corner == app.polygon.as_ref().map(Polygon::mark) && hand == app.select.hold;
                if !drawn && same && before == app.look() { return Handled::NoChange; }
            }
        },
        // No row or button of a picker or a dialog is under a pointer outside the window.
        Event::PointerLeave { .. } if !app.panel.down && !app.picking.down && (app.picker.is_some() || app.sheet.is_some() || app.dialog_mut().is_some()) => {
            let (x, y) = app.outside();
            return handle(app, menu, &breengel::Delivered { event: Event::MouseMove { x, y }, ..delivered.clone() });
        }
        // A drag goes on outside the window until its release.
        Event::PointerLeave { .. } if app.panel.down => return Handled::NoChange,
        Event::PointerLeave { .. } | Event::PointerCancel => {
            let (before, drawn) = (app.look(), app.stroke.is_some() || app.select.drags() || app.select.changes().is_some());
            app.panel.leave();
            app.jiggle.held = None;
            if let Some(text) = &mut app.text { text.release(); }
            if let Some(polygon) = &mut app.polygon { polygon.let_go(); }
            // A stroke whose pointer is taken away ends where it is.
            app.finish_stroke();
            if !drawn && before == app.look() { return Handled::NoChange; }
        },
        _ => return Handled::NoChange,
    }
    menu.set_enabled(HOST_SESSION, app.can_host()); menu.set_enabled(JOIN_SESSION, app.can_join());
    menu.set_enabled(UNDO, app.can_undo());
    menu.set_enabled(REDO, app.redo_depth() > 0);
    Handled::Redraw
}
fn invalidate(app: &mut App, redraw: &mut bool, delta: Option<Clip>) {
    app.damage = if *redraw { app.damage.zip(delta).map(|(a,b)| union(a,b)) } else { delta };
    *redraw = true;
}
/// Scroll the image: its bars, the wheel (across with Shift held), and the arrow, Page, Home,
/// and End keys. An event it does not take is left to `dispatch_input`.
fn scroll_image(app: &mut App, menu: &mut MenuBar, delivered: &breengel::Delivered, redraw: &mut bool) -> Option<Handled> {
    // bwm's wheel events carry no modifiers.
    if let Event::KeyPress { modifiers, .. } | Event::KeyRelease { modifiers, .. } = delivered.event { app.picking.held.shift = modifiers.shift; }
    let (now, held, s) = (delivered.time_ns / 1_000_000, app.layout.scroll.held(), app.layout.scale);
    let outside = InputState::from_raw(-1, -1, 0, u32::from(held), now);
    if menu.is_open() || app.covered() {
        // What opened over a dragged thumb has the pointer now.
        if held { app.layout.scroll.update(&outside); }
        return None;
    }
    // A text that is being written has the arrow keys.
    if (app.text.is_some() || app.selected().is_some()) && matches!(delivered.event, Event::KeyPress { .. }) { return None; }
    // A stroke keeps the image still and the pointer to itself, and so does a hand that pulls or moves something.
    if app.stroke.is_some() || app.jiggle.held.is_some() || app.select.drags() { return matches!(delivered.event, Event::Scroll { .. }).then_some(Handled::NoChange); }
    // The open popover has the pointer.
    let open = app.panel.is_open();
    let shift = app.picking.held.shift;
    let (taken, moved) = match delivered.event {
        Event::Scroll { .. } if open => (true, false),
        Event::Scroll { delta_x, delta_y } => {
            let (dx, dy) = if shift { (delta_x.saturating_sub(delta_y), 0) } else { (delta_x, delta_y) };
            (true, app.layout.scroll.wheel(dx, dy))
        }
        Event::MouseButton { button: breengel::buttons::LEFT, pressed, x, y } if held || !open => {
            (app.layout.scroll.update(&InputState::from_raw(x / s, y / s, u32::from(pressed), u32::from(!pressed), now)), app.layout.scroll.last_update_redraw())
        }
        Event::MouseMove { x, y } => {
            // A press the image or the palette has does not light a bar up.
            let (x, y) = if held || !(open || app.panel.down) { (x / s, y / s) } else { (-1, -1) };
            let down = u32::from(held);
            (app.layout.scroll.update(&InputState::from_raw(x, y, down, down, now)), app.layout.scroll.last_update_redraw())
        }
        // A drag goes on outside the window until its release.
        Event::PointerLeave { .. } if !held => { app.layout.scroll.update(&outside); (false, app.layout.scroll.last_update_redraw()) }
        Event::PointerCancel if held => { app.layout.scroll.update(&outside); (true, app.layout.scroll.last_update_redraw()) }
        Event::Timer { id: SCROLL, .. } => (true, app.layout.scroll.tick(now)),
        Event::KeyPress { .. } => (false, delivered.event.key_input().is_some_and(|input| app.layout.scroll.key(&input))),
        _ => return None,
    };
    if moved {
        // The image's view with its hairline, and the bars in the margin beside it.
        let (x, y) = (app.layout.canvas_x - app.layout.line, app.layout.canvas_y - app.layout.line);
        invalidate(app, redraw, Some(Clip::new(x, y, app.window.0 as i32 - x, app.window.1 as i32 - y)));
    }
    let mut left = false;
    match delivered.event {
        // A pointer that came to the bars left the palette.
        Event::MouseMove { .. } if taken => left = change_panel(app, redraw, Panel::leave),
        // An event beside the bars that ends a hover there still acts.
        Event::MouseButton { .. } | Event::MouseMove { .. } | Event::PointerLeave { .. } if moved && !taken => { dispatch_input(app, menu, delivered, redraw); }
        _ => {}
    }
    if moved || left { Some(Handled::Redraw) } else { taken.then_some(Handled::NoChange) }
}
/// Change the palette outside `dispatch_input`; returns whether that shows.
fn change_panel(app: &mut App, redraw: &mut bool, change: impl FnOnce(&mut Panel)) -> bool {
    let before = app.look();
    change(&mut app.panel);
    let damage = before.damage(&app.look(), &app.layout);
    if let Some(r) = damage { invalidate(app, redraw, Some(Clip::new(r.x, r.y, r.w, r.h))); }
    damage.is_some()
}
/// Act on one of the window's events.
fn deliver(app: &mut App, menu: &mut MenuBar, delivered: &breengel::Delivered, redraw: &mut bool) -> Handled {
    if let Some(handled) = group::pointer(app, menu, delivered, redraw) { return handled; }
    let changed = match delivered.event {
        Event::Timer { id: TIP, .. } => {
            let shows = change_panel(app, redraw, |p| { p.tooltip.tick(delivered.time_ns / 1_000_000); });
            return if shows { Handled::Redraw } else { Handled::NoChange };
        }
        Event::MouseButton { button, pressed, .. } => {
            if button == breengel::buttons::LEFT { app.panel.down = pressed; }
            change_panel(app, redraw, |p| { p.tooltip.hide(); })
        }
        Event::PointerCancel => { app.panel.down = false; false }
        // What a key, the wheel, or a close opens or moves has no tooltip over it.
        Event::KeyPress { .. } | Event::Scroll { .. } | Event::CloseRequested => change_panel(app, redraw, |p| { p.tooltip.hide(); }),
        _ => false,
    };
    let handled = scroll_image(app, menu, delivered, redraw).unwrap_or_else(|| dispatch_input(app, menu, delivered, redraw));
    if changed { Handled::Redraw } else { handled }
}
fn dispatch_input(app: &mut App, menu: &mut MenuBar, delivered: &breengel::Delivered, redraw: &mut bool) -> Handled {
    let modal = menu.is_open() || app.covered();
    let before = app.stroke_bounds();
    let drawn = app.stroke_points();
    let look = app.look();
    // What the status line shows, which a choice in the palette leaves as it was.
    let shown = (!matches!(delivered.event, Event::MouseMove { .. })).then(|| (app.status().to_owned(), app.file.clone()));
    let handled = handle(app, menu, delivered);
    if handled == Handled::Redraw {
        app.bring_up();
        let delta = if modal || menu.is_open() || app.covered() {
            None
        } else {
            let l = app.layout;
            let grown = if matches!(delivered.event, Event::MouseMove { .. }) { app.grown(drawn) } else { None };
            let parts = if grown.is_some() { [None, grown] } else { [before, app.stroke_bounds()] };
            let hand = app.select.changed.take().into_iter().chain(app.marks_damage());
            let stroke = parts.into_iter().flatten().chain(hand).map(|r| {
                let r = l.canvas_part(r.x, r.y, r.w, r.h);
                Clip::new(r.x,r.y,r.w,r.h)
            }).reduce(union);
            // The palette's controls, and the popover and the tooltip, which lie over the image.
            let panel = look.damage(&app.look(), &l).map(|r| Clip::new(r.x,r.y,r.w,r.h));
            if matches!(delivered.event, Event::MouseMove { .. }) {
                stroke.into_iter().chain(panel).reduce(union)
            } else {
                let mut r = app.content_damage();
                if let Some(stroke) = stroke { r = union(r,stroke); }
                if let Some(panel) = panel {
                    // The status line sits apart from them, so it joins them only if it changed too.
                    let s = l.status;
                    let same = r == Clip::new(s.x,s.y,s.w,s.h)
                        && shown.is_some_and(|(message, file)| message == app.status() && file == app.file);
                    r = if same { panel } else { union(r,panel) };
                }
                Some(r)
            }
        };
        invalidate(app,redraw,delta);
    }
    handled
}
/// Whether nobody can see the window: it is minimized, or another one of this user's lies over all of
/// it.
fn out_of_sight(id: u64) -> bool {
    use libbreenix::window::{abi::{win_flags, Plain, WinInfo}, list};
    let mut all = [WinInfo::ZERO; 64];
    let Ok(count) = list(&mut all) else { return false };
    let all = &all[..count.min(all.len())];
    let Some(own) = all.iter().find(|w| w.id == id) else { return false };
    let shows = |w: &WinInfo| w.flags & win_flags::VISIBLE != 0 && w.flags & win_flags::MINIMIZED == 0;
    let covers = |w: &WinInfo| w.x <= own.x && w.y <= own.y && i64::from(w.x) + i64::from(w.width) >= i64::from(own.x) + i64::from(own.width)
        && i64::from(w.y) + i64::from(w.height) >= i64::from(own.y) + i64::from(own.height);
    !shows(own) || all.iter().any(|w| w.id != id && shows(w) && w.z > own.z && covers(w))
}
/// Draw what changed, if anything did (`redraw`), and what moves once its next moment is due.
fn present_frame(win: &mut Window, app: &mut App, menu: &MenuBar,
    font: &mut Option<CachedFont>, font_size: f32, redraw: bool) -> Result<(), String> {
    let whole = Clip::new(0,0,win.width() as i32,win.height() as i32);
    // A scrolled image's rows can start before the window as well as end past it.
    let inside = |r: Clip| {
        let (x, y) = (r.x.clamp(0, whole.w), r.y.clamp(0, whole.h));
        Clip::new(x, y, (r.x+r.w).min(whole.w)-x, (r.y+r.h).min(whole.h)-y)
    };
    let mut parts: Vec<Clip> = if redraw { app.damage.map(inside).into_iter().collect() } else { Vec::new() };
    if redraw && parts.iter().all(Clip::is_empty) { parts = vec![whole]; }
    let (moving, now) = (app.moving(), Instant::now());
    if !moving.is_empty() && app.living.advance(now) { parts.extend(moving.into_iter().map(inside)); }
    if app.jiggle.wake(now).is_some_and(|wait| wait.is_zero()) { parts.extend(app.wobble(now).map(inside)); }
    if parts.is_empty() { return Ok(()); }
    let parts = living::cover(parts, 4);
    // ACQUIRE's replay is repair of this back buffer, not new frame
    // damage. Include it when drawing, but commit only this input's delta.
    let acquired = win.acquire(u64::MAX).map_err(|e| e.to_string())?;
    app.living.frames = if acquired.replay_full { vec![whole] } else {
        living::cover(parts.iter().copied().chain(acquired.replay.iter().map(|b| Clip::new(b.x,b.y,b.w,b.h))).collect(), 4)
    };
    render(win.surface().map_err(|e| e.to_string())?, app, menu, font, font_size)?;
    if redraw { publish(win, app, menu, font_size); }
    let parts: Vec<_> = parts.iter().map(|r| libbreenix::window::abi::Rect::new(r.x,r.y,r.w,r.h)).collect();
    win.commit(&parts).map_err(|e| e.to_string())?;
    Ok(())
}
#[path = "guskit/options.rs"] mod options;
use options::Options;
fn main() {
    let options=Options::parse(std::env::args().skip(1)).unwrap_or_else(|e| { eprintln!("{e}"); std::process::exit(2) });
    let mode = libbreenix::gpu::current_mode().expect("Gus Kit display mode");
    let scale = mode.scale.max(1);
    // The look sizes the layout and the window, so it is chosen first, not when the window
    // is created.
    breengel::look::apply();
    let (window_width, window_height) = dimensions::initial_window(mode.width, mode.height, scale, chrome_room());
    let home = PathBuf::from(std::ffi::OsString::from_vec(breengel::folders::home()));
    let group = Group::of(&home);
    let layout = Group::layout(group.as_ref(), scale, window_width, window_height);
    let (width,height) = if options.explicit_canvas { (options.width,options.height) }
        else { layout.content_size(window_width,window_height) };
    let next=options.file;
    let image = Drawing::new(width,height); let clean = image.state();
    let mut app = App { damage: None, window: (window_width, window_height), layout, width,height,history: History::new(image),clean,tool:0,widths:FIRST_WIDTHS,styles:Default::default(),hue:0,sat:0,val:0,stroke:None,aim:(0,0),polygon:None,selected_color:None,recent:[[0,0,0],[255,0,0],[0,255,0],[0,0,255],[255,255,0],[255,0,255],[0,255,255],[128,128,128]],sheet:None,pictures:sheet::Pictures::default(),confirm:None,quit:false,panel:Panel::new(&layout),file:next.map(PathBuf::from),known:None,message:String::new(),picker:None,picking:Picking::default(),palette:None,controls:None,canvas_surface:None,session:None,joining:None,cursors:Cursors::default(),tree_stale:true,texture:0,living:Living::default(),shown:0,jiggle:Jiggle::default(),sounds:Sounds::new(home.clone()),select:Select::default(),text:None,faces:Faces::default(),font:0,letters:3,session_dialog:None,file_io:file_io::State::default(),asking:None,picked:false,seen:None,keeper:Keeper::new(home.join(versions::FOLDER)),group };
    // The folder is looked into now, for the sheet to have its cards from the first time on.
    app.pictures.own = shelf::Shelf::new(home.join(shelf::FOLDER));
    app.pictures.own.refresh();
    if let Some(path) = app.file.clone() { if path.exists() { app.apply_file_result(file_io::Request::Open(path).run()); } }
    if let Some(session)=options.session {
        let port = session.2;
        app.start_session(session).unwrap_or_else(|e| {eprintln!("Gus Kit: {}", session_trouble(port, e));std::process::exit(1)});
    }
    let mut title=app.title();
    let mut win = Window::new(title.as_bytes(), window_width, window_height).unwrap_or_else(|e| { eprintln!("Gus Kit: {e}"); std::process::exit(1) });
    let mut menu = menu_among(app.group.is_some());
    let mut font = win.take_display_font();
    let mut font_size = win.display_size();
    let mut redraw = true;
    let mut menu_width = 0;
    let mut checked = false;
    let mut sidebar = false;
    let mut shape = Followed::default();
    // Where the pointer is, in device pixels.
    let mut pointed = app.outside();
    // Readable while the window has an event, from the first session on.
    let mut events = None;
    loop {
        // The menu bar, and the rule under it, span the window.
        let window = app.logical_window();
        let width = window.w;
        if width != menu_width {
            menu.set_rect(Rect::new(0, 0, width, menu.height()));
            menu.layout(Theme::active());
            menu_width = width;
        }
        if app.sounds.on != checked { checked = app.sounds.on; menu.set_checked(SOUNDS, checked); }
        if let Some(group) = app.group.as_ref().filter(|group| group.shown != sidebar) { sidebar = group.shown; menu.set_checked(SIDEBAR, sidebar); }
        // Its menus stay inside the client however the window is sized.
        menu.set_area(window);
        if app.settle() | app.fill_sheet() { app.tree_stale = true; invalidate(&mut app, &mut redraw, None); }
        retitle(&mut title, app.title(), win.id(), libbreenix::window::set_title)
            .unwrap_or_else(|e| { eprintln!("Gus Kit title: {e}"); std::process::exit(1) });
        menu.set_enabled(HOST_SESSION, app.can_host()); menu.set_enabled(JOIN_SESSION, app.can_join());
        for action in [NEW, FROM_TEMPLATE, OPEN, OPEN_VERSION, SAVE_AS_TEMPLATE] { menu.set_enabled(action, app.joining.is_none()); }
        menu.set_enabled(UNDO, app.can_undo()); menu.set_enabled(REDO, app.redo_depth() > 0);
        // What moves goes on to its next moment, unless nobody can see it.
        let now = Instant::now();
        app.feel(now);
        let (living, wobbles) = (!app.moving().is_empty(), app.jiggle.busy());
        let moves = (living || wobbles) && !app.living.away(now, || out_of_sight(win.id()));
        let due = living && app.living.due(now) || app.jiggle.wake(now).is_some_and(|wait| wait.is_zero());
        let presentation_failed = if redraw || moves && due {
            match present_frame(&mut win, &mut app, &menu, &mut font, font_size, redraw) {
                Ok(()) => { if redraw { app.tree_stale = false; } app.start_file_io() }
                Err(e) => { eprintln!("Gus Kit presentation refused: {e}"); true }
            }
        } else { false };
        // After the frame, which so waits for no sound.
        app.hear();
        if app.quit { break; }
        redraw = presentation_failed;
        app.damage = None;
        let mut pointer_motion = false;
        let mut reload_font = false;
        let mut resize = None;
        let collaborating=!app.can_start_session();
        // A folder being read or made, a file being read or saved, or a sheet with pictures to draw wakes
        // the loop soon to show it.
        let working = app.file_busy() || app.pictures.own.working() || app.sheet.as_ref().is_some_and(|sheet| !app.pictures.ready(sheet.picture_size(app.layout.scale))) || app.picker.as_ref().is_some_and(FilePicker::loading);
        let wait = Duration::from_millis(if working { 16 } else { 100 });
        let now = Instant::now();
        // The first frame with something that moves has drawn it by now.
        let next = (living && moves || !app.moving().is_empty() && !app.living.is_away()).then(|| app.living.wake(now));
        let wobble = app.jiggle.wake(now).filter(|_| !app.living.is_away());
        let wait = app.cursors.wake(now).into_iter().chain(next).chain(wobble).fold(wait, Duration::min);
        let wait_ns = wait.as_nanos() as u64;
        // One wait for this window's events, the session's sockets, and the next thing due.
        let mut waits = (collaborating || app.group.is_some()).then(|| {
            let events = events.get_or_insert_with(|| win.event_fd().unwrap_or_else(|e| { eprintln!("Gus Kit events: {e}"); std::process::exit(1) })).fd();
            let mut waits = app.others_wait(events);
            if let Some(session) = app.told_session().filter(|_| collaborating) { waits.extend(session.waits(events)); }
            waits
        });
        let mut dispatch = |delivered: &breengel::Delivered| {
            pointer_motion |= matches!(delivered.event, Event::MouseMove { .. });
            match delivered.event {
                Event::ResizeRequested { width, height } => { resize = Some((width, height)); app.damage = None; redraw = true; return Handled::Redraw; }
                Event::Resized { width, height } => {
                    app.resize_view(width, height);
                    app.damage = None; redraw = true; return Handled::Redraw;
                }
                _ => {}
            }
            if matches!(delivered.event, Event::FontChanged) { reload_font = true; app.controls = None; app.damage = None; redraw = true; return Handled::Redraw; }
            let of_pointer = matches!(delivered.event, Event::MouseMove { .. } | Event::MouseButton { button: breengel::buttons::LEFT, .. } | Event::PointerLeave { .. });
            match delivered.event {
                Event::MouseMove { x, y } | Event::MouseButton { x, y, .. } => pointed = (x, y),
                Event::PointerLeave { .. } => pointed = app.outside(),
                _ => {}
            }
            libbui::pointer::take();
            let handled = deliver(&mut app, &mut menu, delivered, &mut redraw);
            shape.after(of_pointer, || {
                let still = breengel::Delivered { event: Event::MouseMove { x: pointed.0, y: pointed.1 }, ..delivered.clone() };
                deliver(&mut app, &mut menu, &still, &mut redraw);
            });
            if redraw { Handled::Redraw } else { handled }
        };
        let result = match &mut waits { Some(waits) => win.wait_dispatch_or(wait_ns, waits, &mut dispatch), None => win.wait_dispatch(wait_ns, &mut dispatch) };
        let count=result.unwrap_or_else(|e| { if matches!(e, libbreenix::error::Error::Os(libbreenix::errno::Errno::ETIMEDOUT)) { 0 } else { eprintln!("Gus Kit dispatch: {e}"); std::process::exit(1) } });
        if let Some(shape) = shape.news() { let _ = breengel::drag::pointer(win.id(), shape); }
        if let Some(delay_ms) = app.layout.scroll.wake() { win.timer(SCROLL, delay_ms, 0); }
        if let Some(delay_ms) = app.panel.tooltip.wake() { win.timer(TIP, delay_ms, 0); }
        if let Some(delay_ms) = app.sheet.as_mut().and_then(Sheet::wake) { win.timer(CARDS, delay_ms, 0); }
        if let Some(delay_ms) = app.group.as_mut().and_then(|group| group.bar.scroll.wake()) { win.timer(PEOPLE, delay_ms, 0); }
        if let Some((width, height)) = resize {
            match win.apply_resize(width, height) {
                Ok(()) => app.resize_view(width, height),
                Err(e) => eprintln!("Gus Kit resize refused: {width}x{height}: {e}"),
            }
        }
        if reload_font {
            win.put_display_font(font.take());
            font = win.take_display_font();
            font_size = win.display_size();
            // The menus and an open dialog or picker measured their text in the old font.
            menu_width = 0;
            let (width, height) = app.window;
            app.resize_view(width, height);
        }
        if let Some(joining) = &mut app.joining {
            let status = joining.status.clone();
            joining.session.poll(0);
            if app.join_on(Instant::now()) { invalidate(&mut app, &mut redraw, None); }
            else if app.joining.as_ref().is_some_and(|j| j.status != status) { let part = app.content_damage(); invalidate(&mut app, &mut redraw, Some(part)); }
        }
        if app.attend(Instant::now()) { let part = app.people_damage(); if part.is_some() { invalidate(&mut app, &mut redraw, part); } }
        let mut session_changed = false;
        // Before the session's turn, so that what this user draws and points at leaves with it.
        app.tell(Instant::now(), pointed, menu.is_open());
        if let Some(session)=&mut app.session {
            let status=session.core.model.status.clone();
            session_changed = session.poll(0);
            if session.core.model.status != status { app.message.clear(); }
            app.width=session.core.model.width(); app.height=session.core.model.height();
        }
        if collaborating && app.keep_session() { invalidate(&mut app, &mut redraw, None); }
        if session_changed {
            app.bring_up();
            let delta = if menu.is_open() || app.covered() { None }
                else { Some(app.content_damage()) };
            invalidate(&mut app,&mut redraw,delta);
        }
        app.tree_stale |= redraw;
        if let Some(delta) = app.follow(Instant::now(), &mut font) { invalidate(&mut app, &mut redraw, Some(delta)); }
        // MAP_TREE is passive. Its attach probe needs a freshly sealed tree
        // page, which is published with a pixel commit, even on idle motion.
        if pointer_motion && win.tree_reader_count() != 0 && !redraw {
            invalidate(&mut app,&mut redraw,Some(Clip::new(0,0,1,1)));
        }
        if count != 0 && !redraw { let _ = win.commit_no_change(); }
    }
    if let Err(why) = app.keeper.finish() { eprintln!("Gus Kit: {why}"); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use breengel::{Delivered, Modifiers};

    /// The layout of the smallest client a first window gets.
    fn smallest(scale: u32) -> Layout { Layout::new(scale, dimensions::MIN_WIDTH * scale, dimensions::MIN_HEIGHT * scale) }

    /// What the pen draws through some points.
    /// The drawing with something done straight to its pixels, as a drawing of nothing but paper.
    fn painted(drawing: &Drawing, by: impl FnOnce(&mut Canvas)) -> Drawing { let mut c = drawing.canvas().clone(); by(&mut c); c.into() }
    fn pen(points: &[Point], color: [u8; 3]) -> Vec<DrawOp> { collab::stroke(0, 1, Style::Outline, canvas::textures::Paint { texture: 0, color }, points) }
    pub fn canvas_area_app(scale: u32) -> App {
        let options = Options::parse(std::iter::empty()).unwrap();
        let image = Drawing::new(options.width, options.height);
        App { damage: None, window: (4096, 4096), layout: smallest(scale), width:options.width,height:options.height,
            clean:image.state(),history:History::new(image),tool:0,widths:FIRST_WIDTHS,styles:Default::default(),aim:(0,0),polygon:None,hue:0,sat:0,val:0,
            stroke:None,selected_color:None,recent:[[0;3];8],sheet:None,pictures:sheet::Pictures::default(),confirm:None,quit:false,panel:Panel::new(&smallest(scale)),file:None,
            known:None,message:String::new(),picker:None,picking:Picking::default(),
            palette:None,controls:None,canvas_surface:None,session:None,joining:None,cursors:Cursors::default(),tree_stale:true,texture:0,living:Living::default(),shown:0,jiggle:Jiggle::default(),sounds:Sounds::default(),select:Select::default(),text:None,faces:Faces::default(),font:0,letters:3,session_dialog:None,file_io:file_io::State::default(),asking:None,picked:false,seen:None,keeper:Keeper::default(),group:None }
    }


    #[test]
    fn session_title_updates_the_registered_window_once_per_new_name() {
        for (name, file, previous, expected) in [
            (None, None, "Gus Kit", None),
            (None, Some("/home/gus/fish.png"), "Gus Kit", Some("fish.png")),
            (None, Some("/home/gus/a\u{1}b.png"), "fish.png", Some("a\u{fffd}b.png")),
            (None, None, "fish.png", Some("Gus Kit")),
            (Some("Host"), Some("/home/gus/fish.png"), "fish.png", Some("Gus Kit (Host)")),
            (Some("Peer"), None, "Gus Kit (Host)", Some("Gus Kit (Peer)")),
            (Some("Host"), None, "Gus Kit (Host)", None),
        ] {
            let mut title = previous.to_string();
            let mut requests = Vec::new();
            retitle(&mut title, window_title(name, file.map(Path::new)), 42, |id, bytes| {
                requests.push((id, bytes.to_vec()));
                Ok::<u64, ()>(0)
            }).unwrap();
            let wanted: Vec<_> = expected.into_iter().map(|s| (42, s.as_bytes().to_vec())).collect();
            assert_eq!(requests, wanted);
            assert_eq!(title, expected.unwrap_or(previous));
        }

        assert_eq!(window_title(Some(&"x".repeat(64)), None), format!("Gus Kit ({})", "x".repeat(54)));
        let unicode = window_title(Some(&"\u{1f3a8}".repeat(16)), None);
        assert_eq!(unicode, format!("Gus Kit ({})", "\u{1f3a8}".repeat(13)));
        assert!(unicode.len() <= libbreenix::window::abi::limits::MAX_TITLE);
    }

    #[test]
    fn every_look_keeps_the_palette_s_controls_apart_inside_it_and_the_picker_beside_it() {
        // Each control lies inside its container, clear of the others there, and inside the
        // visible client.
        fn apart_inside(parts: &[Rect], within: Rect, client: (i32, i32), what: &str) {
            for (i, a) in parts.iter().enumerate() {
                assert!(a.w > 0 && a.h > 0 && a.x >= within.x && a.y >= within.y && a.x + a.w <= within.x + within.w
                    && a.y + a.h <= within.y + within.h, "{what}: {a:?} outside {within:?}");
                assert!(a.x + a.w <= client.0 && a.y + a.h <= client.1, "{what}: {a:?} outside the visible client {client:?}");
                for b in &parts[i + 1..] {
                    assert!(a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y, "{what}: {a:?} overlaps {b:?}");
                }
            }
        }
        // The smallest first window, and the narrower client a resize can leave.
        for (name, theme) in [("current", Theme::current()), ("fixture", Theme::fixture()), ("alt", Theme::alt())] {
            for (scale, (width, height)) in [1, 2].into_iter().flat_map(|s| [(s, (640, 600)), (s, (800, 600))]) {
                let what = format!("{name} at scale {scale} in {width}x{height}");
                let s = scale as i32;
                let (right, foot) = (width * s, height * s);
                let l = Layout::with_theme(scale, &theme, right as u32, foot as u32);
                let mut controls = vec![l.tools_header, l.sizes_header, l.colors_header, l.well, l.textures_header, l.texture_well];
                controls.extend(l.tools); controls.extend(l.sizes); controls.push(l.slider); controls.push(l.styles_header); controls.extend(l.styles);
                apart_inside(&controls, l.sidebar, (right, foot), &what);
                // The largest brush's disc fits its button, and the picker opens clear of the
                // palette's controls and the status line, inside the client, and each swatch is
                // a target there.
                let d = layout::LINES[2] * s;
                assert!(l.sizes.iter().all(|r| r.w >= d && r.h >= d));
                let side = l.sidebar;
                assert!(l.view(4096, 4096).x >= side.x + side.w);
                assert!(controls.iter().all(|r| r.right() < l.popover.x), "{what}: {:?}", l.popover);
                assert!(l.popover.y >= l.status.y + l.status.h && l.popover.x + l.popover.w <= right
                    && l.popover.y + l.popover.h <= foot, "{what}: {:?}", l.popover);
                let mut parts = vec![l.hue, l.sv, l.preview, l.presets_label, l.recent_label];
                parts.extend(l.presets); parts.extend(l.recent);
                apart_inside(&parts, l.popover, (right, foot), &what);
                assert!(controls.iter().all(|r| r.right() < l.texture_popover.x), "{what}: {:?}", l.texture_popover);
                apart_inside(&l.textures, l.texture_popover, (right, foot), &what);
                assert!(controls.iter().all(|r| r.right() < l.letters_popover.x) && l.letters_popover.y >= l.status.y + l.status.h, "{what}: {:?}", l.letters_popover);
                apart_inside(&[&l.fonts[..], &l.letters].concat(), l.letters_popover, (right, foot), &what);
                apart_inside(&[l.letters_popover], Rect::new(0, 0, right, foot), (right, foot), &what);
                // Each of the 360 hues has a column of the bar the client shows, and a third of the
                // way along is green.
                let hues: std::collections::BTreeSet<u16> = (l.hue.x..(l.hue.x + l.hue.w).min(right)).map(|x| l.hue_at(x)).collect();
                assert_eq!((hues.len(), hues.first(), hues.last()), (360, Some(&0), Some(&359)), "{what}");
                assert_eq!(l.hue_at(l.hue.x + l.hue.w / 3), 120, "{what}: a third of the bar is green");
                // A client of 400 by 320 keeps the picker off the well (#4484).
                let least = Layout::with_theme(scale, &theme, 400 * scale, 320 * scale);
                let covered = least.popover.intersection(least.well);
                assert!(covered.w <= 0 || covered.h <= 0, "{name} at scale {scale}: {:?} covers {:?}", least.popover, least.well);
                // Too short a client for the full picker gets a shorter one, its parts apart too.
                let foot = l.canvas_y + l.popover.h - s;
                let short = Layout::with_theme(scale, &theme, right as u32, foot as u32);
                assert!(short.popover.h < l.popover.h, "{what}, shorter: {:?}", short.popover);
                let mut parts = vec![short.hue, short.sv, short.preview, short.presets_label, short.recent_label];
                parts.extend(short.presets); parts.extend(short.recent);
                apart_inside(&parts, short.popover, (right, foot), &format!("{what}, shorter"));
            }
        }
    }

    #[test]
    fn a_pull_is_play_and_leaves_the_drawing_and_its_undo_alone() {
        let mut app = canvas_area_app(1);
        let (l, mut pointer) = (app.layout, Pointer::new());
        let mut slime = Canvas::new(app.width, app.height);
        slime.shape(&canvas::shape::Shape::new(4, canvas::shape::Style::Filled, 1, &[(100, 100), (150, 100)]), canvas::textures::Paint { texture: 10, color: [60, 200, 70] });
        app.drew(slime.into());
        let (digest, undo, at) = (app.canvas().digest(), app.undo_depth(), |x: i32, y: i32| (l.canvas_x + x, l.canvas_y + y));
        pointer.key(&mut app, 35, "h", Modifiers::default());
        assert_eq!(app.tool, PULL);
        let mut now = Instant::now();
        let mut frame = |app: &mut App| { now += std::time::Duration::from_millis(16); app.feel(now); app.wobble(now) };
        pointer.button(&mut app, true, at(130, 100));
        frame(&mut app);
        pointer.move_to(&mut app, at(260, 120));
        let moved = (0..20).filter_map(|_| frame(&mut app)).last().expect("the window shows the piece pulled");
        assert!(moved.x + moved.w > at(250, 0).0 && moved.x <= at(60, 0).0, "{moved:?}");
        // Past the window's edge the hand goes on along the image's.
        pointer.move_to(&mut app, (-500, 90_000));
        assert_eq!(app.jiggle.held, Some(((130, 100), (0, app.height as i32 - 1))));
        pointer.button(&mut app, false, at(260, 120));
        assert_eq!(app.jiggle.held, None);
        let frames = (0..600).take_while(|_| { frame(&mut app); app.jiggle.busy() }).count();
        assert!((20..600).contains(&frames), "{frames} frames");
        // A press beside the piece gives a splash, and nothing else.
        pointer.click(&mut app, at(300, 300));
        pointer.button(&mut app, true, at(300, 300));
        assert!(frame(&mut app).is_some() && app.jiggle.busy());
        pointer.button(&mut app, false, at(300, 300));
        assert!((0..60).any(|_| { frame(&mut app); !app.jiggle.busy() }));
        assert_eq!((app.canvas().digest(), app.undo_depth(), app.stroke.is_none()), (digest, undo, true));
    }

    /// The window's pointer events, as main's loop delivers them.
    struct Pointer { menu: MenuBar, redraw: bool, now_ms: u64 }
    impl Pointer {
        fn new() -> Self { Self { menu: menu(), redraw: false, now_ms: 1000 } }
        fn send(&mut self, app: &mut App, event: Event) -> Handled {
            app.damage = None;
            self.redraw = false;
            self.now_ms += 10;
            deliver(app, &mut self.menu, &Delivered { serial: 1, time_ns: self.now_ms * 1_000_000, clicks: 1, event }, &mut self.redraw)
        }
        fn button(&mut self, app: &mut App, pressed: bool, (x, y): (i32, i32)) { self.send(app, Event::MouseButton { button: breengel::buttons::LEFT, pressed, x, y }); }
        fn click(&mut self, app: &mut App, at: (i32, i32)) { for pressed in [true, false] { self.button(app, pressed, at); } }
        /// A key as bwm sends it: its press, and the text it types.
        fn key(&mut self, app: &mut App, keycode: u32, text: &str, modifiers: Modifiers) {
            self.send(app, Event::KeyPress { ascii: text.bytes().next().unwrap_or(0), keycode, modifiers, text: text.into(), repeat: false });
            if !text.is_empty() { self.send(app, Event::Text { text: text.into() }); }
        }
        fn move_to(&mut self, app: &mut App, (x, y): (i32, i32)) -> Handled { self.send(app, Event::MouseMove { x, y }) }
    }
    fn centre(r: Rect) -> (i32, i32) { (r.x + r.w / 2, r.y + r.h / 2) }

    #[test]
    fn a_press_outside_the_colour_popover_only_closes_it() {
        let mut app = canvas_area_app(2);
        let (l, mut pointer) = (app.layout, Pointer::new());
        pointer.click(&mut app, centre(l.hue));
        assert_eq!(app.hue, 0, "the closed popover takes no press");
        app.stroke = None;
        let session = libbui::widget::Widget::tree_nodes(&pointer.menu, "m", None, Rect::new(0, 0, 4096, 4096), Theme::active())
            .into_iter().find(|n| n.key == "m/1").unwrap().bounds.map(|v| v as i32 * l.scale);
        let digest = app.canvas().digest();
        let image = l.canvas(app.width, app.height);
        for (what, at) in [("a tool", centre(l.tools[1])), ("the well", centre(l.well)), ("the menu bar", (session[0] + session[2] / 2, session[1] + session[3] / 2)),
            ("the image", (l.popover.right() + 60, image.y + 39))] {
            pointer.click(&mut app, centre(l.well));
            assert!(app.panel.is_open(), "the well opens it");
            pointer.click(&mut app, centre(l.presets[5]));
            assert!(app.panel.is_open() && app.color() == node::preset(5), "a swatch is chosen inside it");
            pointer.click(&mut app, at);
            assert!(!app.panel.is_open(), "{what}: a press outside closes it");
            assert_eq!((app.tool, pointer.menu.is_open(), app.canvas().digest()), (0, false, digest), "{what}: and does nothing else");
        }
        pointer.click(&mut app, centre(l.tools[1]));
        assert_eq!(app.tool, 1, "the next press acts");
    }

    #[test]
    fn the_hue_and_the_shade_follow_a_drag_until_its_release() {
        let mut app = canvas_area_app(2);
        let (l, mut pointer) = (app.layout, Pointer::new());
        pointer.click(&mut app, centre(l.well));
        let (y, green) = (centre(l.hue).1, l.hue.x + l.hue.w / 3);
        pointer.button(&mut app, true, (l.hue.x, y));
        assert_eq!(app.hue, 0);
        assert_eq!(pointer.move_to(&mut app, (green, y)), Handled::Redraw);
        assert_eq!(app.hue, 120);
        let popover = l.popover;
        assert!(app.damage.is_some_and(|d| d.x <= popover.x && d.x + d.w >= popover.right() && d.y <= popover.y && d.y + d.h >= popover.bottom()), "{:?}", app.damage);
        // Off the bar and past the window's edge the drag goes on, at the nearest hue.
        for (at, hue) in [((green, l.sv.bottom()), 120), ((9000, y), 359), ((-50, -50), 0), ((green, y), 120)] {
            pointer.move_to(&mut app, at);
            assert_eq!((app.hue, app.panel.is_open()), (hue, true), "{at:?}");
        }
        pointer.button(&mut app, false, (green, y));
        pointer.move_to(&mut app, (l.hue.x, y));
        assert_eq!(app.hue, 120, "the release ends the drag");
        pointer.button(&mut app, true, centre(l.sv));
        pointer.move_to(&mut app, (l.sv.right() + 500, l.sv.y - 500));
        pointer.button(&mut app, false, (l.sv.right() + 500, l.sv.y - 500));
        assert_eq!((app.color(), app.panel.is_open()), (node::hsv_to_rgb(120, 254, 254), true), "the square's corner");
    }

    /// An image larger than the window has its scroll bars in the frame that first shows it, and
    /// "Saved" stops showing at the next edit.
    /// An app with the fonts of this checkout and the Text tool chosen.
    fn writing_app() -> (App, Pointer) {
        let mut app = canvas_area_app(1);
        app.faces = Faces::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fonts"));
        let mut pointer = Pointer::new();
        pointer.key(&mut app, 20, "t", Modifiers::default());
        assert_eq!((app.tool, app.faces.list().len()), (TEXT, app.layout.fonts.len()));
        (app, pointer)
    }
    #[test]
    fn a_text_shows_as_it_will_be_drawn_and_one_undo_takes_it_back() {
        let (mut app, mut pointer) = writing_app();
        let l = app.layout;
        let at = |x: i32, y: i32| (l.canvas_x + x, l.canvas_y + y);
        let blank = app.canvas().digest();
        pointer.click(&mut app, at(40, 60));
        // The letters are tools' keys too, and 2 is a size's.
        for (key, text) in [(48, "b"), (18, "e"), (3, "2"), (28, "\r"), (38, "l"), (38, "l")] { pointer.key(&mut app, key, text, Modifiers::default()); }
        assert_eq!((app.tool, app.widths[TEXT], app.text.as_ref().unwrap().text().as_str()), (TEXT, 1, "be2\nll"));
        // Up from the end of the second line, and a letter there.
        pointer.key(&mut app, 103, "", Modifiers::default());
        pointer.key(&mut app, 45, "x", Modifiers::default());
        let written = app.text.as_ref().unwrap().text();
        assert!(written.ends_with("\nll") && written.find('x').is_some_and(|i| i < 4), "{written:?}");
        pointer.key(&mut app, 44, "z", Modifiers { logo: true, ..Modifiers::default() });
        assert_eq!(app.text.as_ref().unwrap().text(), "be2\nll");
        // Every font and size, and lava: still a picture of its own beside the drawing.
        pointer.click(&mut app, centre(l.letters_well));
        for i in 0..l.fonts.len() {
            let before = app.picture().digest();
            pointer.click(&mut app, centre(l.fonts[i]));
            assert!(app.font == i && (i == 0 || app.picture().digest() != before), "font {i}");
        }
        pointer.click(&mut app, centre(l.letters[5]));
        app.choose(Choice::Texture(9));
        assert_eq!((app.letters, app.canvas().digest()), (5, blank));
        // It goes with the pointer, and stays on the image when its edge does not.
        pointer.click(&mut app, at(400, 400));
        let from = app.text.as_ref().unwrap().frame();
        pointer.button(&mut app, true, at(60, 70));
        pointer.move_to(&mut app, at(90, 75));
        pointer.button(&mut app, false, at(90, 75));
        let to = app.text.as_ref().unwrap().frame();
        assert_eq!((to.x - from.x, to.y - from.y), (30, 5));
        let shown = app.picture().clone();
        assert!(shown.materials().is_some() && app.canvas().digest() == blank);
        // A click beside it places it, and starts no other one.
        let far = at(app.width as i32 - 5, app.height as i32 - 5);
        pointer.click(&mut app, far);
        assert!(app.text.is_none() && app.canvas().same(&shown));
        pointer.key(&mut app, 44, "z", Modifiers { logo: true, ..Modifiers::default() });
        assert_eq!((app.canvas().digest(), app.undo_depth()), (blank, 0));
        // Escape gives one up; another tool places it, and has the keyboard again.
        pointer.click(&mut app, at(40, 60));
        pointer.key(&mut app, 48, "b", Modifiers::default());
        pointer.key(&mut app, 1, "\x1b", Modifiers::default());
        assert!(app.text.is_none() && app.canvas().digest() == blank);
        pointer.click(&mut app, at(40, 60));
        pointer.key(&mut app, 48, "b", Modifiers::default());
        pointer.click(&mut app, centre(l.tools[0]));
        assert!(app.text.is_none() && app.canvas().digest() != blank);
        pointer.key(&mut app, 48, "b", Modifiers::default());
        assert_eq!(app.tool, 1);
    }
    /// Carry what `from` has to say to `to`, whose connection `from` is.
    pub(super) fn carry(from: &mut collab::Core, conn: u32, to: &mut collab::Core, back: u32) {
        use libcollab::queue::{SendError, Transport};
        struct Wire<'a>(&'a mut collab::Core, u32);
        impl Transport for Wire<'_> {
            type Error = ();
            fn send(&mut self, _: u32, bytes: &[u8]) -> Result<usize, SendError<()>> { self.0.receive(self.1, bytes); Ok(bytes.len()) }
        }
        while from.pending(conn) { from.flush(conn, &mut Wire(to, back)); }
    }
    /// In somebody else's session a text is the host's to put in its place. What is saved before the
    /// host's answer has it, and so has the drawing of a session that ends before one.
    #[test]
    fn a_text_that_the_host_has_not_answered_is_saved_and_outlives_the_session() {
        let dir = std::env::temp_dir().join(format!("guskit-unanswered-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (mut app, mut pointer) = writing_app();
        let (w, h, l) = (app.width, app.height, app.layout);
        let at = |x: i32, y: i32| (l.canvas_x + x, l.canvas_y + y);
        let mut host = collab::Core::host("Father", Drawing::new(w, h));
        host.connect(7);
        app.session = Some(collab::session_fixture(collab::Core::join("Child")));
        let sync = |app: &mut App, host: &mut collab::Core| for _ in 0..3 {
            let core = &mut app.session.as_mut().unwrap().core;
            carry(core, 1, host, 7);
            carry(host, 7, core, 1);
        };
        sync(&mut app, &mut host);
        assert!(!app.dirty());
        let write = |app: &mut App, pointer: &mut Pointer, y: i32| {
            pointer.click(app, at(40, y));
            for (key, text) in [(35, "h"), (23, "i")] { pointer.key(app, key, text, Modifiers::default()); }
            app.picture().digest()
        };
        let saved = |app: &mut App, name: &str| {
            app.start_file_io();
            while app.file_busy() { app.settle(); std::thread::yield_now(); }
            let Ok(file_io::Completion::Opened { image, .. }) = file_io::Request::Open(dir.join(name)).run() else { panic!("{name}: {}", app.status()) };
            image.digest()
        };
        let first = write(&mut app, &mut pointer, 60);
        app.file = Some(dir.join("a.png"));
        pointer.key(&mut app, 31, "s", Modifiers { logo: true, ..Modifiers::default() });
        assert_eq!((saved(&mut app, "a.png"), app.dirty()), (first, false));
        sync(&mut app, &mut host);
        assert_eq!((app.canvas().digest(), host.model.canvas.digest(), app.dirty()), (first, first, false));

        // A close asks about one, and the end of the session leaves it in the drawing.
        let second = write(&mut app, &mut pointer, 160);
        app.request_quit();
        assert!(!app.quit && app.confirm.is_some());
        app.step(unsaved::Step::Dismiss);
        app.session.as_mut().unwrap().core.closed(1, "disconnected");
        assert_eq!(app.canvas().digest(), second);
        // So does one that was being written when the session ended.
        pointer.click(&mut app, at(40, 260));
        assert!(app.text.is_none(), "nobody writes on an ended session's drawing");
        app.text = Text::new((40, 260), (w, h), &app.faces, 0, 3);
        pointer.key(&mut app, 35, "h", Modifiers::default());
        let third = app.picture().digest();
        pointer.key(&mut app, 31, "s", Modifiers { logo: true, ..Modifiers::default() });
        assert_eq!((saved(&mut app, "a.png"), third != second), (third, true));
        std::fs::remove_dir_all(dir).unwrap();
    }
    /// What cannot be drawn stays where it can be made smaller, and nothing goes on without it.
    #[test]
    fn a_text_that_is_too_much_stops_what_would_leave_it_behind() {
        let (mut app, _) = writing_app();
        (app.width, app.height) = (3000, 2400);
        let image = Drawing::new(app.width, app.height);
        (app.clean, app.history) = (image.state(), History::new(image));
        (app.font, app.letters) = (6, 7);
        let mut text = Text::new((0, 0), (app.width, app.height), &app.faces, app.font, app.letters).unwrap();
        text.type_in(&"MW@g&".repeat(100), &app.faces);
        assert!(text.ops(app.paint(), text::SENT).is_err());
        app.text = Some(text);
        for action in [SAVE, QUIT, NEW, SAVE_AS] {
            app.message.clear();
            app.action(action);
            assert!(app.text.is_some() && !app.quit && !app.file_busy() && app.picker.is_none() && app.status().contains("too much text"), "{action}: {}", app.status());
        }
        app.request_quit();
        app.choose(Choice::Tool(1));
        assert!(app.text.is_some() && !app.quit && app.tool == TEXT);
    }
    /// One that is too much to send stays with the old drawing too when somebody else begins a new one, and
    /// no later choice paints it there.
    #[test]
    fn another_s_new_keeps_a_text_that_is_too_much_with_the_old_drawing() {
        let dir = std::env::temp_dir().join(format!("guskit-much-text-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (mut app, _) = writing_app();
        (app.width, app.height) = (3000, 2400);
        let image = Drawing::new(app.width, app.height);
        (app.clean, app.history) = (image.state(), History::new(image));
        app.keeper = Keeper::new(dir.clone());
        let mut host = joined(&mut app);
        (app.font, app.letters) = (6, 7);
        let mut text = Text::new((0, 0), (app.width, app.height), &app.faces, app.font, app.letters).unwrap();
        text.type_in(&"MW@g&".repeat(100), &app.faces);
        assert!(text.ops(app.paint(), text::SENT).is_err());
        let mut old = app.canvas().clone();
        for op in text.ops(app.paint(), usize::MAX).unwrap() { old.act_alone(&op); }
        app.text = Some(text);
        host.submit(DrawOp::Clear);
        exchange(&mut app, &mut host);
        app.keep_session();
        // A smaller size would let it through.
        app.choose(Choice::Letters(0));
        app.choose(Choice::Tool(1));
        exchange(&mut app, &mut host);
        assert!(app.text.is_none() && app.canvas().is_blank() && host.model.canvas.is_blank());
        app.keeper.finish().unwrap();
        let kept: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(kept.len(), 1);
        // An image of this size is too large for Open.
        let image = libimg::png::decode(&std::fs::read(&kept[0]).unwrap()).unwrap();
        assert!(image.pixels.chunks_exact(4).map(|p| [p[2], p[1], p[0]]).eq(old.pixels().chunks_exact(3).map(|p| [p[0], p[1], p[2]])));
        std::fs::remove_dir_all(dir).unwrap();
    }
    /// An app with the Polygon tool in a red pen five pixels wide, and three corners clicked, the pointer
    /// at a fourth place.
    fn polygon_app() -> (App, Pointer, impl Fn(i32, i32) -> (i32, i32)) {
        let (mut app, mut pointer) = (canvas_area_app(1), Pointer::new());
        let l = app.layout;
        let at = move |x: i32, y: i32| (l.canvas_x + x, l.canvas_y + y);
        pointer.key(&mut app, 34, "g", Modifiers::default());
        (app.widths[POLYGON], app.selected_color) = (5, Some([200, 30, 60]));
        for (x, y) in [(50, 50), (150, 60), (120, 140)] { pointer.move_to(&mut app, at(x, y)); pointer.click(&mut app, at(x, y)); }
        pointer.move_to(&mut app, at(60, 120));
        (app, pointer, at)
    }
    fn polygon(app: &App, corners: &[Point]) -> Canvas {
        let mut image = Canvas::new(app.width, app.height);
        image.shape(&canvas::shape::Shape::new(POLYGON, Style::Outline, 5, corners), app.paint());
        image
    }
    #[test]
    fn a_polygon_grows_by_clicks_and_closes_by_its_first_corner_a_double_click_or_return() {
        const THREE: [Point; 3] = [(50, 50), (150, 60), (120, 140)];
        const FOUR: [Point; 4] = [(50, 50), (150, 60), (120, 140), (60, 120)];
        for way in 0..4 {
            let (mut app, mut pointer, at) = polygon_app();
            let open = app.polygon.as_ref().unwrap();
            assert_eq!((open.corners(), open.points(), open.closes(), app.undo_depth()), (&THREE[..], &FOUR[..], false, 0));
            match way {
                0 => {
                    pointer.move_to(&mut app, at(55, 53));
                    assert!(app.polygon.as_ref().unwrap().closes());
                    pointer.click(&mut app, at(55, 53));
                }
                1 => for _ in 0..2 { pointer.click(&mut app, at(60, 120)); },
                2 => pointer.key(&mut app, 28, "", Modifiers::default()),
                // Taken back one by one, by Backspace or Undo, it is gone, and so is its hint.
                _ => {
                    for (left, key, text, ctrl) in [(2, 44, "z", true), (1, 14, "", false)] {
                        pointer.key(&mut app, key, text, Modifiers { ctrl, ..Modifiers::default() });
                        assert_eq!(app.polygon.as_ref().unwrap().corners(), &THREE[..left]);
                    }
                    pointer.key(&mut app, 14, "", Modifiers::default());
                }
            }
            let shown = match way { 0 | 2 => polygon(&app, &THREE), 1 => polygon(&app, &FOUR), _ => Canvas::new(app.width, app.height) };
            assert!(app.polygon.is_none() && app.canvas().same(&shown) && app.message.is_empty(), "way {way}");
            assert_eq!(app.undo_depth(), usize::from(way < 3), "way {way}");
        }
    }
    /// A window with those on its drawing and the arrow chosen, and where the window shows a pixel of the image.
    fn select_app(ops: Vec<DrawOp>) -> (App, Pointer, impl Fn(i32, i32) -> (i32, i32)) {
        let (mut app, mut pointer) = (canvas_area_app(1), Pointer::new());
        for op in ops { app.put(vec![op]); }
        let l = app.layout;
        pointer.key(&mut app, 47, "v", Modifiers::default());
        assert_eq!(app.tool, SELECT);
        (app, pointer, move |x: i32, y: i32| (l.canvas_x + x, l.canvas_y + y))
    }
    fn drag(app: &mut App, pointer: &mut Pointer, from: (i32, i32), to: (i32, i32)) {
        pointer.move_to(app, from);
        pointer.button(app, true, from);
        for i in 1..=4 { pointer.move_to(app, (from.0 + (to.0 - from.0) * i / 4, from.1 + (to.1 - from.1) * i / 4)); }
        pointer.button(app, false, to);
    }
    fn figure(tool: usize, width: i32, style: Style, color: [u8; 3], points: &[Point]) -> DrawOp { collab::stroke(tool, width, style, canvas::textures::Paint { texture: 0, color }, points).remove(0) }
    fn chosen_place(app: &App) -> [i32; 4] { let a = app.shown(app.selected().unwrap()).unwrap().place(); [a.x, a.y, a.w, a.h] }
    #[test]
    fn a_shape_is_moved_and_resized_by_every_part_of_it_and_each_drag_is_one_undo() {
        let red = figure(3, 5, Style::Filled, [220, 20, 20], &[(100, 100), (199, 179)]);
        let line = figure(2, 5, Style::Outline, [20, 20, 220], &[(150, 60), (150, 240)]);
        let (mut app, mut pointer, at) = select_app(vec![red, line]);
        let (depth, before) = (app.undo_depth(), app.canvas().canvas().clone());
        // The outline, by the side or the corner that is nearest, before anything is selected; then handles, whose
        // opposite sides stay; and the inside, which moves it.
        for (from, to, place) in [
            ((199, 140), (219, 150), [100, 100, 120, 80]), ((100, 100), (90, 85), [90, 85, 110, 95]), ((120, 140), (140, 170), [120, 130, 100, 80]),
        ] {
            let (from, to) = (at(from.0, from.1), at(to.0, to.1));
            drag(&mut app, &mut pointer, from, to);
            assert_eq!((chosen_place(&app), app.undo_depth()), (place, depth + 1));
            assert!(app.select.hold.is_none() && app.select.lift.is_none());
            // The line stays over it, and what it lay on shows again.
            let i = (150 + 140 * app.width) * 3;
            assert_eq!(app.canvas().pixels()[i..i + 3], [20, 20, 220]);
            app.action(UNDO);
            assert!(app.canvas().same(&before) && chosen_place(&app) == [100, 100, 100, 80]);
        }
        // It still moves by a place where the line lies over it, and a press there that moves nothing takes the line.
        drag(&mut app, &mut pointer, at(150, 140), at(160, 140));
        assert_eq!(chosen_place(&app), [110, 100, 100, 80]);
        app.action(UNDO);
        pointer.click(&mut app, at(150, 140));
        assert_eq!((chosen_place(&app), app.undo_depth()), ([150, 60, 1, 181], depth));
        pointer.click(&mut app, at(120, 140));
        // Its box has a handle at each corner and side.
        let handles = |app: &App| { let (thing, f) = app.in_frame().unwrap(); select::handles(thing, f) };
        assert_eq!(handles(&app).len(), 8);
        for ((x, y), grip) in handles(&app) {
            let select::Grip::Pull(gx, gy) = grip else { panic!() };
            drag(&mut app, &mut pointer, at(x, y), at(x + 30 * gx + 7, y + 20 * gy + 9));
            let [_, _, w, h] = chosen_place(&app);
            assert_eq!((w, h), (100 + if gx == 0 { 0 } else { 30 + 7 * gx }, 80 + if gy == 0 { 0 } else { 20 + 9 * gy }), "{grip:?}");
            app.action(UNDO);
            // With Shift it keeps its proportions.
            pointer.send(&mut app, Event::KeyPress { ascii: 0, keycode: 42, modifiers: Modifiers { shift: true, ..Modifiers::default() }, text: String::new(), repeat: false });
            drag(&mut app, &mut pointer, at(x, y), at(x + 50 * gx, y + 40 * gy));
            assert_eq!(chosen_place(&app)[2..], [150, 120], "{grip:?}");
            pointer.send(&mut app, Event::KeyRelease { keycode: 42, modifiers: Modifiers::default() });
            app.action(UNDO);
        }
        // Escape in the middle of a drag puts it back, and the rest of the drag does nothing.
        pointer.button(&mut app, true, at(120, 140));
        pointer.move_to(&mut app, at(160, 160));
        assert!(app.select.lift.is_some() && !app.picture().same(&before));
        pointer.key(&mut app, 1, "", Modifiers::default());
        assert!(app.picture().same(&before) && app.selected().is_some());
        pointer.move_to(&mut app, at(170, 170));
        pointer.button(&mut app, false, at(170, 170));
        assert!(app.canvas().same(&before) && app.undo_depth() == depth);
        // An arrow key goes on until its release, in one step of undo, and Shift makes it a longer one.
        for _ in 0..5 { pointer.key(&mut app, 106, "", Modifiers::default()); }
        assert_eq!((chosen_place(&app), app.undo_depth()), ([105, 100, 100, 80], depth));
        pointer.send(&mut app, Event::KeyRelease { keycode: 106, modifiers: Modifiers::default() });
        assert_eq!((chosen_place(&app), app.undo_depth()), ([105, 100, 100, 80], depth + 1));
        app.action(UNDO);
        // A press on nothing lets go of it, and Delete takes the next one off.
        pointer.click(&mut app, at(400, 300));
        assert!(app.selected().is_none() && app.canvas().same(&before));
        pointer.click(&mut app, at(150, 80));
        assert_eq!(chosen_place(&app), [150, 60, 1, 181]);
        pointer.key(&mut app, 111, "", Modifiers::default());
        assert!(app.selected().is_none() && !app.canvas().same(&before));
        app.action(UNDO);
        assert!(app.canvas().same(&before));
        // Another tool lets go of it too, and paints.
        pointer.click(&mut app, at(120, 140));
        pointer.key(&mut app, 25, "p", Modifiers::default());
        assert!(app.selected().is_none() && app.marks_bounds().is_none());
    }
    /// The window has nothing unsaved, as after a save.
    fn as_saved(app: &mut App) { app.clean = app.whole().state(); }
    /// A shape that went behind a larger one is on the drawing, though no pixel shows it: without it, there is something
    /// to save, and the file that is saved then does not have it.
    #[test]
    fn a_hidden_shape_that_is_removed_is_something_to_save() {
        let dir = std::env::temp_dir().join(format!("guskit-hidden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (blue, red) = (figure(3, 5, Style::Filled, [20, 20, 220], &[(300, 100), (339, 139)]), figure(3, 5, Style::Filled, [220, 20, 20], &[(100, 100), (199, 179)]));
        let (mut app, mut pointer, at) = select_app(vec![blue, red]);
        app.keeper = Keeper::new(dir.join(versions::FOLDER));
        app.file = Some(dir.join("cat.png"));
        let save = |app: &mut App| { app.action(SAVE); app.start_file_io(); while app.file_busy() { app.settle(); std::thread::yield_now(); } };
        drag(&mut app, &mut pointer, at(320, 120), at(150, 140));
        assert_eq!(chosen_place(&app), [130, 120, 40, 40]);
        save(&mut app);
        assert!(!app.dirty() && app.asking.is_none(), "{}", app.status());
        let (shown, first) = (app.canvas().canvas().clone(), std::fs::read(dir.join("cat.png")).unwrap());
        pointer.key(&mut app, 111, "", Modifiers::default());
        assert!(app.canvas().same(&shown) && app.dirty() && app.selected().is_none());
        app.keep();
        app.keeper.finish().unwrap();
        assert_eq!(std::fs::read_dir(dir.join(versions::FOLDER)).unwrap().count(), 1, "a copy is kept");
        save(&mut app);
        assert!(!app.dirty() && app.asking.is_none() && std::fs::read(dir.join("cat.png")).unwrap() != first);
        // Opened again, there is nothing behind the larger one.
        app.open_file(dir.join("cat.png"));
        app.start_file_io();
        while app.file_busy() { app.settle(); std::thread::yield_now(); }
        app.choose(Choice::Tool(SELECT));
        drag(&mut app, &mut pointer, at(150, 140), at(450, 140));
        assert_eq!(app.canvas().color(150, 140), [255; 3]);
        // A file with another picture's things asks, though it looks the same.
        std::fs::write(dir.join("dog.png"), &first).unwrap();
        app.action(UNDO);
        app.save_named(dir.join("dog.png"), Over::Ask);
        app.start_file_io();
        while app.file_busy() { app.settle(); std::thread::yield_now(); }
        assert!(app.asking.is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }
    /// A shape in the color of what it lies on is a shape of its own, as in a session: it is taken, and Undo takes back
    /// that one alone.
    #[test]
    fn a_shape_in_the_color_under_it_can_be_taken_and_undone_by_itself() {
        let red = |points: &[Point]| figure(3, 5, Style::Filled, [220, 20, 20], points);
        let (mut app, mut pointer, at) = select_app(vec![red(&[(100, 100), (299, 279)]), red(&[(150, 150), (199, 189)])]);
        assert_eq!(app.undo_depth(), 2);
        pointer.click(&mut app, at(170, 170));
        assert_eq!(chosen_place(&app), [150, 150, 50, 40]);
        app.action(UNDO);
        assert_eq!((app.undo_depth(), app.canvas().color(170, 170)), (1, [220, 20, 20]));
        // An eraser on bare paper still does nothing.
        app.put(collab::stroke(6, 5, Style::Outline, canvas::textures::Paint { texture: 0, color: [0; 3] }, &[(400, 300), (420, 300)]));
        assert_eq!(app.undo_depth(), 1);
    }
    /// A thing that is carried off the picture leaves as much of itself there as a hand finds again: a line from corner
    /// to corner has a box with two bare corners.
    #[test]
    fn a_thin_line_cannot_be_carried_out_of_reach() {
        for (line, (x, y)) in [([(200, 300), (300, 200)], (-1, -1)), ([(200, 300), (300, 200)], (1, 1)), ([(200, 200), (300, 300)], (1, -1)), ([(200, 200), (300, 300)], (-1, 1))] {
            let (mut app, mut pointer, at) = select_app(vec![figure(2, 1, Style::Outline, [220, 20, 20], &line)]);
            let (w, h) = (app.width as i32, app.height as i32);
            let shows = |app: &App| (0..w * h).map(|i| (i % w, i / w)).find(|&(x, y)| app.canvas().color(x as usize, y as usize) != [255; 3]);
            let from = at(250, 250);
            drag(&mut app, &mut pointer, from, (from.0 + x * 5000, from.1 + y * 5000));
            for key in [106, 105, 103, 108] { for _ in 0..3 { pointer.key(&mut app, key, "", Modifiers { shift: true, ..Modifiers::default() }); } pointer.send(&mut app, Event::KeyRelease { keycode: key, modifiers: Modifiers::default() }); }
            app.deselect();
            let (px, py) = shows(&app).unwrap_or_else(|| panic!("gone to {x}, {y}"));
            pointer.click(&mut app, at(px, py));
            assert!(app.selected().is_some(), "taken again at {px}, {py}");
            // Nor does a pull at its end by itself, once the other end is off the picture.
            let ends = app.shown(app.selected().unwrap()).unwrap().points().unwrap();
            for (n, end) in ends.into_iter().enumerate() {
                let id = app.selected().unwrap();
                let thing = app.shown(id).unwrap().clone();
                app.select.press(id, select::Grip::Point(n), end, thing, None);
                for far in [5, 50, 5000] { app.select.go((end.0 + x * far, end.1 + y * far), false, app.canvas().picture()); }
                app.select.release();
                app.commit();
                assert!(shows(&app).is_some(), "an end is gone to {x}, {y}");
            }
        }
        // A small one goes all the way to the edge.
        let (mut app, mut pointer, at) = select_app(vec![figure(3, 1, Style::Outline, [220, 20, 20], &[(200, 200), (209, 209)])]);
        pointer.click(&mut app, at(200, 200));
        drag(&mut app, &mut pointer, at(205, 205), at(-300, -300));
        assert_eq!(chosen_place(&app), [0, 0, 10, 10]);
    }
    /// The step of a held arrow key ends with that key, and not with Shift.
    #[test]
    fn shift_let_go_before_the_arrow_key_leaves_one_step_of_undo() {
        let (mut app, mut pointer, at) = select_app(vec![figure(3, 5, Style::Filled, [220, 20, 20], &[(100, 100), (199, 179)])]);
        pointer.click(&mut app, at(150, 140));
        let (depth, shift, plain) = (app.undo_depth(), Modifiers { shift: true, ..Modifiers::default() }, Modifiers::default());
        pointer.key(&mut app, 42, "", shift);
        for _ in 0..2 { pointer.key(&mut app, 106, "", shift); }
        pointer.send(&mut app, Event::KeyRelease { keycode: 42, modifiers: plain });
        assert_eq!((chosen_place(&app), app.undo_depth()), ([120, 100, 100, 80], depth));
        pointer.key(&mut app, 106, "", plain);
        pointer.send(&mut app, Event::KeyRelease { keycode: 106, modifiers: plain });
        assert_eq!((chosen_place(&app), app.undo_depth()), ([121, 100, 100, 80], depth + 1));
        app.action(UNDO);
        assert_eq!(chosen_place(&app), [100, 100, 100, 80]);
    }
    /// Every template on every size of canvas is the same drawing after a save, for a guest, and after an Undo.
    #[test]
    fn every_template_comes_back_from_a_file_and_takes_an_undo_in_a_session() {
        let faces = Faces::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fonts"));
        for size in [(300, 200), (1000, 600), (1148, 654), (2400, 1600)] { for template in &templates::TEMPLATES {
            let drawing = sheet::picture(template, size, &faces);
            let png = file_io::encode("cat.png", &drawing).unwrap();
            // The night is all paper, which the picture has. The others have things.
            assert_eq!(png.windows(4).any(|name| name == b"gkOB"), template.name != "Saturn Night");
            let same = Drawing::from_bytes(size.0, size.1, &drawing.to_bytes(None), None).unwrap_or_else(|| panic!("{} at {size:?}", template.name));
            assert!(same.same(&drawing), "{} at {size:?}", template.name);
            let mut host = collab::Core::host("Father", drawing.clone());
            host.submit_stroke(pen(&[(5, 5), (9, 9)], [1, 2, 3]));
            host.submit(DrawOp::Undo);
            assert!(host.model.canvas.same(&drawing));
        } }
    }
    #[test]
    fn a_point_of_a_polygon_moves_alone_and_an_empty_shape_is_taken_by_its_edge_or_from_inside() {
        let corners = [(100, 100), (200, 110), (170, 220)];
        let (mut app, mut pointer, at) = select_app(vec![figure(9, 5, Style::Outline, [220, 20, 20], &corners), figure(1, 7, Style::Outline, [0, 90, 0], &[(150, 140), (160, 145)])]);
        // The stroke inside it is what shows there; beside it is the polygon's inside.
        pointer.click(&mut app, at(155, 143));
        assert_eq!(app.shown(app.selected().unwrap()).unwrap().tool(), 1);
        pointer.click(&mut app, at(160, 190));
        assert_eq!(app.shown(app.selected().unwrap()).unwrap().points().unwrap(), corners);
        drag(&mut app, &mut pointer, at(200, 110), at(240, 90));
        assert_eq!(app.shown(app.selected().unwrap()).unwrap().points().unwrap(), [(100, 100), (240, 90), (170, 220)]);
        // It becomes the very polygon that somebody would have drawn there.
        let (other, ..) = select_app(vec![figure(9, 5, Style::Outline, [220, 20, 20], &[(100, 100), (240, 90), (170, 220)]), figure(1, 7, Style::Outline, [0, 90, 0], &[(150, 140), (160, 145)])]);
        assert!(app.canvas().same(other.canvas()));
        // A small one still moves by its middle, between its marks.
        let sail = [(300, 100), (330, 160), (290, 160)];
        app.put(vec![figure(9, 4, Style::Both, [20, 20, 220], &sail)]);
        pointer.click(&mut app, at(302, 150));
        drag(&mut app, &mut pointer, at(302, 150), at(312, 180));
        assert_eq!(app.shown(app.selected().unwrap()).unwrap().points().unwrap(), sail.map(|(x, y)| (x + 10, y + 30)));
        app.action(UNDO);
        app.action(UNDO);
        pointer.click(&mut app, at(160, 190));
        // A press beside everything, inside its box, still holds it.
        drag(&mut app, &mut pointer, at(230, 200), at(240, 205));
        assert_eq!(app.shown(app.selected().unwrap()).unwrap().points().unwrap(), [(110, 105), (250, 95), (180, 225)]);
    }
    #[test]
    fn a_choice_in_the_palette_changes_the_selected_thing_and_the_own_color_comes_back() {
        let (mut app, mut pointer, at) = select_app(vec![figure(4, 5, Style::Both, [220, 20, 20], &[(150, 150), (190, 150)])]);
        (app.widths[0], app.selected_color) = (1, Some([1, 2, 3]));
        let look = |app: &App| app.shown(app.selected().unwrap()).unwrap().look();
        let l = app.layout;
        pointer.click(&mut app, at(150, 150));
        assert_eq!((app.color(), app.chosen().of, app.chosen().width, app.chosen().style), ([220, 20, 20], 4, 5, Style::Both));
        let depth = app.undo_depth();
        // A color with the outline in its shade, a texture, a size by its key, and a style are a step each.
        pointer.click(&mut app, centre(l.well));
        pointer.click(&mut app, centre(l.presets[8]));
        pointer.key(&mut app, 1, "", Modifiers::default());
        let blue = canvas::textures::Paint { texture: 0, color: node::preset(8) };
        assert_eq!((look(&app).inside, look(&app).line), (Some(blue.into()), Some(canvas::textures::Paint::plain(canvas::textures::edge(blue)).into())));
        pointer.click(&mut app, centre(l.texture_well));
        pointer.click(&mut app, centre(l.textures[3]));
        assert_eq!(look(&app).inside.unwrap().texture, 3);
        pointer.key(&mut app, 4, "3", Modifiers::default());
        assert_eq!(i32::from(look(&app).width), layout::LINES[2]);
        pointer.click(&mut app, centre(l.styles[1]));
        assert_eq!((look(&app).line, app.undo_depth()), (None, depth + 4));
        // The slider changes it all the time, in one step.
        pointer.click(&mut app, centre(l.styles[2]));
        let (from, to) = (centre(l.slider), (l.slider.right() - 4, l.slider.y + l.slider.h / 2));
        drag(&mut app, &mut pointer, from, to);
        assert!(i32::from(look(&app).width) > 40 && app.undo_depth() == depth + 6, "{} {}", look(&app).width, app.undo_depth());
        // What was chosen for it stays chosen, and without a choice the own color comes back.
        pointer.click(&mut app, at(500, 300));
        assert_eq!((app.color(), app.texture), (node::preset(8), 3));
        app.selected_color = Some([1, 2, 3]);
        pointer.click(&mut app, at(150, 150));
        assert_ne!(app.color(), [1, 2, 3]);
        pointer.click(&mut app, at(500, 300));
        assert_eq!(app.color(), [1, 2, 3]);
        assert_eq!(app.widths, FIRST_WIDTHS, "the tools keep their own sizes");
    }
    /// In a session what is in hand shows on the other side while the hand moves, and the two never show another
    /// picture once it lets go; the thing does not jump back while the host has not answered.
    #[test]
    fn a_drag_in_a_session_shows_on_the_other_side_as_it_goes() {
        let (mut app, mut pointer, at) = select_app(Vec::new());
        let mut host = joined(&mut app);
        host.submit_stroke(vec![figure(3, 5, Style::Filled, [220, 20, 20], &[(100, 100), (199, 179)])]);
        exchange(&mut app, &mut host);
        app.bring_up();
        pointer.button(&mut app, true, at(150, 140));
        pointer.move_to(&mut app, at(190, 150));
        app.tell(Instant::now(), at(190, 150), false);
        let held = app.session.as_ref().unwrap().core.model.id.unwrap();
        exchange(&mut app, &mut host);
        let (id, change) = host.model.pointers[&held].held.clone().unwrap();
        let hands = vec![(id, host.model.canvas.thing(id).unwrap().changed(&change).unwrap())];
        assert!(host.model.canvas.lift(None, hands).0.unwrap().picture().same(app.picture()));
        let shown = app.picture().clone();
        pointer.button(&mut app, false, at(190, 150));
        assert!(app.picture().same(&shown) && !app.canvas().same(&shown), "the host has not answered yet");
        exchange(&mut app, &mut host);
        app.bring_up();
        assert!(app.select.hold.is_none() && app.select.lift.is_none() && app.canvas().same(&shown) && host.model.canvas.same(&shown));
        // The other one takes it away in the middle of a drag: nothing is left of it, on either side.
        pointer.button(&mut app, true, at(190, 150));
        pointer.move_to(&mut app, at(250, 150));
        host.submit(DrawOp::Change { thing: id, change: Change::Remove });
        exchange(&mut app, &mut host);
        app.bring_up();
        pointer.move_to(&mut app, at(260, 150));
        pointer.button(&mut app, false, at(260, 150));
        exchange(&mut app, &mut host);
        app.bring_up();
        assert!(app.selected().is_none() && app.picture().is_blank() && host.model.canvas.is_blank());
    }
    #[test]
    fn an_unfinished_polygon_is_placed_by_what_would_lose_it_and_stays_open_through_the_rest() {
        let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
        let corners = [(50, 50), (150, 60), (120, 140)];
        for way in 0..5 {
            let (mut app, mut pointer, at) = polygon_app();
            // A color, a width, a style, and a pointer that leaves the window keep it as it is.
            for choice in [Choice::Swatch(6), Choice::Size(0), Choice::Style(Style::Outline)] { app.choose(choice); }
            let (x, y) = at(-300, 0);
            pointer.send(&mut app, Event::PointerLeave { x, y });
            assert_eq!(app.polygon.as_ref().map(Polygon::corners), Some(&corners[..]));
            match way {
                0 => pointer.key(&mut app, 48, "b", Modifiers::default()),
                1 => pointer.key(&mut app, 31, "s", ctrl),
                2 => { pointer.send(&mut app, Event::CloseRequested); }
                3 => app.action(HOST_SESSION),
                // A side that is dragged when the tool changes is one of its sides.
                _ => {
                    pointer.button(&mut app, true, at(60, 120));
                    pointer.move_to(&mut app, at(20, 100));
                    pointer.key(&mut app, 25, "p", Modifiers::default());
                }
            }
            let shown = if way < 4 { polygon(&app, &corners) } else { polygon(&app, &[&corners[..], &[(60, 120), (20, 100)]].concat()) };
            assert!(app.polygon.is_none() && app.canvas().same(&shown) && app.undo_depth() == 1, "way {way}");
            assert_eq!((app.confirm.is_some(), app.session_dialog.is_some(), app.quit), (way == 2, way == 3, false), "way {way}");
        }
        // One corner alone is no polygon, and a stroke whose button is down is saved with the rest.
        let (mut app, mut pointer, at) = polygon_app();
        pointer.key(&mut app, 1, "", Modifiers::default());
        assert!(app.polygon.is_none() && !app.dirty());
        pointer.key(&mut app, 25, "p", Modifiers::default());
        pointer.button(&mut app, true, at(10, 10));
        pointer.move_to(&mut app, at(40, 10));
        pointer.send(&mut app, Event::CloseRequested);
        assert!(app.confirm.is_some() && app.dirty() && app.undo_depth() == 1);
    }
    /// An app in somebody else's session, and the host's side of it.
    fn joined(app: &mut App) -> collab::Core {
        let mut host = collab::Core::host("Father", Drawing::new(app.width, app.height));
        host.connect(7);
        app.session = Some(collab::session_fixture(collab::Core::join("Child")));
        exchange(app, &mut host);
        host
    }
    fn exchange(app: &mut App, host: &mut collab::Core) {
        for _ in 0..3 {
            let core = &mut app.session.as_mut().unwrap().core;
            carry(core, 1, host, 7);
            carry(host, 7, core, 1);
        }
    }
    /// Command Shift N, and a click on that template's card.
    fn open_template(app: &mut App, pointer: &mut Pointer, i: usize) {
        pointer.key(app, 49, "n", Modifiers { logo: true, shift: true, ..Modifiers::default() });
        let card = app.sheet_nodes().into_iter().find(|n| n.key == format!("template-{i}")).unwrap();
        let [x, y, w, h] = card.bounds.map(|v| v as i32);
        pointer.click(app, (x + w / 2, y + h / 2));
        assert!(app.sheet.is_none());
    }
    #[test]
    fn every_template_draws_at_any_size_and_fits_a_session_and_none_of_its_outlines_leaks() {
        let (app, _) = writing_app();
        let white = |c: &Canvas, x: usize, y: usize| { let i = (y * c.dimensions().0 + x) * 3; c.pixels()[i..i + 3] == [255; 3] };
        for size in [(800, 424), (584, 520), (1400, 860)] {
            for template in &templates::TEMPLATES {
                let ops = template.ops(size, &app.faces);
                assert!(letters::sent(&ops) < text::SENT && !ops.is_empty(), "{} at {size:?}: {} bytes", template.name, letters::sent(&ops));
                if template.name != "Color Me In" { continue; }
                // The sun, the dinosaur, a cloud, and the butterfly's wing: each keeps its color to itself.
                for (x, y) in [(120, 82), (445, 392), (382, 72), (650, 142)] {
                    let mut page = sheet::picture(template, size, &app.faces).canvas().clone();
                    let bare = |c: &Canvas| c.pixels().chunks_exact(3).filter(|&p| p == [255; 3]).count();
                    let (at, before) = ((x * size.0 as i32 / 1000, y * size.1 as i32 / 600), bare(&page));
                    page.fill(at, [200, 30, 30]);
                    let filled = before - bare(&page);
                    assert!((50..size.0 * size.1 / 6).contains(&filled) && white(&page, size.0 / 2, 4), "{x}, {y} at {size:?}: {filled}");
                }
            }
        }
    }
    /// A template opens as a new drawing with no name. What is drawn on it and saved is that drawing's alone:
    /// the template opens again as it was.
    #[test]
    fn a_template_opens_the_same_again_after_it_was_drawn_on_and_saved() {
        let dir = std::env::temp_dir().join(format!("guskit-template-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (mut app, mut pointer) = writing_app();
        let l = app.layout;
        open_template(&mut app, &mut pointer, 1);
        let first = app.canvas().clone();
        assert!(!first.is_blank() && first.materials().is_some() && !app.dirty() && app.file.is_none());
        pointer.key(&mut app, 25, "p", Modifiers::default());
        let paint = |app: &mut App, pointer: &mut Pointer| for (pressed, x) in [(true, 20), (false, 60)] { pointer.button(app, pressed, (l.canvas_x + x, l.canvas_y + 20)); };
        paint(&mut app, &mut pointer);
        app.save_to(Some(dir.join("mine.png")), Over::Ask);
        app.start_file_io();
        while app.file_busy() { app.poll_file_io(); std::thread::yield_now(); }
        assert!(!app.dirty() && app.file.is_some() && !app.canvas().same(&first));
        open_template(&mut app, &mut pointer, 1);
        assert!(app.canvas().same(&first) && app.file.is_none() && app.confirm.is_none());
        // What was drawn since is asked about, as New asks.
        paint(&mut app, &mut pointer);
        let drawn = app.canvas().digest();
        open_template(&mut app, &mut pointer, 0);
        assert!(app.confirm.is_some() && app.canvas().digest() == drawn);
        app.answer(DialogEvent::Chose(libbui::widget::dialog::unsaved::DONT_SAVE));
        assert!(app.confirm.is_none() && app.canvas().digest() != drawn && !app.canvas().same(&first));
        std::fs::remove_dir_all(&dir).unwrap();
    }
    /// In a session everybody gets the template, whoever opens it, and one Undo takes all of it back. After
    /// the session it is a drawing like any other.
    #[test]
    fn a_template_opened_in_a_session_is_everybody_s() {
        let (mut app, mut pointer) = writing_app();
        let (l, size) = (app.layout, (app.width, app.height));
        let alone = |i: usize, faces: &Faces| sheet::picture(&templates::TEMPLATES[i], size, faces);
        // This user hosts.
        let mut host = collab::Core::host("Child", Drawing::new(size.0, size.1));
        host.connect(1);
        app.session = Some(collab::session_fixture(host));
        let mut guest = collab::Core::join("Father");
        for _ in 0..3 { carry(&mut guest, 1, &mut app.session.as_mut().unwrap().core, 1); carry(&mut app.session.as_mut().unwrap().core, 1, &mut guest, 1); }
        open_template(&mut app, &mut pointer, 2);
        assert!(app.live().is_some() && app.canvas().same(&alone(2, &app.faces)) && !app.dirty());
        carry(&mut app.session.as_mut().unwrap().core, 1, &mut guest, 1);
        assert!(guest.model.canvas.same(app.canvas()));
        app.action(UNDO);
        carry(&mut app.session.as_mut().unwrap().core, 1, &mut guest, 1);
        assert!(app.canvas().is_blank() && guest.model.canvas.is_blank());
        // This user is a guest.
        let mut host = joined(&mut app);
        app.clean = app.canvas().state();
        open_template(&mut app, &mut pointer, 7);
        exchange(&mut app, &mut host);
        assert!(host.model.canvas.same(&alone(7, &app.faces)));
        assert!(app.canvas().same(&host.model.canvas));
        assert!(!app.dirty());
        // The host is gone, and nobody can draw on what it left; on a template one can.
        app.session.as_mut().unwrap().core.closed(1, "disconnected");
        assert!(!app.takes_strokes());
        open_template(&mut app, &mut pointer, 0);
        assert!(app.takes_strokes() && app.canvas().same(&alone(0, &app.faces)));
        pointer.key(&mut app, 25, "p", Modifiers::default());
        for (pressed, x) in [(true, 20), (false, 60)] { pointer.button(&mut app, pressed, (l.canvas_x + x, l.canvas_y + 20)); }
        assert!(app.dirty());
    }
    /// An empty home folder, and an app that keeps its templates and versions there.
    fn shelf_app(name: &str) -> (PathBuf, App, Pointer) {
        let home = std::env::temp_dir().join(format!("guskit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let (mut app, mut pointer) = writing_app();
        app.pictures.own = shelf::Shelf::new(home.join(shelf::FOLDER));
        pointer.key(&mut app, 47, "v", Modifiers::default());
        (home, app, pointer)
    }
    /// Let the file worker finish, and the thread that reads the templates.
    fn let_work_end(app: &mut App) {
        loop {
            app.start_file_io();
            app.poll_file_io();
            app.take_templates();
            if !app.file_busy() && !app.pictures.own.working() { return; }
            std::thread::yield_now();
        }
    }
    fn sheet_node(app: &App, key: &str) -> breengel::tree::Node { app.sheet_nodes().into_iter().find(|n| n.key == key).unwrap_or_else(|| panic!("no {key}")) }
    fn press_node(app: &mut App, pointer: &mut Pointer, key: &str) {
        let [x, y, w, h] = sheet_node(app, key).bounds.map(|v| v as i32);
        pointer.click(app, (x + w / 2, y + h / 2));
    }
    fn open_sheet(app: &mut App) { app.action(FROM_TEMPLATE); let_work_end(app); }
    /// Everything in the field goes, and `name` comes.
    fn name_it(app: &mut App, pointer: &mut Pointer, name: &str) {
        pointer.key(app, 30, "a", Modifiers { ctrl: true, ..Modifiers::default() });
        pointer.key(app, 14, "", Modifiers::default());
        if !name.is_empty() { pointer.key(app, 48, name, Modifiers::default()); }
        pointer.key(app, 28, "\r", Modifiers::default());
    }
    fn picture_in(path: &Path) -> Drawing {
        let Ok(file_io::Completion::Opened { image, .. }) = file_io::Request::Open(path.into()).run() else { panic!("{}", path.display()) };
        image
    }
    /// A square of lava, and a line.
    fn lava_and_line() -> Vec<DrawOp> {
        let lava = canvas::textures::Paint { texture: 9, color: [232, 84, 20] };
        vec![collab::stroke(3, 5, Style::Filled, lava, &[(100, 100), (199, 179)]).remove(0), figure(2, 5, Style::Outline, [20, 20, 220], &[(300, 60), (300, 240)])]
    }
    /// A photo, which is far larger than a message, with shapes on it.
    fn photo() -> Drawing {
        let mut seed = 7u32;
        let noise: Vec<u8> = (0..300 * 200 * 3).map(|_| { seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223); (seed >> 24) as u8 }).collect();
        let mut page: Drawing = Canvas::from_pixels(300, 200, &noise).unwrap().into();
        for op in lava_and_line() { page.act_alone(&op); }
        page
    }
    /// A drawing becomes a template and stays as it is itself: its name, and whether it is saved. What starts from the
    /// template has the shapes as shapes, no name, and nothing to lose, and what is done to it stays its own.
    #[test]
    fn a_drawing_becomes_a_template_that_every_new_one_starts_from_the_same() {
        let (home, mut app, mut pointer) = shelf_app("own-template");
        for op in lava_and_line() { app.put(vec![op]); }
        let (drawn, clean) = (app.canvas().clone(), app.clean);
        app.action(SAVE_AS_TEMPLATE);
        name_it(&mut app, &mut pointer, " . ");
        assert_eq!(app.pictures.own.asking.as_ref().unwrap().0.error(), Some("Give it a name first."));
        // What no share takes in a name, and an ending that somebody typed.
        name_it(&mut app, &mut pointer, "Miez: 1/2 \u{1f431}.PNG");
        let_work_end(&mut app);
        assert_eq!((app.status(), app.status_kind()), (shelf::SAVED, StatusKind::Success));
        assert!(app.file.is_none() && app.known.is_none() && app.clean == clean && app.dirty() && app.canvas().same(&drawn));
        app.put(pen(&[(5, 5), (9, 9)], [1, 2, 3]));
        assert!(app.status().is_empty(), "what is drawn after that is in no template");
        app.action(UNDO);
        let path = home.join(shelf::FOLDER).join("Miez- 1-2 \u{1f431}.png");
        assert!(picture_in(&path).same(&drawn));

        open_sheet(&mut app);
        assert_eq!((sheet_node(&app, "own-0").name.as_str(), &sheet_node(&app, "own-0").value["drawn"]), ("Miez- 1-2 \u{1f431}", &serde_json::json!(true)));
        press_node(&mut app, &mut pointer, "own-0");
        // The drawing that is here has work to lose.
        app.answer(DialogEvent::Chose(libbui::widget::dialog::unsaved::DONT_SAVE));
        let_work_end(&mut app);
        assert!(app.canvas().same(&drawn) && app.canvas().materials().is_some() && app.file.is_none() && !app.dirty() && app.message.is_empty());
        let l = app.layout;
        let at = |x: i32, y: i32| (l.canvas_x + x, l.canvas_y + y);
        drag(&mut app, &mut pointer, at(150, 140), at(250, 160));
        assert_eq!(chosen_place(&app), [200, 120, 100, 80]);
        assert!(app.dirty() && picture_in(&path).same(&drawn));
        app.action(UNDO);
        assert!(app.canvas().same(&drawn));

        // The name is taken: Cancel leaves the template, and Replace puts the old one where replaced drawings go.
        app.put(vec![figure(3, 5, Style::Filled, [0, 90, 0], &[(400, 100), (450, 150)])]);
        let other = app.canvas().clone();
        for (answer, there, versions) in [(replace::CANCEL, &drawn, 0), (replace::REPLACE, &other, 1)] {
            app.action(SAVE_AS_TEMPLATE);
            name_it(&mut app, &mut pointer, "Miez- 1-2 \u{1f431}");
            let_work_end(&mut app);
            assert!(app.pictures.own.asking.as_ref().unwrap().0.title().contains("already exists"));
            app.answer(DialogEvent::Chose(answer));
            let_work_end(&mut app);
            assert!(app.pictures.own.asking.is_none() && picture_in(&path).same(there) && app.canvas().same(&other) && app.dirty() && app.file.is_none());
            let kept: Vec<_> = std::fs::read_dir(home.join(versions::FOLDER)).into_iter().flatten().map(|e| e.unwrap().path()).collect();
            assert!(kept.len() == versions && kept.iter().all(|path| picture_in(path).same(&drawn)), "{kept:?}");
        }
        std::fs::remove_dir_all(home).unwrap();
    }
    /// What lies in the folder is a template, and what cannot be read there stops nothing. The sheet scrolls to any of
    /// fifty, and what it renames and deletes is that very one.
    #[test]
    fn the_sheet_has_whatever_is_in_the_folder_and_renames_and_deletes_the_one_that_was_meant() {
        let (home, mut app, mut pointer) = shelf_app("shelf");
        // The smallest window, where fifty never fit.
        app.window = (dimensions::MIN_WIDTH, dimensions::MIN_HEIGHT);
        open_sheet(&mut app);
        assert!(app.sheet_nodes().iter().all(|n| !n.key.starts_with("own-")));
        app.sheet = None;

        let folder = home.join(shelf::FOLDER);
        std::fs::create_dir_all(folder.join("a folder.png")).unwrap();
        let mut page = Drawing::new(200, 300);
        for op in lava_and_line() { page.act_alone(&op); }
        let png = file_io::encode("a.png", &page).unwrap();
        for i in 0..50 { std::fs::write(folder.join(format!("Picture {i:02}.png")), &png).unwrap(); }
        for (name, bytes) in [("Broken.png", &png[..png.len() / 2]), ("Empty.png", b""), ("notes.txt", b"\x89PNG"), ("letter.png", b"Dear cat"), (".hidden.png", &png)] { std::fs::write(folder.join(name), bytes).unwrap(); }
        open_sheet(&mut app);
        let own: Vec<_> = app.sheet_nodes().into_iter().filter(|n| n.key.starts_with("own-") && !n.key.ends_with("-more")).collect();
        assert_eq!((own.len(), own[0].name.as_str(), &own[0].value["damaged"]), (51, "Broken", &serde_json::json!(true)));
        assert!(own[1..].iter().all(|n| n.value["drawn"] == true));
        // The damaged one opens nothing.
        press_node(&mut app, &mut pointer, "own-0");
        assert!(app.sheet.is_some() && !app.file_busy());

        // The last one is out of sight, and End and the arrow keys bring it there.
        let shows = |app: &App, key: &str| { let n = sheet_node(app, key); n.bounds[1] >= n.clip[1] && n.bounds[1] + n.bounds[3] <= n.clip[1] + n.clip[3] };
        assert!(!shows(&app, "own-50"));
        pointer.key(&mut app, 107, "", Modifiers::default());
        while app.sheet.as_ref().unwrap().chosen > 50 { pointer.key(&mut app, 105, "", Modifiers::default()); }
        assert!(shows(&app, "own-50") && !shows(&app, "own-0"));
        // Its menu: Rename, and a name that is taken.
        press_node(&mut app, &mut pointer, "own-50-more");
        press_node(&mut app, &mut pointer, "templates-menu/1");
        name_it(&mut app, &mut pointer, "Picture 07");
        assert!(app.pictures.own.asking.as_ref().unwrap().0.error().is_some());
        name_it(&mut app, &mut pointer, "Aunt");
        let_work_end(&mut app);
        assert!(app.pictures.own.asking.is_none() && folder.join("Aunt.png").exists() && !folder.join("Picture 49.png").exists());
        assert_eq!((sheet_node(&app, "own-0").name, app.sheet.as_ref().unwrap().chosen), ("Aunt".into(), 0));
        // Delete asks, and Return keeps it.
        pointer.key(&mut app, 111, "", Modifiers::default());
        assert!(app.pictures.own.asking.as_ref().unwrap().0.title().contains("Aunt"));
        pointer.key(&mut app, 28, "\r", Modifiers::default());
        assert!(app.pictures.own.asking.is_none() && folder.join("Aunt.png").exists() && app.sheet.is_some());
        pointer.key(&mut app, 111, "", Modifiers::default());
        app.answer(DialogEvent::Chose(shelf::DO));
        let_work_end(&mut app);
        assert!(!folder.join("Aunt.png").exists() && app.sheet.is_some());
        assert_eq!(app.sheet_nodes().iter().filter(|n| n.key.ends_with("-more")).count(), 50);
        assert_eq!(std::fs::read_dir(home.join(versions::FOLDER)).unwrap().count(), 1);
        std::fs::remove_dir_all(home).unwrap();
    }
    /// In a session a template of one's own is everybody's, with its shapes as shapes and its paper, though nobody else
    /// has its file; and one Undo takes all of it back.
    #[test]
    fn a_template_of_one_s_own_opened_in_a_session_is_everybody_s() {
        let (home, mut app, mut pointer) = shelf_app("own-session");
        std::fs::create_dir_all(home.join(shelf::FOLDER)).unwrap();
        let mut page = photo();
        std::fs::write(home.join(shelf::FOLDER).join("Photo.png"), file_io::encode("a.png", &page).unwrap()).unwrap();
        assert!(collab::whole(&page, false).len() > 2);
        for hosts in [true, false] {
            app.session = None;
            app.history = History::new(Drawing::new(app.width, app.height));
            app.clean = app.canvas().state();
            let mut other = if hosts {
                let mut host = collab::Core::host("Child", app.canvas().clone());
                host.connect(7);
                app.session = Some(collab::session_fixture(host));
                collab::Core::join("Father")
            } else { joined(&mut app) };
            let talk = |app: &mut App, other: &mut collab::Core| for _ in 0..3 {
                let own = &mut app.session.as_mut().unwrap().core;
                if hosts { carry(other, 1, own, 7); carry(own, 7, other, 1); } else { carry(own, 1, other, 7); carry(other, 7, own, 1); }
            };
            talk(&mut app, &mut other);
            open_sheet(&mut app);
            press_node(&mut app, &mut pointer, "own-0");
            let_work_end(&mut app);
            talk(&mut app, &mut other);
            page.grow(app.width, app.height);
            assert!(app.canvas().canvas().same(page.canvas()) && other.model.canvas.same(app.canvas()) && !app.dirty() && app.file.is_none(), "hosts: {hosts}");
            // Father takes the square away, which is a thing on his side too, and what he draws after that has a number of its own.
            let square = other.model.canvas.shows((150, 110), 0).expect("the square");
            other.submit(DrawOp::Change { thing: square, change: Change::Remove });
            other.submit_stroke(pen(&[(5, 5), (90, 9)], [1, 2, 3]));
            talk(&mut app, &mut other);
            assert!(other.model.canvas.same(app.canvas()) && !app.canvas().canvas().same(page.canvas()));
            other.submit(DrawOp::Undo);
            other.submit(DrawOp::Undo);
            app.action(UNDO);
            talk(&mut app, &mut other);
            assert!(app.canvas().is_blank() && other.model.canvas.is_blank(), "hosts: {hosts}");
        }
        // A part that is missing, or that is none, puts nothing there.
        let mut parts = collab::whole(&page, false);
        let mut drawing = Drawing::new(300, 200);
        for op in parts.split_off(1) { drawing.act_alone(&op); }
        drawing.act_alone(&DrawOp::Put { gesture: 1, part: 0, rest: libcollab::wire::Rest::Things, bytes: [1, 2, 3].into() });
        assert!(drawing.is_blank());
        std::fs::remove_dir_all(home).unwrap();
    }
    /// Others go on while a template comes in parts. Nothing of it is there to be taken before all of it is, and then it
    /// lies under what they drew and poured meanwhile, whose shapes are still shapes.
    #[test]
    fn what_others_draw_while_a_template_comes_stays_on_it() {
        let (app, _) = writing_app();
        let size = (app.width, app.height);
        let night = templates::TEMPLATES.iter().find(|t| t.name == "Saturn Night").unwrap();
        let mut page = photo();
        page.grow(size.0, size.1);
        for (ops, alone) in [(night.ops(size, &app.faces), sheet::picture(night, size, &app.faces)), (collab::whole(&page, false), page)] {
            assert!(ops.len() > 1, "{} parts", ops.len());
            for bytes in [30_000, 62_000] {
                let mut host = collab::Core::host("Father", Drawing::new(size.0, size.1));
                host.connect(7);
                let mut guest = collab::Core::join("Child");
                let talk = |guest: &mut collab::Core, host: &mut collab::Core| for _ in 0..3 { carry(guest, 1, host, 7); carry(host, 7, guest, 1); };
                talk(&mut guest, &mut host);
                guest.begin(ops.clone());
                guest.flush(1, &mut Part(&mut host, 7, bytes));
                assert!(host.model.peer.log().len() > 1 && guest.pending(1) && host.model.canvas.is_empty());
                let square = figure(3, 5, Style::Filled, [220, 20, 20], &[(100, 100), (199, 179)]);
                host.submit_stroke(vec![square.clone()]);
                host.submit_stroke(vec![DrawOp::Fill { gesture: 0, at: (250, 20), paint: canvas::textures::Paint::plain([0, 90, 0]).into() }]);
                talk(&mut guest, &mut host);
                assert!(guest.model.canvas.same(&host.model.canvas) && host.model.canvas.color(250, 20) == [0, 90, 0]);
                let taken = host.model.canvas.shows((150, 140), 0).and_then(|id| host.model.canvas.thing(id)).expect("the square");
                assert_eq!((taken.place().x, taken.place().y), (100, 100));
                // Without the fill the template is as whole as when it opens alone.
                host.submit(DrawOp::Undo);
                talk(&mut guest, &mut host);
                let mut both = alone.clone();
                both.act_alone(&square);
                assert!(host.model.canvas.canvas().same(both.canvas()) && guest.model.canvas.same(&host.model.canvas), "after {bytes} bytes");
            }
        }
    }
    /// What somebody saves as a template while another one deletes the one of that name is not what was to be deleted.
    #[test]
    fn a_delete_takes_only_the_template_that_was_asked_about() {
        let (home, mut app, mut pointer) = shelf_app("shelf-delete");
        let path = home.join(shelf::FOLDER).join("Cat.png");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let (old, new) = (file_io::encode("a.png", &Drawing::new(200, 300)).unwrap(), file_io::encode("a.png", &photo()).unwrap());
        std::fs::write(&path, old).unwrap();
        let ask = |app: &mut App, pointer: &mut Pointer| {
            pointer.key(app, 111, "", Modifiers::default());
            assert!(app.pictures.own.asking.as_ref().unwrap().0.title().contains("Cat"));
        };
        open_sheet(&mut app);
        ask(&mut app, &mut pointer);
        std::fs::write(&path, &new).unwrap();
        for _ in 0..2 {
            app.answer(DialogEvent::Chose(shelf::DO));
            let_work_end(&mut app);
            assert!(app.pictures.own.asking.as_ref().unwrap().0.error().unwrap().contains("another template"));
            assert!(std::fs::read(&path).unwrap() == new && !home.join(versions::FOLDER).read_dir().is_ok_and(|mut dir| dir.next().is_some()));
        }
        // Its card shows it by now, and so it can be deleted too.
        app.answer(DialogEvent::Chose(shelf::CANCEL));
        ask(&mut app, &mut pointer);
        app.answer(DialogEvent::Chose(shelf::DO));
        let_work_end(&mut app);
        let kept: Vec<_> = home.join(versions::FOLDER).read_dir().unwrap().map(|e| std::fs::read(e.unwrap().path()).unwrap()).collect();
        assert!(app.pictures.own.asking.is_none() && !path.exists() && kept == [new]);
        std::fs::remove_dir_all(home).unwrap();
    }
    /// A template is saved whatever becomes of the drawing it was made of: when somebody begins a new one meanwhile, a name
    /// that is taken is still asked about, and Replace saves the drawing that was there.
    #[test]
    fn a_template_s_save_asks_about_its_name_though_somebody_began_a_new_drawing() {
        let (home, mut app, mut pointer) = shelf_app("shelf-session");
        let mut host = joined(&mut app);
        for op in lava_and_line() { app.put(vec![op]); }
        exchange(&mut app, &mut host);
        let drawn = app.canvas().clone();
        let folder = home.join(shelf::FOLDER);
        std::fs::create_dir_all(&folder).unwrap();
        let old = file_io::encode("a.png", &photo()).unwrap();
        std::fs::write(folder.join("Cat.png"), &old).unwrap();
        for (name, asks) in [("Cat", true), ("Dog", false)] {
            app.action(SAVE_AS_TEMPLATE);
            name_it(&mut app, &mut pointer, name);
            assert!(app.file_busy());
            host.begin(Vec::new());
            exchange(&mut app, &mut host);
            assert!(app.keep_session() && app.canvas().is_blank());
            let_work_end(&mut app);
            assert_eq!(app.pictures.own.asking.is_some(), asks);
            if asks {
                assert!(std::fs::read(folder.join("Cat.png")).unwrap() == old);
                app.answer(DialogEvent::Chose(replace::REPLACE));
                let_work_end(&mut app);
                assert!(home.join(versions::FOLDER).read_dir().unwrap().map(|e| std::fs::read(e.unwrap().path()).unwrap()).eq([old.clone()]));
            }
            assert!(app.pictures.own.asking.is_none() && picture_in(&folder.join(format!("{name}.png"))).same(&drawn) && app.file.is_none(), "{name}");
            for op in lava_and_line() { app.put(vec![op]); }
            exchange(&mut app, &mut host);
        }
        std::fs::remove_dir_all(home).unwrap();
    }
    /// The night is a background: no press of the arrow takes any of it, and what is drawn on it is taken alone.
    #[test]
    fn the_night_sky_stays_where_it_is() {
        let (mut app, mut pointer) = writing_app();
        open_template(&mut app, &mut pointer, templates::TEMPLATES.iter().position(|t| t.name == "Saturn Night").unwrap());
        let sky = app.canvas().clone();
        pointer.key(&mut app, 47, "v", Modifiers::default());
        let l = app.layout;
        let at = |x: i32, y: i32| (l.canvas_x + x, l.canvas_y + y);
        for (x, y) in [(40, 40), (app.width as i32 * 7 / 10, app.height as i32 * 2 / 5), (200, app.height as i32 - 10)] {
            drag(&mut app, &mut pointer, at(x, y), at(x + 60, y + 9));
            assert!(app.selected().is_none() && app.canvas().same(&sky) && !app.dirty(), "{x}, {y}");
        }
        app.put(vec![figure(3, 5, Style::Filled, [220, 20, 20], &[(100, 100), (199, 179)])]);
        drag(&mut app, &mut pointer, at(150, 140), at(170, 150));
        assert_eq!(chosen_place(&app), [120, 110, 100, 80]);
    }
    /// Send that many bytes, and no more.
    struct Part<'a>(&'a mut collab::Core, u32, usize);
    impl libcollab::queue::Transport for Part<'_> {
        type Error = ();
        fn send(&mut self, _: u32, bytes: &[u8]) -> Result<usize, libcollab::queue::SendError<()>> {
            let n = bytes.len().min(self.2);
            if n == 0 { return Err(libcollab::queue::SendError::WouldBlock); }
            self.0.receive(self.1, &bytes[..n]);
            self.2 -= n;
            Ok(n)
        }
    }
    /// Two others open templates at the same moment, before this window hears of either. Everybody gets the last one
    /// whole and nothing of the other. The drawing that was here is kept with the stroke in hand on it, and a save of
    /// it that was under way gives the template neither its name nor the leave to write over its file.
    #[test]
    fn two_templates_at_once_leave_one_whole_and_lose_nothing_of_the_drawing_before() {
        let dir = std::env::temp_dir().join(format!("guskit-two-templates-{}", std::process::id()));
        // How much of the first template is with the host when the second one comes: its Clear, or some of its parts.
        // Nothing can be begun while a save is under way.
        for (first, saving) in [(12, false), (12, true), (20_000, false), (20_000, true)] {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let (mut app, mut pointer) = writing_app();
            app.keeper = Keeper::new(dir.join(versions::FOLDER));
            let (l, size) = (app.layout, (app.width, app.height));
            let at = |x: i32, y: i32| (l.canvas_x + x, l.canvas_y + y);
            let mut host = joined(&mut app);
            let mut other = collab::Core::join("Mother");
            host.connect(8);
            for _ in 0..3 { carry(&mut other, 1, &mut host, 8); carry(&mut host, 8, &mut other, 1); }
            app.choose(Choice::Tool(1));
            pointer.click(&mut app, at(300, 300));
            exchange(&mut app, &mut host);
            carry(&mut host, 8, &mut other, 1);
            let saved = app.canvas().digest();
            let mut drawn = app.canvas().clone();
            if saving { app.save_to(Some(dir.join("mine.png")), Over::Ask); } else {
                pointer.button(&mut app, true, at(20, 20));
                pointer.move_to(&mut app, at(60, 30));
                for op in app.ops(app.stroke.as_ref().unwrap()) { drawn.act_alone(&op); }
            }

            let picture = |i: usize| templates::TEMPLATES[i].ops(size, &app.faces);
            other.begin(picture(0));
            other.flush(1, &mut Part(&mut host, 8, first));
            assert!(host.model.peer.log().len() > 1);
            host.begin(picture(2));
            let last = sheet::picture(&templates::TEMPLATES[2], size, &app.faces);
            for _ in 0..3 { carry(&mut host, 8, &mut other, 1); carry(&mut other, 1, &mut host, 8); }
            exchange(&mut app, &mut host);
            assert!(app.keep_session() && app.stroke.is_none());
            for core in [&host, &other, &app.session.as_ref().unwrap().core] {
                assert!(core.model.canvas.same(&last) && core.model.whole().same(&last), "{} after {first} bytes", core.model.name);
            }
            // What the one who lost the race has kept is his whole template.
            assert!(other.model.cleared.last().unwrap().1.same(&sheet::picture(&templates::TEMPLATES[0], size, &app.faces)));

            app.keeper.finish().unwrap();
            let digest = |path: PathBuf| {
                let Ok(file_io::Completion::Opened { image, .. }) = file_io::Request::Open(path).run() else { panic!() };
                image.digest()
            };
            if saving {
                app.start_file_io();
                while app.file_busy() { app.poll_file_io(); std::thread::yield_now(); }
                assert_eq!((app.status(), app.status_kind()), (file_io::EARLIER_SAVED, StatusKind::Note));
                assert!(app.file.is_none() && app.known.is_none() && app.dirty());
                assert_eq!(digest(dir.join("mine.png")), saved);
            }
            let kept: Vec<_> = std::fs::read_dir(dir.join(versions::FOLDER)).unwrap().map(|e| digest(e.unwrap().path())).collect();
            assert!(kept.contains(&drawn.digest()), "the drawing with its stroke is not among the {} that were kept", kept.len());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    /// A join leaves the window alone until the host's whole drawing is here, and one that fails says why
    /// and leaves it alone for good.
    #[test]
    fn a_join_shows_that_the_drawing_comes_and_gives_up_when_nothing_does() {
        use libcollab::wire::{encode, Message};
        let started = Instant::now();
        let at = |ms: u64| started + Duration::from_millis(ms);
        let begin = |app: &mut App| app.joining = Some(Joining::new(collab::session_fixture(collab::Core::join("Child")), started));
        let hear = |app: &mut App, bytes: &[u8]| app.joining.as_mut().unwrap().session.core.receive(1, bytes);
        let (mut app, _) = unsaved_app(PathBuf::from("/nowhere/cat.png"));
        let was = (app.canvas().digest(), app.title(), app.undo_depth(), app.file.clone());
        let unchanged = |app: &App| (app.canvas().digest(), app.title(), app.undo_depth(), app.file.clone()) == was && app.dirty();

        // Nothing at all, and a drawing that stops coming.
        begin(&mut app);
        assert_eq!((app.status(), app.status_kind()), ("Joining: waiting for the host", StatusKind::Note));
        app.action(NEW);
        app.action(UNDO);
        assert!(!app.can_start_session() && !app.takes_strokes() && app.confirm.is_none() && app.joining.is_some());
        assert!(!app.join_on(at(14_999)) && app.join_on(at(15_000)) && app.joining.is_none());
        assert_eq!((app.status(), app.status_kind()), ("Could not join: no answer for 15 seconds", StatusKind::Error));
        app.message.clear();
        begin(&mut app);
        hear(&mut app, &encode(&Message::Welcome { peer: 1, corner: (0, 0), width: 10, height: 10, bytes: 300 }).unwrap());
        let chunk = encode(&Message::SyncChunk { offset: 0, data: vec![255; 300] }).unwrap();
        // Half a message is no error, and each byte starts the wait again.
        for (part, ms) in chunk.chunks(chunk.len() / 2).zip([14_000, 28_000]) {
            hear(&mut app, part);
            assert!(!app.join_on(at(ms)));
        }
        assert_eq!(app.status(), "Joining: 99% of the drawing is here");
        assert!(app.canvas().digest() == was.0 && !app.join_on(at(42_999)) && app.join_on(at(43_000)));
        assert_eq!(app.status(), "Could not join: the drawing stopped coming 15 seconds ago");
        assert!(unchanged(&app) && app.can_start_session() && app.takes_strokes() && app.can_undo());

        // What the other end says, and what the network does.
        for (reason, words) in [("receive", "nobody answers at that address"), ("disconnected", "nobody hosts a session there")] {
            begin(&mut app);
            app.joining.as_mut().unwrap().session.core.closed(1, reason);
            assert!(app.join_on(started) && app.status() == format!("Could not join: {words}"), "{}", app.status());
        }
        begin(&mut app);
        hear(&mut app, &encode(&Message::JoinRefused { reason: b"full".to_vec() }).unwrap());
        assert!(app.join_on(started) && app.status() == "Could not join: it has no room for another person" && unchanged(&app));
        app.message.clear();

        // The drawing comes while a question about this one is open, which is answered first.
        let blank = Drawing::new(2, 1).to_bytes(None);
        let welcome = |width| encode(&Message::Welcome { peer: 1, corner: (0, 0), width, height: 1, bytes: blank.len() as u32 }).unwrap();
        begin(&mut app);
        for bytes in [welcome(2), encode(&Message::SyncChunk { offset: 0, data: blank.clone() }).unwrap(), encode(&Message::SyncEnd).unwrap()] { hear(&mut app, &bytes); }
        app.request_quit();
        assert!(app.confirm.is_some() && !app.join_on(started) && app.canvas().digest() == was.0);
        app.confirm = None;
        assert!(app.join_on(started) && app.joining.is_none());
        assert_eq!((app.width, app.height, app.canvas().dimensions(), app.title().as_str(), &app.file), (2, 1, (2, 1), "Gus Kit (Child)", &None));
        // Nobody has drawn on it, so closing it asks nothing, and its name goes with the session.
        assert!(!app.dirty());
        app.session.as_mut().unwrap().core.closed(1, "disconnected");
        assert_eq!((app.status(), app.title().as_str()), ("The session has ended", "Gus Kit"));
        app.request_quit();
        assert!(app.quit);
    }
    /// A host's drawing is whole with the last of what was drawn in its session, and no sooner. It is shown
    /// then and kept, also when the host closes right behind it or while a dialog here keeps it waiting.
    #[test]
    fn a_joined_drawing_is_shown_whole_and_outlives_its_host() {
        let dir = std::env::temp_dir().join(format!("guskit-joined-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let started = Instant::now();
        let mut host = collab::Core::host("Father", Drawing::new(20, 10));
        for x in 1..9 { host.submit_stroke(pen(&[(x, 2), (x, 7)], [x as u8, 0, 0])); }
        let mut hello = collab::Core::join("Child");
        host.connect(7);
        carry(&mut hello, 1, &mut host, 7);
        let mut sent = Sent::default();
        while host.pending(7) { host.flush(7, &mut sent); }
        let begin = |app: &mut App, bytes: &[u8]| {
            let mut core = collab::Core::join("Child");
            core.receive(1, bytes);
            app.joining = Some(Joining::new(collab::session_fixture(core), started));
        };
        let own = |file: &str| unsaved_app(PathBuf::from(file)).0;

        // All of the picture and all but the last of what was drawn on it.
        let mut app = own("/nowhere/cat.png");
        let was = app.canvas().digest();
        begin(&mut app, &sent.0[..sent.0.len() - 1]);
        assert!(!app.join_on(started));
        assert_eq!(app.status(), "Joining: 99% of the drawing is here");
        assert!(app.join_on(started + joining::PATIENCE) && app.canvas().digest() == was);
        assert_eq!(app.status(), "Could not join: the drawing stopped coming 15 seconds ago");

        for (waits, reason, status) in [(false, "disconnected", "The session has ended"), (true, "disconnected", "The session has ended"), (true, "receive", "The session has ended: the connection broke")] {
            let mut app = own("/nowhere/cat.png");
            app.keeper = Keeper::new(dir.join(versions::FOLDER));
            begin(&mut app, &sent.0);
            if waits {
                app.action(SAVE_AS);
                assert!(app.picker.is_some() && !app.join_on(started));
            }
            app.joining.as_mut().unwrap().session.core.closed(1, reason);
            if waits {
                assert!(!app.join_on(started) && app.joining.is_some() && app.canvas().digest() == was);
                app.picker_event(PickerEvent::Cancel);
            }
            assert!(app.join_on(started) && app.joining.is_none());
            assert_eq!((app.canvas().digest(), app.status(), app.title().as_str()), (host.model.canvas.digest(), status, "Gus Kit"));
            assert!(app.dirty() && app.can_start_session());
            app.keep_session();
            app.keeper.finish().unwrap();
            let kept: Vec<_> = std::fs::read_dir(dir.join(versions::FOLDER)).unwrap().map(|e| {
                let Ok(file_io::Completion::Opened { image, .. }) = file_io::Request::Open(e.unwrap().path()).run() else { panic!() };
                image.digest()
            }).collect();
            assert!(kept.len() == 2 && kept.contains(&was) && kept.contains(&host.model.canvas.digest()));
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
    /// What a side of a session sent.
    #[derive(Default)]
    struct Sent(Vec<u8>);
    impl libcollab::queue::Transport for Sent {
        type Error = ();
        fn send(&mut self, _: u32, bytes: &[u8]) -> Result<usize, libcollab::queue::SendError<()>> { self.0.extend_from_slice(bytes); Ok(bytes.len()) }
    }
    /// What was begun in a session and finished after its end is a step of undo like any other, and so
    /// is what this user drew before that.
    #[test]
    fn what_is_finished_after_a_session_ends_can_be_undone() {
        let undo = Modifiers { ctrl: true, ..Modifiers::default() };
        for what in ["polygon", "stroke", "text"] {
            let (mut app, mut pointer) = writing_app();
            let l = app.layout;
            let at = |x: i32, y: i32| (l.canvas_x + x, l.canvas_y + y);
            let mut host = joined(&mut app);
            app.choose(Choice::Tool(1));
            pointer.click(&mut app, at(300, 300));
            exchange(&mut app, &mut host);
            // The host has not answered this one when the session ends.
            pointer.click(&mut app, at(400, 300));
            let before = app.whole().digest();
            match what {
                "polygon" => {
                    app.choose(Choice::Tool(POLYGON));
                    app.choose(Choice::Style(Style::Filled));
                    for (x, y) in [(50, 50), (150, 60), (120, 140)] { pointer.move_to(&mut app, at(x, y)); pointer.click(&mut app, at(x, y)); }
                }
                "stroke" => {
                    pointer.button(&mut app, true, at(20, 20));
                    for x in 21..60 { pointer.move_to(&mut app, at(x, 20)); }
                }
                _ => {
                    app.choose(Choice::Tool(TEXT));
                    pointer.click(&mut app, at(40, 60));
                    for (key, text) in [(35, "h"), (23, "i")] { pointer.key(&mut app, key, text, Modifiers::default()); }
                }
            }
            app.session.as_mut().unwrap().core.closed(1, "disconnected");
            assert_eq!(app.canvas().digest(), before, "{what}");
            match what {
                "polygon" => pointer.key(&mut app, 28, "", Modifiers::default()),
                "stroke" => pointer.button(&mut app, false, at(60, 20)),
                _ => pointer.click(&mut app, at(400, 200)),
            }
            assert!(app.polygon.is_none() && app.stroke.is_none() && app.text.is_none() && app.canvas().digest() != before, "{what}");
            let blank = Canvas::new(app.width, app.height).digest();
            for (left, digest) in [(2, Some(before)), (1, None), (0, Some(blank))] {
                assert!(app.can_undo(), "{what}");
                pointer.key(&mut app, 44, "z", undo);
                assert!(digest.is_none_or(|digest| app.canvas().digest() == digest), "{what}: an undo with {left} left");
                assert_eq!(app.undo_depth(), left, "{what}");
            }
            assert!(!app.can_undo(), "Undo is offered only while there is something to take back");
        }
    }
    /// Somebody else's New takes the drawing away from under what is in hand, which stays with that
    /// drawing among the versions, and none of it comes to the new one.
    #[test]
    fn another_s_new_leaves_what_is_in_hand_with_the_drawing_it_was_begun_on() {
        let dir = std::env::temp_dir().join(format!("guskit-another-new-{}", std::process::id()));
        // The last is a shape that was let go of, and the host has not heard of it yet.
        for what in ["polygon", "stroke", "text", "drag", "dropped"] {
            let _ = std::fs::remove_dir_all(&dir);
            let (mut app, mut pointer) = writing_app();
            app.keeper = Keeper::new(dir.join(versions::FOLDER));
            let l = app.layout;
            let at = |x: i32, y: i32| (l.canvas_x + x, l.canvas_y + y);
            let mut host = joined(&mut app);
            app.choose(Choice::Tool(1));
            pointer.click(&mut app, at(300, 300));
            exchange(&mut app, &mut host);
            // What the old drawing is with it, as finishing it would have made it.
            let mut alone = canvas_area_app(1);
            alone.history.push(app.canvas().clone());
            alone.faces = Faces::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fonts"));
            // What is in hand is then all that there is to keep.
            as_saved(&mut app);
            for app in [&mut app, &mut alone] {
                match what {
                    "drag" | "dropped" => {
                        app.choose(Choice::Tool(SELECT));
                        pointer.button(app, true, at(300, 300));
                        pointer.move_to(app, at(340, 320));
                        assert!(app.select.changes().is_some());
                        if what == "dropped" { pointer.button(app, false, at(340, 320)); assert!(app.select.changes().is_none()); }
                    }
                    "polygon" => {
                        app.choose(Choice::Tool(POLYGON));
                        for (x, y) in [(50, 50), (150, 60), (120, 140)] { pointer.move_to(app, at(x, y)); pointer.click(app, at(x, y)); }
                    }
                    "stroke" => {
                        app.choose(Choice::Tool(1));
                        pointer.button(app, true, at(20, 20));
                        pointer.move_to(app, at(60, 30));
                    }
                    _ => {
                        app.choose(Choice::Tool(TEXT));
                        pointer.click(app, at(40, 60));
                        for (key, text) in [(35, "h"), (23, "i")] { pointer.key(app, key, text, Modifiers::default()); }
                    }
                }
            }
            alone.place_all();
            host.submit(DrawOp::Clear);
            exchange(&mut app, &mut host);
            app.keep_session();
            assert!(app.polygon.is_none() && app.stroke.is_none() && app.text.is_none() && app.message.is_empty(), "{what}");
            app.choose(Choice::Tool(3));
            exchange(&mut app, &mut host);
            assert!(app.canvas().is_blank() && host.model.canvas.is_blank(), "{what} came to the new drawing");
            app.keeper.finish().unwrap();
            let kept: Vec<_> = std::fs::read_dir(dir.join(versions::FOLDER)).unwrap().map(|e| {
                let Ok(file_io::Completion::Opened { image, .. }) = file_io::Request::Open(e.unwrap().path()).run() else { panic!() };
                image.state()
            }).collect();
            assert_eq!(kept, [alone.canvas().state()], "{what}");
            // This user's own New comes back from the host while the next polygon is begun already.
            app.perform(unsaved::Pending::New);
            app.choose(Choice::Tool(POLYGON));
            pointer.click(&mut app, at(50, 50));
            exchange(&mut app, &mut host);
            assert!(app.keep_session() && app.polygon.is_some());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    /// A Shift that comes with or after Command is a part of a shortcut and turns nothing. What an earlier
    /// one made regular is saved as it showed.
    #[test]
    fn a_shortcut_leaves_what_is_being_drawn_as_it_shows() {
        let of = |shift, logo| Modifiers { shift, logo, ..Modifiers::default() };
        // The keys of Command Shift S, each with what is held then.
        let first = [(125, of(false, true)), (42, of(true, true)), (31, of(true, true))];
        let last = [(42, of(true, false)), (125, of(true, true)), (31, of(true, true))];
        // One whose Command key somebody else took.
        let unheard = [(42, of(true, false)), (31, of(true, true))];
        for (keys, square) in [(&first[..], false), (&last[..], true), (&unheard[..], true)] {
            for (tool, turned) in [(2, (300, 100)), (3, (300, 300)), (POLYGON, (300, 100))] {
                let (mut app, mut pointer) = (canvas_area_app(1), Pointer::new());
                let l = app.layout;
                let at = |x: i32, y: i32| (l.canvas_x + x, l.canvas_y + y);
                app.choose(Choice::Tool(tool));
                pointer.button(&mut app, true, at(100, 100));
                pointer.move_to(&mut app, at(300, 130));
                for &(key, modifiers) in keys { pointer.key(&mut app, key, if key == 31 { "s" } else { "" }, modifiers); }
                let mut drawn = Canvas::new(app.width, app.height);
                drawn.shape(&canvas::shape::Shape::new(tool, Style::Outline, 1, &[(100, 100), if square { turned } else { (300, 130) }]), app.paint());
                assert!(app.picker.is_some() && app.canvas().same(&drawn), "tool {tool}, {keys:?}");
            }
        }
        // Let go of, Command leaves Shift to the shape again.
        let (mut app, mut pointer) = (canvas_area_app(1), Pointer::new());
        let l = app.layout;
        app.choose(Choice::Tool(3));
        pointer.button(&mut app, true, (l.canvas_x + 100, l.canvas_y + 100));
        pointer.move_to(&mut app, (l.canvas_x + 200, l.canvas_y + 130));
        for (key, modifiers) in &first[..2] { pointer.key(&mut app, *key, "", *modifiers); }
        assert_eq!(app.stroke.as_deref(), Some(&[(100, 100), (200, 130)][..]));
        pointer.send(&mut app, Event::KeyRelease { keycode: 125, modifiers: of(true, false) });
        assert_eq!(app.stroke.as_deref(), Some(&[(100, 100), (200, 200)][..]));
    }
    /// A pointer that is taken away in the middle of a stroke, as when the window is minimized, ends the
    /// stroke where it is.
    #[test]
    fn a_stroke_whose_pointer_is_taken_away_stays() {
        let (mut app, mut pointer) = (canvas_area_app(1), Pointer::new());
        let l = app.layout;
        pointer.button(&mut app, true, (l.canvas_x + 10, l.canvas_y + 10));
        pointer.move_to(&mut app, (l.canvas_x + 40, l.canvas_y + 10));
        pointer.send(&mut app, Event::PointerCancel);
        assert!(app.stroke.is_none() && app.undo_depth() == 1 && app.dirty());
    }
    #[test]
    fn shift_keeps_sides_at_steps_of_45_degrees_and_a_rectangle_square() {
        let l = canvas_area_app(1).layout;
        let at = |x: i32, y: i32| (l.canvas_x + x, l.canvas_y + y);
        let shift = Modifiers { shift: true, ..Modifiers::default() };
        let edge = canvas_area_app(1).height as i32 - 1;
        for (tool, to, square) in [(2, (180, 110), (180, 100)), (2, (90, 180), (100, 180)), (2, (160, 150), (155, 155)), (2, (60, 50), (55, 55)),
            (3, (180, 130), (180, 180)), (3, (60, 90), (60, 60)), (3, (700, edge), (edge, edge))] {
            let (mut app, mut pointer) = (canvas_area_app(1), Pointer::new());
            app.tool = tool;
            pointer.button(&mut app, true, at(100, 100));
            pointer.move_to(&mut app, at(to.0, to.1));
            assert_eq!(app.stroke.as_deref(), Some(&[(100, 100), to][..]));
            // It turns as the key goes down and up, without the pointer.
            pointer.send(&mut app, Event::KeyPress { ascii: 0, keycode: 42, modifiers: shift, text: String::new(), repeat: false });
            assert_eq!(app.stroke.as_deref(), Some(&[(100, 100), square][..]), "tool {tool} to {to:?}");
            pointer.send(&mut app, Event::KeyRelease { keycode: 42, modifiers: Modifiers::default() });
            assert_eq!(app.stroke.as_deref(), Some(&[(100, 100), to][..]));
        }
    }
    /// A key for another tool ends the stroke as the button's release does, with the tool it was
    /// begun with.
    #[test]
    fn a_tool_s_key_in_the_middle_of_a_stroke_finishes_the_stroke() {
        let l = canvas_area_app(1).layout;
        let at = |x: i32, y: i32| (l.canvas_x + x, l.canvas_y + y);
        for (texture, key) in [0, 4].into_iter().flat_map(|t| [None, Some((20, "t")), Some((35, "h"))].map(|key| (t, key))) {
            let mut pointer = Pointer::new();
            let mut app = canvas_area_app(1);
            let mut ground = Canvas::new(app.width, app.height);
            ground.fill((0, 0), [90, 160, 250]);
            app.drew(ground.clone().into());
            (app.texture, app.selected_color) = (texture, Some([200, 30, 60]));
            pointer.button(&mut app, true, at(50, 50));
            pointer.move_to(&mut app, at(90, 60));
            if let Some((code, text)) = key { pointer.key(&mut app, code, text, Modifiers::default()); }
            pointer.button(&mut app, false, at(90, 60));
            ground.stroke(&[(50, 50), (90, 60)], if texture == 0 { 1 } else { 5 }, canvas::textures::Paint { texture, color: [200, 30, 60] });
            assert!(app.canvas().same(&ground), "texture {texture}, key {key:?}");
            assert_eq!(app.undo_depth(), 2);
        }
    }
    #[test]
    fn a_text_keeps_inside_the_image_and_takes_a_paste_as_far_as_it_fits() {
        let (mut app, mut pointer) = writing_app();
        let l = app.layout;
        let corner = (l.canvas_x + app.width as i32 - 9, l.canvas_y + app.height as i32 - 9);
        pointer.click(&mut app, corner);
        let (faces, paint) = (std::mem::take(&mut app.faces), app.paint());
        let text = app.text.as_mut().unwrap();
        let paste = "one\ttwo\r\nthree \u{7}and ".to_owned() + &"many more words ".repeat(60);
        let chord = libbui::KeyInput::text("v").with_modifiers(false, false, false, true);
        assert_eq!(text.key(&chord, &faces, || Some(paste), |_| true), Wrote::Changed);
        assert!(text.text().starts_with("one two\nthree and many") && text.text().len() == 500);
        // Its lines are as long as the image is wide, and the caret's is on it.
        let (caret, frame) = (text.caret().unwrap(), text.frame());
        assert!(frame.x >= -10 && frame.x + frame.w <= app.width as i32 + 10, "{frame:?}");
        assert!(caret.y >= 0 && caret.y + caret.h <= app.height as i32, "{caret:?}");
        // All of it goes to the clipboard, and then a wild drag leaves some of the last word there.
        for (key, copied) in [("a", 0), ("x", 500)] {
            let mut taken = 0;
            text.key(&libbui::KeyInput::text(key).with_modifiers(false, false, false, true), &faces, || None, |t| { taken = t.len(); true });
            assert_eq!(taken, copied);
        }
        assert_eq!(text.text(), "");
        text.type_in("end", &faces);
        let f = text.frame();
        text.press(5000, (f.x + 9, f.y + 9), false);
        for to in [(-90000, -90000), (90000, 90000)] {
            text.drag(to, &faces);
            assert!(!text.ops(paint, text::SENT).unwrap().is_empty(), "{:?}", text.frame());
        }
    }
    #[test]
    fn a_larger_image_scrolls_in_its_first_frame_and_saved_lasts_until_an_edit() {
        let dir = std::env::temp_dir().join(format!("guskit-larger-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("larger.png");
        let mut app = unsaved_app(path.clone()).0;
        app.settle();
        let bars = |app: &App| app.layout.scroll.bar_nodes("canvas", Rect::new(0, 0, 800, 600), Theme::active()).len();
        assert_eq!(bars(&app), 0);
        app.save();
        let finish = |app: &mut App| { app.start_file_io(); while app.file_busy() { app.settle(); std::thread::yield_now(); } };
        finish(&mut app);
        assert_eq!((app.status(), app.title().as_str()), ("Saved", "larger.png"));
        app.stroke = Some(vec![(2, 2)]);
        app.finish_stroke();
        assert_eq!(app.status(), "", "the drawing has changed since");
        let mut larger = unsaved_app(path.clone()).0;
        larger.history.push(Drawing::new(1500, 1200));
        (larger.width, larger.height) = (1500, 1200);
        larger.save();
        finish(&mut larger);
        larger.answer(DialogEvent::Chose(replace::REPLACE));
        finish(&mut larger);
        app.open_file(path);
        finish(&mut app);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!((app.width, app.height), (1500, 1200));
        assert!(bars(&app) >= 2, "both bars show at once");
    }

    /// #4469: a drag across a field of the session form selects its text, and the caret's node
    /// names the field's published node.
    #[test]
    fn a_drag_across_the_session_address_selects_it() {
        let mut app = canvas_area_app(2);
        let mut pointer = Pointer::new();
        app.action(JOIN_SESSION);
        pointer.send(&mut app, Event::Text { text: "10.0.2.2".into() });
        let r = session_node(&app, "session-address").bounds.map(|v| v as i32);
        let y = r[1] + r[3] / 2;
        pointer.button(&mut app, true, (r[0] + 2, y));
        assert_eq!(pointer.move_to(&mut app, (r[0] + r[2] - 2, y)), Handled::Redraw);
        pointer.button(&mut app, false, (r[0] + r[2] - 2, y));
        let caret = session_node(&app, "session-address/caret");
        assert_eq!((caret.parent.as_deref(), &caret.value["selection"]), (Some("session-address"), &serde_json::json!([0, 8])));
        pointer.send(&mut app, Event::Text { text: "h".into() });
        assert_eq!(app.session_dialog.as_ref().unwrap().address(), "h", "typing replaces what was selected");
    }

    #[test]
    fn a_tool_s_tooltip_shows_after_half_a_second_and_a_key_hides_it() {
        let mut app = canvas_area_app(1);
        let (l, mut pointer) = (app.layout, Pointer::new());
        let tip = |app: &App| app.panel.nodes(app.chosen(), Rect::new(0, 0, 4096, 4096), Theme::active()).into_iter().find(|n| n.key == "tooltip").map(|n| (n.name, n.value));
        pointer.move_to(&mut app, centre(l.tools[1]));
        let delay = app.panel.tooltip.wake().expect("resting on a tool starts the timer");
        pointer.now_ms += delay;
        assert_eq!(pointer.send(&mut app, Event::Timer { id: TIP, missed: 0 }), Handled::Redraw);
        assert_eq!(tip(&app), Some(("Brush".into(), "B".into())));
        let shown = app.damage.expect("only the tooltip is painted");
        assert!(shown.h < 60, "{shown:?}");
        assert_eq!(pointer.send(&mut app, Event::Scroll { delta_x: 0, delta_y: 0 }), Handled::Redraw);
        assert_eq!((tip(&app), app.damage), (None, Some(shown)), "what it covered is painted again");
    }

    #[test]
    fn a_resize_lays_the_picker_out_again_so_its_last_hue_and_swatches_take_presses() {
        for scale in [1, 2] {
            let mut app = canvas_area_app(scale);
            app.recent = core::array::from_fn(|i| [i as u8 + 1; 3]);
            let mut menu = menu();
            let click = |app: &mut App, menu: &mut MenuBar, x: i32, y: i32| for pressed in [true, false] {
                handle(app, menu, &Delivered { serial:1, time_ns:1, clicks:1,
                    event: Event::MouseButton { button: breengel::buttons::LEFT, pressed, x, y } });
            };
            // Narrower, wider again, and a client too narrow for the picker beside the palette,
            // which then opens over the palette's edge, or below the well. A shorter client has
            // no room there for its full height either.
            for (width, height) in [(640, 600), (800, 600), (640, 600), (500, 600), (400, 600), (400, 480), (400, 400), (400, 320), (640, 300)] {
                let (right, foot) = (width * scale as i32, height * scale as i32);
                app.resize_view(right as u32, foot as u32);
                let l = app.layout;
                assert_eq!(l.popover, Layout::new(scale, right as u32, foot as u32).popover, "{width}x{height} at {scale}");
                let (x, y) = centre(l.well);
                if !app.panel.is_open() { click(&mut app, &mut menu, x, y); }
                assert!(app.panel.is_open());
                // The bar's last column inside the client picks the last hue.
                let last = (l.hue.x + l.hue.w).min(right) - 1;
                click(&mut app, &mut menu, last, l.hue.y + l.hue.h / 2);
                assert_eq!(app.hue, 359, "{width}x{height} at {scale}: the last hue");
                for (i, &r) in l.presets.iter().enumerate() {
                    let (x, y) = centre(r);
                    assert!(x < right && y < foot);
                    click(&mut app, &mut menu, x, y);
                    assert_eq!(app.selected_color, Some(node::preset(i)), "{width}x{height} at {scale}: swatch {i}");
                    assert_eq!(node::hsv_to_rgb(app.hue, app.sat, app.val), node::preset(i), "the bar and the square move to swatch {i}");
                }
                for (i, &r) in l.recent.iter().enumerate() {
                    let (x, y) = centre(r);
                    assert!(x < right && y < foot);
                    click(&mut app, &mut menu, x, y);
                    assert_eq!(app.selected_color, Some(app.recent[i]), "{width}x{height} at {scale}: recent {i}");
                }
                // The well stays clear of the picker, so a click on it closes the picker and
                // keeps the color; the next opens it for the next size.
                let color = app.color();
                click(&mut app, &mut menu, x, y);
                assert_eq!((app.panel.is_open(), app.color()), (false, color), "{width}x{height} at {scale}: the well closes the picker");
                click(&mut app, &mut menu, x, y);
                assert!(app.panel.is_open());
            }
        }
    }

    #[test]
    fn canvas_area_default_and_resize_cover_the_content_in_logical_pixels() {
        let mut app = canvas_area_app(2);
        let l=app.layout;
        // A view wider than the default image under any look's palette.
        let width=(l.canvas_x+l.margin) as u32+1800;
        app.resize_view(width,1400);
        let view=l.view(width as i32,1400);
        assert_eq!((view.x,view.y,view.x+view.w,view.y+view.h),(l.canvas_x,l.canvas_y,width as i32-l.margin,1400-l.margin));
        assert_eq!(l.canvas(app.width,app.height),view,"the image fills the window inside its inset");
        let size=(app.width,app.height);
        app.history.push(painted(app.canvas(), |c| c.pencil(&[(size.0 as i32-1,size.1 as i32-1)],[3,4,5])));
        let digest=app.canvas().digest();
        app.resize_view(1600,1200);
        assert_eq!((app.width,app.height),size,"a smaller view never crops the image");
        assert_eq!(app.canvas().digest(),digest);
    }

    #[test]
    fn canvas_area_startup_fills_the_large_view_and_session_resize_keeps_the_document() {
        for scale in [1,2] {
            let mut app=canvas_area_app(scale);
            let (w,h)=dimensions::initial_window(2560,1600,scale,chrome_room());
            // As main does: without --canvas, the document is the first window's view.
            let (cw,ch)=app.layout.content_size(w,h);
            let image = Drawing::new(cw,ch);
            (app.width,app.height,app.clean,app.history)=(cw,ch,image.state(),History::new(image));
            app.resize_view(w,h);
            let r=app.layout.canvas(app.width,app.height);
            assert_eq!(r,app.layout.view(w as i32,h as i32));
            let mut core=collab::Core::host("Host",app.canvas().clone());
            core.submit_stroke(pen(&[(17, 19)], [0; 3]));
            app.session=Some(collab::session_fixture(core));
            let before=(app.width,app.height,app.canvas().digest());
            app.resize_view(w+100,h+100);
            assert_eq!((app.width,app.height,app.canvas().digest()),before);
        }
    }

    #[test]
    fn canvas_area_pointer_paints_the_logical_pixel_at_scale_two() {
        let mut app=canvas_area_app(2);
        let (x,y)=(app.layout.canvas_x+35,app.layout.canvas_y+39);
        let mut menu=menu();
        for pressed in [true,false] {
            handle(&mut app,&mut menu,&Delivered {serial:1,time_ns:1,clicks:1,
                event:Event::MouseButton {button:breengel::buttons::LEFT,pressed,x,y}});
        }
        let mut expected=Canvas::new(800,424);
        expected.pencil(&[(17,19)],[0;3]);
        assert_eq!(app.canvas().digest(),expected.digest(),"35 and 39 device pixels into the canvas is its pixel (17,19)");
    }

    #[test]
    fn the_first_window_leaves_a_tenth_of_what_each_look_s_chrome_leaves() {
        // The size once held the old chrome's (4, 100), giving 1148x630 in every look.
        for name in ["current", "fixture", "alt"] {
            let look = look::Look::named(name).unwrap();
            let frame = 2 * look.border_width;
            let room = (1280 - frame as u32, 800 - (look.taskbar_height + look.appbar_height + look.title_bar_height + frame) as u32);
            assert_eq!(dimensions::initial_window(1280, 800, 1, look.chrome_room()), (room.0 * 9 / 10, room.1 * 9 / 10), "{name}");
        }
    }

    #[test]
    fn a_press_past_the_view_of_a_larger_image_leaves_it_unchanged() {
        // Grown with a larger window, the image outlasts a shrink; the window then shows only
        // part of it, and a press in the inset beyond that part painted a hidden pixel.
        for scale in [1, 2] {
            let mut app = canvas_area_app(scale);
            app.resize_view(1000 * scale, 700 * scale);
            app.resize_view(800 * scale, 600 * scale);
            let view = app.layout.view(800 * scale as i32, 600 * scale as i32);
            let digest = app.canvas().digest();
            let mut menu = menu();
            for (x, y) in [(view.x + view.w, view.y + 10), (800 * scale as i32 - 1, view.y + 10), (view.x + 10, view.y + view.h)] {
                for pressed in [true, false] {
                    handle(&mut app, &mut menu, &Delivered { serial: 1, time_ns: 1, clicks: 1,
                        event: Event::MouseButton { button: breengel::buttons::LEFT, pressed, x, y } });
                }
                assert_eq!(app.canvas().digest(), digest, "scale {scale}: a press at ({x}, {y}) past the view drew");
            }
            let (x, y) = (view.x + view.w - 1, view.y + 10);
            for pressed in [true, false] {
                handle(&mut app, &mut menu, &Delivered { serial: 1, time_ns: 1, clicks: 1,
                    event: Event::MouseButton { button: breengel::buttons::LEFT, pressed, x, y } });
            }
            assert_ne!(app.canvas().digest(), digest, "scale {scale}: the view's last column takes no stroke");
        }
    }

    #[test]
    fn strokes_land_right_on_a_scrolled_canvas() {
        for scale in [1, 2] {
            let mut app = canvas_area_app(scale);
            app.resize_view(1400 * scale, 1000 * scale);
            app.resize_view(800 * scale, 600 * scale);
            let (mut menu, mut redraw) = (menu(), false);
            let s = scale as i32;
            // As main's loop delivers an event.
            let mut send = |app: &mut App, event: Event| {
                let delivered = Delivered { serial: 1, time_ns: 1, clicks: 1, event };
                scroll_image(app, &mut menu, &delivered, &mut redraw)
                    .unwrap_or_else(|| dispatch_input(app, &mut menu, &delivered, &mut redraw))
            };
            // Two steps down, and with Shift held one across.
            assert_eq!(send(&mut app, Event::Scroll { delta_x: 0, delta_y: -2 }), Handled::Redraw);
            let shift = |shift| Modifiers { shift, ..Modifiers::default() };
            send(&mut app, Event::KeyPress { ascii: 0, keycode: 42, modifiers: shift(true), text: String::new(), repeat: false });
            send(&mut app, Event::Scroll { delta_x: 0, delta_y: -1 });
            send(&mut app, Event::KeyRelease { keycode: 42, modifiers: shift(false) });
            assert_eq!(app.layout.scroll.offset(), (40, 80));

            let mut expected = app.canvas().canvas().clone();
            expected.pencil(&[(40 + 10, 80 + 20), (40 + 30, 80 + 25)], app.color());
            let at = |x: i32, y: i32| (app.layout.canvas_x + x * s, app.layout.canvas_y + y * s);
            let ((x0, y0), (x1, y1)) = (at(10, 20), at(30, 25));
            let button = |pressed, x, y| Event::MouseButton { button: breengel::buttons::LEFT, pressed, x, y };
            send(&mut app, button(true, x0, y0));
            assert_eq!(send(&mut app, Event::Scroll { delta_x: 0, delta_y: -1 }), Handled::NoChange, "a stroke keeps the image still");
            send(&mut app, button(false, x1, y1));
            assert_eq!(app.canvas().digest(), expected.digest(), "scale {scale}");

            // A press on a bar scrolls, and leaves the drawing as it was.
            let bar = app.layout.scroll.rect();
            let (x, y) = ((bar.right() - 6) * s, (bar.y + 400) * s);
            send(&mut app, button(true, x, y));
            send(&mut app, button(false, x, y));
            assert!(app.layout.scroll.offset().1 > 80);
            assert_eq!(app.canvas().digest(), expected.digest(), "scale {scale}: a press on the bar drew");
        }
    }

    #[test]
    fn the_others_hear_of_the_pointer_and_the_stroke_at_most_every_33_ms() {
        use libcollab::{host::VERSION, queue::{SendError, Transport}, wire::{decode, encode, Message}};
        struct Sent(Vec<u8>);
        impl Transport for Sent {
            type Error = ();
            fn send(&mut self, _: u32, bytes: &[u8]) -> Result<usize, SendError<()>> { self.0.extend_from_slice(bytes); Ok(bytes.len()) }
        }
        let mut app = canvas_area_app(1);
        let (width, height) = (app.width, app.height);
        app.session = Some(collab::session_fixture(collab::Core::host("Host", Drawing::new(width, height))));
        let start = Instant::now();
        let tell = |app: &mut App, ms: u64, at: (i32, i32), over: bool| {
            let at = (app.layout.canvas_x + at.0, app.layout.canvas_y + at.1);
            app.tell(start + std::time::Duration::from_millis(ms), at, over);
            let core = &mut app.session.as_mut().unwrap().core;
            let mut sent = Sent(Vec::new());
            while core.pending(7) { core.flush(7, &mut sent); }
            core.queues.seen(7, 0);
            let mut told = Vec::new();
            while let Some((message, used)) = decode(&sent.0).unwrap() {
                sent.0.drain(..used);
                if let Message::Presence { peer: 0, presence } = message { told.push((presence.at, presence.points)); }
            }
            told
        };
        assert_eq!(tell(&mut app, 0, (5, 6), false), []);
        let core = &mut app.session.as_mut().unwrap().core;
        core.connect(7);
        core.receive(7, &encode(&Message::Hello { version: VERSION, name: b"Guest".to_vec() }).unwrap());
        assert_eq!(tell(&mut app, 100, (5, 6), false), [], "a join brings no news of a pointer that rests");
        assert_eq!(tell(&mut app, 110, (7, 6), false), [(Some((7, 6)), vec![])]);
        assert_eq!(tell(&mut app, 120, (8, 6), false), []);
        assert_eq!(tell(&mut app, 130, (9, 6), false), []);
        assert_eq!(tell(&mut app, 143, (9, 6), false), [(Some((9, 6)), vec![])]);
        app.stroke = Some(vec![(9, 6), (10, 6), (12, 6)]);
        assert_eq!(tell(&mut app, 180, (12, 6), false), [(Some((12, 6)), vec![(9, 6), (10, 6), (12, 6)])]);
        app.stroke = None;
        assert_eq!(tell(&mut app, 181, (12, 6), false), [(Some((12, 6)), vec![])], "a stroke's end does not wait");
        assert_eq!(tell(&mut app, 300, (12, 6), true), [(None, vec![])], "a menu lies over the image");
        assert_eq!(tell(&mut app, 400, (12, 6), true), []);
        // Where a hand took hold, and where it is now.
        (app.tool, app.jiggle.held) = (PULL, Some(((3, 4), (12, 6))));
        assert_eq!(tell(&mut app, 500, (12, 6), false), [(Some((12, 6)), vec![(3, 4), (12, 6)])]);
        app.jiggle.held = None;
        // A stroke of any length fits a message, from its press to where it is now.
        let long: Vec<Point> = (0..5000).map(|i| (i % 300, i / 300)).collect();
        let points = collab::in_progress(1, &long);
        assert!(points.len() <= libcollab::wire::MAX_POINTS && points[0] == (0, 0) && points.last() == Some(&(199, 16)));
    }

    #[test]
    fn failed_and_ended_joins_allow_another_session_without_losing_the_canvas() {
        for end in [None, Some(libcollab::wire::Message::JoinRefused { reason: b"full".to_vec() }), Some(libcollab::wire::Message::Bye)] {
            let image = Drawing::new(20, 20);
            let mut app = App { damage: None, window: (4096, 4096), layout: smallest(1), width:20,height:20,clean:image.state(),history:History::new(image),
                tool:0,widths:FIRST_WIDTHS,styles:Default::default(),hue:0,sat:0,val:0,stroke:None,aim:(0,0),polygon:None,selected_color:None,recent:[[0;3];8],
                sheet:None,pictures:sheet::Pictures::default(),confirm:None,quit:false,panel:Panel::new(&smallest(1)),file:None,known:None,message:String::new(),picker:None,picking:Picking::default(),palette:None,controls:None,canvas_surface:None,
                session:Some(collab::session_fixture(collab::Core::join("Peer"))),joining:None,cursors:Cursors::default(),tree_stale:true,texture:0,living:Living::default(),shown:0,jiggle:Jiggle::default(),sounds:Sounds::default(),select:Select::default(),text:None,faces:Faces::default(),font:0,letters:3,session_dialog:None,file_io:file_io::State::default(),asking:None,picked:false,seen:None,keeper:Keeper::default(),group:None };
            app.action(JOIN_SESSION);
            assert!(app.session_dialog.is_none(), "a pending join still owns its session");
            let core = &mut app.session.as_mut().unwrap().core;
            core.model.canvas = painted(&core.model.canvas, |c| c.pencil(&[(1, 1)], [3, 4, 5]));
            let digest = core.model.canvas.digest();
            match end {
                None => core.closed(1, "send"),
                Some(message) => core.receive(1, &libcollab::wire::encode(&message).unwrap()),
            }
            assert_eq!(core.model.state, "disconnected");
            for action in [HOST_SESSION, JOIN_SESSION] {
                app.action(action);
                // Joining replaces the ended session's unsaved drawing, so Join asks first.
                if action == JOIN_SESSION { app.answer(DialogEvent::Chose(libbui::widget::dialog::unsaved::DONT_SAVE)); }
                assert!(app.session_dialog.is_some(), "ended joins must allow Host and Join");
                assert_eq!(app.canvas().digest(), digest, "keep the drawing available for saving");
                app.session_dialog = None;
            }
        }
    }

    #[test]
    fn session_dialog_scaled_centres_focus_the_drawn_fields() {
        let image = Drawing::new(200, 120);
        let mut app = App { damage: None, window: (4096, 4096), layout: smallest(2), width:200,height:120,clean:image.state(),history:History::new(image),
            tool:0,widths:FIRST_WIDTHS,styles:Default::default(),hue:0,sat:0,val:0,stroke:None,aim:(0,0),polygon:None,selected_color:None,recent:[[0;3];8],
            sheet:None,pictures:sheet::Pictures::default(),confirm:None,quit:false,panel:Panel::new(&smallest(2)),file:None,known:None,message:String::new(),picker:None,picking:Picking::default(),palette:None,controls:None,canvas_surface:None,session:None,joining:None,cursors:Cursors::default(),tree_stale:true,texture:0,living:Living::default(),shown:0,jiggle:Jiggle::default(),sounds:Sounds::default(),select:Select::default(),text:None,faces:Faces::default(),font:0,letters:3,session_dialog:None,file_io:file_io::State::default(),asking:None,picked:false,seen:None,keeper:Keeper::default(),group:None };
        let mut menu = menu();
        app.action(JOIN_SESSION);
        // A press at the centre of a field's published (device) bounds focuses that field.
        for key in ["session-name", "session-address"] {
            let r = session_node(&app, key).bounds;
            let event = Delivered { serial:1, time_ns:1, clicks:1, event:Event::MouseButton {
                button:breengel::buttons::LEFT, pressed:true, x:(r[0]+r[2]/2) as i32, y:(r[1]+r[3]/2) as i32 } };
            handle(&mut app, &mut menu, &event);
            for other in ["session-name", "session-address"] {
                assert_eq!(session_node(&app, other).flags.contains(&breengel::tree::Flag::Focused), other == key, "{key}: {other}");
            }
        }
    }

    /// A published node of the open session dialog.
    fn session_node(app: &App, key: &str) -> breengel::tree::Node {
        let dialog = app.session_dialog.as_ref().unwrap();
        dialog.nodes(&app.message, app.logical_window(), app.layout.scale).into_iter().find(|n| n.key == key).unwrap()
    }

    #[test]
    fn session_dialog_inserts_physical_printable_keys_once() {
        let image = Drawing::new(200, 120);
        let mut app = App { damage: None, window: (4096, 4096), layout: smallest(1), width:200,height:120,clean:image.state(),history:History::new(image),
            tool:0,widths:FIRST_WIDTHS,styles:Default::default(),hue:0,sat:0,val:0,stroke:None,aim:(0,0),polygon:None,selected_color:None,recent:[[0;3];8],
            sheet:None,pictures:sheet::Pictures::default(),confirm:None,quit:false,panel:Panel::new(&smallest(1)),file:None,known:None,message:String::new(),picker:None,picking:Picking::default(),palette:None,controls:None,canvas_surface:None,session:None,joining:None,cursors:Cursors::default(),tree_stale:true,texture:0,living:Living::default(),shown:0,jiggle:Jiggle::default(),sounds:Sounds::default(),select:Select::default(),text:None,faces:Faces::default(),font:0,letters:3,session_dialog:None,file_io:file_io::State::default(),asking:None,picked:false,seen:None,keeper:Keeper::default(),group:None };
        let mut menu = menu();
        app.action(JOIN_SESSION);
        // bwm sends KeyPress, Text and KeyRelease for a physical printable key.
        for (keycode, ascii) in [(2, b'1'), (11, b'0'), (52, b'.'), (11, b'0'),
            (52, b'.'), (3, b'2'), (52, b'.'), (3, b'2'), (15, b'\t'),
            (25, b'P'), (18, b'e'), (18, b'e'), (19, b'r')]
        {
            let modifiers = Modifiers { shift: ascii.is_ascii_uppercase(), ..Modifiers::default() };
            for event in [
                Event::KeyPress { keycode, ascii, text:(ascii as char).to_string(), modifiers, repeat:false },
                Event::Text { text:(ascii as char).to_string() },
                Event::KeyRelease { keycode, modifiers },
            ] {
                handle(&mut app, &mut menu, &Delivered { serial:1,time_ns:1,clicks:0,event });
            }
        }
        let dialog = app.session_dialog.as_mut().unwrap();
        let (address, name) = (dialog.address().to_owned(), dialog.name().to_owned());
        assert_eq!((address.as_str(), name.as_str()), ("10.0.2.2", "Peer"));
        assert_eq!(dialog.model.submit(&address, &name),
            session_dialog::Outcome::Start(false, [10, 0, 2, 2], 7890, "Peer".into()));
    }

    #[test]
    fn session_dialog_rejects_bad_address_after_tab_and_enter_text() {
        let image = Drawing::new(200, 120);
        let mut app = App { damage: None, window: (4096, 4096), layout: smallest(1), width:200,height:120,clean:image.state(),history:History::new(image),
            tool:0,widths:FIRST_WIDTHS,styles:Default::default(),hue:0,sat:0,val:0,stroke:None,aim:(0,0),polygon:None,selected_color:None,recent:[[0;3];8],
            sheet:None,pictures:sheet::Pictures::default(),confirm:None,quit:false,panel:Panel::new(&smallest(1)),file:None,known:None,message:String::new(),picker:None,picking:Picking::default(),palette:None,controls:None,canvas_surface:None,session:None,joining:None,cursors:Cursors::default(),tree_stale:true,texture:0,living:Living::default(),shown:0,jiggle:Jiggle::default(),sounds:Sounds::default(),select:Select::default(),text:None,faces:Faces::default(),font:0,letters:3,session_dialog:None,file_io:file_io::State::default(),asking:None,picked:false,seen:None,keeper:Keeper::default(),group:None };
        let mut menu = menu();
        app.action(JOIN_SESSION);
        // App::type_text sends one TEXT source (libuitest app.rs/pointer_live.rs).
        // bwm/input_keys.rs emits Key, Text, then KeyRelease for key(15/28).
        // breengel/event.rs decodes CR's KeyPress ascii as 0, keeping its text.
        let events = [
            Event::Text { text: "bad address".into() },
            Event::KeyPress { keycode:15,ascii:b'\t',text:"\t".into(),modifiers:Modifiers::default(),repeat:false },
            Event::Text { text: "\t".into() },
            Event::KeyRelease { keycode:15,modifiers:Modifiers::default() },
            Event::Text { text: "Peer".into() },
            Event::KeyPress { keycode:28,ascii:0,text:"\r".into(),modifiers:Modifiers::default(),repeat:false },
            Event::Text { text: "\r".into() },
            Event::KeyRelease { keycode:28,modifiers:Modifiers::default() },
        ];
        for (index, event) in events.into_iter().enumerate() {
            handle(&mut app, &mut menu, &Delivered { serial:index as u64 + 1,time_ns:1,clicks:0,event });
        }
        let dialog = app.session_dialog.as_ref().unwrap();
        assert_eq!(session_node(&app, "session-dialog").value["status"], "Enter a valid IPv4 address",
            "address={:?}, name={:?}", dialog.address(), dialog.name());
        assert_eq!(dialog.dialog.error(), Some("Enter a valid IPv4 address"), "the reason shows in the dialog");
        assert_eq!((dialog.address(), dialog.name()), ("bad address", "Peer"));
        assert!(session_node(&app, "session-name").flags.contains(&breengel::tree::Flag::Focused));
        assert!(app.session.is_none());
    }

    /// Escape gives up an image that is still being read, which then does not arrive. It does not
    /// stop a save.
    #[test]
    fn escape_gives_up_an_open_and_never_a_save() {
        let dir = std::env::temp_dir().join(format!("guskit-give-up-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drawing.png");
        let mut app = unsaved_app(path.clone()).0;
        let mut menu = menu();
        let mut escape = |app: &mut App| handle(app, &mut menu, &Delivered { serial: 1, time_ns: 1, clicks: 0,
            event: Event::KeyPress { keycode: 1, ascii: 27, text: "\u{1b}".into(), modifiers: Modifiers::default(), repeat: false } });
        app.save();
        app.start_file_io();
        escape(&mut app);
        assert!(app.file_busy(), "the save goes on");
        while app.file_busy() { app.settle(); std::thread::yield_now(); }
        assert_eq!(app.status_kind(), StatusKind::Success);
        app.stroke = Some(vec![(2, 2)]);
        app.finish_stroke();
        let digest = app.canvas().digest();
        app.open_file(path);
        assert_eq!((app.status(), app.status_kind()), ("Loading", StatusKind::Note));
        app.start_file_io();
        assert!(escape(&mut app) == Handled::Redraw && !app.file_busy());
        assert!(!app.settle() && app.canvas().digest() == digest && app.status().is_empty());
        app.open_file(dir.join("missing.png"));
        app.start_file_io();
        while app.file_busy() { app.settle(); std::thread::yield_now(); }
        assert_eq!(app.status_kind(), StatusKind::Error);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An app with a drawn-on image saved as `file`, its keys sent as bwm sends them, with the
    /// file worker driven to completion after each.
    fn unsaved_app(file: PathBuf) -> (App, MenuBar) {
        let image = Drawing::new(8, 8);
        let mut app = App { damage: None, window: (1600, 1200), layout: Layout::new(2, 1600, 1200), width:8,height:8,clean:image.state(),history:History::new(image),
            tool:0,widths:FIRST_WIDTHS,styles:Default::default(),hue:0,sat:0,val:0,stroke:None,aim:(0,0),polygon:None,selected_color:None,recent:[[0;3];8],
            sheet:None,pictures:sheet::Pictures::default(),confirm:None,quit:false,panel:Panel::new(&Layout::new(2, 1600, 1200)),file:Some(file),known:None,message:String::new(),picker:None,picking:Picking::default(),palette:None,controls:None,canvas_surface:None,session:None,joining:None,cursors:Cursors::default(),tree_stale:true,texture:0,living:Living::default(),shown:0,jiggle:Jiggle::default(),sounds:Sounds::default(),select:Select::default(),text:None,faces:Faces::default(),font:0,letters:3,session_dialog:None,file_io:file_io::State::default(),asking:None,picked:false,seen:None,keeper:Keeper::default(),group:None };
        app.history.push(painted(app.canvas(), |c| c.pencil(&[(1, 1)], [9, 9, 9])));
        (app, menu())
    }
    /// A key press with the text the compositor attaches: Command D's "d", Control D's 0x04.
    fn press(app: &mut App, menu: &mut MenuBar, keycode: u32, modifiers: Modifiers, text: &str) {
        let event = Delivered { serial:1, time_ns:1, clicks:0, event:Event::KeyPress { ascii:0, keycode, modifiers, text:text.into(), repeat:false } };
        handle(app, menu, &event);
        app.start_file_io();
        while app.file_busy() { app.poll_file_io(); std::thread::yield_now(); }
        app.settle_question();
    }

    /// DEV-650 (3): Escape is Cancel and keeps the window; Command D is Don't Save and quits
    /// without writing; Return is Save, which writes the file and then quits.
    #[test]
    fn unsaved_changes_answer_cancel_dont_save_and_save() {
        let dir = std::env::temp_dir().join(format!("guskit-unsaved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drawing.png");
        let command = Modifiers { logo: true, ..Modifiers::default() };
        let (mut app, mut menu) = unsaved_app(path.clone());
        app.request_quit();
        let asked = app.confirm.as_ref().expect("a dirty drawing asks before quitting");
        assert_eq!(asked.dialog.title(), "Save changes to \u{201c}drawing.png\u{201d}?");
        press(&mut app, &mut menu, 1, Modifiers::default(), "");
        assert!(app.confirm.is_none() && !app.quit, "Cancel keeps the drawing open");
        app.request_quit();
        press(&mut app, &mut menu, 32, command, "d");
        assert!(app.quit && !path.exists(), "Don't Save quits without writing");
        let (mut app, mut menu) = unsaved_app(path.clone());
        app.request_quit();
        press(&mut app, &mut menu, 28, Modifiers::default(), "");
        assert!(app.quit, "Save then quits");
        assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(!app.dirty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// DEV-678 (5): a new drawing nobody has touched closes with no question, and a name the
    /// person chose not to give is no error.
    #[test]
    fn an_untouched_new_drawing_and_a_cancelled_name_bring_no_complaint() {
        let command = Modifiers { logo: true, ..Modifiers::default() };
        let (mut app, mut menu) = unsaved_app(PathBuf::from("/nowhere/drawing.png"));
        app.action(NEW);
        press(&mut app, &mut menu, 32, command, "d");
        assert!(app.confirm.is_none() && app.file.is_none() && !app.dirty());
        app.history.push(painted(app.canvas(), |c| c.pencil(&[(1, 1)], [9, 9, 9])));
        app.request_quit();
        press(&mut app, &mut menu, 28, Modifiers::default(), "");
        assert!(app.picker.is_some(), "Save asks for a name");
        app.picker_event(PickerEvent::Cancel);
        let q = app.confirm.as_ref().expect("the question is back");
        assert!(q.shown() && q.dialog.error().is_none(), "{:?}", q.dialog.error());
        app.step(unsaved::Step::Dismiss);
        app.action(NEW);
        press(&mut app, &mut menu, 32, command, "d");
        app.request_quit();
        assert!(app.quit && app.confirm.is_none(), "an untouched new drawing closes at once");
    }

    /// Save over a file that holds another drawing asks. Cancel brings back the question that asked
    /// for the save, Return keeps both and goes on under the new name, and Replace keeps the old
    /// drawing among the versions.
    #[test]
    fn save_asks_before_it_replaces_another_drawing_and_keeps_both_by_default() {
        let dir = std::env::temp_dir().join(format!("guskit-save-asks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cat.png");
        std::fs::write(&path, b"theirs").unwrap();
        let plain = Modifiers::default();
        let command = Modifiers { logo: true, ..plain };
        let (mut app, mut menu) = unsaved_app(path.clone());
        app.request_quit();
        press(&mut app, &mut menu, 28, plain, "");
        let asked = |app: &App| app.asking.as_ref().map(|(d, _)| d.title().to_owned());
        assert_eq!(asked(&app).as_deref(), Some("\u{201c}cat.png\u{201d} already exists. Do you want to replace it?"));
        press(&mut app, &mut menu, 1, plain, "");
        assert!(asked(&app).is_none() && !app.quit && app.confirm.as_ref().is_some_and(|q| q.shown() && q.dialog.error().is_none()));
        press(&mut app, &mut menu, 1, plain, "");
        assert!(app.confirm.is_none(), "Cancel again keeps the drawing open");

        press(&mut app, &mut menu, 31, command, "s");
        press(&mut app, &mut menu, 28, plain, "");
        assert_eq!((app.file.as_deref(), app.status(), app.dirty()), (Some(dir.join("cat 2.png").as_path()), "Saved", false));
        assert_eq!(std::fs::read(&path).unwrap(), b"theirs");

        let (mut app, mut menu) = unsaved_app(path.clone());
        app.request_quit();
        press(&mut app, &mut menu, 28, plain, "");
        app.answer(DialogEvent::Chose(replace::REPLACE));
        app.start_file_io();
        while app.file_busy() { app.settle(); std::thread::yield_now(); }
        app.settle();
        assert!(app.quit, "the save it asked for is done: {}", app.status());
        let kept: Vec<_> = std::fs::read_dir(dir.join(versions::FOLDER)).unwrap().map(|e| std::fs::read(e.unwrap().path()).unwrap()).collect();
        assert_eq!(kept, [b"theirs"]);
        assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Save over the file this window opened or saved asks nothing while the file holds that, and
    /// keeps the opened drawing among the versions, once for each time it is opened. A file somebody
    /// else saved, another drawing's file, and somebody else's new drawing in a session ask.
    #[test]
    fn save_over_its_own_file_asks_nothing_and_keeps_the_opened_drawing_once() {
        let dir = std::env::temp_dir().join(format!("guskit-own-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (path, other) = (dir.join("cat.png"), dir.join("dog.png"));
        let finish = |app: &mut App| { app.start_file_io(); while app.file_busy() { app.settle(); std::thread::yield_now(); } };
        // Each stroke is a pixel no other has drawn.
        let mut drawn = 0;
        let mut draw = |app: &mut App| { drawn += 1; app.stroke = Some(vec![(drawn % 8, drawn / 8)]); app.finish_stroke(); };
        let save = |app: &mut App| { app.action(SAVE); finish(app); app.asking.is_none() && !app.dirty() };
        let names = |dir: &Path| { let mut n: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect(); n.sort(); n };
        let versions = || names(&dir.join(versions::FOLDER)).len();
        let holds = |path: &Path, app: &App| {
            let Ok(file_io::Completion::Opened { image, .. }) = file_io::Request::Open(path.into()).run() else { panic!("{path:?}") };
            image.state() == app.canvas().state()
        };

        let (mut app, _) = unsaved_app(path.clone());
        assert!(save(&mut app));
        for _ in 0..3 {
            draw(&mut app);
            assert!(save(&mut app), "a save over our own save asked");
            assert_eq!((names(&dir), holds(&path, &app)), (vec!["cat.png".to_owned()], true));
        }

        for opened in 1..3 {
            let before = std::fs::read(&path).unwrap();
            app.open_file(path.clone());
            finish(&mut app);
            assert!(save(&mut app), "the opened drawing, unchanged");
            assert_eq!(std::fs::read(&path).unwrap(), before);
            for _ in 0..2 {
                draw(&mut app);
                assert!(save(&mut app), "a save over the opened file asked");
                assert_eq!((versions(), names(&dir).len(), holds(&path, &app)), (opened, 2, true));
            }
            let kept: Vec<_> = names(&dir.join(versions::FOLDER)).iter().map(|n| std::fs::read(dir.join(versions::FOLDER).join(n)).unwrap()).collect();
            assert!(kept.contains(&before), "the opened drawing was not kept");
        }

        // Somebody else saves there; Cancel, and the next save asks again.
        let ours = std::fs::read(&path).unwrap();
        std::fs::write(&path, b"theirs").unwrap();
        draw(&mut app);
        for _ in 0..2 {
            assert!(!save(&mut app));
            app.answer(DialogEvent::Chose(replace::CANCEL));
        }
        assert_eq!((std::fs::read(&path).unwrap(), versions()), (b"theirs".to_vec(), 2));

        // Another drawing's file asks, also when it holds the bytes this one's file held.
        std::fs::write(&path, &ours).unwrap();
        std::fs::write(&other, &ours).unwrap();
        app.save_named(other.clone(), Over::Ask);
        finish(&mut app);
        assert!(app.asking.is_some() && std::fs::read(&other).unwrap() == ours);
        app.answer(DialogEvent::Chose(replace::CANCEL));
        assert!(save(&mut app), "its own file is as it was");

        // Somebody in the session begins a new drawing: the file holds the old one.
        let mut core = collab::Core::host("Host", app.canvas().clone());
        core.submit(DrawOp::Clear);
        core.submit_stroke(pen(&[(1, 5)], [0; 3]));
        app.attach_session(collab::session_fixture(core), true);
        app.keep_session();
        assert!(!save(&mut app), "the new drawing took the old one's file");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A drawing nobody saved has one file among the versions, written at once and then at most once
    /// a minute, and the last state of each drawing stays there. An empty canvas leaves nothing.
    #[test]
    fn unsaved_drawings_leave_their_last_state_among_the_versions() {
        let dir = std::env::temp_dir().join(format!("guskit-keeper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join(versions::FOLDER);
        let (mut app, _) = unsaved_app(PathBuf::from("/nowhere/cat.png"));
        app.keeper = Keeper::new(folder.clone());
        let finish = |app: &mut App| app.keeper.finish().unwrap();
        let states = || -> Vec<(String, [u8; 32])> {
            let mut found: Vec<_> = std::fs::read_dir(&folder).into_iter().flatten().map(|e| {
                let path = e.unwrap().path();
                let Ok(file_io::Completion::Opened { image, .. }) = file_io::Request::Open(path.clone()).run() else { panic!("{path:?}") };
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                (name.split(" (").next().unwrap().to_owned(), image.digest())
            }).collect();
            found.sort();
            found
        };
        let draw = |app: &mut App, y: i32| { app.stroke = Some(vec![(2, y)]); app.finish_stroke(); app.canvas().digest() };
        let first = app.canvas().digest();
        app.settle();
        finish(&mut app);
        assert_eq!(states(), [("cat".into(), first)], "the first unsaved change");
        let second = draw(&mut app, 3);
        app.settle();
        finish(&mut app);
        assert_eq!(states(), [("cat".into(), first)], "not again within the minute");
        app.action(NEW);
        app.answer(DialogEvent::Chose(libbui::widget::dialog::unsaved::DONT_SAVE));
        finish(&mut app);
        assert_eq!(states(), [("cat".into(), second)], "Don't Save leaves the last state in the same file");
        app.settle();
        app.perform(unsaved::Pending::New);
        finish(&mut app);
        assert_eq!(states().len(), 1, "an empty canvas leaves nothing");

        // Someone in the session begins a new drawing, which the others keep the old one of; then the
        // session ends.
        let pencil = |y| pen(&[(1, y)], [0; 3]);
        let mut core = collab::Core::host("Host", Drawing::new(8, 8));
        core.submit_stroke(pencil(5));
        let shared = core.model.canvas.digest();
        core.submit(DrawOp::Clear);
        core.submit_stroke(pencil(6));
        let last = core.model.canvas.digest();
        core.model.state = "disconnected";
        app.attach_session(collab::session_fixture(core), true);
        app.keep_session();
        finish(&mut app);
        let mut expected = vec![("Unsaved drawing".to_owned(), shared), ("Unsaved drawing".to_owned(), last), ("cat".to_owned(), second)];
        expected.sort();
        assert_eq!(states(), expected);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// White slime on white paper is a drawing, though its pixels are as white as the paper's. Its version
    /// goes on moving, also when the drawing's own file is of a kind that would flatten it.
    #[test]
    fn white_slime_on_white_paper_is_kept() {
        let dir = std::env::temp_dir().join(format!("guskit-white-slime-{}", std::process::id()));
        for (file, version) in [(None, "Unsaved drawing ("), (Some("cat.bmp"), "cat ("), (Some("cat.PNG"), "cat (")] {
            let _ = std::fs::remove_dir_all(&dir);
            let mut app = canvas_area_app(1);
            app.file = file.map(|name| dir.with_file_name(name));
            app.keeper = Keeper::new(dir.clone());
            let mut slime = app.canvas().canvas().clone();
            slime.shape(&canvas::shape::Shape::new(4, canvas::shape::Style::Filled, 1, &[(100, 100), (150, 100)]), canvas::textures::Paint { texture: 10, color: [255; 3] });
            app.drew(slime.into());
            app.request_quit();
            app.answer(DialogEvent::Chose(libbui::widget::dialog::unsaved::DONT_SAVE));
            app.keeper.finish().unwrap();
            let kept: Vec<_> = std::fs::read_dir(&dir).into_iter().flatten().map(|e| e.unwrap().path()).collect();
            assert!(app.quit && kept.len() == 1, "{kept:?}");
            let name = kept[0].file_name().unwrap().to_str().unwrap();
            assert!(name.starts_with(version) && name.ends_with(".png"), "{name}");
            let Ok(file_io::Completion::Opened { image, .. }) = file_io::Request::Open(kept[0].clone()).run() else { panic!("{kept:?}") };
            assert!(image.same(app.canvas()), "{name}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// DEV-650 (3): a save that fails keeps the window open, and the question shows why.
    #[test]
    fn a_failed_save_keeps_the_window_and_shows_the_reason() {
        let dir = std::env::temp_dir().join(format!("guskit-unsaved-fail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (mut app, mut menu) = unsaved_app(dir.join("missing/drawing.png"));
        app.request_quit();
        press(&mut app, &mut menu, 28, Modifiers::default(), "");
        assert!(!app.quit, "a failed save keeps the window");
        let q = app.confirm.as_ref().expect("the question stays");
        assert!(q.shown() && q.phase == unsaved::Phase::Asking);
        assert!(q.dialog.error().is_some_and(|e| e.contains("drawing.png")), "{:?}", q.dialog.error());
        // The question still answers: Control D, Don't Save on a PC keyboard, now quits.
        press(&mut app, &mut menu, 32, Modifiers { ctrl: true, ..Modifiers::default() }, "\u{4}");
        assert!(app.quit);
    }

    /// Join over unsaved edits asks first, and once joined the window no longer names its file;
    /// a close over the Host form asks too, and the question, not the form, takes Return.
    #[test]
    fn join_and_a_close_over_the_session_form_ask_and_the_question_takes_the_keys() {
        let dir = std::env::temp_dir().join(format!("guskit-join-ask-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drawing.png");
        let command = Modifiers { logo: true, ..Modifiers::default() };
        let (mut app, mut menu) = unsaved_app(path.clone());
        app.action(JOIN_SESSION);
        assert!(app.confirm.is_some() && app.session_dialog.is_none(), "Join asks before showing the host's drawing");
        press(&mut app, &mut menu, 1, Modifiers::default(), "");
        assert!(app.confirm.is_none() && app.session_dialog.is_none() && app.dirty(), "Cancel keeps the drawing");
        app.action(JOIN_SESSION);
        press(&mut app, &mut menu, 32, command, "d");
        assert!(app.session_dialog.as_ref().is_some_and(|d| d.dialog.title() == "Join a Session"), "Don't Save goes on to Join");
        app.attach_session(collab::session_fixture(collab::Core::join("Peer")), false);
        assert_eq!(app.file, None, "no Save writes the host's drawing over the window's file");

        let (mut app, mut menu) = unsaved_app(path.clone());
        app.action(HOST_SESSION);
        handle(&mut app, &mut menu, &Delivered { serial:1, time_ns:1, clicks:0, event:Event::CloseRequested });
        assert!(app.confirm.is_some() && app.session_dialog.is_none(), "the question takes the form's place");
        press(&mut app, &mut menu, 28, Modifiers::default(), "");
        assert!(app.quit && app.session.is_none(), "Return answered the question: Save, then quit");
        assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A picker that listed ~/Shared by the link itself would show the share as a file.
    #[test]
    fn picker_starts_at_home_and_lists_a_folder_link_as_a_folder() {
        let dir = std::env::temp_dir().join(format!("guskit-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("share")).unwrap();
        std::os::unix::fs::symlink(dir.join("share"), dir.join("home-Shared")).unwrap();
        std::os::unix::fs::symlink(dir.join("missing"), dir.join("dangling")).unwrap();
        assert_eq!(App::start_directory(None, Some(dir.clone().into())), dir);
        assert_eq!(App::start_directory(Some(Path::new("/elsewhere/a.png")), Some(dir.clone().into())), Path::new("/elsewhere"));
        assert_eq!(App::start_directory(Some(Path::new("a.png")), None), Path::new("."));
        let entries = breengel::folders::read(dir.as_os_str().as_bytes()).unwrap();
        let is_dir = |name: &[u8]| entries.iter().find(|e| e.name == name).map(|e| e.is_dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((is_dir(b"home-Shared"), is_dir(b"dangling")), (Some(true), Some(false)));
    }

    /// Save As through the window's own events, as bwm sends them: a key press, then its text.
    /// The name's stem is selected, so typing replaces it and keeps the extension; a name with a
    /// slash saves into that folder; an existing name asks first; another extension is refused.
    #[test]
    fn save_as_keeps_the_extension_asks_before_replacing_and_refuses_other_kinds() {
        let dir = std::env::temp_dir().join(format!("guskit-save-as-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let image = Drawing::new(8, 8);
        let mut app = App { damage: None, window: (4096, 4096), layout: smallest(1), width:8,height:8,clean:image.state(),history:History::new(image),
            tool:0,widths:FIRST_WIDTHS,styles:Default::default(),hue:0,sat:0,val:0,stroke:None,aim:(0,0),polygon:None,selected_color:None,recent:[[0;3];8],
            sheet:None,pictures:sheet::Pictures::default(),confirm:None,quit:false,panel:Panel::new(&smallest(1)),file:Some(dir.join("a.png")),known:None,message:String::new(),picker:None,picking:Picking::default(),palette:None,controls:None,canvas_surface:None,session:None,joining:None,cursors:Cursors::default(),tree_stale:true,texture:0,living:Living::default(),shown:0,jiggle:Jiggle::default(),sounds:Sounds::default(),select:Select::default(),text:None,faces:Faces::default(),font:0,letters:3,session_dialog:None,file_io:file_io::State::default(),asking:None,picked:false,seen:None,keeper:Keeper::default(),group:None };
        let mut menu = menu();
        // The main loop's work between events: the picker's folder reads, then the file write.
        let settle = |app: &mut App| {
            for _ in 0..2000 {
                app.poll_picker();
                if !app.picker.as_ref().is_some_and(FilePicker::loading) { break; }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            app.poll_picker();
            app.start_file_io();
            while app.file_busy() { app.poll_file_io(); std::thread::yield_now(); }
        };
        let key = |app: &mut App, menu: &mut MenuBar, keycode, text: &str, modifiers| {
            let press = Event::KeyPress { ascii: text.bytes().next().unwrap_or(0), keycode, modifiers, text: text.into(), repeat: false };
            handle(app, menu, &Delivered { serial:1, time_ns:1, clicks:0, event: press });
            if !text.is_empty() { handle(app, menu, &Delivered { serial:2, time_ns:1, clicks:0, event: Event::Text { text: text.into() } }); }
            settle(app);
        };
        let typed = |app: &mut App, menu: &mut MenuBar, text: &str| {
            handle(app, menu, &Delivered { serial:3, time_ns:1, clicks:0, event: Event::Text { text: text.into() } });
            settle(app);
        };
        let plain = Modifiers::default();
        let save_as = |app: &mut App, menu: &mut MenuBar| key(app, menu, 31, "\x13", Modifiers { ctrl:true, shift:true, ..Modifiers::default() });

        save_as(&mut app, &mut menu);
        assert_eq!(app.picker.as_ref().map(FilePicker::name), Some("a.png"), "Save As offers the drawing's name");
        typed(&mut app, &mut menu, "sub/b");
        key(&mut app, &mut menu, 28, "\r", plain);
        let saved = dir.join("sub/b.png");
        assert!(app.picker.is_none(), "{:?}", app.picker.as_ref().and_then(FilePicker::error));
        assert!(std::fs::read(&saved).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!((app.file.as_ref(), app.message.as_str()), (Some(&saved), "Saved"));

        // Save As again starts in the folder last used; the same name asks, and Escape answers Cancel.
        std::fs::write(&saved, b"keep").unwrap();
        save_as(&mut app, &mut menu);
        assert_eq!(app.picker.as_ref().map(FilePicker::name), Some("b.png"));
        key(&mut app, &mut menu, 28, "\r", plain);
        assert!(app.picker.as_ref().is_some_and(FilePicker::asking), "an existing name asks before replacing it");
        key(&mut app, &mut menu, 1, "\x1b", plain);
        assert!(app.picker.as_ref().is_some_and(|p| !p.asking()), "Cancel keeps the picker open");
        assert_eq!(std::fs::read(&saved).unwrap(), b"keep");

        // A Command chord's letter is not typed into the name; another extension is refused.
        key(&mut app, &mut menu, 30, "a", Modifiers { logo:true, ..Modifiers::default() });
        typed(&mut app, &mut menu, "bad.txt");
        assert_eq!(app.picker.as_ref().map(FilePicker::name), Some("bad.txt"), "Command A selects the whole name");
        key(&mut app, &mut menu, 28, "\r", plain);
        assert!(app.picker.as_ref().and_then(FilePicker::error).is_some_and(|e| e.contains(".png")));
        key(&mut app, &mut menu, 1, "\x1b", plain);
        assert!(app.picker.is_none());
        assert!(!dir.join("bad.txt").exists() && !dir.join("sub/bad.txt").exists());
        assert_eq!(app.file.as_ref(), Some(&saved));

        // A file made after the picker listed the folder is kept: the save finds it, and the
        // picker comes back there and asks. Cancel keeps the file; Replace writes over it.
        save_as(&mut app, &mut menu);
        let late = dir.join("sub/c.png");
        std::fs::write(&late, b"other").unwrap();
        typed(&mut app, &mut menu, "c");
        key(&mut app, &mut menu, 28, "\r", plain);
        assert!(app.picker.as_ref().is_some_and(FilePicker::asking), "a file the listing missed asks before replacing it");
        assert_eq!(app.picker.as_ref().map(|p| (p.folder(), p.name())), Some((dir.join("sub").as_os_str().as_bytes(), "c.png")));
        assert_eq!(std::fs::read(&late).unwrap(), b"other");
        key(&mut app, &mut menu, 1, "\x1b", plain);
        assert!(app.picker.as_ref().is_some_and(|p| !p.asking()), "Cancel keeps the picker open");
        assert_eq!(std::fs::read(&late).unwrap(), b"other");
        app.picker_event(PickerEvent::Replace(late.clone().into_os_string().into_vec()));
        settle(&mut app);
        assert!(std::fs::read(&late).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"), "Replace writes over it");
        assert_eq!(app.file.as_ref(), Some(&late));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn escape_closes_the_colour_popover_and_a_tool_s_key_leaves_it_open() {
        let mut app = canvas_area_app(2);
        let (well, mut pointer) = (centre(app.layout.well), Pointer::new());
        pointer.click(&mut app, well);
        let mut key = |app: &mut App, keycode, ascii| pointer.send(app, Event::KeyPress { keycode, ascii, text: (ascii as char).to_string(), modifiers: Modifiers::default(), repeat: false });
        key(&mut app, 48, b'b');
        assert!(app.panel.is_open() && app.tool == 1);
        key(&mut app, 1, 0x1b);
        assert!(!app.panel.is_open());
    }

    #[test]
    fn a_texture_s_swatch_chooses_it_and_leaves_the_tool_and_the_color_alone() {
        let mut app = canvas_area_app(2);
        let (l, mut pointer) = (app.layout, Pointer::new());
        (app.tool, app.selected_color) = (3, Some([40, 90, 200]));
        for (i, texture) in TEXTURES.iter().enumerate().rev() {
            pointer.click(&mut app, centre(l.texture_well));
            assert!(app.panel.shows(Well::Texture));
            pointer.click(&mut app, centre(l.textures[i]));
            assert_eq!((app.texture, app.tool, app.color(), app.panel.is_open()), (i as u8, 3, [40, 90, 200], false), "{}", texture.name);
        }
        app.texture = 10;
        // The next press draws with it, and the drawing is one to save.
        for (pressed, at) in [(true, (20, 20)), (false, (60, 50))] {
            let (x, y) = (l.canvas_x + at.0 * l.scale, l.canvas_y + at.1 * l.scale);
            pointer.button(&mut app, pressed, (x, y));
        }
        assert_eq!(app.canvas().materials().map(|m| m.iter().filter(|&&m| m != 0).count()), Some(41 * 31));
        assert!(app.dirty() && app.undo_depth() == 1);
    }

    #[test]
    fn passive_events_acknowledge_without_repainting_and_strokes_still_preview() {
        let image = Drawing::new(200, 120);
        let mut app = App { damage: None, window: (4096, 4096), layout: smallest(1), width:200,height:120,clean:image.state(),history:History::new(image),
            tool:0,widths:FIRST_WIDTHS,styles:Default::default(),hue:0,sat:0,val:0,stroke:None,aim:(0,0),polygon:None,selected_color:None,recent:[[0;3];8],
            sheet:None,pictures:sheet::Pictures::default(),confirm:None,quit:false,panel:Panel::new(&smallest(1)),file:None,known:None,message:String::new(),picker:None,picking:Picking::default(),palette:None,controls:None,canvas_surface:None,session:None,joining:None,cursors:Cursors::default(),tree_stale:true,texture:0,living:Living::default(),shown:0,jiggle:Jiggle::default(),sounds:Sounds::default(),select:Select::default(),text:None,faces:Faces::default(),font:0,letters:3,session_dialog:None,file_io:file_io::State::default(),asking:None,picked:false,seen:None,keeper:Keeper::default(),group:None };
        let mut menu = menu();
        let l = app.layout;
        let (x, y) = (l.canvas_x + 20, l.canvas_y + 10);
        let (status, canvas) = (l.status, l.canvas(200, 120));
        let whole = union(Clip::new(status.x,status.y,status.w,status.h), Clip::new(canvas.x-l.line,canvas.y-l.line,canvas.w+2*l.line,canvas.h+2*l.line));
        let mut redraw = false;
        let mut event = Delivered { serial:1,time_ns:1,clicks:0,
            event:Event::KeyRelease { keycode:25,modifiers:Modifiers::default() } };
        assert_eq!(dispatch_input(&mut app, &mut menu, &event, &mut redraw), Handled::NoChange);
        event.event = Event::Text { text:"p".into() };
        assert_eq!(dispatch_input(&mut app, &mut menu, &event, &mut redraw), Handled::NoChange);
        event.event = Event::MouseMove { x,y };
        assert_eq!(dispatch_input(&mut app, &mut menu, &event, &mut redraw), Handled::NoChange);
        event.event = Event::MouseButton { button:breengel::buttons::LEFT,pressed:true,x,y };
        assert_eq!(dispatch_input(&mut app, &mut menu, &event, &mut redraw), Handled::Redraw);
        assert!(redraw);
        assert_eq!(app.damage, Some(whole), "press redraws the uncached canvas and status");
        redraw = false;
        event.event = Event::MouseMove { x:x+20,y };
        assert_eq!(dispatch_input(&mut app, &mut menu, &event, &mut redraw), Handled::Redraw);
        assert_eq!(app.damage, Some(Clip::new(x,y,21,1)), "motion damage is the union of the old and new preview");
        assert_eq!(app.undo_depth(), 0, "preview must not commit the stroke");
        event.event = Event::MouseButton { button:breengel::buttons::LEFT,pressed:false,x:x+20,y };
        assert_eq!(dispatch_input(&mut app, &mut menu, &event, &mut redraw), Handled::Redraw);
        assert!(redraw);
        assert_eq!(app.damage, Some(whole), "release redraws the uncached canvas and status");
        assert_eq!(app.undo_depth(), 1);
    }
}
