//! Keep decimal operands exact through iteration. Only printf conversions
//! and hexadecimal input need the floating-point formatter.
use bu_diag::Diagnostics;
use bu_num::Number;
use bu_opt::{Arg, Spec};
use bu_quote::Style::Locale;
use std::{io::Write, process::ExitCode};
const OPTIONS: &[Spec] = &[
    Spec::new("format", Some('f'), Arg::Required),
    Spec::new("separator", Some('s'), Arg::Required),
    Spec::new("equal-width", Some('w'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
fn decimal(s: &str) -> Option<Number> {
    if let Some((x, len)) = bu_fmt::hex_prefix(s) {
        return (len == s.len())
            .then(|| x.to_string().parse().ok())
            .flatten();
    }
    if let Some((m, e)) = s.split_once(['e', 'E']) {
        let n: Number = m.parse().ok()?;
        let exponent: i64 = e.parse().ok()?;
        if exponent.unsigned_abs() > 10000 {
            return None;
        }
        let scale = n.scale().saturating_add_signed(-exponent as isize);
        let power: Number = "10".parse().ok()?;
        let factor = power.pow(exponent, scale).ok()?;
        return Some(n.mul(&factor, scale).rescale(scale));
    }
    s.parse().ok()
}
struct Format {
    left: String,
    spec: String,
    right: String,
}
impl Format {
    fn parse(s: &str) -> Result<Self, String> {
        let mut left = String::new();
        let mut part = String::new();
        let mut spec = None;
        let mut it = s.chars().peekable();
        while let Some(c) = it.next() {
            if c != '%' {
                part.push(c);
                continue;
            }
            if it.next_if_eq(&'%').is_some() {
                part.push('%');
                continue;
            }
            if spec.is_some() {
                return Err("format string has too many % directives".into());
            }
            left = std::mem::take(&mut part);
            let mut field = "%".to_owned();
            while let Some(c) = it.next_if(|c| "-+ #0'.123456789".contains(*c)) {
                field.push(c)
            }
            it.next_if_eq(&'L');
            let kind = it.next().ok_or("format string ends in %")?;
            field.push(kind);
            if !"aAeEfFgG".contains(kind) || bu_fmt::number(&field, "0").is_none() {
                return Err(format!(
                    "format {} has unknown %{kind} directive",
                    Locale.quote(s)
                ));
            }
            spec = Some(field);
        }
        Ok(Self {
            left,
            spec: spec.ok_or_else(|| format!("format {} has no % directive", Locale.quote(s)))?,
            right: part,
        })
    }
}
fn fixed(n: &Number, scale: usize) -> String {
    let mut s = n.rescale(scale).to_string();
    if n.is_zero() && scale > 0 {
        s.push('.');
        s.push_str(&"0".repeat(scale))
    }
    if s.starts_with('.') {
        s.insert(0, '0')
    } else if s.starts_with("-.") {
        s.insert(1, '0')
    }
    s
}
fn run() -> Result<ExitCode, String> {
    let d = Diagnostics("seq");
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    // Stop option scanning at a negative operand, including -.5.
    let mut value = false;
    for i in 0..args.len() {
        if value {
            value = false;
            continue;
        }
        let s = args[i].to_string_lossy();
        if !s.starts_with('-') || s == "--" {
            break;
        }
        if s.as_bytes()
            .get(1)
            .is_some_and(|b| b.is_ascii_digit() || *b == b'.')
            || s.eq_ignore_ascii_case("-inf")
        {
            args.insert(i, "--".into());
            break;
        }
        value = if let Some(long) = s.strip_prefix("--") {
            "format".starts_with(long) || "separator".starts_with(long)
        } else {
            matches!(s.trim_start_matches('-').trim_start_matches('w'), "f" | "s")
        };
    }
    let parsed = bu_opt::parse(OPTIONS, &args, true)?;
    let mut fmt = None;
    let mut sep = "\n".to_owned();
    let mut equal = false;
    for o in parsed.options {
        match o.name {
            "help" => return Ok(d.help(HELP, 0)),
            "version" => return Ok(d.version(env!("CARGO_PKG_VERSION"), 0)),
            "format" => {
                fmt = Some(match Format::parse(&o.value.unwrap().to_string_lossy()) {
                    Ok(f) => f,
                    Err(msg) => return Ok(d.error(msg, 1)),
                })
            }
            "separator" => sep = o.value.unwrap().to_string_lossy().into_owned(),
            _ => equal = true,
        }
    }
    if equal && fmt.is_some() {
        return Err("format string may not be specified when printing equal width strings".into());
    }
    let words: Vec<_> = parsed
        .operands
        .iter()
        .map(|s| s.to_string_lossy())
        .collect();
    let (first, step, last): (&str, &str, &str) = match &words[..] {
        [] => return Err("missing operand".into()),
        [end] => ("1", "1", end),
        [a, end] => (a, "1", end),
        [a, b, end] => (a, b, end),
        _ => return Err(format!("extra operand {}", Locale.quote(&words[3]))),
    };
    let parse = |s: &str| {
        decimal(s.trim_start())
            .ok_or_else(|| format!("invalid floating point argument: {}", Locale.quote(s)))
    };
    let mut x = parse(first)?;
    let by = parse(step)?;
    if by.is_zero() {
        return Err(format!(
            "invalid Zero increment value: {}",
            Locale.quote(step)
        ));
    }
    let end = if matches!(
        last.to_ascii_lowercase().as_str(),
        "inf" | "+inf" | "infinity" | "+infinity" | "-inf" | "-infinity"
    ) {
        if last.starts_with('-') != by.is_negative() {
            return Ok(ExitCode::SUCCESS);
        }
        None
    } else {
        Some(parse(last)?)
    };
    if fmt.is_none()
        && [first, step, last]
            .iter()
            .any(|s| bu_fmt::hex_prefix(s).is_some())
    {
        fmt = Some(Format::parse("%g")?);
    }
    let scale = x.scale().max(by.scale());
    let width = if equal {
        fixed(&x, scale)
            .len()
            .max(end.as_ref().map_or(0, |n| fixed(n, scale).len()))
    } else {
        0
    };
    Ok(d.finish(
        bu_io::stdout(|out| {
            let mut started = false;
            while end
                .as_ref()
                .is_none_or(|n| if by.is_negative() { x >= *n } else { x <= *n })
            {
                if started {
                    out.write_all(sep.as_bytes())?
                }
                started = true;
                if let Some(f) = &fmt {
                    let field = bu_fmt::number(&f.spec, &x.to_string())
                        .ok_or_else(|| std::io::Error::other("invalid conversion"))?;
                    write!(out, "{}{}{}", f.left, field, f.right)?;
                } else {
                    let s = fixed(&x, scale);
                    let body = s.strip_prefix('-').unwrap_or(&s);
                    if body.len() != s.len() {
                        out.write_all(b"-")?
                    }
                    bu_io::pad(out, b'0', width.saturating_sub(s.len()))?;
                    out.write_all(body.as_bytes())?;
                }
                x = x.add(&by);
            }
            if started {
                out.write_all(b"\n")?
            }
            Ok(())
        }),
        0,
    ))
}
const HELP: &str = "Usage: seq [OPTION]... [FIRST [STEP]] LAST
Count from FIRST (default 1) by STEP (default 1) through LAST.
  -w, --equal-width     pad with zeros
  -s, --separator TEXT  place TEXT between numbers
  -f, --format FORMAT   use one floating-point conversion
";
fn main() -> ExitCode {
    let d = Diagnostics("seq");
    if let Err(e) = bu_sys::default_sigpipe() {
        return d.error(e, 1);
    }
    run().unwrap_or_else(|e| d.usage(e, 1))
}
