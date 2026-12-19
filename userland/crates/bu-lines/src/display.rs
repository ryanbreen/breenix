//! Drawing of one line after a prompt. It wraps at the edge of the terminal,
//! and it can start anywhere on the screen, so movement is relative.
use bu_locale::{units, wcwidth};

/// The text of one character and the columns it takes.
type Cell = (Vec<u8>, usize);

/// Show a control character as `^X` and any other byte that has no shape in
/// octal.
fn cell(c: char, text: &[u8]) -> Cell {
    match (text, wcwidth(c)) {
        (&[b @ (0..=31 | 127)], _) => (vec![b'^', b ^ 64], 2),
        (_, width @ 0..) if c != char::REPLACEMENT_CHARACTER || text.len() > 1 => {
            (text.to_vec(), width as usize)
        }
        _ => {
            let octal = text.iter().map(|b| format!("\\{b:03o}"));
            (octal.collect::<String>().into(), 4 * text.len())
        }
    }
}

/// The column after a prompt's last line, without its escape sequences.
fn prompt_width(prompt: &[u8]) -> usize {
    let start = prompt
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i + 1);
    let mut text = &prompt[start..];
    let mut width = 0;
    while let Some(&first) = text.first() {
        let len = match text {
            // ECMA-48 control sequences and control strings.
            [27, b'[', rest @ ..] => {
                let end = rest.iter().position(|b| (64..=126).contains(b));
                end.map_or(text.len(), |i| i + 3)
            }
            [27, b']', rest @ ..] => match rest.iter().position(|b| matches!(b, 7 | 27)) {
                Some(i) if rest[i] == 7 => i + 3,
                Some(i) => (i + 4).min(text.len()),
                None => text.len(),
            },
            [27, ..] => text.len().min(2),
            _ => {
                let end = text.iter().position(|&b| b == 27).unwrap_or(text.len());
                for (c, _) in units(&text[..end]) {
                    width = match c {
                        '\r' => 0,
                        '\t' => width / 8 * 8 + 8,
                        _ => width + wcwidth(c).max(0) as usize,
                    };
                }
                end.max(usize::from(first == 27))
            }
        };
        text = &text[len..];
    }
    width
}

/// What the terminal shows of a prompt and its line.
pub struct Display {
    rows: usize,
    columns: usize,
    /// The column where the line starts.
    start: usize,
    cells: Vec<Cell>,
    /// The cursor's row and column, with the start of the line in row 0.
    cursor: (usize, usize),
}

impl Display {
    /// Write a prompt at the left edge of the screen.
    pub fn new(prompt: &[u8], (rows, columns): (usize, usize), out: &mut Vec<u8>) -> Self {
        let columns = if columns == 0 { 80 } else { columns };
        let width = prompt_width(prompt);
        out.extend(prompt);
        if width > 0 && width % columns == 0 {
            out.extend(b" \r");
        }
        Self {
            rows: if rows == 0 { 24 } else { rows },
            columns,
            start: width % columns,
            cells: Vec::new(),
            cursor: (0, width % columns),
        }
    }

    pub fn size(&self) -> (usize, usize) {
        (self.rows, self.columns)
    }

    /// The place of each cell, and the place after the last one.
    fn places(&self, cells: &[Cell]) -> Vec<(usize, usize)> {
        let (mut row, mut column) = (0, self.start);
        let mut places = Vec::with_capacity(cells.len() + 1);
        for (_, width) in cells {
            if column + width > self.columns {
                (row, column) = (row + 1, 0);
            }
            places.push((row, column));
            column += width;
        }
        if column >= self.columns {
            (row, column) = (row + 1, 0);
        }
        places.push((row, column));
        places
    }

    fn move_to(&mut self, (row, column): (usize, usize), out: &mut Vec<u8>) {
        let (old_row, old_column) = self.cursor;
        let mut go = |count: usize, direction: char| {
            if count > 0 {
                out.extend(format!("\x1b[{count}{direction}").bytes());
            }
        };
        go(old_row.saturating_sub(row), 'A');
        go(row.saturating_sub(old_row), 'B');
        go(old_column.saturating_sub(column), 'D');
        go(column.saturating_sub(old_column), 'C');
        self.cursor = (row, column);
    }

