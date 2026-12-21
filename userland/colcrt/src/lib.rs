//! Place glyphs on half-line rows. The compact layout keeps an initial
//! baseline for a leading underline and drops unused rows between glyphs.
#![forbid(unsafe_code)]
use bu_bytes::ByteSlice;
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    process::ExitCode,
};

type Row = Vec<Vec<u8>>;
fn emit(
    rows: impl Iterator<Item = Row>,
    base: usize,
    all: bool,
    out: &mut dyn Write,
) -> io::Result<()> {
    for (index, mut line) in rows.enumerate() {
        while line.last().is_some_and(|c| c == b" ") {
            line.pop();
        }
        if line.is_empty() && !all && base + index != 1 {
            continue;
        }
        for glyph in line {
            out.write_all(&glyph)?
        }
        writeln!(out)?;
    }
    Ok(())
}
fn filter(mut reader: impl Read, all: bool, hide: bool, out: &mut dyn Write) -> io::Result<()> {
    let mut rows: Vec<Row> = vec![vec![], vec![]];
    let (mut y, mut x, mut base) = (1usize, 0usize, 0usize);
    let mut input = [0u8; 8192];
    let mut kept = 0;
    let mut last = None;
    let mut escape = false;
    loop {
        let n = reader.read(&mut input[kept..])?;
        let len = kept + n;
        let mut i = 0;
        while i < len {
            // Leave a possible partial scalar for the next read.
            if n != 0 && input[i] >= 0xc2 && len - i < 4 {
                break;
            }
            let width = input[i..len].units().next().unwrap().width();
            let mut glyph = &input[i..i + width];
            i += width;
            last = Some(glyph[0]);
            // Keep the most recent page available for reverse line feeds.
            if y >= 256 {
                rows.resize_with(rows.len().max(128), Vec::new);
                emit(rows.drain(..128), base, all, out)?;
                base += 128;
                y -= 128;
            }
            if std::mem::take(&mut escape) {
                match glyph {
                    b"7" => y = y.saturating_sub(2),
                    b"8" => y = y.saturating_sub(1),
                    b"9" => y += 1,
                    _ => (),
                }
                continue;
            }
            match glyph {
                b"\n" => {
                    y += 2;
                    x = 0;
                    continue;
                }
                b"\r" => {
                    x = 0;
                    continue;
                }
                b"\t" => {
                    x = (x / 8 + 1) * 8;
                    continue;
                }
                b"\x08" => continue,
                b"\x1b" => {
                    escape = true;
                    continue;
                }
                _ => (),
            }
            if x >= 132 {
                continue;
            }
            let mut row = y;
            if glyph == b"_" {
                if hide {
                    x += 1;
                    continue;
                }
                glyph = b"-";
                row += 1;
            }
            if rows.len() <= row {
                rows.resize(row + 1, vec![]);
            }
            let line = &mut rows[row];
            if line.len() <= x {
                line.resize(x + 1, b" ".to_vec())
            }
            line[x] = match (line[x].as_slice(), glyph) {
                (b"|", b"-") | (b"-", b"|") => b"+".to_vec(),
                (b" ", v) => v.to_vec(),
                _ => {
                    x += 1;
                    continue;
                }
            };
            x += 1;
        }
        if n == 0 {
            break;
        }
        input.copy_within(i..len, 0);
        kept = len - i;
    }
    // The last half-line is reserved for underlining at end of input.
    let end = if last.is_none() {
        1
    } else if last == Some(10) {
        y
    } else {
        y + 1
    };
    if end > 1
        && end <= rows.len()
        && end % 2 == 1
        && rows[end - 1]
            .iter()
            .any(|c| c != b" " && c != b"-" && c != b"+")
    {
        rows[end - 1].clear();
    }
    rows.resize(end, vec![]);
    emit(rows.into_iter(), base, all, out)
}
fn run(argv: impl Iterator<Item = OsString>) -> io::Result<()> {
    bu_sys::default_sigpipe()?;
    let (mut all, mut hide, mut operands) = (false, false, false);
    let mut files = vec![];
    for a in argv.skip(1) {
        if !operands {
            match a.as_encoded_bytes() {
                b"-2" | b"--half-lines" => {
                    all = true;
                    continue;
                }
                b"-" | b"--no-underlining" => {
                    hide = true;
                    continue;
                }
                b"-h" | b"--help" => return help(),
                b"-V" | b"--version" => return version(),
                b"--" => {
                    operands = true;
                    continue;
                }
                [b'-', b'-', ..] => {
                    return Err(usage(&[
                        b"unrecognized option '",
                        a.as_encoded_bytes(),
                        b"'",
                    ]))
                }
                [b'-', flags @ ..] => {
                    // Grouped short options, as getopt reads them.
                    if let Some(&bad) = flags.iter().find(|f| !b"2hV".contains(f)) {
                        return Err(usage(&[b"invalid option -- '", &[bad], b"'"]));
                    }
                    for flag in flags {
                        match flag {
                            b'2' => all = true,
                            b'h' => return help(),
                            _ => return version(),
                        }
                    }
                    continue;
                }
                _ => (),
            }
        }
        files.push(a)
    }
    let mut out = io::stdout().lock();
    if files.is_empty() {
        filter(io::stdin().lock(), all, hide, &mut out)?
    }
    for file in files {
        let input = std::fs::File::open(&file).map_err(|e| {
            Failure(
                [
                    b"cannot open ",
                    file.as_encoded_bytes(),
                    b": ",
                    bu_diag::file_error(&e).as_bytes(),
                ]
                .concat(),
            )
        });
        filter(input.map_err(io::Error::other)?, all, hide, &mut out)?
    }
    out.flush()
}
fn help() -> io::Result<()> {
    writeln!(
        io::stdout(),
        "Usage: colcrt [-2] [-] [file ...]
Show half-line text on separate rows. Use - to omit underlining and -2 to retain empty rows."
    )
}
fn version() -> io::Result<()> {
    writeln!(
        io::stdout(),
        "{}",
        bu_diag::version_line("colcrt", env!("CARGO_PKG_VERSION"))
    )
}
/// A diagnostic in the operand's own bytes, which need not be UTF-8.
#[derive(Debug)]
struct Failure(Vec<u8>);
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.diagnostic())
    }
}
impl std::error::Error for Failure {}
fn usage(pieces: &[&[u8]]) -> io::Error {
    let mut text = pieces.concat();
    text.extend_from_slice(b"\nTry 'colcrt --help' for more information.");
    io::Error::other(Failure(text))
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    if let Err(e) = run(argv) {
        let mut err = io::stderr().lock();
        let _ = err.write_all(b"colcrt: ");
        let _ = match e
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<Failure>())
        {
            Some(Failure(bytes)) => err.write_all(bytes),
            None => write!(err, "{}", bu_diag::file_error(&e)),
        };
        let _ = err.write_all(b"\n");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
