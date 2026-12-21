#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_time::{Timestamp, Zone};
use bu_utmp::{self as db, column, Record};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufRead, BufReader, Read, Write},
    net::IpAddr,
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

fn invalid() -> io::Error {
    io::Error::other("invalid utmpdump line")
}
fn parse<T: std::str::FromStr>(b: &[u8]) -> io::Result<T> {
    std::str::from_utf8(b.trim_ascii())
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(invalid)
}
fn reverse(line: &[u8]) -> io::Result<Record> {
    let mut rest = line.trim_ascii();
    let mut fields = [&[][..]; 8];
    for f in &mut fields {
        rest = rest.strip_prefix(b"[").ok_or_else(invalid)?;
        let end = rest.iter().position(|&b| b == b']').ok_or_else(invalid)?;
        *f = &rest[..end];
        rest = rest[end + 1..].trim_ascii_start();
    }
    let [kind, pid, id, user, tty, host, addr, stamp] = fields;
    let mut row = Record {
        kind: parse(kind)?,
        pid: parse(pid)?,
        user: user.trim_ascii_end().into(),
        line: tty.trim_ascii_end().into(),
        host: host.trim_ascii_end().into(),
        ..Default::default()
    };
    row.id
        .get_mut(..id.len())
        .ok_or_else(invalid)?
        .copy_from_slice(id);
    match parse(addr)? {
        IpAddr::V4(a) => row.address[..4].copy_from_slice(&a.octets()),
        IpAddr::V6(a) => row.address = a.octets(),
    }
    if !stamp.is_empty() {
        let iso = std::str::from_utf8(stamp)
            .map_err(|_| invalid())?
            .replace(',', ".");
        let epoch = Timestamp::new(0, 0).map_err(|_| invalid())?;
        let time = Zone::utc().parse(&iso, epoch).map_err(|_| invalid())?;
        row.seconds = time.seconds();
        row.micros = i64::from(time.nanoseconds() / 1000);
    }
    Ok(row)
}
fn dump(row: &Record, out: &mut dyn Write) -> io::Result<()> {
    let mut line = format!("[{}] [{:05}]", row.kind, row.pid).into_bytes();
    let id = row.id.split(|&b| b == 0).next().unwrap_or_default();
    for (field, width) in [(id, 4), (&row.user, 8), (&row.line, 12), (&row.host, 20)] {
        line.extend_from_slice(b" [");
        let start = line.len();
        column(&mut line, field, width);
        for byte in &mut line[start..] {
            if !(b' '..=b'~').contains(byte) || matches!(*byte, b'[' | b']') {
                *byte = b'?';
            }
        }
        line.push(b']');
    }
    write!(line, " [{:<15}] [", row.ip().to_string())?;
    if row.seconds != 0 || row.micros != 0 {
        write!(
            line,
            "{},{:06}+00:00",
            db::date(&Zone::utc(), row.seconds, "%Y-%m-%dT%H:%M:%S"),
            row.micros
        )?;
    }
    line.extend_from_slice(b"]\n");
    out.write_all(&line)
}
const HELP: &str = "[-r] [-o OUTPUT] [FILE]
Print bracketed fields from FILE or standard input.
  -r, --reverse   Encode text as binary login records
  -o, --output    Write the result to OUTPUT";

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    db::cli::command_with_hint(
        "utmpdump",
        env!("CARGO_PKG_VERSION"),
        &argv.skip(1).collect::<Vec<_>>(),
        &[
            Spec::new("reverse", Some('r'), Flag),
            Spec::new("output", Some('o'), Required),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        HELP,
        |p| {
            if p.operands.len() > 1 {
                return Err(db::cli::extra());
            }
            let rev = p.options.iter().any(|o| o.name == "reverse");
            let path = p
                .operands
                .first()
                .copied()
                .unwrap_or(OsStr::new("/dev/stdin"));
            let mut layout = None;
            let mut input: Box<dyn Read> = if p.operands.is_empty() {
                Box::new(io::stdin().lock())
            } else {
                let mut file = File::open(path).map_err(|e| db::cli::cannot_open(path, &e))?;
                if !rev && file.metadata()?.is_file() {
                    layout = Some(db::Layout::for_file(&mut file)?);
                }
                Box::new(file)
            };
            let verb = if rev { "undump" } else { "dump" };
            io::stderr().write_all(
                &[
                    format!("Utmp {verb} of ").as_bytes(),
                    path.as_bytes(),
                    b"\n",
                ]
                .concat(),
            )?;
            let mut out: Box<dyn Write> = match p.options.iter().rev().find_map(|o| o.value) {
                Some(f) => {
                    use std::os::unix::fs::MetadataExt;
                    if let (Ok(src), Ok(dst)) = (std::fs::metadata(path), std::fs::metadata(f)) {
                        if src.dev() == dst.dev() && src.ino() == dst.ino() {
                            return Err(io::Error::other("input and output are the same file"));
                        }
                    }
                    Box::new(File::create(f)?)
                }
                None => Box::new(io::stdout().lock()),
            };
            if rev {
                for line in BufReader::new(input).split(b'\n') {
                    let line = line?;
                    if !line.trim_ascii().is_empty() {
                        out.write_all(&reverse(&line)?.encode(db::Layout::native())?)?;
                    }
                }
            } else {
                let mut block = Vec::with_capacity(db::Layout::BLOCK);
                loop {
                    block.clear();
                    if input
                        .by_ref()
                        .take(db::Layout::BLOCK as u64)
                        .read_to_end(&mut block)?
                        == 0
                    {
                        break;
                    }
                    let stride = match layout {
                        Some(value) => value,
                        None => *layout.insert(db::Layout::detect(&block)?),
                    };
                    if !block.len().is_multiple_of(stride.size()) {
                        return Err(invalid());
                    }
                    for bytes in block.chunks_exact(stride.size()) {
                        dump(&Record::decode(bytes, stride), &mut out)?;
                    }
                }
            }
            out.flush()
        },
    )
}
