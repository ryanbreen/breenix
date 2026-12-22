//! Widget Gallery: the shared desktop parts in their states, with a live copy of each to try
//! (ruling DEV-651 (4)). This file is the window: it opens at the display's scale, waits for
//! events, turns them into libbui input, and draws and publishes only when something changed.
//! The pages (`bgallery/pages/`) and their layout (`bgallery/app.rs`) draw through libbui
//! alone, so `tools/gfx-refgen/gallery` draws the same pages on the host.
#[path = "bgallery/app.rs"]
mod app;
#[path = "bgallery/page.rs"]
mod page;
#[path = "bgallery/pages/mod.rs"]
mod pages;

use app::{Gallery, HEIGHT, TITLE, WIDTH};
use breengel::{Event, Handled, Window};
use libbui::shortcut::Shortcut;
use libbui::tree::Tree;
use libbui::InputState;

/// The shortcuts that close the gallery.
const QUIT: [Shortcut; 2] = [Shortcut::cmd(b'q'), Shortcut::cmd(b'w')];

/// The tree in the window's device pixels.
fn scaled(mut tree: Tree, scale: i64) -> Tree {
    for n in std::iter::once(&mut tree.root).chain(&mut tree.children) {
        n.bounds = n.bounds.map(|v| v * scale);
        n.clip = n.clip.map(|v| v * scale);
    }
    tree
}

fn paint(win: &mut Window, gallery: &Gallery, scale: u32) {
    if let Err(e) = win.acquire(500_000_000) {
        eprintln!("bgallery: acquire: {e}");
    }
    match win.surface() {
        Ok(fb) => fb.batch(|fb| gallery.draw(fb)),
        Err(e) => {
            eprintln!("bgallery: surface: {e}");
            std::process::exit(1);
        }
    }
    win.set_tree(scaled(gallery.tree(), i64::from(scale)));
    if let Err(e) = win.present() {
        eprintln!("bgallery: present: {e}");
    }
}

fn main() {
    let scale = libbreenix::gpu::current_mode().map(|m| m.scale).unwrap_or(1).clamp(1, 2);
    let mut win = Window::new(TITLE.as_bytes(), WIDTH as u32 * scale, HEIGHT as u32 * scale).unwrap_or_else(|e| {
        eprintln!("bgallery: window: {e}");
        std::process::exit(1)
    });
    let s = scale as i32;
    let mut gallery = Gallery::new(win.width() as i32 / s, win.height() as i32 / s);
    let mut buttons = 0u32;
    let mut redraw = true;
    loop {
        if redraw {
            paint(&mut win, &gallery, scale);
            redraw = false;
        }
        let mut quit = false;
        let mut resize = None;
        let mut serial = false;
        let mut changed_any = false;
        let result = win.wait_dispatch(u64::MAX, |delivered| {
            serial |= delivered.serial != 0;
            let time = delivered.time_ns / 1_000_000;
            let at = |x: i32, y: i32, now: u32, before: u32| InputState::from_raw(x.div_euclid(s), y.div_euclid(s), now, before, time);
            let changed = match &delivered.event {
                Event::MouseMove { x, y } | Event::PointerEnter { x, y } => gallery.pointer(&at(*x, *y, buttons, buttons)),
                Event::PointerLeave { .. } => gallery.pointer(&at(-s, -s, buttons, buttons)),
                Event::MouseButton { button, pressed, x, y } if *button == breengel::buttons::LEFT => {
                    let before = buttons;
                    buttons = u32::from(*pressed);
                    gallery.pointer(&at(*x, *y, buttons, before))
                }
                Event::MouseButton { button, pressed: true, x, y } if *button == breengel::buttons::RIGHT => {
                    gallery.secondary(x.div_euclid(s), y.div_euclid(s))
                }
                // A cancelled press ends off the window's controls, so no control acts on it.
                Event::PointerCancel | Event::FocusLost if buttons != 0 => {
                    let before = buttons;
                    buttons = 0;
                    gallery.pointer(&at(-s, -s, 0, before))
                }
                Event::Scroll { delta_y, .. } if *delta_y != 0 => gallery.wheel(*delta_y),
                // Typed text comes from the key press alone (which a held key repeats); the
                // Text event that follows it carries the same text and is left alone.
                Event::KeyPress { .. } => match delivered.event.key_input() {
                    Some(key) if QUIT.iter().any(|q| q.matches(&key)) => {
                        quit = true;
                        false
                    }
                    Some(key) => {
                        gallery.set_time(time);
                        gallery.key(&key)
                    }
                    None => false,
                },
                Event::CloseRequested => {
                    quit = true;
                    false
                }
                Event::ResizeRequested { width, height } => {
                    resize = Some((*width, *height));
                    true
                }
                Event::Resized { width, height } => {
                    gallery.resize(*width as i32 / s, *height as i32 / s);
                    true
                }
                // libbui draws with its own pinned font today, so a font change only lays
                // the page out again.
                Event::FontChanged => {
                    gallery.relayout();
                    true
                }
                _ => false,
            };
            changed_any |= changed;
            if changed {
                Handled::Redraw
            } else {
                Handled::NoChange
            }
        });
        let count = match result {
            Ok(count) => count,
            Err(e) => {
                eprintln!("bgallery: dispatch: {e}");
                std::process::exit(1);
            }
        };
        if quit {
            std::process::exit(0);
        }
        if let Some((w, h)) = resize {
            match win.apply_resize(w, h) {
                Ok(()) => gallery.resize(win.width() as i32 / s, win.height() as i32 / s),
                Err(e) => eprintln!("bgallery: resize: {e}"),
            }
        }
        redraw |= changed_any || resize.is_some();
        if !redraw && count != 0 && serial {
            if let Err(e) = win.commit_no_change() {
                eprintln!("bgallery: commit: {e}");
            }
        }
    }
}
