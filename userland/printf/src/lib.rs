#![forbid(unsafe_code)]
use bu_diag::{Diagnostics, FAILURE, TROUBLE};
use bu_fmt::escape::{self, Mode};
use bu_opt::Info;
use bu_quote::Style;
use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const DIAG: Diagnostics<'static> = Diagnostics("printf");
const HELP: &str = "Usage: printf FORMAT [VALUE]...\n\
Repeat FORMAT until all values are used. Supply widths and precisions with *\n\
or digits. Select an argument by number with %2$s, for example.\n\
Use %s for text, %c for one byte, %b to expand escapes, %q for shell quoting,\n\
%diouxX for integers, %aAeEfFgG for floats, and %% for a percent sign.\n\
Escapes include \\n, \\t, \\xHH, \\uHHHH and \\c (end output).\n\
Use --help or --version alone to display command information.\n";

fn invalid(text: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, text.into())
}

fn decimal(input: &mut &[u8]) -> io::Result<usize> {
    let mut n = 0;
    while let Some(b'0'..=b'9') = input.first() {
        n = n * 10 + usize::from(input[0] - b'0');
        if n > 1_000_000 {
            return Err(invalid("field size too large"));
        }
        *input = &input[1..];
    }
    Ok(n)
}

fn position(input: &mut &[u8]) -> io::Result<Option<usize>> {
    let mut rest = *input;
    let n = decimal(&mut rest)?;
    if let Some(tail) = rest.strip_prefix(b"$") {
        *input = tail;
        return n
            .checked_sub(1)
            .map(Some)
            .ok_or_else(|| invalid("%0$: invalid conversion specification"));
    }
    Ok(None)
}

// Separate counters allow an explicit index and a sequential conversion
// in the same pass. A new pass starts after the highest referenced value.
struct Arguments<'a> {
    values: &'a [OsString],
    next: usize,
    used: usize,
    failed: bool,
    shell: bool,
}

