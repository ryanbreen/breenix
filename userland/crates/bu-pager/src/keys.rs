//! lesskey(1) FILE FORMAT. Translate text bindings into the pager's normal
//! key events. Extra input is queued separately so a binding cannot recurse.
use bu_screen::Key;
use std::{
    collections::{BTreeMap, VecDeque},
    io,
};

#[derive(Default)]
pub struct Bindings {
    bindings: Vec<Binding>,
    stop: [bool; 2],
    pub vars: BTreeMap<Vec<u8>, Vec<u8>>,
}
struct Binding {
    edit: bool,
    trigger: Vec<Key>,
    expansion: Vec<Key>,
    status: Option<u8>,
}
#[derive(Default)]
pub struct Pending {
    pub queue: VecDeque<Key>,
    partial: Vec<Key>,
    pub status: u8,
}
fn invalid() -> io::Error {
    io::Error::other("invalid lesskey binding")
}
pub(super) fn byte(c: u8) -> Key {
    match c {
        8 | 127 => Key::Backspace,
        13 | 10 => Key::Enter,
        27 => Key::Escape,
        _ => Key::Byte(c),
    }
}
fn keys(s: &[u8]) -> io::Result<Vec<Key>> {
    let mut out = Vec::new();
    let mut it = s.iter().copied().peekable();
    while let Some(c) = it.next() {
        out.push(match c {
            b'^' => byte(match it.next().ok_or_else(invalid)? {
                b'?' => 127,
                c => c & 31,
            }),
            b'\\' => match it.next().ok_or_else(invalid)? {
                b'k' => match it.next().ok_or_else(invalid)? {
                    b'u' => Key::Up,
                    b'd' => Key::Down,
                    b'l' => Key::Left,
                    b'r' => Key::Right,
                    b'U' => Key::PageUp,
                    b'D' => Key::PageDown,
                    b'e' => Key::End,
                    b'h' => Key::Home,
                    b'i' => Key::Insert,
                    b'x' => Key::Delete,
                    b'b' => Key::Backspace,
                    _ => return Err(invalid()),
                },
                b'b' => Key::Backspace,
                b'e' => Key::Escape,
                b'r' | b'n' => Key::Enter,
                b't' => Key::Byte(b'\t'),
                d @ b'0'..=b'7' => {
                    let mut n = d - b'0';
                    for _ in 1..3 {
                        if let Some(d) = it.next_if(|c| matches!(c, b'0'..=b'7')) {
                            n = n.wrapping_mul(8) + (d - b'0')
                        } else {
                            break;
                        }
                    }
                    byte(n)
                }
                c => byte(c),
            },
            c => byte(c),
        })
    }
    Ok(out)
}

