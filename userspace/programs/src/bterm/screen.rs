//! What a Terminal window shows: its tabs, the selected tab's grid of characters, and the menu
//! the right button opens. This file does not call breengel or libbreenix, so the host renderer
//! draws exactly what the app draws.
//!
//! The strip and the menu are laid out in logical units, and the grid in device pixels, which
//! its cells are whole numbers of.
use libbui::tree::{Flag, Node, Role, Tree};
use libbui::widget::context_menu::ContextMenu;
use libbui::widget::menu_panel::{MenuAction, MenuEvent, MenuItem};
use libbui::widget::tab_bar::TabBar;
use libbui::widget::Widget;
use libbui::{layout, text, Rect, Theme};
use libgfx::surface::Surface;
use libgfx::ttf_font::CachedFont;

use super::grid::TermEmu;
use super::selection::Geometry;
use super::shortcuts::{Action, TABLE};
use super::{cells, terminal_node};

/// The window's starting size.
pub const WIDTH: i32 = 750;
pub const HEIGHT: i32 = 550;

const SMALLEST: f32 = 8.0;
const LARGEST: f32 = 32.0;

/// The user's fixed-width font, as the desktop has it.
#[derive(Default)]
pub struct Mono {
    pub font: Option<CachedFont>,
    pub size: f32,
    pub path: String,
}

/// A grid's size in cells, and its room in device pixels, which a program can ask for too.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Fit {
    pub cols: usize,
    pub rows: usize,
    pub width: u32,
    pub height: u32,
}

pub struct Screen {
    pub bar: TabBar,
    pub mono: Mono,
    menu: Option<ContextMenu>,
    /// The last frame drew a menu over the grid.
    covered: bool,
    /// The size the grid is drawn at, and the configured one it began as.
    font_size: f32,
    configured: (f32, String),
    size: (i32, i32),
    scale: i32,
    grid: Rect,
    cell: (usize, usize),
}

impl Screen {
    /// A window with one tab.
    pub fn new(name: &str) -> Self {
        let none = Rect::new(0, 0, 0, 0);
        Self {
            bar: TabBar::new(none, vec![name.as_bytes()], Theme::active()).closable().with_add(),
            mono: Mono::default(),
            menu: None,
            covered: false,
            font_size: 14.0,
            configured: (0.0, String::new()),
            size: (WIDTH, HEIGHT),
            scale: 1,
            grid: none,
            cell: (1, 1),
        }
    }

    /// Lay out for a window of `size` logical units, and for the font in `mono`. A newly
    /// configured font is drawn at its configured size.
    pub fn layout(&mut self, size: (i32, i32), scale: u32) {
        if self.configured != (self.mono.size, self.mono.path.clone()) {
            self.configured = (self.mono.size, self.mono.path.clone());
            self.font_size = self.default_size();
        }
        (self.size, self.scale) = (size, scale as i32);
        let strip = Theme::active().strip.height;
        self.bar.layout(Theme::active());
        self.bar.set_rect(Rect::new(0, 0, size.0, strip));
        self.menu = None;
        let area = Rect::new(0, strip * self.scale, size.0 * self.scale, (size.1 - strip).max(0) * self.scale);
        self.grid = layout::content_rect(area, scale);
        self.cell = cells::cell_dims(self.mono.font.as_mut(), self.font_size, scale);
    }

    fn default_size(&self) -> f32 {
        if self.mono.size >= 6.0 { self.mono.size } else { 14.0 }
    }

    /// Draw the grid larger, smaller, or at its configured size. The bitmap font has one size.
    pub fn zoom(&mut self, action: Action) {
        let size = match action {
            Action::ZoomIn => (self.font_size + 1.0).min(LARGEST),
            Action::ZoomOut => (self.font_size - 1.0).max(SMALLEST),
            _ => self.default_size(),
        };
        if let Some(font) = self.mono.font.as_mut().filter(|_| size != self.font_size) {
            font.clear_cache();
            self.font_size = size;
            self.layout(self.size, self.scale as u32);
        }
    }

    pub fn fit(&self) -> Fit {
        let (width, height) = (self.grid.w as usize, self.grid.h as usize);
        Fit {
            cols: (width / self.cell.0).max(1),
            rows: (height / self.cell.1).max(1),
            width: width as u32,
            height: height as u32,
        }
    }

    /// Where the grid's cells are.
    pub fn cells(&self) -> Geometry {
        Geometry { x: self.grid.x, y: self.grid.y, w: self.cell.0, h: self.cell.1 }
    }