impl<'a> Arguments<'a> {
    fn get(&mut self, index: Option<usize>) -> Option<&'a [u8]> {
        let i = index.unwrap_or_else(|| {
            self.next += 1;
            self.next - 1
        });
        self.used = self.used.max(i + 1);
        self.values.get(i).map(|s| s.as_bytes())
    }

    fn numeric(&mut self, index: Option<usize>, kind: char) -> String {
        let Some(bytes) = self.get(index) else {
            return "0".into();
        };
        if self.shell && matches!(bytes, b"'" | b"\"") {
            return "0".into();
        }
        let chunk = bytes.utf8_chunks().next();
        let arg = chunk.as_ref().map_or("", |v| v.valid());
        if bytes.len() > 1 && matches!(bytes[0], b'\'' | b'"') {
            let first = arg[1..].chars().next();
            let code = first.map_or(u32::from(bytes[1]), u32::from);
            let tail = &bytes[1 + first.map_or(1, char::len_utf8)..];
            if !tail.is_empty() && !self.shell && env::var_os("POSIXLY_CORRECT").is_none() {
                let _ = io::stderr().lock().write_all(
                    &[
                        b"printf: warning: ".as_slice(),
                        tail,
                        b": character(s) following character constant have been ignored\n",
                    ]
                    .concat(),
                );
            }
            return code.to_string();
        }
        let text = arg.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b');
        let (value, n) = if "diouxX".contains(kind) {
            integer(text, matches!(kind, 'd' | 'i'))
        } else {
            floating(text)
        };
        let reason = if n == 0 {
            "expected a numeric value"
        } else if value.is_empty()
            || ("aAeEfFgG".contains(kind)
                && value.parse::<f64>().is_ok_and(f64::is_infinite)
                && value.bytes().any(|b| b.is_ascii_digit()))
        {
            "Numerical result out of range"
        } else if n != text.len() || arg.len() != bytes.len() {
            "value not completely converted"
        } else {
            return value;
        };
        self.failed = true;
        DIAG.error(
            format_args!(
                "{}: {reason}",
                String::from_utf8(Style::Locale.quote_bytes(bytes))
                    .expect("locale quoting escapes invalid bytes")
            ),
            1,
        );
        if value.is_empty() {
            if !matches!(kind, 'd' | 'i') {
                return u64::MAX.to_string();
            }
            return if text.starts_with('-') {
                i64::MIN
            } else {
                i64::MAX
            }
            .to_string();
        }
        value
    }

    fn size(&mut self, input: &mut &[u8]) -> io::Result<i32> {
        if let Some(rest) = input.strip_prefix(b"*") {
            *input = rest;
            let n = self.numeric(position(input)?, 'd');
            n.parse::<i32>()
                .ok()
                .filter(|v| v.unsigned_abs() <= 1_000_000)
                .ok_or_else(|| invalid("field size too large"))
        } else {
            Ok(decimal(input)? as i32)
        }
    }

    fn field(&mut self, out: &mut impl Write, input: &mut &[u8]) -> io::Result<bool> {
        let original = *input;
        let index = position(input)?;
        let mut flags = String::new();
        while let Some((&flag, rest)) = input.split_first() {
            if !b"#0-+ '".contains(&flag) {
                break;
            }
            flags.push(char::from(flag));
            *input = rest;
        }
        let width = self.size(input)?;
        if width < 0 {
            flags.push('-')
        }
        let width = width.unsigned_abs() as usize;
        let precision = if let Some(rest) = input.strip_prefix(b".") {
            *input = rest;
            usize::try_from(self.size(input)?).ok()
        } else {
            None
        };
        // All integer conversions already use the widest supported type.
        while input.first().is_some_and(|b| b"hlLjzt".contains(b)) {
            *input = &input[1..];
        }
        let kind = if let Some((&b, rest)) = input.split_first() {
            *input = rest;
            char::from(b)
        } else {
            '\0'
        };
        let bad = || {
            invalid(format!(
                "%{}: invalid conversion specification",
                std::str::from_utf8(&original[..original.len() - input.len()])
                    .map(str::to_owned)
                    .unwrap_or_else(|_| original[..original.len() - input.len()]
                        .escape_ascii()
                        .to_string())
            ))
        };
        let text = "bcqs".contains(kind);
        if !(self.shell && text)
            && (flags.contains('\'') && !"diufFgG".contains(kind)
                || flags.contains('#') && !"oxXaAeEfFgG".contains(kind)
                || flags.contains('0') && "cs".contains(kind)
                || precision.is_some() && kind == 'c')
        {
            return Err(bad());
        }
        let plain = flags.is_empty() && width == 0 && precision.is_none();
        let left = flags.contains('-');
        match kind {
            'b' | 'q' if self.shell || plain => {
                let mut data = Vec::new();
                let result = match self.get(index) {
                    None => Ok(true),
                    Some(value) if kind == 'b' => escape::expand(&mut data, value, Mode::Argument),
                    Some(value) => {
                        data = Style::ShellEscape.quote_bytes(value);
                        Ok(true)
                    }
                };
                data.truncate(precision.unwrap_or(data.len()));
                pad(out, &data, width, left)?;
                return result;
            }
            'c' | 's' => {
                let value = self.get(index).unwrap_or_default();
                let data = if kind == 'c' {
                    value.get(..1).unwrap_or(b"\0")
                } else {
                    &value[..precision.unwrap_or(value.len()).min(value.len())]
                };
                pad(out, data, width, left)?;
            }
            k if "diouxXaAeEfFgG".contains(k) => {
                let value = self.numeric(index, k);
                let suffix = precision.map_or_else(String::new, |n| format!(".{n}"));
                let width = if width == 0 {
                    String::new()
                } else {
                    width.to_string()
                };
                let spec = format!("%{flags}{width}{suffix}{k}");
                let number = bu_fmt::number(&spec, &value).ok_or_else(bad)?;
                out.write_all(number.as_bytes())?;
            }
            _ => return Err(bad()),
        }
        Ok(true)
    }
}

fn pad(out: &mut impl Write, data: &[u8], width: usize, left: bool) -> io::Result<()> {
    let blanks = " ".repeat(width.saturating_sub(data.len()));
    if left {
        out.write_all(data)?;
        out.write_all(blanks.as_bytes())
    } else {
        out.write_all(blanks.as_bytes())?;
        out.write_all(data)
    }
}

fn integer(text: &str, signed: bool) -> (String, usize) {
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (base, tail) = if (unsigned.starts_with("0x") || unsigned.starts_with("0X"))
        && unsigned
            .as_bytes()
            .get(2)
            .is_some_and(u8::is_ascii_hexdigit)
    {
        (16, &unsigned[2..])
    } else if unsigned.starts_with('0') {
        (8, unsigned)
    } else {
        (10, unsigned)
    };
    let count = tail.chars().take_while(|c| c.is_digit(base)).count();
    if count == 0 {
        return ("0".into(), 0);
    }
    let end = text.len() - tail.len() + count;
    let number = bu_fmt::number(if signed { "%d" } else { "%u" }, &text[..end]);
    (number.unwrap_or_default(), end)
}

