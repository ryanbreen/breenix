//! The file picker (ruling DEV-649 B): the shared file browser on a panel over its window,
//! with what opening and saving add to it.
//!
//! The picker is a thin shell around [`FileBrowser`]: the browser draws and handles the places,
//! the path bar, the tree, Go to, hidden files, and type-to-jump. The picker adds a title, the
//! Open or Save button (the highlighted default) and Cancel, the kind of file the app opens or
//! saves, and for Save a name field, a New Folder button, and a question before it replaces a
//! file. Its questions are the shared [`Dialog`].
//!
//! # What an app does
//!
//! ```text
//! let mut picker = FilePicker::open(window, places, home, start, kinds, theme);
//! let mut files = breengel::folders::Reader::new();   // reads and makes folders off the drawing thread
//! loop {
//!     match picker.exchange(&mut files) { ... }      // hand out reads, take in listings
//!     match event {
//!         key press  => picker.key(&input),          // keys and chords; typed text comes from Text
//!         text       => picker.key(&KeyInput::text(text)),
//!         left mouse => picker.pointer(&input, held),
//!         wheel      => picker.wheel(delta_y),
//!     }                                              // each returns a `PickerEvent`
//!     if picker.take_redraw() { picker.draw(fb, theme) }
//!     // While `picker.loading()`, wake on a short timer so a listing shows when it lands.
//! }
//! ```
//!
//! `PickerEvent::Open` carries the file chosen, `PickerEvent::Save` a new path to write without
//! replacing anything there, `PickerEvent::Replace` a path whose file the user agreed to
//! replace, and `PickerEvent::Cancel` closes the picker. The folder's listing can be older than
//! the disk, so an app writes a `Save` path only if no file is there by then; when one is, it
//! shows the picker again with [`FilePicker::ask_replace`]. The last folder shown is
//! [`FilePicker::folder`], for the app to start its next picker there.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use libgfx::color::Color;
use libgfx::surface::Surface as FrameBuf;

use crate::drawing as shapes;
use crate::input::{InputState, Key, KeyInput};
use crate::rect::Rect;
use crate::shortcut::Shortcut;
use crate::text;
use crate::theme::Theme;
use crate::tree::{Flag, Node, Role};
use crate::widget::dialog::{replace, Dialog, DialogEvent, Kind as ButtonKind};
use crate::widget::file_browser::{path, Choose, Entry, Event, FileBrowser, FolderSource, Held, Place};
use crate::widget::text_field::TextField;
use crate::widget;

/// Whether the picker chooses a file to open or a place to save one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Open,
    Save,
}

/// A kind of file an app opens or saves: a label and the name endings that mark it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileKind {
    pub label: String,
    /// Endings without the dot, in lowercase; the first is the one a saved name gets.
    pub extensions: Vec<String>,
}

impl FileKind {
    pub fn new(label: &str, extensions: &[&str]) -> Self {
        Self { label: label.into(), extensions: extensions.iter().map(|e| e.to_ascii_lowercase()).collect() }
    }

    /// Whether `name` ends in one of this kind's endings, in any case.
    pub fn matches(&self, name: &[u8]) -> bool {
        extension(name).is_some_and(|e| self.extensions.iter().any(|k| k.as_bytes() == e.as_slice()))
    }
}

/// `name`'s ending after its last dot, in lowercase; absent for a name that starts with its only
/// dot (`.profile`).
fn extension(name: &[u8]) -> Option<Vec<u8>> {
    let dot = name.iter().rposition(|&b| b == b'.').filter(|&i| i > 0)?;
    Some(name[dot + 1..].to_ascii_lowercase())
}

/// What a call reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerEvent {
    /// No action for the app; [`FilePicker::take_redraw`] says whether to draw.
    None,
    /// Open this file.
    Open(Vec<u8>),
    /// Write a new file at this path. The folder's listing did not show a file there, but the
    /// listing can be old: if a file is there when the app writes, it keeps it and calls
    /// [`FilePicker::ask_replace`].
    Save(Vec<u8>),
    /// Write over the file at this path: the user agreed to replace it.
    Replace(Vec<u8>),
    /// The user closed the picker without choosing.
    Cancel,
}

/// What the picker needs from the system: folder reads, and making a folder, both done off the
/// thread that draws (breengel's `folders::Reader` is the one Breenix apps use).
pub trait PickerSource: FolderSource {
    /// Start making the folder `path`.
    fn make_folder(&mut self, path: &[u8]);
    /// One finished make: the folder, and `Ok` or why it could not be made.
    fn made(&mut self) -> Option<(Vec<u8>, Result<(), Vec<u8>>)>;
}

/// The picker's own buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    NewFolder,
    Kind,
    Cancel,
    Default,
}

const PARTS: [Part; 4] = [Part::NewFolder, Part::Kind, Part::Cancel, Part::Default];

/// What a question on top of the picker is about.
enum Asking {
    Replace(Vec<u8>),
    NewFolder,
}

const NO: u32 = 0;
const YES: u32 = 1;

const NEW_FOLDER: Shortcut = Shortcut::cmd_shift(b'n');
const SELECT_ALL: Shortcut = Shortcut::cmd(b'a');

/// The panel's largest size, in logical units; a smaller window gets a smaller panel.
const PANEL_W: i32 = 820;
const PANEL_H: i32 = 560;

