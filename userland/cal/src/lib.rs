#![forbid(unsafe_code)]
const HELP: &str = "Usage: cal [OPTIONS] [[DAY] MONTH] [YEAR]
Print a calendar. -1 or -3 selects one or three months, -n N selects N,
-S centers the range, -y shows the year and -Y spans twelve months.
-m, -s and -t start weeks on Monday, Sunday and Saturday. -j numbers days from January.
";

use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_time::{Timestamp, Zone};
use std::{
    io::{self, Write},
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};

const OPT: &[Spec] = &[
    Spec::new("one", Some('1'), Arg::Flag),
    Spec::new("three", Some('3'), Arg::Flag),
    Spec::new("months", Some('n'), Arg::Required),
    Spec::new("span", Some('S'), Arg::Flag),
    Spec::new("sunday", Some('s'), Arg::Flag),
    Spec::new("monday", Some('m'), Arg::Flag),
    Spec::new("saturday", Some('t'), Arg::Flag),
    Spec::new("julian", Some('j'), Arg::Flag),
    Spec::new("year", Some('y'), Arg::Flag),
    Spec::new("twelve", Some('Y'), Arg::Flag),
    Spec::new("columns", Some('c'), Arg::Required),
    Spec::new("reform", None, Arg::Required),
    Spec::new("iso", None, Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

struct Grid {
    first: usize,
    ordinal: bool,
    year: bool,
    reform: i32,
}

// util-linux gives an odd spare column to the left margin.
fn centered(title: &str, width: usize) -> String {
    let left = width.saturating_sub(title.len()).div_ceil(2);
    format!("{:left$}{title:<rest$}", "", rest = width - left)
}

impl Grid {
    fn month(&self, index: i32) -> Vec<String> {
        let y = index / 12;
        let m = (index % 12) as usize;
        let w = if self.ordinal { 3 } else { 2 };
        let width = 7 * w + 6;
        let title = if self.year {
            MONTHS[m].to_string()
        } else {
            format!("{} {y}", MONTHS[m])
        };
        let days = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let header = (0..7)
            .map(|i| &days[(self.first + i) % 7][..w])
            .collect::<Vec<_>>()
            .join(" ");
        let mut lines = vec![centered(&title, width), header];
        // September 1752 jumps from the 2nd to the 14th in the British calendar.
        let julian = y < self.reform || (y == self.reform && m < 9);
        let leap = y % 4 == 0 && (julian || y % 100 != 0 || y % 400 == 0);
        let lengths = [
            31,
            28 + i32::from(leap),
            31,
            30,
            31,
            30,
            31,
            31,
            30,
            31,
            30,
            31,
        ];
        let prior = lengths[..m].iter().sum::<i32>();
        let prev = y - 1;
        let jan = 365 * prev
            + prev / 4
            + if julian {
                -1
            } else {
                1 - prev / 100 + prev / 400
            };
        let start = (jan + prior - self.first as i32).rem_euclid(7);
        let mut cells = vec![String::new(); 42];
        let mut i = start as usize;
        for day in 1..=lengths[m] {
            if y == self.reform && m == 8 && (3..14).contains(&day) {
                continue;
            }
            cells[i] = (if self.ordinal { prior + day } else { day }).to_string();
            i += 1
        }
        for row in cells.chunks(7) {
            lines.push(
                row.iter()
                    .map(|c| format!("{c:>w$}"))
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        }
        lines
    }
}

fn number(v: &str, max: i32) -> io::Result<i32> {
    v.parse()
        .ok()
        .filter(|n| (1..=max).contains(n))
        .ok_or_else(|| io::Error::other(format!("invalid number: {v}")))
}

fn display(parsed: bu_opt::Parsed<'_>, out: &mut impl Write) -> io::Result<()> {
    let now = Timestamp::new(
        (SystemTime::now()
            + std::time::Duration::from_secs(
                if parsed.operands.as_slice() == [std::ffi::OsStr::new("tomorrow")] {
                    86400
                } else {
                    0
                },
            ))
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs() as i64,
        0,
    )
    .map_err(|_| io::Error::other("clock out of range"))?;
    let date = Zone::load(
        std::env::var_os("TZ")
            .as_deref()
            .map(|v| {
                v.to_str()
                    .ok_or_else(|| io::Error::other("invalid time zone"))
            })
            .transpose()?,
    )
    .and_then(|z| z.format(now, "%Y %m"))
    .map_err(|_| io::Error::other("invalid local time"))?;
    let (year, month) = date.split_once(' ').unwrap();
    let (mut y, mut m) = (number(year, 9999)?, number(month, 12)?);
    let mut g = Grid {
        first: 0,
        ordinal: false,
        year: false,
        reform: 1752,
    };
    let mut count = None;
    let mut span = false;
    let mut columns = None;
    for o in parsed.options {
        let v = o
            .value
            .unwrap_or_default()
            .to_str()
            .ok_or_else(|| io::Error::other("invalid option value"))?;
        match o.name {
            "year" => g.year = true,
            "one" => count = Some(1),
            "three" => {
                count = Some(3);
                span = true
            }
            "months" => count = Some(number(v, 119988)?),
            "twelve" => count = Some(12),
            "span" => span = true,
            "sunday" => g.first = 0,
            "monday" => g.first = 1,
            "saturday" => g.first = 6,
            "julian" => g.ordinal = true,
            "columns" if v == "auto" => columns = None,
            "columns" => columns = Some(number(v, 119988)?),
            "iso" => g.reform = 0,
            "reform" => {
                g.reform = match v {
                    "gregorian" | "iso" => 0,
                    "julian" => 10000,
                    "1752" => 1752,
                    _ => return Err(io::Error::other("invalid reform")),
                }
            }
            _ => unreachable!(),
        }
    }
    let args = parsed
        .operands
        .iter()
        .map(|s| s.to_str().expect("validated operand"))
        .collect::<Vec<_>>();
    if args.len() > 3 {
        return Err(io::Error::other("too many arguments"));
    }
    if let [word] = args.as_slice() {
        if let Some(i) = MONTHS
            .iter()
            .position(|n| n.eq_ignore_ascii_case(word) || n[..3].eq_ignore_ascii_case(word))
        {
            m = i as i32 + 1;
        } else if *word != "tomorrow" {
            if let [year, month, day] = word.split('-').collect::<Vec<_>>().as_slice() {
                y = number(year, 9999)?;
                m = number(month, 12)?;
                number(day, 31)?;
            } else {
                y = number(word, 9999)?;
                if count.is_none() || count == Some(12) {
                    g.year = true;
                    count = None;
                }
            }
        }
    } else if let Some(last) = args.last() {
        y = number(last, 9999)?;
        if args.len() >= 2 {
            let field = &args[args.len() - 2];
            m = match MONTHS
                .iter()
                .position(|n| n.eq_ignore_ascii_case(field) || n[..3].eq_ignore_ascii_case(field))
            {
                Some(i) => i as i32 + 1,
                None => number(field, 12)?,
            };
            if args.len() == 3 {
                number(args[0], 31)?;
            }
        }
    }
    if g.year && count.is_some() {
        return Err(io::Error::other("conflicting month and year options"));
    }
    let n = if g.year { 12 } else { count.unwrap_or(1) };
    let start = if g.year {
        12 * y
    } else {
        12 * y + m - 1 - if span { (n - 1) / 2 } else { 0 }
    };
    let cols = columns
        .unwrap_or(if g.ordinal && n > 3 { 2 } else { 3 })
        .min(n);
    let gap = if g.ordinal || !g.year { "  " } else { "   " };
    if g.year {
        let width = cols as usize * (if g.ordinal { 27 } else { 20 } + gap.len()) - gap.len();
        writeln!(out, "{}\n", centered(&y.to_string(), width))?
    }
    for base in (start.max(12)..(start + n).min(120000)).step_by(cols as usize) {
        let months = (base..(base + cols).min(start + n).min(120000))
            .map(|index| g.month(index))
            .collect::<Vec<_>>();
        for row in 0..8 {
            writeln!(
                out,
                "{}",
                months
                    .iter()
                    .map(|lines| lines[row].as_str())
                    .collect::<Vec<_>>()
                    .join(gap)
            )?
        }
    }
    Ok(())
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let d = Diagnostics("cal");
    let args = argv.skip(1).collect::<Vec<_>>();
    let p = match bu_opt::getopt_long(OPT, &args) {
        Ok(p) => p,
        Err(e) => return d.usage(e, 1),
    };
    for o in &p.options {
        match o.name {
            "help" => return d.help(HELP, 0),
            "version" => return d.version(env!("CARGO_PKG_VERSION"), 0),
            _ => (),
        }
    }
    if let Some(arg) = p.operands.iter().find(|s| s.to_str().is_none()) {
        let mut err = io::stderr().lock();
        let reason = if p.operands.len() == 1 {
            "failed to parse timestamp or unknown month name"
        } else {
            "unknown month name"
        };
        let _ = write!(err, "cal: {reason}: ")
            .and_then(|()| err.write_all(arg.as_encoded_bytes()))
            .and_then(|()| writeln!(err));
        return ExitCode::FAILURE;
    }
    d.finish(
        bu_sys::default_sigpipe().and_then(|()| bu_io::stdout(|out| display(p, out))),
        0,
    )
}
