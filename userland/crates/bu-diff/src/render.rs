use super::{content, Change, Diff, Line};
use std::{io::Write, ops::Range};

#[derive(Clone, Copy, Debug)]
pub enum Format {
    Normal,
    Unified(usize),
    Context(usize),
    Ed,
    ForwardEd,
    SideBySide(usize),
}
/// An ed script cannot represent an incomplete line.
#[derive(Debug)]
pub struct IncompleteEd;

pub(crate) const MISSING: &[u8] = b"\\ No newline at end of file\n";

fn address(r: &Range<usize>, unified: bool) -> String {
    let start = r.start + usize::from(!r.is_empty());
    if unified && r.len() != 1 {
        format!("{start},{}", r.len())
    } else if r.len() > 1 {
        format!("{start},{}", r.end)
    } else {
        start.to_string()
    }
}

struct Output {
    buf: Vec<u8>,
    color: bool,
}
impl Output {
    fn start(&mut self, code: u8) {
        if self.color && code != 0 {
            write!(self.buf, "\x1b[{code}m").unwrap();
        }
    }
    fn end(&mut self, code: u8) {
        if self.color && code != 0 {
            self.buf.extend(b"\x1b[0m");
        }
    }
    fn line(&mut self, code: u8, prefix: &[u8], s: &[u8]) {
        self.start(code);
        self.buf.extend(prefix);
        self.buf.extend(content(s));
        self.end(code);
        self.buf.push(b'\n');
    }
    fn data(&mut self, code: u8, prefix: &[u8], s: &[u8]) {
        self.line(code, prefix, s);
        if !s.ends_with(b"\n") {
            self.buf.extend(MISSING);
        }
    }
    fn context(&mut self, lines: &[Line], range: Range<usize>, changes: &[Change], old: bool) {
        let side = |c: &Change| if old { c.old.clone() } else { c.new.clone() };
        let (head, tail, code) = if old {
            ("***", "****", 31)
        } else {
            ("---", "----", 32)
        };
        self.line(
            36,
            b"",
            format!("{head} {} {tail}", address(&range, false)).as_bytes(),
        );
        if changes.iter().all(|c| side(c).is_empty()) {
            return;
        }
        let mut pos = range.start;
        for c in changes {
            let r = side(c);
            for s in &lines[pos..r.start] {
                self.data(code, b"  ", s);
            }
            let mark = if c.old.is_empty() {
                b"+ "
            } else if c.new.is_empty() {
                b"- "
            } else {
                b"! "
            };
            for s in &lines[r.clone()] {
                self.data(code, mark, s);
            }
            pos = r.end;
        }
        for s in &lines[pos..range.end] {
            self.data(code, b"  ", s);
        }
    }
}

