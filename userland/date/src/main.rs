use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use bu_time::{Timestamp, Zone};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

const DIAG: Diagnostics<'static> = Diagnostics("date");
const HELP: &str = "Usage: date [OPTION]... [+FORMAT]
       date [-u] MMDDhhmm[[CC]YY][.ss]
Show the clock or another instant. Only root may change the clock.
  -d, --date=WHEN       Parse a calendar date, relative time or @SECONDS
  -r, --reference=FILE  Show the modification time
  -f, --file=FILE       Parse one date per line, using - for stdin
  -s, --set=WHEN        Change the clock, then show the requested time
  -u, --utc, --universal  Use UTC
  -I, --iso-8601[=UNIT]   ISO date through date, hours, minutes, seconds or ns
  -R, --rfc-email       Format an email timestamp
      --rfc-3339=UNIT   RFC timestamp through date, seconds or ns
      --resolution      Show the clock tick length
      --debug           Report how each input resolves
      --help            Display this guide
      --version         Display the release
FORMAT accepts %F for date, %T for time, %N for nanoseconds, %:z for
zone offset, %s for epoch seconds and other strftime conversions.
";
const OPTIONS: &[Spec] = &[
    Spec::new("date", Some('d'), Arg::Required),
    Spec::new("file", Some('f'), Arg::Required),
    Spec::new("iso-8601", Some('I'), Arg::Optional),
    Spec::new("reference", Some('r'), Arg::Required),
    Spec::new("rfc-email", Some('R'), Arg::Flag),
    Spec::new("rfc-3339", None, Arg::Required),
    Spec::new("resolution", None, Arg::Flag),
    Spec::new("set", Some('s'), Arg::Required),
    Spec::new("utc", Some('u'), Arg::Flag),
    Spec::new("universal", None, Arg::Flag),
    Spec::new("debug", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

fn preset(name: &str, unit: &str) -> Option<&'static str> {
    if name == "rfc-email" {
        return Some("%a, %d %b %Y %T %z");
    }
    let iso = name == "iso-8601";
    if unit.is_empty() {
        return None;
    }
    [
        ("date", "%F"),
        ("hours", "%FT%H%:z"),
        ("minutes", "%FT%R%:z"),
        ("seconds", if iso { "%FT%T%:z" } else { "%F %T%:z" }),
        ("ns", if iso { "%FT%T,%N%:z" } else { "%F %T.%N%:z" }),
    ]
    .into_iter()
    .find(|(name, _)| (iso || !matches!(*name, "hours" | "minutes")) && name.starts_with(unit))
    .map(|(_, fmt)| fmt)
}

fn invalid(input: &str) -> ExitCode {
    DIAG.error(format!("invalid date {}", Style::Locale.quote(input)), 1)
}
fn file_error(name: &str, error: io::Error) -> ExitCode {
    DIAG.error(
        format!(
            "{}: {}",
            Style::Shell.quote(name),
            bu_diag::file_error(&error)
        ),
        1,
    )
}

struct DisplayDate<'a> {
    zone: Zone,
    now: Timestamp,
    debug: bool,
    format: &'a str,
}

impl DisplayDate<'_> {
    fn parse(&self, input: &str, numeric: bool) -> Result<Timestamp, ExitCode> {
        if self.debug {
            eprintln!("date: parsing {}", Style::Locale.quote(input));
        }
        let result = if numeric {
            self.zone.parse_numeric(input, self.now, false)
        } else {
            self.zone.parse(input, self.now)
        };
        let time = result.map_err(|_| invalid(input))?;
        if self.debug {
            if let Ok(resolved) = self.zone.format(time, "%F %T.%N %:z (%Z)") {
                eprintln!(
                    "date: {resolved} = {} epoch seconds and {} ns",
                    time.seconds(),
                    time.nanoseconds()
                );
            }
        }
        Ok(time)
    }
    fn show(&self, time: Timestamp, out: &mut impl Write) -> io::Result<()> {
        let text = self
            .zone
            .format(time, self.format)
            .map_err(|_| io::Error::other("time format out of range"))?;
        writeln!(out, "{text}")
    }
    fn batch(&self, name: &str) -> ExitCode {
        let reader: Box<dyn BufRead> = if name == "-" {
            Box::new(io::stdin().lock())
        } else {
            match File::open(name) {
                Ok(file) => Box::new(BufReader::new(file)),
                Err(e) => return file_error(name, e),
            }
        };
        let mut status = 0;
        let result = bu_io::stdout(|out| {
            for line in reader.lines() {
                match self.parse(&line?, false) {
                    Ok(time) => self.show(time, out)?,
                    Err(_) => status = 1,
                }
            }
            Ok(())
        });
        DIAG.finish(result, status)
    }
}

