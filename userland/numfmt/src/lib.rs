//! Reformat selected numeric fields (GNU coreutils manual, section 26.2).
#![forbid(unsafe_code)]

use bu_diag::Diagnostics;
use bu_human::Scale;
use bu_num::Number;
use bu_opt::{Arg, Spec};
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, Write};
use std::ops::RangeInclusive;
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

const HELP: &str = "\
Usage: numfmt [OPTION]... [NUMBER]...
Convert operands or numeric fields from standard input. Use -- before negative operands.
      --from=UNIT          Read none, si (1000), iec (1024), iec-i (1024 with i),
                           or auto (si unless the suffix ends in i)
      --to=UNIT            Write none, si, iec, or iec-i
      --from-unit=N        Multiply by N before conversion
      --to-unit=N          Divide by N before display
      --field=LIST         Select columns by number or range, e.g. 1,3-5,7-
  -d, --delimiter=C        Separate columns with C instead of blanks
      --format=FMT         Wrap a single %f conversion with literal text
      --grouping           Use the locale thousands separator, if present
      --debug              Explain ineffective options and conversion failures
      --padding=N          Set field width, negative for left alignment
      --header[=N]         Copy the first N input records as is (default one)
      --suffix=TEXT        Strip TEXT if present, then add it after conversion
      --invalid=MODE       On error, abort (default), fail, warn, or ignore
      --round=METHOD       Round from-zero, towards-zero, up, down, or nearest
  -z, --zero-terminated    End records with a zero byte
      --help               Show usage
      --version            Show release
