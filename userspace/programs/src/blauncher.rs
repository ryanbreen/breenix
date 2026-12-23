//! blauncher -- Standalone Breenix Quick Launcher
//!
//! A Spotlight/Quicksilver-style application launcher. Creates a fullscreen
//! chromeless window with a dark overlay, centered search panel with animated
//! SDF border, and a filterable app list with mouse hover/click support.
//!
//! The programs are a `libbui` list, which scrolls when the catalog is longer than the panel.
//! This file is the window; `blauncher/view.rs` holds what it shows.
//!
//! Controls:
//!   Type          Filter the app list (case-insensitive substring)
//!   Up/Down       Navigate selection (Page Up/Page Down by a page)
//!   Wheel         Scroll the list
//!   Enter         Launch selected app
//!   Escape        Dismiss
//!   Click         Select row (double-click launches)
//!   Click outside Dismiss

use std::process;
#[path = "blauncher/layout.rs"] mod layout;
use layout::Layout;

use breengel::{CachedFont, Window, Event, Handled};
use libbui::widget::list::ListEvent;
use libbui::Key;

#[path = "blauncher/catalog.rs"]
mod catalog;
#[path = "blauncher/node.rs"]
mod node;
#[path = "blauncher/dismiss.rs"]
mod dismiss;
#[path = "blauncher/launch.rs"]
mod launch;
#[path = "blauncher/query.rs"]
mod query;
#[path = "blauncher/pointer.rs"]
mod pointer;
#[path = "blauncher/view.rs"]
mod view;
use view::State;
use libbreenix::{errno::Errno, error::Error};
use libbreenix::time;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

const PANEL_W: i32 = 500;
const ITEM_H: i32 = 36;
const SEARCH_H: i32 = 44;
const PADDING: i32 = 16;
const MAX_VISIBLE: usize = 12;

// Keycodes (USB HID)
const KEY_ESCAPE: u32 = breengel::keys::ESC;

// ---------------------------------------------------------------------------
// Monotonic clock
// ---------------------------------------------------------------------------

fn clock_ms() -> u64 {
    time::now_monotonic()
        .map(|ts| ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000)
        .unwrap_or(0)
}

// App launching
// ---------------------------------------------------------------------------

fn launch_app(app: &catalog::Entry) -> Result<(), String> {
    if app.mode == catalog::Mode::Terminal {
        use std::os::unix::fs::PermissionsExt;
        let path = &app.argv[0];
        let metadata = std::fs::metadata(path).map_err(|error|
            launch::error_text(path, error.kind() == std::io::ErrorKind::NotFound, &error.to_string()))?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            return Err(format!("Not executable: {path}"));
        }
        libbreenix::fs::access(path, libbreenix::fs::X_OK).map_err(|error|
            launch::error_text(path, matches!(error, Error::Os(Errno::ENOENT)), &error.to_string()))?;
    }
    let argv = if app.mode == catalog::Mode::Gui { launch::gui_argv(&app.argv) }
        else { launch::terminal_argv(&app.argv) };
    let strings: Vec<_> = argv.iter().map(|field| std::ffi::CString::new(field.as_bytes()))
        .collect::<Result<_, _>>().map_err(|error| error.to_string())?;
    let mut pointers: Vec<_> = strings.iter().map(|field| field.as_ptr().cast::<u8>()).collect();
    pointers.push(core::ptr::null());
    libbreenix::process::spawnv(strings[0].as_bytes_with_nul(), pointers.as_ptr())
        .map(|_| ())
        .map_err(|error| launch::error_text(&argv[0], matches!(error, Error::Os(Errno::ENOENT)), &error.to_string()))
}