/// The picker (see the module's documentation).
pub struct FilePicker {
    mode: Mode,
    title: String,
    window: Rect,
    theme: Theme,
    browser: FileBrowser,
    home: Vec<u8>,
    /// The name field, for Save.
    name: Option<TextField>,
    /// Whether keys go to the name field rather than the browser.
    naming: bool,
    kinds: Vec<FileKind>,
    kind: usize,
    /// The kind list, open under its button, and the row the pointer or arrows are on.
    kind_list: Option<usize>,
    hover: Option<Part>,
    pressed: Option<Part>,
    question: Option<(Dialog, Asking)>,
    /// A save waiting for its folder to be listed, to know whether it replaces a file. Moving
    /// to another folder, or changing the name or kind, drops it.
    pending: Option<Vec<u8>>,
    /// A folder to make, then the one being made.
    to_make: Option<Vec<u8>>,
    making: Option<Vec<u8>>,
    error: Option<String>,
    redraw: bool,
}

impl FilePicker {
    /// A picker that opens one file of `kinds` (any file if empty), starting in `start` (home if
    /// empty), over the logical rectangle `window`.
    pub fn open(window: Rect, places: Vec<Place>, home: &[u8], start: &[u8], kinds: Vec<FileKind>, theme: &Theme) -> Self {
        Self::new(Mode::Open, "Open", window, places, home, start, kinds, b"", theme)
    }

    /// A picker that chooses where to save `name` as one of `kinds` (the first unless `name`
    /// ends in another's), starting in `start` (home if empty).
    #[allow(clippy::too_many_arguments)]
    pub fn save(window: Rect, title: &str, places: Vec<Place>, home: &[u8], start: &[u8], kinds: Vec<FileKind>, name: &[u8], theme: &Theme) -> Self {
        Self::new(Mode::Save, title, window, places, home, start, kinds, name, theme)
    }

    #[allow(clippy::too_many_arguments)]
    fn new(mode: Mode, title: &str, window: Rect, places: Vec<Place>, home: &[u8], start: &[u8], kinds: Vec<FileKind>, name: &[u8], theme: &Theme) -> Self {
        let browser = FileBrowser::new(Rect::new(0, 0, 0, 0), places, home, start, Choose::One, theme);
        let kind = kinds.iter().position(|k| k.matches(name)).unwrap_or(0);
        let mut p = Self {
            mode,
            title: title.into(),
            window,
            theme: *theme,
            browser,
            home: home.to_vec(),
            name: None,
            naming: mode == Mode::Save,
            kinds,
            kind,
            kind_list: None,
            hover: None,
            pressed: None,
            question: None,
            pending: None,
            to_make: None,
            making: None,
            error: None,
            redraw: true,
        };
        if mode == Mode::Save {
            p.set_name(name);
        }
        p.apply_filter();
        p.lay_out();
        p
    }

    // ---- What the app reads and sets ----

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The folder shown, for the app's next picker to start in.
    pub fn folder(&self) -> &[u8] {
        self.browser.folder()
    }

    /// The text in the name field (Save).
    pub fn name(&self) -> &str {
        self.name.as_ref().map_or("", |f| f.text())
    }

    /// The kind chosen.
    pub fn kind(&self) -> Option<&FileKind> {
        self.kinds.get(self.kind)
    }

    /// The browser the picker wraps.
    pub fn browser(&self) -> &FileBrowser {
        &self.browser
    }

    /// Whether a question is open over the picker.
    pub fn asking(&self) -> bool {
        self.question.is_some()
    }

    /// A message under the browser saying why the last choice did not go through.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The app found a file at `target` when it went to write the new file the picker chose:
    /// show its folder and name, and ask whether to replace it, as for a file the listing showed.
    pub fn ask_replace(&mut self, target: &[u8]) {
        let (dir, name) = path::split(target);
        let dir = if dir.is_empty() { b"/".to_vec() } else { dir.to_vec() };
        if dir != self.browser.folder() {
            self.browser.show(&dir);
        }
        self.set_name(name);
        self.error = None;
        let dialog = Dialog::replace_existing(&lossy(name)).open(self.window, &self.theme);
        self.question = Some((dialog, Asking::Replace(target.to_vec())));
        self.redraw = true;
    }

    /// Lay the picker out over another window rectangle, or in another look.
    pub fn set_window(&mut self, window: Rect, theme: &Theme) {
        self.window = window;
        self.theme = *theme;
        self.lay_out();
        if let Some((d, _)) = &mut self.question {
            d.layout(window);
        }
    }

    /// The time of the next key, for type-to-jump.
    pub fn set_time(&mut self, time_ms: u64) {
        self.browser.set_time(time_ms);
    }

    /// The time now and the local offset east of UTC, both in seconds, for the Modified column.
    pub fn set_clock(&mut self, now: i64, offset: i64) {
        self.browser.set_clock(now, offset);
    }

    /// Whether a folder is being read or made: the app should wake soon.
    pub fn loading(&self) -> bool {
        self.browser.loading() || self.making.is_some() || self.to_make.is_some()
    }

    /// Whether the last calls changed what the picker draws; clears the flag.
    pub fn take_redraw(&mut self) -> bool {
        let browser = self.browser.take_redraw();
        core::mem::take(&mut self.redraw) | browser
    }

    // ---- The system ----

    /// Hand the source the folders to read or make, and take in what it has done.
    pub fn exchange(&mut self, source: &mut dyn PickerSource) -> PickerEvent {
        for p in self.browser.take_requests() {
            source.request(&p);
        }
        while let Some((folder, listing)) = source.poll() {
            self.browser.deliver(&folder, listing);
        }
        if let Some(p) = self.to_make.take() {
            source.make_folder(&p);
            self.making = Some(p);
            self.redraw = true;
        }
        while let Some((folder, result)) = source.made() {
            if self.making.as_deref() != Some(folder.as_slice()) {
                continue;
            }
            self.making = None;
            match result {
                Ok(()) => {
                    // The new folder shows in its parent's listing, and the picker goes into it.
                    self.browser.refresh();
                    self.browser.show(&folder);
                }
                Err(why) => {
                    self.error = Some(format!("Couldn\u{2019}t make \u{201c}{}\u{201d}: {}", lossy(path::split(&folder).1), lossy(&why)));
                }
            }
            self.redraw = true;
        }
        for p in self.browser.take_requests() {
            source.request(&p);
        }
        match self.pending.clone() {
            Some(target) => self.settle_save(&target),
            None => PickerEvent::None,
        }
    }