impl Diff<'_> {
    pub fn render(
        &self,
        format: Format,
        labels: [&[u8]; 2],
        color: bool,
    ) -> Result<Vec<u8>, IncompleteEd> {
        let mut out = Output {
            buf: Vec::new(),
            color,
        };
        match format {
            Format::SideBySide(width) => self.side(&mut out, width, false, false, false, 8, false),
            Format::Ed => self.ed(&mut out.buf)?,
            Format::ForwardEd => {
                for c in self.changes.iter().filter(|c| !c.ignored) {
                    let first = c.old.start + usize::from(!c.old.is_empty());
                    write!(out.buf, "{}{first}", operation(c)).unwrap();
                    if c.old.len() > 1 {
                        write!(out.buf, " {}", c.old.end).unwrap();
                    }
                    out.buf.push(b'\n');
                    if !c.new.is_empty() {
                        // Forward scripts leave even a single dot verbatim.
                        for line in &self.b[c.new.clone()] {
                            out.buf.extend_from_slice(line);
                        }
                        out.buf.extend(b".\n");
                    }
                }
            }
            Format::Normal => {
                for c in self.changes.iter().filter(|c| !c.ignored) {
                    let cmd = operation(c);
                    out.line(
                        36,
                        b"",
                        format!("{}{cmd}{}", address(&c.old, false), address(&c.new, false))
                            .as_bytes(),
                    );
                    for s in &self.a[c.old.clone()] {
                        out.data(31, b"< ", s);
                    }
                    if cmd == 'c' {
                        out.buf.extend(b"---\n");
                    }
                    for s in &self.b[c.new.clone()] {
                        out.data(32, b"> ", s);
                    }
                }
            }
            Format::Unified(n) | Format::Context(n) if self.different() => {
                let unified = matches!(format, Format::Unified(_));
                out.line(1, if unified { b"--- " } else { b"*** " }, labels[0]);
                out.line(1, if unified { b"+++ " } else { b"--- " }, labels[1]);
                self.hunks(&mut out, n, unified);
            }
            _ => (),
        }
        Ok(out.buf)
    }

    fn hunks(&self, out: &mut Output, n: usize, unified: bool) {
        let mut rest = &self.changes[..];
        while let Some(first) = rest.first() {
            let mut end = 1;
            while end < rest.len() {
                let gap = rest[end].old.start - rest[end - 1].old.end;
                // An ignored edit inside visible context must be included
                // or the coordinates on the two sides no longer agree.
                let ignored = rest[end].ignored;
                if (ignored && gap >= n) || gap > n.saturating_mul(2) {
                    break;
                }
                end += 1;
            }
            let (group, next) = rest.split_at(end);
            rest = next;
            if group.iter().all(|c| c.ignored) {
                continue;
            }
            let last = &group[end - 1];
            let before = n.min(first.old.start).min(first.new.start);
            let after = n
                .min(self.a.len() - last.old.end)
                .min(self.b.len() - last.new.end);
            let a = first.old.start - before..last.old.end + after;
            let b = first.new.start - before..last.new.end + after;
            if unified {
                out.line(
                    36,
                    b"",
                    format!("@@ -{} +{} @@", address(&a, true), address(&b, true)).as_bytes(),
                );
                let mut pos = a.start;
                for c in group {
                    for s in &self.a[pos..c.old.start] {
                        out.data(0, b" ", s);
                    }
                    for s in &self.a[c.old.clone()] {
                        out.data(31, b"-", s);
                    }
                    for s in &self.b[c.new.clone()] {
                        out.data(32, b"+", s);
                    }
                    pos = c.old.end;
                }
                for s in &self.a[pos..a.end] {
                    out.data(0, b" ", s);
                }
            } else {
                out.buf.extend(b"***************\n");
                out.context(&self.a, a, group, true);
                out.context(&self.b, b, group, false);
            }
        }
    }

    fn ed(&self, out: &mut Vec<u8>) -> Result<(), IncompleteEd> {
        for c in self.changes.iter().rev().filter(|c| !c.ignored) {
            writeln!(out, "{}{}", address(&c.old, false), operation(c)).unwrap();
            let mut open = !c.new.is_empty();
            for s in &self.b[c.new.clone()] {
                if !s.ends_with(b"\n") {
                    return Err(IncompleteEd);
                }
                if !open {
                    out.extend(b"a\n");
                }
                open = true;
                if s.as_ref() == b".\n" {
                    out.extend(b"..\n.\ns/.//\n");
                    open = false;
                } else {
                    out.extend(s.as_ref());
                }
            }
            if open {
                out.extend(b".\n");
            }
        }
        Ok(())
    }

    pub fn columns(&self, width: usize, left: bool, suppress: bool, color: bool) -> Vec<u8> {
        let mut out = Output {
            buf: Vec::new(),
            color,
        };
        self.side(&mut out, width, left, suppress, false, 8, false);
        out.buf
    }
    /// Space-aligned columns need no tab-stop rounding at the gutter.
    pub fn expanded_columns(
        &self,
        width: usize,
        left: bool,
        suppress: bool,
        color: bool,
    ) -> Vec<u8> {
        let mut out = Output {
            buf: Vec::new(),
            color,
        };
        self.side(&mut out, width, left, suppress, true, 8, false);
        out.buf
    }
    /// Render sdiff columns with independent tab stops on each side.
    pub fn display_columns(
        &self,
        width: usize,
        left: bool,
        suppress: bool,
        tab: usize,
        expand: bool,
    ) -> Vec<u8> {
        let mut out = Output {
            buf: Vec::new(),
            color: false,
        };
        self.side(&mut out, width, left, suppress, expand, tab.max(1), true);
        out.buf
    }
    fn side(
        &self,
        out: &mut Output,
        width: usize,
        left_only: bool,
        suppress: bool,
        expanded: bool,
        tab: usize,
        sdiff: bool,
    ) {
        let right = if expanded {
            width.saturating_add(if sdiff { 4 } else { 3 }) / 2
        } else {
            (width.saturating_add(3).saturating_add(tab) / tab / 2) * tab
        };
        let expand = sdiff && expanded;
        let half = width.saturating_sub(right).min(right.saturating_sub(3));
        let gutter = if half == 0 { 0 } else { (half + right - 1) / 2 };
        let mut row = |left: Option<&[u8]>, right_line: Option<&[u8]>, mark: u8| {
            if suppress && (mark == b' ' || (sdiff && matches!(mark, b'(' | b')'))) {
                return;
            }
            let (mark, right_line) = if mark == b' ' && left_only {
                (b'(', None)
            } else {
                (mark, right_line)
            };
            let code = match mark {
                b'<' => 31,
                b'>' => 32,
                _ => 0,
            };
            out.start(code);
            let l = left.unwrap_or_default();
            let r = right_line.unwrap_or_default();
            let mut col = column(&mut out.buf, content(l), half, tab, expand);
            if mark != b' ' {
                pad(&mut out.buf, col, gutter, tab, expand);
                out.buf.push(mark);
                col = gutter + 1;
            }
            if !content(r).is_empty() && half > 0 {
                pad(&mut out.buf, col, right, tab, expand);
                column(&mut out.buf, content(r), half, tab, expand);
            }
            if l.ends_with(b"\n") || r.ends_with(b"\n") {
                out.buf.push(b'\n');
            }
            out.end(code);
        };
        let (mut i, mut j) = (0, 0);
        for c in &self.changes {
            while i < c.old.start {
                row(Some(&self.a[i]), Some(&self.b[j]), b' ');
                i += 1;
                j += 1;
            }
            for k in 0..c.old.len().max(c.new.len()) {
                let l = self.a[c.old.clone()].get(k).map(|s| s.as_ref());
                let r = self.b[c.new.clone()].get(k).map(|s| s.as_ref());
                let mark = match (l, r) {
                    (None, _) => {
                        if c.ignored {
                            b')'
                        } else {
                            b'>'
                        }
                    }
                    (_, None) => {
                        if c.ignored {
                            b'('
                        } else {
                            b'<'
                        }
                    }
                    _ if c.ignored => b' ',
                    (Some(x), Some(y)) => match (x.ends_with(b"\n"), y.ends_with(b"\n")) {
                        (false, true) => b'\\',
                        (true, false) => b'/',
                        _ => b'|',
                    },
                };
                row(l, r, mark);
            }
            i = c.old.end;
            j = c.new.end;
        }
        while i < self.a.len() {
            row(Some(&self.a[i]), Some(&self.b[j]), b' ');
            i += 1;
            j += 1;
        }
    }
}

