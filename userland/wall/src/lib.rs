//! util-linux wall(1).
use bu_bytes::ByteSlice;
use bu_opt::{
    Arg::{Flag, Required},
    Spec,
};
use bu_utmp::{self as db, message as tty};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::Path,
    process::ExitCode,
    time::{Duration, Instant},
};

#[cfg(test)]
mod tests;

const HELP: &str = "[OPTION]... [MESSAGE... | FILE]
Send a notice to logged-in terminals. With no operands, read standard input.
  -n, --nobanner       Omit the sender heading when running as root
  -g, --group GROUP    Address members of a group by name or number
  -t, --timeout SEC    Limit each terminal write to SEC seconds (default 300)
  -h, -V               Show help or the release, respectively";

fn message(words: &[&OsStr], elevated: bool, mut input: impl Read) -> io::Result<Vec<u8>> {
    match words {
        [] => {
            let mut body = vec![];
            input.read_to_end(&mut body)?;
            Ok(body)
        }
        [word] if Path::new(word).is_file() => {
            if elevated {
                return Err(io::Error::other(
                    "cannot read a file with elevated privileges",
                ));
            }
            fs::read(word)
        }
        _ => Ok(words
            .iter()
            .map(|s| s.as_bytes())
            .collect::<Vec<_>>()
            .join(&b' ')),
    }
}

fn finish_row(out: &mut Vec<u8>, columns: usize) {
    out.resize(out.len() + 79 - columns, b' ');
    out.extend_from_slice(b"\r\n");
}

fn row(out: &mut Vec<u8>, bytes: &[u8]) {
    let mut columns = 0;
    for (offset, unit) in bytes.unit_indices() {
        if unit.scalar() == Some('\t') {
            let next = (columns + 8) & !7;
            if next > 79 {
                finish_row(out, columns);
                columns = 0;
            } else {
                out.resize(out.len() + next - columns, b' ');
                columns = next;
            }
            continue;
        }
        let width = unit
            .scalar()
            .map(bu_locale::wcwidth)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(1);
        if columns + width > 79 {
            finish_row(out, columns);
            columns = 0;
        }
        out.extend_from_slice(&bytes[offset..offset + unit.width()]);
        columns += width;
    }
    finish_row(out, columns);
}

fn render(body: &[u8], quiet: bool, root: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if !quiet || !root {
        let (sender, line) = tty::sender();
        let date = db::date(&db::zone(), db::now(), "%a %b %e %H:%M:%S %Y");
        let title = [
            b"Broadcast message from ".as_slice(),
            &sender,
            b" (",
            &line,
            b") (",
            date.as_bytes(),
            b"):",
        ]
        .concat();
        out.extend_from_slice(b"\r\x07\x07");
        row(&mut out, &title);
    }
    row(&mut out, b"");
    for line in body.split_inclusive(|&c| c == b'\n') {
        let text = tty::printable(line.strip_suffix(b"\n").unwrap_or(line));
        row(&mut out, &text);
    }
    row(&mut out, b"");
    out
}

fn group(text: &OsStr) -> Option<u32> {
    use bu_sys::identity::parse::id;
    if let Some(gid) = id(text.as_bytes()) {
        return Some(gid);
    }
    #[cfg(not(target_os = "breenix"))]
    return bu_sys::identity::group_id(text.as_bytes());
    #[cfg(target_os = "breenix")]
    {
        let data = fs::read("/etc/group").ok()?;
        data.split(|&c| c == b'\n')
            .filter_map(bu_sys::identity::parse::Group::parse)
            .find(|g| g.fields[0] == text.as_bytes())
            .map(|g| g.gid)
    }
}

#[cfg(not(target_os = "breenix"))]
fn member(user: &[u8], gid: u32) -> bool {
    bu_sys::identity::user_by_name(user)
        .is_some_and(|a| a.gid == gid || a.group_list().is_ok_and(|groups| groups.contains(&gid)))
}
#[cfg(target_os = "breenix")]
fn member(user: &[u8], gid: u32) -> bool {
    use bu_sys::identity::parse::{Group, Passwd};
    fs::read("/etc/passwd").is_ok_and(|data| {
        data.split(|&c| c == b'\n')
            .filter_map(Passwd::parse)
            .any(|p| p.fields[0] == user && p.gid == gid)
    }) || fs::read("/etc/group").is_ok_and(|data| {
        data.split(|&c| c == b'\n')
            .filter_map(Group::parse)
            .any(|g| g.gid == gid && g.fields[3].split(|&c| c == b',').any(|s| s == user))
    })
}

