//! pmap(1) formats and exit statuses. Addresses and offsets are hexadecimal
//! per proc_pid_maps(5). Memory figures use proc_pid_smaps(5) KiB units.
#![forbid(unsafe_code)]
use bu_proc::{Mapping, Proc};
use std::io::{self, Write};

#[derive(Default, PartialEq, Clone, Copy)]
enum Mode {
    #[default]
    Basic,
    Device,
    Extended,
    Detail,
    All,
}
#[derive(Default)]
struct Options {
    mode: Mode,
    quiet: bool,
    path: bool,
    kernel: bool,
    low: u64,
    high: Option<u64>,
}
fn printable(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .map(|&b| match b {
            b'\n' => b' ',
            b if b.is_ascii_control() => b'.',
            _ => b,
        })
        .collect()
}
fn address(s: &[u8]) -> Option<u64> {
    std::str::from_utf8(s.strip_prefix(b"0x").unwrap_or(s))
        .ok()
        .and_then(|s| u64::from_str_radix(s, 16).ok())
}
impl Options {
    fn range(&mut self, s: &[u8]) -> io::Result<()> {
        // The Linux reference quotes the whole -A argument.
        let unparsed = || {
            let value = bu_diag::option_value(std::os::unix::ffi::OsStrExt::from_bytes(s));
            io::Error::other(format!("failed to parse argument: '{value}'"))
        };
        let mut nums = s.splitn(2, |&b| b == b',');
        let low = nums.next().unwrap_or_default();
        self.low = if low.is_empty() {
            0
        } else {
            address(low).ok_or_else(unparsed)?
        };
        self.high = match nums.next() {
            None => Some(self.low),
            Some(b"") => None,
            Some(high) => Some(address(high).ok_or_else(unparsed)?),
        };
        Ok(())
    }
    fn name<'a>(&self, m: &'a Mapping) -> &'a [u8] {
        match m.path.as_slice() {
            b"" => b"[ anon ]",
            b"[stack]" => b"[ stack ]",
            v if v.starts_with(b"[") && !self.kernel => b"[ anon ]",
            v if self.path => v,
            v => v.rsplit(|&b| b == b'/').next().unwrap_or(v),
        }
    }
    fn display(&self, p: &Proc, pid: u32, out: &mut dyn Write) -> io::Result<()> {
        let mut columns = Vec::new();
        let mut maps = match self.mode {
            Mode::Basic | Mode::Device => p.maps(pid)?,
            // macOS exposes regions without smaps counters. Detailed
            // output can still show all available mapping fields.
            _ if p.native() => {
                p.stat(pid)?;
                p.maps(pid)?
            }
            Mode::Extended => p.smaps(pid)?,
            _ => p.smaps_columns(pid, &mut columns)?,
        };
        maps.retain(|m| m.end > self.low && self.high.is_none_or(|h| m.start <= h));
        if p.native() && self.mode == Mode::Extended && !maps.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "per-region resident and dirty counts are unavailable",
            ));
        }
        let cmd = p.cmdline(pid).unwrap_or_default().join(&b' ');
        write!(out, "{pid}:   ")?;
        if cmd.is_empty() {
            if let Ok(s) = p.stat(pid) {
                out.write_all(&printable(&s.comm))?
            }
        } else {
            out.write_all(&printable(&cmd))?
        }
        writeln!(out)?;
        if matches!(self.mode, Mode::Detail | Mode::All) {
            return self.detail(&maps, columns, out);
        }
        if !self.quiet {
            match self.mode {
                Mode::Extended => writeln!(
                    out,
                    "Address           Kbytes     RSS   Dirty Mode  Mapping"
                )?,
                Mode::Device => writeln!(
                    out,
                    "Address           Kbytes Mode  Offset           Device    Mapping"
                )?,
                _ => (),
            }
        }
        let (mut size, mut rss, mut dirty, mut writable, mut shared) =
            (0u128, 0u128, 0u128, 0u128, 0u128);
        for m in &maps {
            let kb = u128::from(m.end.saturating_sub(m.start)) / 1024;
            size += kb;
            let mut mode = m.permissions.clone();
            if mode.last() == Some(&b's') {
                shared += kb
            } else {
                if mode.get(1) == Some(&b'w') {
                    writable += kb
                }
                if mode.last() == Some(&b'p') {
                    mode.pop();
                    mode.push(b'-')
                }
            }
            mode.push(b'-');
            let mode = std::str::from_utf8(&mode).map_err(io::Error::other)?;
            let (major, minor) = m.device;
            write!(out, "{:016x} ", m.start)?;
            match self.mode {
                Mode::Basic => write!(out, "{kb:6}K {mode} ")?,
                Mode::Device => write!(
                    out,
                    "{kb:7} {mode} {:016x} {major:02x}:{minor:02x}     ",
                    m.offset
                )?,
                Mode::Extended => {
                    let r = metric(m, b"Rss");
                    let d = metric(m, b"Shared_Dirty") + metric(m, b"Private_Dirty");
                    rss += r;
                    dirty += d;
                    write!(out, "{kb:7} {r:7} {d:7} {mode} ")?
                }
                Mode::Detail | Mode::All => unreachable!(),
            }
            out.write_all(&printable(self.name(m)))?;
            writeln!(out)?;
        }
        if !self.quiet {
            match self.mode {
                Mode::Basic => writeln!(out, " total {size:16}K")?,
                Mode::Device => writeln!(
                    out,
                    "mapped: {size}K    writeable/private: {writable}K    shared: {shared}K"
                )?,
                Mode::Extended => {
                    // procps 4.0.4 in the pinned image ends this line with a space.
                    writeln!(out, "---------------- ------- ------- ------- ")?;
                    writeln!(out, "total kB         {size:7} {rss:7} {dirty:7}")?
                }
                _ => unreachable!(),
            }
        }
        Ok(())
    }

    fn detail(
        &self,
        maps: &[Mapping],
        mut keys: Vec<Vec<u8>>,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        if self.mode == Mode::Detail {
            keys.retain(|k| {
                matches!(
                    k.as_slice(),
                    b"Size"
                        | b"Rss"
                        | b"Pss"
                        | b"Pss_Dirty"
                        | b"Referenced"
                        | b"Anonymous"
                        | b"KSM"
                        | b"LazyFree"
                        | b"Swap"
                        | b"SwapPss"
                        | b"Locked"
                )
            });
        }
        let mut header = vec!["Address", "Perm", "Offset", "Device", "Inode"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut totals = vec![String::new(); header.len()];
        for key in &keys {
            header.push(String::from_utf8_lossy(key).into_owned());
            let sum = !key.ends_with(b"PageSize")
                && maps
                    .iter()
                    .any(|m| m.details.get(key).is_some_and(|v| v.ends_with(b" kB")));
            totals.push(if sum {
                maps.iter()
                    .map(|m| metric(m, key))
                    .sum::<u128>()
                    .to_string()
            } else {
                String::new()
            });
        }
        let mut widths: Vec<_> = header
            .iter()
            .zip(&totals)
            .map(|(h, t)| h.len().max(t.len()))
            .collect();
        let mut rows = Vec::new();
        for m in maps {
            let mut row = vec![
                format!("{:016x}", m.start),
                String::from_utf8_lossy(&m.permissions).into_owned(),
                format!("{:08x}", m.offset),
                format!("{:02x}:{:02x}", m.device.0, m.device.1),
                m.inode.to_string(),
            ];
            for key in &keys {
                let v = m
                    .details
                    .get(key)
                    .map(Vec::as_slice)
                    .filter(|v| !v.is_empty())
                    .unwrap_or(b"-");
                row.push(String::from_utf8_lossy(v.strip_suffix(b" kB").unwrap_or(v)).into_owned());
            }
            for (w, v) in widths.iter_mut().zip(&row) {
                *w = (*w).max(v.len());
            }
            rows.push(row);
        }
        let print = |out: &mut dyn Write, row: &[String]| -> io::Result<()> {
            for (v, &w) in row.iter().zip(&widths) {
                write!(out, "{v:>w$} ")?;
            }
            Ok(())
        };
        if !self.quiet {
            print(out, &header)?;
            writeln!(out, "Mapping")?;
        }
        for (m, row) in maps.iter().zip(rows) {
            print(out, &row)?;
            out.write_all(&printable(self.name(m)))?;
            writeln!(out)?;
        }
        if !self.quiet {
            let rule: Vec<_> = widths
                .iter()
                .zip(&totals)
                .map(|(&w, t)| {
                    if t.is_empty() {
                        String::new()
                    } else {
                        "=".repeat(w)
                    }
                })
                .collect();
            print(out, &rule)?;
            writeln!(out)?;
            print(out, &totals)?;
            writeln!(out, "KB")?;
        }
        Ok(())
    }
}
fn metric(m: &Mapping, key: &[u8]) -> u128 {
    m.details
        .get(key)
        .and_then(|v| v.split(u8::is_ascii_whitespace).next())
        .and_then(|s| std::str::from_utf8(s).ok())
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
        .into()
}
fn run(p: &Proc, args: &[&[u8]], out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    let mut o = Options::default();
    let mut ids = vec![];
    let mut words = args.iter().copied();
    while let Some(arg) = words.next() {
        let opts = match arg {
            b"--" => {
                ids.extend(words);
                break;
            }
            b"-h" | b"--help" => {
                bu_diag::stdout(|out| {
                    writeln!(out,"Usage: pmap [-x|-X|-XX|-d] [-qpk] [-A LOW[,HIGH]] PID...\n-x show RSS and dirty pages   -X show memory counters   -XX include all fields\n-d show offsets and devices   -q omit headings and totals\n-p keep full paths   -k use kernel labels   -A select hexadecimal addresses")
                })?;
                return Ok(0);
            }
            b"-V" | b"--version" => {
                bu_diag::stdout(|out| {
                    writeln!(
                        out,
                        "{}",
                        bu_diag::version_line("pmap", env!("CARGO_PKG_VERSION"))
                    )
                })?;
                return Ok(0);
            }
            b"--extended" => b"x",
            b"--device" => b"d",
            b"--show-path" => b"p",
            b"--quiet" => b"q",
            b"--use-kernel-name" => b"k",
            b"--range" => b"A",
            s if s.starts_with(b"--range=") => {
                o.range(&s[8..])?;
                continue;
            }
            s if s.starts_with(b"-") => &s[1..],
            _ => {
                ids.push(arg);
                continue;
            }
        };
        for (i, b) in opts.iter().enumerate() {
            match b {
                b'x' | b'd' | b'X' => {
                    let next = match b {
                        b'x' => Mode::Extended,
                        b'd' => Mode::Device,
                        _ if matches!(o.mode, Mode::Detail | Mode::All) => Mode::All,
                        _ => Mode::Detail,
                    };
                    if o.mode != Mode::Basic && o.mode != next && next != Mode::All {
                        return Err(io::Error::other("incompatible formats"));
                    }
                    o.mode = next
                }
                b'q' => o.quiet = true,
                b'p' => o.path = true,
                b'k' => o.kernel = true,
                b'A' => {
                    o.range(if i + 1 < opts.len() {
                        &opts[i + 1..]
                    } else {
                        words
                            .next()
                            .ok_or_else(|| io::Error::other("missing range"))?
                    })?;
                    break;
                }
                _ => return Err(io::Error::other("unknown option")),
            }
        }
    }
    if ids.is_empty() {
        return Err(io::Error::other("expected a process ID"));
    }
    let mut status = 0;
    for id in ids {
        let pid = std::str::from_utf8(id.strip_prefix(b"/proc/").unwrap_or(id))
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| io::Error::other("invalid process ID"))?;
        match o.display(p, pid, out) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => status = 42,
            Err(e) => {
                writeln!(err, "pmap: {pid}: {e}")?;
                return Ok(1);
            }
        }
    }
    Ok(status)
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("pmap: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let args = argv.skip(1).collect::<Vec<_>>();
    let args = args
        .iter()
        .map(|a| a.as_encoded_bytes())
        .collect::<Vec<_>>();
    let mut err = io::stderr().lock();
    match run(&Proc::new("/"), &args, &mut io::stdout().lock(), &mut err) {
        Ok(s) => s.into(),
        Err(e) => {
            let _ = writeln!(err, "pmap: {e}");
            1.into()
        }
    }
}
#[cfg(test)]
mod tests;