fn operation(c: &Change) -> char {
    if c.old.is_empty() {
        'a'
    } else if c.new.is_empty() {
        'd'
    } else {
        'c'
    }
}
fn pad(out: &mut Vec<u8>, mut col: usize, to: usize, tab: usize, expand: bool) {
    while !expand && col / tab < to / tab {
        out.push(b'\t');
        col = (col / tab + 1) * tab;
    }
    out.resize(out.len() + to.saturating_sub(col), b' ');
}
fn column(out: &mut Vec<u8>, line: &[u8], width: usize, tab: usize, expand: bool) -> usize {
    let mut col = 0usize;
    for chunk in line.utf8_chunks() {
        for c in chunk.valid().chars() {
            let next = match c {
                '\t' => (col / tab + 1) * tab,
                '\r' => 0,
                '\x08' => col.saturating_sub(1),
                _ => col + bu_locale::wcwidth(c).max(0) as usize,
            };
            if next > width {
                return col;
            }
            if expand && c == '\t' {
                out.resize(out.len() + next - col, b' ');
            } else {
                out.extend(c.encode_utf8(&mut [0; 4]).as_bytes());
            }
            col = next;
        }
        for &c in chunk.invalid() {
            if col >= width {
                return col;
            }
            out.push(c);
            col += 1;
        }
    }
    col
}