    // ---- Input ----

    /// The wheel: `delta_y` steps, positive scrolling up.
    pub fn wheel(&mut self, delta_y: i32) -> PickerEvent {
        if self.question.is_none() && self.kind_list.is_none() {
            self.browser.wheel(delta_y);
        }
        PickerEvent::None
    }

    /// A key press, or typed text as a `Char` key. Feed typed text once: from the window's text
    /// event, not from its key press too.
    pub fn key(&mut self, input: &KeyInput<'_>) -> PickerEvent {
        if let Some((dialog, _)) = &mut self.question {
            let answer = dialog.key(input);
            self.redraw |= dialog.last_update_redraw();
            return self.answer(answer);
        }
        if self.kind_list.is_some() {
            return self.kind_key(input);
        }
        if self.browser.going_to() {
            let event = self.browser.key(input);
            return self.browser_event(event);
        }
        if self.mode == Mode::Save && NEW_FOLDER.matches(input) {
            self.ask_new_folder();
            return PickerEvent::None;
        }
        match input.key {
            Key::Escape => return PickerEvent::Cancel,
            Key::Tab if self.mode == Mode::Save => {
                self.set_naming(!self.naming);
                return PickerEvent::None;
            }
            _ => {}
        }
        if self.naming {
            return self.name_key(input);
        }
        if input.key == Key::Enter && !input.primary() && self.browser.selection().is_empty() {
            return self.choose();
        }
        let event = self.browser.key(input);
        self.browser_event(event)
    }

    /// Keys while the name field has them: text and editing to the field, Return saves, and
    /// the browser's own chords (Go to, hidden files, up a folder) still reach it.
    fn name_key(&mut self, input: &KeyInput<'_>) -> PickerEvent {
        if input.key == Key::Enter {
            return self.choose();
        }
        if input.primary() {
            if SELECT_ALL.matches(input) {
                if let Some(f) = &mut self.name {
                    let n = f.text().chars().count();
                    f.select(0, n);
                    self.redraw = true;
                }
                return PickerEvent::None;
            }
            // Command K, Command Shift period, Command Up: the browser's.
            let event = self.browser.key(input);
            return self.browser_event(event);
        }
        if let Some(f) = &mut self.name {
            let before = String::from(f.text());
            f.key(input);
            if f.text() != before {
                self.error = None;
                self.pending = None;
            }
            self.redraw |= f.last_update_redraw() || f.text() != before;
        }
        PickerEvent::None
    }

    fn kind_key(&mut self, input: &KeyInput<'_>) -> PickerEvent {
        let n = self.kinds.len();
        let at = self.kind_list.unwrap_or(self.kind);
        match input.key {
            Key::Up => self.kind_list = Some((at + n - 1) % n),
            Key::Down => self.kind_list = Some((at + 1) % n),
            Key::Enter | Key::Space => self.set_kind(at),
            Key::Escape | Key::Tab => self.kind_list = None,
            _ => return PickerEvent::None,
        }
        self.lay_out();
        PickerEvent::None
    }

    /// The left button: `input` with the modifiers `held` with it.
    pub fn pointer(&mut self, input: &InputState, held: Held) -> PickerEvent {
        let (x, y) = (input.mouse_x, input.mouse_y);
        if let Some((dialog, _)) = &mut self.question {
            let answer = dialog.update(input);
            self.redraw |= dialog.last_update_redraw();
            return self.answer(answer);
        }
        if let Some(open) = self.kind_list {
            let row = (0..self.kinds.len()).find(|&i| self.kind_row(i).contains(x, y));
            if let Some(i) = row {
                if Some(i) != Some(open) {
                    self.kind_list = Some(i);
                    self.redraw = true;
                }
            }
            if input.mouse_released && row.is_some() && self.pressed.is_none() {
                self.set_kind(row.unwrap_or(open));
                self.lay_out();
            } else if input.mouse_pressed && row.is_none() {
                self.kind_list = None;
                self.pressed = Some(Part::Kind);
                self.redraw = true;
            } else if input.mouse_released {
                self.pressed = None;
            }
            return PickerEvent::None;
        }
        // The buttons: hover, press, and act on release over the one pressed.
        let over = PARTS.into_iter().find(|&p| self.shown(p) && self.part(p).contains(x, y));
        if over != self.hover {
            self.hover = over;
            self.redraw = true;
        }
        if input.mouse_pressed && over.is_some() {
            self.pressed = over;
            self.redraw = true;
            if over == Some(Part::Kind) {
                self.kind_list = Some(self.kind);
                self.lay_out();
            }
            return PickerEvent::None;
        }
        if input.mouse_released {
            if let Some(p) = self.pressed.take() {
                self.redraw = true;
                if over == Some(p) {
                    return self.press(p);
                }
                return PickerEvent::None;
            }
        }
        if self.pressed.is_some() {
            return PickerEvent::None;
        }
        if let Some(f) = &mut self.name {
            if f.rect.contains(x, y) || (input.mouse_down && f.is_focused() && !input.mouse_pressed) {
                if input.mouse_pressed {
                    self.naming = true;
                    self.browser.set_focused(false);
                    f.set_focused(true);
                }
                f.update(input);
                self.redraw |= f.last_update_redraw() || input.mouse_pressed;
                if !self.browser.rect().contains(x, y) {
                    return PickerEvent::None;
                }
            }
        }
        if input.mouse_pressed && self.browser.rect().contains(x, y) && self.naming && !self.browser.going_to() {
            self.set_naming(false);
        }
        let event = self.browser.pointer(input, held);
        self.browser_event(event)
    }

