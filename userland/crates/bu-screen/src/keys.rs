use super::{columns, Event, Terminal};
use std::{
    io,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Byte(u8),
    Escape,
    Enter,
    Backspace,
    Delete,
    Insert,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Function(u8),
    /// Breenix console contract §5.5 (Shift 1, Alt 2, Control 4, and Super 8).
    Modified(Box<Key>, u8),
    Paste(Vec<u8>),
}
#[derive(Debug, PartialEq, Eq)]
pub enum Input {
    Key(Key),
    Resize,
    Suspend,
    Signal(i32),
    Eof,
    Timeout,
}

// XTerm Control Sequences: DECCKM (CSI/SS3), editing keypad, DECSET 2004.
const START: &[u8] = b"\x1b[200~";
const END: &[u8] = b"\x1b[201~";
/// A paste that is longer than this comes in parts.
const MOST_PASTE: usize = 1 << 16;
const KEYS: &[(&[u8], Key)] = &[
    (b"\x1b[A", Key::Up),
    (b"\x1b[B", Key::Down),
    (b"\x1b[C", Key::Right),
    (b"\x1b[D", Key::Left),
    (b"\x1bOA", Key::Up),
    (b"\x1bOB", Key::Down),
    (b"\x1bOC", Key::Right),
    (b"\x1bOD", Key::Left),
    (b"\x1b[H", Key::Home),
    (b"\x1b[F", Key::End),
    (b"\x1bOH", Key::Home),
    (b"\x1bOF", Key::End),
    (b"\x1bOP", Key::Function(1)),
    (b"\x1bOQ", Key::Function(2)),
    (b"\x1b[[B", Key::Function(2)),
    (b"\x1bOR", Key::Function(3)),
    (b"\x1bOS", Key::Function(4)),
    (b"\x1b[1~", Key::Home),
    (b"\x1b[2~", Key::Insert),
    (b"\x1b[3~", Key::Delete),
    (b"\x1b[4~", Key::End),
    (b"\x1b[5~", Key::PageUp),
    (b"\x1b[6~", Key::PageDown),
    (b"\x1b[7~", Key::Home),
    (b"\x1b[8~", Key::End),
    (b"\x1b[15~", Key::Function(5)),
    (b"\x1b[17~", Key::Function(6)),
    (b"\x1b[18~", Key::Function(7)),
    (b"\x1b[19~", Key::Function(8)),
    (b"\x1b[20~", Key::Function(9)),
    (b"\x1b[21~", Key::Function(10)),
    (b"\x1b[23~", Key::Function(11)),
    (b"\x1b[24~", Key::Function(12)),
];

fn fold_enter(k: Key) -> Key {
    if k == Key::Byte(10) {
        Key::Enter
    } else {
        k
    }
}
fn byte_key(byte: u8) -> Key {
    match byte {
        27 => Key::Escape,
        8 | 127 => Key::Backspace,
        b'\n' | b'\r' => Key::Enter,
        b => Key::Byte(b),
    }
}

// XTerm Control Sequences, PC-style function keys. Modified keys insert
// ";modifier" before the final byte, with parameter 1 for CSI letters.
// bcapture --linux infocmp -1 -x xterm-256color also gives kcbt (Shift-Tab).
fn modified(bytes: &[u8]) -> Option<(Key, usize)> {
    let body = bytes.strip_prefix(b"\x1b[")?;
    if body.starts_with(b"Z") {
        return Some((Key::Modified(Box::new(Key::Byte(b'\t')), 1), 3));
    }
    // Console contract §5.5 adds Super, CSI byte;modifier u, and :2.
    // Each repeat is one more occurrence of the same key.
    let split = body.iter().take(4).position(|&b| b == b';')?;
    let (modifier, tail) = match &body[split + 1..] {
        [b'1', digit @ b'0'..=b'6', tail @ ..] => (10 + (digit - b'0'), tail),
        [digit @ b'2'..=b'9', tail @ ..] => (digit - b'0', tail),
        _ => return None,
    };
    let tail = tail.strip_prefix(b":2").unwrap_or(tail);
    let end = *tail.first()?;
    let code = &body[..split];
    let key = if end == b'u' {
        byte_key(std::str::from_utf8(code).ok()?.parse().ok()?)
    } else {
        let (_, key) = KEYS.iter().find(|(sequence, _)| {
            sequence.last() == Some(&end)
                && if end == b'~' {
                    &sequence[2..sequence.len() - 1] == code
                } else {
                    code == b"1"
                }
        })?;
        key.clone()
    };
    Some((
        Key::Modified(Box::new(key), modifier - 1),
        bytes.len() - tail.len() + 1,
    ))
}