    /// Take a closed tab out of the strip. An open menu is the selected tab's, and closes with
    /// it: its choices would go to the tab selected next.
    pub fn remove_tab(&mut self, index: usize) {
        if index == self.bar.selected() {
            self.close_menu();
        }
        self.bar.remove_tab(index);
    }

    // ── The menu ───────────────────────────────────────────────────────

    /// Open the menu at `at`. `selected` is whether there is text to copy.
    pub fn open_menu(&mut self, at: (i32, i32), selected: bool) {
        let item = |label: &'static str, action: Action| {
            let i = TABLE.iter().position(|(_, a)| *a == action).unwrap_or(0);
            let id = i as MenuAction + 1;
            if action == Action::Copy && !selected {
                return MenuItem::disabled(label.as_bytes(), id, TABLE[i].0);
            }
            MenuItem::new(label.as_bytes(), id, TABLE[i].0)
        };
        let items = vec![
            item("Copy", Action::Copy),
            item("Paste", Action::Paste),
            MenuItem::separator(),
            item("Clear", Action::Clear),
            MenuItem::separator(),
            item("New Tab", Action::NewTab),
            item("Close Tab", Action::CloseTab),
        ];
        self.menu = Some(ContextMenu::open(items, at, Rect::new(0, 0, self.size.0, self.size.1), Theme::active()));
    }

    /// Give an open menu an input, which goes no further: whether the window looks different,
    /// and what was chosen.
    pub fn menu_input(&mut self, input: impl FnOnce(&mut ContextMenu) -> MenuEvent) -> Option<(bool, Option<Action>)> {
        let menu = self.menu.as_mut()?;
        let event = input(menu);
        let changed = menu.last_update_redraw();
        if event != MenuEvent::None {
            self.menu = None;
        }
        Some((changed, match event {
            MenuEvent::Activated(id) => TABLE.get(usize::from(id) - 1).map(|(_, action)| *action),
            _ => None,
        }))
    }

    /// Close the menu. Whether one was open.
    pub fn close_menu(&mut self) -> bool {
        self.menu.take().is_some()
    }

    // ── Drawing ────────────────────────────────────────────────────────

    pub fn draw_tabs(&self, fb: &mut Surface, theme: &Theme) {
        self.bar.draw(fb, theme);
    }

    /// The cells of `emu` that changed since the last frame, which the surface still shows, or
    /// the whole grid if a menu covered some.
    pub fn draw_grid(&mut self, fb: &mut Surface, emu: &mut TermEmu) {
        if std::mem::take(&mut self.covered) {
            emu.invalidate();
        }
        let (size, raster) = text::scaled_font(self.font_size, self.scale as u32);
        let top = self.bar.rect().bottom() * self.scale;
        let area = Rect::new(0, top, fb.width() as i32, fb.height() as i32 - top);
        emu.render(fb, area, self.grid, self.cell.0, self.cell.1, size, raster, self.mono.font.as_mut());
    }

    pub fn draw_menu(&mut self, fb: &mut Surface, theme: &Theme) {
        if let Some(menu) = &self.menu {
            menu.draw(fb, theme);
            self.covered = true;
        }
    }

    pub fn tree(&self, emu: &TermEmu) -> Tree {
        let window = Rect::new(0, 0, self.size.0, self.size.1);
        let mut value = terminal_node::terminal_value(&emu.vt, self.bar.selected(), self.bar.count(), &self.mono.path, self.font_size);
        let mut fields = terminal_node::selection_fields(&emu.vt, &emu.selection, self.cells());
        if let (Some(value), Some(fields)) = (value.as_object_mut(), fields.as_object_mut()) {
            value.append(fields);
        }
        let mut children = self.bar.tree_nodes("tabs", Some("grid"), window, Theme::active());
        if let Some(menu) = &self.menu {
            children.extend(menu.tree_nodes("menu", Some("grid"), window, Theme::active()));
        }
        let bounds = window.as_tree_rect();
        let root = Node {
            key: "grid".into(), parent: None, role: Role::Terminal, name: "Terminal".into(), value,
            bounds, clip: bounds, flags: vec![Flag::Enabled, Flag::Visible],
        };
        Tree { root, children }
    }
}

/// A tab's name: the title its program gave the terminal, or the program's own name.
pub fn tab_name<'a>(title: &'a str, program: &'a str) -> &'a str {
    // libvt's title until a program sets one.
    if matches!(title.trim(), "" | "Terminal") { program } else { title }
}