    /// What the app should do after the browser reported `event`.
    fn browser_event(&mut self, event: Event) -> PickerEvent {
        match event {
            Event::Navigated(_) => {
                // A save still waiting for its folder's listing was for the folder left.
                self.pending = None;
                self.error = None;
                self.redraw = true;
                PickerEvent::None
            }
            Event::SelectionChanged => {
                if self.mode == Mode::Save {
                    // A file chosen in the tree lends its name, so saving over it is one step.
                    let chosen = self.browser.selected_entries().first().filter(|e| !e.is_dir).map(|e| e.name.clone());
                    if let Some(name) = chosen {
                        self.set_name(&name);
                    }
                }
                self.redraw = true;
                PickerEvent::None
            }
            Event::Open(paths) => match self.mode {
                Mode::Open => paths.into_iter().next().map_or(PickerEvent::None, PickerEvent::Open),
                Mode::Save => {
                    if let Some(p) = paths.first() {
                        let name = path::split(p).1.to_vec();
                        self.set_name(&name);
                    }
                    self.choose()
                }
            },
            Event::Cancel => PickerEvent::Cancel,
            Event::Action(crate::widget::file_browser::Action::NewFolder, _) if self.mode == Mode::Save => {
                self.ask_new_folder();
                PickerEvent::None
            }
            _ => PickerEvent::None,
        }
    }

    /// A button released over itself.
    fn press(&mut self, part: Part) -> PickerEvent {
        match part {
            Part::Cancel => PickerEvent::Cancel,
            Part::Default => self.choose(),
            Part::NewFolder => {
                self.ask_new_folder();
                PickerEvent::None
            }
            Part::Kind => PickerEvent::None,
        }
    }

    /// Open or Save, from the default button or Return.
    fn choose(&mut self) -> PickerEvent {
        if !self.can_choose() {
            return PickerEvent::None;
        }
        match self.mode {
            Mode::Open => {
                let sel = self.browser.selection();
                let Some(one) = sel.first() else { return PickerEvent::None };
                if self.browser.entry_at(one).is_some_and(|e| e.is_dir) {
                    let one = one.clone();
                    self.browser.show(&one);
                    self.redraw = true;
                    return PickerEvent::None;
                }
                PickerEvent::Open(one.clone())
            }
            Mode::Save => self.begin_save(),
        }
    }

    /// Whether the default button can act now.
    fn can_choose(&self) -> bool {
        match self.mode {
            Mode::Open => self.browser.selected_entries().first().is_some_and(|e| self.browser.allowed(e)),
            Mode::Save => !self.name().trim().is_empty() && self.pending.is_none() && self.making.is_none(),
        }
    }

    // ---- Saving ----

    /// Check the typed name and find where it goes; a name with a slash is a path, from the
    /// folder shown or from home with `~`.
    fn begin_save(&mut self) -> PickerEvent {
        let typed = self.name().trim().as_bytes().to_vec();
        let target = if typed.contains(&b'/') {
            path::resolve(&typed, self.browser.folder(), &self.home)
        } else {
            path::join(self.browser.folder(), &typed)
        };
        let (dir, name) = path::split(&target);
        let dir = if dir.is_empty() { b"/".to_vec() } else { dir.to_vec() };
        if name.is_empty() {
            self.error = Some("Type a name for the file".into());
            self.redraw = true;
            return PickerEvent::None;
        }
        let name = match self.with_extension(name) {
            Ok(n) => n,
            Err(why) => {
                self.error = Some(why);
                self.redraw = true;
                return PickerEvent::None;
            }
        };
        if dir != self.browser.folder() {
            self.browser.show(&dir);
        }
        self.set_name(&name);
        let target = path::join(&dir, &name);
        self.error = None;
        self.pending = Some(target.clone());
        self.settle_save(&target)
    }

    /// `name` with an ending of the kind chosen: added when it lacks one, and a name ending in
    /// another offered kind's ending switches to that kind.
    fn with_extension(&mut self, name: &[u8]) -> Result<Vec<u8>, String> {
        if self.kinds.is_empty() {
            return Ok(name.to_vec());
        }
        if self.kinds[self.kind].matches(name) {
            return Ok(name.to_vec());
        }
        if let Some(k) = self.kinds.iter().position(|k| k.matches(name)) {
            self.set_kind(k);
            return Ok(name.to_vec());
        }
        if extension(name).is_none() {
            let mut n = name.to_vec();
            n.push(b'.');
            n.extend_from_slice(self.kinds[self.kind].extensions[0].as_bytes());
            return Ok(n);
        }
        let endings: Vec<String> = self.kinds.iter().flat_map(|k| k.extensions.iter().map(|e| format!(".{e}"))).collect();
        Err(format!("End the name with {}", or_list(&endings)))
    }

