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

fn blank(byte: &u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

// POSIX vi section/paragraph macros use pairs, with a padded space
// for a one-character macro at the end of the line.
fn macro_line(line: &[u8], names: &[u8]) -> bool {
    let [b'.', name, rest @ ..] = line else {
        return false;
    };
    let pair = [*name, rest.first().copied().unwrap_or(b' ')];
    names.chunks_exact(2).any(|s| s == pair)
}

fn terminator(mut text: &[u8]) -> bool {
    while let [prefix @ .., b')' | b']' | b'"' | b'\''] = text {
        text = prefix;
    }
    matches!(text.last(), Some(b'.' | b'!' | b'?'))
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
            Some(Unit::Scalar(' ' | '\t')) => Kind::Blank,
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
            // A run of blank lines is one word, including lines of spaces
            // and tabs. Do not cross a line for the last operator step.
            if (!last || op.is_none()) && self.line(row).iter().all(blank) {
                while p.row < self.end() && self.line(p.row + 1).iter().all(blank) {
                    p.row += 1;
                }
                if p.row == self.end() {
                    return Pos::new(p.row, self.line(p.row).len());
                }
                return Pos::new(p.row + 1, first(self.line(p.row + 1)));
            }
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
                if p.col == 0 && self.line(p.row).iter().all(blank) {
                    break;
                }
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
                if q.row != p.row && self.line(q.row).iter().all(blank) {
                    let mut row = q.row;
                    if back {
                        while row > 1 && self.line(row - 1).iter().all(blank) {
                            row -= 1;
                        }
                        return Pos::new(row, 0);
                    }
                    while row < self.end() && self.line(row + 1).iter().all(blank) {
                        row += 1;
                    }
                    return Pos::new(row, prev(self.line(row), self.line(row).len()));
                }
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

    pub fn find_char(&self, kind: u8, target: &[u8], n: usize) -> Result<(Pos, bool, bool)> {
        let line = self.line(self.pos.row);
        let mut i = self.pos.col;
        let forward = matches!(kind, b'f' | b't');
        if !matches!(kind, b'f' | b'F' | b't' | b'T') || target.units().count() != 1 {
            return Err("Expected a character");
        }
        let mut remaining = n.max(1);
        while remaining != 0 {
            if forward {
                i = next(line, i);
                if i == line.len() {
                    return Err("Character not found");
                }
            } else {
                if i == 0 {
                    return Err("Character not found");
                }
                i = prev(line, i);
            }
            if &line[i..next(line, i)] == target {
                remaining -= 1;
            }
        }
        let col = match kind {
            b't' => prev(line, i),
            b'T' => next(line, i),
            _ => i,
        };
        Ok((Pos::new(self.pos.row, col), false, forward))
    }

    fn matching(&self) -> Result<Pos> {
        let mut p = self.pos;
        let line = self.line(p.row);
        let pairs = b"()[]{}";
        p.col += line[p.col..]
            .iter()
            .position(|b| pairs.contains(b))
            .ok_or("No delimiter")?;
        let start = line[p.col];
        let back = matches!(start, b')' | b']' | b'}');
        let mate = match start {
            b'(' => b')',
            b')' => b'(',
            b'[' => b']',
            b']' => b'[',
            b'{' => b'}',
            _ => b'{',
        };
        let mut depth = 1usize;
        while let Some(q) = self.step(p, back) {
            p = q;
            match self.line(p.row).get(p.col) {
                Some(&b) if b == start => depth += 1,
                Some(&b) if b == mate => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(p);
                    }
                }
                _ => (),
            }
        }
        Err("No matching delimiter")
    }

    fn section(&self, row: usize) -> bool {
        let line = self.line(row);
        // ASCII FF and the literal brace are section starts even without macros.
        row == 1
            || matches!(line.first(), Some(12 | b'{'))
            || macro_line(line, self.editor.value("sections"))
    }

    fn paragraph(&self, row: usize) -> bool {
        let line = self.line(row);
        self.section(row)
            || macro_line(line, self.editor.value("paragraphs"))
            || (line.iter().all(blank) && !self.line(row - 1).iter().all(blank))
    }

    // A sentence starts after punctuation plus two spaces or a newline,
    // or at the first nonblank following a paragraph boundary.
    fn sentence(&self, p: Pos) -> bool {
        let line = self.line(p.row);
        if line.get(p.col).is_none_or(blank) {
            return false;
        }
        let prefix = &line[..p.col];
        if prefix.last().is_some_and(|b| !blank(b)) {
            return false;
        }
        if let Some(last) = prefix.iter().rposition(|b| !blank(b)) {
            return prefix[last + 1..].starts_with(b"  ") && terminator(&prefix[..=last]);
        }
        if p.col > 0 && self.paragraph(p.row) {
            return true;
        }
        if p.row == 1 {
            return false;
        }
        let previous = self.line(p.row - 1);
        previous.iter().all(blank)
            || terminator(previous)
            || previous
                .iter()
                .rposition(|b| !blank(b))
                .is_some_and(|last| {
                    previous[last + 1..].starts_with(b"  ") && terminator(&previous[..=last])
                })
    }

    fn boundary(&self, key: u8, n: usize) -> Result<Pos> {
        let back = matches!(key, b'[' | b'{' | b'(');
        let sentence = matches!(key, b'(' | b')');
        let mut remaining = n;
        let mut p = self.pos;
        while let Some(q) = self.step(p, back) {
            p = q;
            let line = self.line(p.row);
            let at_start = p.col == 0
                && (match key {
                    b'[' | b']' => self.section(p.row),
                    _ => self.paragraph(p.row),
                } || (p.row == self.end() && (line.is_empty() || matches!(key, b']' | b'}'))));
            let at_end = p.row == self.end()
                && !matches!(key, b']' | b'}')
                && next(line, p.col) == line.len();
            if at_start || at_end || (sentence && self.sentence(p)) {
                remaining -= 1;
                if remaining == 0 {
                    return Ok(p);
                }
            }
            if !sentence && !back && !line.is_empty() {
                p.col = prev(line, line.len());
            }
            if !sentence && back && p.col > 0 {
                p.col = next(line, 0);
            }
        }
        Err("No more boundaries")
    }

    fn bottom(&self) -> usize {
        (self.top + self.height.saturating_sub(1)).min(self.end())
    }

    /// POSIX vi Redraw Window. The count before z is a line address.
    /// The dispatcher handles the optional window size after z.
    pub fn reposition(&mut self, key: u8, count: usize) -> Result<()> {
        let span = self.height.saturating_sub(1);
        let mut row = if count == 0 {
            self.pos.row
        } else {
            count.min(self.end())
        };
        let top = match key {
            10 | 13 => row,
            b'.' => row.saturating_sub(span / 2),
            b'-' => row.saturating_sub(span),
            b'+' if count == 0 => {
                if self.bottom() == self.end() {
                    return Err("No more lines");
                }
                row = self.bottom() + 1;
                row
            }
            b'+' => row,
            b'^' if count == 0 => {
                if self.top == 1 {
                    return Err("No previous screen");
                }
                row = self.top - 1;
                row.saturating_sub(span)
            }
            b'^' => {
                row = row.saturating_sub(span);
                if row <= span {
                    row = if self.top == 1 {
                        self.pos.row
                    } else {
                        (self.top - 1).min(span + 1)
                    };
                    1
                } else {
                    row - span
                }
            }
            _ => return Err("Invalid z command"),
        };
        self.top = top.max(1);
        self.pos = Pos::new(row, first(self.line(row)));
        self.goal = None;
        Ok(())
    }

    // ASCII Ctrl-B/F (pages), D/U (scroll count), E/Y (lines).
    fn scroll_screen(&mut self, key: u8, count: usize) -> Result<Pos> {
        let height = self.height.max(1);
        let end = self.end();
        let last_top = end.saturating_sub(height - 1).max(1);
        let back = matches!(key, 2 | 21 | 25);
        let mut row = self.pos.row;
        if (back && row == 1) || (!back && row == end) {
            return Err("No more lines");
        }
        let n = count.max(1);
        if matches!(key, 5 | 25) {
            if (back && self.top == 1) || (!back && self.bottom() == end) {
                return Err("No more lines");
            }
            self.top = if back {
                self.top.saturating_sub(n).max(1)
            } else {
                self.top.saturating_add(n).min(last_top)
            };
            if (self.top..=self.bottom()).contains(&row) {
                return Ok(self.pos);
            }
            let columns = self.columns();
            let goal = self
                .goal
                .unwrap_or_else(|| columns.column(self.line(row), self.pos.col));
            self.goal = Some(goal);
            return Ok(Pos::new(
                self.top,
                columns.at_column(self.line(self.top), goal),
            ));
        }
        if matches!(key, 4 | 21) {
            let configured = self.editor.num("scroll");
            let distance = if count != 0 {
                // Share the remembered D/U distance through ex's scroll setting.
                self.editor.command(
                    format!("set scroll={count}").as_bytes(),
                    &mut std::io::empty(),
                    &mut std::io::sink(),
                )?;
                count
            } else if configured == 0 {
                (height / 2).max(1)
            } else {
                configured
            };
            if back {
                row = row.saturating_sub(distance).max(1);
                self.top = self.top.saturating_sub(distance).max(1);
            } else {
                row = row.saturating_add(distance).min(end);
                self.top = self
                    .top
                    .saturating_add(distance)
                    .min(last_top)
                    .max(self.top);
            }
        } else {
            // POSIX vi Page Forward/Backwards: retain two lines of overlap
            // unless the window is too small, then advance one full window.
            let distance = if height < 3 {
                height
            } else {
                (height - 2).saturating_mul(n)
            };
            let old = self.top;
            self.top = if back {
                old.saturating_sub(distance).max(1)
            } else {
                let proposed = old.saturating_add(distance);
                if proposed > end {
                    last_top
                } else {
                    proposed
                }
            };
            let moved = self.top.abs_diff(old);
            row = match (back, moved >= height) {
                (true, true) => self.bottom(),
                (false, true) => self.top,
                (true, false) => row.saturating_sub(moved).max(self.top),
                (false, false) => row.saturating_add(moved).min(self.bottom()),
            };
        }
        Ok(Pos::new(row, first(self.line(row))))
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
            b'0' if op.is_some() && p.col == 0 => return Err("Start of line"),
            b'0' => p.col = 0,
            b'^' => {
                p.col = first(line);
                if op.is_some() && (line.iter().all(blank) || p == self.pos) {
                    return Err("Empty motion");
                }
            }
            b'|' => {
                p.col = self.columns().at_column(line, n - 1);
                if op.is_some() && p == self.pos {
                    return Err("Empty motion");
                }
            }
            b'%' => {
                p = self.matching()?;
                let start = p.min(self.pos);
                let end = p.max(self.pos);
                whole = start.col <= first(self.line(start.row))
                    && self.line(end.row)[next(self.line(end.row), end.col)..]
                        .iter()
                        .all(blank);
                inclusive = true;
            }
            b'[' | b']' | b'(' | b')' | b'{' | b'}' => {
                p = self.boundary(k, n)?;
                whole = self.pos.col == 0 && p.col == 0;
                inclusive = p > self.pos
                    && p.row == self.end()
                    && next(self.line(p.row), p.col) == self.line(p.row).len();
            }
            // ASCII BS, LF, CR, SO, DLE are the POSIX vi aliases for
            // h, j, +, j and k respectively.
            b'h' | 8 => {
                if p.col == 0 {
                    return Err("Start of line");
                }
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
                // x and s also consume this exclusive byte endpoint.
                // POSIX vi Move Cursor Forward includes a final character.
                // Non-text bytes are individual units even next to that boundary.
                if op.is_some()
                    && p.col == prev(line, line.len())
                    && !line[self.pos.col..p.col]
                        .units()
                        .any(|u| matches!(u, Unit::Invalid(_)))
                {
                    inclusive = true;
                }
            }
            b'$' => {
                p.row = p.row.saturating_add(n - 1);
                if p.row > self.end() {
                    return Err("No more lines");
                }
                if op.is_some() && n == 1 && line.is_empty() {
                    return Err("Empty line");
                }
                whole = n > 1 && self.pos.col <= first(line);
                p.col = self.line(p.row).len();
                if op.is_none() {
                    p.col = prev(self.line(p.row), p.col);
                    self.goal = Some(usize::MAX)
                }
            }
            2 | 4 | 5 | 6 | 21 | 25 if op.is_none() => {
                p = self.scroll_screen(k, count)?;
            }
            b'j' | b'k' | b'+' | b'-' | b'G' | b'g' | 10 | 13 | 14 | 16 | b'_' | b'H' | b'M'
            | b'L' => {
                whole = true;
                p.row = match k {
                    b'G' if count == 0 => self.end(),
                    b'g' | b'G' => n,
                    b'k' | b'-' | 16 => p.row.saturating_sub(n),
                    b'_' => p.row.saturating_add(n - 1),
                    b'H' => self.top.saturating_add(n - 1),
                    b'L' => self.bottom().saturating_sub(n - 1),
                    b'M' => self.top + self.bottom().saturating_sub(self.top) / 2,
                    _ => p.row.saturating_add(n),
                };
                if !(1..=self.end()).contains(&p.row) {
                    return Err("No more lines");
                }
                // POSIX vi Move Down defines the operator range as the
                // starting line and the following count - 1 lines.
                if op.is_some() && matches!(k, b'j' | b'+' | 10 | 13 | 14) {
                    p.row -= 1;
                }
                if matches!(k, b'j' | b'k' | 10 | 14 | 16) {
                    let columns = self.columns();
                    let goal = self.goal.unwrap_or_else(|| columns.column(line, p.col));
                    p.col = columns.at_column(self.line(p.row), goal);
                    self.goal = Some(goal);
                } else {
                    p.col = first(self.line(p.row))
                }
            }
            b'w' | b'W' | b'e' | b'E' | b'b' | b'B' => {
                if self.editor.buffer.is_empty() {
                    return Err("Empty buffer");
                }
                if matches!(k, b'b' | b'B') && p == Pos::new(1, 0) {
                    return Err("Start of buffer");
                }
                if matches!(k, b'w' | b'W') {
                    if op.is_none() && self.step(p, false).is_none() {
                        return Err("End of buffer");
                    }
                    if op == Some(b'c') && n == 1 && self.kind(p, false) == Kind::Blank {
                        return Ok((p, false, true));
                    }
                }
                inclusive = matches!(k, b'e' | b'E');
                for i in 0..n {
                    let q = self.word(p, k, op, i + 1 == n);
                    if q == p {
                        break;
                    }
                    p = q;
                }
            }
            b'n' | b'N' => {
                p = self.search(&[], self.backward ^ (k == b'N'), n)?;
                if op.is_some() {
                    if p == self.pos {
                        return Err("Empty motion");
                    }
                    let start = p.min(self.pos);
                    let end = p.max(self.pos);
                    if p == end && start.row < end.row && end.col <= first(self.line(end.row)) {
                        whole = start.col <= first(self.line(start.row)) && end.col == 0;
                        p = Pos::new(end.row - 1, self.line(end.row - 1).len());
                    }
                }
            }
            _ => return Err("Unknown motion"),
        }
        Ok((p, whole, inclusive))
    }
    pub fn search(&mut self, pattern: &[u8], back: bool, count: usize) -> Result<Pos> {
        let wrap = self.editor.flag("wrapscan");
        let re = self.editor.regex(pattern, false)?;
        let mut p = self.pos;
        for _ in 0..count {
            let mut found = None;
            let mut row = p.row;
            // Start beyond the cursor. After wrapping, the other half of
            // the starting line is eligible up to the original cursor.
            let visits = if wrap {
                self.end() + 1
            } else if back {
                p.row
            } else {
                self.end() - p.row + 1
            };
            for visit in 0..visits {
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
                    if !back && visit == self.end() && hit.start >= p.col {
                        break;
                    }
                    if row != p.row || hit.start != p.col {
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

#[cfg(test)]
mod tests {
    use super::*;
    use bu_lines::{Editor, Options};

    fn visual(lines: &[&[u8]]) -> Visual {
        let mut v = Visual::new(Editor::new(Options {
            ex: true,
            ..Default::default()
        }));
        v.editor
            .buffer
            .edit(0, 0, lines.iter().map(|&s| s.into()).collect())
            .unwrap();
        v
    }

    #[test]
    fn stage3_worker_motion_pair() {
        let mut v = visual(&[b" \xff(a(", b")b) "]);
        assert_eq!(
            v.motion(b'%', 0, Some(b'd')),
            Ok((Pos::new(2, 2), true, true))
        );
        v.pos = Pos::new(2, 2);
        assert_eq!(v.motion(b'%', 0, None).unwrap().0, Pos::new(1, 2));
    }

    #[test]
    fn stage3_worker_motion_boundaries() {
        let mut v = visual(&[b"A?)  B", b"", b"", b"  C", b"{", b"end"]);
        assert_eq!(v.motion(b')', 0, None).unwrap().0, Pos::new(1, 5));
        assert_eq!(v.motion(b'}', 2, None).unwrap().0, Pos::new(5, 0));
        v.pos = Pos::new(6, 0);
        assert_eq!(v.motion(b'[', 0, None).unwrap().0, Pos::new(5, 0));
    }

    #[test]
    fn stage3_worker_motion_scroll() {
        let mut v = visual(&[b"a", b" b", b"c", b"d", b"e", b"f"]);
        v.frame(5, 40, None);
        v.pos = v.motion(5, 1, None).unwrap().0;
        assert_eq!((v.top, v.pos), (2, Pos::new(2, 0)));
        assert_eq!(v.motion(b'M', 0, None).unwrap().0, Pos::new(3, 0));
        assert_eq!(v.motion(b'L', 2, None).unwrap().0, Pos::new(4, 0));
    }

    #[test]
    fn stage3_worker_motion_columns() {
        let mut v = visual(&[b"a\t\xff"]);
        v.editor
            .command(b"set tabstop=4", &mut &b""[..], &mut Vec::new())
            .unwrap();
        assert_eq!(v.motion(b'|', 5, None).unwrap().0, Pos::new(1, 2));
        v.editor
            .command(b"set list", &mut &b""[..], &mut Vec::new())
            .unwrap();
        assert_eq!(v.frame(3, 40, None).0[0], b"a^I\xff$");
    }
}