fn action(name: &[u8], edit: bool) -> io::Result<Vec<Key>> {
    let seq: &[u8] = if edit {
        match name {
            b"left" => return Ok(vec![Key::Left]),
            b"right" => return Ok(vec![Key::Right]),
            b"home" => return Ok(vec![Key::Home]),
            b"end" => return Ok(vec![Key::End]),
            b"up" => return Ok(vec![Key::Up]),
            b"down" => return Ok(vec![Key::Down]),
            b"delete" => return Ok(vec![Key::Delete]),
            b"backspace" => b"\x08",
            b"abort" => b"\x1b",
            b"noaction" | b"invalid" => b"",
            _ => return Err(invalid()),
        }
    } else {
        match name {
            b"goto-end" | b"goto-end-buffered" => b"G",
            b"goto-line" => b"g",
            b"forw-line" | b"forw-line-force" => b"j",
            b"back-line" => b"k",
            b"forw-screen" | b"forw-screen-force" | b"forw-window" => b" ",
            b"back-screen" | b"back-window" => b"b",
            b"forw-scroll" => b"d",
            b"back-scroll" => b"u",
            b"left-scroll" => return Ok(vec![Key::Left]),
            b"right-scroll" => return Ok(vec![Key::Right]),
            b"forw-search" => b"/",
            b"back-search" => b"?",
            b"repeat-search" => b"n",
            b"reverse-search" => b"N",
            b"next-file" => b":n",
            b"prev-file" => b":p",
            b"examine" => b":e",
            b"next-tag" => b":n",
            b"prev-tag" => b":p",
            b"status" => b"=",
            b"quit" => b"q",
            b"forw-forever" => b"F",
            b"repaint" | b"repaint-flush" => b"\x0c",
            b"set-mark" => b"m",
            b"goto-mark" => b"'",
            b"help" => b"h",
            b"clear-search" => b"\x1bU",
            b"noaction" | b"invalid" => b"",
            _ => return Err(invalid()),
        }
    };
    Ok(seq.iter().copied().map(byte).collect())
}
impl Bindings {
    pub fn load(&mut self, bytes: &[u8], inline: bool) -> io::Result<()> {
        let mut source = bytes.to_vec();
        if inline {
            let mut slash = false;
            for c in &mut source {
                if !slash && *c == b';' {
                    *c = b'\n'
                }
                slash = !slash && *c == b'\\';
            }
        }
        let mut section = 0;
        for line in source.split(|&c| c == b'\n') {
            let line = line.trim_ascii();
            match line {
                b"#command" => section = 0,
                b"#line-edit" => section = 1,
                b"#env" => section = 2,
                b"#stop" if section < 2 => self.stop[section] = true,
                [] | [b'#', ..] => (),
                _ if section == 2 => {
                    let mut parts = line.splitn(2, |&c| c == b'=');
                    let name = parts.next().unwrap_or_default().trim_ascii();
                    let value = parts.next().ok_or_else(invalid)?.trim_ascii_start();
                    if let Some(k) = name.strip_suffix(b"+") {
                        self.vars
                            .entry(k.trim_ascii().to_vec())
                            .or_default()
                            .extend_from_slice(value)
                    } else {
                        self.vars.insert(name.to_vec(), value.to_vec());
                    }
                }
                _ => {
                    let mut escaped = false;
                    let split = line
                        .iter()
                        .position(|&c| {
                            let boundary = !escaped && c.is_ascii_whitespace();
                            escaped = !escaped && c == b'\\';
                            boundary
                        })
                        .ok_or_else(invalid)?;
                    let trigger = keys(&line[..split])?;
                    if !(1..=15).contains(&trigger.len()) {
                        return Err(invalid());
                    }
                    let mut parts = line[split..]
                        .trim_ascii_start()
                        .splitn(2, u8::is_ascii_whitespace);
                    let name = parts.next().unwrap_or_default();
                    let extra = parts.next().unwrap_or_default().trim_ascii_start();
                    let mut expansion = action(name, section == 1)?;
                    let status = if name == b"quit" {
                        extra.first().copied()
                    } else {
                        expansion.extend(keys(extra)?);
                        None
                    };
                    self.bindings.push(Binding {
                        edit: section == 1,
                        trigger,
                        expansion,
                        status,
                    });
                }
            }
        }
        Ok(())
    }
    pub fn translate(&self, edit: bool, p: &mut Pending, key: Key) -> Option<Key> {
        if self.bindings.is_empty() && !self.stop[edit as usize] {
            return Some(key);
        }
        p.partial.push(key);
        for b in self.bindings.iter().rev() {
            if b.edit != edit || !b.trigger.starts_with(&p.partial) {
                continue;
            }
            if b.trigger.len() != p.partial.len() {
                return None;
            }
            p.partial.clear();
            p.queue.extend(b.expansion.iter().cloned());
            p.status = b.status.unwrap_or(0);
            return p.queue.pop_front();
        }
        let mut keys = std::mem::take(&mut p.partial).into_iter();
        if self.stop[edit as usize] {
            return None;
        }
        let first = keys.next();
        p.queue.extend(keys);
        first
    }
}