    /// Decide a save once its folder is listed: save, ask before replacing, or say why not.
    fn settle_save(&mut self, target: &[u8]) -> PickerEvent {
        let (dir, name) = path::split(target);
        let dir = if dir.is_empty() { b"/".to_vec() } else { dir.to_vec() };
        if dir != self.browser.folder() {
            // The picker shows another folder now: the save was for the one left.
            self.pending = None;
            self.redraw = true;
            return PickerEvent::None;
        }
        let found: Option<bool> = match self.browser.listing(&dir) {
            None => return PickerEvent::None,
            Some(Err(why)) => {
                self.pending = None;
                self.error = Some(format!("Can\u{2019}t save in {}: {}", lossy(&dir), lossy(why)));
                self.redraw = true;
                return PickerEvent::None;
            }
            Some(Ok(entries)) => entries.iter().find(|e| e.name == name).map(|e| e.is_dir),
        };
        self.pending = None;
        self.redraw = true;
        match found {
            None => PickerEvent::Save(target.to_vec()),
            Some(true) => {
                self.error = Some(format!("\u{201c}{}\u{201d} is a folder. Choose another name.", lossy(name)));
                PickerEvent::None
            }
            Some(false) => {
                // The toolkit's own question: Replace is destructive, and Cancel the default.
                let dialog = Dialog::replace_existing(&lossy(name)).open(self.window, &self.theme);
                self.question = Some((dialog, Asking::Replace(target.to_vec())));
                PickerEvent::None
            }
        }
    }

    fn ask_new_folder(&mut self) {
        if self.making.is_some() {
            return;
        }
        let dialog = Dialog::new("New Folder", "")
            .field("Name of the new folder", "", 255)
            .button(NO, "Cancel", ButtonKind::Cancel)
            .button(YES, "Create", ButtonKind::Default)
            .open(self.window, &self.theme);
        self.question = Some((dialog, Asking::NewFolder));
        self.redraw = true;
    }

    /// A question's answer.
    fn answer(&mut self, answer: DialogEvent) -> PickerEvent {
        let DialogEvent::Chose(id) = answer else { return PickerEvent::None };
        let Some((dialog, asking)) = self.question.take() else { return PickerEvent::None };
        self.redraw = true;
        match (asking, id) {
            (Asking::Replace(target), replace::REPLACE) => PickerEvent::Replace(target),
            (Asking::NewFolder, YES) => {
                let name = dialog.text(0).trim().as_bytes().to_vec();
                let folder = self.browser.folder().to_vec();
                let taken = self.browser.listing(&folder).and_then(Result::ok).is_some_and(|es| es.iter().any(|e: &Entry| e.name == name));
                let why = if name.is_empty() {
                    Some("Type a name for the folder")
                } else if name.contains(&b'/') {
                    Some("A folder\u{2019}s name can\u{2019}t hold a slash")
                } else if taken {
                    Some("Something in this folder already has that name")
                } else {
                    None
                };
                match why {
                    Some(why) => {
                        let mut dialog = dialog;
                        dialog.set_error(Some(why));
                        self.question = Some((dialog, Asking::NewFolder));
                    }
                    None => self.to_make = Some(path::join(&folder, &name)),
                }
                PickerEvent::None
            }
            _ => PickerEvent::None,
        }
    }

    // ---- State ----

    /// Put `name` in the name field; a save waiting for its listing was for the name before.
    fn set_name(&mut self, name: &[u8]) {
        self.pending = None;
        // The field is placed before it takes the text, so it scrolls for its real width.
        let mut field = TextField::new(self.name_rect(), 255);
        field.set_theme(&self.theme);
        field.set_focused(true);
        let text = lossy(name);
        field.insert_str(&text);
        // The name is selected without its ending, ready to type over.
        let stem = match extension(name) {
            Some(e) => text.chars().count() - String::from_utf8_lossy(&e).chars().count() - 1,
            None => text.chars().count(),
        };
        field.select(0, stem);
        field.set_focused(self.naming);
        self.name = Some(field);
        self.redraw = true;
    }

    fn set_naming(&mut self, on: bool) {
        self.naming = on && self.name.is_some();
        if let Some(f) = &mut self.name {
            f.set_focused(self.naming);
        }
        self.browser.set_focused(!self.naming);
        self.redraw = true;
    }

    /// Choose kind `k`: the browser dims other files, and a saved name takes its ending.
    fn set_kind(&mut self, k: usize) {
        self.kind_list = None;
        if k >= self.kinds.len() {
            return;
        }
        let changed = k != self.kind;
        if changed {
            self.pending = None;
        }
        self.kind = k;
        self.apply_filter();
        if changed && self.mode == Mode::Save {
            let name = self.name().as_bytes().to_vec();
            if let Some(e) = extension(&name) {
                if self.kinds.iter().any(|kind| kind.extensions.iter().any(|x| x.as_bytes() == e.as_slice())) {
                    let mut n = name[..name.len() - e.len()].to_vec();
                    n.extend_from_slice(self.kinds[k].extensions[0].as_bytes());
                    self.set_name(&n);
                }
            }
        }
        self.redraw = true;
    }

    fn apply_filter(&mut self) {
        let Some(kind) = self.kinds.get(self.kind).cloned() else {
            self.browser.set_filter(None);
            return;
        };
        self.browser.set_filter(Some(alloc::boxed::Box::new(move |e: &Entry| kind.matches(&e.name))));
    }

    // ---- Layout ----

    fn panel(&self) -> Rect {
        let m = self.theme.space.xxl;
        let w = PANEL_W.min(self.window.w - 2 * m).max(0);
        let h = PANEL_H.min(self.window.h - 2 * m).max(0);
        Rect::new(self.window.x + (self.window.w - w) / 2, self.window.y + (self.window.h - h) / 2, w, h)
    }

    fn pad(&self) -> i32 {
        self.theme.dialog.pad
    }

    fn title_line(&self) -> i32 {
        text::line_height_at(self.theme.text.heading, &self.theme)
    }

