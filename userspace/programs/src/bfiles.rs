//! Files: the desktop's file manager (ruling DEV-652 (3)), a thin shell around libbui's shared
//! file browser. `bfiles [FOLDER]` opens a window on FOLDER (home by default); `bfiles --info
//! PATH` opens the Get Info window for PATH. New Window and Get Info start this program again,
//! so each window is a process of its own; Copy and Cut reach the other windows through the
//! pasteboard file.
//!
//! The window itself lives in `bfiles/ui.rs`, which draws and handles in logical units and
//! calls no window system function; this file runs its loop, reads folders with breengel's
//! reader, and carries out what it asks (starting programs and retitling the window).

#[path = "bfiles/history.rs"]
mod history;
#[path = "bfiles/info.rs"]
mod info;
#[path = "bfiles/open.rs"]
mod open;
#[path = "bfiles/ops.rs"]
mod ops;
#[path = "bfiles/pasteboard.rs"]
mod pasteboard;
#[path = "bfiles/trash.rs"]
mod trash;
#[path = "bfiles/ui.rs"]
mod ui;

use std::path::{Path, PathBuf};
use std::time::Instant;

use breengel::drag;
use breengel::folders::{self, Reader};
use breengel::local_time;
use breengel::tree::{Flag, Node, Role, Tree};
use breengel::{Event, Handled, Window};
use libbui::layout::logical;
use libbui::pointer;
use libbui::{InputState, Key, Theme};

unsafe extern "C" {
    fn getuid() -> u32;
}

const USAGE: &str = "usage: bfiles [FOLDER] | bfiles --info PATH";

/// Start a program without a shell.
fn spawn(argv: &[String]) -> Result<(), String> {
    let strings: Vec<_> = argv.iter().map(|a| std::ffi::CString::new(a.as_bytes())).collect::<Result<_, _>>().map_err(|e| e.to_string())?;
    let first = strings.first().ok_or("nothing to start")?;
    let mut pointers: Vec<_> = strings.iter().map(|s| s.as_ptr().cast::<u8>()).collect();
    pointers.push(core::ptr::null());
    libbreenix::process::spawnv(first.as_bytes_with_nul(), pointers.as_ptr()).map(|_| ()).map_err(|e| format!("{}: {e}", argv[0]))
}

/// The look's scale and a window's device size for a logical `w` by `h`, kept on screen.
fn window_size(w: i32, h: i32) -> (u32, u32, u32) {
    let mode = libbreenix::gpu::current_mode().ok();
    let scale = mode.map_or(1, |m| m.scale.max(1));
    let (sw, sh) = mode.map_or((1280, 800), |m| (m.width / scale, m.height / scale));
    let w = (w as u32).min(sw * 9 / 10).max(480);
    let h = (h as u32).min(sh * 8 / 10).max(320);
    (scale, w * scale, h * scale)
}

fn root(name: &str, win: &Window) -> Node {
    let b = [0, 0, i64::from(win.width()), i64::from(win.height())];
    Node { key: "root".into(), parent: None, role: Role::Window, name: name.into(), value: libjson::Value::Null, bounds: b, clip: b, flags: vec![Flag::Enabled, Flag::Visible] }
}

/// Logical nodes to device units.
fn scaled(nodes: Vec<Node>, scale: i64) -> Vec<Node> {
    nodes.into_iter().map(|mut n| {
        n.bounds = n.bounds.map(|v| v * scale);
        n.clip = n.clip.map(|v| v * scale);
        n
    }).collect()
}

/// Draw with `draw` into the next buffer and commit the whole window with its tree.
fn present(win: &mut Window, tree: Tree, draw: impl FnOnce(&mut libgfx::surface::Surface)) -> Result<(), String> {
    win.acquire(u64::MAX).map_err(|e| e.to_string())?;
    draw(win.surface().map_err(|e| e.to_string())?);
    win.set_tree(tree);
    let (w, h) = (win.width() as i32, win.height() as i32);
    win.commit(&[libbreenix::window::abi::Rect::new(0, 0, w, h)]).map(|_| ()).map_err(|e| e.to_string())
}

