//! Shared lsirq(1) and irqtop(1) reader for per-CPU interrupt counters.
#![forbid(unsafe_code)]
use bu_screen::{Event, InputMode, Terminal};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io::{self, Read, Result, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};
type Counts = BTreeMap<Vec<u8>, u64>;
struct Row<'a> {
    id: &'a [u8],
    name: &'a [u8],
    total: u64,
    delta: u64,
}
#[derive(Default)]
struct Options {
    top: bool,
    batch: bool,
    pairs: bool,
    json: bool,
    nohead: bool,
    soft: bool,
    cpu: Vec<(u32, u32)>,
    stats: String,
    columns: Vec<String>,
    sort: String,
    threshold: u64,
    count: Option<u32>,
    delay: Duration,
    path: Option<PathBuf>,
}
fn bad() -> io::Error {
    io::Error::other("invalid option, column, or counter")
}
fn num<T: std::str::FromStr>(v: &[u8]) -> Result<T> {
    std::str::from_utf8(v)
        .ok()
        .and_then(|v| v.parse().ok())
        .ok_or_else(bad)
}
fn words(s: &[u8]) -> impl Iterator<Item = &[u8]> {
    s.split(u8::is_ascii_whitespace).filter(|w| !w.is_empty())
}
fn read<'a>(data: &'a [u8], o: &Options, old: &Counts) -> Result<(Vec<Row<'a>>, Counts)> {
    let mut lines = data.split(|&c| c == 10);
    let ids = words(lines.next().ok_or_else(bad)?)
        .map(|w| num::<u32>(w.strip_prefix(b"CPU").ok_or_else(bad)?))
        .collect::<Result<Vec<_>>>()?;
    if ids.is_empty() {
        return Err(bad());
    }
    let mut rows = vec![];
    let mut cpus = Counts::new();
    for line in lines {
        let Some(pos) = line.iter().position(|&b| b == b':') else {
            continue;
        };
        let id = line[..pos].trim_ascii();
        let mut rest = line[pos + 1..].trim_ascii();
        let mut total = 0u64;
        for &cpu in &ids {
            let Some(word) = words(rest).next() else {
                break;
            };
            let Ok(n) = num::<u64>(word) else { break };
            rest = rest[word.len()..].trim_ascii_start();
            if o.cpu.is_empty() || o.cpu.iter().any(|&(a, b)| (a..=b).contains(&cpu)) {
                total = total.saturating_add(n);
                let value = cpus.entry(format!("CPU{cpu}").into_bytes()).or_default();
                *value = value.saturating_add(n)
            }
        }
        rows.push(Row {
            id,
            name: rest,
            total,
            delta: total.saturating_sub(old.get(id).copied().unwrap_or(total)),
        });
    }
    rows.sort_by(|a, b| match o.sort.as_str() {
        "TOTAL" => b.total.cmp(&a.total),
        "DELTA" => b.delta.cmp(&a.delta),
        "NAME" => a.name.cmp(b.name),
        _ => num::<u64>(a.id)
            .unwrap_or(u64::MAX)
            .cmp(&num(b.id).unwrap_or(u64::MAX))
            .then_with(|| a.id.cmp(b.id)),
    });
    Ok((rows, cpus))
}
fn quote(w: &mut impl Write, v: &[u8], json: bool) -> Result<()> {
    write!(w, "\"")?;
    for &c in v {
        match c {
            b'"' | b'\\' if json => w.write_all(&[b'\\', c])?,
            0..=31 if json => write!(w, "\\u{c:04x}")?,
            b'"' | b'\\' | 96 | b'$' | 0..=31 if !json => write!(w, "\\x{c:02x}")?,
            _ => w.write_all(&[c])?,
        }
    }
    write!(w, "\"")
}
fn render(w: &mut impl Write, o: &Options, rows: &[Row<'_>], cpus: &Counts) -> Result<()> {
    let mut table = vec![];
    if o.json {
        write!(w, "{{\"interrupts\":[")?
    } else if o.top
        && o.stats != "never"
        && (o.stats == "always"
            || cpus.len() * 16
                <= bu_sys::terminal_columns(io::stdout().as_fd()).unwrap_or(80) as usize)
    {
        for (cpu, n) in cpus {
            w.write_all(cpu)?;
            write!(w, ": {n} ")?
        }
        writeln!(w)?;
    }
    if !o.nohead && !o.json && !o.pairs {
        table.push(
            o.columns
                .iter()
                .map(|s| s.as_bytes().to_vec())
                .collect::<Vec<_>>(),
        )
    }
    for r in rows.iter().filter(|r| r.total >= o.threshold) {
        table.push(
            o.columns
                .iter()
                .map(|k| match k.as_str() {
                    "IRQ" => r.id.to_vec(),
                    "TOTAL" => r.total.to_string().into_bytes(),
                    "DELTA" => r.delta.to_string().into_bytes(),
                    _ => r.name.to_vec(),
                })
                .collect(),
        );
    }
    let mut widths = o.columns.iter().map(String::len).collect::<Vec<_>>();
    for row in &table {
        for (n, v) in widths.iter_mut().zip(row) {
            *n = (*n).max(v.len())
        }
    }
    for (n, row) in table.iter().enumerate() {
        if o.json {
            if n > 0 {
                write!(w, ",")?
            }
            write!(w, "{{")?
        }
        for (i, v) in row.iter().enumerate() {
            if i > 0 {
                write!(w, "{}", if o.json { "," } else { " " })?
            }
            let col = &o.columns[i];
            if o.pairs {
                write!(w, "{col}=")?;
                quote(w, v, false)?
            } else if o.json {
                write!(w, "\"{}\":", col.to_ascii_lowercase())?;
                if matches!(col.as_str(), "TOTAL" | "DELTA") {
                    w.write_all(v)?
                } else {
                    quote(w, v, true)?
                }
            } else {
                let pad = widths[i] - v.len();
                if col != "NAME" {
                    write!(w, "{:pad$}", "")?
                }
                w.write_all(v)?;
                if col == "NAME" && i + 1 < row.len() {
                    write!(w, "{:pad$}", "")?
                }
            }
        }
        if o.json {
            write!(w, "}}")?
        } else {
            writeln!(w)?
        }
    }
    if o.json {
        writeln!(w, "]}}")?
    }
    w.flush()
}
/// An output column, or with `sort` the sort key, named as the reference does.
fn column(s: &str, top: bool, sort: bool) -> Result<String> {
    let c = s.to_ascii_uppercase();
    if matches!(c.as_str(), "IRQ" | "TOTAL" | "NAME") || top && c == "DELTA" {
        Ok(c)
    } else if sort {
        Err(io::Error::other("unsupported column name to sort output"))
    } else {
        Err(io::Error::other(format!("unknown column: {s}")))
    }
}
fn parse(top: bool, mut args: impl Iterator<Item = OsString>) -> Result<Options> {
    let mut o = Options {
        top,
        sort: if top { "DELTA" } else { "TOTAL" }.into(),
        stats: "auto".into(),
        delay: Duration::from_secs(3),
        count: (!top).then_some(1),
        columns: if top {
            vec!["IRQ", "TOTAL", "DELTA", "NAME"]
        } else {
            vec!["IRQ", "TOTAL", "NAME"]
        }
        .into_iter()
        .map(String::from)
        .collect(),
        ..Options::default()
    };
    while let Some(arg) = args.next() {
        let mut flags = arg.as_bytes().strip_prefix(b"-").ok_or_else(bad)?;
        if flags.is_empty() {
            return Err(bad());
        }
        let mut attached = None;
        if let Some(long) = flags.strip_prefix(b"-") {
            let pos = long.iter().position(|&x| x == b'=').unwrap_or(long.len());
            attached = long.get(pos + 1..);
            flags = match &long[..pos] {
                b"output" => b"o",
                b"sort" => b"s",
                b"batch" => b"b",
                b"cpu-stat" => b"c",
                b"cpu-list" => b"C",
                b"delay" => b"d",
                b"json" => b"J",
                b"iter" if top => b"n",
                b"noheadings" if !top => b"n",
                b"pairs" => b"P",
                b"softirq" => b"S",
                b"threshold" => b"t",
                b"input" => b"i",
                _ => return Err(bad()),
            };
        }
        while let Some((&flag, tail)) = flags.split_first() {
            flags = tail;
            match flag {
                b'J' => {
                    o.json = true;
                    o.batch = true
                }
                b'P' if !top => o.pairs = true,
                b'S' => o.soft = true,
                b'n' if !top => o.nohead = true,
                b'b' if top => o.batch = true,
                _ => {
                    let next;
                    let v = if let Some(v) = attached.take() {
                        v
                    } else if !flags.is_empty() {
                        flags
                    } else {
                        next = args.next().ok_or_else(bad)?;
                        next.as_bytes()
                    };
                    if flag == b'i' && !top {
                        o.path = Some(PathBuf::from(OsStr::from_bytes(v)));
                        break;
                    }
                    let s = std::str::from_utf8(v).map_err(|_| bad())?;
                    match flag {
                        b'n' if top => o.count = Some(num(v)?),
                        b'd' if top => {
                            o.delay = Duration::try_from_secs_f64(num(v)?).map_err(|_| bad())?
                        }
                        b'c' if top && matches!(s, "never" | "auto" | "always") => {
                            o.stats = s.into()
                        }
                        b's' => o.sort = column(s, top, true)?,
                        b'o' => {
                            if !s.starts_with('+') {
                                o.columns.clear()
                            }
                            for c in s.trim_start_matches('+').split(',') {
                                o.columns.push(column(c, top, false)?)
                            }
                        }
                        b'C' => {
                            for part in s.split(',') {
                                let (a, b) = part.split_once('-').unwrap_or((part, part));
                                let a = num(a.as_bytes())?;
                                let b = num(b.as_bytes())?;
                                if b < a {
                                    return Err(bad());
                                }
                                o.cpu.push((a, b))
                            }
                        }
                        b't' => {
                            let cut = s
                                .find(|c: char| !c.is_ascii_digit() && c != '.')
                                .unwrap_or(s.len());
                            let scale = match s[cut..].to_ascii_uppercase().as_str() {
                                "" => 1.,
                                "K" | "KIB" => 1024.,
                                "M" | "MIB" => 1048576.,
                                "G" | "GIB" => 1073741824.,
                                _ => return Err(bad()),
                            };
                            o.threshold = (num::<f64>(&v[..cut])? * scale) as u64
                        }
                        _ => return Err(bad()),
                    }
                    break;
                }
            }
            if attached.is_some() {
                return Err(bad());
            }
        }
    }
    if o.json && o.pairs || o.count == Some(0) || o.delay.is_zero() {
        return Err(bad());
    }
    Ok(o)
}
fn run(mut o: Options) -> Result<()> {
    // A table comes through -i. Only a test build (feature `fixture-root`)
    // also reads a recorded tree from the environment.
    #[cfg(feature = "fixture-root")]
    let root = PathBuf::from(std::env::var_os("BREENIX_SYSROOT").unwrap_or_else(|| "/".into()));
    #[cfg(not(feature = "fixture-root"))]
    let root = PathBuf::from("/");
    let path = o.path.take().unwrap_or_else(|| {
        root.join(
            if o.soft {
                "proc/softirqs"
            } else {
                "proc/interrupts"
            },
        )
    });
    let mut term = if o.top && !o.batch {
        Some(Terminal::open_in(InputMode::Prompt)?)
    } else {
        None
    };
    let mut old = Counts::new();
    let mut out = io::stdout().lock();
    loop {
        const LIMIT: u64 = 16 * 1024 * 1024;
        let mut data = Vec::new();
        std::fs::File::open(&path)?
            .take(LIMIT + 1)
            .read_to_end(&mut data)?;
        if data.len() as u64 > LIMIT {
            return Err(io::Error::other("interrupt table too large (16 MiB limit)"));
        }
        let (rows, cpus) = read(&data, &o, &old)?;
        if term.is_some() {
            write!(out, "\x1b[H\x1b[2J")?
        }
        render(&mut out, &o, &rows, &cpus)?;
        old = rows.iter().map(|r| (r.id.to_vec(), r.total)).collect();
        if let Some(n) = &mut o.count {
            *n -= 1;
            if *n == 0 {
                break;
            }
        }
        if let Some(t) = &mut term {
            match t.wait(o.delay)? {
                Event::Key(b'q' | 3) | Event::Eof | Event::Signal(_) => break,
                Event::Key(b'i') => o.sort = "IRQ".into(),
                Event::Key(b't') => o.sort = "TOTAL".into(),
                Event::Key(b'd') => o.sort = "DELTA".into(),
                Event::Key(b'n') => o.sort = "NAME".into(),
                Event::Suspend => t.suspend()?,
                _ => (),
            }
        } else {
            bu_sys::wait_interval(o.delay.as_nanos().try_into().map_err(|_| bad())?)?
        }
    }
    Ok(())
}
fn entry(name: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let top = name == "irqtop";
    if args.iter().any(|v| v == "-V" || v == "--version") {
        println!("{}", bu_diag::version_line(name, env!("CARGO_PKG_VERSION")));
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|v| v == "-h" || v == "--help") {
        println!("Usage: {name} [-SJ] [-o LIST] [-s COLUMN] [-C CPUS] [-t MIN] {}\nSelect interrupt counters by IRQ, TOTAL, or NAME. -S reads soft interrupts. -J emits JSON.",if top{"[-b] [-n COUNT] [-d SECONDS] [-c WHEN] (also DELTA)"}else{"[-nP] [-i FILE]"});
        return ExitCode::SUCCESS;
    }
    if let Err(e) = parse(top, args.into_iter()).and_then(run) {
        eprintln!("{name}: {e}");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    entry("lsirq", argv)
}
pub fn top(argv: impl Iterator<Item = OsString>) -> ExitCode {
    entry("irqtop", argv)
}
