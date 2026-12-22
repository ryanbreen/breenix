//! Menu bar: libbui::widget::menu_bar.
use libbui::shortcut::{self, Shortcut};
use libbui::tree::Node;
use libbui::widget::menu_bar::{self, Menu, MenuBar, MenuEvent, MenuItem};
use libbui::widget::Widget;
use libbui::{InputState, KeyInput, Rect, Theme};
use libgfx::surface::Surface;

use crate::page::{self, hover_at, press_at, Layout, Reply};

/// Each action's menu and item, for the report.
const ACTIONS: [(u16, &str, &str); 9] = [
    (1, "File", "New"),
    (2, "File", "Open\u{2026}"),
    (3, "File", "Close"),
    (10, "Edit", "Undo"),
    (11, "Edit", "Cut"),
    (12, "Edit", "Copy"),
    (13, "Edit", "Paste"),
    (20, "View", "Show Grid"),
    (21, "View", "Show Rulers"),
];

fn menus() -> Vec<Menu> {
    vec![
        Menu {
            label: b"File",
            items: vec![
                MenuItem::new(b"New", 1, Shortcut::cmd(b'N')),
                MenuItem::new("Open\u{2026}".as_bytes(), 2, Shortcut::cmd(b'O')),
                MenuItem::separator(),
                MenuItem::disabled(b"Close", 3, Shortcut::NONE),
            ],
        },
        Menu {
            label: b"Edit",
            items: vec![
                MenuItem::new(b"Undo", 10, Shortcut::cmd(b'Z')),
                MenuItem::separator(),
                MenuItem::new(b"Cut", 11, Shortcut::cmd(b'X')),
                MenuItem::new(b"Copy", 12, Shortcut::cmd(b'C')),
                MenuItem::new(b"Paste", 13, Shortcut::cmd(b'V')),
            ],
        },
        Menu {
            label: b"View",
            items: vec![
                MenuItem::checkable(b"Show Grid", 20, Shortcut::cmd_shift(b'G'), true),
                MenuItem::checkable(b"Show Rulers", 21, Shortcut::NONE, false),
            ],
        },
    ]
}

fn long_menus() -> Vec<Menu> {
    vec![Menu {
        label: b"A long sample menu heading",
        items: vec![
            MenuItem::new(b"A much longer sample menu item than most", 1, Shortcut::cmd_shift(b'L')),
            MenuItem::new(b"Short", 2, Shortcut::NONE),
        ],
    }]
}

/// The middle of the node `key` ("m/<menu>" for a closed bar's heading, "m/<menu>/<item>" for
/// an open menu's row), where the widget laid it out.
fn centre(bar: &MenuBar, key: &str, theme: &Theme) -> (i32, i32) {
    let all = Rect::new(0, 0, 1 << 20, 1 << 20);
    bar.tree_nodes("m", None, all, theme)
        .into_iter()
        .find(|n| n.key == key)
        .map(|n| ((n.bounds[0] + n.bounds[2] / 2) as i32, (n.bounds[1] + n.bounds[3] / 2) as i32))
        .unwrap_or((bar.rect().x, bar.rect().y))
}

/// The middle of heading `i` of a closed bar.
fn heading(bar: &MenuBar, i: usize, theme: &Theme) -> (i32, i32) {
    centre(bar, &format!("m/{i}"), theme)
}

/// How far below its top a bar of `menus`, `w` wide, reaches with its tallest menu open,
/// shadow included.
fn open_reach(menus: fn() -> Vec<Menu>, w: i32, theme: &Theme) -> i32 {
    let rim = libbui::widget::group::floating_rim(theme);
    (0..menus().len())
        .filter_map(|i| opened(Rect::new(0, 0, w, 0), menus, i, theme).open_panel())
        .map(|p| p.y + p.h + rim)
        .max()
        .unwrap_or(0)
}

