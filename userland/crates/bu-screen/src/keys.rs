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
    /// XTerm modifier bits (Shift 1, Alt 2, Control 4).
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

// XTerm Control Sequences, PC-style function keys. Modified keys insert
// ";modifier" before the final byte, with parameter 1 for CSI letters.
// bcapture --linux infocmp -1 -x xterm-256color also gives kcbt (Shift-Tab).
fn modified(bytes: &[u8]) -> Option<(Key, usize)> {
    let body = bytes.strip_prefix(b"\x1b[")?;
    if body.starts_with(b"Z") {
        return Some((Key::Modified(Box::new(Key::Byte(b'\t')), 1), 3));
    }
    let split = body.iter().take(3).position(|&b| b == b';')?;
    let [modifier @ b'2'..=b'8', end, ..] = body[split + 1..] else {
        return None;
    };
    let code = &body[..split];
    let (_, key) = KEYS.iter().find(|(sequence, _)| {
        sequence.last() == Some(&end)
            && if end == b'~' {
                &sequence[2..sequence.len() - 1] == code
            } else {
                code == b"1"
            }
    })?;
    Some((
        Key::Modified(Box::new(key.clone()), modifier - b'1'),
        split + 5,
    ))
}

#[derive(Default)]
pub struct Decoder {
    pending: Vec<u8>,
    scanned: usize,
    since: Option<Instant>,
}
impl Decoder {
    pub fn push(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        self.since.get_or_insert_with(Instant::now);
    }
    /// Expiration disambiguates a literal Escape. Paste waits for its end marker.
    pub fn take(&mut self, expired: bool) -> Option<Key> {
        let first = *self.pending.first()?;
        let (key, len) = if self.pending.starts_with(START) {
            let start = self.scanned.max(START.len());
            let pos = self.pending[start..]
                .windows(END.len())
                .position(|s| s == END);
            self.scanned = self.pending.len().saturating_sub(END.len() - 1);
            let end = start + pos?;
            (
                Key::Paste(self.pending[START.len()..end].to_vec()),
                end + END.len(),
            )
        } else if let Some((seq, key)) = KEYS.iter().find(|(s, _)| self.pending.starts_with(s)) {
            (key.clone(), seq.len())
        } else if let Some(event) = modified(&self.pending) {
            event
        } else if !expired
            && (START.starts_with(&self.pending)
                || self.pending.strip_prefix(b"\x1b[").is_some_and(|body| {
                    let code = match body {
                        [code @ .., b';'] | [code @ .., b';', b'2'..=b'8'] => code,
                        _ => return false,
                    };
                    KEYS.iter()
                        .any(|(s, _)| s.ends_with(b"~") && &s[2..s.len() - 1] == code)
                })
                || KEYS.iter().any(|(s, _)| s.starts_with(&self.pending)))
        {
            return None;
        } else {
            (
                match first {
                    27 => Key::Escape,
                    8 | 127 => Key::Backspace,
                    b'\n' | b'\r' => Key::Enter,
                    b => Key::Byte(b),
                },
                1,
            )
        };
        self.pending.drain(..len);
        self.scanned = 0;
        self.since = None;
        Some(key)
    }

    pub fn read(&mut self, tty: &mut Terminal, timeout: Duration) -> io::Result<Input> {
        // Local policy: allow 50 ms between Escape and the completed key.
        let start = Instant::now();
        loop {
            let escape = if self.pending.first() == Some(&27) && !self.pending.starts_with(START) {
                Duration::from_millis(50)
                    .saturating_sub(self.since.get_or_insert_with(Instant::now).elapsed())
            } else {
                Duration::MAX
            };
            if let Some(key) = self.take(escape.is_zero()) {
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
                Event::Eof if self.pending.starts_with(START) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "incomplete paste",
                    ))
                }
                Event::Eof => return Ok(self.take(true).map_or(Input::Eof, Input::Key)),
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
