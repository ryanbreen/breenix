//! free(1) units, fields and sampling. proc_meminfo(5) supplies KiB.
use bu_proc::Counters;
use std::time::Duration;
#[derive(Default)]
struct Options {
    wide: bool,
    total: bool,
    human: bool,
    si: bool,
    lohi: bool,
    line: bool,
    committed: bool,
    power: Option<usize>,
}
impl Options {
    fn size(&self, kib: u64) -> String {
        let base: u128 = if self.si { 1000 } else { 1024 };
        let bytes = u128::from(kib) * 1024;
        if !self.human {
            return (bytes / base.pow(self.power.unwrap_or(1) as u32)).to_string();
        }
        let mut i = 0;
        let mut unit = 1;
        while i < 6 && bytes >= unit * base {
            unit *= base;
            i += 1
        }
        let suffix = if self.si {
            ["B", "k", "M", "G", "T", "P", "E"]
        } else {
            ["B", "Ki", "Mi", "Gi", "Ti", "Pi", "Ei"]
        };
        let value = bytes as f64 / unit as f64;
        if i > 0 && value < 10. {
            format!("{value:.1}{}", suffix[i])
        } else {
            format!("{value:.0}{}", suffix[i])
        }
    }
}
fn report(m: &Counters, o: &Options) -> io::Result<String> {
    let get = |key: &str| m.get(key.as_bytes()).copied().unwrap_or_default();
    let need = |key: &str| {
        m.get(key.as_bytes())
            .copied()
            .ok_or_else(|| io::Error::other(format!("missing {key}")))
    };
    let total = need("MemTotal")?;
    let free = need("MemFree")?;
    let available = need("MemAvailable")?;
    let used = total.saturating_sub(available);
    let shared = need("Shmem")?;
    let buffers = get("Buffers");
    let cache = need("Cached")? + need("SReclaimable")?;
    let swap = get("SwapTotal");
    let remaining = get("SwapFree");
    let swapped = swap.saturating_sub(remaining);
    let size = |n| o.size(n);
    // Widths and labels from the C locale Linux capture.
    if o.line {
        return Ok(format!(
            "SwapUse{:>12} CachUse{:>12}  MemUse{:>12} MemFree{:>12} \n",
            size(swapped),
            size(cache + buffers),
            size(used),
            size(free)
        ));
    }
    let mut text = String::from("               total        used        free      shared");
    let mut mem = vec![total, used, free, shared];
    if o.wide {
        text.push_str("     buffers       cache");
        mem.extend([buffers, cache])
    } else {
        text.push_str("  buff/cache");
        mem.push(buffers + cache)
    }
    text.push_str("   available\n");
    mem.push(available);
    let mut row = |name: &str, values: &[u64]| {
        text.push_str(&format!("{name:<8}"));
        for &n in values {
            text.push_str(&format!(" {:>11}", size(n)))
        }
        text.push('\n');
    };
    row("Mem:", &mem);
    if o.lohi {
        let high = get("HighTotal");
        let unused = get("HighFree");
        let low = total.saturating_sub(high);
        let left = free.saturating_sub(unused);
        row("Low:", &[low, low.saturating_sub(left), left]);
        row("High:", &[high, high.saturating_sub(unused), unused]);
    }
    row("Swap:", &[swap, swapped, remaining]);
    if o.total {
        row("Total:", &[total + swap, used + swapped, free + remaining])
    }
    if o.committed {
        let limit = need("CommitLimit")?;
        let committed = need("Committed_AS")?;
        row(
            "Comm:",
            &[limit, committed, limit.saturating_sub(committed)],
        )
    }
    Ok(text)
}
/// proc_meminfo(5), or on macOS the same counters from the host.
fn meminfo() -> io::Result<Counters> {
    #[cfg(target_os = "macos")]
    return Ok(bu_sys::sysinfo::memory()?
        .into_iter()
        .map(|(key, kib)| (key.as_bytes().to_vec(), kib))
        .collect());
    #[cfg(not(target_os = "macos"))]
    bu_proc::Proc::new("/").meminfo()
}
fn run(parsed: bu_opt::Parsed<'_>) -> io::Result<u8> {
    let mut o = Options::default();
    let mut delay = None;
    let mut count = None;
    if !parsed.operands.is_empty() {
        return Err(io::Error::other("unexpected operand"));
    }
    for opt in parsed.options {
        let value = opt.value.unwrap_or_default();
        let invalid = |prefix: &[u8], suffix: &[u8]| -> io::Result<u8> {
            io::stderr().write_all(
                &[
                    b"free: ".as_slice(),
                    prefix,
                    value.as_bytes(),
                    suffix,
                    b"\n",
                ]
                .concat(),
            )?;
            Ok(1)
        };
        match opt.name {
            "human" => o.human = true,
            "wide" => o.wide = true,
            "total" => o.total = true,
            "lohi" => o.lohi = true,
            "line" => o.line = true,
            "committed" => o.committed = true,
            "si" => o.si = true,
            "count" => {
                let Some(n) = value.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                    return invalid(b"failed to parse count argument: '", b"'");
                };
                if n == 0 {
                    return invalid(
                        b"failed to parse count argument: '",
                        b"': Numerical result out of range",
                    );
                }
                count = Some(u64::from(n));
            }
            "seconds" => {
                let Some(n) = value
                    .to_str()
                    .and_then(|s| s.replace(',', ".").parse::<f64>().ok())
                else {
                    return invalid(b"seconds argument failed: '", b"': Invalid argument");
                };
                let Some(interval) = Duration::try_from_secs_f64(n).ok().filter(|d| !d.is_zero())
                else {
                    return invalid(b"seconds argument `", b"' is not positive number");
                };
                delay = Some(interval);
            }
            key => {
                let power = match key {
                    "bytes" => 0,
                    "kibi" | "kilo" => 1,
                    "mebi" | "mega" => 2,
                    "gibi" | "giga" => 3,
                    "tebi" | "tera" => 4,
                    "pebi" | "peta" => 5,
                    _ => unreachable!(),
                };
                o.si |= matches!(key, "kilo" | "mega" | "giga" | "tera" | "peta");
                if o.power.replace(power).is_some() {
                    return Err(io::Error::other("multiple unit options"));
                }
            }
        }
    }
    let mut out = io::stdout().lock();
    let mut left = count.unwrap_or(if delay.is_some() { u64::MAX } else { 1 });
    loop {
        out.write_all(report(&meminfo()?, &o)?.as_bytes())?;
        left -= 1;
        if left == 0 {
            break;
        }
        if !o.line {
            writeln!(out)?
        }
        out.flush()?;
        std::thread::sleep(delay.unwrap_or(Duration::from_secs(1)));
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
        eprintln!("free: {e}");
        return ExitCode::FAILURE;
    }
    let args = argv.skip(1).collect::<Vec<_>>();
    let specs = &[
        Spec::new("bytes", Some('b'), Arg::Flag),
        Spec::new("kibi", Some('k'), Arg::Flag),
        Spec::new("mebi", Some('m'), Arg::Flag),
        Spec::new("gibi", Some('g'), Arg::Flag),
        Spec::new("tebi", None, Arg::Flag),
        Spec::new("pebi", None, Arg::Flag),
        Spec::new("kilo", None, Arg::Flag),
        Spec::new("mega", None, Arg::Flag),
        Spec::new("giga", None, Arg::Flag),
        Spec::new("tera", None, Arg::Flag),
        Spec::new("peta", None, Arg::Flag),
        Spec::new("si", None, Arg::Flag),
        Spec::new("human", Some('h'), Arg::Flag),
        Spec::new("wide", Some('w'), Arg::Flag),
        Spec::new("total", Some('t'), Arg::Flag),
        Spec::new("count", Some('c'), Arg::Required),
        Spec::new("seconds", Some('s'), Arg::Required),
        Spec::new("lohi", Some('l'), Arg::Flag),
        Spec::new("line", Some('L'), Arg::Flag),
        Spec::new("committed", Some('v'), Arg::Flag),
        Spec::new("help", None, Arg::Flag),
        Spec::new("version", Some('V'), Arg::Flag),
    ];
    let parsed = match bu_opt::parse_native(specs, &args, false, |_| false) {
        Ok(p) => p,
        Err(e) => {
            let _ = io::stderr().write_all(&[b"free: ".as_slice(), e.as_bytes(), b"\n"].concat());
            return ExitCode::FAILURE;
        }
    };
    for o in &parsed.options {
        match o.name {
            "help" => {
                return bu_diag::Diagnostics("free").report_help("Usage: free [options]\n-h human units, -b bytes, -k/-m/-g binary units, --si decimal units\n-w split buffers and cache, -t totals, -l low/high, -L single line, -v commitments\n-s SECONDS between reports, -c COUNT limits reports\n", 0);
            }
            "version" => {
                return bu_diag::Diagnostics("free")
                    .report_help(concat!("free ", env!("CARGO_PKG_VERSION"), "\n"), 0);
            }
            _ => {}
        }
    }
    match run(parsed) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("free: {e}");
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests;
