//! The file manager's window: menus, a toolbar in the browser's path bar (Back, Forward, New
//! Folder, Get Info, Move to Trash), the shared file browser, a progress panel while an
//! operation runs, and a status bar. This module draws and handles in logical units and calls
//! on the file system alone; what only the window system can do (start programs, retitle or
//! close the window) comes back as [`Effect`]s for `bfiles.rs` to carry out.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use breengel::drag::{Answer as Takes, Offer};
use libbreenix::ui_clock;
use libbui::drag::{self, Drag, DragEvent, DragLabel};
use libbui::shortcut::Shortcut;
use libbui::tree::{Flag, Node, Role};
use libbui::widget::dialog::{Dialog, DialogEvent, Kind as ButtonKind};
use libbui::widget::file_browser::icons::{self, Icon, Palette};
use libbui::widget::file_browser::{
    path, Action, Choose, Column, Event as BrowserEvent, FileBrowser, FolderSource, Held, Kind, Place, PlaceIcon, Sort,
};
use libbui::widget::context_menu::ContextMenu;
use libbui::widget::menu_bar::{bar_height, Menu, MenuBar, MenuEvent, MenuItem};
use libbui::widget::progress::{Progress as Bar, ProgressBar, ProgressEvent};
use libbui::widget::tooltip::{Hint, Tooltip};
use libbui::widget::Widget;
use libbui::{drawing as shapes, text, InputState, Key, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use super::history::History;
use super::open;
use super::ops::{Answer, Event as JobEvent, Job, Op, Outcome, Progress};
use super::pasteboard::{Pasteboard, Verb};
use super::trash::Trash;

/// What the window asks of the system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Start this program (a new window, Get Info, or the app for a file).
    Spawn(Vec<String>),
    /// The window's title.
    Title(String),
    /// Close the window and end.
    Quit,
    /// Hand the drag under way to the desktop; `handed_over` follows if it takes it.
    Drag(Offer),
    /// Say what a release of the drag over this window would do.
    Takes(Takes),
    /// A drop on this window has done its work.
    Finish,
}

/// What a drag of files offers: their paths, each ended by a NUL.
pub const FILES: &str = "files";

// Menu actions.
const NEW_WINDOW: u16 = 1;
const NEW_FOLDER: u16 = 2;
const OPEN: u16 = 3;
const CLOSE: u16 = 4;
const INFO: u16 = 5;
const RENAME: u16 = 6;
const DUPLICATE: u16 = 7;
const TRASH: u16 = 8;
const PUT_BACK: u16 = 9;
const EMPTY_TRASH: u16 = 10;
const CUT: u16 = 11;
const COPY: u16 = 12;
const PASTE: u16 = 13;
const SELECT_ALL: u16 = 14;
const HIDDEN: u16 = 15;
const BY_NAME: u16 = 16;
const BY_SIZE: u16 = 17;
const BY_DATE: u16 = 18;
const REFRESH: u16 = 19;
const BACK: u16 = 20;
const FORWARD: u16 = 21;
const ENCLOSING: u16 = 22;
const GO_HOME: u16 = 23;
const GO_SHARED: u16 = 24;
const GO_COMPUTER: u16 = 25;
const GO_TRASH: u16 = 26;
const GO_TO: u16 = 27;

// Dialog answers.
const OK: u32 = 1;
const STOP: u32 = 2;
const SKIP: u32 = 3;
const REPLACE: u32 = 4;
const KEEP_BOTH: u32 = 5;
const EMPTY: u32 = 6;
const CANCEL: u32 = 7;

/// The toolbar's buttons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    Back,
    Forward,
    NewFolder,
    Info,
    Trash,
    /// The status bar's Put Back and Empty Trash buttons, in the Trash.
    PutBack,
    Empty,
}

/// What an open dialog is asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asking {
    /// The running operation's "replace it?".
    Conflict,
    EmptyTrash,
    /// A message with OK.
    Notice,
}

struct Running {
    job: Job,
    bar: ProgressBar,
    /// Select what the operation made, once listed, when it ends in the shown folder.
    select: bool,
    /// It is a drop's: the window the items came from hears when it ends.
    dropped: bool,
}

/// The folder a drop would go into, and its outline.
type Target = (Vec<u8>, Rect);

/// A drag over this window that the desktop carries, from another window or this one.
struct Incoming {
    paths: Vec<Vec<u8>>,
    at: (i32, i32),
    option: bool,
    /// What the desktop last heard a release would do.
    told: Option<Takes>,
    /// The targets at `at` as the rows moved, each with the UI clock's time it became one:
    /// a drop goes into the one there at the release, which this window hears of later.
    aims: Vec<(u64, Option<Target>)>,
}

/// How long a drag is held near the rows' top or bottom before they scroll, so that a quick
/// drop there finds them where they were, and how often they scroll from then on.
const SCROLL_AFTER: Duration = Duration::from_millis(250);
const SCROLL_EVERY: Duration = Duration::from_millis(25);

/// Where the pointer is when it is outside the window: over no row and no control.
pub const OUTSIDE: (i32, i32) = (-1, -1);

/// The status bar's height and the toolbar buttons' size, in logical units.
const STATUS_H: i32 = 30;
const TOOL_W: i32 = 30;
const TOOL_GAP: i32 = 2;

pub struct App {
    w: i32,
    h: i32,
    menu: MenuBar,
    /// The right-click menu, while open.
    context: Option<ContextMenu>,
    browser: FileBrowser,
    history: History,
    home: PathBuf,
    trash: Trash,
    pasteboard: Pasteboard,
    /// Shift and Command (or Control) as the last key events left them, and Option.
    held: Held,
    option: bool,
    dialog: Option<(Dialog, Asking)>,
    running: Option<Running>,
    /// Operations waiting for the running one: whether each selects, and whether it is a drop's.
    queue: VecDeque<(Op, bool, bool)>,
    /// A drag of this window's own, until the desktop takes it over.
    drag: Drag<Vec<Vec<u8>>>,
    incoming: Option<Incoming>,
    /// When the rows next scroll, while a drag is where it scrolls them.
    scroll_at: Option<Instant>,
    /// The drop target under a drag.
    target: Option<Target>,
    /// A press on one of several selected rows: select it alone on release, unless it dragged.
    collapse: Option<Vec<u8>>,
    /// Select these once the shown folder lists them.
    pending_select: Vec<Vec<u8>>,
    /// Edit this name once listed (a new folder).
    pending_rename: Option<Vec<u8>>,
    hover: Option<Tool>,
    pressed: Option<Tool>,
    /// A toolbar button's name, once the pointer has rested on it, and when to look again.
    tooltip: Tooltip,
    tooltip_due: Option<(Instant, u64)>,
    now_ms: u64,
    effects: Vec<Effect>,
    redraw: bool,
    /// The local time now, for the Trash's records.
    local_now: i64,
    title: String,
}

fn bytes(p: &Path) -> Vec<u8> {
    p.as_os_str().as_bytes().to_vec()
}

fn path_of(b: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(b))
}

