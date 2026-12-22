//! Context menu: libbui::widget::context_menu.
use libbui::shortcut::Shortcut;
use libbui::tree::{Flag, Node, Role};
use libbui::widget::context_menu::ContextMenu;
use libbui::widget::menu_panel::{MenuEvent, MenuItem};
use libbui::widget::{group, Widget};
use libbui::{InputState, Key, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, hover_at, Layout, Reply};

const OPEN: u16 = 1;
const RENAME: u16 = 2;
const CUT: u16 = 3;
const COPY: u16 = 4;
const PASTE: u16 = 5;
const HIDDEN: u16 = 6;
const TRASH: u16 = 7;

/// Each action's item, for the report.
const NAMES: [(u16, &str); 7] = [
    (OPEN, "Open"),
    (RENAME, "Rename"),
    (CUT, "Cut"),
    (COPY, "Copy"),
    (PASTE, "Paste"),
    (HIDDEN, "Show Hidden Files"),
    (TRASH, "Move to Trash"),
];

/// A file's menu: Paste is dimmed until something is cut or copied, and the app keeps the
/// check mark.
fn items(name: &str, paste: bool, hidden: bool) -> Vec<MenuItem> {
    let paste_item = if paste {
        MenuItem::new(b"Paste", PASTE, Shortcut::cmd(b'V'))
    } else {
        MenuItem::disabled(b"Paste", PASTE, Shortcut::cmd(b'V'))
    };
    vec![
        MenuItem::new(b"Open", OPEN, Shortcut::cmd(b'O')),
        MenuItem::new(format!("Rename \u{201c}{name}\u{201d}\u{2026}").into_bytes(), RENAME, Shortcut::NONE),
        MenuItem::separator(),
        MenuItem::new(b"Cut", CUT, Shortcut::cmd(b'X')),
        MenuItem::new(b"Copy", COPY, Shortcut::cmd(b'C')),
        paste_item,
        MenuItem::separator(),
        MenuItem::checkable(b"Show Hidden Files", HIDDEN, Shortcut::cmd_shift(b'.'), hidden),
        MenuItem::new(b"Move to Trash", TRASH, Shortcut::NONE),
    ]
}

const NAME: &str = "Sample notes.txt";

/// The middle of item `j`'s row, from the menu's own tree.
fn item_centre(menu: &ContextMenu, j: usize, theme: &Theme) -> (i32, i32) {
    let all = Rect::new(-4096, -4096, 16384, 16384);
    let key = format!("m/{j}");
    let node = menu.tree_nodes("m", None, all, theme).into_iter().find(|n| n.key == key).expect("a menu item");
    let [x, y, w, h] = node.bounds;
    ((x + w / 2) as i32, (y + h / 2) as i32)
}

/// A sample: the room it opens inside, the point it opened at, and the menu.
struct Sample {
    caption: &'static str,
    room: Rect,
    at: (i32, i32),
    menu: ContextMenu,
}

pub struct Page {
    states: Vec<Sample>,
    room: Rect,
    /// Where the live menu may lie: across `room`'s width, over the part of the page the window
    /// shows. So no command lies below the window, and a menu opened near its bottom opens
    /// upward whole rather than scrolling in what is left of the area.
    shown: Rect,
    live: Option<ContextMenu>,
    /// Where the live menu opened.
    at: (i32, i32),
    focused: bool,
    /// Something was cut or copied, so Paste is enabled.
    paste: bool,
    hidden: bool,
    report: String,
}

impl Page {
    pub fn new() -> Self {
        Self {
            states: Vec::new(),
            room: Rect::new(0, 0, 0, 0),
            shown: Rect::new(0, 0, 0, 0),
            live: None,
            at: (0, 0),
            focused: false,
            paste: false,
            hidden: false,
            report: String::new(),
        }
    }

    fn open(&mut self, at: (i32, i32)) {
        self.at = at;
        self.live = Some(ContextMenu::open(items(NAME, self.paste, self.hidden), at, self.shown, Theme::active()));
    }

    /// What the live menu's event did; true when it closed.
    fn after(&mut self, event: MenuEvent, how: &str) -> bool {
        match event {
            MenuEvent::None => return false,
            MenuEvent::Activated(action) => {
                let name = NAMES.iter().find(|(a, _)| *a == action).map_or("?", |(_, n)| n);
                match action {
                    CUT | COPY => self.paste = true,
                    HIDDEN => self.hidden = !self.hidden,
                    _ => {}
                }
                self.report = format!("Chose {name} ({how})");
            }
            MenuEvent::Closed => {
                self.report = match how {
                    "keyboard" => "Closed with Escape".into(),
                    _ => "Closed by a press outside it; that press went no further".into(),
                };
            }
        }
        self.live = None;
        true
    }
}

/// A sample menu opened at `at` inside `room`.
fn sample(caption: &'static str, room: Rect, at: (i32, i32), items: Vec<MenuItem>, theme: &Theme) -> Sample {
    let mut menu = ContextMenu::open(items, at, room, theme);
    // The button comes up where it went down, so the menu stays open.
    menu.update(&InputState::from_raw(at.0, at.1, 0, 1, 0));
    Sample { caption, room, at, menu }
}