fn modified_prefix(body: &[u8]) -> bool {
    // The longest first parameter is a decimal byte (§5.5).
    let n = body
        .iter()
        .take(4)
        .take_while(|b| b.is_ascii_digit())
        .count();
    if !(1..=3).contains(&n) {
        return false;
    }
    matches!(&body[n..], [] | [b';'] | [b';', b'1'])
        || matches!(&body[n..],
            [b';', b'2'..=b'9', rest @ ..] | [b';', b'1', b'0'..=b'6', rest @ ..]
            if matches!(rest, [] | b":" | b":2"))
}

#[derive(Default)]
pub struct Decoder {
    pending: Vec<u8>,
    scanned: usize,
    since: Option<Instant>,
    /// Whether the start of a paste was taken, and not yet its end.
    pasting: bool,
}
impl Decoder {
    pub fn push(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        // With no byte waiting, the clock starts at the next one.
        if !self.pending.is_empty() {
            self.since.get_or_insert_with(Instant::now);
        }
    }
    /// Whether bytes wait for the rest of a key, which may not come. The text
    /// of a paste does not count.
    pub fn is_waiting(&self) -> bool {
        !self.pending.is_empty() && !self.in_paste()
    }
    fn in_paste(&self) -> bool {
        self.pasting || self.pending.starts_with(START)
    }
    /// The text of a paste up to its end, or a part of it if that is long.
    fn paste(&mut self) -> Option<Key> {
        let rest = &self.pending[self.scanned..];
        let end = rest.windows(END.len()).position(|s| s == END);
        let (len, marker) = match end {
            Some(at) => (self.scanned + at, END.len()),
            None => {
                // The last bytes can be the start of the end marker.
                self.scanned = self.pending.len().saturating_sub(END.len() - 1);
                if self.scanned < MOST_PASTE {
                    return None;
                }
                // A part does not split a character.
                let starts = |&at: &usize| self.pending[at] & 0xc0 != 0x80;
                let near = (self.scanned - 3..=self.scanned).rev().find(starts);
                (near.unwrap_or(self.scanned), 0)
            }
        };
        self.pasting = end.is_none();
        self.scanned = 0;
        self.since = None;
        let text = self.pending.drain(..len + marker).take(len).collect();
        Some(Key::Paste(text))
    }
    /// Expiration disambiguates a literal Escape. Paste waits for its end marker.
    pub fn take(&mut self, expired: bool) -> Option<Key> {
        self.take_distinct_lf(expired).map(fold_enter)
    }
    pub fn take_distinct_lf(&mut self, expired: bool) -> Option<Key> {
        if !self.pasting && self.in_paste() {
            self.pending.drain(..START.len());
            self.pasting = true;
        }
        if self.pasting {
            return self.paste();
        }
        let first = *self.pending.first()?;
        let (key, len) =
            if let Some((seq, key)) = KEYS.iter().find(|(s, _)| self.pending.starts_with(s)) {
                (key.clone(), seq.len())
            } else if let Some(event) = modified(&self.pending) {
                event
            } else if !expired
                && (START.starts_with(&self.pending)
                    || self
                        .pending
                        .strip_prefix(b"\x1b[")
                        .is_some_and(modified_prefix)
                    || KEYS.iter().any(|(s, _)| s.starts_with(&self.pending)))
            {
                return None;
            } else {
                (
                    if first == 10 {
                        Key::Byte(10)
                    } else {
                        byte_key(first)
                    },
                    1,
                )
            };
        self.pending.drain(..len);
        self.since = None;
        Some(key)
    }