fn menus() -> Vec<Menu> {
    vec![
        Menu {
            label: b"File",
            items: vec![
                MenuItem::new(b"New Window", NEW_WINDOW, Shortcut::cmd(b'n')),
                MenuItem::new(b"New Folder", NEW_FOLDER, Shortcut::cmd_shift(b'n')),
                MenuItem::new(b"Open", OPEN, Shortcut::cmd(b'o')),
                MenuItem::new(b"Close Window", CLOSE, Shortcut::cmd(b'w')),
                MenuItem::separator(),
                MenuItem::new(b"Get Info", INFO, Shortcut::cmd(b'i')),
                MenuItem::new(b"Rename", RENAME, Shortcut::NONE),
                MenuItem::new(b"Duplicate", DUPLICATE, Shortcut::cmd(b'd')),
                MenuItem::separator(),
                MenuItem::new(b"Move to Trash", TRASH, Shortcut::NONE),
                MenuItem::new(b"Put Back", PUT_BACK, Shortcut::NONE),
                MenuItem::new(b"Empty Trash\xe2\x80\xa6", EMPTY_TRASH, Shortcut::NONE),
            ],
        },
        Menu {
            label: b"Edit",
            items: vec![
                MenuItem::new(b"Cut", CUT, Shortcut::cmd(b'x')),
                MenuItem::new(b"Copy", COPY, Shortcut::cmd(b'c')),
                MenuItem::new(b"Paste", PASTE, Shortcut::cmd(b'v')),
                MenuItem::separator(),
                MenuItem::new(b"Select All", SELECT_ALL, Shortcut::cmd(b'a')),
            ],
        },
        Menu {
            label: b"View",
            items: vec![
                MenuItem::checkable(b"by Name", BY_NAME, Shortcut::NONE, true),
                MenuItem::checkable(b"by Size", BY_SIZE, Shortcut::NONE, false),
                MenuItem::checkable(b"by Date Modified", BY_DATE, Shortcut::NONE, false),
                MenuItem::separator(),
                MenuItem::checkable(b"Show Hidden Files", HIDDEN, Shortcut::cmd_shift(b'.'), false),
                MenuItem::separator(),
                MenuItem::new(b"Refresh", REFRESH, Shortcut::cmd(b'r')),
            ],
        },
        Menu {
            label: b"Go",
            items: vec![
                MenuItem::new(b"Back", BACK, Shortcut::cmd(b'[')),
                MenuItem::new(b"Forward", FORWARD, Shortcut::cmd(b']')),
                MenuItem::new(b"Enclosing Folder", ENCLOSING, Shortcut::NONE),
                MenuItem::separator(),
                MenuItem::new(b"Home", GO_HOME, Shortcut::cmd_shift(b'h')),
                MenuItem::new(b"Shared", GO_SHARED, Shortcut::cmd_shift(b's')),
                MenuItem::new(b"Computer", GO_COMPUTER, Shortcut::cmd_shift(b'c')),
                MenuItem::new(b"Trash", GO_TRASH, Shortcut::cmd_shift(b't')),
                MenuItem::separator(),
                MenuItem::new(b"Go to Folder\xe2\x80\xa6", GO_TO, Shortcut::cmd(b'k')),
            ],
        },
    ]
}

/// A synthetic key with Command held, for menu choices the browser takes as shortcuts.
fn command_key(key: Key, text: &str) -> KeyInput<'_> {
    KeyInput { key, text, ..KeyInput::new(key) }.with_modifiers(false, false, false, true)
}

impl App {
    /// A window `w` by `h` logical units showing `start`, with `places` (Home, Shared while
    /// mounted, Computer; the Trash is added here).
    pub fn new(w: i32, h: i32, home: &Path, start: &Path, places: Vec<Place>, trash: Trash, pasteboard: Pasteboard) -> Self {
        let theme = Theme::active();
        let mut menu = MenuBar::new(Rect::new(0, 0, w, bar_height(Theme::active())), menus());
        menu.layout(theme);
        let browser = FileBrowser::new(Rect::new(0, bar_height(Theme::active()), w, 100), Vec::new(), &bytes(home), &bytes(start), Choose::Many, theme);
        let mut app = Self {
            w,
            h,
            menu,
            context: None,
            history: History::new(browser.folder()),
            browser,
            home: home.to_path_buf(),
            trash,
            pasteboard,
            held: Held::default(),
            option: false,
            dialog: None,
            running: None,
            queue: VecDeque::new(),
            drag: Drag::default(),
            incoming: None,
            scroll_at: None,
            target: None,
            collapse: None,
            pending_select: Vec::new(),
            pending_rename: None,
            hover: None,
            pressed: None,
            tooltip: Tooltip::new(Rect::new(0, 0, w, h)),
            tooltip_due: None,
            now_ms: 0,
            effects: Vec::new(),
            redraw: true,
            local_now: 0,
            title: String::new(),
        };
        app.set_places(places);
        app.lay_out();
        app.retitle();
        app.sync_menus();
        app
    }

    // ---- What the window loop reads and sets ----

    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    pub fn take_redraw(&mut self) -> bool {
        let browser = self.browser.take_redraw();
        std::mem::take(&mut self.redraw) | browser
    }

    /// Whether the loop should wake soon: a folder or an operation is under way, or a drag is
    /// held where it scrolls.
    pub fn busy(&self) -> bool {
        self.scroll_step() != 0 || self.browser.loading() || self.running.is_some() || !self.pending_select.is_empty() || self.pending_rename.is_some()
    }

    pub fn set_time(&mut self, time_ms: u64) {
        self.now_ms = time_ms;
        self.browser.set_time(time_ms);
    }

    /// How long the loop may sleep: until the tooltip is due, or `most`. It shows a tooltip that
    /// is due.
    pub fn rest(&mut self, most: Duration) -> Duration {
        let now = Instant::now();
        if let Some((_, target_ms)) = self.tooltip_due.filter(|(at, _)| *at <= now) {
            self.tooltip_due = None;
            self.redraw |= self.tooltip.tick(target_ms);
        }
        if let Some(delay) = self.tooltip.wake() {
            self.tooltip_due = Some((now + Duration::from_millis(delay), self.now_ms + delay));
        }
        self.tooltip_due.map_or(most, |(at, _)| most.min(at.saturating_duration_since(now)))
    }

    pub fn set_focused(&mut self, focused: bool) {
        self.browser.set_focused(focused);
        if focused {
            // The kernel has no way to watch a folder, so the folders are read again when
            // the person comes back from another program, which may have changed them.
            self.browser.refresh();
        } else {
            self.tooltip.hide();
            self.held = Held::default();
            self.option = false;
            self.context = None;
            self.redraw = true;
        }
    }

    /// The sidebar's places, with the Trash after them.
    pub fn set_places(&mut self, mut places: Vec<Place>) {
        places.push(Place::new(b"Trash", &bytes(&self.trash.files), PlaceIcon::Trash));
        self.browser.set_places(places);
    }

    pub fn resize(&mut self, w: i32, h: i32) {
        if (w, h) != (self.w, self.h) {
            self.w = w;
            self.h = h;
            self.lay_out();
        }
        // A new size in device pixels can be the same in logical units, and still needs drawing.
        self.redraw = true;
    }

    /// Place everything in the window again: its size, what is open, or the font has changed.
    pub fn lay_out(&mut self) {
        let theme = Theme::active();
        self.menu.set_rect(Rect::new(0, 0, self.w, bar_height(Theme::active())));
        self.menu.layout(theme);
        let panel = self.panel_h();
        let top = bar_height(Theme::active());
        let rect = Rect::new(0, top, self.w, (self.h - top - STATUS_H - panel).max(0));
        self.browser.set_rect(rect, theme);
        let lead = 2 * TOOL_W + TOOL_GAP + theme.space.s;
        let trail = 3 * TOOL_W + 2 * TOOL_GAP + theme.space.s;
        self.browser.set_bar_room(lead, trail);
        self.tooltip.set_rect(Rect::new(0, 0, self.w, self.h));
        self.tooltip_due = None;
        if let Some(r) = &mut self.running {
            let pad = theme.space.l;
            let area = Rect::new(rect.x, rect.bottom(), rect.w, panel);
            let inner = Rect::new(area.x + pad + 40, area.y + theme.space.m, area.w - 2 * pad - 40, r.bar.height());
            r.bar.set_rect(inner);
        }
        if let Some((d, _)) = &mut self.dialog {
            d.layout(Rect::new(0, 0, self.w, self.h));
        }
        self.redraw = true;
    }

