//! pmap(1) formats and exit statuses. Addresses and offsets are hexadecimal
//! per proc_pid_maps(5). Memory figures use proc_pid_smaps(5) KiB units.
use bu_proc::{Mapping, Proc};
use std::{
    collections::BTreeSet,
    io::{self, Write},
};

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
fn address(s: &[u8]) -> io::Result<u64> {
    std::str::from_utf8(s.strip_prefix(b"0x").unwrap_or(s))
        .ok()
        .and_then(|s| u64::from_str_radix(s, 16).ok())
        .ok_or_else(|| io::Error::other("invalid address"))
}
impl Options {
    fn range(&mut self, s: &[u8]) -> io::Result<()> {
        let mut nums = s.splitn(2, |&b| b == b',');
        let low = nums.next().unwrap_or_default();
        self.low = if low.is_empty() { 0 } else { address(low)? };
        self.high = match nums.next() {
            None => Some(self.low),
            Some(b"") => None,
            Some(high) => Some(address(high)?),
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
        let mut maps = match self.mode {
            Mode::Basic | Mode::Device => p.maps(pid)?,
            _ => p.smaps(pid)?,
        };
        maps.retain(|m| m.end > self.low && self.high.is_none_or(|h| m.start <= h));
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
        let detail = matches!(self.mode, Mode::Detail | Mode::All);
        let mut columns = BTreeSet::new();
        if detail {
            for m in &maps {
                for key in m.details.keys() {
                    if self.mode == Mode::All
                        || !matches!(
                            key.as_slice(),
                            b"VmFlags"
                                | b"KernelPageSize"
                                | b"MMUPageSize"
                                | b"Locked"
                                | b"Referenced"
                                | b"Anonymous"
                        )
                    {
                        columns.insert(key.as_slice());
                    }
                }
            }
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
                Mode::Detail | Mode::All => {
                    write!(out, "         Address Perm   Offset Device Inode")?;
                    for k in &columns {
                        write!(out, " ")?;
                        out.write_all(k)?
                    }
                    writeln!(out, " Mapping")?
                }
                _ => (),
            }
        }
        let (mut size, mut rss, mut dirty, mut writable, mut shared) =
            (0u128, 0u128, 0u128, 0u128, 0u128);
        let mut totals = vec![0u128; columns.len()];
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
                Mode::Detail | Mode::All => {
                    out.write_all(&m.permissions)?;
                    write!(
                        out,
                        " {:08x} {major:02x}:{minor:02x} {:5} ",
                        m.offset, m.inode
                    )?;
                    for (i, &key) in columns.iter().enumerate() {
                        if let Some(value) = m.details.get(key) {
                            let val = value.strip_suffix(b" kB").unwrap_or(value);
                            out.write_all(val)?;
                            if val.len() != value.len() {
                                totals[i] += metric(m, key)
                            }
                        } else {
                            write!(out, "-")?
                        }
                        write!(out, " ")?
                    }
                }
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
                    writeln!(out, "---------------- ------- ------- -------")?;
                    writeln!(out, "total kB         {size:7} {rss:7} {dirty:7}")?
                }
                _ => {
                    write!(out, "total kB")?;
                    for (key, total) in columns.iter().zip(totals) {
                        if maps
                            .iter()
                            .any(|m| m.details.get(*key).is_some_and(|v| v.ends_with(b" kB")))
                            && !key.ends_with(b"PageSize")
                        {
                            write!(out, " ")?;
                            out.write_all(key)?;
                            write!(out, "={total}")?
                        }
                    }
                    writeln!(out)?
                }
            }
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
                writeln!(out,"Usage: pmap [-x|-X|-XX|-d] [-qpk] [-A LOW[,HIGH]] PID...\n-x show RSS and dirty pages   -X show memory counters   -XX include all fields\n-d show offsets and devices   -q omit headings and totals\n-p keep full paths   -k use kernel labels   -A select hexadecimal addresses")?;
                return Ok(0);
            }
            b"-V" | b"--version" => {
                writeln!(out, "pmap {}", env!("CARGO_PKG_VERSION"))?;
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
fn main() -> std::process::ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("pmap: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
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