fn set_clock(time: Timestamp) -> u8 {
    let stamp = bu_sys::Timespec {
        tv_sec: time.seconds(),
        tv_nsec: i64::from(time.nanoseconds()),
    };
    let reason = if bu_sys::user_ids().1 != 0 {
        "Operation not permitted"
    } else if bu_sys::clock_settime(0, &stamp).is_err() {
        "Invalid argument"
    } else {
        return 0;
    };
    DIAG.error(format!("cannot set date: {reason}"), 1);
    1
}

fn main() -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        return DIAG.error(e, 1);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return DIAG.usage(e, 1),
    };
    let (mut utc, mut debug) = (false, false);
    let (mut source, mut format) = (None, None);
    for opt in parsed.options {
        let value = match opt.value {
            Some(arg) => match arg.to_str() {
                Some(text) => Some(text),
                None => return invalid(&arg.to_string_lossy()),
            },
            None => None,
        };
        match opt.name {
            "utc" | "universal" => utc = true,
            "debug" => debug = true,
            "iso-8601" | "rfc-email" | "rfc-3339" => {
                if format.is_some() {
                    return DIAG.usage("multiple output formats specified", 1);
                }
                let unit = value.unwrap_or("date");
                format = preset(opt.name, unit);
                if format.is_none() {
                    return DIAG.usage(
                        format!(
                            "invalid argument {} for ‘--{}’",
                            Style::Locale.quote(unit),
                            opt.name
                        ),
                        1,
                    );
                }
            }
            "help" => return DIAG.help(HELP, 0),
            "version" => return DIAG.version(env!("CARGO_PKG_VERSION"), 0),
            name => {
                if let Some((prior, _)) = source {
                    if prior != name {
                        let error = if prior == "set" || name == "set" {
                            "the options to print and set the time may not be used together"
                        } else {
                            "the options to specify dates for printing are mutually exclusive"
                        };
                        return DIAG.usage(error, 1);
                    }
                }
                source = Some((name, value.unwrap_or("")));
            }
        }
    }
    if let Some(extra) = parsed.operands.get(1) {
        return DIAG.usage(
            format!(
                "extra operand {}",
                Style::Locale.quote(&extra.to_string_lossy())
            ),
            1,
        );
    }
    if let Some(arg) = parsed.operands.first() {
        let Some(value) = arg.to_str() else {
            return invalid(&arg.to_string_lossy());
        };
        if let Some(fmt) = value.strip_prefix('+') {
            if format.replace(fmt).is_some() {
                return DIAG.usage("multiple output formats specified", 1);
            }
        } else if source.is_some() {
            return DIAG.usage(
                format!(
                    "the argument {} lacks a leading '+'",
                    Style::Locale.quote(value)
                ),
                1,
            );
        } else {
            source = Some(("numeric", value));
        }
    }
    let zone = if utc {
        Zone::utc()
    } else {
        match Zone::load(std::env::var("TZ").ok().as_deref()) {
            Ok(z) => z,
            Err(_) => return DIAG.error("invalid time zone", 1),
        }
    };
    let Ok(elapsed) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return DIAG.error("clock out of range", 1);
    };
    let Ok(now) = Timestamp::new(elapsed.as_secs() as i64, elapsed.subsec_nanos()) else {
        return DIAG.error("clock out of range", 1);
    };
    let (mode, arg) = source.unwrap_or(("now", ""));
    let default = if mode == "resolution" {
        "%s.%N"
    } else {
        "%a %b %e %T %Z %Y"
    };
    let display = DisplayDate {
        zone,
        now,
        debug,
        format: format.unwrap_or(default),
    };
    let time = match mode {
        "file" => return display.batch(arg),
        "resolution" => match bu_sys::datetime::resolution() {
            Ok(ts) => Timestamp::new(ts.tv_sec, ts.tv_nsec as u32),
            Err(e) => return DIAG.error(e, 1),
        },
        "reference" => match fs::metadata(arg) {
            Ok(st) => Timestamp::new(st.mtime(), st.mtime_nsec() as u32),
            Err(e) => return file_error(arg, e),
        },
        "now" => Ok(now),
        _ => match display.parse(arg, mode == "numeric") {
            Ok(t) => Ok(t),
            Err(code) => return code,
        },
    };
    let Ok(time) = time else {
        return DIAG.error("time out of range", 1);
    };
    let status = if matches!(mode, "set" | "numeric") {
        set_clock(time)
    } else {
        0
    };
    DIAG.finish(bu_io::stdout(|out| display.show(time, out)), status)
}
