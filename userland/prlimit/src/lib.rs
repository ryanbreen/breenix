//! prlimit(1).
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{ffi::OsString, process::ExitCode};

const NAME: &str = "prlimit";
fn fail(msg: impl AsRef<std::ffi::OsStr>) -> ! {
    bu_run::fail(NAME, msg, 1)
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let p = bu_opt::parse_native(
        &[
            Spec::new("noheadings", None, Flag),
            Spec::new("output", Some('o'), Required),
            Spec::new("pid", Some('p'), Required),
            Spec::new("raw", None, Flag),
            Spec::new("verbose", None, Flag),
            Spec::new("core", Some('c'), Optional),
            Spec::new("data", Some('d'), Optional),
            Spec::new("nice", Some('e'), Optional),
            Spec::new("fsize", Some('f'), Optional),
            Spec::new("sigpending", Some('i'), Optional),
            Spec::new("memlock", Some('l'), Optional),
            Spec::new("rss", Some('m'), Optional),
            Spec::new("nofile", Some('n'), Optional),
            Spec::new("msgqueue", Some('q'), Optional),
            Spec::new("rtprio", Some('r'), Optional),
            Spec::new("stack", Some('s'), Optional),
            Spec::new("cpu", Some('t'), Optional),
            Spec::new("nproc", Some('u'), Optional),
            Spec::new("as", Some('v'), Optional),
            Spec::new("locks", Some('x'), Optional),
            Spec::new("rttime", Some('y'), Optional),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        true,
        |_| false,
    )
    .unwrap_or_else(|mut e| {
        e.push(format!("\nTry '{NAME} --help' for more information."));
        fail(e)
    });
    for o in &p.options {
        match o.name {
            "help" => {
                println!("Usage: prlimit [--RESOURCE[=SOFT:HARD]] [-p PID | COMMAND [ARG]...]\nList process limits or set them before starting COMMAND.\nA single value sets both limits.\nAn empty side keeps its previous value.\nUse -1 or unlimited for infinity.\nUse -p to select a process, -o for columns, --noheadings to omit titles, --raw for space separation, and --verbose for changes.\n--noheadings\n-o ARG,--output ARG\n-p ARG,--pid ARG\n--raw\n--verbose\n-c[=VALUE],--core[=VALUE]\n-d[=VALUE],--data[=VALUE]\n-e[=VALUE],--nice[=VALUE]\n-f[=VALUE],--fsize[=VALUE]\n-i[=VALUE],--sigpending[=VALUE]\n-l[=VALUE],--memlock[=VALUE]\n-m[=VALUE],--rss[=VALUE]\n-n[=VALUE],--nofile[=VALUE]\n-q[=VALUE],--msgqueue[=VALUE]\n-r[=VALUE],--rtprio[=VALUE]\n-s[=VALUE],--stack[=VALUE]\n-t[=VALUE],--cpu[=VALUE]\n-u[=VALUE],--nproc[=VALUE]\n-v[=VALUE],--as[=VALUE]\n-x[=VALUE],--locks[=VALUE]\n-y[=VALUE],--rttime[=VALUE]\n-h,--help\n-V,--version");
                return ExitCode::SUCCESS;
            }
            "version" => {
                println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            _ => (),
        }
    }

    let mut pid = None;
    let (mut raw, mut headings, mut verbose) = (false, true, false);
    let mut cols = vec!["RESOURCE", "DESCRIPTION", "SOFT", "HARD", "UNITS"];
    let mut requested = Vec::new();
    for o in p.options {
        match o.name {
            "noheadings" => headings = false,
            "verbose" => verbose = true,
            "raw" => raw = true,
            "pid" => {
                pid = Some(
                    o.value
                        .and_then(|v| v.to_str()?.parse::<i32>().ok())
                        .filter(|&n| n >= 0)
                        .unwrap_or_else(|| fail("invalid PID")),
                )
            }
            "output" => {
                let default = ["RESOURCE", "DESCRIPTION", "SOFT", "HARD", "UNITS"];
                let list = o
                    .value
                    .and_then(|v| v.to_str())
                    .unwrap_or_else(|| fail("unknown column"));
                if !list.starts_with('+') {
                    cols.clear()
                }
                for c in list.trim_start_matches('+').split(',') {
                    cols.push(
                        default
                            .into_iter()
                            .find(|k| k.eq_ignore_ascii_case(c))
                            .unwrap_or_else(|| fail(format!("unknown column: {c}"))),
                    )
                }
            }
            _ => requested.push((
                RES.iter()
                    .find(|r| r.0.eq_ignore_ascii_case(o.name))
                    .unwrap(),
                o.value,
            )),
        }
    }
    if pid.is_some() && !p.operands.is_empty() {
        fail("options --pid and COMMAND are mutually exclusive")
    }
    let pid = pid.unwrap_or(0);
    let all = requested.is_empty();
    if all && p.operands.is_empty() {
        requested.extend(RES.iter().map(|r| (r, None)))
    }
    let mut rows = Vec::new();
    if headings {
        rows.push(cols.iter().map(|c| c.to_string()).collect::<Vec<_>>())
    }
    let mut queries = false;
    for (&(resource, id, description, units), value) in requested {
        let old = match bu_sys::util::limits(pid, id, None) {
            Ok(v) => v,
            Err(e) if all && e.kind() == std::io::ErrorKind::Unsupported => continue,
            Err(e) => fail(format!(
                "failed to get {resource} limit: {}",
                bu_run::file_error(&e)
            )),
        };
        if let Some(value) = value {
            let s = value.to_str().unwrap_or_else(|| fail("invalid limit"));
            let (a, b) = s.split_once(':').unwrap_or((s, s));
            let parse = |s: &str, prev| match s {
                "" => prev,
                "unlimited" | "-1" => u64::MAX,
                _ => s.parse().unwrap_or_else(|_| fail("invalid limit")),
            };
            let pair = [parse(a, old[0]), parse(b, old[1])];
            if pair[0] > pair[1] {
                fail(format!(
                    "the soft limit {resource} cannot exceed the hard limit"
                ))
            }
            bu_sys::util::limits(pid, id, Some(pair)).unwrap_or_else(|e| {
                fail(format!(
                    "failed to set the {resource} resource limit: {}",
                    bu_run::file_error(&e)
                ))
            });
            if verbose {
                println!(
                    "New {resource} limit for pid {}: <{}:{}>",
                    if pid == 0 {
                        std::process::id()
                    } else {
                        pid as u32
                    },
                    display(pair[0]),
                    display(pair[1])
                )
            }
        } else {
            queries = true;
            rows.push(
                cols.iter()
                    .map(|&c| match c {
                        "RESOURCE" => resource.into(),
                        "DESCRIPTION" => {
                            if raw {
                                description.replace(' ', "\\x20")
                            } else {
                                description.into()
                            }
                        }
                        "SOFT" => display(old[0]),
                        "HARD" => display(old[1]),
                        _ => units.into(),
                    })
                    .collect(),
            );
        }
    }
    if queries {
        let widths: Vec<_> = (0..cols.len())
            .map(|i| rows.iter().map(|r| r[i].len()).max().unwrap_or_default())
            .collect();
        for row in rows {
            for (i, v) in row.iter().enumerate() {
                if i != 0 {
                    print!(" ")
                }
                let w = widths[i];
                if raw {
                    print!("{v}")
                } else if matches!(cols[i], "SOFT" | "HARD") {
                    print!("{v:>w$}")
                } else if i + 1 == cols.len() {
                    print!("{v}")
                } else {
                    print!("{v:<w$}")
                }
            }
            println!()
        }
    }
    if !p.operands.is_empty() {
        bu_run::exec(NAME, bu_run::command(NAME, &p.operands))
    }
    ExitCode::SUCCESS
}
fn display(n: u64) -> String {
    if n == u64::MAX {
        "unlimited".into()
    } else {
        n.to_string()
    }
}
// Resource numbers are the prlimit64 ABI, independent of display order.
const RES: [(&str, i32, &str, &str); 16] = [
    ("AS", 9, "address space limit", "bytes"),
    ("CORE", 4, "max core file size", "bytes"),
    ("CPU", 0, "CPU time", "seconds"),
    ("DATA", 2, "max data size", "bytes"),
    ("FSIZE", 1, "max file size", "bytes"),
    ("LOCKS", 10, "max number of file locks held", "locks"),
    ("MEMLOCK", 8, "max locked-in-memory address space", "bytes"),
    ("MSGQUEUE", 12, "max bytes in POSIX mqueues", "bytes"),
    ("NICE", 13, "max nice prio allowed to raise", ""),
    ("NOFILE", 7, "max number of open files", "files"),
    ("NPROC", 6, "max number of processes", "processes"),
    ("RSS", 5, "max resident set size", "bytes"),
    ("RTPRIO", 14, "max real-time priority", ""),
    ("RTTIME", 15, "timeout for real-time tasks", "microsecs"),
    ("SIGPENDING", 11, "max number of pending signals", "signals"),
    ("STACK", 3, "max stack size", "bytes"),
];
