//! The file browser: the part the file picker and the file manager both wrap (ruling DEV-652).
//!
//! It draws and handles, inside its rectangle: a sidebar of places, a path bar whose parts
//! can be clicked, column headings that sort, and a tree of the shown folder with disclosure
//! triangles, open and closed folder icons, icons by kind, and Name, Size and Modified
//! columns. It keeps the selection (one item, or several), scrolls with the wheel and a thumb
//! and keeps the cursor in view, jumps to a name as it is typed, hides hidden files until
//! Command Shift period, and opens a "Go to" field on Command K (or Control K) whose Tab
//! completes. Folders it has not read show a loading row, and one that failed shows the error
//! in its row.
//!
//! # What a shell does
//!
//! ```text
//! let mut browser = FileBrowser::new(rect, places, home, start, Choose::One, theme);
//! let mut reader = breengel::folders::Reader::new();   // reads folders on worker threads
//! loop {
//!     if browser.exchange(&mut reader) { redraw }      // hand out reads, take in listings
//!     match event {                                    // route input to the browser
//!         key        => browser.key(&key_input),      // typed text once: from Text, not KeyPress too
//!         left mouse => browser.pointer(&input, held),
//!         right down => browser.secondary(x, y),
//!         wheel      => browser.wheel(delta_y),
//!     }                                                // each returns an `Event`
//!     if browser.take_redraw() { browser.draw(fb, theme) }
//!     // While `browser.loading()`, wake on a short timer so a listing shows when it lands.
//! }
//! ```
//!
//! The browser asks for folders through [`FolderSource`] rather than reading them; the
//! shell's source reads them off the drawing thread (breengel's `folders::Reader` is the one
//! Breenix apps use), so a slow or lost share holds its own row, not the window. After a change on
//! disk the shell calls [`FileBrowser::refresh`].
//!
//! # What it reports
//!
//! [`Event`] says what the shell must act on: a new folder shown (`Navigated`), the
//! selection changed, files opened (double-click, Return, Command O or Command Down; a folder
//! opens in place instead), a row action from its shortcut (`Action`: Copy, Cut, Paste, Move
//! to Trash, Get Info, New Folder, Rename), a right-click (`ContextMenu`), a name edited in
//! place (`Renamed`, after [`FileBrowser::begin_rename`]), or Escape with no field of its own
//! open (`Cancel`). Keys it does not use come back as `Unhandled`, so the shell can give them to
//! its own controls.
//!
//! # What the shell decides
//!
//! Places ([`Place`]), the first folder, one or several selected ([`Choose`]), which files
//! are dimmed and cannot be opened ([`FileBrowser::set_filter`]), and the clock the Modified
//! column reads dates against ([`FileBrowser::set_clock`]).

pub mod format;
pub mod icons;
pub mod model;
pub mod path;
mod draw;
pub(crate) use draw::fit;

use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::vec::Vec;

use libgfx::surface::Surface as FrameBuf;

pub use model::{Column, Entry, Kind, Sort};
use model::{Listing, Model, RowKind};

use crate::input::{InputState, Key, KeyInput};
use crate::rect::Rect;
use crate::shortcut::{self, Shortcut};
use crate::theme::Theme;
use crate::widget::text_field::TextField;

/// One finished folder read: the folder and its entries, or why it could not be read.
pub type Answer = (Vec<u8>, Result<Vec<Entry>, Vec<u8>>);

/// The shell's test for files it can open (`FileBrowser::set_filter`).
pub type Filter = Box<dyn Fn(&Entry) -> bool>;

/// Reads folders for a browser, off the thread that draws.
pub trait FolderSource {
    /// Start reading `path`. A source may answer requests in any order.
    fn request(&mut self, path: &[u8]);
    /// One finished read: the folder and its entries, or a message saying why it could not be
    /// read.
    fn poll(&mut self) -> Option<Answer>;
}

/// A sidebar place's icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceIcon {
    Home,
    Shared,
    Computer,
    Folder,
    Trash,
}

/// A place in the sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub name: Vec<u8>,
    pub path: Vec<u8>,
    pub icon: PlaceIcon,
}

impl Place {
    pub fn new(name: &[u8], path: &[u8], icon: PlaceIcon) -> Self {
        Self { name: name.to_vec(), path: path.to_vec(), icon }
    }
}

/// How many items can be selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choose {
    One,
    /// Command-click adds or removes one, Shift extends a range, Command A selects the shown rows.
    Many,
}

/// The modifier keys held with a click. Breengel's mouse events do not carry them, so the shell
/// passes what its key events last said.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Held {
    pub shift: bool,
    /// Command, or Control on a PC keyboard.
    pub primary: bool,
}

/// A row action asked for by its shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Command C.
    Copy,
    /// Command X.
    Cut,
    /// Command V; the paths are the folder to paste into.
    Paste,
    /// Command Backspace or Command Delete.
    Trash,
    /// Command I.
    Info,
    /// Command Shift N; the paths are the folder to make it in.
    NewFolder,
    /// Command D.
    Duplicate,
}

/// What a call reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// No action for the shell; [`FileBrowser::take_redraw`] says whether to draw.
    None,
    /// A key the browser does not use.
    Unhandled,
    /// The browser shows this folder now.
    Navigated(Vec<u8>),
    /// The selection changed.
    SelectionChanged,
    /// These files were opened. A folder opens in place instead.
    Open(Vec<Vec<u8>>),
    /// A row action on these paths.
    Action(Action, Vec<Vec<u8>>),
    /// A right-click at logical (`x`, `y`), on these selected paths (empty off the rows).
    ContextMenu { paths: Vec<Vec<u8>>, x: i32, y: i32 },
    /// An in-place rename was confirmed: `from` should become `to` (in the same folder).
    Renamed { from: Vec<u8>, to: Vec<u8> },
    /// Escape while the Go to and rename fields are closed.
    Cancel,
}

/// The "Go to" field over the browser.
struct GoTo {
    field: TextField,
    /// The listed completions and the one picked with the arrows.
    choices: Vec<Vec<u8>>,
    picked: Option<usize>,
    error: Option<Vec<u8>>,
    /// The last key was a Tab that could not complete further.
    tabbed: bool,
    /// A Tab or Return waiting for this folder's listing.
    waiting: Option<(Vec<u8>, Pending)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    Tab,
    Go,
}

/// A name being edited in place.
struct Rename {
    path: Vec<u8>,
    field: TextField,
}

/// The parts of the browser's rectangle, in logical units.
#[derive(Clone, Copy)]
struct Layout {
    sidebar: Rect,
    bar: Rect,
    header: Rect,
    list: Rect,
    row_h: i32,
    indent: i32,
    icon: i32,
    size_w: i32,
    date_w: i32,
}