    fn panel_h(&self) -> i32 {
        let theme = Theme::active();
        self.running.as_ref().map_or(0, |r| r.bar.height() + 2 * theme.space.m + 1)
    }

    fn in_trash(&self) -> bool {
        path::within(self.browser.folder(), &bytes(&self.trash.files))
    }

    /// Whether Put Back applies to `sel`: it is not empty and holds items directly in the
    /// Trash, since an entry inside a trashed folder has no record of where it came from.
    fn can_put_back(&self, sel: &[Vec<u8>]) -> bool {
        !sel.is_empty() && sel.iter().all(|p| self.trash.is_item(&path_of(p)))
    }

    // ---- Input ----

    /// A key press, with the modifiers it carried.
    pub fn key(&mut self, input: &KeyInput<'_>) {
        self.held = Held { shift: input.shift, primary: input.logo || input.ctrl };
        self.option = input.alt;
        self.redraw = true;
        self.tooltip.hide();
        if let Some((d, asking)) = &mut self.dialog {
            let asking = *asking;
            if let DialogEvent::Chose(id) = d.key(input) {
                self.answer(asking, id);
            }
            return;
        }
        if self.drag.is_dragging() {
            if input.key == Key::Escape {
                self.drag.cancel();
                self.target = None;
            }
            return;
        }
        if let Some(m) = &mut self.context {
            let event = m.key(input);
            self.context_event(event);
            return;
        }
        if self.menu.is_open() {
            if let MenuEvent::Activated(a) = self.menu.key(input) {
                self.act(a);
            }
            return;
        }
        if self.browser.renaming() || self.browser.going_to() {
            let e = self.browser.key(input);
            return self.browser_event(e);
        }
        // Return renames, as in the Finder; Command O and Command Down open.
        if input.key == Key::Enter && !input.logo && !input.ctrl {
            return self.act(RENAME);
        }
        if let Some(a) = self.menu.match_key(input) {
            return self.act(a);
        }
        let e = self.browser.key(input);
        self.browser_event(e);
    }

    /// Shift, Control, Option or Command went up or down.
    pub fn modifiers(&mut self, shift: bool, primary: bool, option: bool) {
        self.held = Held { shift, primary };
        if self.option != option {
            self.option = option;
            if self.drag.is_dragging() {
                self.redraw = true;
            }
        }
    }

    pub fn wheel(&mut self, delta_y: i32) {
        self.redraw |= self.tooltip.hide();
        if let Some(m) = &mut self.context {
            m.scroll_by(delta_y.signum());
            self.redraw = true;
        } else if self.dialog.is_none() && !self.menu.is_open() {
            let e = self.browser.wheel(delta_y);
            self.browser_event(e);
        }
    }

    /// Whether the right-click menu is open: the window loop then sends it the right button's
    /// release and moves while that button is held.
    pub fn context_open(&self) -> bool {
        self.context.is_some()
    }

    /// A right press: the browser selects the row under it (or clears the selection on the
    /// list's background) and the context menu opens there.
    pub fn secondary(&mut self, x: i32, y: i32) {
        if self.dialog.is_some() || self.drag.is_dragging() || self.context.is_some() {
            return;
        }
        self.menu.close();
        self.tooltip.hide();
        if let BrowserEvent::ContextMenu { paths, x, y } = self.browser.secondary(x, y) {
            self.sync_menus();
            let items = self.context_items(&paths);
            self.context = Some(ContextMenu::open(items, (x, y), Rect::new(0, 0, self.w, self.h), Theme::active()));
        }
        self.redraw = true;
    }

