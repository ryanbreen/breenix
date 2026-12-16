//! One normal command, including any following text input, is an undo
//! group. Dot replays the edit at the new cursor, not its old byte range.
use crate::motion::{first, next, prev, Pos};
use bu_bytes::ByteSlice;
use bu_lines::Editor;
use bu_screen::{Key, Prompt};
use std::{io, rc::Rc};

pub type Result<T> = std::result::Result<T, &'static str>;
type Text = Rc<[u8]>;

// Local resource limit for expansion of a counted command. Reject an
// excessive count before starting an edit, including multiplied counts.
const MAX_COUNT: usize = 100_000;
const TOO_LARGE: &str = "Count too large";

#[derive(Default)]
pub struct Visual {
    pub editor: Editor,
    pub pos: Pos,
    pub top: usize,
    pub height: usize,
    pub goal: Option<usize>,
    pub backward: bool,
    pub line_mode: bool,
    pub message: Vec<u8>,
    pub prompt: Prompt,
    pub asking: Option<u8>,
    pub anchor: Option<(Pos, bool)>,
    pub inserting: bool,
    count: usize,
    op: Option<(u8, usize)>,
    prefix: Option<u8>,
    keys: Vec<Key>,
    last: Vec<Key>,
    copies: usize,
    start: usize,
    open: bool,
}

