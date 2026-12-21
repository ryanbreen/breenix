//! col(1) — reorder lines after reverse cursor motion.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = r#"Usage: col [OPTION]...
Read standard input and write rows in forward order, preserving overstrikes.
  -b, --no-backspaces  Keep only the last glyph at each position.
  -x, --spaces  Fill gaps with spaces.
  -h, --tabs  Use tabs where possible.
  -f, --fine  Retain half-line positions.
  -l, --lines N  Buffer at least N lines for reverse motion.
  -p, --pass  Preserve unrecognized control sequences.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("no-backspaces", Some('b'), Arg::Flag),
    Spec::new("spaces", Some('x'), Arg::Flag),
    Spec::new("tabs", Some('h'), Arg::Flag),
    Spec::new("fine", Some('f'), Arg::Flag),
    Spec::new("lines", Some('l'), Arg::Required),
    Spec::new("pass", Some('p'), Arg::Flag),
    Spec::new("help", Some('H'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("col");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }

    let mut page = Page::default();
    let mut fine = false;
    let mut pass = false;
    let mut last = false;
    let mut limit = 256;
    for o in parsed.options {
        match o.name {
            "no-backspaces" => last = true,
            "fine" => fine = true,
            "tabs" => page.spaces = false,
            "spaces" => page.spaces = true,
            "pass" => pass = true,
            "lines" => {
                let value = o.value.unwrap();
                let Some(n) = value
                    .to_str()
                    .and_then(|s| s.parse::<i32>().ok())
                    .filter(|n| *n > 0)
                else {
                    // The value keeps its bytes, as the reference prints them.
                    use std::os::unix::ffi::OsStrExt;
                    let mut err = std::io::stderr().lock();
                    let _ = err
                        .write_all(b"col: bad -l argument: '")
                        .and_then(|_| err.write_all(value.as_bytes()))
                        .and_then(|_| err.write_all(b"'\n"));
                    return ExitCode::FAILURE;
                };
                limit = i64::from(n) * 2;
            }
            _ => {}
        }
    }
    if !parsed.operands.is_empty() {
        return diag.usage("bad usage", 1);
    }
    diag.finish(
        bu_io::stdout(|out| {
            let mut input = bu_io::stdin()?;
            let mut data = Vec::new();
            let (mut y, mut x, mut top) = (0i64, 0usize, 0i64);
            let mut alt = false;
            while input.read_until(b'\n', &mut data)? != 0 {
                {
                    let mut units = data.unit_indices();
                    while let Some((i, u)) = units.next() {
                        let mut bytes = &data[i..i + u.width()];
                        match u.scalar() {
                            Some('\n') => {
                                y += 2;
                                x = 0;
                            }
                            Some('\r') => x = 0,
                            Some('\x0b') => y -= 2,
                            Some('\t') => x += 8 - x % 8,
                            Some(' ') => x += 1,
                            Some('\x08') => x = x.saturating_sub(1),
                            Some('\x0e') => alt = true,
                            Some('\x0f') => alt = false,
                            c => {
                                if c == Some('\x1b') {
                                    let Some((j, next)) = units.next() else { break };
                                    match next.scalar() {
                                        Some('\x07') => {
                                            y -= 2;
                                            continue;
                                        }
                                        Some('\x08') => {
                                            y -= 1;
                                            continue;
                                        }
                                        Some('\t') => {
                                            y += 1;
                                            continue;
                                        }
                                        _ if pass => bytes = &data[i..j + next.width()],
                                        _ => continue,
                                    }
                                } else if !pass && c.is_some_and(char::is_control) {
                                    continue;
                                }
                                let row = if fine { y } else { y + (y & 1) };
                                let width = bu_screen::columns(bytes);
                                let line = page.rows.entry(row).or_default();
                                if width == 0 {
                                    if let Some((_, prev)) = line.range_mut(..=x).next_back() {
                                        prev.bytes.extend_from_slice(bytes);
                                        continue;
                                    }
                                }
                                let cell = line.entry(x).or_default();
                                if last {
                                    cell.bytes.clear();
                                } else if !cell.bytes.is_empty() {
                                    cell.bytes.extend(std::iter::repeat_n(8, cell.width));
                                }
                                if cell.alt != alt {
                                    cell.bytes.push(if alt { 14 } else { 15 });
                                    cell.alt = alt;
                                }
                                cell.bytes.extend_from_slice(bytes);
                                cell.width = width;
                                x += width;
                            }
                        }
                        top = top.max(y);
                    }
                }
                data.clear();
                page.flush(out, top - limit)?;
            }
            page.flush(out, i64::MAX)?;
            let end = top.max(page.y.unwrap_or(0) + if page.y.is_some() { 1 } else { 0 });
            page.advance(out, end + (end & 1), false)
        }),
        0,
    )
}
use bu_bytes::ByteSlice;
use std::{
    collections::BTreeMap,
    io::{self, Write},
};
#[derive(Default)]
struct Cell {
    bytes: Vec<u8>,
    width: usize,
    alt: bool,
}
#[derive(Default)]
struct Page {
    rows: BTreeMap<i64, BTreeMap<usize, Cell>>,
    spaces: bool,
    y: Option<i64>,
}
impl Page {
    fn advance(&mut self, out: &mut impl Write, row: i64, printing: bool) -> io::Result<()> {
        let distance = row - self.y.unwrap_or(row.min(0));
        if distance > 0 {
            bu_io::pad(out, b'\n', (distance / 2) as usize)?;
            if distance % 2 == 1 {
                out.write_all(b"\x1b9")?;
                if printing {
                    out.write_all(b"\r")?;
                }
            }
        }
        self.y = Some(row);
        Ok(())
    }
    fn flush(&mut self, out: &mut impl Write, before: i64) -> io::Result<()> {
        while self
            .rows
            .first_key_value()
            .is_some_and(|(&y, _)| y < before)
        {
            let (y, line) = self.rows.pop_first().unwrap();
            self.advance(out, y, true)?;
            let mut column = 0;
            for (at, cell) in line {
                if at < column {
                    continue;
                }
                while !self.spaces && at - column > 1 && column / 8 < at / 8 {
                    out.write_all(b"\t")?;
                    column += 8 - column % 8;
                }
                bu_io::pad(out, b' ', at - column)?;
                out.write_all(&cell.bytes)?;
                if cell.alt {
                    out.write_all(&[15])?;
                }
                column = at + cell.width;
            }
        }
        Ok(())
    }
}