const MODIFIER_KEYS: [u32; 8] = [29, 42, 54, 56, 97, 100, 125, 126];

#[derive(Default)]
struct Mods {
    shift: [bool; 2],
    ctrl: [bool; 2],
    alt: [bool; 2],
    logo: [bool; 2],
}

impl Mods {
    fn key(&mut self, keycode: u32, down: bool) {
        match keycode {
            42 => self.shift[0] = down,
            54 => self.shift[1] = down,
            29 => self.ctrl[0] = down,
            97 => self.ctrl[1] = down,
            56 => self.alt[0] = down,
            100 => self.alt[1] = down,
            125 => self.logo[0] = down,
            126 => self.logo[1] = down,
            _ => {}
        }
    }
    fn any(b: [bool; 2]) -> bool {
        b[0] || b[1]
    }
}

fn run_browser(start: Option<PathBuf>) -> Result<(), String> {
    let home = PathBuf::from(String::from_utf8_lossy(&folders::home()).into_owned());
    let start = start.unwrap_or_else(|| home.clone());
    let data_home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let trash = trash::Trash::for_home(&home, data_home.as_deref());
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    // SAFETY: getuid has no preconditions.
    let pasteboard = pasteboard::Pasteboard::new(runtime.as_deref(), unsafe { getuid() });
    let (scale, dw, dh) = window_size(960, 600);
    let mut win = Window::new(b"Files", dw, dh).map_err(|e| format!("window: {e}"))?;
    let s = scale as i32;
    let home_bytes = folders::home();
    let mut app = ui::App::new(logical(dw as usize, scale), logical(dh as usize, scale), &home, &start, folders::places(&home_bytes), trash, pasteboard);
    let mut reader = Reader::new();
    let mut mods = Mods::default();
    let mut down = false;
    let mut right = false;
    let mut shape = pointer::Followed::default();
    // Where the pointer is, in logical units, or outside the window.
    let mut pointed = ui::OUTSIDE;
    // Where the desktop's drag last was, as its event gave it.
    let mut over = (0, 0);
    let mut places_checked = Instant::now();
    let mut first = true;
    loop {
        if places_checked.elapsed().as_secs() >= 2 {
            places_checked = Instant::now();
            app.set_places(folders::places(&home_bytes));
        }
        app.exchange(&mut reader);
        for effect in app.take_effects() {
            match effect {
                ui::Effect::Spawn(argv) => {
                    if let Err(e) = spawn(&argv) {
                        eprintln!("bfiles: {e}");
                    }
                }
                ui::Effect::Title(t) => {
                    let _ = win.set_title(&t);
                }
                ui::Effect::Quit => return Ok(()),
                // Refused, as on an older compositor, the drag stays this window's own.
                ui::Effect::Drag(offer) => {
                    if app.dragging() && drag::start(win.id(), offer).is_ok() {
                        down = false;
                        app.handed_over();
                    }
                }
                ui::Effect::Takes(takes) => {
                    let _ = drag::answer(win.id(), takes, over);
                }
                ui::Effect::Finish => {
                    let _ = drag::finish(win.id());
                }
            }
        }
        let most = std::time::Duration::from_millis(if app.busy() { 30 } else { 1000 });
        let rest = app.rest(most);
        let redraw = app.take_redraw() || first;
        if redraw {
            first = false;
            let mut children = vec![];
            children.extend(scaled(app.tree_nodes(), i64::from(scale)));
            let tree = Tree { root: root("Files", &win), children };
            if let Err(e) = present(&mut win, tree, |fb| app.draw(fb)) {
                // A window that lost a frame says so once, and asks for the next itself.
                if !win.pausing() { eprintln!("bfiles: presentation refused: {e}"); }
            }
        }
        let timeout = rest.as_nanos() as u64;
        let mut resize = None;
        let mut changed = false;
        let id = win.id();
        let result = win.wait_dispatch(timeout, |d| {
            let t = d.time_ns / 1_000_000;
            app.set_time(t);
            if let Event::MouseMove { x, y } | Event::MouseButton { x, y, .. } = d.event {
                pointed = (x / s, y / s);
            }
            pointer::take();
            match &d.event {
                Event::KeyPress { keycode, .. } if MODIFIER_KEYS.contains(keycode) => {
                    mods.key(*keycode, true);
                    app.modifiers(Mods::any(mods.shift), Mods::any(mods.ctrl) || Mods::any(mods.logo), Mods::any(mods.alt));
                }
                Event::KeyRelease { keycode, .. } if MODIFIER_KEYS.contains(keycode) => {
                    mods.key(*keycode, false);
                    app.modifiers(Mods::any(mods.shift), Mods::any(mods.ctrl) || Mods::any(mods.logo), Mods::any(mods.alt));
                }
                Event::KeyPress { .. } => {
                    if let Some(input) = d.event.key_input() {
                        app.key(&input);
                    }
                }
                Event::MouseButton { button, pressed, x, y } if *button == breengel::buttons::LEFT => {
                    down = *pressed;
                    app.pointer(&InputState::from_raw(x / s, y / s, u32::from(*pressed), u32::from(!*pressed), t));
                }
                // The right button opens the context menu; while it is open, its release and
                // moves with it held reach the menu, which takes whichever button is held.
                Event::MouseButton { button, pressed, x, y } if *button == breengel::buttons::RIGHT => {
                    right = *pressed;
                    if *pressed {
                        app.secondary(x / s, y / s);
                    } else if app.context_open() {
                        app.pointer(&InputState::from_raw(x / s, y / s, 0, 1, t));
                    }
                }
                Event::MouseMove { x, y } => {
                    let b = u32::from(down || (right && app.context_open()));
                    app.pointer(&InputState::from_raw(x / s, y / s, b, b, t));
                }
                // Outside the window it is over no row. A press that began inside keeps it.
                Event::PointerLeave { .. } if !down && !right => {
                    pointed = ui::OUTSIDE;
                    app.pointer_leave(t);
                }
                Event::DragOver { x, y, modifiers, kind } => {
                    over = (*x, *y);
                    app.drag_over((x / s, y / s), modifiers.alt, || if kind == ui::FILES { drag::read(id).ok() } else { None });
                }
                Event::DragLeave => app.drag_leave(),
                Event::DragDrop { x, y, modifiers } => app.drag_drop((x / s, y / s), modifiers.alt, d.time_ns),
                Event::DragEnded => app.drag_ended(),
                Event::Scroll { delta_y, .. } => app.wheel(*delta_y),
                Event::PointerCancel => {
                    down = false;
                    right = false;
                    app.pointer_cancel();
                }
                Event::FocusGained => app.set_focused(true),
                Event::FocusLost => {
                    mods = Mods::default();
                    app.set_focused(false);
                }
                Event::CloseRequested => app.close(),
                Event::ResizeRequested { width, height } => resize = Some((*width, *height)),
                Event::Resized { width, height } => app.resize(logical(*width as usize, scale), logical(*height as usize, scale)),
                Event::FontChanged | Event::AppearanceChanged { .. } => app.lay_out(),
                _ => return Handled::NoChange,
            }
            let of_pointer = matches!(d.event, Event::MouseMove { .. } | Event::MouseButton { button: breengel::buttons::LEFT, .. } | Event::PointerLeave { .. });
            let held = u32::from(down);
            shape.after(of_pointer, || app.pointer(&InputState::from_raw(pointed.0, pointed.1, held, held, t)));
            changed = true;
            Handled::Redraw
        });
        let count = match result {
            Ok(n) => n,
            Err(libbreenix::error::Error::Os(libbreenix::errno::Errno::ETIMEDOUT)) => 0,
            Err(e) => return Err(format!("dispatch: {e}")),
        };
        if let Some((w, h)) = resize {
            match win.apply_resize(w, h) {
                Ok(()) => app.resize(logical(w as usize, scale), logical(h as usize, scale)),
                Err(e) => eprintln!("bfiles: resize refused: {w}x{h}: {e}"),
            }
        }
        if let Some(shape) = shape.news() {
            let _ = drag::pointer(win.id(), shape);
        }
        if count != 0 && !changed {
            let _ = win.commit_no_change();
        }
    }
}

