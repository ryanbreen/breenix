//! slabtop(1) on slabinfo(5) 2.1 records.
#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use bu_screen::{Event, InputMode, Screen, Terminal};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    process::ExitCode,
    time::Duration,
};

struct Cache<'a> {
    name: &'a [u8],
    active: u64,
    total: u64,
    size: u64,
    per: u64,
    pages: u64,
    used: u64,
    slabs: u64,
}
impl Cache<'_> {
    fn cache_pages(&self) -> u128 {
        self.pages as u128 * self.slabs as u128
    }
    fn percent(&self) -> u128 {
        (self.active as u128 * 100) / self.total.max(1) as u128
    }
}

fn parse(data: &[u8]) -> io::Result<Vec<Cache<'_>>> {
    let mut lines = data.split(|&c| c == b'\n');
    if lines.next() != Some(b"slabinfo - version: 2.1".as_slice()) {
        return Err(io::Error::other("expected slabinfo version 2.1"));
    }
    let bad = || io::Error::other("malformed slabinfo record");
    let mut rows = Vec::new();
    for line in lines.filter(|s| !s.is_empty() && !s.starts_with(b"#")) {
        if rows.len() == 8192 {
            return Err(io::Error::other("more than 8192 caches"));
        }
        let fields: Vec<_> = line
            .split(u8::is_ascii_whitespace)
            .filter(|w| !w.is_empty())
            .take(16)
            .collect();
        if fields.len() < 16
            || fields[6] != b":"
            || fields[7] != b"tunables"
            || fields[11] != b":"
            || fields[12] != b"slabdata"
        {
            return Err(bad());
        }
        let num = |i: usize| {
            std::str::from_utf8(fields[i])
                .ok()
                .and_then(|s| s.parse::<u32>().ok())
                .map(u64::from)
                .ok_or_else(bad)
        };
        rows.push(Cache {
            name: fields[0],
            active: num(1)?,
            total: num(2)?,
            size: num(3)?,
            per: num(4)?,
            pages: num(5)?,
            used: num(13)?,
            slabs: num(14)?,
        });
    }
    if rows.is_empty() {
        return Err(io::Error::other("no slab caches reported"));
    }
    Ok(rows)
}

const KEYS: &[u8] = b"abclvnopsu";
fn sort(caches: &mut [Cache], key: u8) {
    let value = |c: &Cache| match key {
        b'a' => c.active as u128,
        b'b' => c.per as u128,
        b'c' => c.cache_pages(),
        b'l' => c.slabs as u128,
        b'v' => c.used as u128,
        b'n' => 0,
        b'p' => c.pages as u128,
        b's' => c.size as u128,
        b'u' => c.percent(),
        _ => c.total as u128,
    };
    caches.sort_unstable_by(|a, b| value(b).cmp(&value(a)).then(a.name.cmp(b.name)));
}

fn units(bytes: f64, human: bool) -> String {
    if !human {
        return format!("{:.2}K", bytes / 1024.);
    }
    let mut n = bytes;
    for unit in ["B", "Ki", "Mi", "Gi", "Ti", "Pi"] {
        if n < 999.5 || unit == "Pi" {
            return if n < 10. && unit != "B" {
                format!("{n:.1}{unit}")
            } else {
                format!("{n:.0}{unit}")
            };
        }
        n /= 1024.;
    }
    unreachable!()
}

fn report(rows: &[Cache], page: u64, human: bool, out: &mut impl Write) -> io::Result<()> {
    let sum = |f: fn(&Cache) -> u128| rows.iter().map(f).sum::<u128>();
    let total = sum(|c| c.total.into());
    let mut summary = |label: &str, a: u128, b: u128| {
        let pct = a as f64 * 100. / b.max(1) as f64;
        let show = |n: u128| {
            if label == "Size" {
                units(n as f64, human)
            } else {
                n.to_string()
            }
        };
        let title = format!("Active / Total {label} (% used)");
        writeln!(out, " {title:<34}: {} / {} ({pct:.1}%)", show(a), show(b))
    };
    summary("Objects", sum(|c| c.active.into()), total)?;
    summary("Slabs", sum(|c| c.used.into()), sum(|c| c.slabs.into()))?;
    summary(
        "Caches",
        sum(|c| u128::from(c.active != 0)),
        rows.len() as u128,
    )?;
    let bytes = sum(|c| (c.total * c.size).into());
    summary("Size", sum(|c| (c.active * c.size).into()), bytes)?;
    let sizes = rows.iter().map(|c| c.size);
    writeln!(
        out,
        " Minimum / Average / Maximum Object : {} / {} / {}\n",
        units(sizes.clone().min().unwrap_or(0) as f64, human),
        units(bytes as f64 / total.max(1) as f64, human),
        units(sizes.max().unwrap_or(0) as f64, human)
    )?;
    writeln!(
        out,
        "  OBJS ACTIVE  USE OBJ SIZE  SLABS OBJ/SLAB CACHE SIZE NAME"
    )?;
    for c in rows {
        let allocated = c.cache_pages() * page as u128;
        let cache = if human {
            units(allocated as f64, true)
        } else {
            format!("{}K", allocated / 1024)
        };
        write!(
            out,
            "{:6} {:6} {:3}% {:>8} {:6} {:8} {:>10} ",
            c.total,
            c.active,
            c.percent(),
            units(c.size as f64, human),
            c.slabs,
            c.per,
            cache
        )?;
        out.write_all(c.name)?;
        out.write_all(b"\n")?;
    }
    Ok(())
}

