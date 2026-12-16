//! Display cells per wcwidth(3). Terminal attributes and clipping marker
//! from the columns capture, control notation and tab stops from less(1).
use super::{input::Source, options::Options};
use bu_bytes::{ByteSlice, Unit};
use bu_regex::Regex;
use std::io;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Position {
    pub byte: usize,
    pub row: usize,
}
impl Position {
    pub fn at(byte: usize) -> Self {
        Self { byte, row: 0 }
    }
}

pub(crate) struct Page {
    pub rows: Vec<Vec<u8>>,
    pub next: Position,
    pub end: bool,
    pub pause: bool,
}

pub(crate) struct Layout<'a> {
    pub opt: &'a Options,
    pub width: usize,
    pub height: usize,
    pub shift: usize,
    pub highlight: Option<&'a Regex>,
}

// Accept ECMA-48 SGR and exclude cursor movement.
// OSC 8 hyperlink delimiters follow XTerm Control Sequences and less(1) -R.
fn escape(s: &[u8]) -> Option<usize> {
    if let Some(body) = s.strip_prefix(b"\x1b[") {
        let n = body
            .iter()
            .take_while(|&&c| c.is_ascii_digit() || matches!(c, b';' | b':'))
            .count();
        return (body.get(n) == Some(&b'm')).then_some(n + 3);
    }
    let body = s.strip_prefix(b"\x1b]8;")?;
    let n = body.iter().position(u8::is_ascii_control)?;
    let tail = &body[n..];
    if tail.starts_with(b"\x1b\\") {
        Some(n + 6)
    } else if tail[0] == 7 {
        Some(n + 5)
    } else {
        None
    }
}

pub fn printable(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for &b in s {
        if b.is_ascii_control() {
            out.extend([b'^', b ^ 0x40]);
        } else {
            out.push(b);
        }
    }
    out
}

impl Layout<'_> {
    fn render(&self, text: &[u8], number: Option<usize>) -> io::Result<Vec<Vec<u8>>> {
        let mut line = Vec::new();
        let mut width = self.width;
        if self.opt.number {
            let digits = number.map_or_else(|| "?".to_owned(), |n| n.to_string());
            // less(1) --line-num-width defaults to seven columns.
            line.resize(7usize.saturating_sub(digits.len()), b' ');
            width = width.saturating_sub(digits.len().max(7) + 1).max(1);
            line.extend_from_slice(format!("\x1b[1m{digits}\x1b[m ").as_bytes());
        }
        let mut rows = Vec::new();
        let mut cell = 0usize;
        let mut offset = 0;
        let mut active = None;
        let mut last = 0;
        let mut colored = false;
        let mut link = false;
        let mut skip = self.shift;
        while offset < text.len() {
            let tail = &text[offset..];
            if self.opt.color && tail[0] == 27 {
                if let Some(n) = escape(tail) {
                    link |= tail.starts_with(b"\x1b]");
                    colored = true;
                    line.extend_from_slice(&tail[..n]);
                    offset += n;
                    continue;
                }
            }
            let unit = tail.units().next().expect("nonempty input");
            let bytes = &tail[..unit.width()];
            let control;
            let (part, cols) = match unit {
                Unit::Scalar('\t') => {
                    let cols = 8 - cell % 8;
                    (&b"        "[..cols], cols)
                }
                Unit::Scalar(c) if c.is_ascii_control() => {
                    control = [b'^', bytes[0] ^ 0x40];
                    (&control[..], 2)
                }
                Unit::Scalar(c) => (bytes, bu_locale::wcwidth(c).max(0) as usize),
                Unit::Invalid(_) => (bytes, 1),
            };
            if skip > 0 {
                skip = skip.saturating_sub(cols);
                offset += bytes.len();
                continue;
            }
            if cell + cols > width && !self.opt.logical {
                if self.opt.chop {
                    if cell == width {
                        line.truncate(last);
                    }
                    line.extend_from_slice(b"\x1b[7m>\x1b[m");
                    break;
                }
                if cell > 0 {
                    rows.push(std::mem::take(&mut line));
                    cell = 0;
                    width = self.width;
                }
            }
            if cols > 0 {
                last = line.len();
            }
            if let Some(re) = self.highlight {
                if active
                    .as_ref()
                    .is_none_or(|r: &std::ops::Range<usize>| offset >= r.end)
                {
                    active = Some(
                        re.find_at_bytes(text, offset)
                            .map_err(io::Error::other)?
                            .unwrap_or(text.len()..text.len()),
                    );
                }
            }
            let inverse = active.as_ref().is_some_and(|r| r.contains(&offset));
            if inverse {
                line.extend_from_slice(b"\x1b[7m");
            }
            line.extend_from_slice(part);
            if inverse {
                line.extend_from_slice(b"\x1b[27m");
            }
            cell += cols;
            offset += bytes.len();
        }
        if link {
            line.extend_from_slice(b"\x1b]8;;\x1b\\");
        }
        if colored {
            line.extend_from_slice(b"\x1b[m");
        }
        rows.push(line);
        Ok(rows)
    }

    pub fn page(&self, src: &mut Source, top: Position, limit: usize) -> io::Result<Page> {
        let mut rows = Vec::new();
        let mut next = top;
        let mut blank = self.opt.squeeze && src.blank_before(top.byte)?;
        let mut pause = false;
        let mut n = if self.opt.number {
            src.number(top.byte)?
        } else {
            None
        };
        while next.byte < src.len && rows.len() < limit {
            let end = src.next(next.byte, !self.opt.chop && !self.opt.logical)?;
            // Do not allocate the invisible suffix of a chopped line.
            let visible = if self.opt.chop {
                let window = next.byte.saturating_add(self.shift).min(end);
                src.next(window, true)?.min(end)
            } else {
                end
            };
            let text = src.text(next.byte, visible)?;
            if !(self.opt.squeeze && blank && text.is_empty()) {
                let lines = self.render(&text, n)?;
                let skip = next.row.min(lines.len() - 1);
                let take = (limit - rows.len()).min(lines.len() - skip);
                let split = skip + take < lines.len();
                rows.extend(lines.into_iter().skip(skip).take(take));
                if split {
                    next.row = skip + take;
                    break;
                }
                blank = text.is_empty();
                pause = self.opt.more && !self.opt.no_pause && text.contains(&b'\x0c');
            }
            next = Position::at(end);
            n = n.map(|n| n + 1);
            if pause {
                break;
            }
        }
        Ok(Page {
            rows,
            next,
            end: src.eof && next.byte >= src.len,
            pause,
        })
    }

    pub fn back(
        &self,
        src: &mut Source,
        mut pos: Position,
        mut count: usize,
    ) -> io::Result<Position> {
        while count > pos.row && pos.byte > 0 {
            count -= pos.row;
            let start = src.prev(pos.byte, !self.opt.logical)?;
            let text = src.text(start, pos.byte)?;
            let number = if self.opt.number {
                src.number(start)?
            } else {
                None
            };
            pos = Position {
                byte: start,
                row: self.render(&text, number)?.len(),
            };
        }
        pos.row = pos.row.saturating_sub(count);
        Ok(pos)
    }

    pub fn last(&self, src: &mut Source) -> io::Result<Position> {
        self.back(src, Position::at(src.len), self.height)
    }
}
