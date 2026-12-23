//! Terminal output: rows of characters, with bold, underlining, and color as
//! ECMA-48 sequences or as overstrikes.
use super::{layout::Style, Font, Settings};
use std::rc::Rc;

#[derive(Clone, Debug)]
pub(crate) struct Cell {
    pub row: i64,
    pub column: i64,
    pub text: Rc<str>,
    pub style: Style,
    /// The text is a hyperlink's control sequence, which takes no room.
    pub link: bool,
}

struct Line<'a> {
    out: String,
    column: i64,
    style: Style,
    settings: &'a Settings,
}

impl Line<'_> {
    /// Change to a cell's style, underlining first and bold last.
    fn restyle(&mut self, style: Style) {
        if self.settings.overstrike || style == self.style {
            return;
        }
        for (new, old, base) in [
            (style.color, self.style.color, 30),
            (style.fill, self.style.fill, 40),
        ] {
            if new == old {
                continue;
            }
            match new {
                Some(color) => self.out += &format!("\x1b[{}m", base + color),
                None => {
                    self.out += "\x1b[0m";
                    let rest = Style {
                        font: Font::ROMAN,
                        color: style.color.filter(|_| base == 40),
                        fill: None,
                    };
                    if let Some(color) = rest.color {
                        self.out += &format!("\x1b[{}m", 30 + color);
                    }
                    self.style = rest;
                }
            }
        }
        if style.font.italic != self.style.font.italic {
            self.out += match (style.font.italic, self.settings.slanted) {
                (true, false) => "\x1b[4m",
                (false, false) => "\x1b[24m",
                (true, true) => "\x1b[3m",
                (false, true) => "\x1b[23m",
            };
        }
        if style.font.bold != self.style.font.bold {
            self.out += if style.font.bold {
                "\x1b[1m"
            } else {
                "\x1b[22m"
            };
        }
        self.style = style;
    }

    fn go(&mut self, column: i64) {
        if column < self.column {
            let back = (self.column - column) as usize;
            self.out.extend(std::iter::repeat_n('\x08', back));
        } else if column > self.column {
            // Spaces are not underlined, but may keep the other attributes.
            if self.style.font.italic || self.style.fill.is_some() {
                let mut style = self.style;
                style.font.italic = false;
                style.fill = None;
                self.restyle(style);
            }
            if self.settings.tabs {
                while self.column < column {
                    let stop = self.column / 8 * 8 + 8;
                    if stop > column {
                        break;
                    }
                    self.out.push('\t');
                    self.column = stop;
                }
            }
            let gap = (column - self.column) as usize;
            self.out.extend(std::iter::repeat_n(' ', gap));
        }
        self.column = column;
    }

    fn put(&mut self, cell: &Cell) {
        self.go(cell.column);
        self.restyle(cell.style);
        if cell.link {
            self.out += &cell.text;
            return;
        }
        let Font { bold, italic } = cell.style.font;
        for c in cell.text.chars() {
            if c == '\x08' {
                self.out.push(c);
                self.column -= 1;
                continue;
            }
            let columns = i64::from(bu_locale::wcwidth(c).max(0));
            if self.settings.overstrike && columns > 0 {
                let back = std::iter::repeat_n('\x08', columns as usize);
                if italic {
                    self.out.extend(std::iter::repeat_n('_', columns as usize));
                    self.out.extend(back.clone());
                }
                if bold && c != ' ' {
                    self.out.push(c);
                    self.out.extend(back);
                }
            }
            self.out.push(c);
            self.column += columns;
        }
    }
}

/// Print a page of `rows` rows. The cells are in order.
pub(crate) fn render(cells: &[Cell], rows: i64, settings: &Settings, out: &mut Vec<u8>) {
    let mut cells = cells.iter().peekable();
    for row in 1..=rows {
        let mut line = Line {
            out: String::new(),
            column: 0,
            style: Style::default(),
            settings,
        };
        while let Some(cell) = cells.next_if(|c| c.row == row) {
            line.put(cell);
        }
        if line.style != Style::default() {
            line.out += "\x1b[0m";
        }
        line.out.push('\n');
        if settings.device == super::Device::Latin1 {
            out.extend(line.out.chars().map(|c| u8::try_from(c).unwrap_or(b'?')));
        } else {
            out.extend_from_slice(line.out.as_bytes());
        }
    }
}