    /// The row under the title holding the name field (Save) or the kind (Open).
    fn top_row(&self) -> Rect {
        let p = self.panel();
        let pad = self.pad();
        Rect::new(p.x + pad, p.y + pad + self.title_line() + self.theme.space.l, p.w - 2 * pad, self.theme.control_height)
    }

    fn has_top_row(&self) -> bool {
        self.mode == Mode::Save || self.kinds.len() > 1
    }

    fn footer(&self) -> Rect {
        let p = self.panel();
        let pad = self.pad();
        let h = self.theme.dialog.button_height;
        Rect::new(p.x + pad, p.bottom() - pad - h, p.w - 2 * pad, h)
    }

    /// The browser's frame: between the title (and its row) and the buttons.
    fn frame(&self) -> Rect {
        let p = self.panel();
        let pad = self.pad();
        let top = if self.has_top_row() { self.top_row().bottom() } else { p.y + pad + self.title_line() } + self.theme.space.l;
        let bottom = self.footer().y - self.theme.space.l;
        Rect::new(p.x + pad, top, p.w - 2 * pad, (bottom - top).max(0))
    }

    fn label_width(&self, label: &str) -> i32 {
        text::text_width_at(label.as_bytes(), self.theme.text.body, &self.theme)
    }

    fn button_width(&self, label: &str) -> i32 {
        let d = self.theme.dialog;
        (self.label_width(label) + 2 * d.button_pad).max(d.button_min)
    }

