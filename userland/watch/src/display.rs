use super::Options;
use bu_bytes::{ByteSlice, Unit};
use std::io::Write;

// One active value per rendition attribute, including indexed and RGB colors.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Style {
    attrs: [u8; 9],
    colors: [Option<[u8; 5]>; 2],
}
impl Style {
    fn apply(&mut self, args: &[u8]) {
        let mut codes = args.split(|&b| b == b';').map(|part| {
            if part.is_empty() {
                Some(0)
            } else {
                std::str::from_utf8(part).ok()?.parse::<u8>().ok()
            }
        });
        while let Some(code) = codes.next() {
            let Some(n) = code else { continue };
            match n {
                0 => *self = Self::default(),
                1..=9 => self.attrs[n as usize - 1] = n,
                22 => self.attrs[..2].fill(0),
                23..=29 => self.attrs[n as usize - 21] = 0,
                30..=37 | 90..=97 => self.colors[0] = Some([n, 0, 0, 0, 0]),
                40..=47 | 100..=107 => self.colors[1] = Some([n, 0, 0, 0, 0]),
                39 | 49 => self.colors[usize::from(n == 49)] = None,
                38 | 48 => {
                    let Some(Some(mode)) = codes.next() else {
                        break;
                    };
                    let mut color = [n, mode, 0, 0, 0];
                    let end = match mode {
                        2 => 5,
                        5 => 3,
                        _ => break,
                    };
                    for part in &mut color[2..end] {
                        let Some(Some(value)) = codes.next() else {
                            return;
                        };
                        *part = value;
                    }
                    self.colors[usize::from(n == 48)] = Some(color);
                }
                _ => {}
            }
        }
    }
    fn emit(self, out: &mut Vec<u8>) {
        for n in self.attrs.into_iter().filter(|&n| n != 0) {
            write!(out, "\x1b[{n}m").unwrap();
        }
        for [n, mode, a, b, c] in self.colors.into_iter().flatten() {
            match mode {
                2 => write!(out, "\x1b[{n};2;{a};{b};{c}m"),
                5 => write!(out, "\x1b[{n};5;{a}m"),
                _ => write!(out, "\x1b[{n}m"),
            }
            .unwrap();
        }
    }
}

#[derive(Default)]
struct Cell {
    text: Vec<u8>,
    style: Style,
}
type Frame = Vec<Vec<Cell>>;

// console_codes(4) CSI and SGR. Only numeric rendition sequences may
// reach the terminal. Never replay a command's cursor or erase requests.
fn escape(data: &[u8], style: &mut Style, color: bool) -> usize {
    if data.starts_with(b"\x1b(B") {
        return 3;
    }
    if data.starts_with(b"\x1b]") {
        return data
            .windows(2)
            .position(|p| p == b"\x1b\\" || p[0] == 7)
            .map_or(data.len(), |i| i + if data[i] == 7 { 1 } else { 2 });
    }
    if !data.starts_with(b"\x1b[") {
        return 1;
    }
    let Some(end) = data[2..]
        .iter()
        .position(|b| (0x40..=0x7e).contains(b))
        .map(|i| i + 2)
    else {
        return data.len();
    };
    let args = &data[2..end];
    if color && data[end] == b'm' && args.iter().all(|b| b.is_ascii_digit() || *b == b';') {
        style.apply(args);
    }
    end + 1
}