    /// The right-click menu's items: for the selected items, or for the shown folder.
    fn context_items(&self, paths: &[Vec<u8>]) -> Vec<MenuItem> {
        let item = |label: &'static [u8], action: u16, shortcut: Shortcut, enabled: bool| {
            if enabled { MenuItem::new(label, action, shortcut) } else { MenuItem::disabled(label, action, shortcut) }
        };
        let trash = self.in_trash();
        if paths.is_empty() {
            let mut items = if trash {
                vec![item(b"Empty Trash\xe2\x80\xa6", EMPTY_TRASH, Shortcut::NONE, !self.trash.is_empty())]
            } else {
                vec![
                    item(b"New Folder", NEW_FOLDER, Shortcut::cmd_shift(b'n'), true),
                    MenuItem::separator(),
                    item(b"Paste", PASTE, Shortcut::cmd(b'v'), self.pasteboard.get().is_some()),
                ]
            };
            items.extend([
                MenuItem::separator(),
                item(b"Get Info", INFO, Shortcut::cmd(b'i'), true),
                MenuItem::separator(),
                MenuItem::checkable(b"Show Hidden Files", HIDDEN, Shortcut::cmd_shift(b'.'), self.browser.show_hidden()),
            ]);
            return items;
        }
        if trash {
            return vec![
                item(b"Put Back", PUT_BACK, Shortcut::NONE, self.can_put_back(paths)),
                MenuItem::separator(),
                item(b"Get Info", INFO, Shortcut::cmd(b'i'), true),
                MenuItem::separator(),
                item(b"Empty Trash\xe2\x80\xa6", EMPTY_TRASH, Shortcut::NONE, true),
            ];
        }
        let one = paths.len() == 1;
        vec![
            item(b"Open", OPEN, Shortcut::cmd(b'o'), true),
            MenuItem::separator(),
            item(b"Get Info", INFO, Shortcut::cmd(b'i'), true),
            item(b"Rename", RENAME, Shortcut::NONE, one),
            item(b"Duplicate", DUPLICATE, Shortcut::cmd(b'd'), true),
            MenuItem::separator(),
            item(b"Cut", CUT, Shortcut::cmd(b'x'), true),
            item(b"Copy", COPY, Shortcut::cmd(b'c'), true),
            MenuItem::separator(),
            item(b"Move to Trash", TRASH, Shortcut::NONE, true),
        ]
    }

    fn context_event(&mut self, event: MenuEvent) {
        if self.context.as_ref().is_some_and(|m| m.last_update_redraw()) {
            self.redraw = true;
        }
        match event {
            MenuEvent::Activated(a) => {
                self.context = None;
                self.redraw = true;
                self.act(a);
            }
            MenuEvent::Closed => {
                self.context = None;
                self.redraw = true;
            }
            _ => {}
        }
    }

    /// The left button, a pointer move, or (while the context menu is open) the right button,
    /// at logical coordinates.
    pub fn pointer(&mut self, input: &InputState) {
        let (x, y) = (input.mouse_x, input.mouse_y);
        let covered = self.context.is_some() || self.dialog.is_some() || self.drag.is_dragging() || self.menu.is_open();
        let tools = if covered { Vec::new() } else { self.tool_rects() };
        self.tooltip.update(input, tools.iter().filter(|(t, _)| !matches!(t, Tool::PutBack | Tool::Empty))
            .map(|&(t, control)| Hint { control, text: tool_name(t), shortcut: tool_shortcut(t) }));
        self.redraw |= self.tooltip.last_update_redraw();
        if let Some(m) = &mut self.context {
            let event = m.update(input);
            self.context_event(event);
            return;
        }
        if let Some((d, asking)) = &mut self.dialog {
            let asking = *asking;
            let event = d.update(input);
            if d.last_update_redraw() {
                self.redraw = true;
            }
            if let DialogEvent::Chose(id) = event {
                self.answer(asking, id);
            }
            return;
        }
        if self.drag.is_armed() || self.drag.is_dragging() {
            let window = Rect::new(0, 0, self.w, self.h);
            match self.drag.update(input, window) {
                event @ (DragEvent::Started | DragEvent::Moved(_)) => {
                    if event == DragEvent::Started {
                        self.browser.forget_click();
                    }
                    self.collapse = None;
                    let dragged = self.drag.payload().cloned().unwrap_or_default();
                    if event == DragEvent::Started {
                        let (name, icon) = self.face(&dragged);
                        let data = dragged.iter().flat_map(|p| p.iter().copied().chain([0])).collect();
                        self.effects.push(Effect::Drag(Offer { kind: FILES.into(), name, count: dragged.len() as u32, icon, data }));
                    }
                    self.aim((x, y), &dragged);
                    self.redraw = true;
                    return;
                }
                DragEvent::Dropped { payload, at } => {
                    // The drag gave its payload to the event, so aim with the event's.
                    self.aim(at, &payload);
                    self.drop_on(payload, self.option, false);
                    return;
                }
                DragEvent::Cancelled => {
                    self.target = None;
                    self.redraw = true;
                    return;
                }
                DragEvent::None => {
                    if self.drag.is_dragging() {
                        return;
                    }
                    if !self.drag.is_armed() {
                        // Released before it became a drag: a plain click.
                        if let Some(p) = self.collapse.take() {
                            self.browser.select_only(&p);
                            self.sync_menus();
                        }
                    }
                }
            }
        }
        // The menu bar sees the pointer before the window's content, so its headings' hover
        // follows the pointer; a press that closes an open menu goes no further.
        let was_open = self.menu.is_open();
        if let MenuEvent::Activated(a) = self.menu.update(input, Theme::active()) {
            self.act(a);
        }
        if self.menu.last_update_redraw() {
            self.redraw = true;
        }
        if was_open || self.menu.is_open() || y < bar_height(Theme::active()) {
            return;
        }
        if let Some(r) = &mut self.running {
            if r.bar.update(input) == ProgressEvent::Cancel {
                r.job.cancel();
                self.redraw = true;
            }
        }
        // The toolbar and the status bar's button.
        let tool = self.tool_at(x, y);
        if tool != self.hover {
            self.hover = tool;
            self.redraw = true;
        }
        if input.mouse_pressed && tool.is_some() {
            self.pressed = tool;
            self.redraw = true;
            return;
        }
        if input.mouse_released {
            if let Some(p) = self.pressed.take() {
                self.redraw = true;
                if tool == Some(p) && self.tool_enabled(p) {
                    self.press_tool(p);
                }
                return;
            }
        }
        // A press on one of several selected rows keeps the selection, to drag it together.
        if input.mouse_pressed && !self.held.shift && !self.held.primary && !self.browser.renaming() {
            if let Some(p) = self.browser.path_at(x, y) {
                let sel = self.browser.selection();
                if sel.len() > 1 && sel.contains(&p) {
                    self.collapse = Some(p);
                    self.drag.arm((x, y), sel);
                    return;
                }
            }
        }
        let e = self.browser.pointer(input, self.held);
        self.browser_event(e);
        if input.mouse_pressed && !self.browser.renaming() && !self.browser.going_to() {
            if let Some(p) = self.browser.path_at(x, y) {
                let sel = self.browser.selection();
                if sel.contains(&p) {
                    self.drag.arm((x, y), sel);
                }
            }
        }
    }

    /// The pointer left the window with no button held.
    pub fn pointer_leave(&mut self, time_ms: u64) {
        self.pointer(&InputState::from_raw(OUTSIDE.0, OUTSIDE.1, 0, 0, time_ms));
        // It is above the menu bar's bottom there, so the rows have not heard of it.
        self.unhover();
    }

    /// The compositor took the pointer.
    pub fn pointer_cancel(&mut self) {
        if self.drag.is_armed() || self.drag.is_dragging() {
            self.drag.cancel();
        }
        self.browser.forget_click();
        self.tooltip.hide();
        self.target = None;
        self.hover = None;
        self.pressed = None;
        self.context = None;
        self.redraw = true;
    }

    /// Escape and the close box: what a window close asks.
    pub fn close(&mut self) {
        self.act(CLOSE);
    }

    // ---- Drag and drop ----

    /// Whether a drag of this window's own is under way.
    pub fn dragging(&self) -> bool {
        self.drag.is_dragging()
    }

    /// The desktop has taken this window's drag: it comes back as `drag_over` while it is over
    /// this window.
    pub fn handed_over(&mut self) {
        self.drag.cancel();
        self.target = None;
        self.unhover();
    }

    /// A drag the desktop carries is at (`x`, `y`) over this window, with Option held or not.
    /// `read` gives the files it drags, if that is what they are.
    pub fn drag_over(&mut self, at: (i32, i32), option: bool, read: impl FnOnce() -> Option<Vec<u8>>) {
        let (paths, mut aims) = match self.incoming.take() {
            Some(i) if i.at == at => (i.paths, i.aims),
            Some(i) => (i.paths, Vec::new()),
            None => {
                self.scroll_at = None;
                self.menu.close();
                self.context = None;
                self.tooltip.hide();
                self.unhover();
                let data = read().unwrap_or_default();
                let paths = data.split(|&b| b == 0).filter(|p| p.first() == Some(&b'/')).map(<[u8]>::to_vec).collect();
                (paths, Vec::new())
            }
        };
        self.aim(at, &paths);
        aims.push((ui_clock::now_ns(), self.target.clone()));
        self.incoming = Some(Incoming { paths, at, option, told: None, aims });
        // An answer not sent yet was for an earlier point.
        self.effects.retain(|e| !matches!(e, Effect::Takes(_)));
        self.tell();
    }

    /// Tell the desktop what a release would do: for each point the drag comes to, and when the
    /// rows move under it.
    fn tell(&mut self) {
        let Some(i) = &mut self.incoming else { return };
        let takes = match &self.target {
            None => Takes::No,
            Some((folder, _)) if i.option && path_of(folder) != self.trash.files => Takes::Copy,
            Some(_) => Takes::Move,
        };
        if i.told != Some(takes) {
            i.told = Some(takes);
            self.effects.push(Effect::Takes(takes));
        }
    }

    /// The desktop's drag left this window, or was cancelled.
    pub fn drag_leave(&mut self) {
        self.incoming = None;
        self.target = None;
        self.redraw = true;
    }

    /// The desktop's drag was released at (`x`, `y`), when the UI clock was at `released`.
    pub fn drag_drop(&mut self, at: (i32, i32), option: bool, released: u64) {
        let (paths, aims) = match self.incoming.take() {
            Some(i) if i.at == at => (i.paths, i.aims),
            i => (i.map(|i| i.paths).unwrap_or_default(), Vec::new()),
        };
        self.aim(at, &paths);
        // The rows may have moved since. The first target stands for a release this window
        // had not caught up with.
        if let Some((_, then)) = aims.iter().rfind(|(since, _)| *since <= released).or(aims.first()) {
            self.target = then.clone().filter(|_| self.dialog.is_none());
        }
        self.drop_on(paths, option, true);
    }

    /// A drag that began in this window is over, and so is what its drop did.
    pub fn drag_ended(&mut self) {
        self.browser.refresh();
        self.redraw = true;
    }

    /// No row or place is under the pointer: a drag has it.
    fn unhover(&mut self) {
        self.browser.pointer(&InputState::from_raw(-1, -1, 0, 0, self.now_ms), Held::default());
        self.hover = None;
        self.redraw = true;
    }

    /// The name and icon a drag of `items` shows.
    fn face(&self, items: &[Vec<u8>]) -> (String, Option<Kind>) {
        let Some(first) = items.first() else { return Default::default() };
        let name = String::from_utf8_lossy(path::split(first).1).into_owned();
        (name, self.browser.entry_at(first).map(|e| e.kind()))
    }

    /// How far a drag under way scrolls the rows now: it is near their top or bottom.
    fn scroll_step(&self) -> i32 {
        let at = self.incoming.as_ref().filter(|i| !i.paths.is_empty()).map(|i| i.at).or(self.drag.at());
        at.filter(|_| self.dialog.is_none()).map_or(0, |at| drag::edge_scroll(at, self.browser.list_rect()))
    }

    /// Scroll the rows under a drag, whether or not the pointer moves.
    fn scroll_under_drag(&mut self) {
        let step = self.scroll_step();
        if step == 0 {
            self.scroll_at = None;
            return;
        }
        let now = Instant::now();
        if now < *self.scroll_at.get_or_insert(now + SCROLL_AFTER) {
            return;
        }
        self.scroll_at = Some(now + SCROLL_EVERY);
        self.browser.scroll_by(step);
    }

    /// Aim a drag under way again: a key, the wheel, an edge, or a new listing may have moved the
    /// rows under a still pointer, and the desktop does not tell of that.
    fn aim_again(&mut self) {
        if let Some(mut i) = self.incoming.take() {
            self.aim(i.at, &i.paths);
            if i.aims.last().is_none_or(|(_, last)| *last != self.target) {
                i.aims.push((ui_clock::now_ns(), self.target.clone()));
            }
            self.incoming = Some(i);
            self.tell();
        } else if let (Some(at), Some(dragged)) = (self.drag.at(), self.drag.payload().cloned()) {
            self.aim(at, &dragged);
        }
    }

    /// Find the drop target under a point: a folder that is not one of the dragged items,
    /// nor inside one, not the folder they are already in, and not inside a trashed item.
    fn aim(&mut self, (x, y): (i32, i32), dragged: &[Vec<u8>]) {
        let open = self.dialog.is_none();
        let target = self.browser.drop_target_at(x, y).filter(|(folder, _)| {
            let into_itself = dragged.iter().any(|d| path::within(folder, d));
            let already_there = dragged.iter().all(|d| path::split(d).0 == folder.as_slice());
            open && !into_itself && !already_there && self.trash.takes_drops(&path_of(folder))
        });
        self.redraw |= target != self.target;
        self.target = target;
    }

    /// Move or copy the dragged items into the target; `dropped` when the desktop carried them.
    fn drop_on(&mut self, payload: Vec<Vec<u8>>, copy: bool, dropped: bool) {
        self.redraw = true;
        let Some((folder, _)) = self.target.take() else {
            if dropped {
                self.effects.push(Effect::Finish);
            }
            return;
        };
        let sources: Vec<PathBuf> = payload.iter().map(|p| path_of(p)).collect();
        let into = path_of(&folder);
        if into == self.trash.files {
            let op = Op::Trash { sources, trash: self.trash.clone(), now: self.local_now };
            return self.start_for(op, false, dropped);
        }
        let op = if copy { Op::Copy { sources, into } } else { Op::Move { sources, into } };
        self.start_for(op, true, dropped);
    }

    // ---- Actions ----

    fn act(&mut self, action: u16) {
        self.redraw = true;
        let sel = self.browser.selection();
        match action {
            NEW_WINDOW => self.spawn(vec![SELF.into(), String::from_utf8_lossy(self.browser.folder()).into_owned()]),
            NEW_FOLDER => self.new_folder(),
            OPEN => {
                let e = self.browser.key(&command_key(Key::Char, "o"));
                self.browser_event(e);
            }
            CLOSE => self.effects.push(Effect::Quit),
            INFO => self.info(&sel),
            RENAME => {
                if let [one] = sel.as_slice() {
                    if !self.in_trash() {
                        self.browser.begin_rename(one);
                    }
                }
            }
            DUPLICATE if !sel.is_empty() && !self.in_trash() => {
                self.start(Op::Duplicate { sources: sel.iter().map(|p| path_of(p)).collect() }, true)
            }
            TRASH if !sel.is_empty() => self.to_trash(&sel),
            PUT_BACK if self.can_put_back(&sel) => {
                self.start(Op::PutBack { items: sel.iter().map(|p| path_of(p)).collect(), trash: self.trash.clone() }, false)
            }
            EMPTY_TRASH => self.ask_empty(),
            CUT | COPY if !sel.is_empty() => {
                let verb = if action == CUT { Verb::Cut } else { Verb::Copy };
                let paths: Vec<PathBuf> = sel.iter().map(|p| path_of(p)).collect();
                if let Err(e) = self.pasteboard.put(verb, &paths) {
                    self.notice("The items couldn\u{2019}t be put aside to paste.", &e.to_string());
                }
                self.sync_menus();
            }
            PASTE => self.paste(),
            SELECT_ALL => {
                let e = self.browser.key(&command_key(Key::Char, "a"));
                self.browser_event(e);
            }
            HIDDEN => {
                let on = !self.browser.show_hidden();
                self.browser.set_show_hidden(on);
            }
            BY_NAME | BY_SIZE | BY_DATE => {
                let column = match action {
                    BY_NAME => Column::Name,
                    BY_SIZE => Column::Size,
                    _ => Column::Modified,
                };
                // Sizes and dates read largest and newest first.
                self.browser.set_sort(Sort { column, ascending: column == Column::Name });
            }
            REFRESH => self.browser.refresh(),
            BACK => {
                if let Some(f) = self.history.back() {
                    self.browser.show(&f);
                    self.arrived();
                }
            }
            FORWARD => {
                if let Some(f) = self.history.forward() {
                    self.browser.show(&f);
                    self.arrived();
                }
            }
            ENCLOSING => {
                let e = self.browser.key(&command_key(Key::Up, ""));
                self.browser_event(e);
            }
            GO_HOME => self.go(&bytes(&self.home.clone())),
            GO_SHARED => {
                let shared = self.browser.places().iter().find(|p| p.icon == PlaceIcon::Shared).map(|p| p.path.clone());
                match shared {
                    Some(p) => self.go(&p),
                    None => self.notice("The family share isn\u{2019}t connected.", "Shared appears in the sidebar while the share is mounted at /mnt/shared."),
                }
            }
            GO_COMPUTER => self.go(b"/"),
            GO_TRASH => self.go(&bytes(&self.trash.files.clone())),
            GO_TO => self.browser.open_go_to(),
            _ => {}
        }
        self.sync_menus();
    }

    fn go(&mut self, folder: &[u8]) {
        if folder != self.browser.folder() {
            self.browser.show(folder);
            self.history.visit(folder);
            self.arrived();
        }
    }

    /// After the shown folder changed.
    fn arrived(&mut self) {
        self.retitle();
        self.sync_menus();
        self.redraw = true;
    }

    fn retitle(&mut self) {
        let folder = self.browser.folder().to_vec();
        let named = self.browser.places().iter().find(|p| p.path == folder).map(|p| String::from_utf8_lossy(&p.name).into_owned());
        let title = named.unwrap_or_else(|| match path::split(&folder).1 {
            b"" => "Computer".into(),
            n => String::from_utf8_lossy(n).into_owned(),
        });
        if title != self.title {
            self.title = title.clone();
            self.effects.push(Effect::Title(title));
        }
    }

    fn spawn(&mut self, argv: Vec<String>) {
        self.effects.push(Effect::Spawn(argv));
    }

    fn info(&mut self, sel: &[Vec<u8>]) {
        let targets: Vec<Vec<u8>> = if sel.is_empty() { vec![self.browser.folder().to_vec()] } else { sel.to_vec() };
        // One window for each, up to a handful.
        for p in targets.iter().take(8) {
            self.spawn(vec![SELF.into(), "--info".into(), String::from_utf8_lossy(p).into_owned()]);
        }
    }

    fn new_folder(&mut self) {
        if self.in_trash() {
            return;
        }
        let folder = path_of(self.browser.folder());
        let made = super::ops::free_name(&folder, b"untitled folder", "", true);
        let first = folder.join("untitled folder");
        let target = if first.symlink_metadata().is_err() { first } else { made };
        match std::fs::create_dir(&target) {
            Ok(()) => {
                self.browser.refresh();
                self.pending_rename = Some(bytes(&target));
            }
            Err(e) => self.notice("The folder couldn\u{2019}t be made.", &e.to_string()),
        }
    }

    fn to_trash(&mut self, sel: &[Vec<u8>]) {
        if self.in_trash() {
            return self.act(PUT_BACK);
        }
        let sources: Vec<PathBuf> = sel.iter().map(|p| path_of(p)).collect();
        for s in &sources {
            self.history.forget(&bytes(s));
        }
        self.start(Op::Trash { sources, trash: self.trash.clone(), now: self.local_now }, false);
    }

    fn paste(&mut self) {
        if self.in_trash() {
            return;
        }
        let Some((verb, sources)) = self.pasteboard.get() else { return };
        let into = path_of(self.browser.folder());
        let op = match verb {
            Verb::Copy => Op::Copy { sources, into },
            Verb::Cut => {
                // A Cut pastes once.
                self.pasteboard.clear();
                Op::Move { sources, into }
            }
        };
        self.start(op, true);
    }

    fn ask_empty(&mut self) {
        if self.trash.is_empty() {
            return;
        }
        let d = Dialog::new(
            "Are you sure you want to permanently erase the items in the Trash?",
            "You can\u{2019}t undo this action.",
        )
        .button(CANCEL, "Cancel", ButtonKind::Cancel)
        .button(EMPTY, "Empty Trash", ButtonKind::Destructive);
        self.open_dialog(d, Asking::EmptyTrash);
    }

    fn notice(&mut self, title: &str, message: &str) {
        let d = Dialog::new(title, message).button(OK, "OK", ButtonKind::Default);
        self.open_dialog(d, Asking::Notice);
    }

    fn open_dialog(&mut self, d: Dialog, asking: Asking) {
        self.menu.close();
        self.dialog = Some((d.open(Rect::new(0, 0, self.w, self.h), Theme::active()), asking));
        self.redraw = true;
    }

    fn answer(&mut self, asking: Asking, id: u32) {
        self.dialog = None;
        self.redraw = true;
        match asking {
            Asking::Conflict => {
                let answer = match id {
                    REPLACE => Answer::Replace,
                    KEEP_BOTH => Answer::KeepBoth,
                    SKIP => Answer::Skip,
                    _ => Answer::Stop,
                };
                if let Some(r) = &self.running {
                    r.job.answer(answer);
                }
            }
            Asking::EmptyTrash if id == EMPTY => self.start(Op::EmptyTrash { trash: self.trash.clone() }, false),
            _ => {}
        }
    }

    // ---- Operations ----

    fn start(&mut self, op: Op, select: bool) {
        self.start_for(op, select, false);
    }

    fn start_for(&mut self, op: Op, select: bool, dropped: bool) {
        if self.running.is_some() {
            self.queue.push_back((op, select, dropped));
            return;
        }
        let title = op.title();
        match Job::start(op) {
            Ok(job) => {
                let bar = ProgressBar::new(Rect::new(0, 0, 200, 40)).title(title).detail("Preparing\u{2026}").cancellable(true);
                self.running = Some(Running { job, bar, select, dropped });
                self.lay_out();
            }
            Err(e) => {
                self.notice("The operation couldn\u{2019}t start.", &e.to_string());
                if dropped {
                    self.effects.push(Effect::Finish);
                }
            }
        }
    }

    /// Take in what folder reads and the running operation have done.
    pub fn exchange(&mut self, source: &mut dyn FolderSource) {
        if let Some(clock) = source.clock() {
            self.local_now = clock.now + (clock.offset)(clock.now);
        }
        if self.browser.exchange(source) {
            self.redraw = true;
        }
        // A Go to Folder that waited for its folder's listing moves the window now.
        match self.browser.take_event() {
            BrowserEvent::None => {}
            went => self.browser_event(went),
        }
        self.poll_job();
        self.scroll_under_drag();
        if !self.pending_select.is_empty() {
            let wanted = std::mem::take(&mut self.pending_select);
            if wanted.iter().any(|p| self.browser.entry_at(p).is_some()) {
                self.browser.select_paths(&wanted);
                self.sync_menus();
            } else if wanted.iter().any(|p| path::split(p).0 == self.browser.folder()) && self.browser.loading() {
                self.pending_select = wanted;
            }
        }
        if let Some(p) = self.pending_rename.clone() {
            if self.browser.entry_at(&p).is_some() {
                self.pending_rename = None;
                self.browser.begin_rename(&p);
            } else if !self.browser.loading() && self.browser.listing(path::split(&p).0).is_none() {
                self.pending_rename = None;
            }
        }
        // Last, so that it sees the rows as the window is about to draw them.
        self.aim_again();
    }

    fn poll_job(&mut self) {
        let Some(r) = &mut self.running else { return };
        let mut finished = None;
        let mut ask = None;
        for e in r.job.poll() {
            match e {
                JobEvent::Progress(p) => {
                    r.bar.set(Bar::Fraction(p.fraction()));
                    r.bar.set_detail(Some(detail(&p)));
                    self.redraw = true;
                }
                JobEvent::Ask { name, .. } => ask = Some(name),
                JobEvent::Done(outcome) => finished = Some(outcome),
            }
        }
        if let Some(name) = ask {
            let d = Dialog::new(
                &format!("An item named \u{201c}{name}\u{201d} already exists in this location."),
                "Do you want to replace it with the one you\u{2019}re moving or copying?",
            )
            .button(STOP, "Stop", ButtonKind::Cancel)
            .button(SKIP, "Skip", ButtonKind::Plain)
            .button(REPLACE, "Replace", ButtonKind::Destructive)
            .button(KEEP_BOTH, "Keep Both", ButtonKind::Default);
            self.open_dialog(d, Asking::Conflict);
        }
        if let Some(outcome) = finished {
            self.finish(outcome);
        }
    }

    fn finish(&mut self, outcome: Outcome) {
        let (select, dropped) = self.running.take().map_or((false, false), |r| (r.select, r.dropped));
        if dropped {
            self.effects.push(Effect::Finish);
        }
        self.browser.refresh();
        if select {
            let here = self.browser.folder().to_vec();
            self.pending_select = outcome.done.iter().map(|p| bytes(p)).filter(|p| path::split(p).0 == here.as_slice()).collect();
        }
        if let Some(first) = outcome.errors.first() {
            let more = outcome.errors.len() - 1;
            let message = if more == 0 { first.clone() } else { format!("{first}\n\u{2026}and {more} more.") };
            self.notice("Some items couldn\u{2019}t be finished.", &message);
        }
        self.lay_out();
        if let Some((op, select, dropped)) = self.queue.pop_front() {
            self.start_for(op, select, dropped);
        }
        self.sync_menus();
    }

    // ---- The browser's reports ----

    fn browser_event(&mut self, e: BrowserEvent) {
        match e {
            BrowserEvent::Navigated(folder) => {
                self.history.visit(&folder);
                self.arrived();
            }
            BrowserEvent::SelectionChanged => self.sync_menus(),
            BrowserEvent::Open(paths) => self.open(&paths),
            BrowserEvent::Action(action, paths) => match action {
                Action::Copy => self.act(COPY),
                Action::Cut => self.act(CUT),
                Action::Paste => self.act(PASTE),
                Action::Trash => self.to_trash(&paths),
                Action::Info => self.info(&paths),
                Action::NewFolder => self.new_folder(),
                Action::Duplicate => self.act(DUPLICATE),
            },
            BrowserEvent::Renamed { from, to } => self.rename(&from, &to),
            BrowserEvent::ContextMenu { .. } | BrowserEvent::Cancel | BrowserEvent::None | BrowserEvent::Unhandled => {}
        }
        self.redraw = true;
    }

    fn open(&mut self, paths: &[Vec<u8>]) {
        for p in paths.iter().take(8) {
            let Some(entry) = self.browser.entry_at(p).cloned() else { continue };
            match open::command(&String::from_utf8_lossy(p), &entry) {
                Ok(argv) => self.spawn(argv),
                Err(why) => {
                    self.notice(&format!("\u{201c}{}\u{201d} can\u{2019}t be opened.", String::from_utf8_lossy(&entry.name)), &why);
                    break;
                }
            }
        }
    }

    fn rename(&mut self, from: &[u8], to: &[u8]) {
        let (src, dst) = (path_of(from), path_of(to));
        if dst.symlink_metadata().is_ok() {
            let name = String::from_utf8_lossy(path::split(to).1).into_owned();
            self.notice(&format!("The name \u{201c}{name}\u{201d} is already taken."), "Please choose a different name.");
            return;
        }
        match std::fs::rename(&src, &dst) {
            Ok(()) => {
                self.history.forget(from);
                self.browser.refresh();
                self.pending_select = vec![to.to_vec()];
            }
            Err(e) => self.notice("The item couldn\u{2019}t be renamed.", &e.to_string()),
        }
    }

    /// Menu items enabled for the selection and place, and the View checks.
    fn sync_menus(&mut self) {
        let sel = !self.browser.selection().is_empty();
        let one = self.browser.selection().len() == 1;
        let trash = self.in_trash();
        let put_back = self.can_put_back(&self.browser.selection());
        let m = &mut self.menu;
        m.set_enabled(OPEN, sel);
        m.set_enabled(INFO, true);
        m.set_enabled(RENAME, one && !trash);
        m.set_enabled(DUPLICATE, sel && !trash);
        m.set_enabled(TRASH, sel && !trash);
        m.set_enabled(PUT_BACK, put_back);
        m.set_enabled(EMPTY_TRASH, !self.trash.is_empty());
        m.set_enabled(CUT, sel && !trash);
        m.set_enabled(COPY, sel);
        m.set_enabled(PASTE, !trash && self.pasteboard.get().is_some());
        m.set_enabled(NEW_FOLDER, !trash);
        m.set_enabled(BACK, self.history.can_back());
        m.set_enabled(FORWARD, self.history.can_forward());
        m.set_enabled(ENCLOSING, self.browser.folder() != b"/");
        let sort = self.browser.sort().column;
        m.set_checked(BY_NAME, sort == Column::Name);
        m.set_checked(BY_SIZE, sort == Column::Size);
        m.set_checked(BY_DATE, sort == Column::Modified);
        m.set_checked(HIDDEN, self.browser.show_hidden());
        self.redraw = true;
    }

    // ---- The toolbar ----

    fn tool_rects(&self) -> Vec<(Tool, Rect)> {
        let theme = Theme::active();
        let bar = self.browser.bar_rect();
        let h = theme.control_height;
        let y = bar.y + (bar.h - h) / 2;
        let mut out = Vec::new();
        let x = bar.x + theme.space.m;
        out.push((Tool::Back, Rect::new(x, y, TOOL_W, h)));
        out.push((Tool::Forward, Rect::new(x + TOOL_W + TOOL_GAP, y, TOOL_W, h)));
        let right = bar.right() - theme.space.m;
        for (i, t) in [Tool::Trash, Tool::Info, Tool::NewFolder].into_iter().enumerate() {
            out.push((t, Rect::new(right - (i as i32 + 1) * TOOL_W - i as i32 * TOOL_GAP, y, TOOL_W, h)));
        }
        if self.in_trash() {
            let empty = self.status_button(Tool::Empty, self.status_rect().right());
            out.push((Tool::PutBack, self.status_button(Tool::PutBack, empty.x - TOOL_GAP * 3)));
            out.push((Tool::Empty, empty));
        }
        out
    }

    /// A status bar button whose right edge is `right` (less the margin).
    fn status_button(&self, tool: Tool, right: i32) -> Rect {
        let theme = Theme::active();
        let status = self.status_rect();
        let w = text::text_width_at(status_label(tool).as_bytes(), theme.text.small, theme) + 2 * theme.space.l;
        Rect::new(right - w - theme.space.m, status.y + 5, w, status.h - 9)
    }

    fn status_rect(&self) -> Rect {
        Rect::new(0, self.h - STATUS_H, self.w, STATUS_H)
    }

    fn tool_at(&self, x: i32, y: i32) -> Option<Tool> {
        self.tool_rects().into_iter().find(|(_, r)| r.contains(x, y)).map(|(t, _)| t)
    }

    fn tool_enabled(&self, t: Tool) -> bool {
        let sel = !self.browser.selection().is_empty();
        match t {
            Tool::Back => self.history.can_back(),
            Tool::Forward => self.history.can_forward(),
            Tool::NewFolder => !self.in_trash(),
            Tool::Info => true,
            Tool::Trash => sel && !self.in_trash(),
            Tool::PutBack => self.can_put_back(&self.browser.selection()),
            Tool::Empty => !self.trash.is_empty(),
        }
    }

    fn press_tool(&mut self, t: Tool) {
        match t {
            Tool::Back => self.act(BACK),
            Tool::Forward => self.act(FORWARD),
            Tool::NewFolder => self.act(NEW_FOLDER),
            Tool::Info => self.act(INFO),
            Tool::Trash => self.act(TRASH),
            Tool::PutBack => self.act(PUT_BACK),
            Tool::Empty => self.act(EMPTY_TRASH),
        }
    }

    // ---- Drawing ----

    pub fn draw(&self, fb: &mut Surface) {
        let theme = Theme::active();
        let t = theme;
        shapes::fill_rect(fb, 0, 0, self.w, self.h, t.panel_bg);
        self.browser.draw(fb, t);

        // Toolbar buttons in the path bar.
        let palette = Palette::of(t);
        for (tool, r) in self.tool_rects() {
            if matches!(tool, Tool::PutBack | Tool::Empty) {
                continue;
            }
            let enabled = self.tool_enabled(tool);
            if enabled && self.pressed == Some(tool) && self.hover == Some(tool) {
                shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, t.radius, t.widget_bg_active);
            } else if enabled && self.hover == Some(tool) {
                shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, t.radius, t.widget_bg_hover);
            }
            let icon = match tool {
                Tool::Back => Icon::Back,
                Tool::Forward => Icon::Forward,
                Tool::NewFolder => Icon::NewFolder,
                Tool::Info => Icon::Info,
                Tool::Trash | Tool::PutBack | Tool::Empty => Icon::Trash,
            };
            let ink = if enabled { t.text_primary } else { icons::mix(t.text_secondary, t.panel_bg, 130) };
            let p = Palette { mark: icons::mix(ink, t.panel_bg, 40), place: icons::mix(ink, t.panel_bg, 40), ..palette };
            let size = 16;
            icons::draw(fb, icon, r.x + (r.w - size) / 2, r.y + (r.h - size) / 2, size, &p);
        }

        if let Some((_, r)) = &self.target {
            drag::draw_drop_target(fb, *r, t);
        }

        // The progress panel.
        if let Some(run) = &self.running {
            let list = self.browser.rect();
            let area = Rect::new(0, list.bottom(), self.w, self.panel_h());
            shapes::fill_rect(fb, area.x, area.y, area.w, area.h, t.sidebar.back);
            shapes::fill_rect(fb, area.x, area.y, area.w, 1, t.separator);
            let pad = t.space.l;
            let icon_y = area.y + (area.h - 28) / 2;
            icons::draw(fb, Icon::Folder, pad, icon_y, 28, &palette);
            run.bar.draw(fb, t);
        }

        // The status bar.
        let s = self.status_rect();
        shapes::fill_rect(fb, s.x, s.y, s.w, s.h, t.sidebar.back);
        shapes::fill_rect(fb, s.x, s.y, s.w, 1, t.separator);
        let line = self.status_line();
        let lw = text::text_width_at(line.as_bytes(), t.text.small, t);
        let center = Rect::new(s.x, s.y + 1, s.w, s.h - 1);
        text::draw_label_at(fb, line.as_bytes(), s.x + (s.w - lw) / 2, &center, t.text.small, t.text_secondary, t);
        for (tool, r) in self.tool_rects().into_iter().filter(|(tool, _)| matches!(tool, Tool::PutBack | Tool::Empty)) {
            let enabled = self.tool_enabled(tool);
            let back = match (enabled, self.hover == Some(tool), self.pressed == Some(tool)) {
                (true, true, true) => t.widget_bg_active,
                (true, true, false) => t.widget_bg_hover,
                _ => t.widget_bg,
            };
            shapes::rounded_rect(fb, r.x, r.y, r.w, r.h, t.radius, t.border);
            shapes::rounded_rect(fb, r.x + 1, r.y + 1, r.w - 2, r.h - 2, (t.radius - 1).max(0), back);
            let ink = if enabled { t.text_primary } else { t.text_secondary };
            let label = status_label(tool);
            let lw = text::text_width_at(label.as_bytes(), t.text.small, t);
            text::draw_label_at(fb, label.as_bytes(), r.x + (r.w - lw) / 2, &r, t.text.small, ink, t);
        }

        self.tooltip.draw(fb, t);
        // Menus over everything but a drag and a dialog.
        self.menu.draw(fb, t);
        if let Some(m) = &self.context {
            m.draw(fb, t);
        }
        if let (true, Some(at), Some(items)) = (self.drag.is_dragging(), self.drag.at(), self.drag.payload()) {
            let (name, icon) = self.face(items);
            drag::draw_drag_label(fb, at, &DragLabel { icon, name: &name, count: items.len(), copying: self.option }, t);
        }
        if let Some((d, _)) = &self.dialog {
            d.draw(fb, t);
        }
    }

    /// "12 items", "3 of 12 selected", or what the Trash holds.
    fn status_line(&self) -> String {
        let shown = match self.browser.listing(self.browser.folder()) {
            Some(Ok(entries)) => entries.iter().filter(|e| self.browser.show_hidden() || e.name.first() != Some(&b'.')).count(),
            _ => 0,
        };
        let sel = self.browser.selection().len();
        let items = |n: usize| if n == 1 { "1 item".to_string() } else { format!("{n} items") };
        if sel > 0 { format!("{sel} of {} selected", items(shown)) } else { items(shown) }
    }

    /// The window's UI tree nodes, in logical units.
    pub fn tree_nodes(&self) -> Vec<Node> {
        let theme = Theme::active();
        let whole = Rect::new(0, 0, self.w, self.h);
        let mut out = Vec::new();
        out.extend(self.menu.tree_nodes("menu", Some("root"), whole, theme));
        let mut browser = self.browser.tree_nodes("browser", Some("root"), whole, theme);
        if let Some((_, r)) = &self.target {
            // The rows' empty space stands for the shown folder; otherwise a row or a place.
            let (x, y) = (i64::from(r.x + r.w / 2), i64::from(r.y + r.h / 2));
            let all = *r == self.browser.list_rect();
            let marked = browser.iter_mut().find(|n| {
                let [bx, by, bw, bh] = n.bounds;
                if all { n.key == "browser/rows" } else { n.role == Role::Listitem && x >= bx && x < bx + bw && y >= by && y < by + bh }
            });
            if let Some(n) = marked {
                n.flags.push(Flag::Hovered);
            }
        }
        out.extend(browser);
        if let (true, Some(at), Some(items)) = (self.drag.is_dragging(), self.drag.at(), self.drag.payload()) {
            let (name, icon) = self.face(items);
            let label = DragLabel { icon, name: &name, count: items.len(), copying: self.option };
            out.push(drag::drag_label_node("drag-label", Some("root"), at, &label, whole, theme));
        }
        for (tool, r) in self.tool_rects() {
            let name = tool_name(tool);
            let mut flags = vec![Flag::Visible];
            if self.tool_enabled(tool) {
                flags.push(Flag::Enabled);
            }
            if self.hover == Some(tool) {
                flags.push(Flag::Hovered);
            }
            out.push(node(&format!("tool-{name}"), Role::Button, name, r, flags));
        }
        if let Some(run) = &self.running {
            out.extend(run.bar.tree_nodes("progress", Some("root"), whole, theme));
        }
        out.push(node("status", Role::Status, &self.status_line(), self.status_rect(), vec![Flag::Visible, Flag::Enabled]));
        out.extend(self.tooltip.tree_nodes("tooltip", Some("root"), whole, theme));
        if let Some(m) = &self.context {
            out.extend(m.tree_nodes("context", Some("root"), whole, theme));
        }
        if let Some((d, _)) = &self.dialog {
            out.extend(d.tree_nodes("dialog", Some("root"), whole));
        }
        out
    }
}