    fn default_label(&self) -> &'static str {
        match self.mode {
            Mode::Open => "Open",
            Mode::Save => "Save",
        }
    }

    fn shown(&self, part: Part) -> bool {
        match part {
            // A footer too narrow for the three buttons drops New Folder, which Command Shift N
            // still asks for.
            Part::NewFolder => {
                let (cancel, ok) = self.footer_buttons();
                let gap = self.theme.space.m;
                self.mode == Mode::Save && self.button_width("New Folder") + gap + cancel + gap + ok <= self.footer().w
            }
            Part::Kind => self.kinds.len() > 1,
            Part::Cancel | Part::Default => true,
        }
    }

    /// Cancel's and the default button's widths: their labels' own, or an equal share of a
    /// footer too narrow for both.
    fn footer_buttons(&self) -> (i32, i32) {
        let gap = self.theme.space.m;
        let ok = self.button_width(self.default_label());
        let cancel = self.button_width("Cancel");
        let room = self.footer().w;
        if cancel + gap + ok <= room {
            (cancel, ok)
        } else {
            let each = ((room - gap) / 2).max(0);
            (each, each)
        }
    }

    /// Where a button is.
    fn part(&self, part: Part) -> Rect {
        let f = self.footer();
        let gap = self.theme.space.m;
        let (cancel, ok) = self.footer_buttons();
        match part {
            Part::Default => Rect::new(f.right() - ok, f.y, ok, f.h),
            Part::Cancel => Rect::new(f.right() - ok - gap - cancel, f.y, cancel, f.h),
            Part::NewFolder => Rect::new(f.x, f.y, self.button_width("New Folder"), f.h),
            Part::Kind => {
                let row = self.top_row();
                let widest = self.kinds.iter().map(|k| self.label_width(&k.label)).max().unwrap_or(0);
                // At most half the row, so the name keeps room beside it.
                let w = (widest + 2 * self.theme.space.l + 16).min(row.w / 2);
                Rect::new(row.right() - w, row.y, w, row.h)
            }
        }
    }

    /// Row `i` of the open kind list, under its button.
    fn kind_row(&self, i: usize) -> Rect {
        let b = self.part(Part::Kind);
        let h = self.theme.row_height;
        Rect::new(b.x, b.bottom() + self.theme.space.xs + self.theme.space.s + i as i32 * h, b.w, h)
    }

    fn kind_list_rect(&self) -> Rect {
        let first = self.kind_row(0);
        let s = self.theme.space.s;
        Rect::new(first.x, first.y - s, first.w, self.kinds.len() as i32 * first.h + 2 * s)
    }

    fn name_label(&self) -> &'static str {
        "Name"
    }

    /// The name field, after its label in the row under the title.
    fn name_rect(&self) -> Rect {
        let row = self.top_row();
        let x = row.x + self.label_width(self.name_label()) + self.theme.space.m;
        let right = if self.kinds.len() > 1 { self.part(Part::Kind).x - self.theme.space.xl } else { row.right() };
        Rect::new(x, row.y, (right - x).clamp(80, 360), row.h)
    }

    fn lay_out(&mut self) {
        let frame = self.frame();
        let line = self.theme.border_width.max(1);
        self.browser.set_rect(Rect::new(frame.x + line, frame.y + line, frame.w - 2 * line, frame.h - 2 * line), &self.theme);
        let rect = self.name_rect();
        if let Some(f) = &mut self.name {
            f.rect = rect;
            f.set_theme(&self.theme);
        }
        self.browser.set_focused(!self.naming);
        self.redraw = true;
        crate::layout::layout_changed();
    }

    // ---- Drawing ----

    /// Dim the window, then draw the panel over it.
    pub fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        let t = theme;
        let d = t.dialog;
        let w = self.window;
        shapes::shade(fb, w.x, w.y, w.w, w.h, d.dim_color, d.dim);
        let p = self.panel();
        self.draw_panel(fb, p, t);
        let pad = self.pad();
        let title_y = p.y + pad;
        text::draw_text_medium_at(fb, self.title.as_bytes(), p.x + pad, title_y, t.text.heading, t.text_primary, t);

        if self.mode == Mode::Save {
            let row = self.top_row();
            text::draw_label_at(fb, self.name_label().as_bytes(), row.x, &row, t.text.body, t.text_secondary, t);
            if let Some(f) = &self.name {
                f.draw(fb, t);
            }
        }
        if self.shown(Part::Kind) {
            self.draw_kind_button(fb, t);
        }

        // The browser, inside a hairline frame.
        let frame = self.frame();
        shapes::fill_rect(fb, frame.x, frame.y, frame.w, frame.h, t.border);
        self.browser.draw(fb, t);

        // The buttons, and why the last choice failed.
        for part in [Part::NewFolder, Part::Cancel, Part::Default] {
            if self.shown(part) {
                self.draw_button(fb, part, t);
            }
        }
        let f = self.footer();
        let left = if self.shown(Part::NewFolder) { self.part(Part::NewFolder).right() + t.space.l } else { f.x };
        let right = self.part(Part::Cancel).x - t.space.l;
        let note = Rect::new(left, f.y, (right - left).max(0), f.h);
        let (message, color) = match &self.error {
            Some(e) => (e.clone(), d.error_text),
            None => (self.status(), t.text_secondary),
        };
        if !message.is_empty() && note.w > 0 {
            // Shortened with an ellipsis where the footer is narrow, cut only between letters, and
            // left out when not even a word's start fits.
            let shown = crate::widget::file_browser::fit(message.as_bytes(), note.w, t.text.small, t);
            if shown.iter().any(u8::is_ascii_alphanumeric) {
                text::draw_label_at(fb, &shown, note.x, &note, t.text.small, color, t);
            }
        }

        if self.kind_list.is_some() {
            self.draw_kind_list(fb, t);
        }
        if let Some((dialog, _)) = &self.question {
            dialog.draw(fb, t);
        }
    }

    /// The quiet line beside the buttons: what the picker is doing, or which files it opens.
    fn status(&self) -> String {
        if let Some(m) = &self.making {
            return format!("Making \u{201c}{}\u{201d}\u{2026}", lossy(path::split(m).1));
        }
        if self.pending.is_some() {
            return "Checking the folder\u{2026}".into();
        }
        match (self.mode, self.kinds.as_slice()) {
            (Mode::Open, [one]) => {
                let endings: Vec<String> = one.extensions.iter().map(|e| e.to_ascii_uppercase()).collect();
                format!("{} ({})", one.label, endings.join(", "))
            }
            _ => String::new(),
        }
    }

    /// The look's floating panel, as the shared dialog draws its own: a soft shadow, then the
    /// group's fill inside a hairline.
    fn draw_panel(&self, fb: &mut FrameBuf, p: Rect, t: &Theme) {
        let d = t.dialog;
        let line = t.border_width;
        let radius = if t.radius > 0 { t.group.radius } else { 0 };
        let layer = (d.shadow / 3).max(12);
        for i in (1..=5).rev() {
            let spread = 2 * i;
            shapes::shade(fb, p.x - spread + 2, p.y - spread + 4 + i, p.w + 2 * spread - 4, p.h + 2 * spread - 4, Color::rgb(0, 0, 0), if i > 3 { layer / 2 } else { layer });
        }
        round(fb, p, radius, t.border);
        round(fb, Rect::new(p.x + line, p.y + line, p.w - 2 * line, p.h - 2 * line), (radius - line).max(0), t.group.back);
    }

    fn draw_button(&self, fb: &mut FrameBuf, part: Part, t: &Theme) {
        let d = t.dialog;
        let r = self.part(part);
        let hovered = self.hover == Some(part);
        let pressed = self.pressed == Some(part) && hovered;
        let label = match part {
            Part::NewFolder => "New Folder",
            Part::Cancel => "Cancel",
            Part::Default => self.default_label(),
            Part::Kind => "",
        };
        if part == Part::Default {
            let enabled = self.can_choose();
            let fill = if !enabled {
                mix(t.accent, t.group.back, 60)
            } else if pressed {
                d.default_active
            } else if hovered {
                d.default_hover
            } else {
                t.accent
            };
            round(fb, r, t.radius.max(0), fill);
            let ink = if enabled { t.text_active } else { mix(t.text_active, t.group.back, 45) };
            text::draw_label(fb, label.as_bytes(), &r, t.text.body, ink, t);
        } else {
            let fill = if pressed { t.widget_bg_active } else if hovered { t.widget_bg_hover } else { t.widget_bg };
            widget::draw_frame(fb, &r, t, fill, false);
            text::draw_label(fb, label.as_bytes(), &r, t.text.body, t.text_primary, t);
        }
    }

    fn draw_kind_button(&self, fb: &mut FrameBuf, t: &Theme) {
        let r = self.part(Part::Kind);
        let hovered = self.hover == Some(Part::Kind) || self.kind_list.is_some();
        let fill = if hovered { t.widget_bg_hover } else { t.widget_bg };
        widget::draw_frame(fb, &r, t, fill, false);
        let label = self.kinds.get(self.kind).map_or("", |k| k.label.as_str());
        text::draw_label_at(fb, label.as_bytes(), r.x + t.space.l, &r, t.text.body, t.text_primary, t);
        // An up-and-down chevron at the right, as a pop-up button shows.
        let cx = r.right() - t.space.l - 4;
        let cy = r.y + r.h / 2;
        for k in 0..4 {
            shapes::fill_rect(fb, cx - k, cy - 2 - 3 + k, 2 * k + 1, 1, t.text_secondary);
            shapes::fill_rect(fb, cx - k, cy + 2 + 3 - k, 2 * k + 1, 1, t.text_secondary);
        }
    }

    fn draw_kind_list(&self, fb: &mut FrameBuf, t: &Theme) {
        let r = self.kind_list_rect();
        let radius = if t.radius > 0 { t.radius + 2 } else { 0 };
        shapes::shade(fb, r.x - 2, r.y + 2, r.w + 4, r.h + 4, Color::rgb(0, 0, 0), 60);
        round(fb, r, radius, t.border);
        let line = t.border_width;
        round(fb, Rect::new(r.x + line, r.y + line, r.w - 2 * line, r.h - 2 * line), (radius - line).max(0), t.group.back);
        for (i, k) in self.kinds.iter().enumerate() {
            let row = self.kind_row(i);
            let inner = Rect::new(row.x + t.space.s, row.y, row.w - 2 * t.space.s, row.h);
            let on = self.kind_list == Some(i);
            if on {
                round(fb, inner, t.radius.max(0), t.accent);
            }
            let ink = if on { t.text_active } else { t.text_primary };
            if i == self.kind {
                // A check before the kind chosen.
                let x = inner.x + t.space.s;
                let y = inner.y + inner.h / 2;
                for k in 0..3 {
                    shapes::fill_rect(fb, x + k, y + k - 1, 1, 2, ink);
                }
                for k in 0..6 {
                    shapes::fill_rect(fb, x + 3 + k, y + 1 - k, 1, 2, ink);
                }
            }
            text::draw_label_at(fb, k.label.as_bytes(), inner.x + t.space.s + 14, &inner, t.text.body, ink, t);
        }
    }

    // ---- The UI tree ----

    /// The picker and its parts, keyed under `key`, in logical units.
    pub fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect) -> Vec<Node> {
        use crate::widget::Widget;
        let mut out = Vec::new();
        let mut root = widget::node(key, parent, Role::Dialog, &self.title, self.panel(), clip);
        root.value = serde_json::json!({
            "folder": lossy(self.browser.folder()),
            "loading": self.loading() || self.pending.is_some(),
            "name": self.name(),
            "kind": self.kind().map(|k| k.label.as_str()),
            "error": self.error.as_deref(),
        });
        out.push(root);
        let browser = format!("{key}/files");
        out.extend(self.browser.tree_nodes(&browser, Some(key), clip, &self.theme));
        if let Some(f) = &self.name {
            let mut n = f.tree_node(&format!("{key}/name"), Some(key), clip);
            n.name = self.name_label().into();
            out.push(n);
        }
        for part in PARTS {
            if !self.shown(part) {
                continue;
            }
            let (id, label) = match part {
                Part::NewFolder => ("new-folder", "New Folder"),
                Part::Kind => ("kind", self.kind().map_or("", |k| k.label.as_str())),
                Part::Cancel => ("cancel", "Cancel"),
                Part::Default => ("default", self.default_label()),
            };
            let mut n = widget::node(&format!("{key}/{id}"), Some(key), Role::Button, label, self.part(part), clip);
            widget::flag(&mut n, Flag::Enabled, part != Part::Default || self.can_choose());
            widget::flag(&mut n, Flag::Hovered, self.hover == Some(part));
            widget::flag(&mut n, Flag::Pressed, self.pressed == Some(part));
            widget::flag(&mut n, Flag::Selected, part == Part::Default);
            widget::flag(&mut n, Flag::Expanded, part == Part::Kind && self.kind_list.is_some());
            out.push(n);
        }
        if self.kind_list.is_some() {
            let list = format!("{key}/kinds");
            out.push(widget::node(&list, Some(key), Role::Menu, "Kinds", self.kind_list_rect(), clip));
            for (i, k) in self.kinds.iter().enumerate() {
                let mut n = widget::node(&format!("{list}/{i}"), Some(&list), Role::Menuitem, &k.label, self.kind_row(i), clip);
                widget::flag(&mut n, Flag::Checked, i == self.kind);
                widget::flag(&mut n, Flag::Hovered, self.kind_list == Some(i));
                out.push(n);
            }
        }
        if let Some((dialog, _)) = &self.question {
            out.extend(dialog.tree_nodes(&format!("{key}/question"), Some(key), clip));
        }
        out
    }
}