    /// Show the line with the cursor at a byte offset. Only the part that
    /// changed is written.
    pub fn draw(&mut self, line: &[u8], cursor: usize, bytewise: bool, out: &mut Vec<u8>) {
        let mut cells: Vec<Cell> = if bytewise {
            let shown = |b: u8| if b < 128 { b.into() } else { '\u{fffd}' };
            line.iter().map(|&b| cell(shown(b), &[b])).collect()
        } else {
            units(line).map(|(c, text)| cell(c, text)).collect()
        };
        let mut index = if bytewise {
            cursor
        } else {
            units(&line[..cursor]).count()
        };
        for cell in cells.iter_mut().filter(|cell| cell.1 > self.columns) {
            *cell = (b"?".to_vec(), 1);
        }
        self.window(&mut cells, &mut index);
        let places = self.places(&cells);
        let pairs = self.cells.iter().zip(&cells);
        let mut same = pairs.take_while(|(old, new)| old == new).count();
        // A combining character joins the one before it.
        while same > 0 && cells.get(same).is_some_and(|cell| cell.1 == 0) {
            same -= 1;
        }
        let end = places[cells.len()];
        if same < cells.len() || same < self.cells.len() {
            self.move_to(places[same], out);
            for (i, (text, width)) in cells.iter().enumerate().skip(same) {
                let after = places[i].1 + width;
                out.extend(text);
                // A wide character that does not fit leaves blanks.
                if places[i + 1].0 > places[i].0 {
                    out.extend(std::iter::repeat_n(b' ', self.columns - after));
                }
            }
            if end.1 == 0 && same < cells.len() {
                // The terminal goes to the next row only with more text.
                out.extend(b" \r");
            }
            self.cursor = end;
            if self.cells.len() > same {
                out.extend(b"\x1b[J");
            }
            self.cells = cells;
        }
        self.move_to(places[index], out);
    }

    /// How many cells fit on the screen with the place after them.
    fn fit(&self, cells: &[Cell]) -> usize {
        let (mut row, mut column) = (0, self.start);
        for (i, (_, width)) in cells.iter().enumerate() {
            if column + width > self.columns {
                (row, column) = (row + 1, 0);
            }
            if row == self.rows {
                return i.saturating_sub(1);
            }
            column += width;
        }
        let full = column >= self.columns && row + 1 == self.rows;
        cells.len() - usize::from(full && !cells.is_empty())
    }

    /// Keep only the part around the cursor of a line that does not fit on
    /// the screen.
    fn window(&self, cells: &mut Vec<Cell>, index: &mut usize) {
        let mut first = 0;
        loop {
            let count = self.fit(&cells[first..]);
            let end = first + count;
            // The cell at the cursor shows too, if there is room for a cell.
            if *index < end || end == cells.len() || count == 0 {
                cells.truncate(end);
                break;
            }
            first = end;
        }
        cells.drain(..first);
        *index = (*index - first).min(cells.len());
    }

    /// Move the cursor after the line, which stays as it is.
    pub fn leave(&mut self, out: &mut Vec<u8>) {
        let end = self.places(&self.cells)[self.cells.len()];
        self.move_to(end, out);
    }

