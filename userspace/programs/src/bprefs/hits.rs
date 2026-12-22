//! What a click on the window hits: the areas the last frame drew, each with what it does.
//! Events arrive in batches, and a frame's areas are good only while the app still shows
//! what that frame drew (DEV-635(2)(b)).
use crate::app::{App, Focus, Key, Pane, SheetKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Pane(Pane),
    User(usize),
    Iface(usize),
    Control(Focus),
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub target: Target,
    pub rect: [i32; 4],
}

pub fn contains(r: [i32; 4], x: i32, y: i32) -> bool {
    x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]
}

/// What a frame's areas depend on: the pane, the selected account and interface, the sheet,
/// the focus (the column scrolls to keep it in sight), and the column's and the sheet's
/// scroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pane: Pane,
    selected: usize,
    iface: usize,
    sheet: Option<(SheetKind, i32)>,
    focus: Focus,
    scroll: i32,
}

impl View {
    pub fn of(app: &App) -> Self {
        Self {
            pane: app.pane,
            selected: app.selected,
            iface: app.iface_selected,
            sheet: app.sheet.as_ref().map(|s| (s.kind, s.scroll)),
            focus: app.focus,
            scroll: app.scroll,
        }
    }
}

/// A frame's hit areas, and the view they were drawn for.
#[derive(Default)]
pub struct Hits {
    list: Vec<Hit>,
    view: Option<View>,
}

impl Hits {
    pub fn new(list: Vec<Hit>, app: &App) -> Self {
        Self { list, view: Some(View::of(app)) }
    }

    /// Forget the areas: the window's size or its font changed, so they no longer match it.
    pub fn invalidate(&mut self) {
        self.view = None;
    }

    pub fn list(&self) -> &[Hit] {
        &self.list
    }

    /// A click at (`x`, `y`) in device pixels. An event earlier in the batch that changed what
    /// the window shows leaves the areas stale, and the click is dropped rather than acting on
    /// a control that has moved or now means something else.
    pub fn click(&self, app: &mut App, x: i32, y: i32) {
        if self.view != Some(View::of(app)) {
            return;
        }
        let Some(hit) = self.list.iter().rev().find(|h| contains(h.rect, x, y)) else { return };
        match hit.target {
            Target::Pane(pane) => app.choose_pane(pane),
            Target::User(i) => {
                app.selected = i;
                app.focus = Focus::Users;
            }
            Target::Iface(i) => {
                app.iface_selected = i;
                app.focus = Focus::Interfaces;
            }
            Target::Control(focus) => {
                app.focus = focus;
                match focus {
                    Focus::Check => app.key(Key::Space),
                    Focus::Field(_) => {}
                    _ => app.activate(focus),
                }
            }
        }
        app.settle_focus();
    }
}
