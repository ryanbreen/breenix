//! last(1) and lastb(1). Pair records before applying display filters.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Parsed, Spec};
use bu_utmp::{self as db, column, Record};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};
const HELP: &str = "[OPTION]... [USER|TTY]...
Read login history backwards. Select sessions by login or terminal.
  -n, --limit N       Show at most N entries
  -f, --file FILE     Read this log (repeatable)
  -F, --fulltimes     Include seconds and years
  -x, --system        Include shutdowns and run level changes
  -w, --fullnames     Keep long login and host fields
  -a, --hostlast      Move the remote field to the end
  -i, --ip            Print numeric addresses
  -R, --nohostname    Omit the remote field";
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    history(false, env!("CARGO_PKG_VERSION"), argv)
}
pub fn history(bad: bool, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut args = argv.skip(1).collect::<Vec<_>>();
    for arg in &mut args {
        if arg == "--" {
            break;
        }
        if let Some(n) = arg
            .as_bytes()
            .strip_prefix(b"-")
            .filter(|s| !s.is_empty() && s.iter().all(u8::is_ascii_digit))
        {
            let mut limit = OsString::from("-n");
            limit.push(OsStr::from_bytes(n));
            *arg = limit;
        }
    }
    db::cli::command_with_hint(
        if bad { "lastb" } else { "last" },
        version,
        &args,
        &[
            Spec::new("limit", Some('n'), Required),
            Spec::new("file", Some('f'), Required),
            Spec::new("fulltimes", Some('F'), Flag),
            Spec::new("system", Some('x'), Flag),
            Spec::new("fullnames", Some('w'), Flag),
            Spec::new("hostlast", Some('a'), Flag),
            Spec::new("nohostname", Some('R'), Flag),
            Spec::new("ip", Some('i'), Flag),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        HELP,
        |p| {
            let mut files: Vec<_> = p
                .options
                .iter()
                .filter(|o| o.name == "file")
                .filter_map(|o| o.value)
                .collect();
            if files.is_empty() {
                files.push(OsStr::new(if bad { db::FAILED } else { db::HISTORY }));
            }
            for path in files {
                report(path, &p, bad)?;
            }
            Ok(())
        },
    )
}
fn clipped(data: &[u8], wide: bool, width: usize) -> &[u8] {
    if wide {
        data
    } else {
        &data[..data.len().min(width)]
    }
}
fn terminal(out: &mut impl Write, data: &[u8]) -> io::Result<()> {
    for &byte in data {
        match byte {
            128.. => write!(out, "\\{byte:03o}")?,
            0..=8 | 11..=31 | 127 => out.write_all(&[b'*', byte ^ 64])?,
            _ => out.write_all(&[byte])?,
        }
    }
    Ok(())
}
fn report(path: &OsStr, p: &Parsed<'_>, bad: bool) -> io::Result<()> {
    let has = |key| p.options.iter().any(|o| o.name == key);
    let full = has("fulltimes");
    let wide = has("fullnames");
    let hostlast = has("hostlast");
    let limit = p
        .options
        .iter()
        .rev()
        .find(|o| o.name == "limit")
        .and_then(|o| o.value)
        .map(|value| {
            db::cli::number::<usize>(value).map_err(|_| {
                db::cli::fail(
                    [
                        b"failed to parse number: '".as_slice(),
                        value.as_bytes(),
                        b"'",
                    ]
                    .concat(),
                )
            })
        })
        .transpose()?
        .unwrap_or(0);
    let mut file = std::fs::File::open(path).map_err(|e| db::cli::cannot_open(path, &e))?;
    let layout = db::Layout::for_file(&mut file)?;
    let mut remaining = file.metadata()?.len();
    let mut block = [0; db::Layout::BLOCK];
    let zone = db::zone();
    let stamp = |s| db::date(&zone, s, "%a %b %e %T %Y");
    let mut out = io::stdout().lock();
    let mut ends = HashMap::<Vec<u8>, i64>::new();
    let mut boundary = None;
    let mut boot = None;
    let mut shown = 0;
    'history: while remaining > 0 {
        let len = remaining.min(block.len() as u64) as usize;
        remaining -= len as u64;
        file.seek(SeekFrom::Start(remaining))?;
        file.read_exact(&mut block[..len])?;
        for bytes in block[..len].rchunks_exact(layout.size()) {
            let r = Record::decode(bytes, layout);
            let start = r.seconds;
            let mut name = r.user.clone();
            let mut tty = r.line.clone();
            let mut state = "";
            let end = if bad {
                Some(start)
            } else if r.kind == db::BOOT || r.line == b"~" && r.user == b"reboot" {
                let end = boundary
                    .filter(|&(_, reason)| reason == "down")
                    .map(|(t, _)| t);
                state = "still running";
                boundary = Some((start, "crash"));
                boot = Some(start);
                ends.clear();
                name = b"reboot".to_vec();
                tty = b"system boot".to_vec();
                end
            } else if r.user == b"shutdown" && (r.kind == db::RUN_LEVEL || r.line == b"~") {
                boundary = Some((start, "down"));
                ends.clear();
                if !has("system") {
                    continue;
                }
                tty = b"system down".to_vec();
                boot
            } else if matches!(r.kind, db::OLD_TIME | db::NEW_TIME) {
                if !has("system") {
                    continue;
                }
                name = b"date".to_vec();
                tty = if r.kind == db::NEW_TIME {
                    b"new time"
                } else {
                    b"old time"
                }
                .to_vec();
                None
            } else if r.kind == db::RUN_LEVEL {
                let until = boundary.map(|(s, _)| s);
                if matches!(r.pid as u8, b'0' | b'6') {
                    boundary = Some((start, "down"));
                    ends.clear();
                }
                if !has("system") {
                    continue;
                }
                name = b"runlevel".to_vec();
                tty = b"(to lvl ".to_vec();
                tty.push(r.pid as u8);
                tty.push(b')');
                until
            } else if r.kind == db::DEAD || r.kind == db::USER && r.user.is_empty() {
                ends.insert(r.line.clone(), start);
                continue;
            } else if r.active() {
                let next = ends.insert(r.line.clone(), start);
                if next.is_none() {
                    if let Some((time, reason)) = boundary {
                        state = reason;
                        Some(time)
                    } else {
                        state = if r.pid > 0 && !bu_sys::process_gone(r.pid) {
                            "still logged in"
                        } else if full {
                            "gone - no logout"
                        } else {
                            " gone - no logout"
                        };
                        None
                    }
                } else {
                    next
                }
            } else {
                continue;
            };
            if !p.operands.is_empty()
                && !p.operands.iter().any(|s| {
                    s.as_bytes() == name
                        || s.as_bytes() == tty
                        || tty.strip_prefix(b"tty") == Some(s.as_bytes())
                })
            {
                continue;
            }
            let mut buf = Vec::new();
            column(&mut buf, clipped(&name, wide, 8), 8);
            buf.push(b' ');
            column(&mut buf, &tty, 12);
            buf.push(b' ');
            let remote = if has("nohostname") {
                Vec::new()
            } else if has("ip") {
                r.ip().to_string().into_bytes()
            } else {
                r.host.clone()
            };
            if !hostlast && !has("nohostname") {
                column(&mut buf, clipped(&remote, wide, 16), 16);
                buf.push(b' ');
            }
            let date = if full {
                stamp(start)
            } else {
                db::date(&zone, start, "%a %b %e %H:%M")
            };
            let offset = buf.len();
            write!(buf, "{date}")?;
            if let Some(t) = end {
                let finish = if !state.is_empty() && matches!(state, "down" | "crash") {
                    state.to_owned()
                } else if full {
                    stamp(t)
                } else {
                    db::date(&zone, t, "%H:%M")
                };
                let minutes = t.saturating_sub(start).max(0) / 60;
                let days = if minutes >= 1440 {
                    format!("{}+", minutes / 1440)
                } else {
                    String::new()
                };
                write!(
                    buf,
                    " - {finish:<width$}{}({days}{:02}:{:02})",
                    if days.is_empty() { "  " } else { " " },
                    minutes / 60 % 24,
                    minutes % 60,
                    width = if full { 24 } else { 5 }
                )?;
            } else if !state.is_empty() {
                write!(buf, "   {state}")?;
            }
            if hostlast && !remote.is_empty() {
                let width = offset + if full { 65 } else { 38 };
                buf.resize(buf.len().max(width), b' ');
                buf.extend(remote);
            }
            buf.push(b'\n');
            terminal(&mut out, &buf)?;
            shown += 1;
            if limit != 0 && shown == limit {
                break 'history;
            }
        }
    }
    let first = if file.metadata()?.len() == 0 {
        use std::os::unix::fs::MetadataExt;
        file.metadata()?.ctime()
    } else {
        file.rewind()?;
        file.read_exact(&mut block[..layout.size()])?;
        Record::decode(&block[..layout.size()], layout).seconds
    };
    writeln!(out)?;
    terminal(
        &mut out,
        Path::new(path).file_name().unwrap_or(path).as_bytes(),
    )?;
    writeln!(out, " begins {}", stamp(first))
}
