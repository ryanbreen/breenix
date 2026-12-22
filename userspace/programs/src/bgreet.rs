//! bgreet: the desktop's login screen (`docs/users/login.md`, "Desktop logins").
//!
//! bdm runs it as the `greeter` account, beside `bwm --greeter`, with one end of a
//! socket pair at descriptor 3. Its first frame from bdm says what to show: the list
//! of accounts and a password field, or, on a box whose account at uid 1000 still has
//! the install lock, the first-boot form that sets that account's password. bgreet's
//! own checks are that the two copies of a new password match and are long enough: it sends
//! what was typed to bdm, wipes its fields, and shows bdm's answer. It ignores a
//! request to close; it ends when bdm ends it.
//!
//! Keys: Up and Down choose an account, Tab and Shift+Tab move the focus, Enter logs in
//! (or sets the password), Backspace deletes a character, and Escape clears the
//! password (or leaves the new-password form).
#[path = "bgreet/greeter_side.rs"]
mod greeter_side;
#[path = "bgreet/model.rs"]
mod model;
#[path = "bgreet/protocol.rs"]
mod protocol;
#[path = "secret_field.rs"]
mod secret_field;
#[path = "bgreet/view.rs"]
mod view;
/// The secret field's bound, which bprefs takes from its helper's wire format.
mod wire {
    pub use crate::protocol::MAX_SECRET;
}

use breengel::{Event, Handled, Window};
use model::{Key, Model};
use greeter_side::{parse_reply, MAX_REPLY};
use protocol::frame_at;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixStream;
use view::{Hit, Target};

/// The descriptor bdm's socket arrives at.
const SOCKET_FD: i32 = 3;
/// Keys that only modify others.
const MODIFIER_KEYS: [u32; 8] = [29, 42, 54, 56, 97, 100, 125, 126];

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

fn click(model: &mut Model, hits: &[Hit], x: i32, y: i32) -> Option<Vec<u8>> {
    let hit = hits.iter().rev().find(|h| view::contains(h.rect, x, y))?;
    match hit.target {
        Target::Account(index) => {
            model.choose(index);
            model.focus_on(model::Focus::Password);
            None
        }
        Target::Control(model::Focus::Submit) => model.submit(),
        Target::Control(focus) => {
            model.focus_on(focus);
            None
        }
    }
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
    let mut model = Model::new(hello).unwrap_or_else(|| fail("bdm's first frame is not HELLO"));
    link.socket.set_nonblocking(true).unwrap_or_else(|e| fail(&format!("socket: {e}")));

    let mut win = Window::new(b"Log In", view::WIN_W, view::WIN_H).unwrap_or_else(|e| fail(&format!("window: {e}")));
    let scale = win.surface().map(|fb| fb.ui_scale()).unwrap_or(1);
    if scale != 1 {
        if let Err(e) = win.apply_resize(view::WIN_W * scale, view::WIN_H * scale) {
            eprintln!("[bgreet] resize: {e}");
        }
    }
    let mut font = win.take_display_font();
    let mut hits: Vec<Hit> = Vec::new();
    let mut redraw = true;
    println!("[bgreet] login screen shown");
    loop {
        if redraw {
            match win.surface() {
                Ok(fb) => hits = view::render(fb, &model, scale, &mut font),
                Err(e) => {
                    model.wipe();
                    fail(&format!("surface: {e}"));
                }
            }
            view::publish(&mut win, &model, &hits);
            if let Err(e) = win.present() {
                eprintln!("[bgreet] present: {e}");
            }
            redraw = false;
        }
        let mut outgoing: Vec<Vec<u8>> = Vec::new();
        let mut resize = None;
        let mut reload_font = false;
        let mut changed = false;
        let mut serial = false;
        let count = match win.wait_dispatch(100_000_000, |delivered| {
            serial |= delivered.serial != 0;
            // Matched in place: a clone would leave typed text in a String bgreet frees
            // unwiped.
            match &delivered.event {
                Event::KeyPress { keycode, modifiers, .. } => {
                    if MODIFIER_KEYS.contains(keycode) {
                        return Handled::NoChange;
                    }
                    if let Some(key) = key_of(*keycode, modifiers.shift) {
                        outgoing.extend(model.key(key));
                    }
                }
                // bwm also sends control text after Tab and Enter.
                Event::Text { text } if !text.chars().all(char::is_control) => model.text(text),
                Event::MouseButton { button: breengel::buttons::LEFT, pressed: true, x, y } => {
                    outgoing.extend(click(&mut model, &hits, *x, *y));
                }
                Event::ResizeRequested { width, height } => resize = Some((*width, *height)),
                Event::FontChanged => reload_font = true,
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
        if reload_font {
            win.put_display_font(font.take());
            font = win.take_display_font();
        }
        while let Some(reply) = link.poll() {
            model.reply(reply);
            redraw = true;
        }
        redraw |= changed;
        if !redraw && count != 0 && serial {
            if let Err(e) = win.commit_no_change() {
                eprintln!("[bgreet] commit: {e}");
            }
        }
    }
}
