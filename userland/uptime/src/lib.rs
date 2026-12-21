//! uptime(1), proc_uptime(5) and proc_loadavg(5).
use bu_proc::Proc;
use bu_time::{Timestamp, Zone};
use std::time::SystemTime;

/// kern.boottime in epoch seconds and getloadavg(3), where there is no proc(5).
#[cfg(target_os = "macos")]
fn host_boot() -> io::Result<i64> {
    Ok(bu_sys::sysinfo::boot_time()?.0)
}
#[cfg(target_os = "macos")]
fn host_load() -> io::Result<[f64; 3]> {
    bu_sys::load_averages()
}
#[cfg(not(target_os = "macos"))]
fn host_boot() -> io::Result<i64> {
    Err(io::ErrorKind::Unsupported.into())
}
#[cfg(not(target_os = "macos"))]
fn host_load() -> io::Result<[f64; 3]> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Login sessions: utmp(5) USER_PROCESS records that name a user, as w counts them.
fn users(records: &[bu_utmp::Record]) -> usize {
    records.iter().filter(|r| r.active()).count()
}

/// Read the clock and load from `proc`, or, when it is absent, from the host itself.
fn report(
    proc: Option<&Proc>,
    mode: &str,
    now: i64,
    zone: &Zone,
    users: usize,
) -> io::Result<String> {
    let date = |s, fmt| {
        Timestamp::new(s, 0)
            .and_then(|v| zone.format(v, fmt))
            .map_err(|_| io::Error::other("invalid date"))
    };
    if mode == "since" {
        // proc_stat(5) btime gives epoch seconds directly. Sampling wall
        // time and elapsed seconds independently can cross a second boundary.
        let boot = match proc {
            Some(proc) => proc
                .system_stat()?
                .into_iter()
                .find(|(key, _)| key == b"btime")
                .and_then(|(_, values)| i64::try_from(*values.first()?).ok())
                .ok_or_else(|| io::Error::other("missing boot time"))?,
            None => host_boot()?,
        };
        return date(boot, "%Y-%m-%d %T");
    }
    let seconds = match proc {
        Some(proc) => std::fs::read_to_string(proc.procfs().join("uptime"))?
            .split_whitespace()
            .next()
            .and_then(|v| v.split('.').next()?.parse::<i64>().ok()),
        None => Some(now - host_boot()?),
    }
    .filter(|n| *n >= 0)
    .ok_or_else(|| io::Error::other("invalid uptime"))?;
    let minutes = seconds / 60;
    let hours = minutes / 60;
    let days = hours / 24;
    let unit = |n, name| format!("{n} {name}{}", if n == 1 { "" } else { "s" });
    if mode == "pretty" {
        let mut parts = Vec::new();
        for (n, name) in [
            (days / 7, "week"),
            (days % 7, "day"),
            (hours % 24, "hour"),
            (minutes % 60, "minute"),
        ] {
            if n > 0 {
                parts.push(unit(n, name))
            }
        }
        if parts.is_empty() {
            parts.push("0 minutes".into())
        }
        return Ok(format!("up {}", parts.join(", ")));
    }
    let mut up = String::new();
    if days > 0 {
        up.push_str(&format!("{}, ", unit(days, "day")))
    }
    if hours % 24 > 0 {
        up.push_str(&format!("{:2}:{:02}", hours % 24, minutes % 60))
    } else {
        up.push_str(&format!("{} min", minutes % 60))
    }
    let [a, b, c] = match proc {
        Some(proc) => proc.loadavg()?.averages,
        None => host_load()?,
    };
    Ok(format!(
        " {} up {up},  {users} user{},  load average: {a:.2}, {b:.2}, {c:.2}",
        date(now, "%T")?,
        if users == 1 { "" } else { "s" }
    ))
}
fn run(parsed: bu_opt::Parsed<'_>) -> io::Result<u8> {
    if !parsed.operands.is_empty() {
        return Err(io::Error::other("unexpected operand"));
    }
    let zone = Zone::load(std::env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc());
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    let mode = parsed.options.last().map_or("", |o| o.name);
    // macOS has no proc(5). Its counters come from the host.
    let procfs = (!cfg!(target_os = "macos")).then(|| Proc::new("/"));
    // The host's login records (bu-utmp reads utmpx on macOS). A missing
    // file means no logins; any other read error refuses the report.
    let users = if mode.is_empty() {
        users(&bu_utmp::current(None)?)
    } else {
        0
    };
    writeln!(
        io::stdout().lock(),
        "{}",
        report(procfs.as_ref(), mode, now as i64, &zone, users)?
    )?;
    Ok(0)
}

use bu_opt::{Arg, Spec};
use std::{
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("uptime: {e}");
        return ExitCode::FAILURE;
    }
    let args = argv.skip(1).collect::<Vec<_>>();
    let specs = &[
        Spec::new("pretty", Some('p'), Arg::Flag),
        Spec::new("since", Some('s'), Arg::Flag),
        Spec::new("help", Some('h'), Arg::Flag),
        Spec::new("version", Some('V'), Arg::Flag),
    ];
    let parsed = match bu_opt::parse_native(specs, &args, false, |_| false) {
        Ok(p) => p,
        Err(e) => {
            let _ = io::stderr().write_all(&[b"uptime: ".as_slice(), e.as_bytes(), b"\n"].concat());
            return ExitCode::FAILURE;
        }
    };
    for o in &parsed.options {
        match o.name {
            "help" => {
                return bu_diag::Diagnostics("uptime").report_help("Usage: uptime [-p | -s]\nShow the clock, uptime and load. Use -p for duration or -s for boot time.\n", 0);
            }
            "version" => {
                return bu_diag::Diagnostics("uptime")
                    .report_help(concat!("uptime ", env!("CARGO_PKG_VERSION"), "\n"), 0);
            }
            _ => {}
        }
    }
    match run(parsed) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("uptime: {e}");
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests;