/// The shared file browser (see the module's documentation).
pub struct FileBrowser {
    rect: Rect,
    theme: Theme,
    layout: Layout,
    places: Vec<Place>,
    home: Vec<u8>,
    root: Vec<u8>,
    model: Model,
    choose: Choose,
    selection: BTreeSet<Vec<u8>>,
    cursor: Option<Vec<u8>>,
    anchor: Option<Vec<u8>>,
    /// Logical pixels scrolled from the first row.
    scroll: i32,
    hover: Hover,
    thumb_drag: Option<i32>,
    last_click: Option<(Vec<u8>, u64, i32, i32)>,
    typed: (Vec<u8>, u64),
    now_ms: u64,
    goto: Option<GoTo>,
    rename: Option<Rename>,
    filter: Option<Filter>,
    focused: bool,
    clock: (i64, i64),
    redraw: bool,
    /// Room the shell keeps at the path bar's left and right for its own controls.
    bar_room: (i32, i32),
}

/// What the pointer is over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Hover {
    #[default]
    Nothing,
    Place(usize),
    Part(usize),
    Column(Column),
    Row(usize),
    Thumb,
    Choice(usize),
}

/// How long typed letters keep adding to one name to jump to.
const TYPE_PAUSE_MS: u64 = 1000;
const GO: Shortcut = Shortcut::cmd(b'k');
const HIDDEN: Shortcut = Shortcut::cmd_shift(b'.');

impl FileBrowser {
    /// A browser in `rect` showing `start` (home if empty), with `places` in its sidebar.
    pub fn new(rect: Rect, places: Vec<Place>, home: &[u8], start: &[u8], choose: Choose, theme: &Theme) -> Self {
        let mut b = Self {
            rect,
            theme: *theme,
            layout: Layout {
                sidebar: rect,
                bar: rect,
                header: rect,
                list: rect,
                row_h: 1,
                indent: 0,
                icon: 0,
                size_w: 0,
                date_w: 0,
            },
            places,
            home: home.to_vec(),
            root: Vec::new(),
            model: Model::default(),
            choose,
            selection: BTreeSet::new(),
            cursor: None,
            anchor: None,
            scroll: 0,
            hover: Hover::Nothing,
            thumb_drag: None,
            last_click: None,
            typed: (Vec::new(), 0),
            now_ms: 0,
            goto: None,
            rename: None,
            filter: None,
            focused: true,
            clock: (0, 0),
            redraw: true,
            bar_room: (0, 0),
        };
        b.lay_out();
        let start = if start.is_empty() { home.to_vec() } else { path::resolve(start, home, home) };
        b.show(&start);
        b
    }

    // ---- What the shell reads and sets ----

    /// The folder shown.
    pub fn folder(&self) -> &[u8] {
        &self.root
    }

    /// The selected paths, in path order.
    pub fn selection(&self) -> Vec<Vec<u8>> {
        self.selection.iter().cloned().collect()
    }

    /// The selected entries the browser has listed.
    pub fn selected_entries(&self) -> Vec<&Entry> {
        self.selection.iter().filter_map(|p| self.entry_at(p)).collect()
    }

    /// The entry at `path`, if its folder has been read.
    pub fn entry_at(&self, full: &[u8]) -> Option<&Entry> {
        let (dir, name) = path::split(full);
        match self.model.listing(dir)? {
            Listing::Loaded(entries) => entries.iter().find(|e| e.name == name),
            _ => None,
        }
    }

    /// The listing of a folder the browser has read.
    pub fn listing(&self, folder: &[u8]) -> Option<Result<&[Entry], &[u8]>> {
        match self.model.listing(folder)? {
            Listing::Loaded(entries) => Some(Ok(entries)),
            Listing::Failed(message) => Some(Err(message)),
            Listing::Loading => None,
        }
    }

    pub fn places(&self) -> &[Place] {
        &self.places
    }

    pub fn set_places(&mut self, places: Vec<Place>) {
        if self.places != places {
            self.places = places;
            self.relayout();
        }
    }

    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Move or resize the browser, or draw it in another look.
    pub fn set_rect(&mut self, rect: Rect, theme: &Theme) {
        self.rect = rect;
        self.theme = *theme;
        self.lay_out();
        if let Some(r) = &mut self.rename {
            r.field.set_theme(theme);
        }
        self.clamp_scroll();
        self.relayout();
    }

    /// Show the folder `path`, clearing the selection.
    pub fn show(&mut self, folder: &[u8]) {
        self.root = folder.to_vec();
        self.model.want(folder);
        self.selection.clear();
        self.cursor = None;
        self.anchor = None;
        self.scroll = 0;
        self.last_click = None;
        self.rename = None;
        self.rebuild();
    }

    /// Show the folder holding `full` and select it there once listed.
    pub fn reveal(&mut self, full: &[u8]) {
        let (dir, _) = path::split(full);
        let dir = if dir.is_empty() { b"/".to_vec() } else { dir.to_vec() };
        self.show(&dir);
        self.select_only(full);
    }

    /// Select only `full`, if the tree shows it, and scroll it into view.
    pub fn select_only(&mut self, full: &[u8]) {
        self.selection.clear();
        self.selection.insert(full.to_vec());
        self.cursor = Some(full.to_vec());
        self.anchor = Some(full.to_vec());
        self.keep_in_view();
        self.touch();
    }

    /// Files for which `keep` is false are drawn dimmed and cannot be selected or opened
    /// (folders still can). Without a filter each file shows plainly.
    pub fn set_filter(&mut self, keep: Option<Filter>) {
        self.filter = keep;
        self.touch();
    }

    /// Whether `entry` passes the shell's filter.
    pub fn allowed(&self, entry: &Entry) -> bool {
        entry.is_dir || self.filter.as_ref().is_none_or(|keep| keep(entry))
    }

    /// The time now and the local offset east of UTC, both in seconds, for the Modified column.
    pub fn set_clock(&mut self, now: i64, offset: i64) {
        if self.clock != (now, offset) {
            self.clock = (now, offset);
            self.touch();
        }
    }

    /// Whether the browser has keyboard focus (its selection draws in the accent).
    pub fn set_focused(&mut self, focused: bool) {
        if self.focused != focused {
            self.focused = focused;
            self.touch();
        }
    }

    pub fn show_hidden(&self) -> bool {
        self.model.show_hidden
    }

    pub fn set_show_hidden(&mut self, on: bool) {
        if self.model.show_hidden != on {
            self.model.show_hidden = on;
            if !on {
                self.selection.retain(|p| !model::hidden(path::split(p).1));
            }
            self.rebuild();
        }
    }

    pub fn sort(&self) -> Sort {
        self.model.sort
    }

    pub fn set_sort(&mut self, sort: Sort) {
        if self.model.sort != sort {
            self.model.set_sort(sort);
            self.rebuild();
            self.keep_in_view();
        }
    }

