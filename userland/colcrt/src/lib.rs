//! Place glyphs on half-line rows. The compact layout keeps an initial
//! baseline for a leading underline and drops unused rows between glyphs.
use bu_bytes::ByteSlice;
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    process::ExitCode,
};

fn filter(input: &[u8], all: bool, hide: bool, out: &mut dyn Write) -> io::Result<()> {
    let mut rows: Vec<Vec<&[u8]>> = vec![vec![], vec![]];
    let (mut y, mut x) = (1usize, 0usize);
    let mut units = input.unit_indices();
    while let Some((i, u)) = units.next() {
        let mut glyph = &input[i..i + u.width()];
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
                if let Some((j, _)) = units.next() {
                    match input[j] {
                        b'7' => y = y.saturating_sub(2),
                        b'8' => y = y.saturating_sub(1),
                        b'9' => y += 1,
                        _ => (),
                    }
                }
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
            line.resize(x + 1, b" ")
        }
        line[x] = match (line[x], glyph) {
            (b"|", b"-") | (b"-", b"|") => b"+",
            (b" ", v) => v,
            (old, _) => old,
        };
        x += 1;
    }
    // The last half-line is reserved for underlining at end of input.
    let end = if input.is_empty() {
        1
    } else if input.ends_with(b"\n") {
        y
    } else {
        y + 1
    };
    if end > 1
        && end <= rows.len()
        && end % 2 == 1
        && rows[end - 1]
            .iter()
            .any(|&c| c != b" " && c != b"-" && c != b"+")
    {
        rows[end - 1].clear();
    }
    rows.resize(end, vec![]);
    for (index, mut line) in rows.into_iter().enumerate() {
        while line.last().is_some_and(|&c| c == b" ") {
            line.pop();
        }
        if line.is_empty() && !all && index != 1 {
            continue;
        }
        for glyph in line {
            out.write_all(glyph)?
        }
        writeln!(out)?;
    }
    Ok(())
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
                b"-h" | b"--help" => {
                    return writeln!(
                        io::stdout(),
                        "Usage: colcrt [-2] [-] [file ...]
Show half-line text on separate rows. Use - to omit underlining and -2 to retain empty rows."
                    )
                }
                b"-V" | b"--version" => {
                    return writeln!(io::stdout(), "colcrt {}", env!("CARGO_PKG_VERSION"))
                }
                b"--" => {
                    operands = true;
                    continue;
                }
                [b'-', ..] => return Err(io::Error::other("unknown option")),
                _ => (),
            }
        }
        files.push(a)
    }
    let mut out = io::stdout().lock();
    if files.is_empty() {
        let mut data = vec![];
        io::stdin().read_to_end(&mut data)?;
        filter(&data, all, hide, &mut out)?
    }
    for file in files {
        filter(&std::fs::read(file)?, all, hide, &mut out)?
    }
    out.flush()
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    if let Err(e) = run(argv) {
        eprintln!("colcrt: {e}");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
