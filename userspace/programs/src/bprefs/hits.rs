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

/// What a frame's areas depend on: the pane, the selected account and interface, the sheet and
/// whether the helper is running for it, the focus (the column scrolls to keep it in sight),
/// and the column's and the sheet's scroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pane: Pane,
    selected: usize,
    iface: usize,
    sheet: Option<(SheetKind, bool, i32)>,
    focus: Focus,
    scroll: i32,
}

impl View {
    pub fn of(app: &App) -> Self {
        Self {
            pane: app.pane,
            selected: app.selected,
            iface: app.iface_selected,
            sheet: app.sheet.as_ref().map(|s| (s.kind, s.pending, s.scroll)),
            focus: app.focus,
            scroll: app.scroll,
        }
    }
}

/// A frame's hit areas, the window's size they were drawn at, the view they were drawn for, and
/// the control the left button went down on. A control acts when the button is released over it:
/// a press that is dragged off does not act, and neither does a release whose press began
/// elsewhere.
#[derive(Default)]
pub struct Hits {
    list: Vec<Hit>,
    client: [i32; 2],
    view: Option<View>,
    pressed: Option<Focus>,
}

impl Hits {
    /// Take the areas of a new frame, drawn in a window `client` device pixels wide and high. A
    /// press carries over while the window shows the same view.
    pub fn redrawn(&mut self, list: Vec<Hit>, client: [i32; 2], app: &App) {
        let view = Some(View::of(app));
        if self.view != view {
            self.pressed = None;
        }
        self.list = list;
        self.client = client;
        self.view = view;
    }

    /// Forget the areas: the window's size or its font changed, so they no longer match it.
    pub fn invalidate(&mut self) {
        self.view = None;
        self.pressed = None;
    }

    /// Forget the press: the window lost the pointer or the keyboard while the button was down.
    pub fn cancel(&mut self) {
        self.pressed = None;
    }

    pub fn list(&self) -> &[Hit] {
        &self.list
    }

    /// The left button went down or up at (`x`, `y`) in device pixels. An event earlier in the
    /// batch that changed what the window shows leaves the areas stale, and the button is
    /// ignored rather than acting on a control that has moved or now means something else. So is
    /// a button outside the window: the window that took a press is also sent its release from
    /// anywhere on the screen, and an area can reach past the window's edge, out of sight.
    pub fn button(&mut self, app: &mut App, down: bool, x: i32, y: i32) {
        let pressed = self.pressed.take();
        let [w, h] = self.client;
        if self.view != Some(View::of(app)) || !contains([0, 0, w, h], x, y) {
            return;
        }
        let Some(hit) = self.list.iter().rev().find(|h| contains(h.rect, x, y)) else { return };
        match hit.target {
            // Choosing a row or a field only moves the selection, so these take the press.
            Target::Pane(pane) if down => app.choose_pane(pane),
            Target::User(i) if down => {
                app.selected = i;
                app.focus = Focus::Users;
            }
            Target::Iface(i) if down => {
                app.iface_selected = i;
                app.focus = Focus::Interfaces;
            }
            Target::Control(field @ Focus::Field(_)) if down => app.focus = field,
            Target::Control(control) if down => self.pressed = Some(control),
            Target::Control(control) if pressed == Some(control) => {
                app.focus = control;
                match control {
                    Focus::Check => app.key(Key::Space),
                    _ => app.activate(control),
                }
            }
            _ => return,
        }
        app.settle_focus();
    }
}