fn snapshot(key: u8, page: u64, human: bool, out: &mut impl Write) -> io::Result<()> {
    let mut data = Vec::new();
    const LIMIT: u64 = 1 << 20;
    std::fs::File::open("/proc/slabinfo")
        .and_then(|f| f.take(LIMIT + 1).read_to_end(&mut data))
        .map_err(|e| io::Error::other(format!("/proc/slabinfo: {e}")))?;
    if data.len() > LIMIT as usize {
        return Err(io::Error::other("slabinfo exceeds 1 MiB"));
    }
    let mut rows = parse(&data)?;
    sort(&mut rows, key);
    report(&rows, page, human, out)
}
fn run(parsed: Parsed) -> io::Result<()> {
    let (mut once, mut human, mut delay, mut key) = (false, false, None, b'o');
    if !parsed.operands.is_empty() {
        return Err(io::Error::other("unexpected operand"));
    }
    for o in parsed.options {
        let value = o.value.unwrap_or_default().as_encoded_bytes();
        match o.name {
            "once" => once = true,
            "human" => human = true,
            "delay" => {
                delay = Some(
                    std::str::from_utf8(value)
                        .ok()
                        .and_then(|v| v.parse::<u32>().ok())
                        .filter(|&d| d > 0)
                        .ok_or_else(|| io::Error::other("expected positive delay"))?,
                )
            }
            "sort" => match value {
                [k] if KEYS.contains(&k.to_ascii_lowercase()) => key = k.to_ascii_lowercase(),
                _ => return Err(io::Error::other("unknown sort criterion")),
            },
            _ => unreachable!(),
        }
    }
    if once && delay.is_some() {
        return Err(io::Error::other("Cannot combine -d and -o options"));
    }
    let page = bu_sys::configuration::system(30)?
        .filter(|&p| p > 0)
        .ok_or_else(|| io::Error::other("page size unavailable"))? as u64;
    if once {
        return snapshot(key, page, human, &mut io::stdout().lock());
    }
    let mut terminal = Terminal::open_in(InputMode::Cbreak)?;
    let mut screen = Screen::new(io::stdout().lock(), false)?;
    loop {
        let (rows, cols) = terminal.window();
        let mut data = Vec::new();
        snapshot(key, page, human, &mut data)?;
        let lines: Vec<_> = data
            .split(|&c| c == b'\n')
            .take(rows)
            .map(|s| s[..s.len().min(cols)].to_vec())
            .collect();
        screen.draw(rows, cols, &lines, false)?;
        match terminal.wait(Duration::from_secs(delay.unwrap_or(3).into()))? {
            Event::Key(b'q' | b'Q') | Event::Eof | Event::Signal(_) => return Ok(()),
            Event::Key(k) if KEYS.contains(&k.to_ascii_lowercase()) => key = k.to_ascii_lowercase(),
            Event::Suspend => screen.suspend(&terminal, false)?,
            _ => {}
        }
    }
}

const HELP: &str = "Usage: slabtop [-o | -d SECONDS] [-s KEY] [--human]
  -o, --once       Write one full report and exit
  -d, --delay N    Refresh every N seconds (default 3)
  -s, --sort KEY   Rank by total objects (o), active objects (a), objects per slab (b),
                   cache size (c), slabs (l), active slabs (v), name (n), pages per
                   slab (p), object size (s), or utilization (u)
      --human      Scale sizes to fit
  -h, --help       Show usage
  -V, --version    Show the release
Press a sort key to reorder, Space to refresh, or q to quit.
";
const OPTIONS: &[Spec] = &[
    Spec::new("once", Some('o'), Arg::Flag),
    Spec::new("sort", Some('s'), Arg::Required),
    Spec::new("delay", Some('d'), Arg::Required),
    Spec::new("human", None, Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("slabtop: {e}");
        return ExitCode::FAILURE;
    }
    let diag = bu_diag::Diagnostics("slabtop");
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => diag.error(e, 1),
    }
}
#[cfg(test)]
mod tests;
