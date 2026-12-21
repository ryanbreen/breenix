//! lesskey(1). Wire identifiers and framing observed through bcapture
//! --linux with less 668, using one binding per documented action.
#![forbid(unsafe_code)]
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    process::ExitCode,
};
const COMMAND: &[(&str, u8)] = &[
    ("goto-end", 16),
    ("goto-line", 17),
    ("forw-line", 12),
    ("back-line", 2),
    ("forw-screen", 13),
    ("back-screen", 3),
    ("forw-scroll", 14),
    ("back-scroll", 4),
    ("left-scroll", 41),
    ("right-scroll", 42),
    ("forw-search", 15),
    ("back-search", 5),
    ("repeat-search", 43),
    ("reverse-search", 45),
    ("next-file", 20),
    ("prev-file", 23),
    ("examine", 9),
    ("status", 28),
    ("quit", 24),
    ("forw-forever", 50),
    ("repaint", 25),
    ("set-mark", 26),
    ("goto-mark", 18),
    ("help", 19),
    ("noaction", 101),
    ("invalid", 102),
    ("goto-end-buffered", 57),
    ("forw-line-force", 29),
    ("forw-screen-force", 40),
    ("forw-window", 33),
    ("back-window", 34),
    ("next-tag", 53),
    ("prev-tag", 54),
    ("repaint-flush", 11),
    ("clear-search", 70),
    ("back-line-force", 30),
    ("forw-until-hilite", 56),
    ("undo-hilite", 39),
    ("percent", 21),
    ("no-scroll", 58),
    ("end-scroll", 59),
    ("forw-bracket", 35),
    ("back-bracket", 36),
    ("repeat-search-all", 44),
    ("reverse-search-all", 46),
    ("osc8-forw-search", 71),
    ("osc8-back-search", 72),
    ("osc8-open", 73),
    ("filter", 55),
    ("set-mark-bottom", 63),
    ("clear-mark", 62),
    ("index-file", 38),
    ("remove-file", 52),
    ("toggle-option", 47),
    ("display-option", 7),
    ("pipe", 37),
    ("visual", 32),
    ("shell", 27),
    ("pshell", 69),
    ("firstcmd", 10),
    ("version", 31),
    ("digit", 6),
];
const EDIT: &[(&str, u8)] = &[
    ("left", 4),
    ("right", 3),
    ("home", 9),
    ("end", 10),
    ("up", 13),
    ("down", 14),
    ("delete", 8),
    ("backspace", 1),
    ("abort", 20),
    ("invalid", 102),
    ("forw-complete", 17),
    ("back-complete", 18),
    ("expand", 15),
    ("literal", 19),
    ("word-left", 5),
    ("word-right", 6),
    ("insert", 7),
    ("word-delete", 12),
    ("word-backspace", 11),
];
const SPECIAL: &[u8] = b" rludUDhexiLRX1tBb";
fn bad() -> io::Error {
    io::Error::other("invalid lesskey binding")
}
fn expand(text: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut it = text.iter().copied().peekable();
    while let Some(b) = it.next() {
        let c = match b {
            b'^' => match it.next().ok_or_else(bad)? {
                b'?' => 127,
                n => n & 31,
            },
            b'\\' => match it.next().ok_or_else(bad)? {
                b'n' => 10,
                b'r' => 13,
                b't' => 9,
                b'b' => 8,
                b'e' => 27,
                b'k' => {
                    let k = it.next().ok_or_else(bad)?;
                    let code = SPECIAL
                        .iter()
                        .position(|&x| x == k && x != b' ')
                        .ok_or_else(bad)?;
                    out.extend([11, code as u8, 6, 1, 1, 1]);
                    continue;
                }
                n @ b'0'..=b'7' => {
                    let mut v = n - b'0';
                    for _ in 0..2 {
                        if let Some(d) = it.next_if(|d| matches!(d, b'0'..=b'7')) {
                            v = v.wrapping_mul(8) + (d - b'0')
                        } else {
                            break;
                        }
                    }
                    v
                }
                n => n,
            },
            n => n,
        };
        if c == 0 {
            return Err(bad());
        }
        out.push(c)
    }
    Ok(out)
}
/// Source lines the compiler refused, numbered from 1, with their reasons.
#[derive(Debug)]
struct LineErrors(Vec<(usize, String)>);
impl std::fmt::Display for LineErrors {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} errors; no output produced", self.0.len())
    }
}
impl std::error::Error for LineErrors {}
fn missing_action() -> io::Error {
    io::Error::other("missing action")
}
fn compile(source: &[u8]) -> io::Result<Vec<u8>> {
    let mut sections = [Vec::new(), Vec::new(), Vec::new()];
    let mut index = 0;
    let mut previous = &[][..];
    let mut errors = Vec::new();
    for (number, line) in source.split(|&b| b == b'\n').enumerate() {
        let mut compile_line = || -> io::Result<()> {
            let mut line = line.trim_ascii_start();
            if let Some(rest) = line
                .strip_prefix(b"#version")
                .filter(|s| s.first().is_some_and(u8::is_ascii_whitespace))
            {
                // Match the less(1) 668 interface targeted by the pager.
                let rest = rest.trim_ascii_start();
                let end = rest
                    .iter()
                    .position(|b| !matches!(b, b'<' | b'>' | b'=' | b'!'))
                    .ok_or_else(bad)?;
                let (op, rest) = rest.split_at(end);
                let rest = rest.trim_ascii_start();
                let end = rest
                    .iter()
                    .position(u8::is_ascii_whitespace)
                    .ok_or_else(bad)?;
                let n = std::str::from_utf8(&rest[..end])
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
                    .ok_or_else(bad)?;
                let applies = match op {
                    b">" => 668 > n,
                    b">=" => 668 >= n,
                    b"<" => 668 < n,
                    b"<=" => 668 <= n,
                    b"=" | b"==" => 668 == n,
                    b"!=" => 668 != n,
                    _ => return Err(bad()),
                };
                if !applies {
                    return Ok(());
                }
                line = rest[end..].trim_ascii_start();
            }
            let mut escaped = false;
            for (i, &c) in line.iter().enumerate() {
                if i > 0 && c == b'#' && !escaped {
                    line = &line[..i];
                    break;
                }
                escaped = c == b'\\' && !escaped;
            }
            match line.trim_ascii_end() {
                b"#command" => index = 0,
                b"#line-edit" => index = 1,
                b"#env" => index = 2,
                b"#stop" if index != 2 => sections[index].extend([0, 103]),
                [] | [b'#', ..] => (),
                _ if index == 2 => {
                    let mut parts = line.splitn(2, |&c| c == b'=');
                    let name = parts.next().unwrap().trim_ascii_end();
                    let value = parts.next().ok_or_else(bad)?.trim_ascii_start();
                    let dst = &mut sections[2];
                    if name.is_empty() || line.contains(&0) {
                        return Err(bad());
                    }
                    if let Some(key) = name.strip_suffix(b"+") {
                        if previous != key.trim_ascii_end() || dst.pop() != Some(0) {
                            return Err(bad());
                        }
                    } else {
                        dst.extend(name);
                        dst.extend([0, 129]);
                        previous = name;
                    }
                    dst.extend(expand(value)?);
                    dst.push(0)
                }
                text => {
                    let mut escape = false;
                    let i = text
                        .iter()
                        .position(|&b| {
                            let end = !escape && b.is_ascii_whitespace();
                            escape = b == b'\\' && !escape;
                            end
                        })
                        .ok_or_else(missing_action)?;
                    let trigger = expand(&text[..i])?;
                    if !(1..=15).contains(&trigger.len()) {
                        return Err(bad());
                    }
                    let mut parts = text[i..]
                        .trim_ascii_start()
                        .splitn(2, u8::is_ascii_whitespace);
                    let name = parts.next().unwrap();
                    let extra = expand(parts.next().unwrap_or_default().trim_ascii_start())?;
                    let &(_, action) = [COMMAND, EDIT][index]
                        .iter()
                        .find(|(key, _)| key.as_bytes() == name)
                        .ok_or_else(bad)?;
                    let dst = &mut sections[index];
                    dst.extend(trigger);
                    dst.push(0);
                    if extra.is_empty() {
                        dst.push(action)
                    } else {
                        dst.push(action | 128);
                        dst.extend(extra);
                        dst.push(0)
                    }
                }
            }
            Ok(())
        };
        if let Err(e) = compile_line() {
            errors.push((number + 1, e.to_string()));
        }
    }
    if !errors.is_empty() {
        return Err(io::Error::other(LineErrors(errors)));
    }
    let mut bytes = b"\0M+G".to_vec();
    for (&tag, data) in b"cev".iter().zip(sections) {
        if data.len() >= 4096 {
            return Err(bad());
        }
        bytes.extend([tag, (data.len() % 64) as u8, (data.len() / 64) as u8]);
        bytes.extend(data)
    }
    bytes.extend(b"xEnd");
    Ok(bytes)
}
fn terminated<'a>(bytes: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let n = bytes.iter().position(|&b| b == 0).ok_or_else(bad)?;
    let value = &bytes[..n];
    *bytes = &bytes[n + 1..];
    Ok(value)
}
fn quote(out: &mut Vec<u8>, mut s: &[u8]) -> io::Result<()> {
    while let Some((&c, rest)) = s.split_first() {
        if let [11, n, 6, 1, 1, 1, tail @ ..] = s {
            out.extend(b"\\k");
            out.push(*SPECIAL.get(*n as usize).ok_or_else(bad)?);
            s = tail
        } else {
            out.extend(format!("\\{c:03o}").bytes());
            s = rest
        }
    }
    Ok(())
}
/// Convert a compiled file to the pager's existing byte-oriented input grammar.
pub fn decode(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let mut bytes = bytes.strip_prefix(b"\0M+G").ok_or_else(bad)?;
    let mut text = Vec::new();
    for (index, &expected) in b"cev".iter().enumerate() {
        let [tag, lo, hi, rest @ ..] = bytes else {
            return Err(bad());
        };
        if *tag != expected || *lo >= 64 || *hi >= 64 {
            return Err(bad());
        }
        let (mut section, tail) = rest
            .split_at_checked(usize::from(*lo) + 64 * usize::from(*hi))
            .ok_or_else(bad)?;
        bytes = tail;
        text.extend(["#command\n", "#line-edit\n", "#env\n"][index].bytes());
        while !section.is_empty() {
            let key = terminated(&mut section)?;
            let (&code, rest) = section.split_first().ok_or_else(bad)?;
            section = rest;
            let extra = if code & 128 != 0 {
                terminated(&mut section)?
            } else {
                &[]
            };
            if index == 2 {
                if code != 129 || key.is_empty() || key.contains(&10) || extra.contains(&10) {
                    return Err(bad());
                }
                text.extend(key);
                text.push(b'=');
                text.extend(extra)
            } else if key.is_empty() && code == 103 {
                text.extend(b"#stop")
            } else {
                let &(name, _) = [COMMAND, EDIT][index]
                    .iter()
                    .find(|(_, n)| *n == code & 127)
                    .ok_or_else(bad)?;
                quote(&mut text, key)?;
                text.push(b' ');
                text.extend(name.bytes());
                if !extra.is_empty() {
                    text.push(b' ');
                    quote(&mut text, extra)?
                }
            }
            text.push(10)
        }
    }
    if bytes != b"xEnd" {
        return Err(bad());
    }
    Ok(text)
}
fn home(name: &str) -> io::Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("HOME").ok_or_else(bad)?).join(name))
}
const USAGE: &str = "usage: lesskey [-o output] [input]";
/// How run failed, so main can print each the way the reference does.
enum Failure {
    /// An option or operand the command line cannot take: the usage line.
    Usage,
    /// The source file could not be read.
    Input(PathBuf, io::Error),
    /// Lines of the source were refused.
    Source(PathBuf, LineErrors),
    /// The compiled file could not be written.
    Output(PathBuf, io::Error),
    Other(io::Error),
}
impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Failure::Other(e)
    }
}
fn run(argv: impl Iterator<Item = OsString>) -> Result<(), Failure> {
    let (mut input, mut output) = (None, None);
    let mut opts = true;
    let mut args = argv.skip(1);
    while let Some(arg) = args.next() {
        if opts {
            match arg.as_bytes() {
                b"--help" => {
                    println!("Usage: lesskey [-o FILE | --output=FILE] [--] [SOURCE]\nCompile pager bindings from SOURCE or ~/.lesskey. Use - for stdin. Output defaults to ~/.less.");
                    return Ok(());
                }
                b"--version" | b"-V" => {
                    println!(
                        "{}",
                        bu_diag::version_line("lesskey", env!("CARGO_PKG_VERSION"))
                    );
                    return Ok(());
                }
                b"--" => {
                    opts = false;
                    continue;
                }
                b"-o" | b"--output" => {
                    output = Some(PathBuf::from(args.next().ok_or(Failure::Usage)?));
                    continue;
                }
                s if s.starts_with(b"--output=") || s.starts_with(b"-o") => {
                    output = Some(PathBuf::from(OsStr::from_bytes(if s.starts_with(b"-o") {
                        &s[2..]
                    } else {
                        &s[9..]
                    })));
                    continue;
                }
                [b'-', _, ..] => return Err(Failure::Usage),
                _ => (),
            }
        }
        if input.replace(PathBuf::from(arg)).is_some() {
            return Err(Failure::Usage);
        }
    }
    let path = match input {
        Some(path) => path,
        None => home(".lesskey")?,
    };
    let data = if path.as_os_str() == "-" {
        let mut v = Vec::new();
        io::stdin().read_to_end(&mut v)?;
        v
    } else {
        std::fs::read(&path).map_err(|e| Failure::Input(path.clone(), e))?
    };
    let result = compile(&data).map_err(|e| {
        match e.get_ref().is_some_and(|inner| inner.is::<LineErrors>()) {
            true => {
                let inner = e.into_inner().unwrap().downcast::<LineErrors>().unwrap();
                Failure::Source(path.clone(), *inner)
            }
            false => Failure::Other(e),
        }
    })?;
    let path = match output.or_else(|| std::env::var_os("LESSKEY").map(PathBuf::from)) {
        Some(p) => p,
        None => home(".less")?,
    };
    // The reference prints its notice before it opens the output.
    eprintln!("NOTE: lesskey is deprecated.\n      It is no longer necessary to run lesskey,\n      when using less version 582 and later.");
    std::fs::write(&path, result).map_err(|e| Failure::Output(path, e))?;
    Ok(())
}
/// Write diagnostic pieces to stderr, keeping file names as bytes.
fn report(pieces: &[&[u8]]) {
    use io::Write;
    let mut err = io::stderr().lock();
    let _ = pieces
        .iter()
        .try_for_each(|p| err.write_all(p))
        .and_then(|_| err.write_all(b"\n"));
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(argv) {
        Ok(()) => return ExitCode::SUCCESS,
        Err(Failure::Usage) => report(&[USAGE.as_bytes()]),
        Err(Failure::Input(path, e)) => report(&[
            b"lesskey: ",
            path.as_os_str().as_bytes(),
            b": ",
            bu_diag::file_error(&e).as_bytes(),
        ]),
        Err(Failure::Source(path, errors)) => {
            for (line, reason) in &errors.0 {
                let line = line.to_string();
                report(&[
                    path.as_os_str().as_bytes(),
                    b": line ",
                    line.as_bytes(),
                    b": ",
                    reason.as_bytes(),
                ]);
            }
            report(&[errors.to_string().as_bytes()]);
        }
        Err(Failure::Output(path, e)) => report(&[
            path.as_os_str().as_bytes(),
            b": ",
            bu_diag::file_error(&e).as_bytes(),
        ]),
        Err(Failure::Other(e)) => report(&[b"lesskey: ", bu_diag::file_error(&e).as_bytes()]),
    }
    ExitCode::FAILURE
}
#[cfg(test)]
mod tests;
