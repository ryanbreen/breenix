//! bgreet: the desktop's login screen (`docs/users/login.md`, "Desktop logins").
//!
//! bdm runs it as the `greeter` account, beside `bwm --greeter`, with one end of a
//! socket pair at descriptor 3. Its first frame from bdm says what to show: the list
//! of accounts and a password field, or, on a box whose account at uid 1000 still has
//! the install lock, the first-boot form that sets that account's password. bgreet's
//! own checks are that the two copies of a new password match and are long enough: it sends
//! what was typed to bdm, wipes its fields, and shows bdm's answer.
//!
//! It covers the whole display (ruling DEV-657): the splash's field and mark, the time, and
//! one card. Its window has no frame, no controls, and no app bar entry, and it ignores a
//! request to close; it ends when bdm ends it.
//!
//! Keys: Up and Down choose an account, Tab and Shift+Tab move the focus, Enter goes on, logs
//! in, or sets the password, Backspace deletes a character, and Escape clears the password,
//! then goes back to the accounts (or leaves the new-password form).
#[path = "bgreet/greeter_side.rs"]
mod greeter_side;
#[path = "bgreet/mark.rs"]
mod mark;
#[path = "bgreet/model.rs"]
mod model;
#[path = "bgreet/protocol.rs"]
mod protocol;
#[path = "bgreet/tree.rs"]
mod tree;
#[path = "bgreet/view.rs"]
mod view;
use libbui::secret_field;
// The longest password the shared field takes is the longest bdm takes.
const _: () = assert!(secret_field::MAX_SECRET == protocol::MAX_SECRET);

use breengel::{Event, Handled, Window};
use model::{Key, Model};
use greeter_side::{parse_reply, MAX_REPLY};
use protocol::frame_at;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixStream;
use libbreenix::window::abi::limits::MAX_DIMENSION;
use libgfx::surface::{Format, Surface};
use view::{Hit, Pointer, Target};

/// The descriptor bdm's socket arrives at.
const SOCKET_FD: i32 = 3;
/// Keys that only modify others.
const MODIFIER_KEYS: [u32; 8] = [29, 42, 54, 56, 97, 100, 125, 126];
/// The accounts the test image's fixtures add, which the list puts last.
const FIXTURES: &str = "/etc/breenix/test-fixtures";

fn fail(why: &str) -> ! {
    eprintln!("[bgreet] {why}");
    std::process::exit(1)
}

fn key_of(keycode: u32, shift: bool) -> Option<Key> {
    Some(match keycode {
        15 if shift => Key::BackTab,
        15 => Key::Tab,
        103 => Key::Up,
        108 => Key::Down,
        28 | 96 => Key::Enter,
        1 => Key::Escape,
        14 => Key::Backspace,
        58 => Key::CapsLock,
        _ => return None,
    })
}

/// bdm's socket and the bytes of a frame not yet whole.
struct Link {
    socket: UnixStream,
    input: Vec<u8>,
}

