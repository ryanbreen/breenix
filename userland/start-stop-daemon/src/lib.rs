//! start-stop-daemon
#![forbid(unsafe_code)]
#[cfg(test)]
mod tests;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("start", Some('S'), Arg::Flag),
    Spec::new("stop", Some('K'), Arg::Flag),
    Spec::new("background", Some('b'), Arg::Flag),
    Spec::new("make-pidfile", Some('m'), Arg::Flag),
    Spec::new("pidfile", Some('p'), Arg::Required),
    Spec::new("exec", Some('x'), Arg::Required),
    Spec::new("user", Some('u'), Arg::Required),
    Spec::new("name", Some('n'), Arg::Required),
    Spec::new("test", Some('t'), Arg::Flag),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("oknodo", Some('o'), Arg::Flag),
    Spec::new("startas", Some('a'), Arg::Required),
    Spec::new("remove-pidfile", None, Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP:&str="Usage: start-stop-daemon -S|-K [MATCHES] [OPTIONS] [-- ARGS ...]\nRequire every specified match. Use -p PIDFILE, -x EXECUTABLE, -u USER, or -n NAME.\n-S starts a missing service. -K sends TERM. -b detaches, and -m writes the PID.\n-a specifies a separate start program. -t previews, -q quiets, and -o accepts no action.";
fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s.to_owned())
}
/// A usage error, which the reference follows with a pointer to --help.
#[derive(Debug)]
struct Usage(&'static str);
impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Usage {}
/// The report of a stop that matched no process, naming the most specific selector.
fn nothing_to_stop(
    name: Option<&OsStr>,
    exec: Option<&OsStr>,
    file: Option<&OsStr>,
    user: Option<&OsStr>,
) -> Vec<u8> {
    let mut line = b"No ".to_vec();
    if let Some(what) = name.or(exec) {
        line.extend_from_slice(what.as_bytes());
    } else if let Some(file) = file {
        line.extend_from_slice(b"process in pidfile '");
        line.extend_from_slice(file.as_bytes());
        line.push(b'\'');
    } else if let Some(user) = user {
        line.extend_from_slice(b"process(es) owned by '");
        line.extend_from_slice(user.as_bytes());
        line.push(b'\'');
    }
    line.extend_from_slice(b" found running; none killed.\n");
    line
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => {
            let mut out = io::stderr().lock();
            let _ = out.write_all(b"start-stop-daemon: ");
            let _ = out.write_all(e.as_bytes());
            let _ = writeln!(out);

            return ExitCode::from(3);
        }
    };
    for o in &parsed.options {
        match o.name {
            "help" => return bu_sys::finish("start-stop-daemon", writeln!(io::stdout(), "{HELP}")),
            "version" => {
                return bu_sys::finish(
                    "start-stop-daemon",
                    writeln!(
                        io::stdout(),
                        "{}",
                        bu_diag::version_line("start-stop-daemon", env!("CARGO_PKG_VERSION"))
                    ),
                )
            }
            _ => (),
        }
    }
    match run(parsed) {
        Ok(n) => ExitCode::from(n),
        Err(e) => {
            let usage = e.get_ref().is_some_and(|e| e.is::<Usage>());
            let _ = writeln!(io::stderr(), "start-stop-daemon: {e}");
            if usage {
                let _ = writeln!(
                    io::stderr(),
                    "Try 'start-stop-daemon --help' for more information."
                );
            }
            ExitCode::from(3)
        }
    }
}