/// The picker as a widget, for code that lays out and reports widgets alike (the Widget
/// Gallery). Its rectangle is the panel; the dimmed window around it is drawn too.
impl widget::Widget for FilePicker {
    type Event = PickerEvent;
    fn rect(&self) -> Rect {
        self.panel()
    }
    fn draw(&self, fb: &mut FrameBuf, theme: &Theme) {
        FilePicker::draw(self, fb, theme);
    }
    fn update(&mut self, input: &InputState) -> PickerEvent {
        self.pointer(input, Held::default())
    }
    fn tree_nodes(&self, key: &str, parent: Option<&str>, clip: Rect, _theme: &Theme) -> Vec<Node> {
        FilePicker::tree_nodes(self, key, parent, clip)
    }
}

fn round(fb: &mut FrameBuf, r: Rect, radius: i32, c: Color) {
    if radius > 0 {
        shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, radius, c);
    } else {
        shapes::fill_rect(fb, r.x, r.y, r.w, r.h, c);
    }
}

/// `a` mixed toward `b` by `pct` percent.
fn mix(a: Color, b: Color, pct: u32) -> Color {
    let m = |x: u8, y: u8| ((x as u32 * (100 - pct) + y as u32 * pct) / 100) as u8;
    Color::rgb(m(a.r, b.r), m(a.g, b.g), m(a.b, b.b))
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// "a", "a or b", "a, b, or c".
fn or_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} or {b}"),
        [rest @ .., last] => format!("{}, or {last}", rest.join(", ")),
    }
}