    /// Whether any folder is being read: the shell should wake soon to take its listing.
    pub fn loading(&self) -> bool {
        self.model.rows.iter().any(|r| r.kind == RowKind::Loading)
            || self.model.refreshing()
            || self.goto.as_ref().is_some_and(|g| g.waiting.is_some())
    }

    /// Read again the folders shown, keeping what they showed until the new listings land.
    pub fn refresh(&mut self) {
        self.model.refresh_all();
    }

    /// Whether the last calls changed what the browser draws; clears the flag.
    pub fn take_redraw(&mut self) -> bool {
        core::mem::take(&mut self.redraw)
    }

    /// Whether the "Go to" field is open.
    pub fn going_to(&self) -> bool {
        self.goto.is_some()
    }

    /// Open the "Go to" field, as Command K does.
    pub fn open_go_to(&mut self) {
        let mut field = TextField::new(Rect::new(0, 0, 0, 0), 4096);
        field.set_theme(&self.theme);
        field.set_focused(true);
        self.goto = Some(GoTo { field, choices: Vec::new(), picked: None, error: None, tabbed: false, waiting: None });
        self.lay_out();
        self.relayout();
    }

    /// Edit `full`'s name in its row; Return reports `Renamed`, Escape gives up. The name is
    /// selected without its extension.
    pub fn begin_rename(&mut self, full: &[u8]) {
        let Some(row) = self.model.find(full) else { return };
        self.select_only(full);
        let name = path::split(full).1;
        // The field fits the name with room to type, not the whole column.
        let mut cell = self.name_cell(row);
        cell.w = cell.w.min((crate::text::text_width_at(name, self.theme.text.body, &self.theme) + 64).max(240));
        let mut field = TextField::new(cell, 1024);
        field.set_theme(&self.theme);
        field.insert_str(&alloc::string::String::from_utf8_lossy(name));
        let stem = match name.iter().rposition(|&b| b == b'.') {
            Some(i) if i > 0 => &name[..i],
            _ => name,
        };
        let chars = alloc::string::String::from_utf8_lossy(stem).chars().count();
        field.select(0, chars);
        field.set_focused(true);
        self.rename = Some(Rename { path: full.to_vec(), field });
        self.touch();
    }

    /// Select those of `paths` the tree shows (several only in a many-item browser), the first
    /// becoming the cursor and kept in view: what a shell does after a paste or a move.
    pub fn select_paths(&mut self, paths: &[Vec<u8>]) {
        let shown: Vec<Vec<u8>> = paths.iter().filter(|p| self.model.find(p).is_some()).cloned().collect();
        let Some(first) = shown.first().cloned() else { return };
        if self.choose == Choose::One {
            return self.select_only(&first);
        }
        self.selection = shown.into_iter().collect();
        self.cursor = Some(first.clone());
        self.anchor = Some(first);
        self.keep_in_view();
        self.touch();
    }

    /// Whether a name is being edited in place.
    pub fn renaming(&self) -> bool {
        self.rename.is_some()
    }

    // ---- For a shell's own controls and drag and drop ----

    /// Keep `lead` units at the path bar's left and `trail` at its right for the shell's own
    /// controls (a file manager's Back and Forward, and its toolbar buttons). The path's parts
    /// fit between them.
    pub fn set_bar_room(&mut self, lead: i32, trail: i32) {
        if self.bar_room != (lead, trail) {
            self.bar_room = (lead, trail);
            self.relayout();
        }
    }

    /// The path bar's rectangle, the row the shell's toolbar controls share.
    pub fn bar_rect(&self) -> Rect {
        self.layout.bar
    }

    /// The rows' rectangle (for a drag's edge scrolling).
    pub fn list_rect(&self) -> Rect {
        self.layout.list
    }

    /// Scroll the rows by `dy` logical units (positive shows later rows).
    pub fn scroll_by(&mut self, dy: i32) {
        let before = self.scroll;
        self.scroll += dy;
        self.clamp_scroll();
        if self.scroll != before {
            self.rename = None;
            self.relayout();
        }
    }

    /// The path of the entry whose row is at logical (`x`, `y`).
    pub fn path_at(&self, x: i32, y: i32) -> Option<Vec<u8>> {
        match self.hit(x, y) {
            Hover::Row(r) => self.row_path(r),
            _ => None,
        }
    }

    /// The folder a drop at logical (`x`, `y`) would go into, and the rectangle to mark: a
    /// folder's row, a place in the sidebar, or the shown folder for the rows' empty space.
    pub fn drop_target_at(&self, x: i32, y: i32) -> Option<(Vec<u8>, Rect)> {
        if self.goto.is_some() {
            return None;
        }
        match self.hit(x, y) {
            Hover::Row(r) => {
                let entry = self.model.entry(&self.model.rows[r])?;
                if !entry.is_dir {
                    return None;
                }
                let inset = self.theme.space.s;
                let row = self.row_rect(r);
                Some((self.row_path(r)?, Rect::new(row.x + inset, row.y, row.w - 2 * inset, row.h)))
            }
            Hover::Place(i) => Some((self.places[i].path.clone(), self.place_rects()[i])),
            Hover::Nothing if self.layout.list.contains(x, y) => Some((self.root.clone(), self.layout.list)),
            _ => None,
        }
    }

    // ---- Folder reading ----

    /// Hand the source the folders asked for and take in what it has read. Returns whether the
    /// browser changed.
    pub fn exchange(&mut self, source: &mut dyn FolderSource) -> bool {
        for p in self.model.take_requests() {
            source.request(&p);
        }
        let mut changed = false;
        while let Some((folder, listing)) = source.poll() {
            self.deliver(&folder, listing);
            changed = true;
        }
        changed
    }

    /// Take in one folder's listing (what `exchange` does for each read).
    pub fn deliver(&mut self, folder: &[u8], listing: Result<Vec<Entry>, Vec<u8>>) {
        self.model.deliver(folder, listing);
        self.rebuild();
        if let Some(cursor) = &self.cursor {
            if self.model.find(cursor).is_some() {
                self.keep_in_view();
            }
        }
        let waiting = self.goto.as_ref().and_then(|g| g.waiting.clone());
        if let Some((dir, pending)) = waiting {
            if self.model.listing(&dir).is_some_and(|l| !matches!(l, Listing::Loading)) {
                if let Some(g) = &mut self.goto {
                    g.waiting = None;
                }
                match pending {
                    Pending::Tab => self.complete(),
                    Pending::Go => {
                        self.go();
                    }
                }
            }
        }
    }

    /// The folders asked for since the last call, for a shell that feeds `deliver` itself.
    pub fn take_requests(&mut self) -> Vec<Vec<u8>> {
        self.model.take_requests()
    }

    // ---- Input ----

