//! lsfd(1), proc_pid_fd(5), and proc_pid_fdinfo(5).
#![forbid(unsafe_code)]
use bu_holds::{
    escaped, files,
    net::{Protocol, Socket, Sockets},
    uid, user,
};
use bu_proc::Proc;
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
const DEFAULT: &str = "COMMAND,PID,USER,ASSOC,XMODE,TYPE,SOURCE,MNTID,INODE,NAME";
const COLUMNS:&str="COMMAND PID UID USER ASSOC FD MODE XMODE TYPE STTYPE SOURCE MAJ:MIN MNTID INODE NAME KNAME POS SIZE DELETED SOCK.PROTONAME SOCK.LISTENING SOCK.STATE";
const NUMBERS: [&str; 7] = ["PID", "UID", "FD", "MNTID", "INODE", "POS", "SIZE"];
fn column(word: &[u8]) -> io::Result<String> {
    COLUMNS
        .split_whitespace()
        .find(|c| c.as_bytes().eq_ignore_ascii_case(word))
        .map(String::from)
        .ok_or_else(|| io::Error::other(bu_mount::columns::UnknownColumn(word.to_vec())))
}
const HELP: &str = "Usage: lsfd [-p PID,...] [-Q EXPR] [-n] [-o LIST] [-r]\nList open files. Compare columns with ==, !=, <, >, or =~ and combine with and, or, and !.";