pub struct Page {
    states: Vec<(&'static str, MenuBar)>,
    live: MenuBar,
    /// Show Grid and Show Rulers in the live bar; the app keeps check marks.
    checks: [bool; 2],
    report: String,
}

impl Page {
    pub fn new() -> Self {
        Self { states: Vec::new(), live: MenuBar::new(Rect::new(0, 0, 0, 0), menus()), checks: [true, false], report: String::new() }
    }
    fn chose(&mut self, action: u16, how: &str) {
        if let Some((_, menu, item)) = ACTIONS.iter().find(|(a, _, _)| *a == action) {
            self.report = format!("Chose {menu} \u{203a} {item} ({how})");
            if action == 20 || action == 21 {
                let i = (action - 20) as usize;
                self.checks[i] = !self.checks[i];
                self.live.set_checked(action, self.checks[i]);
            }
        }
    }
}

/// A bar of `menus` opened on heading `i` the way a click opens it: press, then release.
fn opened(r: Rect, menus: fn() -> Vec<Menu>, i: usize, theme: &Theme) -> MenuBar {
    let mut bar = MenuBar::new(r, menus());
    bar.layout(theme);
    let (x, y) = heading(&bar, i, theme);
    bar.update(&press_at(x, y), theme);
    bar.update(&InputState::from_raw(x, y, 0, 1, 0), theme);
    bar
}

impl page::Page for Page {
    fn name(&self) -> &'static str {
        "Menus"
    }
    fn about(&self) -> &'static str {
        "A menu bar whose headings open menus of commands, with their shortcuts at the right."
    }
    fn lay(&mut self, l: &mut Layout) {
        let t = l.theme;
        // A cell keeps room below the bar for its tallest open menu; the bar takes its own
        // height from the look.
        let w = 280;
        let h = open_reach(menus, w, t).max(open_reach(long_menus, w, t));
        let bar = |r: Rect| Rect::new(r.x, r.y, r.w, 0);
        l.states();
        let mut closed = MenuBar::new(bar(l.cell("Closed", w, h)), menus());
        closed.layout(t);
        let mut hover = MenuBar::new(bar(l.cell("Hover on Edit", w, h)), menus());
        hover.layout(t);
        let (x, y) = heading(&hover, 1, t);
        hover.update(&hover_at(x, y), t);
        let open = opened(bar(l.cell("Open, with a disabled item", w, h)), menus, 0, t);
        let mut item = opened(bar(l.cell("Open, item under the pointer", w, h)), menus, 1, t);
        // Cut: Edit's third row, after Undo and the separator.
        let (x, y) = centre(&item, "m/1/2", t);
        item.update(&hover_at(x, y), t);
        let checks = opened(bar(l.cell("Open, check marks", w, h)), menus, 2, t);
        // Its open menu is wider than the bar, so it gets a row of its own to open into.
        l.new_row();
        let long = opened(bar(l.cell("Long labels in 280", w, h)), long_menus, 0, t);
        l.new_row();
        let mut small = MenuBar::new(bar(l.cell("Very small", 60, menu_bar::bar_height(t))), menus());
        small.layout(t);
        self.states = vec![
            ("Closed", closed),
            ("Hover on Edit", hover),
            ("Open, with a disabled item", open),
            ("Open, item under the pointer", item),
            ("Open, check marks", checks),
            ("Long labels in 280", long),
            ("Very small", small),
        ];
        let area = l.try_it(h);
        self.live.set_rect(Rect::new(area.x, area.y, area.w, 0));
        self.live.layout(t);
    }
    fn draw(&self, fb: &mut Surface, theme: &Theme) {
        // Bars first, then the open menus over everything below them.
        for (_, b) in &self.states {
            b.draw(fb, theme);
        }
        self.live.draw(fb, theme);
    }
    fn stops(&self) -> usize {
        1
    }
    fn focus(&mut self, stop: Option<usize>) -> Option<Rect> {
        stop.map(|_| self.live.rect())
    }
    fn pointer(&mut self, input: &InputState) -> Reply {
        let mut reply = Reply::default();
        let was_open = self.live.is_open();
        if let MenuEvent::Activated(a) = self.live.update(input, Theme::active()) {
            self.chose(a, "pointer");
        }
        reply.redraw = self.live.last_update_redraw() || was_open != self.live.is_open();
        if input.mouse_pressed && self.live.rect().contains(input.mouse_x, input.mouse_y) {
            reply.pressed = Some(0);
        }
        reply
    }
    fn key(&mut self, key: &KeyInput<'_>) -> bool {
        if self.live.is_open() {
            if let MenuEvent::Activated(a) = self.live.key(key) {
                self.chose(a, "keyboard");
            }
            return true;
        }
        if let (true, Some(letter)) = (key.primary(), shortcut::typed(key)) {
            match self.live.match_key(key) {
                Some(a) => self.chose(a, "shortcut"),
                None => self.report = format!("No item has the shortcut for {}", letter.to_ascii_uppercase() as char),
            }
            return true;
        }
        false
    }
    fn report(&self) -> &str {
        &self.report
    }
    fn nodes(&self, parent: &str, clip: Rect, theme: &Theme) -> Vec<Node> {
        let mut out = page::nodes_of(self.states.iter().map(|(c, b)| (*c, b)), parent, clip, theme);
        out.extend(page::nodes_of([("Try it", &self.live)], parent, clip, theme));
        out
    }
}
