//! POSIX.1-2024 vi, Command Descriptions. Rows use ex addresses.
//! Columns are byte offsets at scalar or malformed-byte boundaries.
use crate::edit::{Result, Visual};
use bu_bytes::{ByteSlice, Unit};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub row: usize,
    pub col: usize,
}
impl Pos {
    pub fn new(row: usize, col: usize) -> Self {
        Self { row, col }
    }
}

pub fn next(line: &[u8], i: usize) -> usize {
    i + line[i..].units().next().map_or(0, Unit::width)
}
pub fn prev(line: &[u8], i: usize) -> usize {
    i - line[..i].units().next_back().map_or(0, Unit::width)
}
pub fn first(line: &[u8]) -> usize {
    line.iter()
        .position(|b| !matches!(b, b' ' | b'\t'))
        .unwrap_or_else(|| prev(line, line.len()))
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Blank,
    Word,
    Punctuation,
    Empty,
}
impl Visual {
    pub fn line(&self, row: usize) -> &[u8] {
        self.editor.buffer.line(row).unwrap_or_default()
    }
    pub fn end(&self) -> usize {
        self.editor.buffer.len().max(1)
    }
    pub fn clamp(&self, p: Pos, insert: bool) -> Pos {
        let row = p.row.clamp(1, self.end());
        let line = self.line(row);
        let mut col = p.col.min(if insert {
            line.len()
        } else {
            prev(line, line.len())
        });
        while !line.is_boundary(col) {
            col -= 1
        }
        Pos::new(row, col)
    }
    fn kind(&self, p: Pos, big: bool) -> Kind {
        match self.line(p.row)[p.col..].units().next() {
            None => Kind::Empty,
            Some(Unit::Scalar(c)) if c.is_whitespace() => Kind::Blank,
            Some(Unit::Scalar(c)) if c.is_alphanumeric() || c == '_' => Kind::Word,
            _ if big => Kind::Word,
            _ => Kind::Punctuation,
        }
    }
    fn step(&self, p: Pos, back: bool) -> Option<Pos> {
        if back {
            if p.col > 0 {
                return Some(Pos::new(p.row, prev(self.line(p.row), p.col)));
            }
            if p.row > 1 {
                return Some(self.clamp(Pos::new(p.row - 1, usize::MAX), false));
            }
        } else {
            let line = self.line(p.row);
            let col = next(line, p.col);
            if col < line.len() {
                return Some(Pos::new(p.row, col));
            }
            if p.row < self.end() {
                return Some(Pos::new(p.row + 1, 0));
            }
        }
        None
    }
    fn word(&self, mut p: Pos, key: u8, op: Option<u8>, last: bool) -> Pos {
        let big = key.is_ascii_uppercase();
        let k = key.to_ascii_lowercase();
        let start = self.kind(p, big);
        // cw changes through the last character, leaving following blanks.
        let change = op == Some(b'c') && last && k == b'w' && start != Kind::Blank;
        if k == b'w' && !change {
            let row = p.row;
            loop {
                let Some(q) = self.step(p, false) else {
                    return Pos::new(p.row, self.line(p.row).len());
                };
                if q.row != row && last && op.is_some() {
                    return Pos::new(row, self.line(row).len());
                }
                p = q;
                if q.row != row || self.kind(p, big) != start {
                    break;
                }
            }
            while self.kind(p, big) == Kind::Blank {
                let Some(q) = self.step(p, false) else {
                    return Pos::new(p.row, self.line(p.row).len());
                };
                if last && op.is_some() && q.row != p.row {
                    return Pos::new(p.row, self.line(p.row).len());
                }
                p = q;
            }
            return p;
        }
        let back = k == b'b';
        if !change {
            while let Some(q) = self.step(p, back) {
                p = q;
                if self.kind(p, big) != Kind::Blank && (back || self.kind(p, big) != Kind::Empty) {
                    break;
                }
            }
        }
        let kind = self.kind(p, big);
        while let Some(q) = self.step(p, back) {
            if q.row != p.row || self.kind(q, big) != kind {
                break;
            }
            p = q;
        }
        if change {
            p.col = next(self.line(p.row), p.col)
        }
        p
    }

