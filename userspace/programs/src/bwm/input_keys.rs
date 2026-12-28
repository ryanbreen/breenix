//! Core-key translation harvested from #2476 dfc2e318, without repeat policy.
use super::session::{self, Input};
use libbreenix::input::{self, kind, Capability, Event};
use libbreenix::window::abi;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Num Lock. It is on from the start: a Mac's keyboard has digits on its number pad and nothing else.
static NUM_LOCK: AtomicBool = AtomicBool::new(true);

/// Follow the Num Lock key, whoever has the keyboard.
pub(super) fn follow_num_lock(event: &Event) {
    if (event.kind, event.code, event.value) == (kind::KEY, input::key::NUM_LOCK, 1) { NUM_LOCK.fetch_xor(true, Relaxed); }
}

/// Whether a key of the number pad moves in place of typing. With Shift it does that under Num Lock too,
/// as in X11, so that a selection can grow.
fn moves(code: u16, mods: u32) -> bool {
    matches!(code, 71..=73 | 75..=77 | 79..=83) && (!NUM_LOCK.load(Relaxed) || mods & input::modifier::SHIFT != 0)
}

/// US key text uses the physical key code; modifiers remain independent bits.
fn key_text(code: u16, mods: u32) -> Option<u8> {
    let shift = mods & libbreenix::input::modifier::SHIFT != 0;
    let ctrl = mods & libbreenix::input::modifier::CTRL != 0;
    let letter = match code {
        16..=25 => Some(b"qwertyuiop"[(code - 16) as usize]),
        30..=38 => Some(b"asdfghjkl"[(code - 30) as usize]),
        44..=50 => Some(b"zxcvbnm"[(code - 44) as usize]),
        _ => None,
    };
    if let Some(c) = letter {
        return Some(if ctrl { c - b'a' + 1 } else if shift { c.to_ascii_uppercase() } else { c });
    }
    match code {
        input::key::ESC => Some(0x1b),
        14 => Some(0x08),
        input::key::TAB => Some(b'\t'),
        input::key::ENTER => Some(b'\r'),
        2..=11 => Some(if shift {
            b"!@#$%^&*()"[(code - 2) as usize]
        } else {
            b"1234567890"[(code - 2) as usize]
        }),
        12 => Some(if shift { b'_' } else { b'-' }),
        13 => Some(if shift { b'+' } else { b'=' }),
        26 => Some(if shift { b'{' } else { b'[' }),
        27 => Some(if shift { b'}' } else { b']' }),
        39 => Some(if shift { b':' } else { b';' }),
        40 => Some(if shift { b'"' } else { b'\'' }),
        41 => Some(if shift { b'~' } else { b'`' }),
        43 => Some(if shift { b'|' } else { b'\\' }),
        51 => Some(if shift { b'<' } else { b',' }),
        52 => Some(if shift { b'>' } else { b'.' }),
        53 => Some(if shift { b'?' } else { b'/' }),
        57 => Some(b' '),
        // The number pad types the same with every modifier.
        55 => Some(b'*'),
        71..=83 => Some(b"789-456+1230."[(code - 71) as usize]),
        96 => Some(b'\r'),
        98 => Some(b'/'),
        117 => Some(b'='),
        121 => Some(b','),
        _ => None,
    }
}

/// The key as a shortcut names it, or 0 if it has no such name. A key of the number pad that moves is
/// an arrow or the like, and not its digit.
pub(super) fn chord_key(code: u16, mods: u32) -> u8 {
    match code {
        _ if moves(code, mods) => 0,
        input::key::ENTER => b'\r',
        input::key::TAB => b'\t',
        input::key::ESC => 27,
        14 => 8,
        _ => key_text(code, 0).unwrap_or(0),
    }
}

pub(super) fn normalize(value: i32, cap: Capability, extent: usize) -> i32 {
    ((value as i64 - cap.minimum as i64) * extent.saturating_sub(1) as i64
        / (cap.maximum as i64 - cap.minimum as i64))
        .clamp(0, extent.saturating_sub(1) as i64) as i32
}

pub(super) fn events(source: Event, payload: &[u8]) -> Vec<abi::WindowEvent> {
    let mut events = Vec::new();
    match source.kind {
        kind::KEY if source.value == 0 => events.push(session::event(Input::KeyRelease {
            keycode: source.code as u32,
            modifiers: source.flags,
        })),
        kind::KEY => {
            let text = key_text(source.code, source.flags).filter(|_| !moves(source.code, source.flags));
            events.push(session::event(Input::Key {
                keycode: source.code as u32,
                modifiers: source.flags,
                repeat: source.value == 2,
                text,
            }));
            // A Command chord is a shortcut: the key press carries its letter for matching,
            // but no field may type it.
            let command = source.flags & input::modifier::SUPER != 0;
            if let Some(text) = text.filter(|_| !command) {
                let mut bytes = [0; 240];
                bytes[0] = text;
                events.push(session::event(Input::Text { bytes, len: 1 }));
            }
        }
        kind::TEXT => {
            let text = std::str::from_utf8(payload).expect("core UTF-8");
            let mut at = 0;
            while at < text.len() {
                let mut end = (at + 240).min(text.len());
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                let mut bytes = [0; 240];
                bytes[..end - at].copy_from_slice(&payload[at..end]);
                events.push(session::event(Input::Text {
                    bytes,
                    len: (end - at) as u32,
                }));
                at = end;
            }
        }
        _ => {}
    }
    for (index, event) in events.iter_mut().enumerate() {
        event.serial = if index == 0 {
            source.serial
        } else {
            input::abi::derived_serial(source.serial, index as u32).expect("input derivation")
        };
        event.time_ns = source.time_ns;
        event.modifiers = source.flags;
        if source.kind == kind::KEY && NUM_LOCK.load(Relaxed) { event.flags |= abi::EVENT_NUM_LOCK; }
    }
    events
}