/// A button's name, as its tooltip and the UI tree give it.
fn tool_name(tool: Tool) -> &'static str {
    match tool {
        Tool::Back => "Back",
        Tool::Forward => "Forward",
        Tool::NewFolder => "New Folder",
        Tool::Info => "Get Info",
        Tool::Trash => "Move to Trash",
        Tool::PutBack | Tool::Empty => status_label(tool),
    }
}

/// The shortcut the menus give a toolbar button's action.
fn tool_shortcut(tool: Tool) -> Shortcut {
    match tool {
        Tool::Back => Shortcut::cmd(b'['),
        Tool::Forward => Shortcut::cmd(b']'),
        Tool::NewFolder => Shortcut::cmd_shift(b'n'),
        Tool::Info => Shortcut::cmd(b'i'),
        Tool::Trash | Tool::PutBack | Tool::Empty => Shortcut::NONE,
    }
}

/// A status bar button's label.
fn status_label(tool: Tool) -> &'static str {
    if tool == Tool::PutBack {
        "Put Back"
    } else {
        "Empty Trash"
    }
}

fn node(key: &str, role: Role, name: &str, r: Rect, flags: Vec<Flag>) -> Node {
    let b = [i64::from(r.x), i64::from(r.y), i64::from(r.w), i64::from(r.h)];
    Node { key: key.into(), parent: Some("root".into()), role, name: name.into(), value: serde_json::Value::Null, bounds: b, clip: b, flags }
}

/// "12.3 MB of 40 MB" or "3 of 9 items".
fn detail(p: &Progress) -> String {
    use libbui::widget::file_browser::format::size;
    if p.total_bytes > 0 {
        format!("{} of {}", String::from_utf8_lossy(&size(p.bytes)), String::from_utf8_lossy(&size(p.total_bytes)))
    } else {
        format!("{} of {} items", p.items.min(p.total_items), p.total_items)
    }
}

/// This program, for New Window and Get Info.
pub const SELF: &str = "/usr/bin/bfiles";