    /// Return the destination, whether the motion is linewise and whether
    /// the last character belongs to the operator's range.
    pub fn motion(&mut self, k: u8, count: usize, op: Option<u8>) -> Result<(Pos, bool, bool)> {
        let mut p = self.pos;
        let n = count.max(1);
        let line = self.line(p.row);
        let mut whole = false;
        let mut inclusive = false;
        match k {
            b'0' => p.col = 0,
            b'^' => p.col = first(line),
            b'h' => {
                for _ in 0..n {
                    if p.col == 0 {
                        break;
                    }
                    p.col = prev(line, p.col)
                }
            }
            b'l' | b' ' => {
                for _ in 0..n {
                    if p.col == line.len() {
                        break;
                    }
                    p.col = next(line, p.col)
                }
            }
            b'$' => {
                p.row = (p.row + n - 1).min(self.end());
                p.col = self.line(p.row).len();
                if op.is_none() {
                    self.goal = Some(usize::MAX)
                }
            }
            b'j' | b'k' | b'+' | b'-' | b'G' | b'g' | 6 | 2 | 4 | 21 => {
                whole = true;
                let page = self.height.saturating_sub(2).max(1);
                let jump = match k {
                    6 | 2 => page,
                    4 | 21 => (self.height / 2).max(1),
                    _ => 1,
                };
                p.row = match k {
                    b'G' if count == 0 => self.end(),
                    b'g' | b'G' => n.min(self.end()),
                    b'k' | b'-' | 2 | 21 => p.row.saturating_sub(jump * n).max(1),
                    _ => (p.row + jump * n).min(self.end()),
                };
                if op.is_some() && p.row == self.pos.row && !matches!(k, b'G' | b'g') {
                    return Err("No more lines");
                }
                if matches!(k, b'j' | b'k') {
                    let goal = self
                        .goal
                        .unwrap_or_else(|| crate::display::width(&line[..p.col]));
                    p.col = crate::display::at_column(self.line(p.row), goal);
                    self.goal = Some(goal);
                } else {
                    p.col = first(self.line(p.row))
                }
            }
            b'w' | b'W' | b'e' | b'E' | b'b' | b'B' => {
                inclusive = matches!(k, b'e' | b'E');
                for i in 0..n {
                    let q = self.word(p, k, op, i + 1 == n);
                    if q == p {
                        break;
                    }
                    p = q;
                }
            }
            b'n' | b'N' => p = self.search(&[], self.backward ^ (k == b'N'), n)?,
            _ => return Err("Unknown motion"),
        }
        Ok((p, whole, inclusive))
    }
    pub fn search(&mut self, pattern: &[u8], back: bool, count: usize) -> Result<Pos> {
        let re = self.editor.regex(pattern, false)?;
        let mut p = self.pos;
        for _ in 0..count {
            let mut found = None;
            let mut row = p.row;
            // Start beyond the cursor. After wrapping, the other half of
            // the starting line is eligible, including a sole match.
            for visit in 0..=self.end() {
                let line = self.line(row);
                let mut offset = if !back && visit == 0 {
                    next(line, p.col)
                } else {
                    0
                };
                while let Some(hit) = re
                    .find_at_bytes(line, offset)
                    .map_err(|_| "Invalid pattern")?
                {
                    if back && visit == 0 && hit.start >= p.col {
                        break;
                    }
                    if back || visit != 0 || hit.start > p.col {
                        found = Some(Pos::new(row, hit.start));
                        if !back {
                            break;
                        }
                    }
                    if hit.start == line.len() {
                        break;
                    }
                    offset = next(line, hit.start);
                }
                if found.is_some() {
                    break;
                }
                row = if back {
                    if row == 1 {
                        self.end()
                    } else {
                        row - 1
                    }
                } else {
                    row % self.end() + 1
                };
            }
            p = found.ok_or("Pattern not found")?;
        }
        Ok(p)
    }
}
