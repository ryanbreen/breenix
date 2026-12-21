//! SysV run levels over the Breenix supervisor's authenticated control socket.
//! init(8)'s run-level client, halt(8), reboot(8), and shutdown(8) ask the
//! supervisor through this crate, and the supervisor records boots and level
//! changes with it.
#![forbid(unsafe_code)]
use bu_utmp::{self as db, Record};
use std::{
    ffi::OsString,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    process::ExitCode,
};

#[cfg(test)]
mod tests;

pub struct Records<'a> {
    live: &'a Path,
    history: &'a Path,
}
pub fn records() -> Records<'static> {
    Records {
        live: Path::new(db::LIVE),
        history: Path::new(db::HISTORY),
    }
}
fn system(kind: i16, user: &[u8], id: [u8; 4], pid: i32) -> Record {
    Record {
        kind,
        user: user.to_vec(),
        id,
        pid,
        line: b"~".to_vec(),
        seconds: db::now(),
        ..Record::default()
    }
}
impl Records<'_> {
    fn publish(&self, record: Record) -> io::Result<()> {
        db::update(self.live, &record)?;
        db::append(self.history, &record)
    }
    pub fn boot(&self) -> io::Result<()> {
        // Login readers run without privilege. Leave existing site policy
        // intact, and create new public databases before the first update.
        use std::os::unix::fs::OpenOptionsExt;
        for path in [self.live, self.history] {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .open(path)
            {
                Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
                _ => (),
            }
        }
        self.publish(system(db::BOOT, b"reboot", *b"~~\0\0", 0))
    }
    pub fn level(&self, previous: u8, current: u8) -> io::Result<()> {
        self.publish(system(
            db::RUN_LEVEL,
            b"runlevel",
            *b"rl\0\0",
            i32::from(u16::from_be_bytes([previous, current])),
        ))
    }
    pub fn sweep(&self, gone: impl Fn(i32) -> bool) -> io::Result<()> {
        db::sweep(self.live, self.history, gone)
    }
    pub fn shutdown(&self) -> io::Result<()> {
        db::append(
            self.history,
            &system(db::RUN_LEVEL, b"shutdown", *b"~~\0\0", 0),
        )
    }
}
pub fn reap() -> io::Result<()> {
    records().sweep(bu_sys::process_gone)
}

fn request(level: &[u8]) -> io::Result<&'static str> {
    Ok(match level {
        b"0" => "shutdown halt",
        b"6" => "shutdown reboot",
        b"1" | b"s" | b"S" => "runlevel S",
        b"2" => "runlevel 2",
        b"3" => "runlevel 3",
        b"4" => "runlevel 4",
        b"5" => "runlevel 5",
        b"q" | b"Q" => "reload",
        _ => return Err(io::Error::other("expected a level from 0 to 6, S, or Q")),
    })
}

pub fn send(line: &str) -> io::Result<()> {
    #[cfg(target_os = "breenix")]
    let socket = libbreenix::services::SOCKET;
    #[cfg(not(target_os = "breenix"))]
    let socket = "/run/breenix/svc.sock"; // Same control protocol for host fixtures.
    let mut stream = UnixStream::connect(socket)?;
    writeln!(stream, "{line}")?;
    let mut reply = String::new();
    BufReader::new(stream.take(1024)).read_line(&mut reply)?;
    if !reply.ends_with('\n') {
        return Err(io::Error::other("incomplete reply from init"));
    }
    let reply = reply.trim_end();
    let expected = if line == "reload" {
        "ok reloaded ".to_owned()
    } else {
        format!(
            "ok {} accepted",
            line.split_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join(" ")
        )
    };
    if reply == expected || (line == "reload" && reply.starts_with(&expected)) {
        Ok(())
    } else {
        Err(io::Error::other(
            reply
                .strip_prefix("error ")
                .unwrap_or("init refused request")
                .to_owned(),
        ))
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    client("init", argv)
}

pub fn client(name: &str, mut argv: impl Iterator<Item = OsString>) -> ExitCode {
    let level = argv.nth(1).unwrap_or_default();
    if level == "--help" {
        return bu_sys::finish(name,writeln!(io::stdout(),"Usage: {name} LEVEL\n0 halts, 6 restarts, and 1 or S selects maintenance mode.\n2 through 5 select multi-user service levels. Q reloads the table."));
    }
    let result = if argv.next().is_some() {
        Err(io::Error::other("expected one level"))
    } else {
        request(level.as_encoded_bytes()).and_then(send)
    };
    bu_sys::finish(name, result)
}