fn run(argv: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut args = argv.skip(1);
    let mut pids = Vec::new();
    let mut filters = Vec::new();
    let mut headings = true;
    let mut columns = DEFAULT.as_bytes().to_vec();
    let mut raw = false;
    let bad = || io::Error::other("invalid option or argument");
    let mut out = io::stdout().lock();
    while let Some(a) = args.next() {
        let mut parts = a.as_encoded_bytes().splitn(2, |&b| b == b'=');
        let opt = parts.next().unwrap();
        let attached = parts.next();
        let mut flags: &[u8] = match opt {
            b"-h" | b"--help" => return writeln!(out, "{HELP}\nColumns: {COLUMNS}"),
            b"-V" | b"--version" => {
                return writeln!(
                    out,
                    "{}",
                    bu_diag::version_line("lsfd", env!("CARGO_PKG_VERSION"))
                )
            }
            b"--pid" => b"p",
            b"--filter" => b"Q",
            b"--output" => b"o",
            b"--noheadings" => b"n",
            b"--raw" => b"r",
            _ => a.as_encoded_bytes().strip_prefix(b"-").ok_or_else(bad)?,
        };
        while let Some((&k, rest)) = flags.split_first() {
            flags = rest;
            match k {
                b'n' => headings = false,
                b'r' => raw = true,
                b'p' | b'Q' | b'o' => {
                    let next;
                    let value = if !rest.is_empty() {
                        rest
                    } else if let Some(v) = attached {
                        v
                    } else {
                        next = args.next().ok_or_else(bad)?;
                        next.as_encoded_bytes()
                    };
                    match k {
                        b'p' => {
                            for item in value.split(|&b| b == b',') {
                                pids.push(
                                    std::str::from_utf8(item)
                                        .ok()
                                        .and_then(|s| s.parse::<u32>().ok())
                                        .ok_or_else(bad)?,
                                )
                            }
                        }
                        b'Q' => filters.push(bu_filter::parse(value, &|word| {
                            column(word).map(|name| (name.clone(), NUMBERS.contains(&name.as_str())))
                        })?),
                        _ => {
                            if let Some(extra) = value.strip_prefix(b"+") {
                                columns.push(b',');
                                columns.extend(extra)
                            } else {
                                columns = value.to_vec()
                            }
                        }
                    }
                    break;
                }
                _ => return Err(bad()),
            }
        }
    }
    let columns = columns
        .split(|&b| b == b',')
        .map(column)
        .collect::<io::Result<Vec<_>>>()?;
    let proc = Proc::new("/");
    let mut sockets = Sockets::default();
    for proto in [Protocol::Tcp, Protocol::Udp] {
        let _ = sockets.load_inet(&proc, proto);
    }
    let _ = sockets.load_unix(&proc);
    let processes = if pids.is_empty() {
        proc.select(|_| true)?
    } else {
        pids.sort_unstable();
        pids.dedup();
        pids.into_iter()
            .filter_map(|pid| proc.stat(pid).ok())
            .collect()
    };
    let mut rows = Vec::new();
    for s in processes {
        let mounts = std::fs::read(proc.process(s.pid).join("mountinfo")).unwrap_or_default();
        let id = uid(&proc, s.pid);
        let account = user(&proc, id);
        'file: for f in files(&proc, s.pid) {
            let fd = f.fd.trim_end_matches(['r', 'w', 'u']);
            let numbered = fd.parse::<u32>().is_ok();
            let path = f.path.as_os_str().as_encoded_bytes();
            let dev =
                f.id.map(|i| format!("{}:{}", i.device.0, i.device.1))
                    .unwrap_or_default();
            let (protocol, state) = match sockets.lookup(&f) {
                Some(Socket::Inet(info)) => (
                    info.protocol.name().to_ascii_uppercase(),
                    match info.state {
                        1 => "established",
                        10 => "listen",
                        7 => "close",
                        _ => "",
                    },
                ),
                Some(Socket::Unix { listening, .. }) => {
                    ("UNIX".into(), if *listening { "listen" } else { "" })
                }
                _ => (String::new(), ""),
            };
            let get = |key: &str| -> Vec<u8> {
                match key {
                    "COMMAND" => return s.comm.clone(),
                    "USER" => return account.clone(),
                    "KNAME" | "NAME" => return path.to_vec(),
                    "PID" => s.pid.to_string(),
                    "UID" => id.map(|n| n.to_string()).unwrap_or_default(),
                    "ASSOC" => match f.fd.as_str() {
                        "txt" => "exe",
                        "rtd" => "rtd",
                        _ => fd,
                    }
                    .into(),
                    "FD" if numbered => fd.into(),
                    "TYPE" if !protocol.is_empty() => protocol.clone(),
                    "TYPE" | "STTYPE" => f.kind.to_ascii_uppercase(),
                    "MAJ:MIN" => dev.clone(),
                    "SOURCE" => {
                        if path.starts_with(b"pipe:[") {
                            return b"pipefs".to_vec();
                        }
                        if path.starts_with(b"socket:[") {
                            return b"sockfs".to_vec();
                        }
                        if let Some((1, minor)) = f.rdev {
                            return format!("mem:{minor}").into_bytes();
                        }
                        return mounts
                            .split(|&b| b == 10)
                            .find_map(|line| {
                                let mut fields = line.split(|&b| b == 32);
                                if fields.nth(2)? != dev.as_bytes() {
                                    return None;
                                }
                                fields.find(|s| *s == b"-")?;
                                let fs = fields.next()?;
                                let source = fields.next()?;
                                Some(if source == b"none" { fs } else { source }.to_vec())
                            })
                            .unwrap_or_default();
                    }
                    "POS" => f.pos.map(|n| n.to_string()).unwrap_or_default(),
                    "SIZE" => f.size.map(|n| n.to_string()).unwrap_or_default(),
                    "INODE" => f.inode.map(|n| n.to_string()).unwrap_or_default(),
                    "DELETED" => path.ends_with(b" (deleted)").to_string(),
                    "SOCK.PROTONAME" => protocol.clone(),
                    "SOCK.STATE" => state.into(),
                    "SOCK.LISTENING" => (state == "listen").to_string(),
                    "MODE" | "XMODE" => {
                        let mode = match f.fd.as_bytes().last() {
                            Some(b'r') => "r--",
                            Some(b'w') => "-w-",
                            Some(b'u') => "rw-",
                            _ => "---",
                        };
                        if key == "XMODE" {
                            format!("{mode}---")
                        } else {
                            mode.into()
                        }
                    }
                    "MNTID" if !numbered => "0".into(),
                    "MNTID" if numbered => {
                        return std::fs::read(proc.process(s.pid).join("fdinfo").join(fd))
                            .ok()
                            .and_then(|data| {
                                data.split(|&b| b == b'\n').find_map(|l| {
                                    Some(l.strip_prefix(b"mnt_id:")?.trim_ascii().to_vec())
                                })
                            })
                            .unwrap_or_default()
                    }
                    _ => String::new(),
                }
                .into_bytes()
            };
            for q in &filters {
                if !q.test(&get)? {
                    continue 'file;
                }
            }
            if headings && raw {
                writeln!(out, "{}", columns.join(" "))?;
                headings = false
            }
            let row = columns
                .iter()
                .map(|key| {
                    let value = escaped(&get(key));
                    if raw {
                        value
                            .split(|&b| b == b' ')
                            .collect::<Vec<_>>()
                            .join(b"\\x20".as_slice())
                    } else {
                        value
                    }
                })
                .collect::<Vec<_>>();
            if raw {
                out.write_all(&row.join(&b' '))?;
                writeln!(out)?
            } else {
                rows.push(row)
            }
        }
    }
    bu_proc::write_table(
        &mut out,
        &columns.iter().map(String::as_str).collect::<Vec<_>>(),
        &rows,
        headings,
        &["COMMAND", "USER", "NAME", "KNAME"],
    )
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            match bu_mount::columns::unknown_column("lsfd", &e) {
                Some(line) => {
                    let _ = io::stderr().write_all(&line);
                }
                None => eprintln!("lsfd: {e}"),
            }
            ExitCode::FAILURE
        }
    }
}
