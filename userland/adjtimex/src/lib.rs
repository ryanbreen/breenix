//! Board interface from the published BusyBox adjtimex manual. Breenix
//! applies a microsecond offset with adjtimex(2)'s finite single-shot slew.
#![forbid(unsafe_code)]
use bu_sys::klog::{self as timex, Request, State};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const HELP: &str = "Usage: adjtimex [-q] [-o USEC] [-f FREQ] [-t USEC]
Show the remaining correction, frequency, status and tick length.
Only root can change the clock.
  -q  omit the report, including after a change
  -o  replace the pending correction with a signed microsecond slew
  -f  set the signed frequency adjustment (65536 units per ppm)
  -t  set the number of microseconds in one tick";

fn quoted(reason: &str, value: &OsStr) -> OsString {
    let mut error = OsString::from(reason);
    error.push(": '");
    error.push(value);
    error.push("'");
    error
}

// Diagnostics from the pinned adjtimex capture (suite/golden/ORACLE).
fn option_error(word: &OsStr, missing: Option<char>) -> OsString {
    let mut error = match missing {
        Some(ch) => format!("option requires an argument -- '{ch}'").into(),
        None => {
            let mut error = OsString::from("unrecognized option '");
            error.push(word);
            error.push("'");
            error
        }
    };
    error.push("\nUnrecognized option ");
    error.push(word);
    error.push("\nFor valid options, try 'adjtimex --help'");
    error
}

#[derive(Default)]
struct Options {
    quiet: bool,
    frequency: Option<i64>,
    tick: Option<i64>,
    offset: Option<i64>,
}

fn parse(args: &[OsString]) -> Result<Options, OsString> {
    let mut options = Options::default();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        if word == "--" {
            if let Some(extra) = words.next() {
                return Err(quoted("unexpected operand", extra));
            }
            break;
        }
        let Some(mut letters) = word.as_bytes().strip_prefix(b"-").filter(|s| !s.is_empty()) else {
            return Err(quoted("unexpected operand", word));
        };
        while let Some((&flag, rest)) = letters.split_first() {
            let (slot, reason) = match flag {
                b'q' => {
                    options.quiet = true;
                    letters = rest;
                    continue;
                }
                b'o' => (&mut options.offset, "invalid offset"),
                b'f' => (&mut options.frequency, "invalid frequency"),
                b't' => (&mut options.tick, "invalid tick"),
                _ => return Err(option_error(word, None)),
            };
            let value = if rest.is_empty() {
                words
                    .next()
                    .ok_or_else(|| option_error(word, Some(flag.into())))?
                    .as_os_str()
            } else {
                OsStr::from_bytes(rest)
            };
            // Validate the SINGLESHOT bound from kernel/src/time/discipline.rs
            // before committing a combined frequency/tick update.
            let n = value
                .to_str()
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|n| flag != b'o' || n.unsigned_abs() <= 1_000_000_000)
                .ok_or_else(|| quoted(reason, value))?;
            *slot = Some(n);
            break;
        }
    }
    Ok(options)
}

fn run(
    args: &[OsString],
    mut adjust: impl FnMut(Request) -> io::Result<State>,
    out: &mut dyn Write,
) -> Result<(), OsString> {
    let write_error = |e| OsString::from(format!("write error: {}", bu_diag::file_error(&e)));
    if args.len() == 1 && args[0] == "--help" {
        return bu_diag::stdout(|out| writeln!(out, "{HELP}")).map_err(|e| e.to_string().into());
    }
    if args.len() == 1 && args[0] == "--version" {
        return bu_diag::print_version("adjtimex", env!("CARGO_PKG_VERSION"))
            .map_err(|e| e.to_string().into());
    }
    let Options {
        quiet,
        frequency,
        tick,
        offset,
    } = parse(args)?;
    let mut call = |request| adjust(request).map_err(|e| bu_diag::file_error(&e));
    let rate = frequency.is_some() || tick.is_some();
    if rate {
        call(Request::Rate { frequency, tick })?;
    }
    if let Some(us) = offset {
        call(Request::Offset(us))?;
    }
    if quiet && (rate || offset.is_some()) {
        return Ok(());
    }
    // SINGLESHOT returns the old correction. Read the live remainder for display.
    let state = call(Request::Read)?;
    if quiet {
        return Ok(());
    }
    writeln!(
        out,
        "       offset: {}\n    frequency: {}\n       status: {}\n         tick: {}",
        state.offset, state.frequency, state.status, state.tick
    )
    .map_err(write_error)
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    match run(&args, timex::adjust, &mut io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = io::stderr()
                .lock()
                .write_all(&[b"adjtimex: ".as_slice(), error.as_bytes(), b"\n"].concat());
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
