use super::*;
use bu_fmt::escape;
use std::fs::File;
pub(super) fn print(out: &mut dyn Write, path: &Path, end: u8) -> io::Result<()> {
    out.write_all(path.as_os_str().as_bytes())?;
    out.write_all(&[end])
}
pub(super) struct Output {
    file: Option<File>,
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
    pub fn new(op: &str, file: Option<&str>, fmt: Option<&str>) -> Result<Self> {
        let file = file
            .filter(|&name| name != "/dev/stdout")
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
            .map_err(|e| e.to_string())?;
        let style = if let Some(f) = fmt {
            Style::Format(compile(f)?)
        } else if op.ends_with("ls") {
            Style::List
        } else {
            Style::Print(if op.ends_with('0') { 0 } else { b'\n' })
        };
        Ok(Self { file, style })
    }
    pub fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.file {
            file.flush()?
        }
        Ok(())
    }
    pub fn write(&mut self, e: &Entry, s: &mut State) -> io::Result<()> {
        let out: &mut dyn Write = match &mut self.file {
            Some(f) => f,
            None => s.out,
        };
        match &self.style {
            Style::Print(end) => print(out, e.path, *end),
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
                            let mut value = value(e, s.plan, *code, *time);
                            let numeric = matches!(code, 'm' | 'd');
                            if numeric {
                                if let Some(digits) = precision {
                                    if *digits > value.len() {
                                        value = format!("{value:0>digits$}")
                                    }
                                }
                                if *code == 'm' && flags.contains('#') && !value.starts_with('0') {
                                    value.insert(0, '0')
                                }
                                if *code == 'd' && flags.contains('+') {
                                    value.insert(0, '+')
                                }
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
fn compile(fmt: &str) -> Result<Vec<Field>> {
    let mut input = fmt.as_bytes();
    let mut fields = vec![];
    let mut text = vec![];
    while let Some((&b, rest)) = input.split_first() {
        input = rest;
        match b {
            b'\\' => {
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
                    eprintln!("find: warning: unrecognized format directive ‘%{code}’");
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
fn owner(m: &Metadata) -> String {
    bu_sys::owner_name(m.uid()).unwrap_or_else(|| m.uid().to_string())
}
fn group(m: &Metadata) -> String {
    bu_sys::group_name(m.gid()).unwrap_or_else(|| m.gid().to_string())
}
fn value(e: &Entry, p: &Plan, k: char, time: Option<char>) -> String {
    let m = &e.meta;
    match k {
        'p' => e.path.to_string_lossy().into_owned(),
        'f' => e.name().to_string_lossy().into_owned(),
        'h' => match e.path.parent() {
            Some(dir) if dir == Path::new("/") => String::new(),
            Some(dir) if !dir.as_os_str().is_empty() => dir.to_string_lossy().into_owned(),
            None if e.path.is_absolute() => String::new(),
            _ => ".".into(),
        },
        'H' => e.root.to_string_lossy().into_owned(),
        'P' => e
            .path
            .strip_prefix(e.root)
            .unwrap_or(e.path)
            .to_string_lossy()
            .into_owned(),
        'd' => e.depth.to_string(),
        's' => m.len().to_string(),
        'D' => m.dev().to_string(),
        'F' => e.filesystem(),
        'g' => group(m),
        'u' => owner(m),
        'G' => m.gid().to_string(),
        'U' => m.uid().to_string(),
        'i' => m.ino().to_string(),
        'n' => m.nlink().to_string(),
        'l' => e.link(),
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
                Some('T') => "%T.%N0".into(),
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
    let quote = bu_quote::Style::Escape;
    write!(
        out,
        "{:9} {:6} {} {:3} {:8} {:8} {:8} {} {}",
        m.ino(),
        blocks,
        bu_sys::mode_string(m.mode()),
        m.nlink(),
        owner(m),
        group(m),
        m.len(),
        date,
        quote.quote(&e.path.to_string_lossy())
    )?;
    if m.is_symlink() {
        write!(out, " -> {}", quote.quote(&e.link()))?
    }
    writeln!(out)
}
