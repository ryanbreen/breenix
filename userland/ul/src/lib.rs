//! ul(1) — render overstruck text for a terminal.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::process::ExitCode;
const HELP: &str = r#"Usage: ul [OPTION]... [FILE]...
Read files or standard input. Translate underscore overstrikes into
underlining and repeated letters into bold text for the selected terminal.
  -i, --indicated  Show emphasis on a separate line below the text.
  -t, -T, --terminal TYPE  Select a terminal description in place of TERM.
  --help  Show usage    --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("indicated", Some('i'), Arg::Flag),
    Spec::new("terminal", Some('t'), Arg::Required),
    Spec::new("term-type", Some('T'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("ul");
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

    let indicated = parsed.options.iter().any(|o| o.name == "indicated");
    let env = std::env::var_os("TERM").unwrap_or_else(|| "dumb".into());
    let given = parsed.options.iter().filter_map(|o| o.value).next_back();
    let named = given.unwrap_or(&env);
    let known = named.to_str().filter(|term| {
        bu_screen::entry(term).is_some()
            || matches!(
                *term,
                "vt220" | "vt102" | "rxvt" | "rxvt-unicode" | "cygwin" | "pcansi"
            )
    });
    let term = known.unwrap_or("dumb");
    // The reference warns only about a terminal named with -t, in the name's
    // own bytes. An unknown TERM quietly becomes dumb.
    if let (None, Some(given)) = (known, given) {
        report(&[
            b"terminal `",
            given.as_encoded_bytes(),
            b"' is not known, defaulting to `dumb'",
        ]);
    }
    let mut files = parsed.operands;
    if files.is_empty() {
        files.push(std::ffi::OsStr::new("-"));
    }
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        for file in files {
            let mut input = match bu_io::input(file) {
                Ok(f) => f,
                Err(e) => {
                    report(&[
                        b"cannot open ",
                        file.as_encoded_bytes(),
                        b": ",
                        bu_diag::file_error(&e).as_bytes(),
                    ]);
                    failed = true;
                    continue;
                }
            };
            let mut line = Vec::new();
            while input.read_until(b'\n', &mut line)? != 0 {
                render(out, &line, term, indicated)?;
                line.clear();
            }
        }
        Ok(())
    });
    diag.finish(result, failed.into())
}
/// Write `ul: ` and the pieces to stderr, keeping operand bytes as given.
fn report(pieces: &[&[u8]]) {
    let mut err = io::stderr().lock();
    let _ = err
        .write_all(b"ul: ")
        .and_then(|_| pieces.iter().try_for_each(|p| err.write_all(p)))
        .and_then(|_| err.write_all(b"\n"));
}
use bu_bytes::ByteSlice;
use std::{
    collections::BTreeMap,
    io::{self, Write},
};
#[derive(Default)]
struct Cell {
    glyph: Vec<u8>,
    mode: u8,
    width: usize,
}
fn render(out: &mut impl Write, line: &[u8], term: &str, indicated: bool) -> io::Result<()> {
    let mut cells = BTreeMap::<usize, Cell>::new();
    let mut x = 0usize;
    let mut length = 0;
    let mut alt = 0;
    for (i, u) in line.unit_indices() {
        let bytes = &line[i..i + u.width()];
        match u.scalar() {
            Some('\x08') => x = x.saturating_sub(1),
            Some('\r') => x = 0,
            Some(' ') => x += 1,
            Some('\t') => x += 8 - x % 8,
            Some('\x0e') => alt = 4,
            Some('\x0f') => alt = 0,
            Some(c) if c.is_control() => continue,
            _ => {
                let width = bu_screen::columns(bytes);
                if width == 0 {
                    if let Some((_, prev)) = cells.range_mut(..x).next_back() {
                        prev.glyph.extend_from_slice(bytes);
                    }
                    continue;
                }
                let cell = cells.entry(x).or_default();
                cell.mode |= alt;
                if cell.glyph.is_empty() {
                    cell.glyph.extend_from_slice(bytes);
                } else if cell.glyph == b"_" || bytes == b"_" {
                    cell.mode |= 1;
                    if bytes != b"_" {
                        cell.glyph = bytes.to_vec();
                    }
                } else if cell.glyph == bytes {
                    cell.mode |= 2;
                }
                cell.width = width;
                x += width;
            }
        }
        length = length.max(x);
    }
    let cap = |out: &mut dyn Write, key: &str| -> io::Result<()> {
        if !indicated {
            if let Some((_, _, base)) = bu_screen::capability(key, b"") {
                let seq = match (term, key) {
                    ("vt102" | "pcansi", "rmul") => Some(b"\x1b[m".as_slice()),
                    ("vt220" | "rxvt-unicode", "sgr0") => Some(b"\x1b[m\x1b(B".as_slice()),
                    ("cygwin" | "pcansi", "sgr0") => Some(b"\x1b[0;10m".as_slice()),
                    ("vt102" | "rxvt", "sgr0") => Some(b"\x1b[m\x0f".as_slice()),
                    ("vt220" | "vt102" | "rxvt" | "rxvt-unicode" | "cygwin" | "pcansi", _) => {
                        Some(base)
                    }
                    _ => bu_screen::template(term, key, base),
                };
                if let Some(seq) = seq {
                    out.write_all(seq)?;
                }
            }
        }
        Ok(())
    };
    let mut marks = Vec::new();
    let mut mode = 0;
    x = 0;
    while x < length {
        let cell = cells.get(&x);
        let next = cell.map_or(0, |c| c.mode);
        if mode != next {
            match mode {
                0 => {}
                1 => cap(out, "rmul")?,
                _ => cap(out, "sgr0")?,
            }
            if next & 1 != 0 {
                cap(out, "smul")?;
            }
            if next & 2 != 0 {
                cap(out, "bold")?;
            }
            if next & 4 != 0 {
                cap(out, "rev")?;
            }
            mode = next;
        }
        if indicated && mode != 0 {
            marks.resize(x, b' ');
            marks.push(match mode {
                1 => b'_',
                2 => b'!',
                4 => b'g',
                _ => b'X',
            });
        }
        if let Some(cell) = cell {
            out.write_all(&cell.glyph)?;
            x += cell.width;
        } else {
            out.write_all(b" ")?;
            x += 1;
        }
    }
    match mode {
        0 => {}
        1 => cap(out, "rmul")?,
        _ => cap(out, "sgr0")?,
    }
    writeln!(out)?;
    if !marks.is_empty() {
        out.write_all(&marks)?;
        writeln!(out)?;
    }
    Ok(())
}
