#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const NAME: &str = "clockdiff";
const HELP:&str="Usage: clockdiff [-I | -T iso|ctime] [-o | -o1] DESTINATION\nEstimate remote clock offset in milliseconds. The default uses ICMP timestamps.\n-o and -o1 request four or three IPv4 timestamps.";
const OPTIONS: &[Spec] = &[
    Spec::new("o", Some('o'), Arg::Flag),
    Spec::new("time-format", Some('T'), Arg::Required),
    Spec::new("I", Some('I'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut args: Vec<_> = argv.skip(1).collect();
    let mut three = false;
    for arg in &mut args {
        if arg == "--" {
            break;
        }
        if arg == "-o1" {
            three = true;
            *arg = "-o".into()
        }
    }
    let p = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => {
            let mut err = io::stderr().lock();
            let _ = write!(err, "{NAME}: ");
            let _ = err.write_all(e.as_encoded_bytes());
            let _ = writeln!(err);
            return ExitCode::FAILURE;
        }
    };
    for o in &p.options {
        match o.name {
            "help" | "usage" => return bu_sys::finish(NAME, writeln!(io::stdout(), "{HELP}")),
            "version" => return bu_diag::Diagnostics(NAME).version(env!("CARGO_PKG_VERSION"), 0),
            _ => (),
        }
    }
    match run(p, three) {
        Ok(n) => ExitCode::from(n),
        Err(e) => bu_sys::finish(NAME, Err(e)),
    }
}
fn run(p: Parsed<'_>, three: bool) -> io::Result<u8> {
    let has = |key| p.options.iter().any(|o| o.name == key);
    let value = |key| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == key)
            .and_then(|o| o.value)
    };

    let mut iso = has("I");
    if let Some(fmt) = value("time-format") {
        match fmt.as_encoded_bytes() {
            b"iso" => iso = true,
            b"ctime" => iso = false,
            _ => return Err(io::Error::other("expected time format ctime or iso")),
        }
    }
    let [dest] = p.operands.as_slice() else {
        return Err(io::Error::other("expected one destination"));
    };
    let ip = bu_inet::echo::destination(dest)?;
    let terms = if three {
        3
    } else if has("o") {
        4
    } else {
        0
    };
    let sample @ (offset, delta, _) = bu_inet::echo::timestamp::measure(ip, terms)?;
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs() as i64;
    let mut out = io::stdout().lock();
    if io::IsTerminal::is_terminal(&out) {
        let date = bu_time::Zone::load(std::env::var("TZ").ok().as_deref())
            .and_then(|zone| {
                zone.format(
                    bu_time::Timestamp::new(seconds, 0)?,
                    if iso {
                        "%Y-%m-%dT%H:%M:%S%z"
                    } else {
                        "%a %b %e %T %Y"
                    },
                )
            })
            .map_err(|_| io::Error::other("invalid date"))?;
        write!(out, "host=")?;
        out.write_all(dest.as_encoded_bytes())?;
        terminal(&mut out, sample, &date)?;
    } else {
        writeln!(out, "{seconds} {offset} {delta}")?
    }
    Ok(0)
}

fn terminal(mut out: impl Write, sample: (i64, i64, i64), date: &str) -> io::Result<()> {
    let (offset, delta, rtt) = sample;
    // One exchange has zero deviation and its own RTT as the minimum.
    writeln!(
        out,
        " rtt={rtt}(0)ms/{rtt}ms delta={offset}ms/{delta}ms {date}"
    )
}

#[test]
fn terminal_reports_single_sample_round_trip() {
    let mut out = Vec::new();
    terminal(&mut out, (5, 4, 20), "date").unwrap();
    assert_eq!(out, b" rtt=20(0)ms/20ms delta=5ms/4ms date\n");
}