use bu_proc::{Proc, Stat};
use std::{
    fs::{self, OpenOptions},
    io::Read,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
};
fn read_pid(path: &Path, alone: bool) -> io::Result<Option<u32>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags((bu_sys::OpenFlags::NOFOLLOW | bu_sys::OpenFlags::NONBLOCK) as i32)
        .open(path)
    {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        r => r?,
    };
    let m = file.metadata()?;
    if !m.is_file() || m.mode() & 2 != 0 || alone && m.uid() != 0 && bu_sys::user_ids().1 == 0 {
        return Err(bad("unsafe pidfile"));
    }
    let mut data = Vec::new();
    file.take(64).read_to_end(&mut data)?;
    if data.len() == 64 {
        return Err(bad("invalid pidfile"));
    }
    Ok(std::str::from_utf8(data.trim_ascii())
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|n| (1..=i32::MAX as u32).contains(n)))
}
fn run(p: Parsed<'_>) -> io::Result<u8> {
    let has = |k| p.options.iter().any(|o| o.name == k);
    let val = |k| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == k)
            .and_then(|o| o.value)
    };
    let start = has("start");
    if start == has("stop") {
        return Err(bad("specify one of --start or --stop"));
    }
    let file = val("pidfile").map(Path::new);
    let exec = val("exec").map(Path::new);
    let name = val("name").map(OsStr::as_bytes);
    let proc = Proc::new("/");
    let uid = val("user")
        .map(|u| {
            proc.user_id(u.as_bytes())?
                .ok_or_else(|| bad("unknown user"))
        })
        .transpose()?;
    let alone = uid.is_none() && name.is_none() && exec.is_none();
    if alone && file.is_none() {
        return Err(io::Error::other(Usage(
            "need at least one of --exec, --pid, --ppid, --pidfile, --user or --name",
        )));
    }
    if has("make-pidfile") && file.is_none() {
        return Err(bad("--make-pidfile requires --pidfile"));
    }
    let exe = exec.map(fs::metadata).transpose()?;
    let matches = |s: &Stat| {
        if s.pid == std::process::id()
            || s.pid == 0
            || s.pid > i32::MAX as u32
            || s.state == b'Z'
            || name.is_some_and(|n| s.comm != n)
        {
            return false;
        }
        if let Some(uid) = uid {
            let owner = proc.status(s.pid).ok().and_then(|fields| {
                bu_sys::identity::parse::id(
                    fields
                        .get(b"Uid".as_slice())?
                        .split(u8::is_ascii_whitespace)
                        .next()?,
                )
            });
            if owner != Some(uid) {
                return false;
            }
        }
        if let Some(expected) = &exe {
            let link = proc.process(s.pid).join("exe");
            let actual = fs::metadata(&link).or_else(|_| fs::metadata(fs::read_link(link)?));
            if !actual.is_ok_and(|m| m.dev() == expected.dev() && m.ino() == expected.ino()) {
                return false;
            }
        }
        true
    };
    let found = if let Some(path) = file {
        match read_pid(path, alone)? {
            Some(pid) => match proc.stat(pid) {
                Ok(s) if s.pid == pid && matches(&s) => vec![s],
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => vec![],
            },
            None => vec![],
        }
    } else {
        proc.select(matches)?
    };
    if start != found.is_empty() {
        if !has("quiet") {
            if start {
                writeln!(io::stdout(), "already running")?
            } else {
                io::stdout().write_all(&nothing_to_stop(
                    val("name"),
                    val("exec"),
                    val("pidfile"),
                    val("user"),
                ))?
            }
        }
        return Ok(u8::from(!has("oknodo")));
    }
    if !start {
        for s in found {
            if has("test") {
                if !has("quiet") {
                    writeln!(io::stdout(), "Would send signal 15 to {}", s.pid)?
                }
            } else {
                let current = proc.stat(s.pid)?;
                if !matches(&current) || current.field(22) != s.field(22) {
                    return Err(bad("process changed"));
                }
                bu_sys::process::kill(s.pid as i32, bu_sys::signal::SIGTERM)?
            }
        }
        if has("remove-pidfile") && !has("test") {
            if let Some(path) = file {
                fs::remove_file(path)?
            }
        }
        return Ok(0);
    }
    let program = val("startas")
        .or(val("exec"))
        .ok_or_else(|| bad("missing executable"))?;
    if has("test") {
        if !has("quiet") {
            let mut out = io::stdout().lock();
            out.write_all(b"Would start ")?;
            out.write_all(program.as_bytes())?;
            writeln!(out)?
        }
        return Ok(0);
    }
    let mut c = Command::new(program);
    c.args(p.operands).current_dir("/");
    if has("background") {
        bu_sys::launch::new_session(&mut c, false);
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    }
    let mut handle = if has("make-pidfile") {
        let f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .custom_flags((bu_sys::OpenFlags::NOFOLLOW | bu_sys::OpenFlags::NONBLOCK) as i32)
            .mode(0o644)
            .open(file.unwrap())?;
        let m = f.metadata()?;
        if !m.is_file()
            || m.nlink() != 1
            || m.uid() != bu_sys::user_ids().1
            || m.mode() & 0o022 != 0
        {
            return Err(bad("unsafe pidfile"));
        }
        f.set_len(0)?;
        Some(f)
    } else {
        None
    };
    if has("background") {
        // Mark inherited descriptors before spawn creates its own exec error pipe.
        for entry in fs::read_dir("/proc/self/fd")? {
            if let Ok(fd) = entry?.file_name().to_string_lossy().parse::<i32>() {
                if fd > 2 {
                    bu_sys::launch::inherit(fd, true)?;
                }
            }
        }
        let child = c.spawn()?;
        if let Some(f) = &mut handle {
            writeln!(f, "{}", child.id())?
        }
        Ok(0)
    } else {
        if let Some(f) = &mut handle {
            writeln!(f, "{}", std::process::id())?
        }
        Err(c.exec())
    }
}