    /// The wheel: `delta_y` steps, positive scrolling up, three rows a step.
    pub fn wheel(&mut self, delta_y: i32) -> Event {
        let before = self.scroll;
        self.scroll -= delta_y * 3 * self.layout.row_h;
        self.clamp_scroll();
        if self.scroll != before {
            self.rename = None;
            self.relayout();
        }
        Event::None
    }

    /// A key press (or typed text, as a `Char` key).
    pub fn key(&mut self, input: &KeyInput<'_>) -> Event {
        if self.rename.is_some() {
            return self.rename_key(input);
        }
        if self.goto.is_some() {
            return self.goto_key(input);
        }
        if GO.matches(input) {
            self.open_go_to();
            return Event::None;
        }
        if HIDDEN.matches(input) {
            let on = !self.model.show_hidden;
            self.set_show_hidden(on);
            return Event::None;
        }
        if input.primary() {
            return self.command(input);
        }
        match input.key {
            Key::Up | Key::Down | Key::Home | Key::End | Key::PageUp | Key::PageDown => self.step(input),
            Key::Right => self.right(),
            Key::Left => self.left(),
            Key::Enter => self.activate(),
            Key::Escape => Event::Cancel,
            Key::Char | Key::Space if shortcut::types_text(input) && !input.text.is_empty() && !input.alt => {
                self.type_to_jump(input.text.as_bytes())
            }
            _ => Event::Unhandled,
        }
    }

    /// Command (or Control) and a key.
    fn command(&mut self, input: &KeyInput<'_>) -> Event {
        let sel = self.selection();
        let here = || alloc::vec![self.root.clone()];
        let action = |a: Action, paths: Vec<Vec<u8>>| if paths.is_empty() { Event::None } else { Event::Action(a, paths) };
        match input.key {
            Key::Up => return self.up_a_folder(),
            Key::Down => return self.activate(),
            Key::Backspace | Key::Delete => return action(Action::Trash, sel),
            _ => {}
        }
        let Some(letter) = shortcut::typed(input) else { return Event::Unhandled };
        match (letter, input.shift) {
            (b'a', false) if self.choose == Choose::Many => {
                self.selection = self.entry_rows().filter_map(|r| self.model.row_path(&self.model.rows[r])).collect();
                self.touch();
                Event::SelectionChanged
            }
            (b'o', false) => self.activate(),
            (b'c', false) => action(Action::Copy, sel),
            (b'x', false) => action(Action::Cut, sel),
            (b'v', false) => Event::Action(Action::Paste, here()),
            (b'i', false) => action(Action::Info, sel),
            (b'd', false) => action(Action::Duplicate, sel),
            (b'n', true) => Event::Action(Action::NewFolder, here()),
            (b'r', false) => {
                self.refresh();
                Event::None
            }
            _ => Event::Unhandled,
        }
    }

    /// The left button: `input` with the modifiers `held` with it.
    pub fn pointer(&mut self, input: &InputState, held: Held) -> Event {
        self.now_ms = input.time_ms;
        let (x, y) = (input.mouse_x, input.mouse_y);
        if let Some(anchor) = self.thumb_drag {
            if input.mouse_down {
                self.drag_thumb(y - anchor);
                return Event::None;
            }
            self.thumb_drag = None;
            self.touch();
        }
        let hover = self.hit(x, y);
        if hover != self.hover {
            self.hover = hover;
            self.touch();
        }
        if let Some(r) = &mut self.rename {
            if input.mouse_pressed && !r.field.rect.contains(x, y) {
                return self.finish_rename();
            }
            r.field.update(input);
            if r.field.last_update_redraw() {
                self.touch();
            }
            return Event::None;
        }
        if let Some(g) = &mut self.goto {
            g.field.update(input);
            // The field keeps the keyboard while the panel is open.
            g.field.set_focused(true);
            if g.field.last_update_redraw() {
                self.redraw = true;
            }
            if input.mouse_pressed {
                if let Hover::Choice(i) = hover {
                    self.take_choice(i);
                } else if !self.goto_panel().contains(x, y) {
                    self.close_go_to();
                }
            }
            return Event::None;
        }
        if !input.mouse_pressed {
            return Event::None;
        }
        match hover {
            Hover::Place(i) => {
                let p = self.places[i].path.clone();
                self.navigate(&p)
            }
            Hover::Part(i) => {
                let target = path::parts(&self.root).get(i).map(|(_, p)| p.to_vec());
                match target {
                    Some(t) if t != self.root => self.navigate(&t),
                    _ => Event::None,
                }
            }
            Hover::Column(c) => {
                let s = self.model.sort;
                let ascending = if s.column == c { !s.ascending } else { c == Column::Name };
                self.set_sort(Sort { column: c, ascending });
                Event::None
            }
            Hover::Thumb => {
                let thumb = self.thumb();
                self.thumb_drag = Some(y - thumb.y);
                self.touch();
                Event::None
            }
            Hover::Row(r) => self.click_row(r, input, held),
            Hover::Nothing if self.layout.list.contains(x, y) => {
                let track = self.track();
                if self.content_h() > self.layout.list.h && track.contains(x, y) {
                    let page = self.layout.list.h - self.layout.row_h;
                    self.scroll += if y < self.thumb().y { -page } else { page };
                    self.clamp_scroll();
                    self.relayout();
                    return Event::None;
                }
                if self.selection.is_empty() {
                    return Event::None;
                }
                self.selection.clear();
                self.touch();
                Event::SelectionChanged
            }
            _ => Event::None,
        }
    }

    /// The right button pressed at logical (`x`, `y`): the row under it is selected (alone,
    /// unless it already was) and the shell gets `ContextMenu`.
    pub fn secondary(&mut self, x: i32, y: i32) -> Event {
        if self.goto.is_some() || self.rename.is_some() {
            return Event::None;
        }
        match self.hit(x, y) {
            Hover::Row(r) => {
                if let Some(p) = self.model.row_path(&self.model.rows[r]) {
                    if !self.selection.contains(&p) {
                        self.select_only(&p);
                    }
                }
            }
            _ if self.layout.list.contains(x, y) => {
                self.selection.clear();
                self.touch();
            }
            _ => return Event::None,
        }
        Event::ContextMenu { paths: self.selection(), x, y }
    }

    // ---- Movement and selection ----