impl Visual {
    pub fn new(editor: Editor) -> Self {
        let mut v = Self {
            editor,
            top: 1,
            ..Default::default()
        };
        v.sync();
        v
    }
    pub fn sync(&mut self) {
        let row = self.editor.buffer.current().max(1);
        self.pos = Pos::new(row, first(self.line(row)));
        self.goal = None;
    }
    fn reset(&mut self) {
        self.op = None;
        self.prefix = None;
        self.count = 0;
        self.anchor = None;
        self.asking = None;
        self.keys.clear();
    }
    pub fn key(&mut self, key: Key, out: &mut dyn io::Write) {
        self.message.clear();
        if self.keys.is_empty() {
            self.editor.buffer.focus(self.pos.row)
        }
        self.keys.push(key.clone());
        let result = self.dispatch(key, out);
        if let Err(e) = result {
            self.message = if e == "File is read-only" {
                // view/suite readonly, Vim E45.
                b"E45: 'readonly' option is set (add ! to override)".to_vec()
            } else {
                e.as_bytes().to_vec()
            };
            self.inserting = false;
            self.reset();
        }
        self.pos = self.clamp(self.pos, self.inserting);
        if !self.inserting
            && self.asking.is_none()
            && self.op.is_none()
            && self.prefix.is_none()
            && self.count == 0
        {
            if self.editor.buffer.finish() && !self.keys.is_empty() {
                self.last = std::mem::take(&mut self.keys);
            }
            self.keys.clear();
            self.editor.buffer.focus(self.pos.row);
        }
    }
    fn dispatch(&mut self, key: Key, out: &mut dyn io::Write) -> Result<()> {
        // Control bytes from ASCII and POSIX vi command descriptions.
        if self.inserting {
            if matches!(key, Key::Escape | Key::Byte(3)) {
                if self.copies > 1 {
                    let keys = self.keys[self.start..self.keys.len() - 1].to_vec();
                    for _ in 1..self.copies {
                        if self.open {
                            self.open_line(true)?
                        }
                        for k in &keys {
                            self.type_key(k.clone())?
                        }
                    }
                }
                self.inserting = false;
                self.pos.col = prev(self.line(self.pos.row), self.pos.col);
                return Ok(());
            }
            return self.type_key(key);
        }
        if matches!(key, Key::Escape | Key::Byte(3)) {
            self.prompt = Prompt::default();
            self.reset();
            return Ok(());
        }
        if let Some(kind) = self.asking {
            if let Some(line) = self.prompt.edit(key) {
                self.asking = None;
                if kind == b':' {
                    self.ex(&line, out)?
                } else {
                    self.backward = kind == b'?';
                    let (op, n) = self.take_count()?;
                    let p = self.search(&line, self.backward, n.max(1))?;
                    self.apply(op, p, false, false)?;
                }
            }
            return Ok(());
        }
        let k = match key {
            Key::Byte(b) => b,
            Key::Left | Key::Backspace => b'h',
            Key::Right => b'l',
            Key::Up => b'k',
            Key::Down => b'j',
            Key::Enter => b'+',
            Key::Home => b'0',
            Key::End => b'$',
            Key::Delete => b'x',
            Key::Insert => b'i',
            Key::PageUp => 2,
            Key::PageDown => 6,
            Key::Paste(data) => {
                self.reset();
                self.keys.push(Key::Paste(data.clone()));
                self.pos.col = next(self.line(self.pos.row), self.pos.col);
                self.insert(&data)?;
                self.pos.col = prev(self.line(self.pos.row), self.pos.col);
                return Ok(());
            }
            Key::Escape => unreachable!(),
        };
        if self.prefix.is_none() && k.is_ascii_digit() && (k != b'0' || self.count != 0) {
            self.count = self.count * 10 + usize::from(k - b'0');
            if self.count > MAX_COUNT {
                return Err(TOO_LARGE);
            }
            return Ok(());
        }
        if let Some(prefix) = self.prefix.take() {
            match (prefix, k) {
                (b'g', b'g') => (),
                (b'Z', b'Z') => return self.ex(b"x", out),
                (b'Z', b'Q') => return self.ex(b"q!", out),
                _ => return Err("Unknown command"),
            }
        } else if matches!(k, b'g' | b'Z') {
            self.prefix = Some(k);
            return Ok(());
        }
        if !matches!(k, b'j' | b'k') {
            self.goal = None
        }
        if matches!(k, b'/' | b'?') || (k == b':' && self.op.is_none()) {
            if k == b':' {
                self.count = 0;
                self.anchor = None
            }
            self.asking = Some(k);
            return Ok(());
        }
        let (op, count) = self.take_count()?;
        let n = count.max(1);
        if op == Some(k) {
            return self.apply(
                op,
                Pos::new((self.pos.row + n - 1).min(self.end()), 0),
                true,
                false,
            );
        }
        if op.is_none() {
            match k {
                b'v' | b'V' => {
                    let whole = k == b'V';
                    self.anchor = match self.anchor {
                        Some((_, old)) if old == whole => None,
                        Some((start, _)) => Some((start, whole)),
                        None => Some((self.pos, whole)),
                    };
                    return Ok(());
                }
                b'd' | b'y' | b'c' | b'x' | b'p' | b'P' if self.anchor.is_some() => {
                    let (base, whole) = self.anchor.take().unwrap();
                    let end = self.pos;
                    self.pos = base;
                    let action = if k == b'x' { b'd' } else { k };
                    // Save the size, independent of the original selection direction.
                    self.keys.clear();
                    let (a, b) = (base.min(end), base.max(end));
                    let putting = matches!(action, b'p' | b'P');
                    if whole && putting {
                        self.keys.push(Key::Byte(b'V'));
                        if b.row > a.row {
                            self.record(b.row - a.row, b'j')
                        }
                        self.keys.push(Key::Byte(action));
                    } else if whole {
                        self.record(b.row - a.row + 1, action);
                        self.keys.push(Key::Byte(action))
                    } else {
                        self.keys.push(Key::Byte(b'v'));
                        if b.row != a.row {
                            self.record(b.row - a.row, b'j');
                            self.keys.push(Key::Byte(b'0'))
                        }
                        let start = if a.row == b.row { a.col } else { 0 };
                        let size = self.line(b.row)[start..b.col].units().count();
                        if size > 0 {
                            self.record(size, b'l')
                        }
                        self.keys.push(Key::Byte(action))
                    }
                    if putting {
                        let (saved, _) = self.editor.buffer.selection().ok_or("Nothing to put")?;
                        let saved = saved.to_vec();
                        self.apply(Some(b'd'), end, whole, true)?;
                        if whole {
                            self.editor.buffer.edit(a.row - 1, 0, saved)?;
                            self.pos = Pos::new(a.row, first(self.line(a.row)));
                        } else {
                            self.insert(&saved.join(&b'\n'))?;
                            self.pos.col = prev(self.line(self.pos.row), self.pos.col);
                        }
                        return Ok(());
                    }
                    return self.apply(Some(action), end, whole, true);
                }
                b'd' | b'y' | b'c' => {
                    self.op = Some((k, count));
                    return Ok(());
                }
                b'D' | b'C' | b'Y' | b'S' => {
                    let line = matches!(k, b'Y' | b'S');
                    let row = (self.pos.row + n - 1).min(self.end());
                    let action = match k {
                        b'Y' => b'y',
                        b'D' => b'd',
                        _ => b'c',
                    };
                    return self.apply(
                        Some(action),
                        Pos::new(row, self.line(row).len()),
                        line,
                        false,
                    );
                }
                b'x' | b'X' | b's' => {
                    let (p, _, _) = self.motion(if k == b'X' { b'h' } else { b'l' }, n, None)?;
                    return self.apply(Some(if k == b's' { b'c' } else { b'd' }), p, false, false);
                }
                b'o' if self.anchor.is_some() => {
                    let (anchor, _) = self.anchor.as_mut().unwrap();
                    std::mem::swap(anchor, &mut self.pos);
                    return Ok(());
                }
                b'i' | b'a' | b'A' | b'I' | b'o' | b'O' => {
                    let line = self.line(self.pos.row);
                    match k {
                        b'o' | b'O' => self.open_line(k == b'o')?,
                        b'a' => self.pos.col = next(line, self.pos.col),
                        b'A' => self.pos.col = line.len(),
                        b'I' => self.pos.col = first(line),
                        _ => (),
                    }
                    self.begin(n, matches!(k, b'o' | b'O'));
                    return Ok(());
                }
                b'p' | b'P' => return self.put(k == b'p', n),
                b'u' | 18 => {
                    self.anchor = None;
                    for _ in 0..n {
                        let result = if k == b'u' {
                            self.editor.buffer.undo()
                        } else {
                            self.editor.buffer.redo()
                        };
                        self.sync();
                        result?;
                    }
                    return Ok(());
                }
                b'.' => return self.repeat(count, out),
                b'Q' => {
                    self.line_mode = true;
                    return Ok(());
                }
                b'!' => return Err("! filters are unavailable"),
                _ => (),
            }
        }
        let (p, whole, inclusive) = self.motion(k, count, op)?;
        self.apply(op, p, whole, inclusive)
    }
    fn record(&mut self, n: usize, key: u8) {
        if n > 1 {
            self.keys.extend(n.to_string().bytes().map(Key::Byte))
        }
        self.keys.push(Key::Byte(key))
    }
    fn take_count(&mut self) -> Result<(Option<u8>, usize)> {
        let mut count = std::mem::take(&mut self.count);
        let op = self.op.take();
        if let Some((_, before)) = op {
            if before != 0 {
                count = count.max(1).checked_mul(before).ok_or(TOO_LARGE)?
            }
        }
        if count > MAX_COUNT {
            return Err(TOO_LARGE);
        }
        Ok((op.map(|p| p.0), count))
    }
    fn repeat(&mut self, n: usize, out: &mut dyn io::Write) -> Result<()> {
        if self.last.is_empty() {
            return Err("No previous change");
        }
        let mut keys = self.last.clone();
        self.reset();
        if n > 0 {
            let digits = keys
                .iter()
                .take_while(|k| matches!(k, Key::Byte(b'0'..=b'9')))
                .count();
            // POSIX vi Repeat replaces both counts. Keep the 0 motion.
            if matches!(keys.get(digits), Some(Key::Byte(b'd' | b'c' | b'y'))) {
                let start = digits + 1;
                if matches!(keys.get(start), Some(Key::Byte(b'1'..=b'9'))) {
                    let len = keys[start..]
                        .iter()
                        .take_while(|k| matches!(k, Key::Byte(b'0'..=b'9')))
                        .count();
                    keys.drain(start..start + len);
                }
            }
            keys.splice(..digits, n.to_string().bytes().map(Key::Byte));
        }
        for k in keys {
            self.key(k, out);
            if !self.message.is_empty() {
                break;
            }
        }
        Ok(())
    }
    fn ex(&mut self, line: &[u8], out: &mut dyn io::Write) -> Result<()> {
        self.editor.buffer.focus(self.pos.row);
        // In screen mode these commands traverse the same history as
        // u and Ctrl-R. Scripted ex retains its compatibility toggle.
        match line.trim_ascii() {
            b"u" | b"un" | b"undo" => {
                self.editor.buffer.undo()?;
                self.sync();
                return Ok(());
            }
            b"red" | b"redo" => {
                self.editor.buffer.redo()?;
                self.sync();
                return Ok(());
            }
            _ => (),
        }
        let old = self.editor.buffer.current();
        let result = self.editor.command(line, &mut io::empty(), out);
        if old != self.editor.buffer.current() || line.starts_with(b"e") {
            self.sync()
        }
        self.editor.take_visual();
        result
    }
    fn begin(&mut self, copies: usize, open: bool) {
        self.anchor = None;
        self.inserting = true;
        self.start = self.keys.len();
        self.copies = copies;
        self.open = open;
    }
    fn open_line(&mut self, below: bool) -> Result<()> {
        let at = (self.pos.row - usize::from(!below)).min(self.editor.buffer.len());
        self.editor.buffer.edit(at, 0, vec![Rc::from(&b""[..])])?;
        self.pos = Pos::new(at + 1, 0);
        Ok(())
    }
    fn type_key(&mut self, key: Key) -> Result<()> {
        let p = self.pos;
        let line = self.line(p.row);
        match key {
            Key::Byte(b) => self.insert(&[b])?,
            Key::Enter => self.insert(b"\n")?,
            Key::Paste(data) => self.insert(&data)?,
            Key::Backspace if p.col > 0 => self.erase(Pos::new(p.row, prev(line, p.col)), p)?,
            Key::Backspace if p.row > 1 => {
                self.erase(Pos::new(p.row - 1, self.line(p.row - 1).len()), p)?
            }
            Key::Delete if p.col < line.len() => {
                self.erase(p, Pos::new(p.row, next(line, p.col)))?
            }
            Key::Delete if p.row < self.end() => self.erase(p, Pos::new(p.row + 1, 0))?,
            Key::Left => self.pos.col = prev(line, p.col),
            Key::Right => self.pos.col = next(line, p.col),
            Key::Home => self.pos.col = 0,
            Key::End => self.pos.col = line.len(),
            Key::Up => self.pos.row = p.row.saturating_sub(1).max(1),
            Key::Down => self.pos.row = (p.row + 1).min(self.end()),
            _ => (),
        }
        self.pos = self.clamp(self.pos, true);
        Ok(())
    }
    fn insert(&mut self, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let Pos { row, col } = self.pos;
        let line = self.line(row);
        let mut bytes = line[..col].to_vec();
        bytes.extend_from_slice(data);
        let end = bytes.rsplit(|&b| b == b'\n').next().unwrap().len();
        bytes.extend_from_slice(&line[col..]);
        let lines: Vec<Text> = bytes.split(|&b| b == b'\n').map(Rc::from).collect();
        self.pos = Pos::new(row + lines.len() - 1, end);
        self.editor
            .buffer
            .edit(row - 1, usize::from(!self.editor.buffer.is_empty()), lines)
    }
    fn erase(&mut self, a: Pos, b: Pos) -> Result<()> {
        let line = [&self.line(a.row)[..a.col], &self.line(b.row)[b.col..]].concat();
        self.editor
            .buffer
            .edit(a.row - 1, b.row - a.row + 1, vec![line.into()])?;
        self.pos = a;
        Ok(())
    }
    fn apply(&mut self, op: Option<u8>, dest: Pos, whole: bool, inclusive: bool) -> Result<()> {
        let Some(action) = op else {
            self.pos = dest;
            return Ok(());
        };
        if self.editor.buffer.is_empty() {
            return Err("Empty buffer");
        }
        let a = self.pos.min(dest);
        let mut b = self.pos.max(dest);
        if !whole && inclusive {
            b.col = next(self.line(b.row), b.col)
        }
        if !whole && a == b {
            return Err("Empty motion");
        }
        let mut text = Vec::new();
        for r in a.row..=b.row {
            let line = self.line(r);
            let lo = if !whole && r == a.row { a.col } else { 0 };
            let hi = if !whole && r == b.row {
                b.col
            } else {
                line.len()
            };
            text.push(Text::from(&line[lo..hi]));
        }
        self.editor.buffer.copy_selection(text, !whole);
        self.anchor = None;
        self.pos = a;
        if action == b'y' {
            return Ok(());
        }
        if whole {
            let lines = if action == b'c' {
                vec![Rc::from(&b""[..])]
            } else {
                vec![]
            };
            self.editor
                .buffer
                .edit(a.row - 1, b.row - a.row + 1, lines)?;
            self.sync();
        } else {
            self.erase(a, b)?
        }
        if action == b'c' {
            self.begin(1, false)
        }
        Ok(())
    }
    fn put(&mut self, after: bool, n: usize) -> Result<()> {
        let (data, chars) = self.editor.buffer.selection().ok_or("Nothing to put")?;
        if chars {
            let bytes = data.join(&b'\n');
            if after {
                self.pos.col = next(self.line(self.pos.row), self.pos.col)
            }
            let start = self.pos;
            self.insert(&bytes.repeat(n))?;
            if self.pos.row != start.row {
                self.pos = start
            } else {
                self.pos.col = prev(self.line(self.pos.row), self.pos.col)
            }
        } else {
            let at = (self.pos.row - usize::from(!after)).min(self.editor.buffer.len());
            let lines = (0..n).flat_map(|_| data.iter().cloned()).collect();
            self.editor.buffer.edit(at, 0, lines)?;
            self.pos = Pos::new(at + 1, first(self.line(at + 1)));
        }
        self.anchor = None;
        Ok(())
    }
}
