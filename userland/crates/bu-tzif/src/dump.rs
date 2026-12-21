//! Inspect explicit transitions and proleptic TZ rules without changing TZ.
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn load(arg: &OsStr, through: i64) -> Result<Zone> {
    let name = OsStr::from_bytes(arg.as_bytes().strip_prefix(b":").unwrap_or(arg.as_bytes()));
    let root = std::env::var_os("TZDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/usr/share/zoneinfo".into());
    let bytes = if name == "-" {
        input(name)
    } else {
        input(root.join(name).as_os_str())
    };
    match bytes {
        Ok(data) => Zone::decode(&data, through),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut z = Zone::new(Kind::unknown());
            z.extend(name.to_str().ok_or(BAD)?, through)?;
            Ok(z)
        }
        Err(_) => Err("cannot read time zone"),
    }
}
fn quote(out: &mut impl Write, s: &[u8]) -> io::Result<()> {
    out.write_all(b"\"")?;
    for &byte in s {
        let escape = match byte {
            b' ' => b's',
            b'\t' => b't',
            b'\n' => b'n',
            b'\r' => b'r',
            11 => b'v',
            12 => b'f',
            b'\\' | b'"' => byte,
            _ => {
                out.write_all(&[byte])?;
                continue;
            }
        };
        out.write_all(&[b'\\', escape])?
    }
    out.write_all(b"\"")
}
fn interval(out: &mut impl Write, k: &Kind) -> io::Result<()> {
    let offset = if k.offset == 0 && (k.name.starts_with(b"-") || k.name == b"zzz") {
        "-00".to_owned()
    } else {
        numeric(k.offset)
    };
    write!(out, "\t{offset}")?;
    if k.name != offset.as_bytes() || k.dst {
        out.write_all(b"\t")?;
        if k.name != offset.as_bytes() {
            if !k.name.is_empty() && k.name.iter().all(u8::is_ascii_alphabetic) {
                out.write_all(&k.name)?
            } else {
                quote(out, &k.name)?
            }
        }
        if k.dst {
            out.write_all(b"\t1")?
        }
    }
    writeln!(out)
}
fn stamp(t: i64, extra: i64) -> String {
    let (y, m, d) = civil(t);
    let day = &DAYS[weekday(t) as usize][..3];
    let month = &MONTHS[m as usize - 1][..3];
    let n = t.rem_euclid(DAY);
    format!(
        "{day} {month} {d:2} {:02}:{:02}:{:02} {y}",
        n / 3600,
        n % 3600 / 60,
        n % 60 + extra
    )
}
fn bounds() -> (i64, i64) {
    (
        midnight(1900 + i64::from(i32::MIN), 1, 1),
        midnight(1901 + i64::from(i32::MAX), 1, 1),
    )
}
fn correction(zone: &Zone, t: i64) -> (i64, i64) {
    let n = zone.leaps.partition_point(|(s, _)| *s <= t);
    if n == 0 {
        return (0, 0);
    }
    let (at, c) = zone.leaps[n - 1];
    let extra = t == at && c > if n == 1 { 0 } else { zone.leaps[n - 2].1 };
    (c.into(), i64::from(extra))
}
struct Listing<'a> {
    name: &'a [u8],
    width: usize,
    zone: &'a Zone,
}
impl Listing<'_> {
    fn kind(&self, t: i64, max: i64) -> &Kind {
        // Footer rules use the uncorrected year limit. Leap corrections
        // and western offsets can leave printable times beyond it.
        if t >= max {
            if let Some(last) = self.zone.footer_start {
                return self.zone.at(last);
            }
        }
        self.zone.at(t)
    }
    fn line(&self, out: &mut impl Write, t: i64, verbose: bool) -> io::Result<()> {
        let (lo, hi) = bounds();
        out.write_all(self.name)?;
        write!(
            out,
            "{:width$}",
            "",
            width = self.width - self.name.len() + 2
        )?;
        let (correction, extra) = correction(self.zone, t);
        let utc = t.saturating_sub(correction);
        if verbose {
            if (lo..hi).contains(&utc) {
                write!(out, "{} UT = ", stamp(utc, extra))?
            } else {
                write!(out, "{t} (gmtime failed) = ")?
            }
        }
        let k = self.kind(t, hi);
        let local = t.saturating_add(k.offset - correction);
        if (lo..hi).contains(&local) {
            write!(out, "{}", stamp(local, extra))?;
            if !k.name.is_empty() {
                out.write_all(b" ")?;
                out.write_all(&k.name)?
            }
            if verbose {
                write!(out, " isdst={} gmtoff={}", u8::from(k.dst), k.offset)?
            }
        } else {
            write!(out, "{t} (localtime failed)")?
        }
        writeln!(out)
    }
    fn extremes(&self, out: &mut impl Write, lower: bool) -> io::Result<()> {
        let (min, max) = bounds();
        let limit = if lower { min } else { max };
        let utc = limit + correction(self.zone, limit).0;
        // If local time still fits when footer evaluation stops, the
        // last explicit offset takes over. It can push local time out
        // of range immediately, even while UTC still has seconds left.
        let before = utc - self.kind(limit - 1, max).offset;
        let local = if before < max {
            before
        } else {
            (utc - self.kind(max, max).offset).max(max)
        };
        let mut times = vec![
            if lower { i64::MIN } else { i64::MAX },
            utc - 1,
            utc,
            local - 1,
            local,
        ];
        times.sort_unstable();
        times.dedup();
        for t in times {
            self.line(out, t, true)?
        }
        Ok(())
    }
    fn print(&self, out: &mut impl Write, opts: &Options, now: i64) -> io::Result<()> {
        if !opts.compact && !opts.verbose && !opts.brief {
            return self.line(out, now, false);
        }
        if opts.compact {
            out.write_all(b"\nTZ=")?;
            quote(out, self.name)?;
            out.write_all(b"\n-\t-")?;
            interval(out, self.zone.at(opts.lo.saturating_sub(1)))?;
        } else if opts.verbose {
            self.extremes(out, true)?
        }
        let mut events: Vec<_> = self
            .zone
            .changes
            .iter()
            .filter_map(|(t, k)| {
                if *t > i64::MIN && self.zone.at(*t - 1) != k {
                    Some(*t)
                } else {
                    None
                }
            })
            .collect();
        let mut previous = 0;
        for &(t, count) in &self.zone.leaps {
            // A positive leap ends the old interval at :60. A negative
            // leap skips a second at the record's own timestamp.
            if count != previous {
                events.push(t.saturating_add(i64::from(count > previous)))
            }
            previous = count;
        }
        events.sort_unstable();
        events.dedup();
        for t in events {
            if t < opts.lo || t >= opts.hi || t == i64::MIN {
                continue;
            }
            if opts.compact {
                let k = self.zone.at(t);
                let local = t + k.offset - correction(self.zone, t).0;
                let (y, m, d) = civil(local);
                write!(
                    out,
                    "{y:04}-{m:02}-{d:02}\t{}",
                    hms(local.rem_euclid(DAY), ":")
                )?;
                interval(out, k)?;
            } else {
                self.line(out, t - 1, true)?;
                self.line(out, t, true)?;
            }
        }
        if opts.verbose && !opts.compact {
            self.extremes(out, false)?
        }
        Ok(())
    }
}
#[derive(Default)]
struct Options {
    compact: bool,
    verbose: bool,
    brief: bool,
    lo: i64,
    hi: i64,
}
fn range(value: &OsStr, year: bool) -> Result<(i64, i64)> {
    let text = value.to_str().ok_or(BAD)?;
    let value = |s: &str| {
        if year {
            Ok(midnight(number(s, -10000, 10000)?, 1, 1))
        } else {
            s.parse::<i64>().map_err(|_| BAD)
        }
    };
    let (lo, hi) = text
        .split_once(',')
        .map_or((None, text), |(l, h)| (Some(l), h));
    Ok((
        lo.map(value).transpose()?.unwrap_or(midnight(-500, 1, 1)),
        value(hi)?,
    ))
}
pub fn zdump(argv: impl Iterator<Item = OsString>, version: &str) -> ExitCode {
    let mut args = argv.skip(1);
    let mut names = Vec::new();
    let mut opts = Options::default();
    let mut years = None;
    let mut seconds = None;
    while let Some(arg) = args.next() {
        if arg == "--help" {
            println!("Usage: zdump [-i | -v | -V] [-c [YEAR,]YEAR] [-t [TIME,]TIME] [ZONE...]\nShow local time, compact intervals (-i), or transitions with (-v) or without (-V) clock limits.");
            return ExitCode::SUCCESS;
        }
        if arg == "--version" {
            return bu_diag::Diagnostics("zdump").version(version, 0);
        }
        if arg == "--" {
            names.extend(args);
            break;
        }
        let b = arg.as_bytes();
        if b.len() < 2 || b[0] != b'-' {
            names.push(arg);
            continue;
        }
        for (i, &flag) in b.iter().enumerate().skip(1) {
            match flag {
                b'i' => opts.compact = true,
                b'v' => opts.verbose = true,
                b'V' => opts.brief = true,
                b'c' | b't' => {
                    let value = if i + 1 < b.len() {
                        OsStr::from_bytes(&b[i + 1..]).to_owned()
                    } else if let Some(value) = args.next() {
                        value
                    } else {
                        return fail("zdump", &arg, "option requires an argument");
                    };
                    match range(&value, flag == b'c') {
                        Ok(range) => {
                            if flag == b'c' {
                                years = Some(range)
                            } else {
                                seconds = Some(range)
                            }
                        }
                        Err(_) => return fail("zdump", &value, "invalid cutoff"),
                    }
                    break;
                }
                _ => return fail("zdump", &arg, "unknown option"),
            }
        }
    }
    let (lo, hi) = years
        .or(seconds)
        .unwrap_or((midnight(-500, 1, 1), midnight(2500, 1, 1)));
    let (s, e) = seconds.unwrap_or((lo, hi));
    opts.lo = lo.max(s).max(midnight(-10000, 1, 1));
    opts.hi = hi.min(e).min(midnight(10000, 1, 1));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let through = civil(opts.hi.max(now)).0;
    let width = names.iter().map(|s| s.len()).max().unwrap_or(0);
    let mut out = io::BufWriter::new(io::stdout().lock());
    for name in names {
        let zone = match load(&name, through) {
            Ok(z) => z,
            Err(e) => return fail("zdump", &name, e),
        };
        let listing = Listing {
            name: name.as_bytes(),
            width,
            zone: &zone,
        };
        if let Err(e) = listing.print(&mut out, &opts, now) {
            return fail("zdump", &name, e);
        }
    }
    if let Err(e) = out.flush() {
        return fail("zdump", OsStr::new(""), e);
    }
    ExitCode::SUCCESS
}
