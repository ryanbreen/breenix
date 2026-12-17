//! One normal command, including any following text input, is an undo
//! group. Dot replays the edit at the new cursor, not its old byte range.
use crate::motion::{first, next, prev, Pos};
use bu_bytes::ByteSlice;
use bu_lines::Editor;
use bu_screen::{Key, Prompt};
use std::{io, rc::Rc};

pub type Result<T> = std::result::Result<T, &'static str>;
type Text = Rc<[u8]>;
fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || !b.is_ascii()
}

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
    register: Option<u8>,
    find: Option<(u8, Vec<u8>)>,
    filter: Option<(usize, usize)>,
    map_pending: Vec<u8>,
    expansion: usize,
    replace: bool,
    quoted: bool,
    original: Option<(u64, Text)>,
    zsize: usize,
    pub redraw: bool,
    pub alert: bool,
    pub cols: usize,
    pub show_match: Option<Pos>,
    insertion: Pos,
    skip_blank: bool,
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
        self.register = None;
        self.quoted = false;
        self.filter = None;
        self.zsize = 0;
        self.op = None;
        self.prefix = None;
        self.count = 0;
        self.anchor = None;
        self.asking = None;
        self.keys.clear();
    }
    pub fn key(&mut self, key: Key, out: &mut dyn io::Write) {
        if self.asking.is_none()
            && self.prefix.is_none()
            && !self.quoted
            && (self.expansion == 0 || self.editor.flag("remap"))
        {
            if let Key::Byte(b) = key {
                self.map_pending.push(b);
                let (possible, mapped) = self.editor.mapping(self.inserting, &self.map_pending);
                if possible {
                    if let Some(bytes) = mapped {
                        self.map_pending.clear();
                        self.expand(&bytes, 1, out);
                    }
                    return;
                }
                self.map_pending.pop();
            }
        }
        for b in std::mem::take(&mut self.map_pending) {
            self.raw_key(Key::Byte(b), out);
        }
        self.raw_key(key, out);
    }
    fn expand(&mut self, bytes: &[u8], count: usize, out: &mut dyn io::Write) {
        // Local recursion and work bounds for user-defined mappings.
        if self.expansion >= 32 || bytes.len().saturating_mul(count) > MAX_COUNT {
            self.reset();
            self.message = b"Recursive or oversized mapping".to_vec();
            return;
        }
        self.expansion += 1;
        for _ in 0..count {
            for &b in bytes {
                let key = match b {
                    27 => Key::Escape,
                    10 | 13 => Key::Enter,
                    _ => Key::Byte(b),
                };
                self.key(key, out);
                if self.editor.done() || !self.message.is_empty() {
                    self.expansion -= 1;
                    return;
                }
            }
        }
        self.expansion -= 1;
    }
    fn raw_key(&mut self, key: Key, out: &mut dyn io::Write) {
        let id = self.editor.buffer.line_id(self.pos.row);
        if self.original.as_ref().map(|(saved, _)| *saved) != id {
            // The first typed byte creates line one in an empty buffer.
            let before = if self.inserting && self.original.is_none() {
                &b""[..]
            } else {
                self.line(self.pos.row)
            };
            self.original = id.map(|id| (id, before.into()));
        }
        self.message.clear();
        if self.keys.is_empty() {
            self.editor.buffer.focus(self.pos.row)
        }
        self.keys.push(key.clone());
        let result = self.dispatch(key, out);
        if let Err(e) = result {
            self.alert = self.editor.flag("errorbells");
            self.message = if self.editor.flag("terse") {
                b"?".to_vec()
            } else if e == "File is read-only" {
                // view/suite readonly, Vim E45.
                b"E45: 'readonly' option is set (add ! to override)".to_vec()
            } else {
                e.as_bytes().to_vec()
            };
            self.inserting = false;
            self.reset();
        }
        self.pos = self.clamp(self.pos, self.inserting);
        if self.prefix.is_none()
            && self.op.is_none()
            && self.count == 0
            && !matches!(self.keys.as_slice(), [Key::Byte(b'"'), Key::Byte(_)])
        {
            self.register = None;
        }
        if !self.inserting
            && self.asking.is_none()
            && self.op.is_none()
            && self.prefix.is_none()
            && self.register.is_none()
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
            if self.quoted {
                self.quoted = false;
                return self.insert(&[match key {
                    Key::Byte(b) => b,
                    Key::Escape => 27,
                    Key::Enter => 13,
                    Key::Backspace => 8,
                    _ => return Err("Expected character"),
                }]);
            }
            if matches!(key, Key::Escape | Key::Byte(3)) {
                self.abbreviate()?;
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
                if kind == b'!' {
                    let (lo, hi) = self.filter.take().ok_or("Missing filter range")?;
                    self.editor.filter(lo, hi, &line, out)?;
                    self.sync();
                } else if kind == b':' {
                    self.ex(&line, out)?
                } else {
                    self.backward = kind == b'?';
                    let (op, n) = self.take_count()?;
                    let p = self.search(&line, self.backward, n.max(1))?;
                    self.context();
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
            Key::Function(_) | Key::Modified(..) => return Ok(()),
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
                (b'g', b'g') | (b'[', b'[') | (b']', b']') => (),
                (b'"', r) if r.is_ascii_alphanumeric() || r == b'"' => {
                    self.register = Some(r);
                    return Ok(());
                }
                (b'm', r) if r.is_ascii_lowercase() => {
                    return self.editor.buffer.mark(r, self.pos.row, self.pos.col)
                }
                (b'\'' | 96, r) => {
                    let (op, _) = self.take_count()?;
                    let (row, col) = self.editor.buffer.marked(if r == 96 { b'\'' } else { r })?;
                    self.context();
                    let whole = prefix == b'\'';
                    let p = self.clamp(
                        Pos::new(row, if whole { first(self.line(row)) } else { col }),
                        false,
                    );
                    return self.apply(op, p, whole, false);
                }
                (b'f' | b'F' | b't' | b'T', target) => {
                    let (op, n) = self.take_count()?;
                    self.find = Some((prefix, vec![target]));
                    let (p, whole, inc) = self.find_char(prefix, &[target], n)?;
                    return self.apply(op, p, whole, inc);
                }
                (b'z', b'0'..=b'9') => {
                    self.zsize = self
                        .zsize
                        .saturating_mul(10)
                        .saturating_add(usize::from(k - b'0'));
                    self.prefix = Some(prefix);
                    return Ok(());
                }
                (b'z', c) => {
                    let (_, count) = self.take_count()?;
                    if self.zsize != 0 {
                        let size = std::mem::take(&mut self.zsize);
                        self.ex(format!("set window={size}").as_bytes(), out)?;
                        self.height = size.min(self.height.max(1));
                    }
                    return self.reposition(if key == Key::Enter { 13 } else { c }, count);
                }
                (b'@', reg) => {
                    let (_, count) = self.take_count()?;
                    let bytes = self.editor.macro_bytes(reg)?;
                    self.keys.clear();
                    self.expand(&bytes, count.max(1), out);
                    return Ok(());
                }
                (b'r', c) => {
                    let (_, count) = self.take_count()?;
                    let mut end = self.pos;
                    let line = self.line(end.row);
                    for _ in 0..count.max(1) {
                        if end.col >= line.len() {
                            return Err("End of line");
                        }
                        end.col = next(line, end.col);
                    }
                    self.erase(self.pos, end)?;
                    if key == Key::Enter {
                        self.insert(b"\n")?;
                    } else {
                        self.insert(&vec![c; count.max(1)])?;
                    }
                    self.pos.col = prev(self.line(self.pos.row), self.pos.col);
                    return Ok(());
                }
                (b'Z', b'Z') => return self.ex(b"x", out),
                (b'Z', b'Q') => return self.ex(b"q!", out),
                _ => return Err("Unknown command"),
            }
        } else if matches!(
            k,
            b'g' | b'Z'
                | b'm'
                | b'"'
                | b'\''
                | 96
                | b'['
                | b']'
                | b'f'
                | b'F'
                | b't'
                | b'T'
                | b'z'
                | b'@'
                | b'r'
        ) {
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
        if matches!(k, b';' | b',') {
            let (mut kind, target) = self.find.clone().ok_or("No previous find")?;
            if k == b',' {
                kind ^= 0x20;
            } // ASCII case bit swaps the search direction
            let (p, whole, inc) = self.find_char(kind, &target, n)?;
            return self.apply(op, p, whole, inc);
        }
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
                        let (saved, _) = self
                            .editor
                            .buffer
                            .register(self.register.unwrap_or(b'"'))
                            .ok_or("Nothing to put")?;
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
                b'd' | b'y' | b'c' | b'!' | b'<' | b'>' => {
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
                b'&' => return self.ex(b"&", out),
                b'R' => {
                    self.begin(n, false);
                    self.replace = true;
                    return Ok(());
                }
                b'J' => {
                    let row = self.pos.row;
                    let col = self.line(row).len();
                    let hi = (row + n.max(2) - 1).min(self.end());
                    if hi == row {
                        return Err("No more lines");
                    }
                    self.ex(format!("{row},{hi}join").as_bytes(), out)?;
                    self.pos = Pos::new(row, col);
                    return Ok(());
                }
                b'U' => {
                    let (_, text) = self.original.clone().ok_or("No previous line")?;
                    if self.line(self.pos.row) != text.as_ref() {
                        self.editor.buffer.edit(self.pos.row - 1, 1, vec![text])?;
                    }
                    self.sync();
                    return Ok(());
                }
                b'~' => {
                    let p = self.pos;
                    let line = self.line(p.row);
                    let mut col = p.col;
                    for _ in 0..n {
                        col = next(line, col);
                        if col == line.len() {
                            break;
                        }
                    }
                    let mut bytes = line.to_vec();
                    for b in &mut bytes[p.col..col] {
                        if b.is_ascii_alphabetic() {
                            *b ^= 0x20;
                        }
                    }
                    self.editor.buffer.edit(p.row - 1, 1, vec![bytes.into()])?;
                    self.pos.col = col;
                    return Ok(());
                }
                7 => {
                    self.message = self.editor.current_name().to_vec();
                    self.message.extend_from_slice(
                        format!(" line {} of {}", self.pos.row, self.end()).as_bytes(),
                    );
                    return Ok(());
                }
                12 => {
                    self.redraw = true;
                    return Ok(());
                }
                30 => return self.ex(b"e #", out),
                29 => {
                    let line = self.line(self.pos.row);
                    let mut start = self.pos.col;
                    let mut end = start;
                    while start > 0 && word(line[start - 1]) {
                        start -= 1;
                    }
                    while end < line.len() && word(line[end]) {
                        end += 1;
                    }
                    let tag = line[start..end].to_vec();
                    self.editor.tag(&tag, false)?;
                    self.sync();
                    return Ok(());
                }
                _ => (),
            }
        }
        let (p, whole, inclusive) = self.motion(k, count, op)?;
        if matches!(
            k,
            b'G' | b'g' | b'[' | b']' | b'{' | b'}' | b'(' | b')' | b'%' | b'n' | b'N'
        ) {
            self.context();
        }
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
        let name = self.editor.current_name().to_vec();
        let result = self.editor.command(line, &mut io::empty(), out);
        if name != self.editor.current_name() || line.starts_with(b"e") {
            self.original = None;
            self.top = 1;
            self.sync();
        } else if old != self.editor.buffer.current() {
            self.sync()
        }
        self.editor.take_visual();
        result
    }
    fn begin(&mut self, copies: usize, open: bool) {
        self.anchor = None;
        self.insertion = self.pos;
        self.skip_blank = false;
        self.replace = false;
        self.inserting = true;
        self.start = self.keys.len();
        self.copies = copies;
        self.open = open;
    }
    fn open_line(&mut self, below: bool) -> Result<()> {
        let at = (self.pos.row - usize::from(!below)).min(self.editor.buffer.len());
        let indent = self.indent();
        self.pos = Pos::new(at + 1, indent.len());
        self.editor.buffer.edit(at, 0, vec![indent.into()])?;
        Ok(())
    }
    fn context(&mut self) {
        let _ = self.editor.buffer.mark(b'\'', self.pos.row, self.pos.col);
    }
    fn indent(&self) -> Vec<u8> {
        if !self.editor.flag("autoindent") {
            return vec![];
        }
        self.line(self.pos.row)
            .iter()
            .copied()
            .take_while(|b| matches!(b, b' ' | b'\t'))
            .collect()
    }
    fn abbreviate(&mut self) -> Result<()> {
        let p = self.pos;
        let line = self.line(p.row);
        let mut start = p.col;
        while start > 0 && word(line[start - 1]) {
            start -= 1;
        }
        if let Some(value) = self.editor.abbreviation(&line[start..p.col]) {
            self.erase(Pos::new(p.row, start), p)?;
            self.insert(&value)?;
        }
        Ok(())
    }
    fn input_start(&self) -> usize {
        if self.pos.row == self.insertion.row {
            self.insertion.col.min(self.pos.col)
        } else {
            0
        }
    }
    fn wrap_input(&mut self) -> Result<()> {
        let wm = self.editor.num("wrapmargin");
        if wm == 0 || self.cols == 0 {
            return Ok(());
        }
        let p = self.pos;
        let line = self.line(p.row);
        if self.columns().column(line, p.col) <= self.cols.saturating_sub(wm) {
            return Ok(());
        }
        let start = self.input_start();
        let Some(last) = line[start..p.col]
            .iter()
            .rposition(|b| matches!(b, b' ' | b'\t'))
        else {
            return Ok(());
        };
        let mut split = start + last;
        while split > start && matches!(line[split - 1], b' ' | b'\t') {
            split -= 1;
        }
        let word = &line[start + last + 1..p.col];
        let data = [b"\n", self.indent().as_slice(), word].concat();
        self.skip_blank = word.is_empty();
        self.erase(Pos::new(p.row, split), p)?;
        self.insert(&data)
    }
    fn type_key(&mut self, key: Key) -> Result<()> {
        if std::mem::take(&mut self.skip_blank) && key == Key::Byte(b' ') {
            return Ok(());
        }
        let p = self.pos;
        let line = self.line(p.row);
        match key {
            Key::Byte(22) => self.quoted = true,
            Key::Byte(21) if p.col > self.input_start() => {
                self.erase(Pos::new(p.row, self.input_start()), p)?
            }
            Key::Byte(21) => (),
            Key::Byte(23) if p.col <= self.input_start() => (),
            Key::Byte(23) => {
                let mut col = p.col;
                while col > self.input_start() && line[col - 1].is_ascii_whitespace() {
                    col -= 1;
                }
                while col > self.input_start() && !line[col - 1].is_ascii_whitespace() {
                    col -= 1;
                }
                self.erase(Pos::new(p.row, col), p)?;
            }
            Key::Byte(b @ (4 | 20)) => {
                let old = line.len() - line.trim_ascii_start().len();
                let indent = self.editor.indentation(line, b == 20);
                let new = indent.len();
                let text = [indent.as_slice(), &line[old..]].concat();
                self.editor.buffer.edit(p.row - 1, 1, vec![text.into()])?;
                self.pos.col = p.col.saturating_sub(old) + new;
            }
            Key::Byte(b) => {
                if !word(b) {
                    self.abbreviate()?;
                }
                let p = self.pos;
                if self.replace && p.col < self.line(p.row).len() {
                    self.erase(p, Pos::new(p.row, next(self.line(p.row), p.col)))?;
                }
                if !self.editor.flag("beautify") || !b.is_ascii_control() || b == b'\t' {
                    self.insert(&[b])?;
                    self.wrap_input()?;
                    if matches!(b, b')' | b'}') && self.editor.flag("showmatch") {
                        let after = self.pos;
                        self.pos.col = prev(self.line(after.row), after.col);
                        self.show_match = self.motion(b'%', 0, None).ok().map(|m| m.0);
                        self.pos = after;
                    }
                }
            }
            Key::Enter => {
                self.abbreviate()?;
                self.insert(&[b"\n", self.indent().as_slice()].concat())?;
            }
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
        if action == b'!' {
            self.filter = Some((a.row, b.row));
            self.asking = Some(b'!');
            return Ok(());
        }
        if matches!(action, b'<' | b'>') {
            self.editor.shift(a.row, b.row, action == b'>')?;
            self.pos = Pos::new(a.row, first(self.line(a.row)));
            return Ok(());
        }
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
        self.editor
            .buffer
            .store(self.register.unwrap_or(b'"'), text, !whole, action != b'y');
        self.anchor = None;
        self.pos = a;
        let count = b.row - a.row + 1;
        if self.expansion == 0
            && count
                >= self
                    .editor
                    .num("report")
                    .saturating_add(usize::from(action == b'y'))
        {
            self.message = format!(
                "{count} lines {}",
                if action == b'y' { "yanked" } else { "changed" }
            )
            .into_bytes();
        }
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
        let (data, chars) = self
            .editor
            .buffer
            .register(self.register.unwrap_or(b'"'))
            .ok_or("Nothing to put")?;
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
