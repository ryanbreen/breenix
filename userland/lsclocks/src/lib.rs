//! lsclocks(1).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_time::{Timestamp, Zone};
use std::{ffi::OsString, process::ExitCode};
use std::{
    io::{self, Write},
    os::fd::AsRawFd,
    path::PathBuf,
};
const NAME: &str = "lsclocks";
fn fail(msg: impl AsRef<std::ffi::OsStr>) -> ! {
    bu_run::fail(NAME, msg, 1)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let p = bu_opt::parse_native(
        &[
            Spec::new("json", Some('J'), Flag),
            Spec::new("noheadings", Some('n'), Flag),
            Spec::new("output", Some('o'), Required),
            Spec::new("output-all", None, Flag),
            Spec::new("raw", Some('r'), Flag),
            Spec::new("time", Some('t'), Required),
            Spec::new("no-discover-dynamic", None, Flag),
            Spec::new("dynamic-clock", Some('d'), Required),
            Spec::new("no-discover-rtc", None, Flag),
            Spec::new("rtc", Some('x'), Required),
            Spec::new("cpu-clock", Some('c'), Required),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        false,
        |_| false,
    )
    .unwrap_or_else(|mut e| {
        e.push(format!("\nTry '{NAME} --help' for more information."));
        fail(e)
    });
    for o in &p.options {
        match o.name {
            "help" => {
                println!("Usage: lsclocks [-Jnr] [-o LIST] [-t CLOCK]\nUse -t for a single timestamp or -o to choose table columns.\nUse -n to omit headings, -r for raw values, and -J for JSON.\nAdd a process CPU clock with -c, a dynamic device with -d, or a hardware clock with -x.\n-J,--json\n-n,--noheadings\n-o ARG,--output ARG\n--output-all\n-r,--raw\n-t ARG,--time ARG\n--no-discover-dynamic\n-d ARG,--dynamic-clock ARG\n--no-discover-rtc\n-x ARG,--rtc ARG\n-c ARG,--cpu-clock ARG\n-h,--help\n-V,--version");
                return ExitCode::SUCCESS;
            }
            "version" => {
                println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            _ => (),
        }
    }

    let (mut json, mut raw, mut headings) = (false, false, true);
    let mut select = None;
    let mut columns = std::env::var("LSCLOCKS_COLUMNS")
        .unwrap_or_else(|_| "ID,NAME,TYPE,TIME,RESOL,ISO_TIME".into());
    let mut devices = Vec::new();
    let mut cpu = Vec::new();
    let (mut ptp, mut rtc) = (true, true);
    for o in p.options {
        let v = o.value.unwrap_or_default();
        match o.name {
            "json" => json = true,
            "raw" => raw = true,
            "noheadings" => headings = false,
            "output" => {
                columns = v
                    .to_str()
                    .unwrap_or_else(|| bad("unknown column: ", v))
                    .to_ascii_uppercase()
            }
            "output-all" => columns = ALL.join(","),
            "time" => select = Some(v),
            "cpu-clock" => cpu.push(
                v.to_str()
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|&id| id <= 0x0fff_ffff)
                    .unwrap_or_else(|| fail("invalid pid")),
            ),
            "dynamic-clock" | "rtc" => devices.push((PathBuf::from(v), o.name == "rtc")),
            "no-discover-dynamic" => ptp = false,
            "no-discover-rtc" => rtc = false,
            _ => unreachable!(),
        }
    }
    if !p.operands.is_empty() {
        fail("unexpected operand")
    }
    let cols: Vec<_> = columns.split(',').collect();
    for c in &cols {
        if !ALL.contains(c) {
            fail(format!("unknown column: {c}"))
        }
    }
    let mut clocks = Vec::new();
    for (id, name) in [
        (0, "realtime"),
        (1, "monotonic"),
        (4, "monotonic-raw"),
        (5, "realtime-coarse"),
        (6, "monotonic-coarse"),
        (7, "boottime"),
        (8, "realtime-alarm"),
        (9, "boottime-alarm"),
        (11, "tai"),
    ] {
        if let Ok(v) = bu_sys::util::clock(id) {
            clocks.push(Clock {
                id,
                name: name.into(),
                kind: "sys",
                v,
            })
        }
    }
    for pid in cpu {
        let id = (!(pid as i32) << 3) | 2;
        let v = bu_sys::util::clock(id).unwrap_or_else(|e| fail(bu_run::file_error(&e)));
        clocks.push(Clock {
            id,
            name: format!("pid-{pid}").into(),
            kind: "cpu",
            v,
        });
    }
    if ptp || rtc {
        if let Ok(entries) = std::fs::read_dir("/dev") {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(s) = name.to_str() else { continue };
                for (prefix, enabled) in [("ptp", ptp), ("rtc", rtc)] {
                    if enabled
                        && s.strip_prefix(prefix)
                            .is_some_and(|n| n.parse::<u32>().is_ok())
                    {
                        devices.push((entry.path(), prefix == "rtc"))
                    }
                }
            }
        }
    }
    for (path, is_rtc) in devices {
        let file = std::fs::File::open(&path).unwrap_or_else(|e| fail(bu_run::file_error(&e)));
        let id = (!file.as_raw_fd() << 3) | 3;
        let v = if is_rtc {
            read_rtc(&file)
        } else {
            bu_sys::util::clock(id).unwrap_or_else(|e| fail(bu_run::file_error(&e)))
        };
        clocks.push(Clock {
            id,
            name: path.into_os_string(),
            kind: if is_rtc { "rtc" } else { "ptp" },
            v,
        })
    }
    if let Some(s) = select {
        let c = clocks
            .iter()
            .find(|c| {
                c.name == s
                    || c.label() == s.as_encoded_bytes()
                    || c.id.to_string().as_bytes() == s.as_encoded_bytes()
            })
            .unwrap_or_else(|| bad("Unknown clock: ", s));
        println!("{}", stamp(c.v[0]));
        return ExitCode::SUCCESS;
    }
    let mut rows: Vec<Vec<Vec<u8>>> = Vec::new();
    if headings && !json {
        rows.push(cols.iter().map(|s| s.as_bytes().to_vec()).collect())
    }
    for c in clocks {
        rows.push(cols.iter().map(|k| c.value(k)).collect())
    }
    let mut out = io::stdout().lock();
    if table(&mut out, &cols, &rows, json, raw).is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
fn bad(prefix: &str, s: &std::ffi::OsStr) -> ! {
    let mut m = OsString::from(prefix);
    m.push(s);
    fail(m)
}
fn stamp([s, n]: [i64; 2]) -> String {
    format!("{s}.{n:09}")
}
const ALL: [&str; 10] = [
    "TYPE",
    "ID",
    "CLOCK",
    "NAME",
    "TIME",
    "ISO_TIME",
    "RESOL_RAW",
    "RESOL",
    "REL_TIME",
    "NS_OFFSET",
];
struct Clock {
    id: i32,
    name: OsString,
    kind: &'static str,
    v: [[i64; 2]; 2],
}
impl Clock {
    fn label(&self) -> Vec<u8> {
        if self.kind != "sys" {
            return vec![];
        }
        let mut name = b"CLOCK_".to_vec();
        name.extend(self.name.as_encoded_bytes().iter().map(|&b| {
            if b == b'-' {
                b'_'
            } else {
                b.to_ascii_uppercase()
            }
        }));
        name
    }
    fn value(&self, key: &str) -> Vec<u8> {
        let [[s, n], [rs, rn]] = self.v;
        match key {
            "TYPE" => self.kind.into(),
            "ID" => self.id.to_string(),
            "CLOCK" => return self.label(),
            "NAME" => return self.name.as_encoded_bytes().to_vec(),
            "TIME" => stamp([s, n]),
            "RESOL_RAW" => stamp([rs, rn]),
            "ISO_TIME" => Timestamp::new(s, n as u32)
                .and_then(|t| Zone::utc().format(t, "%Y-%m-%dT%H:%M:%S.%N+00:00"))
                .unwrap_or_default(),
            "REL_TIME" => format!(
                "{}d {:02}:{:02}:{:02}",
                s / 86400,
                s / 3600 % 24,
                s / 60 % 60,
                s % 60
            ),
            "RESOL" => {
                if rs > 0 {
                    format!("{rs}s")
                } else if rn % 1000000 == 0 {
                    format!("{}ms", rn / 1000000)
                } else if rn % 1000 == 0 {
                    format!("{}us", rn / 1000)
                } else {
                    format!("{rn}ns")
                }
            }
            "NS_OFFSET" => std::fs::read_to_string("/proc/self/timens_offsets")
                .ok()
                .and_then(|data| {
                    data.lines().find_map(|line| {
                        let mut f = line.split_whitespace();
                        if self.name != f.next()? {
                            return None;
                        }
                        Some(stamp([f.next()?.parse().ok()?, f.next()?.parse().ok()?]))
                    })
                })
                .unwrap_or_default(),
            _ => unreachable!(),
        }
        .into_bytes()
    }
}
fn table(
    out: &mut impl Write,
    cols: &[&str],
    rows: &[Vec<Vec<u8>>],
    json: bool,
    raw: bool,
) -> io::Result<()> {
    let widths: Vec<_> = (0..cols.len())
        .map(|i| rows.iter().map(|r| r[i].len()).max().unwrap_or(0))
        .collect();
    if json {
        write!(out, "{{\n   \"clocks\": [\n")?
    }
    for (j, r) in rows.iter().enumerate() {
        if json {
            if j == 0 {
                write!(out, "      ")?
            } else {
                write!(out, ",")?
            }
            writeln!(out, "{{")?
        }
        for (i, v) in r.iter().enumerate() {
            let numeric = matches!(cols[i], "ID" | "TIME" | "RESOL_RAW" | "NS_OFFSET");
            if json {
                if i > 0 {
                    writeln!(out, ",")?
                }
                write!(out, "         \"{}\": ", cols[i].to_ascii_lowercase())?;
                if v.is_empty() {
                    write!(out, "null")?
                } else if numeric {
                    out.write_all(v)?
                } else {
                    write!(out, "\"")?;
                    for &b in v {
                        match b {
                            b'"' | b'\\' => out.write_all(&[b'\\', b])?,
                            0..=31 | 128..=255 => write!(out, "\\u00{b:02x}")?,
                            _ => out.write_all(&[b])?,
                        }
                    }
                    write!(out, "\"")?
                }
            } else {
                if i > 0 {
                    write!(out, " ")?
                }
                let pad = widths[i] - v.len();
                let right = numeric || matches!(cols[i], "RESOL" | "ISO_TIME");
                if right && !raw {
                    write!(out, "{:pad$}", "")?
                }
                out.write_all(v)?;
                if !right && !raw && i + 1 < r.len() {
                    write!(out, "{:pad$}", "")?
                }
            }
        }
        if json {
            write!(out, "\n      }}")?
        } else {
            writeln!(out)?
        }
    }
    if json {
        writeln!(out, "\n   ]\n}}")?
    }
    Ok(())
}
#[cfg(any(target_os = "linux", target_os = "breenix"))]
fn read_rtc(file: &std::fs::File) -> [[i64; 2]; 2] {
    use std::os::fd::AsFd;
    let [s, m, h, d, mon, y, ..] = bu_machine::process::rtc_read(file.as_fd())
        .unwrap_or_else(|e| fail(bu_run::file_error(&e)));
    let text = format!(
        "{:04}-{:02}-{d:02} {h:02}:{m:02}:{s:02}",
        i64::from(y) + 1900,
        i64::from(mon) + 1
    );
    let time = Zone::utc()
        .parse(&text, Timestamp::new(0, 0).unwrap())
        .unwrap_or_else(|_| fail("invalid RTC time"));
    [[time.seconds(), 0], [1, 0]]
}
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
fn read_rtc(_file: &std::fs::File) -> [[i64; 2]; 2] {
    fail("RTC not supported")
}
