//! Activity reporters. Proc counters use the same guest accounting and
//! time conventions as mpstat. Names and paths remain arbitrary bytes.
#![forbid(unsafe_code)]
use bu_proc::Proc;
use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Result, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};
mod disk;
mod history;
mod report;
mod task;
#[cfg(test)]
mod tests;
fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid option or operand")
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid activity data")
}
fn parse<T: std::str::FromStr>(s: &[u8]) -> Result<T> {
    std::str::from_utf8(s)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(bad)
}
fn words(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    line.split(u8::is_ascii_whitespace)
        .filter(|v| !v.is_empty())
}
fn lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|&b| b == 10).filter(|s| !s.is_empty())
}
/// The reporters read proc(5) from /. Only a build with the test-only
/// `fixture-root` feature reads a recorded tree from BREENIX_SYSROOT, for
/// tests/userland_activity.py; no workspace member enables that feature.
fn root() -> Proc {
    #[cfg(feature = "fixture-root")]
    if let Some(root) = env::var_os("BREENIX_SYSROOT") {
        return Proc::new(root);
    }
    Proc::new("/")
}
fn seconds() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs())
}
fn stamp(time: u64, fmt: &str) -> Result<String> {
    let zone = if env::var_os("S_TIME_DEF_TIME").as_deref() == Some(OsStr::new("UTC")) {
        bu_time::Zone::utc()
    } else {
        bu_time::Zone::load(env::var("TZ").ok().as_deref()).unwrap_or_else(|_| bu_time::Zone::utc())
    };
    bu_time::Timestamp::new(time.try_into().map_err(|_| invalid())?, 0)
        .and_then(|t| zone.format(t, fmt))
        .map_err(|_| invalid())
}
/// A system's operating system, host, release, and machine names.
type System = [Vec<u8>; 4];
fn live_system() -> Result<System> {
    let [os, host, release, _, arch, _] = bu_sys::system_fields()?;
    Ok([os, host, release, arch].map(|s| s.as_bytes().to_vec()))
}
/// The system line. It names the CPU count only when one is known.
fn header(
    w: &mut impl Write,
    time: u64,
    count: impl Into<Option<usize>>,
    system: &System,
) -> Result<()> {
    let [os, host, release, arch] = system;
    for part in [os, release] {
        w.write_all(part)?;
        write!(w, " ")?
    }
    write!(w, "(")?;
    w.write_all(host)?;
    write!(w, ") \t{} \t_", stamp(time, "%m/%d/%y")?)?;
    w.write_all(arch)?;
    write!(w, "_")?;
    if let Some(count) = count.into() {
        write!(w, "\t({count} CPU)")?
    }
    writeln!(w)
}
fn uptime(p: &Proc) -> Result<f64> {
    let data = fs::read(p.procfs().join("uptime"))?;
    let value = parse::<f64>(words(&data).next().ok_or_else(invalid)?)?;
    if value > 0. && value.is_finite() {
        Ok(value)
    } else {
        Err(invalid())
    }
}
fn wait(interval: u32) -> Result<()> {
    bu_sys::wait_interval(u64::from(interval) * 1_000_000_000)
}
fn ratio(n: f64, d: f64) -> f64 {
    if d > 0. {
        n / d
    } else {
        0.
    }
}
fn delta<const N: usize>(a: [u64; N], b: [u64; N]) -> [u64; N] {
    std::array::from_fn(|i| a[i].saturating_sub(b[i]))
}
fn cpu(now: [u64; 10], old: [u64; 10]) -> [f64; 10] {
    let d = delta(now, old);
    let total = d[..8].iter().map(|&v| v as f64).sum::<f64>();
    let [u, n, s, idle, wait, irq, soft, steal, g, gn] = d;
    if total == 0. {
        let mut a = [0.; 10];
        a[9] = 100.;
        return a;
    }
    [
        u.saturating_sub(g),
        n.saturating_sub(gn),
        s,
        wait,
        irq,
        soft,
        steal,
        g,
        gn,
        idle,
    ]
    .map(|v| v as f64 * 100. / total)
}
fn compact(p: [f64; 10]) -> [f64; 6] {
    [
        p[0] + p[7],
        p[1] + p[8],
        p[2] + p[4] + p[5],
        p[3],
        p[6],
        p[9],
    ]
}
fn array<const N: usize>(values: &[u64]) -> [u64; N] {
    std::array::from_fn(|i| values.get(i).copied().unwrap_or_default())
}
type Disk = [u64; 17];
type Disks = BTreeMap<Vec<u8>, Disk>;
fn disks(data: &[u8]) -> Result<Disks> {
    let mut result = Disks::new();
    for line in lines(data) {
        let mut fields = words(line);
        let name = fields.nth(2).ok_or_else(invalid)?;
        let v = fields.map(parse).collect::<Result<Vec<u64>>>()?;
        if v.len() < 11 {
            return Err(invalid());
        }
        result.insert(name.to_vec(), array(&v));
    }
    Ok(result)
}
fn rates(d: &Disk, duration: f64, scale: f64) -> [f64; 4] {
    [
        d[0] as f64 + d[4] as f64 + d[11] as f64,
        d[2] as f64 / scale,
        d[6] as f64 / scale,
        d[13] as f64 / scale,
    ]
    .map(|v| ratio(v, duration))
}
fn await_ms(d: &Disk, i: usize) -> f64 {
    ratio(d[i + 3] as f64, d[i] as f64)
}
#[derive(Default)]
struct Args {
    days: Option<u32>,
    format: Option<u8>,
    flags: Vec<u8>,
    values: BTreeMap<u8, Vec<u8>>,
    operands: Vec<OsString>,
    numbers: Vec<u32>,
    dec: usize,
}
impl Args {
    fn has(&self, f: u8) -> bool {
        self.flags.contains(&f)
    }
    fn includes(&self, key: u8, label: &[u8]) -> bool {
        self.value(key)
            .is_none_or(|v| v.split(|&b| b == b',').any(|s| s == label))
    }
    fn value(&self, f: u8) -> Option<&[u8]> {
        self.values.get(&f).map(Vec::as_slice)
    }
    fn interval(&self) -> u32 {
        self.numbers.first().copied().unwrap_or(0)
    }
    fn count(&self) -> u32 {
        self.numbers
            .get(1)
            .copied()
            .unwrap_or(if self.interval() == 0 { 1 } else { u32::MAX })
    }
    fn parse(name: &str, args: Vec<OsString>) -> Result<Self> {
        let mut o = Self {
            dec: 2,
            ..Self::default()
        };
        let (allowed, required, optional): (&[u8], &[u8], &[u8]) = match name {
            "iostat" => (b"cdhkmGstUxyzfpgH", b"fg", b"p"),
            "pidstat" => (b"dHhIlRrstUuvwCGp", b"CGp", b"U"),
            "sadc" | "sa1" => (b"CDFfLS", b"CS", b""),
            "sadf" => (b"CdJjpxUTPse", b"P", b"se"),
            "sar" | "sa2" => (b"ABbCdrSuWwzPnfoseiqI", b"Pni", b"foseqIru"),
            _ => return Err(bad()),
        };
        let mut iter = args.into_iter().peekable();
        let mut options = true;
        let mut exporting = name == "sadf";
        while let Some(arg) = iter.next() {
            let b = arg.as_bytes();
            if options && matches!(name, "sar" | "sadf") {
                if let Some(day) = b
                    .strip_prefix(b"-")
                    .filter(|s| !s.is_empty() && s.iter().all(u8::is_ascii_digit))
                {
                    o.days = Some(parse(day)?);
                    continue;
                }
                if let Some((key, v)) = [
                    (b'D', b"--dev=".as_slice()),
                    (b'N', b"--iface="),
                    (b'K', b"--int="),
                ]
                .into_iter()
                .find_map(|(k, prefix)| b.strip_prefix(prefix).map(|v| (k, v)))
                {
                    if v.is_empty() {
                        return Err(bad());
                    }
                    o.values.insert(key, v.to_vec());
                    continue;
                }
            }
            if options && b == b"+f" && name == "iostat" {
                o.values
                    .insert(b'+', iter.next().ok_or_else(bad)?.as_bytes().to_vec());
                continue;
            }
            if options && b == b"--" {
                exporting = false;
                options = name == "sadf";
                continue;
            }
            if options && b.starts_with(b"--") {
                if let Some(v) = b.strip_prefix(b"--dec=") {
                    o.dec = parse(v)?;
                    if o.dec > 2 {
                        return Err(bad());
                    }
                    continue;
                }
                match b {
                    b"--boot" | b"--sleep" | b"--rotate" if name == "sa1" => o.flags.push(b[2]),
                    b"--pretty" if name == "iostat" => o.flags.push(b'Y'),
                    b"--human" if matches!(name, "iostat" | "pidstat") => o.flags.push(b'X'),
                    _ => return Err(bad()),
                }
                continue;
            }
            if options && b.starts_with(b"-") && b.len() > 1 {
                for (idx, &flag) in b[1..].iter().enumerate() {
                    if exporting && b"dJjpx".contains(&flag) {
                        if o.format.replace(flag).is_some() {
                            return Err(bad());
                        }
                        continue;
                    }
                    let allowed = if name == "sadf" && !exporting {
                        b"ABbCdrSuWwzPnqI".as_slice()
                    } else {
                        allowed
                    };
                    let required = if name == "sadf" && !exporting {
                        b"Pn".as_slice()
                    } else {
                        required
                    };
                    let optional = if name == "sadf" && !exporting {
                        b"qIru".as_slice()
                    } else {
                        optional
                    };
                    if !allowed.contains(&flag) {
                        return Err(bad());
                    }
                    o.flags.push(flag);
                    if required.contains(&flag) || optional.contains(&flag) {
                        let rest = &b[idx + 2..];
                        let value = if !rest.is_empty() && required.contains(&flag) {
                            rest.to_vec()
                        } else if required.contains(&flag)
                            || rest.is_empty()
                                && iter.peek().is_some_and(|x| {
                                    let v = x.as_bytes();
                                    if v.starts_with(b"-") {
                                        return false;
                                    }
                                    match flag {
                                        b'u' | b'r' => v == b"ALL",
                                        b's' | b'e' => v.contains(&b':'),
                                        b'I' => matches!(v, b"ALL" | b"SUM"),
                                        b'q' => matches!(v, b"LOAD" | b"ALL"),
                                        _ => !v.iter().all(u8::is_ascii_digit),
                                    }
                                })
                        {
                            iter.next().ok_or_else(bad)?.as_bytes().to_vec()
                        } else {
                            continue;
                        };
                        if value.is_empty() {
                            return Err(bad());
                        }
                        o.values.insert(flag, value);
                        break;
                    }
                }
            } else if !b.is_empty() && b.iter().all(u8::is_ascii_digit) {
                o.numbers.push(parse(b)?)
            } else {
                o.operands.push(arg)
            }
        }
        if o.value(b'n').is_some_and(|v| !matches!(v, b"DEV" | b"ALL")) {
            return Err(bad());
        }
        if o.numbers.len() > 2
            || o.numbers.get(1) == Some(&0)
            || o.numbers.len() == 2 && o.interval() == 0
        {
            return Err(bad());
        }
        Ok(o)
    }
}
pub fn main(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    if args.first().is_some_and(|v| v == "--version" || v == "-V") {
        println!("{}", bu_diag::version_line(name, version));
        return ExitCode::SUCCESS;
    }
    if args.first().is_some_and(|v| v == "--help") {
        let usage=match name{
 "iostat"=>"[-cdxkmz] [DEVICE ...] [INTERVAL [COUNT]]\nReport CPU usage and disk transfers. Use -x for latency and queue statistics.",
 "pidstat"=>"[-urdw] [-p PID,...|SELF|ALL] [INTERVAL [COUNT]]\nSample CPU, memory, I/O, or context switches for selected processes.",
 "sadc"=>"[-DFfL] [-C TEXT] [-S SET] [INTERVAL [COUNT]] [FILE]\nCollect activity in binary records. A dash selects the daily file.",
 "sa1"=>"[--boot|--sleep|--rotate|INTERVAL COUNT]\nAdd a sample or marker to the daily log.",
 "sa2"=>"[REPORT OPTIONS]\nSummarize the daily activity log.",
 "sadf"=>"[-d|-j|-p|-x] [FILE] [-- REPORT OPTIONS]\nExport stored activity as delimited text, JSON, or XML.",
 _=>"[-urdbwqA] [-f FILE|-o FILE] [INTERVAL [COUNT]]\nRead saved records or sample live counters."
 };
        println!("Usage: {name} {usage}");
        return ExitCode::SUCCESS;
    }
    let mut out = io::stdout().lock();
    let result = Args::parse(name, args)
        .and_then(|o| match name {
            "iostat" => disk::run(&o, &mut out),
            "pidstat" => task::run(&o, &mut out),
            "sa1" | "sadc" => history::collect(name, &o, &mut out),
            _ => report::run(name, &o, &mut out),
        })
        .and_then(|_| out.flush());
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if let Some(f) = e
                .get_ref()
                .and_then(|v| v.downcast_ref::<history::FileError>())
            {
                return f.print();
            }
            eprintln!("{name}: {e}");
            ExitCode::from(if e.kind() == io::ErrorKind::NotFound {
                2
            } else {
                1
            })
        }
    }
}