fn floating(text: &str) -> (String, usize) {
    if let Some((value, used)) = bu_fmt::hex_prefix(text) {
        return (value.to_string(), used);
    }
    let mut tail = text.strip_prefix(['+', '-']).unwrap_or(text);
    for word in ["infinity", "inf", "nan"] {
        if tail
            .get(..word.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(word))
        {
            let n = text.len() - tail.len() + word.len();
            return (text[..n].to_owned(), n);
        }
    }
    let trim = |c: char| c.is_ascii_digit();
    let before = tail.trim_start_matches(trim);
    let mut any = tail.len() != before.len();
    tail = before;
    if let Some(rest) = tail.strip_prefix('.') {
        tail = rest.trim_start_matches(trim);
        any |= rest.len() != tail.len();
    }
    if !any {
        return ("0".into(), 0);
    }
    if let Some(rest) = tail.strip_prefix(['e', 'E']) {
        let rest = rest.strip_prefix(['+', '-']).unwrap_or(rest);
        let digits = rest.trim_start_matches(trim);
        if digits.len() != rest.len() {
            tail = digits
        }
    }
    let n = text.len() - tail.len();
    (text[..n].to_owned(), n)
}

fn render(
    out: &mut impl Write,
    format: &[u8],
    mut values: &[OsString],
    shell: bool,
) -> io::Result<bool> {
    let mut failed = false;
    loop {
        let mut args = Arguments {
            values,
            next: 0,
            used: 0,
            failed,
            shell,
        };
        let mut input = format;
        while let Some(i) = input.iter().position(|b| matches!(b, b'%' | b'\\')) {
            out.write_all(&input[..i])?;
            let marker = input[i];
            input = &input[i + 1..];
            if marker == b'\\' {
                if !escape::one(out, &mut input, Mode::Format)? {
                    return Ok(args.failed);
                }
            } else if let Some(rest) = input.strip_prefix(b"%") {
                out.write_all(b"%")?;
                input = rest;
            } else if !args.field(out, &mut input)? {
                return Ok(args.failed);
            }
        }
        out.write_all(input)?;
        failed = args.failed;
        if args.used >= values.len() {
            return Ok(failed);
        }
        if args.used == 0 && shell {
            return Ok(failed);
        }
        if args.used == 0 {
            let first = String::from_utf8(Style::Locale.quote_bytes(values[0].as_bytes()))
                .expect("locale quoting escapes invalid bytes");
            DIAG.error(
                format_args!("warning: ignoring excess arguments, starting with {first}"),
                0,
            );
            return Ok(failed);
        }
        values = &values[args.used..];
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run(argv, false)
}

/// The built-in of a shell. The GNU command refuses flags that a conversion
/// of text does not use, a width or a precision for `%b`, and a quote alone as
/// a number, and it warns about text that it leaves out.
pub fn builtin(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run(argv, true)
}

fn run(argv: impl Iterator<Item = OsString>, shell: bool) -> ExitCode {
    if let Err(err) = bu_sys::default_sigpipe() {
        return DIAG.error(err, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    match bu_opt::information(args.iter().cloned()) {
        Some(Info::Help) => return DIAG.help(HELP, 0),
        Some(Info::Version) => return DIAG.version(env!("CARGO_PKG_VERSION"), 0),
        None => {}
    }
    let args = if args.first().is_some_and(|s| s == "--") {
        &args[1..]
    } else {
        &args
    };
    let Some((format, values)) = args.split_first() else {
        return if shell {
            DIAG.error("usage: printf format [arguments]", TROUBLE)
        } else {
            DIAG.usage("missing operand", FAILURE)
        };
    };
    let mut failed = false;
    let result = bu_io::stdout(|out| {
        match render(out, format.as_bytes(), values, shell) {
            Ok(status) => failed = status,
            Err(err) if err.kind() == io::ErrorKind::InvalidInput => {
                // A malformed later field does not discard earlier output.
                DIAG.error(err, 1);
                failed = true;
            }
            Err(err) => return Err(err),
        }
        Ok(())
    });
    DIAG.finish(result, u8::from(failed))
}
