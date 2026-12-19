//! mpstat(1) CPU utilization from proc_stat(5).
use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};
type Ticks = [u64; 10];
type Sample = BTreeMap<Option<u32>, Ticks>;
fn sample() -> io::Result<Sample> {
    let mut rows = Sample::new();
    for (name, v) in bu_proc::Proc::new("/").system_stat()? {
        if let Some(id) = name.strip_prefix(b"cpu") {
            let index = if id.is_empty() {
                None
            } else {
                Some(
                    std::str::from_utf8(id)
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .ok_or_else(|| io::Error::other("invalid CPU index"))?,
                )
            };
            let mut ticks = [0; 10];
            if v.len() < 4 {
                return Err(io::Error::other("short CPU record"));
            }
            for (t, n) in ticks.iter_mut().zip(v) {
                *t = n
            }
            rows.insert(index, ticks);
        }
    }
    if !rows.contains_key(&None) {
        return Err(io::Error::other("missing CPU counters"));
    }
    Ok(rows)
}
fn percent(mut now: Ticks, old: Ticks) -> [f64; 10] {
    for (v, b) in now.iter_mut().zip(old) {
        *v = v.saturating_sub(b)
    }
    // guest and guest_nice are already part of user and nice.
    let total = now[..8].iter().map(|&n| n as f64).sum::<f64>();
    let [user, nice, system, idle, wait, irq, soft, steal, guest, gnice] = now;
    if total == 0. {
        let mut quiet = [0.; 10];
        quiet[9] = 100.;
        return quiet;
    }
    [
        user.saturating_sub(guest),
        nice.saturating_sub(gnice),
        system,
        wait,
        irq,
        soft,
        steal,
        guest,
        gnice,
        idle,
    ]
    .map(|n| n as f64 * 100. / total)
}
fn stamp(zone: &bu_time::Zone, fmt: &str) -> io::Result<String> {
    let s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    bu_time::Timestamp::new(s as i64, 0)
        .and_then(|t| zone.format(t, fmt))
        .map_err(|_| io::Error::other("invalid timestamp"))
}
#[derive(Default)]
struct Cpus {
    all: bool,
    ranges: Vec<(u32, u32)>,
}
impl Cpus {
    fn parse(&mut self, s: &str) -> io::Result<()> {
        if s == "ALL" {
            self.all = true;
            return Ok(());
        }
        let bad = || io::Error::other("invalid processor list");
        for word in s.split(',') {
            let (a, b) = word.split_once('-').unwrap_or((word, word));
            let start = a.parse().map_err(|_| bad())?;
            let end = if b.is_empty() {
                u32::MAX
            } else {
                b.parse().map_err(|_| bad())?
            };
            if start > end {
                return Err(bad());
            }
            self.ranges.push((start, end))
        }
        Ok(())
    }
    fn includes(&self, id: Option<u32>) -> bool {
        self.all
            || match id {
                None => self.ranges.is_empty(),
                Some(n) => self.ranges.iter().any(|&(a, b)| (a..=b).contains(&n)),
            }
    }
    fn report(
        &self,
        out: &mut impl Write,
        start: &str,
        end: &str,
        prev: &Sample,
        now: &Sample,
    ) -> io::Result<()> {
        writeln!(out,"\n{start:<11} CPU    %usr   %nice    %sys %iowait    %irq   %soft  %steal  %guest  %gnice   %idle")?;
        for (&id, &ticks) in now {
            if !self.includes(id) {
                continue;
            }
            let cpu = id.map_or_else(|| "all".into(), |n| n.to_string());
            write!(out, "{end:<11} {cpu:>3}")?;
            for v in percent(ticks, prev.get(&id).copied().unwrap_or_default()) {
                write!(out, " {v:7.2}")?
            }
            writeln!(out)?
        }
        out.flush()
    }
}
fn run(argv: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut cpus = Cpus::default();
    let mut numbers = Vec::new();
    let mut args = argv.skip(1);
    let bad = || io::Error::other("invalid option, interval, or count");
    while let Some(arg) = args.next() {
        match arg.to_str().ok_or_else(bad)? {
            "--help" | "-h" => {
                println!("Usage: mpstat [-u] [-P ALL|LIST] [INTERVAL [COUNT]]\nShow CPU percentages since boot or between samples taken INTERVAL seconds apart.");
                return Ok(());
            }
            "--version" | "-V" => {
                println!("mpstat {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "-u" => (),
            "-P" => cpus.parse(
                args.next()
                    .as_ref()
                    .and_then(|s| s.to_str())
                    .ok_or_else(bad)?,
            )?,
            s if s.starts_with("-P") => cpus.parse(&s[2..])?,
            s => numbers.push(s.parse::<u32>().map_err(|_| bad())?),
        }
    }
    let seconds = numbers.first().copied().unwrap_or(0);
    let count = numbers.get(1).copied();
    if numbers.len() > 2 || count == Some(0) || (seconds == 0 && count.is_some()) {
        return Err(bad());
    }
    let zone = bu_time::Zone::load(std::env::var("TZ").ok().as_deref()).map_err(|_| bad())?;
    let mut prev = sample()?;
    if cpus
        .ranges
        .iter()
        .any(|(lo, _)| !prev.contains_key(&Some(*lo)))
    {
        return Err(io::Error::other("processor unavailable"));
    }
    let first = prev.clone();
    let mut time = stamp(&zone, "%T")?;
    let [os, host, release, _, arch, _] = bu_sys::system_fields()?;
    let mut out = io::stdout().lock();
    for part in [&os, &release] {
        out.write_all(part.as_encoded_bytes())?;
        write!(out, " ")?
    }
    write!(out, "(")?;
    out.write_all(host.as_encoded_bytes())?;
    write!(out, ") \t{} \t_", stamp(&zone, "%m/%d/%y")?)?;
    out.write_all(arch.as_encoded_bytes())?;
    writeln!(out, "_\t({} CPU)", prev.len() - 1)?;
    if seconds == 0 {
        return cpus.report(&mut out, &time, &time, &Sample::new(), &prev);
    }
    let mut left = count;
    loop {
        bu_sys::wait_interval(u64::from(seconds) * 1_000_000_000)?;
        let now = sample()?;
        let end = stamp(&zone, "%T")?;
        cpus.report(&mut out, &time, &end, &prev, &now)?;
        if let Some(n) = &mut left {
            *n -= 1;
            if *n == 0 {
                return cpus.report(&mut out, "Average:", "Average:", &first, &now);
            }
        }
        time = end;
        prev = now;
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mpstat: {e}");
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests;