    /// Rows that can be selected, in order: entries the filter allows.
    fn entry_rows(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.model.rows.len()).filter(|&r| self.choosable(r))
    }

    /// Whether row `row` shows an entry the filter allows.
    fn choosable(&self, row: usize) -> bool {
        self.model.rows.get(row).and_then(|r| self.model.entry(r)).is_some_and(|e| self.allowed(e))
    }

    fn cursor_row(&self) -> Option<usize> {
        self.cursor.as_ref().and_then(|c| self.model.find(c))
    }

    /// Whether row `row` exists and shows a selected entry.
    fn row_selected(&self, row: usize) -> bool {
        self.selection.len() > 1 && self.row_path(row).is_some_and(|p| self.selection.contains(&p))
    }

    fn row_path(&self, row: usize) -> Option<Vec<u8>> {
        self.model.rows.get(row).and_then(|r| self.model.row_path(r))
    }

    /// Move the cursor to `row`, selecting it alone or, with `extend` in a many-item browser,
    /// selecting the range from the anchor.
    fn move_to(&mut self, row: usize, extend: bool) -> Event {
        let Some(p) = self.row_path(row) else { return Event::None };
        if extend && self.choose == Choose::Many {
            let anchor = self.anchor.as_ref().and_then(|a| self.model.find(a)).unwrap_or(row);
            let (a, b) = (anchor.min(row), anchor.max(row));
            self.selection = (a..=b).filter(|&r| self.choosable(r)).filter_map(|r| self.row_path(r)).collect();
            self.cursor = Some(p);
        } else {
            self.selection.clear();
            self.selection.insert(p.clone());
            self.anchor = Some(p.clone());
            self.cursor = Some(p);
        }
        self.keep_in_view();
        self.touch();
        Event::SelectionChanged
    }

    fn step(&mut self, input: &KeyInput<'_>) -> Event {
        let rows: Vec<usize> = self.entry_rows().collect();
        if rows.is_empty() {
            return Event::None;
        }
        let at = self.cursor_row().and_then(|c| rows.iter().position(|&r| r == c));
        let page = (self.layout.list.h / self.layout.row_h.max(1)).max(1) as usize - 1;
        let last = rows.len() - 1;
        let to = match (input.key, at) {
            (Key::Down, None) | (Key::Home, _) | (Key::PageUp, None) => 0,
            (Key::Up, None) | (Key::End, _) | (Key::PageDown, None) => last,
            (Key::Down, Some(i)) => (i + 1).min(last),
            (Key::Up, Some(i)) => i.saturating_sub(1),
            (Key::PageDown, Some(i)) => (i + page.max(1)).min(last),
            (Key::PageUp, Some(i)) => i.saturating_sub(page.max(1)),
            _ => return Event::None,
        };
        self.move_to(rows[to], input.shift)
    }

    fn right(&mut self) -> Event {
        let Some(row) = self.cursor_row() else { return Event::None };
        let Some(p) = self.row_path(row) else { return Event::None };
        if !self.model.entry(&self.model.rows[row]).is_some_and(|e| e.is_dir) {
            return Event::None;
        }
        if !self.model.is_expanded(&p) {
            self.model.set_expanded(&p, true);
            self.rebuild();
            return Event::None;
        }
        match self.model.rows.get(row + 1) {
            Some(next) if next.depth > self.model.rows[row].depth && matches!(next.kind, RowKind::Entry(_)) => {
                self.move_to(row + 1, false)
            }
            _ => Event::None,
        }
    }

    fn left(&mut self) -> Event {
        let Some(row) = self.cursor_row() else { return Event::None };
        if let Some(p) = self.row_path(row) {
            if self.model.is_expanded(&p) {
                self.model.set_expanded(&p, false);
                self.rebuild();
                return Event::None;
            }
        }
        // A closed folder or a file: to the folder holding it, which stays open.
        match self.model.parent_row(row) {
            Some(parent) => self.move_to(parent, false),
            None => Event::None,
        }
    }

    /// Open the selection: one folder opens in place; files the filter allows are reported.
    fn activate(&mut self) -> Event {
        let sel = self.selection();
        if let [one] = sel.as_slice() {
            if self.entry_at(one).is_some_and(|e| e.is_dir) {
                let one = one.clone();
                return self.navigate(&one);
            }
        }
        let files: Vec<Vec<u8>> = sel
            .into_iter()
            .filter(|p| self.entry_at(p).is_some_and(|e| !e.is_dir && self.allowed(e)))
            .collect();
        if files.is_empty() { Event::None } else { Event::Open(files) }
    }

    fn navigate(&mut self, folder: &[u8]) -> Event {
        if folder == self.root.as_slice() {
            return Event::None;
        }
        self.show(folder);
        Event::Navigated(self.root.clone())
    }

    /// Show the folder holding this one, with this one selected.
    fn up_a_folder(&mut self) -> Event {
        let Some(parent) = path::parent(&self.root).map(<[u8]>::to_vec) else { return Event::None };
        let from = self.root.clone();
        self.show(&parent);
        self.select_only(&from);
        Event::Navigated(self.root.clone())
    }

    fn click_row(&mut self, row: usize, input: &InputState, held: Held) -> Event {
        let r = self.model.rows[row];
        let Some(entry) = self.model.entry(&r).cloned() else { return Event::None };
        if !self.allowed(&entry) {
            return Event::None;
        }
        let p = path::join(self.model.folder_path(r.folder), &entry.name);
        if entry.is_dir && self.disclosure(row).contains(input.mouse_x, input.mouse_y) {
            let open = !self.model.is_expanded(&p);
            self.model.set_expanded(&p, open);
            self.rebuild();
            return Event::None;
        }
        let double = self.last_click.as_ref().is_some_and(|(old, t, x, y)| {
            *old == p
                && input.time_ms >= *t
                && input.time_ms - t <= 400
                && (input.mouse_x - x).abs() <= 4
                && (input.mouse_y - y).abs() <= 4
        });
        self.last_click = Some((p.clone(), input.time_ms, input.mouse_x, input.mouse_y));
        if double {
            self.last_click = None;
            self.select_only(&p);
            return self.activate();
        }
        if self.choose == Choose::Many && held.primary {
            if !self.selection.remove(&p) {
                self.selection.insert(p.clone());
            }
            self.cursor = Some(p.clone());
            self.anchor = Some(p);
            self.touch();
            return Event::SelectionChanged;
        }
        if self.selection.len() == 1 && self.selection.contains(&p) && !held.shift {
            return Event::None;
        }
        self.move_to(row, held.shift)
    }

    fn type_to_jump(&mut self, text: &[u8]) -> Event {
        if self.now_ms.saturating_sub(self.typed.1) > TYPE_PAUSE_MS {
            self.typed.0.clear();
        }
        self.typed.0.extend_from_slice(text);
        self.typed.1 = self.now_ms;
        let prefix = self.typed.0.clone();
        let n = self.model.rows.len();
        if n == 0 {
            return Event::None;
        }
        let at = self.cursor_row();
        // A longer prefix keeps the cursor where it is if it still matches.
        if prefix.len() > 1 {
            if let Some(c) = at {
                if self.model.jump(c + n - 1, &prefix, |r| self.choosable(r)) == Some(c) {
                    return Event::None;
                }
            }
        }
        match self.model.jump(at.unwrap_or(n - 1), &prefix, |r| self.choosable(r)) {
            Some(r) => self.move_to(r, false),
            None => Event::None,
        }
    }

    /// The time of the next key, for type-to-jump (key events carry no time of their own).
    pub fn set_time(&mut self, time_ms: u64) {
        self.now_ms = time_ms;
    }

    // ---- Go to ----

    fn goto_key(&mut self, input: &KeyInput<'_>) -> Event {
        let Some(g) = &mut self.goto else { return Event::None };
        let showing = !g.choices.is_empty();
        match input.key {
            Key::Escape => {
                if showing {
                    g.choices.clear();
                    g.picked = None;
                    self.lay_out();
                    self.relayout();
                } else {
                    self.close_go_to();
                }
                return Event::None;
            }
            Key::Tab => {
                self.complete();
                return Event::None;
            }
            Key::Down | Key::Up if showing => {
                let n = g.choices.len();
                g.picked = Some(match (g.picked, input.key) {
                    (None, Key::Down) => 0,
                    (None, _) => n - 1,
                    (Some(i), Key::Down) => (i + 1) % n,
                    (Some(i), _) => (i + n - 1) % n,
                });
                self.touch();
                return Event::None;
            }
            Key::Enter => {
                if let Some(i) = g.picked {
                    self.take_choice(i);
                } else {
                    return self.go();
                }
                return Event::None;
            }
            _ => {}
        }
        // A Command chord types no letter into the field.
        if input.primary() {
            return Event::None;
        }
        let before = alloc::string::String::from(g.field.text());
        g.field.key(input);
        let edited = g.field.text() != before;
        if edited {
            // A Tab or Return still waiting for a listing was for the old text.
            g.waiting = None;
            g.tabbed = false;
            g.error = None;
            g.choices.clear();
            g.picked = None;
        }
        if g.field.last_update_redraw() || edited {
            if showing {
                self.lay_out();
            }
            self.relayout();
        }
        Event::None
    }

    fn set_goto_text(&mut self, text: &[u8]) {
        let Some(g) = &mut self.goto else { return };
        let mut field = TextField::new(g.field.rect, 4096);
        field.set_theme(&self.theme);
        field.insert_str(&alloc::string::String::from_utf8_lossy(text));
        field.set_focused(true);
        g.field = field;
        g.waiting = None;
    }

    /// Tab: complete the last part as far as the matches agree; a second Tab that cannot
    /// complete further lists them.
    fn complete(&mut self) {
        let Some(g) = &self.goto else { return };
        let typed = g.field.text().as_bytes().to_vec();
        let (dir, _) = path::completion_folder(&typed, &self.root, &self.home);
        let entries = match self.model.listing(&dir) {
            Some(Listing::Loaded(entries)) => entries,
            Some(Listing::Failed(message)) => {
                let message = message.clone();
                if let Some(g) = &mut self.goto {
                    g.error = Some(message);
                }
                self.relayout();
                return;
            }
            _ if self.lacks(&dir) => {
                let mut m = b"There is no folder at ".to_vec();
                m.extend_from_slice(&dir);
                if let Some(g) = &mut self.goto {
                    g.error = Some(m);
                }
                self.relayout();
                return;
            }
            _ => {
                self.model.want(&dir);
                if let Some(g) = &mut self.goto {
                    g.waiting = Some((dir, Pending::Tab));
                }
                self.touch();
                return;
            }
        };
        let done = path::complete(&typed, entries, self.model.show_hidden);
        let Some(g) = &mut self.goto else { return };
        g.error = None;
        if done.text != typed {
            // A Tab that extends an ambiguous part counts as the first: the next one lists.
            g.tabbed = done.choices.len() > 1;
            g.choices.clear();
            g.picked = None;
            self.set_goto_text(&done.text);
        } else if done.choices.is_empty() {
            g.error = Some(b"Nothing here starts with that".to_vec());
        } else if g.tabbed && done.choices.len() > 1 {
            g.choices = done.choices;
            g.picked = None;
        } else {
            g.tabbed = true;
        }
        self.lay_out();
        self.relayout();
    }

    /// Put a listed completion in the field.
    fn take_choice(&mut self, i: usize) {
        let Some(g) = &mut self.goto else { return };
        let Some(choice) = g.choices.get(i).cloned() else { return };
        let typed = g.field.text().as_bytes();
        let cut = typed.iter().rposition(|&b| b == b'/').map_or(0, |k| k + 1);
        let mut text = typed[..cut].to_vec();
        text.extend_from_slice(&choice);
        g.choices.clear();
        g.picked = None;
        g.tabbed = false;
        self.set_goto_text(&text);
        self.lay_out();
        self.relayout();
    }

    /// Return: show the typed folder, or a file's folder with the file selected. A wrong path
    /// says so and keeps the text.
    fn go(&mut self) -> Event {
        let Some(g) = &self.goto else { return Event::None };
        let typed = g.field.text().as_bytes().to_vec();
        if typed.is_empty() {
            self.close_go_to();
            return Event::None;
        }
        let target = path::resolve(&typed, &self.root, &self.home);
        if target == b"/" {
            self.close_go_to();
            return self.navigate(b"/");
        }
        let (dir, name) = path::split(&target);
        let dir = dir.to_vec();
        let missing = || {
            let mut m = b"There is no folder or file at ".to_vec();
            m.extend_from_slice(&target);
            m
        };
        let found = match self.model.listing(&dir) {
            Some(Listing::Loaded(entries)) => Ok(entries.iter().find(|e| e.name == name).map(|e| e.is_dir)),
            Some(Listing::Failed(message)) => {
                let mut m = b"Can\xe2\x80\x99t open ".to_vec();
                m.extend_from_slice(&dir);
                m.extend_from_slice(b": ");
                m.extend_from_slice(message);
                Err(m)
            }
            // A folder its own read folder does not hold is missing; no read needed.
            _ if self.lacks(&dir) => Err(missing()),
            _ => {
                self.model.want(&dir);
                if let Some(g) = &mut self.goto {
                    g.waiting = Some((dir, Pending::Go));
                }
                self.touch();
                return Event::None;
            }
        };
        let error = match found {
            Ok(Some(true)) => {
                self.close_go_to();
                return self.navigate(&target);
            }
            Ok(Some(false)) => {
                self.close_go_to();
                let moved = dir != self.root;
                self.reveal(&target);
                return if moved { Event::Navigated(self.root.clone()) } else { Event::SelectionChanged };
            }
            Ok(None) => missing(),
            Err(message) => message,
        };
        if let Some(g) = &mut self.goto {
            g.error = Some(error);
        }
        self.relayout();
        Event::None
    }

    /// Whether a read folder shows that `folder` is not there: the nearest folder above it
    /// that has been read holds no folder of the next name down.
    fn lacks(&self, folder: &[u8]) -> bool {
        let mut child = folder;
        while let Some(up) = path::parent(child) {
            match self.model.listing(up) {
                Some(Listing::Loaded(entries)) => {
                    let name = path::split(child).1;
                    return !entries.iter().any(|e| e.name == name && e.is_dir);
                }
                Some(Listing::Failed(_)) => return false,
                _ => child = up,
            }
        }
        false
    }

    fn close_go_to(&mut self) {
        self.goto = None;
        self.lay_out();
        self.relayout();
    }

    // ---- Rename ----

    fn rename_key(&mut self, input: &KeyInput<'_>) -> Event {
        let Some(r) = &mut self.rename else { return Event::None };
        match input.key {
            Key::Escape => {
                self.rename = None;
                self.touch();
                Event::None
            }
            Key::Enter => self.finish_rename(),
            _ => {
                r.field.key(input);
                self.touch();
                Event::None
            }
        }
    }

    fn finish_rename(&mut self) -> Event {
        let Some(r) = self.rename.take() else { return Event::None };
        self.touch();
        let name = r.field.text().as_bytes();
        let (dir, old) = path::split(&r.path);
        if name.is_empty() || name == old || name.contains(&b'/') {
            return Event::None;
        }
        Event::Renamed { from: r.path.clone(), to: path::join(dir, name) }
    }

    // ---- Bookkeeping ----

    fn touch(&mut self) {
        self.redraw = true;
    }

    /// A change of what is where, for the UI tree as well as the picture.
    fn relayout(&mut self) {
        self.redraw = true;
        crate::layout::layout_changed();
    }

    fn rebuild(&mut self) {
        self.model.flatten(&self.root.clone());
        self.selection.retain(|p| self.model.find(p).is_some() || self.model.listing(path::split(p).0).is_some_and(|l| matches!(l, Listing::Loading)));
        self.clamp_scroll();
        self.relayout();
    }

    fn content_h(&self) -> i32 {
        // A little room after the last row, so it does not sit on the frame.
        self.model.rows.len() as i32 * self.layout.row_h + self.theme.space.m
    }

    fn clamp_scroll(&mut self) {
        self.scroll = self.scroll.clamp(0, (self.content_h() - self.layout.list.h).max(0));
    }

    fn keep_in_view(&mut self) {
        let Some(row) = self.cursor_row() else { return };
        let (top, h) = (row as i32 * self.layout.row_h, self.layout.row_h);
        let before = self.scroll;
        if top < self.scroll {
            self.scroll = top;
        } else if top + h > self.scroll + self.layout.list.h {
            self.scroll = top + h - self.layout.list.h;
        }
        self.clamp_scroll();
        if self.scroll != before {
            self.relayout();
        }
    }

    fn drag_thumb(&mut self, thumb_top: i32) {
        let track = self.track();
        let thumb = self.thumb();
        let room = (track.h - thumb.h).max(1);
        let max = (self.content_h() - self.layout.list.h).max(0);
        let before = self.scroll;
        self.scroll = ((thumb_top - track.y).clamp(0, room) as i64 * max as i64 / room as i64) as i32;
        if self.scroll != before {
            self.relayout();
        }
    }

    fn lay_out(&mut self) {
        let t = &self.theme;
        let r = self.rect;
        let side = t.sidebar.width.min(r.w / 4).max(0);
        let (sidebar, main) = r.split_left(side);
        let bar_h = t.control_height + 2 * t.space.m;
        let (bar, rest) = main.split_top(bar_h);
        let (header, list) = rest.split_top(t.row_height);
        let icon = 16;
        let size_w = 84;
        let date_w = 160;
        self.layout = Layout {
            sidebar,
            bar,
            header,
            list,
            row_h: t.row_height,
            indent: icon + t.space.xs,
            icon,
            size_w,
            date_w,
        };
        if self.goto.is_some() {
            let field = self.goto_field_rect(&self.goto_panel());
            if let Some(g) = &mut self.goto {
                g.field.rect = field;
                g.field.set_theme(&self.theme);
            }
        }
    }

    /// The visible columns' x ranges: (name, size, modified), size and modified empty when
    /// the list is too narrow for them.
    fn columns(&self) -> (Rect, Rect, Rect) {
        let l = &self.layout;
        let list = l.list;
        let pad = self.theme.space.l;
        let (mut size_w, mut date_w) = (l.size_w, l.date_w);
        // Names keep at least 200 units: Modified goes first, then Size.
        if list.w < 200 + size_w + date_w + 2 * pad {
            date_w = 0;
        }
        if list.w < 200 + size_w + pad {
            size_w = 0;
        }
        let name = Rect::new(list.x, list.y, list.w - size_w - date_w - pad, list.h);
        let size = Rect::new(name.right(), list.y, size_w, list.h);
        let date = Rect::new(size.right() + if date_w > 0 { pad } else { 0 }, list.y, date_w, list.h);
        (name, size, date)
    }

    /// Row `row`'s rectangle on screen (it may lie outside the list).
    fn row_rect(&self, row: usize) -> Rect {
        let l = &self.layout;
        Rect::new(l.list.x, l.list.y + row as i32 * l.row_h - self.scroll, l.list.w, l.row_h)
    }

    /// The disclosure triangle's square in a row.
    fn disclosure(&self, row: usize) -> Rect {
        let r = self.row_rect(row);
        let depth = self.model.rows[row].depth as i32;
        let x = r.x + self.theme.space.m + depth * self.layout.indent;
        Rect::new(x - 2, r.y, self.layout.icon + 4, r.h)
    }

    /// Where a row's name is drawn (the rename field's place).
    fn name_cell(&self, row: usize) -> Rect {
        let r = self.row_rect(row);
        let d = self.disclosure(row);
        let x = d.right() + self.layout.icon + self.theme.space.s * 2;
        let (name, _, _) = self.columns();
        Rect::new(x - 4, r.y + 1, (name.right() - x).max(40), r.h - 2)
    }

    fn track(&self) -> Rect {
        let l = &self.layout.list;
        Rect::new(l.right() - 12, l.y, 12, l.h)
    }

    fn thumb(&self) -> Rect {
        let track = self.track();
        let (content, view) = (self.content_h().max(1), self.layout.list.h);
        let h = ((view as i64 * track.h as i64 / content as i64) as i32).clamp(24.min(track.h), track.h);
        let max = (content - view).max(1);
        let y = track.y + ((track.h - h) as i64 * self.scroll as i64 / max as i64) as i32;
        Rect::new(track.x, y, track.w, h)
    }

    /// The "Go to" panel.
    fn goto_panel(&self) -> Rect {
        let t = &self.theme;
        let main = Rect::new(self.layout.bar.x, self.layout.bar.y, self.layout.bar.w, self.rect.bottom() - self.layout.bar.y);
        let w = 460.min(main.w - 2 * t.space.xl).max(0);
        let choices = self.goto.as_ref().map_or(0, |g| g.choices.len().min(8)) as i32;
        // Title, field, the hint or error line, and the listed choices.
        let h = t.space.l * 2 + 18 + t.space.m + t.control_height + t.space.m + 16
            + if choices > 0 { t.space.s + choices * t.row_height } else { 0 };
        Rect::new(main.x + (main.w - w) / 2, main.y + t.space.l, w, h.min(main.h))
    }

    fn hit(&self, x: i32, y: i32) -> Hover {
        let l = &self.layout;
        if self.goto.is_some() {
            let panel = self.goto_panel();
            for i in 0..self.goto.as_ref().map_or(0, |g| g.choices.len().min(8)) {
                if self.choice_rect(&panel, i).contains(x, y) {
                    return Hover::Choice(i);
                }
            }
            return Hover::Nothing;
        }
        if l.sidebar.contains(x, y) {
            return self.place_rects().into_iter().position(|r| r.contains(x, y)).map_or(Hover::Nothing, Hover::Place);
        }
        if l.bar.contains(x, y) {
            // The part's own index: leading parts may be clipped off the bar.
            return self.part_rects().into_iter().find(|(r, _)| r.contains(x, y)).map_or(Hover::Nothing, |(_, i)| Hover::Part(i));
        }
        if l.header.contains(x, y) {
            let (name, size, date) = self.columns();
            for (r, c) in [(name, Column::Name), (size, Column::Size), (date, Column::Modified)] {
                if r.w > 0 && x >= r.x && x < r.right() {
                    return Hover::Column(c);
                }
            }
            return Hover::Nothing;
        }
        if l.list.contains(x, y) {
            if self.content_h() > l.list.h && self.thumb().contains(x, y) {
                return Hover::Thumb;
            }
            if self.content_h() > l.list.h && self.track().contains(x, y) {
                return Hover::Nothing;
            }
            let row = (y - l.list.y + self.scroll) / l.row_h.max(1);
            if row >= 0 && (row as usize) < self.model.rows.len() && matches!(self.model.rows[row as usize].kind, RowKind::Entry(_)) {
                return Hover::Row(row as usize);
            }
        }
        Hover::Nothing
    }

    fn place_rects(&self) -> Vec<Rect> {
        let t = &self.theme;
        let s = self.layout.sidebar;
        let top = s.y + t.space.l + 16 + t.space.s;
        (0..self.places.len())
            .map(|i| Rect::new(s.x + t.space.m, top + i as i32 * t.sidebar.row_height, s.w - 2 * t.space.m, t.sidebar.row_height))
            .collect()
    }

    /// The path bar's parts that fit, right-aligned to the shown folder, each with its index
    /// into `path::parts`.
    fn part_rects(&self) -> Vec<(Rect, usize)> {
        let t = &self.theme;
        let bar = self.layout.bar;
        let parts = path::parts(&self.root);
        let h = t.control_height;
        let y = bar.y + (bar.h - h) / 2;
        let gap = 14;
        let origin = self.bar_origin();
        let widths: Vec<i32> = (0..parts.len())
            .map(|i| {
                let (label, icon) = self.part_face(i);
                let icon = if icon.is_some() { self.layout.icon + t.space.s } else { 0 };
                crate::text::text_width_at(label, t.text.body, t) + icon + 2 * t.space.m
            })
            .collect();
        let (lead, trail) = self.bar_room;
        let room = bar.w - 2 * t.space.m - lead - trail;
        let mut first = origin;
        while first + 1 < parts.len() && widths[first..].iter().sum::<i32>() + gap * (parts.len() - first - 1) as i32 > room {
            first += 1;
        }
        let mut x = bar.x + t.space.m + lead;
        let mut out = Vec::new();
        for (i, w) in widths.iter().enumerate().skip(first) {
            out.push((Rect::new(x, y, (*w).min(room), h), i));
            x += w + gap;
        }
        out
    }

    /// The path part the path bar starts at: the Trash or a Shared place when the shown folder
    /// lies inside one, so the bar reads "Trash" rather than the folders that hold it, and
    /// Computer otherwise.
    fn bar_origin(&self) -> usize {
        let parts = path::parts(&self.root);
        self.places
            .iter()
            .filter(|p| matches!(p.icon, PlaceIcon::Trash | PlaceIcon::Shared))
            .filter_map(|p| parts.iter().position(|(_, q)| path::trim(q) == path::trim(&p.path)))
            .max()
            .unwrap_or(0)
    }

    /// Path part `i`'s label and icon: Computer at the root, the place's name and icon where
    /// the bar starts at a place, the home icon on the home folder, and the folder's name.
    fn part_face(&self, i: usize) -> (&[u8], Option<icons::Icon>) {
        let parts = path::parts(&self.root);
        let Some(&(name, full)) = parts.get(i) else { return (b"", None) };
        if i == 0 {
            return (b"Computer", Some(icons::Icon::Computer));
        }
        if i == self.bar_origin() {
            if let Some(p) = self.places.iter().find(|p| path::trim(&p.path) == path::trim(full)) {
                let icon = if p.icon == PlaceIcon::Trash { icons::Icon::Trash } else { icons::Icon::Shared };
                return (&p.name, Some(icon));
            }
        }
        let home = full == self.home.as_slice();
        (name, home.then_some(icons::Icon::Home))
    }

    fn choice_rect(&self, panel: &Rect, i: usize) -> Rect {
        let t = &self.theme;
        let field = self.goto_field_rect(panel);
        let top = field.bottom() + t.space.m + 16 + t.space.s;
        Rect::new(panel.x + t.space.s, top + i as i32 * t.row_height, panel.w - 2 * t.space.s, t.row_height)
    }

    fn goto_field_rect(&self, panel: &Rect) -> Rect {
        let t = &self.theme;
        Rect::new(panel.x + t.space.l, panel.y + t.space.l + 18 + t.space.m, panel.w - 2 * t.space.l, t.control_height)
    }

    // ---- Drawing and the UI tree ----

    /// Draw the browser.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        draw::draw(self, fb, theme);
    }
}

impl super::Widget for FileBrowser {
    type Event = Event;
    fn rect(&self) -> Rect {
        self.rect
    }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        FileBrowser::draw(self, fb, theme);
    }
    fn update(&mut self, input: &InputState) -> Event {
        self.pointer(input, Held::default())
    }
    fn tree_node(&self, key: &str, parent: Option<&str>, clip: Rect) -> crate::tree::Node {
        let mut n = super::node(key, parent, crate::tree::Role::Canvas, "Files", self.rect, clip);
        n.value = super::name(&self.root).into();
        n
    }
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, _theme: &Theme) -> Vec<crate::tree::Node> {
        draw::tree_nodes(self, key, parent, clip)
    }
}