fn run_info(path: &Path) -> Result<(), String> {
    let mut info = info::Info::gather(path);
    let (_, dw, dh) = window_size(info::WIDTH, info::height(&info, Theme::active()));
    let title = format!("{} Info", info.name());
    let mut win = Window::new(title.as_bytes(), dw, dh).map_err(|e| format!("window: {e}"))?;
    let mut redraw = true;
    let mut zone = local_time::zone();
    loop {
        if info.poll() {
            redraw = true;
        }
        // The dates shown are of any season, so any new zone can change them, as the 24-hour setting does.
        if zone != local_time::zone() {
            zone = local_time::zone();
            redraw = true;
        }
        if redraw {
            redraw = false;
            let b = [0, 0, i64::from(win.width()), i64::from(win.height())];
            let name = Node { key: "name".into(), parent: Some("root".into()), role: Role::Label, name: info.name(), value: libjson::json!({"kind": info.kind, "size": info.size_line(), "mode": format!("{:o}", info.mode & 0o7777), "owner": info.owner, "group": info.group}), bounds: b, clip: b, flags: vec![Flag::Visible] };
            let tree = Tree { root: root(&title, &win), children: vec![name] };
            if let Err(e) = present(&mut win, tree, |fb| info::draw(fb, &info, local_time::offset, local_time::hours_24(), Theme::active())) {
                if !win.pausing() { eprintln!("bfiles: presentation refused: {e}"); }
            }
        }
        let timeout = if info.busy() { 50_000_000 } else { 1_000_000_000 };
        let mut close = false;
        let mut changed = false;
        let result = win.wait_dispatch(timeout, |d| match &d.event {
            Event::CloseRequested => {
                close = true;
                Handled::NoChange
            }
            Event::KeyPress { .. } => {
                if let Some(k) = d.event.key_input() {
                    let primary = k.logo || k.ctrl;
                    let letter = libbui::shortcut::typed(&k);
                    if k.key == Key::Escape || (primary && matches!(letter, Some(b'w' | b'q'))) {
                        close = true;
                    }
                }
                Handled::NoChange
            }
            Event::ResizeRequested { .. } | Event::Resized { .. } | Event::FocusGained | Event::FocusLost | Event::FontChanged | Event::AppearanceChanged { .. } => {
                changed = true;
                redraw = true;
                Handled::Redraw
            }
            _ => Handled::NoChange,
        });
        let count = match result {
            Ok(n) => n,
            Err(libbreenix::error::Error::Os(libbreenix::errno::Errno::ETIMEDOUT)) => 0,
            Err(e) => return Err(format!("dispatch: {e}")),
        };
        if close {
            return Ok(());
        }
        if count != 0 && !changed {
            let _ = win.commit_no_change();
        }
    }
}

fn main() {
    breengel::look::apply();
    let mut args = std::env::args().skip(1);
    let result = match (args.next(), args.next(), args.next()) {
        (None, _, _) => run_browser(None),
        (Some(flag), Some(p), None) if flag == "--info" => run_info(Path::new(&p)),
        (Some(p), None, _) if !p.starts_with('-') => run_browser(Some(PathBuf::from(p))),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("bfiles: {e}");
        std::process::exit(1);
    }
}