    /// Move the cursor to the row after the line.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        self.leave(out);
        if self.cursor.1 > 0 || self.cursor.0 == 0 {
            out.push(b'\n');
        }
    }

    /// Remove the line and the last row of its prompt from the screen.
    pub fn clear(&mut self, out: &mut Vec<u8>) {
        self.move_to((0, 0), out);
        out.extend(b"\x1b[J");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A terminal that knows only what `Display` writes.
    struct Screen {
        columns: usize,
        rows: Vec<Vec<char>>,
        row: usize,
        column: usize,
    }
    impl Screen {
        fn new(columns: usize) -> Self {
            Self {
                columns,
                rows: vec![vec![' '; columns]],
                row: 0,
                column: 0,
            }
        }
        fn write(&mut self, text: &mut Vec<u8>) {
            let text = String::from_utf8(std::mem::take(text)).unwrap();
            let mut rest = text.as_str();
            while let Some(c) = rest.chars().next() {
                rest = &rest[c.len_utf8()..];
                if c == '\x1b' {
                    let end = rest.find(|c: char| c.is_ascii_alphabetic()).unwrap();
                    let count = rest[1..end].parse().unwrap_or(1);
                    self.column = self.column.min(self.columns - 1);
                    match rest.as_bytes()[end] {
                        b'A' => self.row -= count,
                        b'B' => {
                            self.row += count;
                            assert!(self.row < self.rows.len(), "below the last row");
                        }
                        b'C' => self.column += count,
                        b'D' => self.column -= count,
                        b'J' => {
                            self.rows.truncate(self.row + 1);
                            self.rows[self.row][self.column..].fill(' ');
                        }
                        other => panic!("{}", other as char),
                    }
                    rest = &rest[end + 1..];
                    continue;
                }
                if c == '\r' {
                    self.column = 0;
                    continue;
                }
                let width = wcwidth(c) as usize;
                if c == '\n' || self.column + width > self.columns {
                    self.column = 0;
                    self.row += 1;
                    if self.row == self.rows.len() {
                        self.rows.push(vec![' '; self.columns]);
                    }
                }
                if c != '\n' {
                    self.rows[self.row][self.column..self.column + width].fill('+');
                    self.rows[self.row][self.column] = c;
                    self.column += width;
                }
            }
        }
        fn text(&self) -> Vec<String> {
            let line = |row: &Vec<char>| row.iter().collect::<String>().trim_end().to_owned();
            self.rows.iter().map(line).collect()
        }
    }

    /// A line with its cursor, and the rows and the cursor that it gives.
    type Case<'a> = (&'a str, usize, &'a [&'a str], (usize, usize));
    fn check(steps: &[Case]) {
        let (mut screen, mut out) = (Screen::new(8), Vec::new());
        let mut display = Display::new(b"\x1b]0;t\x07\x1b[1m$\x1b[m ", (6, 8), &mut out);
        // The test's screen has no styles.
        out = b"$ ".to_vec();
        for (line, cursor, rows, place) in steps {
            display.draw(line.as_bytes(), *cursor, false, &mut out);
            screen.write(&mut out);
            assert_eq!(screen.text(), *rows, "{line}");
            assert_eq!((screen.row, screen.column), *place, "{line}");
        }
        display.finish(&mut out);
        screen.write(&mut out);
        assert_eq!(screen.column, 0);
        assert_eq!(screen.rows.last().unwrap()[0], ' ');
    }

    #[test]
    fn wraps_and_shrinks() {
        check(&[
            ("abcde", 5, &["$ abcde"], (0, 7)),
            ("abcdef", 6, &["$ abcdef", ""], (1, 0)),
            ("abcdefgh", 1, &["$ abcdef", "gh"], (0, 3)),
            ("aXbcdefgh", 2, &["$ aXbcde", "fgh"], (0, 4)),
            ("ab", 2, &["$ ab"], (0, 4)),
        ]);
    }

    #[test]
    fn wide_and_control_characters() {
        check(&[
            ("abcde\u{4e00}f", 8, &["$ abcde", "\u{4e00}+f"], (1, 2)),
            ("a\tb", 2, &["$ a^Ib"], (0, 5)),
        ]);
        assert_eq!(cell('\u{fffd}', b"\xff"), (b"\\377".to_vec(), 4));
        assert_eq!(prompt_width(b"one\ntwo\t> "), 10);
    }

    #[test]
    fn small_screens_show_the_cursor() {
        let lines: [&[u8]; 4] = [
            b"a",
            b"\xff\xffb\xff",
            b"\x01\x02\x03",
            "\u{4e00}a".as_bytes(),
        ];
        for (rows, columns) in (1..5).flat_map(|rows| (1..9).map(move |columns| (rows, columns))) {
            for line in lines {
                let line = line.repeat(20);
                let mut out = Vec::new();
                let mut display = Display::new(b"> ", (rows, columns), &mut out);
                for cursor in
                    (0..=line.len()).filter(|&i| line.get(i).is_none_or(|b| b & 0xc0 != 0x80))
                {
                    display.draw(&line, cursor, false, &mut out);
                    let end = *display.places(&display.cells).last().unwrap();
                    let seen =
                        display.cursor.0 < rows && display.cursor.1 < columns && end.0 < rows;
                    assert!(
                        seen,
                        "{rows}x{columns} {cursor} {end:?} {:?}",
                        display.cursor
                    );
                }
            }
        }
    }

    #[test]
    fn long_line_shows_the_part_with_the_cursor() {
        let mut out = Vec::new();
        let mut display = Display::new(b"$ ", (3, 10), &mut out);
        let line = b"0123456789".repeat(20);
        for cursor in [0, 57, 199, 200] {
            display.draw(&line, cursor, false, &mut out);
            assert!(display.places(&display.cells).last().unwrap().0 < 3);
            assert!(display.cursor.0 < 3);
        }
    }
}