/// Start the program on row `row` of the list, and leave if it started.
fn try_launch(row: usize, entries: &[catalog::Entry], state: &mut State) {
    let Some(app) = state.found(entries).get(row).copied() else { return };
    match launch_app(app) {
        Ok(()) => process::exit(0),
        Err(error) => state.error = Some(error),
    }
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

fn main() {
    println!("[blauncher] starting");

    let mut args = std::env::args().skip(1);
    let path = match args.next().as_deref() {
        None => "/usr/share/applications/catalog".to_owned(),
        Some("--catalog") => args.next().unwrap_or_else(|| { eprintln!("--catalog requires a file"); process::exit(1) }),
        Some(_) => { eprintln!("usage: blauncher [--catalog FILE]"); process::exit(1) }
    };
    let contents = std::fs::read_to_string(&path).unwrap_or_else(|e| { eprintln!("{path}: {e}"); process::exit(1) });
    let (entries, errors) = catalog::parse(&contents);

    // Panel-sized chromeless window (dimmer provides desktop darkening)
    let panel_w = PANEL_W as u32 + 2 * PADDING as u32;
    let panel_max_h = (PADDING + SEARCH_H + 8 + (MAX_VISIBLE as i32 * ITEM_H) + 24 + PADDING + errors.len() as i32 * 18 + 20) as u32;

    // Create chromeless window (title prefix \x01), BWM will center it
    let mut win = match Window::new(b"\x01Launcher", panel_w, panel_max_h) {
        Ok(w) => w,
        Err(e) => {
            println!("[blauncher] Window::new failed: {}", e);
            process::exit(1);
        }
    };

    // Load display font (TTF) with bitmap fallback
    let mut font_path = win.display_path().to_owned();
    let mut ttf_font: Option<CachedFont> = win.take_display_font();
    let mut font_size = if win.display_size() >= 6.0 { win.display_size() } else { 14.0 };
    if ttf_font.is_some() {
        println!("[blauncher] TTF display font loaded, size={}", font_size);
    } else {
        println!("[blauncher] TTF font not available, using bitmap fallback");
    }

    let ui_scale = win.surface().expect("launcher surface").ui_scale();
    let screen_h = libbreenix::gpu::current_mode().expect("display mode").height as i32;
    let device_w = panel_w * ui_scale;
    let device_h = Layout::opening(ttf_font.as_ref(), font_size, ui_scale, device_w as i32, screen_h, errors.len()).h;
    if win.width() != device_w || win.height() != device_h as u32 {
        win.apply_resize(device_w, device_h as u32).expect("scaled launcher");
    }

    let mut state = State::new(&entries);
    let mut pointer = pointer::Pointer::default();
    let start_ms = clock_ms();
    let mut first_frame = true;
    let mut has_focus = false;

    loop {
        loop {
            let mut status = 0;
            match libbreenix::process::waitpid(-1, &mut status, libbreenix::process::WNOHANG) {
                Ok(pid) if pid.raw() != 0 => continue,
                Err(Error::Os(Errno::EINTR)) => continue,
                _ => break,
            }
        }
        let window_id = win.id();
        let (w,h) = (win.width() as usize, win.height() as usize);
        let mut reload_font = false;
        win.dispatch(|delivered| {
            let time_ms = delivered.time_ns / 1_000_000;
            // The list where this query's results are, for the pointer to land on.
            let layout = Layout::new(ttf_font.as_ref(), font_size, ui_scale, w as i32, h as i32)
                .panel(state.list.items().len(), errors.len());
            state.place(&layout);
            let scale = ui_scale as i32;
            match delivered.event.clone().shortcuts_as_close() {
                Event::KeyPress { ascii, keycode, .. } => {
                    if delivered.event.key_input().is_some_and(|input| libbui::shortcut::standard::PASTE.matches(&input)) {
                        if let Ok(bytes) = libclipboard::get(window_id) {
                            query::paste(&mut state.query, &mut state.query_len, &bytes);
                            state.search(&entries);
                        }
                        return breengel::Handled::Redraw;
                    }
                    let listed = delivered.event.key_input()
                        .filter(|input| matches!(input.key, Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Enter));
                    if let Some(input) = listed {
                        if let ListEvent::Activated(row) = state.list.key(&input) {
                            try_launch(row, &entries, &mut state);
                        }
                    } else if keycode == KEY_ESCAPE || ascii == 0x1b {
                        process::exit(0);
                    } else if (ascii == 8 || ascii == 0x7f) && state.query_len > 0 {
                        // Backspace: the last whole character.
                        state.query_len -= 1;
                        while state.query_len > 0 && state.query[state.query_len] & 0xc0 == 0x80 { state.query_len -= 1; }
                        state.search(&entries);
                    }
                }
                Event::Text { text } => {
                    if query::append(&mut state.query, &mut state.query_len, &text) { state.search(&entries); }
                }
                Event::MouseMove { x, y } | Event::PointerEnter { x, y } => {
                    state.list.update(&pointer.moved(x, y, scale, time_ms));
                }
                Event::PointerLeave { .. } => { state.list.update(&pointer.moved(-scale, -scale, scale, time_ms)); }
                Event::PointerCancel => { state.list.update(&pointer.cancel(scale, time_ms)); }
                Event::Scroll { delta_y, .. } => state.list.scroll(delta_y),
                Event::MouseButton { button: breengel::buttons::LEFT, pressed, x, y } => {
                    if pressed && !layout.contains(x, y) && dismiss::should_dismiss(has_focus) {
                        // Click outside the panel after the window gained focus.
                        process::exit(0);
                    }
                    if let ListEvent::Activated(row) = state.list.update(&pointer.left(pressed, x, y, scale, time_ms)) {
                        try_launch(row, &entries, &mut state);
                    }
                }
                Event::FontChanged => reload_font = true,
                Event::FocusGained => {
                    has_focus = true;
                }
                Event::FocusLost => {
                    if dismiss::should_dismiss(has_focus) {
                        process::exit(0);
                    }
                }
                Event::CloseRequested => {
                    process::exit(0);
                }
                _ => {}
            }
            Handled::Redraw
        }).unwrap_or_else(|e| { eprintln!("[blauncher] dispatch: {e}"); process::exit(1) });

        if reload_font {
            win.put_display_font(ttf_font.take());
            ttf_font = win.take_display_font();
            font_size = win.display_size().max(6.0);
            font_path = win.display_path().to_owned();
        }
        let elapsed_ms = clock_ms().saturating_sub(start_ms);
        state.frame_count = (elapsed_ms.saturating_mul(60) / 1000) as u32;
        state.cursor_blink = (elapsed_ms / 16) as u32;

        let layout = Layout::new(ttf_font.as_ref(), font_size, ui_scale, w as i32, h as i32)
            .panel(state.list.items().len(), errors.len());
        state.place(&layout);
        // Draw the whole frame into the acquired buffer, then publish it.
        match win.surface() {
            Ok(fb) => view::render(fb, w, h, &state, &mut ttf_font, font_size, &entries, &errors),
            Err(e) => {
                println!("[blauncher] ERROR: no window surface: {}", e);
                process::exit(1);
            }
        }
        let bounds = [0, 0, i64::from(win.width()), i64::from(win.height())];
        let mut value = node::value(&state.found(&entries), &errors, state.query(), state.list.selected(), state.list.visible(), has_focus, &font_path, font_size);
        value["error"] = serde_json::json!(state.error);
        win.set_tree(breengel::tree::Tree { root: breengel::tree::Node {
            key: "apps".into(), parent: None, role: breengel::tree::Role::List,
            name: "Applications".into(), value,
            bounds, clip: bounds, flags: vec![breengel::tree::Flag::Enabled, breengel::tree::Flag::Visible],
        }, children: state.nodes("apps") });
        let presented = win.present();
        if first_frame {
            first_frame = false;
            match presented {
                Ok(()) => println!("[blauncher] first frame presented: {}x{}", w, h),
                Err(e) => println!("[blauncher] first frame present failed: {}", e),
            }
        }

        // ~60 FPS
        let _ = time::sleep_ms(16);
    }
}