fn layout(mut data: &[u8], rows: usize, cols: usize, opts: &Options) -> Frame {
    let mut frame = Vec::new();
    let mut line: Vec<Cell> = Vec::new();
    let mut style = Style::default();
    let mut clipped = false;
    while !data.is_empty() && frame.len() < rows {
        if data[0] == 27 {
            let used = escape(data, &mut style, opts.color);
            data = &data[used..];
            continue;
        }
        let unit = data.units().next().unwrap();
        let (bytes, tail) = data.split_at(unit.width());
        data = tail;
        match unit {
            Unit::Scalar('\n') => {
                frame.push(std::mem::take(&mut line));
                clipped = false;
                continue;
            }
            _ if clipped => continue,
            Unit::Scalar('\t') => {
                // console_codes(4) default tab stops every eight columns.
                for _ in 0..(8 - line.len() % 8).min(cols - line.len()) {
                    line.push(Cell {
                        text: vec![b' '],
                        style,
                    });
                }
                continue;
            }
            Unit::Scalar(c) if c.is_control() => continue,
            _ => {}
        }
        let width = unit.scalar().map_or(1, bu_locale::wcwidth);
        if width < 0 {
            continue;
        }
        if width == 0 {
            if let Some(last) = line.iter_mut().rev().find(|c| !c.text.is_empty()) {
                last.text.extend_from_slice(bytes)
            }
            continue;
        }
        if line.len() + width as usize > cols {
            if opts.no_wrap {
                clipped = true;
                continue;
            }
            frame.push(std::mem::take(&mut line));
            if frame.len() >= rows || width as usize > cols {
                continue;
            }
        }
        line.push(Cell {
            text: bytes.to_vec(),
            style,
        });
        if width == 2 {
            line.push(Cell::default());
        }
    }
    if !line.is_empty() && frame.len() < rows {
        frame.push(line);
    }
    while frame.last().is_some_and(Vec::is_empty) {
        frame.pop();
    }
    frame
}

// xterm sgr0 and reverse video as captured for -d with bcapture --linux.
const RESET: &[u8] = b"\x1b(B\x1b[m";
fn render(line: &[Cell], marks: &[bool]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut style = Style::default();
    let mut reverse = false;
    for i in 0..line.len().max(marks.len()) {
        let cell = line.get(i);
        if cell.is_some_and(|c| c.text.is_empty()) {
            continue;
        }
        let next = cell.map_or_else(Style::default, |c| c.style);
        let mark = marks.get(i) == Some(&true);
        if style != next || reverse != mark {
            if reverse || style != Style::default() {
                bytes.extend_from_slice(RESET);
            }
            if mark {
                bytes.extend_from_slice(b"\x1b(B\x1b[0;7m");
            }
            next.emit(&mut bytes);
            style = next;
            reverse = mark;
        }
        bytes.extend_from_slice(cell.map_or(&b" "[..], |c| c.text.as_slice()));
    }
    if reverse {
        bytes.extend_from_slice(RESET);
    } else if style != Style::default() {
        if style.attrs == [0; 9] && style.colors[0].is_some() && style.colors[1].is_none() {
            bytes.extend_from_slice(b"\x1b[39m");
        } else {
            bytes.extend_from_slice(RESET);
        }
    }
    bytes
}

#[derive(Default)]
pub(crate) struct Display {
    previous: Option<Frame>,
    marks: Vec<Vec<bool>>,
}
impl Display {
    pub(crate) fn update(
        &mut self,
        data: &[u8],
        rows: usize,
        cols: usize,
        opts: &Options,
    ) -> (Vec<Vec<u8>>, bool) {
        let frame = layout(data, rows, cols, opts);
        let mut changed = false;
        if !opts.permanent {
            self.marks.clear();
        }
        if let Some(old) = &self.previous {
            let height = old.len().max(frame.len());
            if opts.differences {
                self.marks
                    .resize_with(height.max(self.marks.len()), Vec::new);
            }
            let blank = Cell {
                text: vec![b' '],
                ..Cell::default()
            };
            for y in 0..height {
                let a = old.get(y).map_or(&[][..], Vec::as_slice);
                let b = frame.get(y).map_or(&[][..], Vec::as_slice);
                for x in 0..a.len().max(b.len()) {
                    if a.get(x).unwrap_or(&blank).text != b.get(x).unwrap_or(&blank).text {
                        changed = true;
                        if opts.differences {
                            let marks = &mut self.marks[y];
                            if marks.len() <= x {
                                marks.resize(x + 1, false);
                            }
                            marks[x] = true;
                        }
                    }
                }
            }
        }
        let lines = (0..frame.len().max(self.marks.len()))
            .map(|y| {
                render(
                    frame.get(y).map_or(&[], Vec::as_slice),
                    self.marks.get(y).map_or(&[], Vec::as_slice),
                )
            })
            .collect();
        self.previous = Some(frame);
        (lines, changed)
    }
}
