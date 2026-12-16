//! Horizontal scrolling keeps a long line and its cursor together.
//! Number field and ruler placement follow the vi and view captures.
use crate::{edit::Visual, motion::Pos};
use bu_bytes::{ByteSlice, Unit};
use std::io::Write;

// POSIX ex tabstop default. ASCII controls use caret notation.
fn cells(unit: Unit, col: usize) -> usize {
    match unit {
        Unit::Invalid(_) => 1,
        Unit::Scalar('\t') => 8 - col % 8,
        Unit::Scalar(c) if c.is_ascii_control() => 2,
        Unit::Scalar(c) => bu_locale::wcwidth(c).max(0) as usize,
    }
}
pub fn width(line: &[u8]) -> usize {
    line.units().fold(0, |col, u| col + cells(u, col))
}
pub fn at_column(line: &[u8], goal: usize) -> usize {
    let mut col = 0;
    for (i, unit) in line.unit_indices() {
        col += cells(unit, col);
        if col > goal {
            return i;
        }
    }
    line.len()
}
fn render(out: &mut Vec<u8>, line: &[u8], left: usize, cols: usize, mark: impl Fn(usize) -> bool) {
    let mut col = 0;
    let mut highlight = false;
    for (i, u) in line.unit_indices() {
        let n = cells(u, col);
        if col + n > left + cols {
            break;
        }
        if col < left {
            col += n;
            if col > left {
                out.resize(out.len() + col - left, b' ')
            }
            continue;
        }
        if highlight != mark(i) {
            highlight = !highlight;
            // ECMA-48 SGR negative image and its cancellation.
            out.extend_from_slice(if highlight { b"\x1b[7m" } else { b"\x1b[27m" });
        }
        match u {
            Unit::Scalar('\t') => out.resize(out.len() + n, b' '),
            Unit::Scalar(c) if c.is_ascii_control() => out.extend([b'^', c as u8 ^ 0x40]),
            _ => out.extend_from_slice(&line[i..i + u.width()]),
        }
        col += n;
    }
    if highlight {
        out.extend_from_slice(b"\x1b[27m")
    }
}

impl Visual {
    pub fn frame(
        &mut self,
        rows: usize,
        cols: usize,
        window: Option<usize>,
    ) -> (Vec<Vec<u8>>, usize, usize) {
        let height = rows.saturating_sub(1).min(window.unwrap_or(rows)).max(1);
        self.height = height;
        self.top = self
            .top
            .min(self.pos.row)
            .max((self.pos.row + 1).saturating_sub(height))
            .max(1);
        let number = if self.editor.numbered() {
            (self.end().to_string().len().max(3) + 1).min(cols - 1)
        } else {
            0
        };
        let line = self.line(self.pos.row);
        let x = width(&line[..self.pos.col]);
        let available = cols - number;
        let cursor_width = line[self.pos.col..]
            .units()
            .next()
            .map_or(1, |u| cells(u, x).max(1));
        let left = (x + cursor_width.min(available)).saturating_sub(available);
        let mut cursor = (self.pos.row - self.top + 1, number + x - left + 1);
        let mut lines = vec![Vec::new(); rows];
        for (i, out) in lines.iter_mut().take(height).enumerate() {
            let row = self.top + i;
            if row > self.end() {
                out.push(b'~');
                continue;
            }
            if number > 0 {
                let num = format!("{row:>w$} ", w = number - 1);
                out.extend_from_slice(&num.as_bytes()[num.len() - number..]);
            }
            let text = self.line(row);
            let selected = |col| {
                self.anchor.is_some_and(|(a, whole)| {
                    let (start, end) = (a.min(self.pos), a.max(self.pos));
                    if whole {
                        (start.row..=end.row).contains(&row)
                    } else {
                        (start..=end).contains(&Pos::new(row, col))
                    }
                })
            };
            if text.is_empty() && selected(0) {
                out.extend_from_slice(b"\x1b[7m \x1b[27m")
            }
            render(out, text, left, available, selected);
        }
        let status = &mut lines[rows - 1];
        if let Some(c) = self.asking {
            status.clear();
            let column = self.prompt.column() + 1;
            let shift = (column + 1).saturating_sub(cols);
            let mut text = vec![c];
            text.extend_from_slice(self.prompt.line());
            render(status, &text, shift, cols, |_| false);
            cursor = (rows, column - shift + 1);
        } else if rows > 1 {
            let msg: &[u8] = if !self.message.is_empty() {
                &self.message
            } else if self.inserting {
                b"-- INSERT --"
            } else if let Some((_, true)) = self.anchor {
                b"-- VISUAL LINE --"
            } else if self.anchor.is_some() {
                b"-- VISUAL --"
            } else if self.editor.readonly() && self.editor.buffer.modified() {
                b"[Readonly] [Modified]"
            } else if self.editor.readonly() {
                b"[Readonly]"
            } else if self.editor.buffer.modified() {
                b"[Modified]"
            } else {
                b""
            };
            render(status, msg, 0, cols, |_| false);
            // view/suite readonly: reserve 18 columns for position and progress.
            if width(status) + 18 < cols {
                status.resize(status.len() + cols - 18 - width(status), b' ');
                let location = format!(
                    "{},{}",
                    self.pos.row,
                    line[..self.pos.col].units().count() + 1
                );
                let progress = if self.end() <= height {
                    "All".into()
                } else if self.top == 1 {
                    "Top".into()
                } else if self.top + height > self.end() {
                    "Bot".into()
                } else {
                    format!("{:2}%", 100 * (self.top - 1) / (self.end() - height))
                };
                let _ = write!(status, "{location:<14.14}{progress}");
            }
        }
        (lines, cursor.0, cursor.1)
    }
}
