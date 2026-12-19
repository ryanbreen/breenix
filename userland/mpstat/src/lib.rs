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
type Irqs = BTreeMap<u32, BTreeMap<Vec<u8>, u64>>;

fn interrupts(data: &[u8]) -> io::Result<Irqs> {
    let bad = || io::Error::other("no usable per-CPU counters in /proc/interrupts");
    let mut lines = data.split(|&c| c == b'\n');
    let mut ids = Vec::new();
    for col in lines
        .next()
        .ok_or_else(bad)?
        .split(u8::is_ascii_whitespace)
        .filter(|v| !v.is_empty())
    {
        ids.push(
            col.strip_prefix(b"CPU")
                .and_then(|id| std::str::from_utf8(id).ok()?.parse().ok())
                .ok_or_else(bad)?,
        );
    }
    if ids.is_empty() {
        return Err(bad());
    }
    let mut result = Irqs::new();
    for line in lines {
        let Some(i) = line.iter().position(|&c| c == b':') else {
            continue;
        };
        let counts = line[i + 1..]
            .split(u8::is_ascii_whitespace)
            .filter(|v| !v.is_empty());
        for (id, count) in ids.iter().zip(counts) {
            let Some(n) = std::str::from_utf8(count).ok().and_then(|s| s.parse().ok()) else {
                break;
            };
            result
                .entry(*id)
                .or_default()
                .insert(line[..i].trim_ascii().to_vec(), n);
        }
    }
    Ok(result)
}

fn irq_sample() -> io::Result<Irqs> {
    let bytes = std::fs::read("/proc/interrupts")
        .map_err(|e| io::Error::other(format!("cannot read /proc/interrupts: {e}")))?;
    interrupts(&bytes)
}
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
    fn irq_report(
        &self,
        out: &mut impl Write,
        stamp: &str,
        prev: &Irqs,
        now: &Irqs,
        elapsed: f64,
    ) -> io::Result<()> {
        let sources: std::collections::BTreeSet<_> = now.values().flat_map(|v| v.keys()).collect();
        write!(out, "\n{stamp:<11} CPU")?;
        for key in &sources {
            write!(out, " ")?;
            out.write_all(key)?;
            write!(out, "/s")?
        }
        writeln!(out)?;
        for (&cpu, counts) in now {
            if !self.ranges.is_empty() && !self.includes(Some(cpu)) {
                continue;
            }
            write!(out, "{stamp:<11} {cpu:>3}")?;
            for key in &sources {
                let n = counts.get(*key).copied().unwrap_or_default();
                let old = prev
                    .get(&cpu)
                    .and_then(|row| row.get(*key))
                    .copied()
                    .unwrap_or_default();
                write!(out, " {:7.2}", n.saturating_sub(old) as f64 / elapsed)?;
            }
            writeln!(out)?;
        }
        out.flush()
    }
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
        let columns = [
            "%usr", "%nice", "%sys", "%iowait", "%irq", "%soft", "%steal", "%guest", "%gnice",
            "%idle",
        ];
        // Reserve five cells for 99.99. The one field that rounds to
        // 100.00 can grow by one and still fit an 80-column terminal.
        let widths = columns.map(|name| name.len().max(5));
        write!(out, "\n{start:<8} CPU")?;
        for (name, width) in columns.into_iter().zip(widths) {
            write!(out, " {name:>width$}")?;
        }
        writeln!(out)?;
        for (&id, &ticks) in now {
            if !self.includes(id) {
                continue;
            }
            let cpu = id.map_or_else(|| "all".into(), |n| n.to_string());
            write!(out, "{end:<8} {cpu:>3}")?;
            let values = percent(ticks, prev.get(&id).copied().unwrap_or_default());
            for (v, width) in values.into_iter().zip(widths) {
                write!(out, " {v:width$.2}")?
            }
            writeln!(out)?
        }
        out.flush()
    }
}
fn run(argv: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut cpus = Cpus::default();
    let mut irq = false;
    let mut utilization = false;
    let mut numbers = Vec::new();
    let mut args = argv.skip(1);
    let bad = || io::Error::other("invalid option, interval, or count");
    while let Some(arg) = args.next() {
        match arg.to_str().ok_or_else(bad)? {
            "--help" | "-h" => {
                println!("Usage: mpstat [-u] [-I CPU] [-P ALL|LIST] [INTERVAL [COUNT]]\nShow CPU percentages or interrupt rates since boot or between samples taken INTERVAL seconds apart.");
                return Ok(());
            }
            "--version" | "-V" => {
                println!("mpstat {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "-u" => utilization = true,
            "-I" if args.next().is_some_and(|arg| arg == "CPU") => irq = true,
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
    let mut prev_irq = if irq { irq_sample()? } else { Irqs::new() };
    let first_irq = prev_irq.clone();
    let first_read = std::time::Instant::now();
    let mut last_read = first_read;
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
        if !irq || utilization {
            cpus.report(&mut out, &time, &time, &Sample::new(), &prev)?;
        }
        if irq {
            let data = std::fs::read("/proc/uptime")?;
            let uptime = std::str::from_utf8(&data)
                .ok()
                .and_then(|s| s.split_ascii_whitespace().next()?.parse::<f64>().ok())
                .filter(|n| *n > 0.)
                .ok_or_else(bad)?;
            cpus.irq_report(&mut out, &time, &Irqs::new(), &prev_irq, uptime)?;
        }
        return Ok(());
    }
    let mut left = count;
    loop {
        bu_sys::wait_interval(u64::from(seconds) * 1_000_000_000)?;
        let now = sample()?;
        let end = stamp(&zone, "%T")?;
        if !irq || utilization {
            cpus.report(&mut out, &time, &end, &prev, &now)?;
        }
        if irq {
            let counts = irq_sample()?;
            let read = std::time::Instant::now();
            cpus.irq_report(
                &mut out,
                &end,
                &prev_irq,
                &counts,
                (read - last_read).as_secs_f64(),
            )?;
            prev_irq = counts;
            last_read = read;
        }
        if let Some(n) = &mut left {
            *n -= 1;
            if *n == 0 {
                if !irq || utilization {
                    cpus.report(&mut out, "Average:", "Average:", &first, &now)?;
                }
                if irq {
                    cpus.irq_report(
                        &mut out,
                        "Average:",
                        &first_irq,
                        &prev_irq,
                        (last_read - first_read).as_secs_f64(),
                    )?;
                }
                return Ok(());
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