/// The room a menu opens inside, and a mark at the point it opened at.
fn draw_room(fb: &mut Surface, room: Rect, at: (i32, i32), theme: &Theme) {
    page::round(fb, room, theme.radius, theme.border);
    page::round(fb, room.inset(theme.border_width), (theme.radius - theme.border_width).max(0), theme.widget_bg);
    let arm = 6;
    page::fill(fb, Rect::new(at.0 - arm, at.1, 2 * arm + 1, 1), theme.text_secondary);
    page::fill(fb, Rect::new(at.0, at.1 - arm, 1, 2 * arm + 1), theme.text_secondary);
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Context menus"
    }
    fn about(&self) -> &'static str {
        "A menu of commands for what is under the pointer, opened with the right button where it was pressed."
    }
    fn lay(&mut self, l: &mut Layout) {
        let t = l.theme;
        // The room moved: a menu left open would float where it was.
        self.live = None;
        // Two rooms to a row in the gallery's starting window.
        let (w, h) = (280, 260);
        l.states();
        let open = l.cell("Opened at the pointer", w, h);
        let near = (open.x + 20, open.y + 16);
        let open = sample("Opened at the pointer", open, near, items(NAME, false, false), t);
        let hover = l.cell("An item under the pointer", w, h);
        let mut hover = sample("An item under the pointer", hover, (hover.x + 20, hover.y + 16), items(NAME, true, false), t);
        let (x, y) = item_centre(&hover.menu, 4, t);
        hover.menu.update(&hover_at(x, y));
        let checked = l.cell("A check mark, Paste enabled", w, h);
        let checked = sample("A check mark, Paste enabled", checked, (checked.x + 20, checked.y + 16), items(NAME, true, true), t);
        let edge = l.cell("Near the right and bottom edges", w, h);
        let edge = sample("Near the right and bottom edges", edge, (edge.right() - 24, edge.bottom() - 18), items(NAME, false, false), t);
        let narrow = l.cell("A long name in a narrow room", 220, h);
        let long = "A much longer sample file name than most.txt";
        let narrow = sample("A long name in a narrow room", narrow, (narrow.x + 20, narrow.y + 16), items(long, false, false), t);
        let short = l.cell("Taller than its room, scrolled", w, 100);
        let mut short = sample("Taller than its room, scrolled", short, (short.x + 20, short.y + 12), items(NAME, false, false), t);
        short.menu.scroll_by(1);
        self.states = vec![open, hover, checked, edge, narrow, short];
        self.room = l.try_it(300);
        let view = l.view();
        self.shown = Rect::new(self.room.x, view.y, self.room.w, view.h);
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        for s in &self.states {
            draw_room(fb, s.room, s.at, theme);
            s.menu.draw(fb, theme);
        }
        let r = self.room;
        if self.focused {
            let s = fb.ui_scale() as i32;
            let device = Rect::new(r.x * s, r.y * s, r.w * s, r.h * s);
            group::draw_focus_ring(fb, &device, theme.radius * s, s, theme.group.back, theme);
        }
        let at = if self.live.is_some() { self.at } else { (r.x + r.w / 2, r.y + r.h / 2) };
        draw_room(fb, r, at, theme);
        let size = theme.text.small;
        let hint = page::fit("Right-click here, or press Return while this area has the keyboard", r.w - 24, size, theme);
        let hw = libbui::text::text_width_at(hint.as_bytes(), size, theme);
        libbui::text::draw_text_at(fb, hint.as_bytes(), r.x + (r.w - hw) / 2, r.y + 12, size, theme.text_secondary, theme);
        if let Some(m) = &self.live {
            m.draw(fb, theme);
        }
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        self.focused = stop == Some(0);
        if !self.focused {
            self.live = None;
        }
        stop.map(|_| self.room)
    }
    fn holds_pointer(&self) -> bool {
        self.live.is_some()
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let (x, y) = (input.mouse_x, input.mouse_y);
        if let Some(m) = &mut self.live {
            let event = m.update(input);
            let moved = m.last_update_redraw();
            let closed = self.after(event, "pointer");
            // The press that closed the menu is used up; a press on the menu keeps the keyboard.
            let pressed = (input.mouse_pressed && !closed).then_some(0);
            return Reply { redraw: moved || closed, pressed };
        }
        let pressed = (input.mouse_pressed && self.room.contains(x, y)).then_some(0);
        Reply { redraw: false, pressed }
    }
    fn secondary(&mut self, x: i32, y: i32) -> Reply {
        if !self.room.contains(x, y) {
            let redraw = self.live.take().is_some();
            return Reply { redraw, pressed: None };
        }
        self.open((x, y));
        self.report = format!("Opened at {}, {} in the area", x - self.room.x, y - self.room.y);
        Reply { redraw: true, pressed: Some(0) }
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        if let Some(m) = &mut self.live {
            let event = m.key(key);
            let redraw = m.last_update_redraw();
            self.after(event, "keyboard");
            return redraw || event != MenuEvent::None;
        }
        if matches!(key.key, Key::Enter | Key::Space) {
            let r = self.room;
            self.open((r.x + r.w / 3, r.y + r.h / 3));
            self.report = "Opened from the keyboard".into();
            return true;
        }
        false
    }
    fn wheel(&mut self, x: i32, y: i32, steps: i32) -> bool {
        match &mut self.live {
            Some(m) if m.rect().contains(x, y) => {
                m.scroll_by(-steps);
                true
            }
            _ => false,
        }
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = Vec::new();
        for s in &self.states {
            out.extend(s.menu.tree_nodes(&page::key(parent, s.caption), Some(parent), clip, theme));
        }
        let key = page::key(parent, "Try it");
        let mut area = page::node(key.clone(), parent, Role::Canvas, "Right-click here", self.room, clip);
        if self.focused {
            area.flags.push(Flag::Focused);
        }
        out.push(area);
        if let Some(m) = &self.live {
            out.extend(m.tree_nodes(&format!("{key}/menu"), Some(&key), clip, theme));
        }
        out
    }
}
