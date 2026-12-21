//! vmstat(8) reports from proc_stat(5), proc_vmstat(5) and proc_meminfo(5).
use bu_proc::{Counters, Proc};
use bu_time::{Timestamp, Zone};
use std::{
    fs,
    time::{Duration, Instant, SystemTime},
};

struct Sample {
    mem: Counters,
    vm: Counters,
    stat: Counters,
    cpu: [u64; 10],
}
fn unit_bytes(unit: u8) -> u64 {
    // vmstat(8) -S. Block I/O uses KiB.
    match unit {
        b'k' => 1000,
        b'K' => 1024,
        b'm' => 1000000,
        b'M' => 1048576,
        _ => unreachable!(),
    }
}
fn scale(kib: u64, unit: u8) -> u64 {
    kib.saturating_mul(1024) / unit_bytes(unit)
}
impl Sample {
    fn read(proc: &Proc) -> io::Result<Self> {
        let mut stat = Counters::new();
        let mut cpu = None;
        for (key, v) in proc.system_stat()? {
            if key == b"cpu" {
                cpu = v.get(..10).and_then(|v| v.try_into().ok())
            } else if let Some(&first) = v.first() {
                stat.insert(key, first);
            }
        }
        let missing = || io::Error::other("incomplete proc counters");
        let cpu = cpu.ok_or_else(missing)?;
        let mem = proc.meminfo()?;
        let vm = proc.vmstat()?;
        for (map, keys) in [
            (
                &stat,
                "intr ctxt processes procs_running procs_blocked btime",
            ),
            (
                &mem,
                "MemTotal MemFree MemAvailable Buffers Cached SReclaimable SwapTotal SwapFree",
            ),
            (&vm, "pgpgin pgpgout pswpin pswpout"),
        ] {
            if keys
                .split_whitespace()
                .any(|k| !map.contains_key(k.as_bytes()))
            {
                return Err(missing());
            }
        }
        Ok(Self { mem, vm, stat, cpu })
    }
    fn m(&self, k: &str) -> u64 {
        self.mem[k.as_bytes()]
    }
    fn s(&self, k: &str) -> u64 {
        self.stat[k.as_bytes()]
    }
    fn v(&self, k: &str) -> u64 {
        self.vm[k.as_bytes()]
    }
    fn cache(&self) -> u64 {
        self.m("Cached") + self.m("SReclaimable")
    }
    fn swapped(&self) -> u64 {
        self.m("SwapTotal").saturating_sub(self.m("SwapFree"))
    }
    fn optional(&self, k: &str, unit: u8) -> String {
        self.mem
            .get(k.as_bytes())
            .map_or_else(|| "-".into(), |&n| scale(n, unit).to_string())
    }
    fn values(&self, old: Option<&Self>, secs: f64, active: bool, unit: u8) -> Vec<String> {
        let size = |n| scale(n, unit).to_string();
        let mut cells = vec![
            // The scheduler includes the task reading procfs.
            self.s("procs_running").saturating_sub(1).to_string(),
            self.s("procs_blocked").to_string(),
            size(self.swapped()),
            size(self.m("MemFree")),
        ];
        if active {
            cells.extend([
                self.optional("Inactive", unit),
                self.optional("Active", unit),
            ])
        } else {
            cells.extend([size(self.m("Buffers")), size(self.cache())])
        }
        let rate = |f: fn(&Self, &str) -> u64, k: &str, factor: f64| {
            let delta = f(self, k).saturating_sub(old.map_or(0, |prev| f(prev, k)));
            ((delta as f64 * factor / secs).round() as u64).to_string()
        };
        // proc_vmstat(5) swap counters count pages. Breenix user pages are 4 KiB.
        for k in ["pswpin", "pswpout"] {
            cells.push(rate(Self::v, k, 4096. / unit_bytes(unit) as f64))
        }
        for k in ["pgpgin", "pgpgout"] {
            cells.push(rate(Self::v, k, 1.))
        }
        for k in ["intr", "ctxt"] {
            cells.push(rate(Self::s, k, 1.))
        }
        // proc_stat(5) includes guest ticks in user and nice.
        let mut ticks = self.cpu;
        if let Some(prev) = old {
            for (t, last) in ticks.iter_mut().zip(prev.cpu) {
                *t = t.saturating_sub(last)
            }
        }
        let total = ticks[..8].iter().sum::<u64>().max(1);
        let [user, nice, sys, idle, wait, irq, soft, steal, guest, gnice] = ticks;
        for n in [
            (user + nice).saturating_sub(guest + gnice),
            sys + irq + soft,
            idle,
            wait,
            steal,
            guest + gnice,
        ] {
            cells.push(((n * 100 + total / 2) / total).to_string())
        }
        cells
    }
    fn summary(&self, out: &mut dyn Write, unit: u8) -> io::Result<()> {
        let u = char::from(unit);
        for (label, key) in [
            ("total memory", "MemTotal"),
            ("used memory", "used"),
            ("active memory", "Active"),
            ("inactive memory", "Inactive"),
            ("free memory", "MemFree"),
            ("buffer memory", "Buffers"),
            ("swap cache", "cache"),
            ("total swap", "SwapTotal"),
            ("used swap", "swapped"),
            ("free swap", "SwapFree"),
        ] {
            let n = match key {
                "used" => self.m("MemTotal").saturating_sub(self.m("MemAvailable")),
                "cache" => self.cache(),
                "swapped" => self.swapped(),
                _ => {
                    writeln!(out, "{:>13} {u} {label}", self.optional(key, unit))?;
                    continue;
                }
            };
            writeln!(out, "{:>13} {u} {label}", scale(n, unit))?
        }
        for (n, label) in self.cpu.iter().zip([
            "non-nice user",
            "nice user",
            "system",
            "idle",
            "IO-wait",
            "IRQ",
            "softirq",
            "stolen",
            "non-nice guest",
            "nice guest",
        ]) {
            writeln!(out, "{n:>13} {label} cpu ticks")?
        }
        for (key, label) in [
            ("pgpgin", "K paged in"),
            ("pgpgout", "K paged out"),
            ("pswpin", "pages swapped in"),
            ("pswpout", "pages swapped out"),
        ] {
            writeln!(out, "{:>13} {label}", self.v(key))?
        }
        for (key, label) in [
            ("intr", "interrupts"),
            ("ctxt", "CPU context switches"),
            ("btime", "boot time"),
            ("processes", "forks"),
        ] {
            writeln!(out, "{:>13} {label}", self.s(key))?
        }
        Ok(())
    }
}
// procps C-locale widths from the Linux captures.
fn columns(out: &mut dyn Write, cells: &[String], wide: bool) -> io::Result<()> {
    for (i, value) in cells.iter().enumerate() {
        let width = match i {
            0 | 1 | 12.. => {
                if wide {
                    3
                } else {
                    2
                }
            }
            2..=5 => {
                if wide {
                    12
                } else {
                    6
                }
            }
            8 | 9 => 5,
            _ => 4,
        };
        let width = width + usize::from(wide && i <= 1);
        if i != 0 {
            write!(out, " ")?
        }
        write!(out, "{value:>width$}")?
    }
    Ok(())
}
fn slabs(proc: &Proc, out: &mut dyn Write) -> io::Result<()> {
    let report = fs::read(proc.procfs().join("slabinfo"))?;
    let rows = report
        .strip_prefix(b"slabinfo - version: 2.1\n")
        .ok_or_else(|| io::Error::other("unsupported slabinfo version"))?;
    writeln!(out, "Cache                       Num  Total   Size  Pages")?;
    for row in rows.split(|&v| v == b'\n') {
        if row.is_empty() || row.starts_with(b"#") {
            continue;
        }
        let fields = row
            .split(u8::is_ascii_whitespace)
            .filter(|v| !v.is_empty())
            .collect::<Vec<_>>();
        if fields.len() != 16 {
            return Err(io::Error::other("malformed slabinfo"));
        }
        out.write_all(fields[0])?;
        // Active objects, total objects, object size, and pages per slab.
        for (i, width) in [
            (1, 31usize.saturating_sub(fields[0].len())),
            (2, 7),
            (3, 7),
            (5, 7),
        ] {
            let value = std::str::from_utf8(fields[i])
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .ok_or_else(|| io::Error::other("invalid slab count"))?;
            write!(out, "{value:>width$}")?
        }
        writeln!(out)?
    }
    Ok(())
}
/// proc_diskstats(5): the third field of each line names a device. The
/// diagnostic for a name no line carries, in the reference's words.
fn missing_partition(stats: &[u8], name: &std::ffi::OsStr) -> Option<Vec<u8>> {
    let name = name.as_bytes();
    let known = stats.split(|&b| b == b'\n').any(|line| {
        line.split(u8::is_ascii_whitespace)
            .filter(|f| !f.is_empty())
            .nth(2)
            == Some(name)
    });
    (!known).then(|| [b"Disk/Partition ", name, b" not found"].concat())
}
fn run(parsed: bu_opt::Parsed<'_>) -> io::Result<u8> {
    let mut unit = b'K';
    let mut mode = "";
    let mut partition = None;
    let mut wide = false;
    let mut once = false;
    let mut timestamp = false;
    let mut skip = false;
    for opt in parsed.options {
        match opt.name {
            "wide" => wide = true,
            "timestamp" => timestamp = true,
            "one-header" => once = true,
            "no-first" => skip = true,
            "unit" => match opt.value.unwrap().as_bytes() {
                [v @ (b'k' | b'K' | b'm' | b'M')] => unit = *v,
                _ => {
                    return Err(io::Error::other(
                        "-S requires k, K, m or M (default is KiB)",
                    ))
                }
            },
            name => {
                if !mode.is_empty() {
                    return Err(io::Error::other("conflicting report modes"));
                }
                mode = name;
                partition = opt.value
            }
        }
    }
    let positive = |i: usize, error: &str| {
        parsed
            .operands
            .get(i)
            .map(|v| {
                v.to_str()
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|&x| x > 0)
                    .ok_or_else(|| io::Error::other(error.to_owned()))
            })
            .transpose()
    };
    let delay = positive(0, "delay must be positive integer")?;
    let count = positive(1, "count must be positive integer")?.unwrap_or(if delay.is_some() {
        u32::MAX
    } else {
        1
    });
    if parsed.operands.len() > 2 {
        return Err(io::Error::other("too many operands"));
    }
    let proc = Proc::new("/");
    let mut out = io::stdout().lock();
    match mode {
        "partition" => {
            let stats = fs::read(proc.procfs().join("diskstats")).map_err(|_| {
                io::Error::other("disk counters unavailable (/proc/diskstats)")
            })?;
            let name = partition.ok_or_else(|| io::Error::other("missing partition"))?;
            if let Some(message) = missing_partition(&stats, name) {
                io::stderr().write_all(&[b"vmstat: ", message.as_slice(), b"\n"].concat())?;
                return Ok(1);
            }
            return Err(io::Error::other("partition statistics are not supported"));
        }
        "disk" | "disk-sum" => {
            return Err(io::Error::other(
                "disk counters unavailable (/proc/diskstats)",
            ))
        }
        "slabs" => {
            slabs(&proc, &mut out)?;
            return Ok(0);
        }
        "forks" => {
            let n = proc
                .system_stat()?
                .into_iter()
                .find(|(k, _)| k == b"processes")
                .and_then(|(_, v)| v.first().copied())
                .ok_or_else(|| io::Error::other("missing processes"))?;
            writeln!(out, "{n:>13} forks")?;
            return Ok(0);
        }
        "stats" => {
            Sample::read(&proc)?.summary(&mut out, unit)?;
            return Ok(0);
        }
        _ => {}
    }
    // Flush each sample together with its headings, including on pipes.
    let mut out = io::BufWriter::new(out);
    let zone = Zone::load(std::env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc());
    let active = mode == "active";
    let mut labels = "r b swpd free buff cache si so bi bo in cs us sy id wa st gu"
        .split_whitespace()
        .map(String::from)
        .collect::<Vec<_>>();
    if active {
        labels[4] = "inact".into();
        labels[5] = "active".into()
    }
    let mut last = Instant::now();
    let mut prev = if skip {
        Some(Sample::read(&proc)?)
    } else {
        None
    };
    // Use LINES with the conventional 24-line terminal fallback, reserving two headings.
    let page = std::env::var("LINES")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(24)
        .saturating_sub(2)
        .max(1);
    for i in 0..count {
        if prev.is_some() {
            std::thread::sleep(Duration::from_secs(delay.unwrap_or(1).into()))
        }
        let now = Instant::now();
        let sample = Sample::read(&proc)?;
        let secs = if prev.is_some() {
            now.duration_since(last).as_secs_f64()
        } else {
            fs::read_to_string(proc.procfs().join("uptime"))?
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|n| n.is_finite() && *n > 0.)
                .ok_or_else(|| io::Error::other("invalid uptime"))?
        };
        if i == 0 || (!once && i % page == 0) {
            writeln!(
                out,
                "{}",
                if wide {
                    "--procs-- -----------------------memory---------------------- ---swap-- -----io---- -system-- ----------cpu----------"
                } else {
                    "procs -----------memory---------- ---swap-- -----io---- -system-- -------cpu-------"
                }
            )?;
            columns(&mut out, &labels, wide)?;
            if timestamp {
                write!(out, "               time")?
            }
            writeln!(out)?
        }
        columns(
            &mut out,
            &sample.values(prev.as_ref(), secs, active, unit),
            wide,
        )?;
        if timestamp {
            let t = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_err(io::Error::other)?;
            let stamp = Timestamp::new(t.as_secs() as i64, 0)
                .and_then(|v| zone.format(v, "%Y-%m-%d %T"))
                .map_err(|_| io::Error::other("invalid clock"))?;
            write!(out, " {stamp}")?
        }
        writeln!(out)?;
        out.flush()?;
        last = now;
        prev = Some(sample)
    }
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
        eprintln!("vmstat: {e}");
        return ExitCode::FAILURE;
    }
    let args = argv.skip(1).collect::<Vec<_>>();
    let specs = &[
        Spec::new("active", Some('a'), Arg::Flag),
        Spec::new("forks", Some('f'), Arg::Flag),
        Spec::new("slabs", Some('m'), Arg::Flag),
        Spec::new("one-header", Some('n'), Arg::Flag),
        Spec::new("stats", Some('s'), Arg::Flag),
        Spec::new("disk", Some('d'), Arg::Flag),
        Spec::new("disk-sum", Some('D'), Arg::Flag),
        Spec::new("partition", Some('p'), Arg::Required),
        Spec::new("unit", Some('S'), Arg::Required),
        Spec::new("timestamp", Some('t'), Arg::Flag),
        Spec::new("wide", Some('w'), Arg::Flag),
        Spec::new("no-first", Some('y'), Arg::Flag),
        Spec::new("help", Some('h'), Arg::Flag),
        Spec::new("version", Some('V'), Arg::Flag),
    ];
    let parsed = match bu_opt::parse_native(specs, &args, false, |_| false) {
        Ok(p) => p,
        Err(e) => {
            let _ = io::stderr().write_all(&[b"vmstat: ".as_slice(), e.as_bytes(), b"\n"].concat());
            return ExitCode::FAILURE;
        }
    };
    for o in &parsed.options {
        match o.name {
            "help" => {
                return bu_diag::Diagnostics("vmstat").report_help("Usage: vmstat [options] [SECONDS [COUNT]]\n-a active memory, -s summary, -f forks, -m slabs, -S k|K|m|M units\n-w widen columns, -t timestamp, -n one header, -y omit boot average\n-d, -D and -p DEVICE require disk counters.\n", 0);
            }
            "version" => {
                return bu_diag::Diagnostics("vmstat")
                    .report_help(concat!("vmstat ", env!("CARGO_PKG_VERSION"), "\n"), 0);
            }
            _ => {}
        }
    }
    match run(parsed) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("vmstat: {e}");
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests;
