//! Pure desktop projection of bwm's stack, frame metadata, and bars.
//!
//! The root's children are the windows from the bottom up, the taskbar and its clock, the app
//! bar and its buttons from the left, the pointer, and then each window's parts. A node names
//! its parent by key. Only a window's value has an `id` and a `z`.
use super::stack::Stack;
use breengel::tree::{Flag, Node, Role, Tree};
use serde_json::{json, Value};

/// A rectangle of the tree: x, y, width, and height in screen pixels.
pub(super) type Bounds = [i64; 4];

pub(super) struct WindowState<'a> {
    pub id: u64,
    pub title: &'a str,
    pub owner: u32,
    /// Screen-space frame rectangle, excluding the drop shadow.
    pub bounds: Bounds,
    /// Everything the window paints: the frame and the shadow around it.
    pub paint: Bounds,
    /// What takes the window's clicks: the frame and, for a framed window, the resize margin
    /// around it.
    pub input: Bounds,
    /// The client's pixels.
    pub content: Bounds,
    /// The side of the squares at the frame's corners that its curve cuts.
    pub corners: i64,
    /// Absent for a chromeless window.
    pub chrome: Option<Chrome>,
}

/// A window's title bar, and the squares that take its controls' clicks.
pub(super) struct Chrome {
    pub title: Bounds,
    pub close: Bounds,
    /// Absent for a window that keeps its size. The flag says it is at full size.
    pub maximize: Option<(Bounds, bool)>,
    pub minimize: Bounds,
}

pub(super) struct Bars<'a> {
    pub taskbar: Bounds,
    /// The clock's text, empty when it is hidden, and where it is drawn.
    pub clock: &'a str,
    pub clock_bounds: Bounds,
    pub appbar: Bounds,
    /// The app bar's buttons from the left, each with its window's id.
    pub buttons: Vec<(u64, Bounds)>,
    /// A desktop session's menu on the taskbar's name; absent outside a session.
    pub menu: Option<Menu>,
}

/// The session menu: the name that opens it and, while it is open, its Log out item.
pub(super) struct Menu {
    pub name: Bounds,
    pub log_out: Option<Bounds>,
}

/// The part of a rectangle on the screen.
fn on_screen([x, y, w, h]: Bounds, screen: [i64; 2]) -> Bounds {
    let (left, top) = (x.max(0), y.max(0));
    [left, top, (x + w).min(screen[0]).saturating_sub(left).max(0),
        (y + h).min(screen[1]).saturating_sub(top).max(0)]
}

pub(super) fn build<'a>(stack: &Stack, windows: impl IntoIterator<Item = WindowState<'a>>, bars: &Bars<'_>,
    pointer: Option<(&str, Bounds)>, screen: [i64; 2], scene_version: u64) -> Tree {
    let windows: Vec<_> = windows.into_iter().collect();
    let whole = [0, 0, screen[0], screen[1]];
    let root = Node { key: "desktop".into(), parent: None, role: Role::Canvas,
        name: "Desktop".into(), value: json!({"scene_version":scene_version}),
        bounds: whole, clip: whole, flags: vec![Flag::Enabled, Flag::Visible] };
    let node = |key: String, parent: &str, role, name: &str, value: Value, bounds: Bounds, shown: bool, focused: bool| {
        let mut clip = on_screen(bounds, screen);
        if !shown { clip[2..].fill(0); }
        let mut flags = vec![Flag::Enabled];
        if clip[2] > 0 && clip[3] > 0 { flags.push(Flag::Visible); }
        if shown && focused { flags.push(Flag::Focused); }
        Node { key, parent: Some(parent.into()), role, name: name.into(), value, bounds, clip, flags }
    };
    let mut children = Vec::new();
    let mut parts = Vec::new();
    for (z, id) in stack.order().iter().enumerate() {
        let Some(win) = windows.iter().find(|win| win.id == *id) else { continue };
        let minimized = stack.minimized(*id);
        let key = format!("window-{id}");
        let title = if win.chrome.is_none() { win.title.strip_prefix('\x01').unwrap_or(win.title) } else { win.title };
        children.push(node(key.clone(), "desktop", Role::Window, title,
            json!({"id":id,"owner":win.owner,"z":z,"minimized":minimized,"chromeless":win.chrome.is_none(),"paint":win.paint,
                "input":win.input}),
            win.bounds, !minimized, stack.focus() == Some(*id)));
        let mut part = |name: &str, role, label: &str, value, bounds| {
            parts.push(node(format!("{name}-{id}"), &key, role, label, value, bounds, !minimized, false));
        };
        if let Some(chrome) = &win.chrome {
            part("title", Role::Label, title, Value::Null, chrome.title);
            part("close", Role::Button, "Close", Value::Null, chrome.close);
            if let Some((bounds, full)) = chrome.maximize {
                part("maximize", Role::Button, if full { "Restore" } else { "Maximize" }, Value::Null, bounds);
            }
            part("minimize", Role::Button, "Minimize", Value::Null, chrome.minimize);
        }
        part("content", Role::Canvas, "Content", json!({"corners":win.corners}), win.content);
    }
    children.push(node("taskbar".into(), "desktop", Role::Status, "Taskbar", Value::Null, bars.taskbar, true, false));
    children.push(node("clock".into(), "taskbar", Role::Label, "Clock", json!(bars.clock), bars.clock_bounds, true, false));
    if let Some(menu) = &bars.menu {
        children.push(node("session-menu".into(), "taskbar", Role::Button, "Breenix",
            json!({"open":menu.log_out.is_some()}), menu.name, true, false));
        if let Some(item) = menu.log_out {
            children.push(node("log-out".into(), "session-menu", Role::Button, "Log out", Value::Null, item, true, false));
        }
    }
    children.push(node("appbar".into(), "desktop", Role::List, "App bar", Value::Null, bars.appbar, true, false));
    for (id, bounds) in &bars.buttons {
        let title = windows.iter().find(|win| win.id == *id).map_or("", |win| win.title);
        let minimized = stack.minimized(*id);
        children.push(node(format!("app-{id}"), "appbar", Role::Button, title, json!({"window":id,"minimized":minimized}),
            *bounds, true, !minimized && stack.focus() == Some(*id)));
    }
    if let Some((shape, bounds)) = pointer {
        children.push(node("pointer".into(), "desktop", Role::Image, "Pointer", json!(shape), bounds, true, false));
    }
    children.append(&mut parts);
    Tree { root, children }
}
