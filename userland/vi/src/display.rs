//! Horizontal scrolling keeps a long line and its cursor together.
//! Number field and ruler placement follow the vi and view captures.
use crate::{edit::Visual, motion::Pos};
use bu_bytes::{ByteSlice, Unit};
use std::io::Write;

// POSIX.1-2024 ex, tabstop and list. Keep status and prompts independent
// of the representation selected for buffer lines.
#[derive(Clone, Copy)]
pub(crate) struct Columns {
    tabstop: usize,
    list: bool,
}
const PLAIN: Columns = Columns {
    tabstop: 8,
    list: false,
};

// POSIX ex Print (l) and the visual ^I convention described under
// wrapmargin. Other ASCII controls use a backslash and three octal digits.
fn list_escape(c: char) -> Option<&'static [u8]> {
    Some(match c {
        '\t' => b"^I",
        '\x07' => br"\a",
        '\x08' => br"\b",
        '\x0b' => br"\v",
        '\x0c' => br"\f",
        '\r' => br"\r",
        '\n' => br"\n",
        '$' => br"\$",
        '\\' => br"\\",
        _ => return None,
    })
}

impl Columns {
    fn cells(self, unit: Unit, col: usize) -> usize {
        match unit {
            Unit::Invalid(_) => 1,
            Unit::Scalar('\t') if !self.list => self.tabstop - col % self.tabstop,
            Unit::Scalar(c) if self.list && list_escape(c).is_some() => 2,
            Unit::Scalar(c) if self.list && c.is_ascii_control() => 4,
            Unit::Scalar(c) if c.is_ascii_control() => 2,
            Unit::Scalar(c) => bu_locale::wcwidth(c).max(0) as usize,
        }
    }
    fn width(self, line: &[u8]) -> usize {
        line.units()
            .fold(0usize, |col, u| col.saturating_add(self.cells(u, col)))
    }
    // POSIX vi, display cursor column. Command mode rests on the final cell.
    pub(crate) fn column(self, line: &[u8], offset: usize) -> usize {
        let start = self.width(&line[..offset]);
        let span = line[offset..]
            .units()
            .next()
            .map_or(1, |u| self.cells(u, start));
        start.saturating_add(span.saturating_sub(1))
    }
    pub(crate) fn at_column(self, line: &[u8], goal: usize) -> usize {
        let mut col: usize = 0;
        for (i, unit) in line.unit_indices() {
            col = col.saturating_add(self.cells(unit, col));
            if col > goal {
                return i;
            }
        }
        crate::motion::prev(line, line.len())
    }
    fn render(
        self,
        out: &mut Vec<u8>,
        line: &[u8],
        left: usize,
        cols: usize,
        mark: impl Fn(usize) -> bool,
    ) {
        let mut col: usize = 0;
        let mut highlight = false;
        let right = left.saturating_add(cols);
        for (i, u) in line.unit_indices() {
            let n = self.cells(u, col);
            let end = col.saturating_add(n);
            if end > right {
                if matches!(u, Unit::Scalar('\t')) && !self.list {
                    out.resize(out.len() + right.saturating_sub(col.max(left)), b' ');
                }
                col = end;
                break;
            }
            if col < left {
                col = end;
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
                Unit::Scalar('\t') if !self.list => out.resize(out.len() + n, b' '),
                Unit::Scalar(c) if self.list => {
                    if let Some(escape) = list_escape(c) {
                        out.extend_from_slice(escape);
                    } else if c.is_ascii_control() {
                        let _ = write!(out, "\\{:03o}", c as u8);
                    } else {
                        out.extend_from_slice(&line[i..i + u.width()]);
                    }
                }
                // ASCII caret notation.
                Unit::Scalar(c) if c.is_ascii_control() => out.extend([b'^', c as u8 ^ 0x40]),
                _ => out.extend_from_slice(&line[i..i + u.width()]),
            }
            col = end;
        }
        if highlight {
            out.extend_from_slice(b"\x1b[27m")
        }
        if self.list && (left..right).contains(&col) {
            out.push(b'$');
        }
    }
}

impl Visual {
    pub(crate) fn columns(&self) -> Columns {
        let tabstop = self.editor.num("tabstop");
        Columns {
            tabstop: if tabstop == 0 { PLAIN.tabstop } else { tabstop },
            list: self.editor.flag("list"),
        }
    }
    pub fn frame(
        &mut self,
        rows: usize,
        cols: usize,
        window: Option<usize>,
    ) -> (Vec<Vec<u8>>, usize, usize) {
        let rows = rows.max(1);
        let cols = cols.max(1);
        self.cols = cols;
        let columns = self.columns();
        let configured = self.editor.num("window");
        let window = if self.editor.open_mode() {
            1
        } else if configured == 0 {
            window.unwrap_or(rows)
        } else {
            configured
        };
        let height = rows.saturating_sub(1).min(window).max(1);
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
        let x = columns.width(&line[..self.pos.col]);
        let available = cols - number;
        let cursor_width = line[self.pos.col..]
            .units()
            .next()
            .map_or(1, |u| columns.cells(u, x).max(1));
        let last = x.saturating_add(cursor_width - 1);
        let cursor_x = if self.inserting { x } else { last };
        let left = last.saturating_sub(available - 1).min(cursor_x);
        let mut cursor = (self.pos.row - self.top + 1, number + (cursor_x - left) + 1);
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
            if text.is_empty() && selected(0) && !columns.list {
                out.extend_from_slice(b"\x1b[7m \x1b[27m")
            }
            columns.render(out, text, left, available, selected);
        }
        let status = &mut lines[rows - 1];
        if let Some(c) = self.asking {
            status.clear();
            let column = self.prompt.column() + 1;
            let shift = (column + 1).saturating_sub(cols);
            let mut text = vec![c];
            text.extend_from_slice(self.prompt.line());
            PLAIN.render(status, &text, shift, cols, |_| false);
            cursor = (rows, column - shift + 1);
        } else if rows > 1 {
            let show = self.editor.flag("showmode");
            let msg: &[u8] = if !self.message.is_empty() {
                &self.message
            } else if show && self.inserting {
                b"-- INSERT --"
            } else if show && matches!(self.anchor, Some((_, true))) {
                b"-- VISUAL LINE --"
            } else if show && self.anchor.is_some() {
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
            PLAIN.render(status, msg, 0, cols, |_| false);
            // view/suite readonly: reserve 18 columns for position and progress.
            let used = PLAIN.width(status);
            if used + 18 < cols {
                status.resize(status.len() + cols - 18 - used, b' ');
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
        if let Some(pos) = self.show_match.take() {
            if (self.top..self.top + height).contains(&pos.row) {
                let col = columns.column(self.line(pos.row), pos.col);
                if (left..left + available).contains(&col) {
                    cursor = (pos.row - self.top + 1, number + col - left + 1);
                }
            }
        }
        (lines, cursor.0, cursor.1)
    }
}