    pub fn read(&mut self, tty: &mut Terminal, timeout: Duration) -> io::Result<Input> {
        Ok(match self.read_distinct_lf(tty, timeout)? {
            Input::Key(k) => Input::Key(fold_enter(k)),
            other => other,
        })
    }
    pub fn read_distinct_lf(&mut self, tty: &mut Terminal, timeout: Duration) -> io::Result<Input> {
        // Local policy: allow 50 ms between Escape and the completed key.
        let start = Instant::now();
        loop {
            let escape = if self.pending.first() == Some(&27) && !self.in_paste() {
                Duration::from_millis(50)
                    .saturating_sub(self.since.get_or_insert_with(Instant::now).elapsed())
            } else {
                Duration::MAX
            };
            if let Some(key) = self.take_distinct_lf(escape.is_zero()) {
                return Ok(Input::Key(key));
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            match tty.wait(remaining.min(escape))? {
                Event::Key(b) => self.push(&[b]),
                Event::Timeout if escape <= remaining => continue,
                Event::Timeout => return Ok(Input::Timeout),
                Event::Resize => return Ok(Input::Resize),
                Event::Suspend => return Ok(Input::Suspend),
                Event::Signal(n) => return Ok(Input::Signal(n)),
                Event::Eof if self.in_paste() => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "incomplete paste",
                    ))
                }
                Event::Eof => {
                    return Ok(self.take_distinct_lf(true).map_or(Input::Eof, Input::Key))
                }
            }
        }
    }
}

#[derive(Default)]
pub struct Prompt {
    line: Vec<u8>,
    cursor: usize,
    history: Vec<Vec<u8>>,
    draft: Vec<u8>,
    index: usize,
}
impl Prompt {
    pub fn line(&self) -> &[u8] {
        &self.line
    }
    pub fn column(&self) -> usize {
        columns(&self.line[..self.cursor])
    }
    fn previous(&self) -> usize {
        self.cursor
            - bu_locale::units(&self.line[..self.cursor])
                .last()
                .map_or(0, |(_, b)| b.len())
    }
    fn next(&self) -> usize {
        self.cursor
            + bu_locale::units(&self.line[self.cursor..])
                .next()
                .map_or(0, |(_, b)| b.len())
    }
    /// Enter commits a line. The caller handles Escape, interrupts and redraw.
    pub fn edit(&mut self, key: Key) -> Option<Vec<u8>> {
        match key {
            Key::Enter => {
                let line = std::mem::take(&mut self.line);
                if !line.is_empty() && self.history.last() != Some(&line) {
                    self.history.push(line.clone());
                }
                self.index = self.history.len();
                self.cursor = 0;
                self.draft.clear();
                return Some(line);
            }
            Key::Left | Key::Byte(2) => self.cursor = self.previous(),
            Key::Right | Key::Byte(6) => self.cursor = self.next(),
            Key::Home | Key::Byte(1) => self.cursor = 0,
            Key::End | Key::Byte(5) => self.cursor = self.line.len(),
            Key::Byte(21) => {
                self.line.drain(..self.cursor);
                self.cursor = 0;
            }
            Key::Byte(11) => self.line.truncate(self.cursor),
            Key::Backspace => {
                let start = self.previous();
                self.line.drain(start..self.cursor);
                self.cursor = start;
            }
            Key::Delete | Key::Byte(4) => {
                self.line.drain(self.cursor..self.next());
            }
            Key::Up | Key::Down => {
                if key == Key::Up {
                    if self.index == 0 {
                        return None;
                    }
                    if self.index == self.history.len() {
                        self.draft.clone_from(&self.line);
                    }
                    self.index -= 1;
                } else if self.index < self.history.len() {
                    self.index += 1;
                } else {
                    return None;
                }
                self.line
                    .clone_from(self.history.get(self.index).unwrap_or(&self.draft));
                self.cursor = self.line.len();
            }
            Key::Byte(b) if !b.is_ascii_control() => {
                self.line.insert(self.cursor, b);
                self.cursor += 1;
            }
            Key::Paste(mut data) => {
                for b in &mut data {
                    if b.is_ascii_control() {
                        *b = b' ';
                    }
                }
                let n = data.len();
                self.line.splice(self.cursor..self.cursor, data);
                self.cursor += n;
            }
            _ => (),
        }
        None
    }
}