impl Link {
    /// The first frame, read while blocking: bgreet's window waits on it.
    fn hello(&mut self) -> protocol::Reply {
        let mut buffer = [0u8; 4096];
        loop {
            if let Some(reply) = self.next() {
                return reply;
            }
            match self.socket.read(&mut buffer) {
                Ok(0) => fail("bdm closed the socket before its first frame"),
                Ok(n) => self.input.extend_from_slice(&buffer[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => fail(&format!("socket: {e}")),
            }
        }
    }

    /// The next whole frame already read, if any.
    fn next(&mut self) -> Option<protocol::Reply> {
        let (body, next) = frame_at(&self.input, MAX_REPLY).unwrap_or_else(|why| fail(&format!("bdm sent a bad frame: {why}")))?;
        let reply = parse_reply(&self.input[body]).unwrap_or_else(|why| fail(&format!("bdm sent a bad reply: {why}")));
        self.input.drain(..next);
        Some(reply)
    }

    /// Whatever bdm has sent, without waiting.
    fn poll(&mut self) -> Option<protocol::Reply> {
        let mut buffer = [0u8; 4096];
        loop {
            match self.socket.read(&mut buffer) {
                Ok(0) => fail("bdm closed the socket"),
                Ok(n) => self.input.extend_from_slice(&buffer[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => fail(&format!("socket: {e}")),
            }
        }
        self.next()
    }

    /// Send a request frame, then wipe it.
    fn send(&mut self, mut frame: Vec<u8>) {
        self.socket.set_nonblocking(false).unwrap_or_else(|e| fail(&format!("socket: {e}")));
        let sent = self.socket.write_all(&frame);
        secret_field::wipe(&mut frame);
        sent.unwrap_or_else(|e| fail(&format!("send to bdm: {e}")));
        self.socket.set_nonblocking(true).unwrap_or_else(|e| fail(&format!("socket: {e}")));
    }
}

/// The left button went down on `target`: a field takes the keyboard, and an account is chosen
/// with the keyboard in its password field. A button waits for the release.
fn press(model: &mut Model, target: Target) {
    match target {
        Target::Account(index) if !model.busy() => {
            model.choose(index);
            model.pick();
        }
        Target::Page(index) => model.choose(index),
        Target::Control(focus) if model.secret(focus).is_some() => model.focus_on(focus),
        _ => {}
    }
}

/// The left button came up over the button it went down on.
fn release(model: &mut Model, target: Target) -> Option<Vec<u8>> {
    match target {
        Target::Control(focus) if model.secret(focus).is_none() => model.press(focus),
        _ => None,
    }
}

/// The time to the minute, as "4:20 PM ET".
fn minute() -> String {
    breengel::local_time::minute((libbreenix::ui_clock::wall_ns() / 1_000_000_000) as i64)
}

/// The mark, drawn once: each frame copies it.
fn mark_surface(scale: u32) -> Option<Surface> {
    let k = scale as usize;
    let mut surface = Surface::new(view::MARK_W as usize * k, view::MARK_H as usize * k, Format::BGRX)
        .map_err(|e| eprintln!("[bgreet] mark: {e:?}")).ok()?;
    surface.clear(view::FIELD);
    surface.batch(|fb| {
        for ([x, y, w, h], color) in mark::rectangles(scale as u16) {
            libgfx::shapes::fill_rect(fb, x, y, w, h, color);
        }
    });
    Some(surface)
}

fn main() {
    if std::env::args_os().len() > 1 {
        eprintln!("usage: bgreet (bdm starts it)");
        std::process::exit(2);
    }
    // SAFETY: bdm placed bgreet's end of the socket pair at this descriptor, and
    // `Link` is its one owner in bgreet.
    let socket = unsafe { UnixStream::from_raw_fd(SOCKET_FD) };
    let mut link = Link { socket, input: Vec::with_capacity(MAX_REPLY) };
    let hello = link.hello();
    // An image without fixtures has no such file.
    let record = std::fs::read_to_string(FIXTURES).unwrap_or_default();
    let mut model = Model::new(hello, &model::fixture_names(&record)).unwrap_or_else(|| fail("bdm's first frame is not HELLO"));
    link.socket.set_nonblocking(true).unwrap_or_else(|e| fail(&format!("socket: {e}")));

    let mode = libbreenix::gpu::current_mode().unwrap_or_else(|e| fail(&format!("display mode: {e}")));
    let mut scale = mode.scale;
    // bwm draws no frame round a window whose title starts with this mark, keeps it off the app
    // bar, and puts one of the display's size at its top left. On a display larger than a window
    // may be, bwm centers it on the same field.
    let [w, h] = [mode.width, mode.height].map(|n| n.min(MAX_DIMENSION));
    let mut win = Window::new_without_fonts(b"\x01Log In", w, h).unwrap_or_else(|e| fail(&format!("window: {e}")));
    let mut badge = mark_surface(scale);
    let mut hits: Vec<Hit> = Vec::new();
    let mut pointer = Pointer::default();
    let mut clock = minute();
    let mut redraw = true;
    println!("[bgreet] login screen shown");
    loop {
        if redraw {
            let drawn = match win.surface() {
                Ok(fb) => {
                    // The display's scale can change with its mode, which resizes the window.
                    if fb.ui_scale() != scale {
                        scale = fb.ui_scale();
                        badge = mark_surface(scale);
                    }
                    hits = view::render(fb, &model, &clock, pointer, |fb, x, y| {
                        if let Some(badge) = &badge {
                            libgfx::blit::blit(fb, badge, x * scale as i32, y * scale as i32);
                        }
                    });
                    Ok(())
                }
                Err(e) => Err(e),
            };
            // The window asks for a lost frame again, with a resize.
            if let Err(e) = drawn {
                if !win.pausing() {
                    model.wipe();
                    fail(&format!("surface: {e}"));
                }
            }
            tree::publish(&mut win, &model, &hits, scale);
            if let Err(e) = win.present() {
                if !win.pausing() { eprintln!("[bgreet] present: {e}"); }
            }
            redraw = false;
        }
        let mut outgoing: Vec<Vec<u8>> = Vec::new();
        let mut resize = None;
        let mut changed = false;
        let mut serial = false;
        let count = match win.wait_dispatch(100_000_000, |delivered| {
            serial |= delivered.serial != 0;
            let at = |x: i32, y: i32| view::at(&hits, x / scale as i32, y / scale as i32);
            let before = pointer;
            // Matched in place: a clone would leave typed text in a String bgreet frees
            // unwiped.
            match &delivered.event {
                Event::KeyPress { keycode, modifiers, repeat, .. } => {
                    if MODIFIER_KEYS.contains(keycode) || (*keycode == 58 && *repeat) {
                        return Handled::NoChange;
                    }
                    if let Some(key) = key_of(*keycode, modifiers.shift) {
                        outgoing.extend(model.key(key));
                    }
                }
                // bwm also sends control text after Tab and Enter.
                Event::Text { text } if !text.chars().all(char::is_control) => outgoing.extend(model.text(text)),
                Event::MouseButton { button: breengel::buttons::LEFT, pressed: true, x, y } => {
                    pointer.over = at(*x, *y);
                    pointer.down = pointer.over;
                    if let Some(target) = pointer.down {
                        press(&mut model, target);
                    }
                }
                Event::MouseButton { button: breengel::buttons::LEFT, pressed: false, x, y } => {
                    pointer.over = at(*x, *y);
                    if let Some(target) = pointer.down.take().filter(|&t| pointer.over == Some(t)) {
                        outgoing.extend(release(&mut model, target));
                    }
                }
                Event::MouseMove { x, y } | Event::PointerEnter { x, y } => {
                    pointer.over = at(*x, *y);
                    if pointer == before {
                        return Handled::NoChange;
                    }
                }
                Event::PointerLeave { .. } | Event::PointerCancel => pointer = Pointer::default(),
                // The wheel moves through the accounts, a row a step.
                Event::Scroll { delta_y, .. } if *delta_y != 0 && model.screen == model::Screen::People => {
                    model.choose_from(-*delta_y);
                }
                Event::ResizeRequested { width, height } => resize = Some((*width, *height)),
                // The login screen stays until bdm ends it.
                Event::CloseRequested | Event::Resized { .. } => return Handled::NoChange,
                _ => return Handled::NoChange,
            }
            changed = true;
            Handled::Redraw
        }) {
            Ok(count) => count,
            Err(libbreenix::error::Error::Os(libbreenix::errno::Errno::ETIMEDOUT)) => 0,
            Err(e) => {
                model.wipe();
                fail(&format!("dispatch: {e}"));
            }
        };
        for frame in outgoing {
            link.send(frame);
        }
        if let Some((w, h)) = resize {
            if let Err(e) = win.apply_resize(w, h) {
                eprintln!("[bgreet] resize: {e}");
            }
        }
        while let Some(reply) = link.poll() {
            model.reply(reply);
            redraw = true;
        }
        let now = minute();
        redraw |= changed || now != clock;
        clock = now;
        if !redraw && count != 0 && serial {
            if let Err(e) = win.commit_no_change() {
                eprintln!("[bgreet] commit: {e}");
            }
        }
    }
}
