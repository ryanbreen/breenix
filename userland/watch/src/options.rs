use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    time::Duration,
};

const HELP: &str = "Usage: watch [OPTIONS] COMMAND [ARG]...
Run a command repeatedly and show its first screen. Press q to quit or space to run now.
  -n, --interval SEC     pause between runs (default 2 seconds)
  -p, --precise          time each interval from the start of a run
  -d, --differences[=permanent]  mark changed cells, optionally keeping marks
  -g, --chgexit          stop at the first visible change
  -q, --equexit COUNT    stop after COUNT unchanged updates
  -b, --beep             ring the bell on failure
  -e, --errexit          wait for a key on failure and exit
  -c, --color            display ANSI styles
  -C, --no-color         disable color
  -t, --no-title         omit the heading
  -w, --no-wrap          cut long lines at the right edge
  -r, --no-rerun         keep the current deadline on resize
  -x, --exec             run the argument vector directly without shell expansion
  -h, --help             show these instructions
  -v, --version          show the version";

#[derive(Default)]
pub struct Options {
    pub interval: Duration,
    pub precise: bool,
    pub differences: bool,
    pub permanent: bool,
    pub change: bool,
    pub equal: Option<u64>,
    pub beep: bool,
    pub errexit: bool,
    pub color: bool,
    pub no_color: bool,
    pub no_title: bool,
    pub no_wrap: bool,
    pub no_rerun: bool,
    pub exec: bool,
}
fn bad(value: &OsStr) -> OsString {
    let mut s = OsString::from("failed to parse argument: '");
    s.push(value);
    s.push("': Invalid argument");
    s
}
fn info(text: std::fmt::Arguments<'_>) -> Result<(), OsString> {
    bu_diag::stdout(|out| writeln!(out, "{text}")).map_err(|e| e.to_string().into())
}
// watch(1), --interval and WATCH_INTERVAL.
fn interval(value: &OsStr) -> Result<Duration, OsString> {
    let seconds = value
        .to_str()
        .and_then(|s| s.replace(',', ".").parse::<f64>().ok())
        .filter(|x| x.is_finite())
        .ok_or_else(|| bad(value))?;
    Ok(Duration::from_secs_f64(seconds.clamp(0.1, 2678400.)))
}

pub fn parse(args: &[OsString]) -> Result<Option<(Options, Vec<&OsStr>)>, OsString> {
    let table = [
        Spec::new("interval", Some('n'), Required),
        Spec::new("precise", Some('p'), Flag),
        Spec::new("differences", Some('d'), Optional),
        Spec::new("chgexit", Some('g'), Flag),
        Spec::new("equexit", Some('q'), Required),
        Spec::new("beep", Some('b'), Flag),
        Spec::new("errexit", Some('e'), Flag),
        Spec::new("color", Some('c'), Flag),
        Spec::new("no-color", Some('C'), Flag),
        Spec::new("no-title", Some('t'), Flag),
        Spec::new("no-wrap", Some('w'), Flag),
        Spec::new("no-rerun", Some('r'), Flag),
        Spec::new("exec", Some('x'), Flag),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('v'), Flag),
    ];
    let parsed = bu_opt::parse_native(&table, args, true, |_| false)?;
    let mut opts = Options {
        color: true,
        interval: std::env::var_os("WATCH_INTERVAL")
            .as_deref()
            .and_then(|s| interval(s).ok())
            .unwrap_or(Duration::from_secs(2)),
        ..Options::default()
    };
    for opt in parsed.options {
        match opt.name {
            "interval" => opts.interval = interval(opt.value.unwrap())?,
            "precise" => opts.precise = true,
            "differences" => {
                opts.differences = true;
                opts.permanent = opt.value.is_some();
            }
            "chgexit" => opts.change = true,
            "equexit" => {
                let value = opt.value.unwrap();
                opts.equal = Some(
                    value
                        .to_str()
                        .and_then(|s| s.parse().ok())
                        .filter(|n| *n > 0)
                        .ok_or_else(|| bad(value))?,
                );
            }
            "beep" => opts.beep = true,
            "errexit" => opts.errexit = true,
            "color" | "no-color" => {
                opts.color = opt.name == "color";
                opts.no_color = !opts.color;
            }
            "no-title" => opts.no_title = true,
            "no-wrap" => opts.no_wrap = true,
            "no-rerun" => opts.no_rerun = true,
            "exec" => opts.exec = true,
            "help" => {
                info(format_args!("{HELP}"))?;
                return Ok(None);
            }
            "version" => {
                info(format_args!(
                    "{}",
                    bu_diag::version_line("watch", env!("CARGO_PKG_VERSION"))
                ))?;
                return Ok(None);
            }
            _ => unreachable!(),
        }
    }
    if parsed.operands.is_empty() {
        return Err("missing command".into());
    }
    Ok(Some((opts, parsed.operands)))
}
