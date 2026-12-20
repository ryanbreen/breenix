//! Keep decimal operands exact through iteration. Only printf conversions
//! and hexadecimal input need the floating-point formatter.
#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_num::Number;
use bu_opt::{Arg, Spec};
use bu_quote::Style::Locale;
use std::{io::Write, os::unix::ffi::OsStrExt, process::ExitCode};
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
    left: Vec<u8>,
    spec: String,
    right: Vec<u8>,
}
fn quote(s: &[u8]) -> String {
    String::from_utf8(Locale.quote_bytes(s)).expect("locale quoting escapes malformed bytes")
}
impl Format {
    fn parse(s: &[u8]) -> Result<Self, String> {
        let mut left = Vec::new();
        let mut part = Vec::new();
        let mut spec = None;
        let mut it = s.iter().copied().peekable();
        while let Some(c) = it.next() {
            if c != b'%' {
                part.push(c);
                continue;
            }
            if it.next_if_eq(&b'%').is_some() {
                part.push(b'%');
                continue;
            }
            if spec.is_some() {
                return Err("format string has too many % directives".into());
            }
            left = std::mem::take(&mut part);
            let mut field = "%".to_owned();
            while let Some(c) = it.next_if(|c| b"-+ #0'.123456789".contains(c)) {
                field.push(char::from(c))
            }
            it.next_if_eq(&b'L');
            let kind = char::from(it.next().ok_or("format string ends in %")?);
            field.push(kind);
            if !"aAeEfFgG".contains(kind) || bu_fmt::number(&field, "0").is_none() {
                return Err(format!("format {} has unknown %{kind} directive", quote(s)));
            }
            spec = Some(field);
        }
        Ok(Self {
            left,
            spec: spec.ok_or_else(|| format!("format {} has no % directive", quote(s)))?,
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
fn run(argv: impl Iterator<Item = std::ffi::OsString>) -> Result<ExitCode, String> {
    let d = Diagnostics("seq");
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::parse_native(OPTIONS, &args, true, |s| {
        s.get(1).is_some_and(|b| b.is_ascii_digit() || *b == b'.')
            || s.eq_ignore_ascii_case(b"-inf")
            || s.eq_ignore_ascii_case(b"-infinity")
    }) {
        Ok(p) => p,
        Err(e) => return Ok(d.usage_os(&e, 1)),
    };
    let mut fmt = None;
    let mut sep: &[u8] = b"\n";
    let mut equal = false;
    for o in parsed.options {
        match o.name {
            "help" => return Ok(d.help(HELP, 0)),
            "version" => return Ok(d.version(env!("CARGO_PKG_VERSION"), 0)),
            "format" => {
                fmt = Some(match Format::parse(o.value.unwrap().as_bytes()) {
                    Ok(f) => f,
                    Err(msg) => return Ok(d.error(msg, 1)),
                })
            }
            "separator" => sep = o.value.unwrap().as_bytes(),
            _ => equal = true,
        }
    }
    if equal && fmt.is_some() {
        return Err("format string may not be specified when printing equal width strings".into());
    }
    let words: Vec<_> = parsed
        .operands
        .iter()
        .map(|s| {
            s.to_str()
                .ok_or_else(|| format!("invalid floating point argument: {}", quote(s.as_bytes())))
        })
        .collect::<Result<_, _>>()?;
    let (first, step, last): (&str, &str, &str) = match &words[..] {
        [] => return Err("missing operand".into()),
        [end] => ("1", "1", end),
        [a, end] => (a, "1", end),
        [a, b, end] => (a, b, end),
        _ => return Err(format!("extra operand {}", Locale.quote(words[3]))),
    };
    let parse = |s: &str| {
        decimal(s.trim_start())
            .ok_or_else(|| format!("invalid floating point argument: {}", Locale.quote(s)))
    };
    let infinite = |s: &str| {
        matches!(
            s.trim_start_matches(['+', '-'])
                .to_ascii_lowercase()
                .as_str(),
            "inf" | "infinity"
        )
    };
    let single = infinite(step);
    let by = if single {
        parse(if step.starts_with('-') { "-1" } else { "1" })?
    } else {
        parse(step)?
    };
    if by.is_zero() {
        return Err(format!(
            "invalid Zero increment value: {}",
            Locale.quote(step)
        ));
    }
    let end = if infinite(last) {
        if last.starts_with('-') != by.is_negative() {
            return Ok(ExitCode::SUCCESS);
        }
        None
    } else {
        Some(parse(last)?)
    };
    if infinite(first) {
        if first.starts_with('-') == by.is_negative() && end.is_some() {
            return Ok(ExitCode::SUCCESS);
        }
        return Err(format!(
            "invalid floating point argument: {}",
            Locale.quote(first)
        ));
    }
    let mut x = parse(first)?;
    if fmt.is_none()
        && [first, step, last]
            .iter()
            .any(|s| bu_fmt::hex_prefix(s).is_some())
    {
        fmt = Some(Format::parse(b"%g")?);
    }
    let scale = x.scale().max(by.scale());
    let width = if equal {
        // Parsing loses leading zeroes and the sign of negative zero.
        // Move the decimal point before counting the output columns.
        let columns = |word: &str, value: &Number| {
            let word = word.trim_start();
            let sign = usize::from(word.starts_with('-'));
            let digits = word.trim_start_matches(['+', '-']);
            let (mantissa, exponent) = digits
                .split_once(['e', 'E'])
                .map_or((digits, 0), |(m, e)| (m, e.parse::<isize>().unwrap_or(0)));
            let whole = mantissa.find('.').unwrap_or(mantissa.len());
            let fraction = scale + usize::from(scale != 0);
            fixed(value, scale)
                .len()
                .max(sign + whole.saturating_add_signed(exponent).max(1) + fraction)
        };
        columns(first, &x).max(end.as_ref().map_or(0, |n| columns(last, n)))
    } else {
        0
    };
    // Integer progressions can exceed the exact range of binary64.
    let floating = fmt
        .as_ref()
        .filter(|_| scale != 0 || end.as_ref().is_some_and(|n| n.scale() != 0))
        .and_then(|_| {
            let as_float = |n: &Number| n.to_string().parse::<f64>().ok().filter(|v| v.is_finite());
            let (a, b, z) = (as_float(&x)?, as_float(&by)?, as_float(end.as_ref()?)?);
            (b != 0.0).then_some((a, b, z))
        });
    Ok(d.finish(
        bu_io::stdout(|out| {
            // Common positive integer sequences need no big-number allocations.
            if fmt.is_none() && !single && scale == 0 && !first.starts_with('-') {
                if let (Ok(a), Ok(b), Ok(z)) = (
                    first.parse::<u64>(),
                    step.parse::<u64>(),
                    last.parse::<u64>(),
                ) {
                    let mut n = a;
                    while n <= z {
                        if n != a {
                            out.write_all(sep)?;
                        }
                        write!(out, "{n:0width$}")?;
                        let Some(next) = n.checked_add(b) else {
                            break;
                        };
                        n = next;
                    }
                    if a <= z {
                        out.write_all(b"\n")?;
                    }
                    return Ok(());
                }
            }
            let mut index = 0u64;
            let mut previous = String::new();
            loop {
                let negative_zero = index == 0 && x.is_zero() && first.starts_with('-');
                let mut final_field = false;
                let value = if let Some((a, b, z)) = floating {
                    let v = if index == 0 { a } else { a + b * index as f64 };
                    if (b < 0.0 && v < z) || (b > 0.0 && v > z) {
                        if index == 0 {
                            break;
                        }
                        final_field = true;
                    }
                    Some(v)
                } else {
                    if end
                        .as_ref()
                        .is_some_and(|n| if by.is_negative() { x < *n } else { x > *n })
                    {
                        break;
                    }
                    None
                };
                if let Some(f) = &fmt {
                    let input = if negative_zero {
                        "-0".into()
                    } else {
                        value.map_or_else(|| x.to_string(), |v| v.to_string())
                    };
                    let field = bu_fmt::number(&f.spec, &input)
                        .ok_or_else(|| std::io::Error::other("invalid conversion"))?;
                    if final_field {
                        // One rounded step can overshoot a decimal endpoint.
                        let z = floating.unwrap().2;
                        if previous == field || field.parse::<f64>().ok() != Some(z) {
                            break;
                        }
                    }
                    if index != 0 {
                        out.write_all(sep)?;
                    }
                    out.write_all(&f.left)?;
                    out.write_all(field.as_bytes())?;
                    out.write_all(&f.right)?;
                    previous = field;
                } else {
                    if index != 0 {
                        out.write_all(sep)?;
                    }
                    let mut s = fixed(&x, scale);
                    if negative_zero {
                        s.insert(0, '-');
                    }
                    let body = s.strip_prefix('-').unwrap_or(&s);
                    if body.len() != s.len() {
                        out.write_all(b"-")?
                    }
                    bu_io::pad(out, b'0', width.saturating_sub(s.len()))?;
                    out.write_all(body.as_bytes())?;
                }
                index += 1;
                if single || final_field {
                    break;
                }
                if floating.is_none() {
                    x = x.add(&by);
                }
            }
            if index != 0 {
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
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let d = Diagnostics("seq");
    if let Err(e) = bu_sys::default_sigpipe() {
        return d.error(e, 1);
    }
    run(argv).unwrap_or_else(|e| d.usage(e, 1))
}