";
const OPTIONS: &[Spec] = &[
    Spec::new("from", None, Arg::Required),
    Spec::new("to", None, Arg::Required),
    Spec::new("from-unit", None, Arg::Required),
    Spec::new("to-unit", None, Arg::Required),
    Spec::new("field", None, Arg::Required),
    Spec::new("delimiter", Some('d'), Arg::Required),
    Spec::new("format", None, Arg::Required),
    Spec::new("grouping", None, Arg::Flag),
    Spec::new("debug", None, Arg::Flag),
    Spec::new("padding", None, Arg::Required),
    Spec::new("header", None, Arg::Optional),
    Spec::new("suffix", None, Arg::Required),
    Spec::new("invalid", None, Arg::Required),
    Spec::new("round", None, Arg::Required),
    Spec::new("zero-terminated", Some('z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
const PREFIXES: &[u8] = b"KMGTPEZYRQ";
const DIAG: Diagnostics = Diagnostics("numfmt");

#[derive(Default)]
struct Format {
    before: String,
    after: String,
    width: Option<isize>,
    precision: Option<usize>,
    zero: bool,
    grouping: bool,
}

impl Format {
    fn parse(mut text: &str) -> Option<Self> {
        let mut f = Self::default();
        while let Some((literal, rest)) = text.split_once('%') {
            f.before.push_str(literal);
            if let Some(tail) = rest.strip_prefix('%') {
                f.before.push('%');
                text = tail;
                continue;
            }
            let (spec, tail) = rest.split_once('f')?;
            let spec = if let Some(s) = spec.strip_prefix('\'') {
                f.grouping = true;
                s
            } else {
                spec
            };
            let width = if let Some((w, p)) = spec.split_once('.') {
                f.precision = Some(p.parse::<usize>().ok().filter(|&n| n <= 1000)?);
                w
            } else {
                spec
            };
            f.zero = width.starts_with('0');
            if !width.is_empty() {
                f.width = Some(
                    width
                        .parse::<isize>()
                        .ok()
                        .filter(|n| n.unsigned_abs() <= 1_000_000)?,
                );
            }
            if tail.replace("%%", "").contains('%') {
                return None;
            }
            f.after = tail.replace("%%", "%");
            return Some(f);
        }
        None
    }
}

struct Options<'a> {
    format: Format,
    debug: bool,
    from: &'static str,
    to: Option<Scale>,
    multiplier: Number,
    divisor: Number,
    fields: Vec<RangeInclusive<usize>>,
    delimiter: Option<u8>,
    padding: Option<isize>,
    header: usize,
    suffix: &'a [u8],
    invalid: &'static str,
    round: &'static str,
    term: u8,
}

fn quoted(bytes: &[u8]) -> String {
    bu_quote::locale(OsStr::from_bytes(bytes))
}

fn fields(arg: &OsStr) -> Result<Vec<RangeInclusive<usize>>, String> {
    let invalid = || format!("invalid field value {}", bu_quote::locale(arg));
    let mut ranges = Vec::new();
    for spec in arg.to_str().ok_or_else(invalid)?.split([',', ' ', '\t']) {
        let (a, b) = spec.split_once('-').unwrap_or((spec, spec));
        if spec.is_empty() {
            return Err("fields are numbered from 1".into());
        }
        let start = if a.is_empty() {
            1
        } else {
            a.parse().map_err(|_| invalid())?
        };
        let end = if b.is_empty() {
            usize::MAX
        } else {
            b.parse().map_err(|_| invalid())?
        };
        if start == 0 || end == 0 {
            return Err("fields are numbered from 1".into());
        }
        if end < start {
            return Err("invalid decreasing range".into());
        }
        ranges.push(start..=end);
    }
    Ok(ranges)
}

fn choice(name: &str, arg: &OsStr, choices: &[&'static str]) -> Result<&'static str, ExitCode> {
    let matches: Vec<_> = choices
        .iter()
        .copied()
        .filter(|s| s.as_bytes().starts_with(arg.as_bytes()))
        .collect();
    if let Some(exact) = matches.iter().find(|s| **s == arg) {
        return Ok(exact);
    }
    if let [value] = matches.as_slice() {
        return Ok(value);
    }
    let kind = if matches.is_empty() {
        "invalid"
    } else {
        "ambiguous"
    };
    let mut msg = format!(
        "{kind} argument {} for {}\nValid arguments are:",
        bu_quote::locale(arg),
        bu_quote::locale(format!("--{name}"))
    );
    for value in choices {
        msg.push_str(&format!("\n  - {}", bu_quote::locale(value)));
    }
    Err(DIAG.usage(msg, 1))
}

fn integer(value: u128) -> Number {
    value.to_string().parse().expect("decimal digits")
}

fn options<'a>(parsed: bu_opt::Parsed<'a>) -> Result<(Options<'a>, Vec<&'a OsStr>), ExitCode> {
    let mut opts = Options {
        format: Format::default(),
        debug: false,
        from: "none",
        to: None,
        multiplier: integer(1),
        divisor: integer(1),
        fields: Vec::new(),
        delimiter: None,
        padding: None,
        header: 0,
        suffix: b"",
        invalid: "abort",
        round: "from-zero",
        term: b'\n',
    };
    let mut grouping = false;
    let mut formatted = false;
    for opt in parsed.options {
        let arg = opt.value.unwrap_or_default();
        let bad = || {
            DIAG.error(
                format_args!("invalid {} value {}", opt.name, bu_quote::locale(arg)),
                1,
            )
        };
        match opt.name {
            "help" => return Err(DIAG.help(HELP, 0)),
            "version" => return Err(DIAG.version(env!("CARGO_PKG_VERSION"), 0)),
            "from" => opts.from = choice("from", arg, &["none", "auto", "si", "iec", "iec-i"])?,
            "to" => {
                opts.to = match choice("to", arg, &["none", "si", "iec", "iec-i"])? {
                    "si" => Some(Scale::Si),
                    "iec" => Some(Scale::Iec),
                    "iec-i" => Some(Scale::IecI),
                    _ => None,
                }
            }
            "from-unit" | "to-unit" => {
                let (value, _) = parse(arg.as_bytes(), "auto").map_err(|_| bad())?;
                if value.is_negative() || value.is_zero() || value.scale() != 0 {
                    return Err(bad());
                }
                if opt.name == "to-unit" {
                    opts.divisor = value;
                } else {
                    opts.multiplier = value;
                }
            }
            "field" => {
                if !opts.fields.is_empty() {
                    return Err(DIAG.error("multiple field specifications", 1));
                }
                opts.fields = fields(arg).map_err(|e| DIAG.usage(e, 1))?;
            }
            "delimiter" => {
                opts.delimiter = Some(match arg.as_bytes() {
                    [] => 0,
                    [b] => *b,
                    _ => return Err(DIAG.error("the delimiter must be a single character", 1)),
                })
            }
            "format" => {
                opts.format = arg.to_str().and_then(Format::parse).ok_or_else(bad)?;
                formatted = true;
            }
            "debug" => opts.debug = true,
            "grouping" => grouping = true,
            "padding" => {
                opts.padding = Some(
                    arg.to_str()
                        .and_then(|s| s.parse::<isize>().ok())
                        .filter(|n| *n != 0 && *n != isize::MIN)
                        .ok_or_else(bad)?,
                )
            }
            "header" => {
                opts.header = if opt.value.is_none() {
                    1
                } else {
                    arg.to_str()
                        .and_then(|s| s.parse().ok())
                        .filter(|&n| n != 0)
                        .ok_or_else(bad)?
                }
            }
            "suffix" => opts.suffix = arg.as_bytes(),
            "invalid" => {
                opts.invalid = choice("invalid", arg, &["abort", "fail", "warn", "ignore"])?
            }
            "round" => {
                opts.round = choice(
                    "round",
                    arg,
                    &["up", "down", "from-zero", "towards-zero", "nearest"],
                )?
            }
            "zero-terminated" => opts.term = 0,
            _ => unreachable!(),
        }
    }
    // The portable C and C.UTF-8 locales have no grouping separator.
    grouping |= opts.format.grouping;
    if grouping && opts.to.is_some() {
        return Err(DIAG.error("grouping cannot be combined with --to", 1));
    }
    if opts.debug {
        if grouping {
            eprintln!("numfmt: grouping has no effect in this locale");
        } else if !formatted
            && opts.to.is_none()
            && opts.from == "none"
            && opts.padding.is_none()
            && opts.multiplier == integer(1)
            && opts.divisor == integer(1)
        {
            eprintln!("numfmt: no conversion option specified");
        }
    }
    if opts.fields.is_empty() {
        opts.fields.push(1..=1);
    }
    Ok((opts, parsed.operands))
}

// Return the scaled value and the number of decimal places to retain on
// unscaled output. A unit suffix requests conversion to whole base units.
fn parse(input: &[u8], from: &str) -> Result<(Number, usize), String> {
    let mut end = usize::from(input.starts_with(b"-"));
    while input.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
    }
    // The Linux reference rejects magnitudes with more than 33 integer
    // digits before suffix conversion. Bound work before decimal arithmetic.
    let digits = input[..end].strip_prefix(b"-").unwrap_or(&input[..end]);
    if digits.iter().skip_while(|&&digit| digit == b'0').count() > 33 {
        return Err(format!(
            "value too large to be converted: {}",
            quoted(input)
        ));
    }
    let bad = || format!("invalid number: {}", quoted(input));
    if input.get(end) == Some(&b'.') {
        end += 1;
        if !input.get(end).is_some_and(u8::is_ascii_digit) {
            return Err(bad());
        }
        while input.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
    }
    let number = std::str::from_utf8(&input[..end])
        .map_err(|_| bad())?
        .parse::<Number>()
        .map_err(|_| bad())?;
    let tail = input[end..].trim_ascii_start();
    let Some((&unit, mut rest)) = tail.split_first() else {
        let places = number.scale();
        return Ok((number, places));
    };
    let unit = if unit == b'k' { b'K' } else { unit };
    let Some(index) = PREFIXES.iter().position(|&u| u == unit) else {
        return Err(format!("invalid suffix in input: {}", quoted(input)));
    };
    if from == "none" {
        return Err(format!(
            "rejecting suffix in input: {} (consider using --from)",
            quoted(input)
        ));
    }
    let mut base: u128 = if from == "iec" { 1024 } else { 1000 };
    if matches!(from, "auto" | "iec-i") {
        if let Some(bytes) = rest.strip_prefix(b"i") {
            base = 1024;
            rest = bytes;
        } else if from == "iec-i" {
            return Err(format!(
                "missing 'i' suffix in input: {} (e.g Ki/Mi/Gi)",
                quoted(input)
            ));
        }
    }
    if !rest.is_empty() {
        return Err(format!(
            "invalid suffix in input {}: {}",
            quoted(input),
            quoted(rest)
        ));
    }
    Ok((number.mul(&integer(base.pow(index as u32 + 1)), 0), 0))
}

impl Options<'_> {
    fn convert(&self, input: &[u8]) -> Result<String, String> {
        let input = input.strip_suffix(self.suffix).unwrap_or(input);
        let (number, mut precision) = parse(input, self.from)?;
        let negative = number.is_negative();
        let magnitude = if negative {
            Number::default().sub(&number)
        } else {
            number
        };
        let value = magnitude.mul(&self.multiplier, 0);
        let mut divisor = self.divisor.clone();
        let mut prefix = 0;
        let mut sign = if negative { "-" } else { "" };
        if let Some(scale) = self.to {
            let base = integer(if scale == Scale::Si { 1000 } else { 1024 });
            while prefix < PREFIXES.len() && value >= divisor.mul(&base, 0) {
                divisor = divisor.mul(&base, 0);
                prefix += 1;
            }
            precision = usize::from(prefix > 0 && value < divisor.mul(&integer(10), 0));
        }
        // Without an explicit precision the reference rounds a single
        // significant digit to tenths before displaying whole base units.
        let tenths = self.to.is_some()
            && prefix == 0
            && self.format.precision.is_none()
            && value < divisor.mul(&integer(10), 0);
        if tenths {
            precision = 1;
        } else if let Some(places) = self.format.precision {
            precision = if self.to.is_some() && prefix == 0 {
                0
            } else {
                places
            };
        }
        // Keep the discarded fraction exact, including when conversion
        // crosses a prefix boundary. The divisor is always positive.
        let (mut q, r) = value
            .div_rem(&divisor, precision)
            .expect("positive divisor");
        let step = if precision == 0 {
            integer(1)
        } else {
            format!("0.{}1", "0".repeat(precision - 1)).parse().unwrap()
        };
        let next = q.add(&step);
        let increment = match self.round {
            "nearest" => r.add(&r) >= divisor.mul(&step, precision),
            "down" => negative,
            "up" => !negative,
            "towards-zero" => false,
            _ if self.to.is_some()
                && prefix == 0
                && !tenths
                && self.format.precision.is_none()
                && !r.is_zero() =>
            {
                // Below the first prefix, ordinary decimal formatting handles
                // fractions unless rounding would promote the unit.
                let twice = r.add(&r);
                twice > divisor
                    || (twice == divisor && q.to_string().ends_with(['1', '3', '5', '7', '9']))
                    || next
                        == integer(if self.to == Some(Scale::Si) {
                            1000
                        } else {
                            1024
                        })
            }
            _ => true,
        };
        if increment && !r.is_zero() {
            q = next;
        }
        if tenths {
            let (whole, frac) = q.div_rem(&integer(1), 0).expect("unit divisor");
            let twice = frac.add(&frac);
            q = if twice > integer(1)
                || (twice == integer(1) && whole.to_string().ends_with(['1', '3', '5', '7', '9']))
            {
                whole.add(&integer(1))
            } else {
                whole
            };
            precision = 0;
        }
        let mut suffix = String::new();
        if let Some(scale) = self.to {
            let base = integer(if scale == Scale::Si { 1000 } else { 1024 });
            if q == base && prefix < PREFIXES.len() {
                q = integer(1).rescale(1);
                prefix += 1;
            } else if q == integer(10) {
                q = integer(10);
            }
            if prefix > 0 {
                suffix.push(if scale == Scale::Si && prefix == 1 {
                    'k'
                } else {
                    PREFIXES[prefix - 1] as char
                });
                if scale == Scale::IecI {
                    suffix.push('i');
                }
            }
        } else if q.is_zero() {
            sign = "";
        }
        if let Some(places) = self.format.precision {
            precision = places;
            q = q.rescale(places);
        }
        let mut digits = q.to_string();
        if digits.starts_with('.') {
            digits.insert(0, '0');
        }
        if q.is_zero() && precision > 0 {
            digits.push('.');
            digits.push_str(&"0".repeat(precision));
        }
        Ok(format!("{sign}{digits}{suffix}"))
    }

    fn record(&self, mut line: &[u8], out: &mut impl Write, status: &mut u8) -> io::Result<bool> {
        let blank = |b: &u8| matches!(b, b' ' | b'\t' | b'\n');
        let mut index = 1;
        loop {
            // With the default delimiter, one blank separates adjacent
            // fields. Further blanks belong to the next field's padding.
            let leading = line.iter().take_while(|b| blank(b)).count();
            let end = if let Some(delim) = self.delimiter {
                line.iter().position(|&b| b == delim)
            } else {
                line[leading..].iter().position(blank).map(|i| leading + i)
            }
            .unwrap_or(line.len());
            let field = &line[..end];
            if self.fields.iter().any(|range| range.contains(&index)) {
                match self.convert(&field[leading.min(end)..]) {
                    Ok(value) => {
                        let auto = self.delimiter.is_none() && (index > 1 || leading != 0);
                        let width = self.format.width.or(self.padding).unwrap_or(if auto {
                            end as isize
                        } else {
                            0
                        });
                        let pad = width
                            .unsigned_abs()
                            .saturating_sub(value.len() + bu_screen::columns(self.suffix));
                        out.write_all(self.format.before.as_bytes())?;
                        let mut digits = value.as_bytes();
                        if width > 0 {
                            if self.format.zero {
                                if let Some(rest) = digits.strip_prefix(b"-") {
                                    out.write_all(b"-")?;
                                    digits = rest;
                                }
                                bu_io::pad(out, b'0', pad)?;
                            } else {
                                bu_io::pad(out, b' ', pad)?;
                            }
                        }
                        out.write_all(digits)?;
                        out.write_all(self.suffix)?;
                        if width < 0 {
                            bu_io::pad(out, b' ', pad)?;
                        }
                        out.write_all(self.format.after.as_bytes())?;
                    }
                    Err(msg) => {
                        if self.invalid != "ignore" {
                            DIAG.error(msg, 2);
                        }
                        if self.debug || matches!(self.invalid, "abort" | "fail") {
                            *status = 2;
                        }
                        if self.invalid == "abort" {
                            return Ok(false);
                        }
                        out.write_all(field)?;
                    }
                }
            } else {
                out.write_all(field)?;
            }
            if end == line.len() {
                break;
            }
            out.write_all(&[self.delimiter.unwrap_or(b' ')])?;
            line = &line[end + 1..];
            index += 1;
        }
        out.write_all(&[self.term])?;
        Ok(true)
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        return DIAG.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return DIAG.usage_os(&e, 1),
    };
    let (opts, operands) = match options(parsed) {
        Ok(options) => options,
        Err(status) => return status,
    };
    let mut status = 0;
    let result = bu_io::stdout(|out| {
        if operands.is_empty() {
            let mut input = bu_io::stdin()?;
            let mut line = Vec::new();
            let mut header = opts.header;
            while input.read_until(opts.term, &mut line)? != 0 {
                if header > 0 {
                    out.write_all(&line)?;
                    header -= 1;
                } else if !opts.record(
                    line.strip_suffix(&[opts.term]).unwrap_or(&line),
                    out,
                    &mut status,
                )? {
                    break;
                }
                line.clear();
            }
        } else {
            for arg in operands {
                if !opts.record(arg.as_bytes(), out, &mut status)? {
                    break;
                }
            }
        }
        Ok(())
    });
    if opts.debug && status != 0 && opts.invalid != "abort" {
        eprintln!("numfmt: failed to convert some of the input numbers");
        if matches!(opts.invalid, "ignore" | "warn") {
            status = 0;
        }
    }
    DIAG.finish(result, status)
}