fn writable(file: &File, remaining: Duration) -> io::Result<bool> {
    #[cfg(not(target_os = "breenix"))]
    {
        let ms = remaining
            .as_nanos()
            .div_ceil(1_000_000)
            .min(i32::MAX as u128);
        bu_sys::terminal::poll_terminal(file.as_fd(), None, true, ms as i32).map(|r| r.1)
    }
    #[cfg(target_os = "breenix")]
    {
        use libbreenix::{
            io::{poll_events::POLLOUT, poll_ns, PollFd},
            Fd,
        };
        use std::os::fd::AsRawFd;
        let mut fds = [PollFd::new(
            Fd::from_raw(file.as_fd().as_raw_fd() as u64),
            POLLOUT,
        )];
        poll_ns(&mut fds, Some(remaining.as_nanos() as u64))
            .map_err(|libbreenix::error::Error::Os(e)| io::Error::from_raw_os_error(e as i32))?;
        Ok(fds[0].revents & POLLOUT != 0)
    }
}

/// Write what the terminal accepts without waiting, and return the rest.
fn send_now<'a>(file: &mut File, mut bytes: &'a [u8]) -> io::Result<&'a [u8]> {
    while !bytes.is_empty() {
        match file.write(bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(e),
        }
    }
    Ok(bytes)
}

fn send(mut file: File, mut bytes: &[u8], timeout: Duration) -> io::Result<()> {
    let start = Instant::now();
    while !bytes.is_empty() {
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        bytes = send_now(&mut file, bytes)?;
        if !bytes.is_empty() && !writable(&file, remaining)? {
            return Err(io::ErrorKind::TimedOut.into());
        }
    }
    Ok(())
}

/// Serve every terminal that is ready, then wait for the others together.
fn broadcast(files: Vec<File>, bytes: &[u8], timeout: Duration) -> Vec<io::Error> {
    let mut errors = vec![];
    let mut stopped = vec![];
    for mut file in files {
        match send_now(&mut file, bytes) {
            Ok([]) => (),
            Ok(rest) => stopped.push((file, rest)),
            Err(e) => errors.push(e),
        }
    }
    std::thread::scope(|scope| {
        let waits: Vec<_> = stopped
            .into_iter()
            .map(|(file, rest)| scope.spawn(move || send(file, rest, timeout)))
            .collect();
        for wait in waits {
            errors.extend(wait.join().expect("a write does not panic").err());
        }
    });
    errors
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let (uid, euid) = bu_sys::user_ids();
    let elevated = uid != 0 && (uid != euid || bu_sys::real_gid() != bu_sys::effective_gid());
    run(
        &argv.skip(1).collect::<Vec<_>>(),
        io::stdin(),
        uid == 0,
        elevated,
        || db::current(None),
    )
}

fn run(
    args: &[OsString],
    input: impl Read,
    root: bool,
    elevated: bool,
    records: impl FnOnce() -> io::Result<Vec<db::Record>>,
) -> ExitCode {
    let mut status = ExitCode::SUCCESS;
    let result = db::cli::command(
        "wall",
        env!("CARGO_PKG_VERSION"),
        args,
        &[
            Spec::new("nobanner", Some('n'), Flag),
            Spec::new("timeout", Some('t'), Required),
            Spec::new("group", Some('g'), Required),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        HELP,
        |args| {
            let mut quiet = false;
            let mut seconds = 300;
            let mut groups = vec![];
            for opt in args.options {
                let value = opt.value.unwrap_or_default();
                match opt.name {
                    "nobanner" => quiet = true,
                    "timeout" => {
                        let Some(n) = db::cli::number::<u32>(value).ok().filter(|n| *n > 0) else {
                            io::stderr().write_all(
                                &[
                                    b"wall: invalid timeout argument: ".as_slice(),
                                    value.as_bytes(),
                                    b"\n",
                                ]
                                .concat(),
                            )?;
                            status = ExitCode::FAILURE;
                            return Ok(());
                        };
                        seconds = n;
                    }
                    "group" => {
                        groups.push(group(value).ok_or_else(|| io::Error::other("unknown group"))?)
                    }
                    _ => unreachable!(),
                }
            }
            let body = message(&args.operands, elevated, input)?;
            let bytes = render(&body, quiet, root);
            let mut files = vec![];
            for record in records()?.iter().filter(|r| r.active()) {
                if !groups.is_empty() && !groups.iter().any(|&g| member(&record.user, g)) {
                    continue;
                }
                if let Ok((file, _)) = tty::terminal(record, true) {
                    files.push(file);
                }
            }
            for e in broadcast(files, &bytes, Duration::from_secs(seconds.into())) {
                writeln!(io::stderr(), "wall: {e}")?;
            }
            Ok(())
        },
    );
    if result == ExitCode::SUCCESS {
        status
    } else {
        result
    }
}
