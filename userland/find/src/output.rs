use super::*;
use bu_fmt::escape;
use std::fs::File;
pub(super) fn print(out: &mut dyn Write, path: &Path, end: u8, terminal: bool) -> io::Result<()> {
    if end == b'\n' && terminal {
        out.write_all(&bu_quote::Style::ShellEscape.quote_bytes(path.as_os_str().as_bytes()))?;
    } else {
        out.write_all(path.as_os_str().as_bytes())?;
    }
    out.write_all(&[end])
}
pub(super) struct Output {
    file: Option<File>,
    stderr: bool,
    style: Style,
}
enum Style {
    Print(u8),
    List,
    Format(Vec<Field>),
}
enum Field {
    Bytes(Vec<u8>),
    Value {
        code: char,
        time: Option<char>,
        flags: String,
        width: usize,
        precision: Option<usize>,
    },
    Flush,
}
impl Output {
    pub fn new(op: &str, file: Option<&OsStr>, fmt: Option<&OsStr>) -> Result<Self> {
        let stderr = file == Some(OsStr::new("/dev/stderr"));
        let file = file
            .filter(|&name| !stderr && name != "/dev/stdout")
            .map(|name| -> io::Result<File> {
                // All actions open before traversal. Truncate then append so
                // independent descriptors for the same inode cannot overwrite.
                let f = File::options().create(true).append(true).open(name)?;
                if f.metadata()?.is_file() {
                    f.set_len(0)?;
                }
                Ok(f)
            })
            .transpose()
            .map_err(|e| {
                format!(
                    "‘{}’: {}",
                    file.unwrap().as_bytes().diagnostic(),
                    bu_diag::file_error(&e)
                )
            })?;
        let style = if let Some(f) = fmt {
            Style::Format(compile(f)?)
        } else if op.ends_with("ls") {
            Style::List
        } else {
            Style::Print(if op.ends_with('0') { 0 } else { b'\n' })
        };
        Ok(Self {
            file,
            style,
            stderr,
        })
    }
    pub fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.file {
            file.flush()?
        }
        Ok(())
    }
    pub fn write(&mut self, e: &Entry, s: &mut State) -> io::Result<()> {
        let mut stderr = io::stderr();
        let terminal = self.file.is_none() && bu_sys::isatty_fd(if self.stderr { 2 } else { 1 });
        let out: &mut dyn Write = match &mut self.file {
            Some(f) => f,
            None if self.stderr => &mut stderr,
            None => s.out,
        };
        match &self.style {
            Style::Print(end) => print(out, e.path, *end, terminal),
            Style::List => list(out, e, s.plan),
            Style::Format(fields) => {
                for field in fields {
                    match field {
                        Field::Bytes(v) => out.write_all(v)?,
                        Field::Flush => out.flush()?,
                        Field::Value {
                            code,
                            time,
                            flags,
                            width,
                            precision,
                        } => {
                            if *code == 'Z' {
                                eprintln!(
                                    "find: getfilecon failed: ‘{}’: No data available",
                                    e.path.as_os_str().as_bytes().diagnostic()
                                );
                                s.failed = true;
                            }
                            let mut value = value(e, s.plan, *code, *time);
                            if terminal && "fhlpP".contains(*code) {
                                value = OsString::from_vec(
                                    bu_quote::Style::ShellEscape.quote_bytes(value.as_bytes()),
                                );
                            }
                            let numeric = matches!(code, 'm' | 'd');
                            if numeric {
                                let mut digits_text = value.into_string().unwrap();
                                if let Some(digits) = precision {
                                    if *digits > digits_text.len() {
                                        digits_text = format!("{digits_text:0>digits$}")
                                    }
                                }
                                if *code == 'm'
                                    && flags.contains('#')
                                    && !digits_text.starts_with('0')
                                {
                                    digits_text.insert(0, '0')
                                }
                                if *code == 'd' && flags.contains('+') {
                                    digits_text.insert(0, '+')
                                }
                                value = digits_text.into();
                            }
                            let bytes = value.as_bytes();
                            let len = if numeric {
                                bytes.len()
                            } else {
                                precision.unwrap_or(bytes.len()).min(bytes.len())
                            };
                            let pad = width.saturating_sub(len);
                            if !flags.contains('-') {
                                bu_io::pad(
                                    &mut &mut *out,
                                    if numeric && flags.contains('0') && precision.is_none() {
                                        b'0'
                                    } else {
                                        b' '
                                    },
                                    pad,
                                )?
                            }
                            out.write_all(&bytes[..len])?;
                            if flags.contains('-') {
                                bu_io::pad(&mut &mut *out, b' ', pad)?
                            }
                        }
                    }
                }
                Ok(())
            }
        }
    }
}
fn digits(input: &mut &[u8]) -> Result<usize> {
    let n = input.iter().take_while(|b| b.is_ascii_digit()).count();
    if n == 0 {
        return Ok(0);
    }
    let v = std::str::from_utf8(&input[..n])
        .unwrap()
        .parse::<usize>()
        .ok()
        .filter(|n| *n <= 1_000_000)
        .ok_or("format width too large")?;
    *input = &input[n..];
    Ok(v)
}
fn compile(fmt: &OsStr) -> Result<Vec<Field>> {
    let mut input = fmt.as_bytes();
    let mut fields = vec![];
    let mut text = vec![];
    while let Some((&b, rest)) = input.split_first() {
        input = rest;
        match b {
            b'\\' => {
                if let Some(&c) = input.first() {
                    if !b"abcfnrtv\\01234567".contains(&c) {
                        eprintln!(
                            "find: warning: unrecognized escape \x60\\{}'",
                            input[..1].diagnostic()
                        );
                        text.push(b'\\');
                        continue;
                    }
                }
                if !escape::one(&mut text, &mut input, escape::Mode::Format)
                    .map_err(|e| e.to_string())?
                {
                    fields.push(Field::Bytes(text));
                    fields.push(Field::Flush);
                    return Ok(fields);
                }
            }
            b'%' if input.first() == Some(&b'%') => {
                text.push(b'%');
                input = &input[1..]
            }
            b'%' => {
                if !text.is_empty() {
                    fields.push(Field::Bytes(std::mem::take(&mut text)))
                }
                let mut flags = String::new();
                while let Some(&c) = input.first().filter(|b| b"-+ #0".contains(b)) {
                    flags.push(c as char);
                    input = &input[1..]
                }
                let width = digits(&mut input)?;
                let precision = if let Some(rest) = input.strip_prefix(b".") {
                    input = rest;
                    Some(digits(&mut input)?)
                } else {
                    None
                };
                let (&c, rest) = input.split_first().ok_or("format directive ends in ‘%’")?;
                input = rest;
                let code = c as char;
                let time = if "ABCT".contains(code) {
                    let (&t, rest) = input.split_first().ok_or("missing time directive")?;
                    input = rest;
                    Some(t as char)
                } else {
                    None
                };
                if !"aAbBcCdDfFgGhHiklmMnPpsStuUyYZT".contains(code) {
                    eprintln!(
                        "find: warning: unrecognized format directive \x60%{}'",
                        [c].diagnostic()
                    );
                    text.push(b'%');
                    text.push(c);
                    continue;
                }
                fields.push(Field::Value {
                    code,
                    time,
                    flags,
                    width,
                    precision,
                })
            }
            _ => text.push(b),
        }
    }
    if !text.is_empty() {
        fields.push(Field::Bytes(text))
    }
    Ok(fields)
}
fn owner(m: &Metadata) -> OsString {
    bu_sys::owner_name(m.uid()).unwrap_or_else(|| m.uid().to_string().into())
}
fn group(m: &Metadata) -> OsString {
    bu_sys::group_name(m.gid()).unwrap_or_else(|| m.gid().to_string().into())
}
fn value(e: &Entry, p: &Plan, k: char, time: Option<char>) -> OsString {
    match k {
        'p' => e.path.into(),
        'F' => e.filesystem(),
        'g' => group(&e.meta),
        'u' => owner(&e.meta),
        'f' => e.display_leaf(),
        'h' => match e.path.parent() {
            Some(dir) if dir == Path::new("/") => OsString::new(),
            Some(dir) if !dir.as_os_str().is_empty() => dir.into(),
            None if e.path.is_absolute() => OsString::new(),
            _ => ".".into(),
        },
        'H' => e.root.into(),
        'P' => e.path.strip_prefix(e.root).unwrap_or(e.path).into(),
        'l' => e.link(),
        _ => attribute(e, p, k, time).into(),
    }
}
fn attribute(e: &Entry, p: &Plan, k: char, time: Option<char>) -> String {
    let m = &e.meta;
    match k {
        'd' => e.depth.to_string(),
        's' => m.len().to_string(),
        'D' => m.dev().to_string(),
        'G' => m.gid().to_string(),
        'U' => m.uid().to_string(),
        'i' => m.ino().to_string(),
        'n' => m.nlink().to_string(),
        'm' => format!("{:o}", m.mode() & 0o7777),
        'M' => bu_sys::mode_string(m.mode()),
        'y' => kind(m).to_string(),
        'Y' => e.kind(true).to_string(),
        'b' => m.blocks().to_string(),
        'k' => m.blocks().div_ceil(2).to_string(),
        'S' => {
            if m.len() == 0 {
                "1".into()
            } else {
                let v = m.blocks() as f64 * 512.0 / m.len() as f64;
                bu_fmt::number("%g", &v.to_string()).unwrap_or_else(|| v.to_string())
            }
        }
        'Z' => String::new(),
        _ => {
            let Some(t) = stamp(
                m,
                match k {
                    'A' | 'a' => 'a',
                    'C' | 'c' => 'c',
                    'B' => 'B',
                    _ => 'm',
                },
            ) else {
                return String::new();
            };
            let fmt = match time {
                None => "%a %b %e %T.%N0 %Y".into(),
                Some('@') => return format!("{}.{:09}0", t.seconds(), t.nanoseconds()),
                Some('+') => "%Y-%m-%d+%T.%N0".into(),
                Some('S') => "%S.%N0".into(),
                Some('T' | 'X') => "%T.%N0".into(),
                Some(ch) => format!("%{ch}"),
            };
            p.zone.format(t, &fmt).unwrap_or_default()
        }
    }
}
fn list(out: &mut dyn Write, e: &Entry, p: &Plan) -> io::Result<()> {
    let m = &e.meta;
    let blocks = if env::var_os("POSIXLY_CORRECT").is_some() {
        m.blocks()
    } else {
        m.blocks().div_ceil(2)
    };
    let date = stamp(m, 'm')
        .and_then(|t| {
            bu_time::TimeStyle::parse("locale")
                .ok()?
                .format(&p.zone, t, p.now)
                .ok()
        })
        .unwrap_or_default();
    let quote = |name: &OsStr| {
        use std::fmt::Write;
        let mut text = String::new();
        for chunk in name.as_bytes().utf8_chunks() {
            text.push_str(&bu_quote::Style::Escape.quote(chunk.valid()));
            for b in chunk.invalid() {
                write!(text, "\\{b:03o}").unwrap();
            }
        }
        text
    };
    write!(
        out,
        "{:9} {:6} {} {:3} ",
        m.ino(),
        blocks,
        bu_sys::mode_string(m.mode()),
        m.nlink(),
    )?;
    for field in [owner(m), group(m)] {
        out.write_all(field.as_bytes())?;
        bu_io::pad(&mut &mut *out, b' ', 8usize.saturating_sub(field.len()) + 1)?;
    }
    write!(out, "{:8} {} {}", m.len(), date, quote(e.path.as_os_str()))?;
    if m.is_symlink() {
        write!(out, " -> {}", quote(&e.link()))?
    }
    writeln!(out)
}
