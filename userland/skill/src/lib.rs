//! procps skill(1) and snice(1). Resolve every selector before acting.
#![forbid(unsafe_code)]
use bu_proc::Proc;
use bu_sys::{
    process::{setpriority, Scope},
    signal::*,
};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

#[derive(Default)]
struct Selection {
    pids: Vec<u32>,
    users: Vec<u32>,
    ttys: Vec<Vec<u8>>,
    commands: Vec<Vec<u8>>,
}
impl Selection {
    fn matches(&self, pid: u32, comm: &[u8], uid: Option<u32>, tty: &str) -> bool {
        (self.pids.is_empty() || self.pids.contains(&pid))
            && (self.users.is_empty() || uid.is_some_and(|id| self.users.contains(&id)))
            && (self.ttys.is_empty() || self.ttys.iter().any(|s| s == tty.as_bytes()))
            && (self.commands.is_empty() || self.commands.iter().any(|s| s == comm))
    }
}
fn signal(s: &[u8]) -> Option<i32> {
    let s = s.to_ascii_uppercase();
    let name = s.strip_prefix(b"SIG").unwrap_or(&s);
    if let Ok(n) = std::str::from_utf8(name).ok()?.parse::<i32>() {
        return (n == 0 || Signal::from_number(n).is_some()).then_some(n);
    }
    (1..=LAST_NAMED).find(|&n| signame(n).trim_start_matches("SIG").as_bytes() == name)
}
const HELP: &str = "[-i] [-n] [-v] [-t TTY] [-u USER] [-p PID] [-c COMMAND]...\nMatch all supplied kinds of selector. Use -n to list PIDs, -i to confirm, and -v for details.";

fn run(nice: bool, version: &str, argv: impl Iterator<Item = OsString>) -> io::Result<()> {
    let cmd = if nice { "snice" } else { "skill" };
    let mut value = if nice { 4 } else { SIGTERM };
    let mut selected = Selection::default();
    let mut dry = false;
    let mut verbose = false;
    let mut interactive = false;
    let mut args = argv.skip(1);
    let p = Proc::new("/");
    let bad = || io::Error::other("invalid selection or option");
    let mut options = true;
    let mut out = io::stdout().lock();
    while let Some(arg) = args.next() {
        let raw = arg.as_encoded_bytes();
        let mut key = b' ';
        let mut operand = raw;
        if options && raw == b"--" {
            options = false;
            continue;
        }
        if options && nice && matches!(raw.first(), Some(b'+' | b'-')) {
            if let Some(n) = arg.to_str().and_then(|s| s.parse::<i32>().ok()) {
                if !(-20..=20).contains(&n) {
                    return Err(bad());
                }
                value = n;
                continue;
            }
        }
        let next;
        if options && raw.starts_with(b"-") {
            if !nice {
                if let Some(n) = signal(&raw[1..]) {
                    value = n;
                    continue;
                }
            }
            let mut parts = raw.splitn(2, |&b| b == b'=');
            let flag = parts.next().unwrap();
            let attached = parts.next();
            key = match flag {
                b"-h" | b"--help" => {
                    let action = if nice { "[+N|-N]" } else { "[-SIGNAL]" };
                    return writeln!(out, "Usage: {cmd} {action} {HELP}");
                }
                b"-V" | b"--version" => {
                    return writeln!(out, "{}", bu_diag::version_line(cmd, version))
                }
                b"-n" | b"--no-action" if attached.is_none() => {
                    dry = true;
                    continue;
                }
                b"-i" | b"--interactive" if attached.is_none() => {
                    interactive = true;
                    continue;
                }
                b"-v" | b"--verbose" if attached.is_none() => {
                    verbose = true;
                    continue;
                }
                b"-t" | b"--tty" => b't',
                b"-u" | b"--user" => b'u',
                b"-p" | b"--pid" => b'p',
                b"-c" | b"--command" => b'c',
                [b'-', k @ (b't' | b'u' | b'p' | b'c'), _, ..] => *k,
                _ => return Err(bad()),
            };
            operand = if !flag.starts_with(b"--") && raw.len() > 2 {
                &raw[2..]
            } else if let Some(v) = attached {
                v
            } else {
                next = args.next().ok_or_else(bad)?;
                next.as_encoded_bytes()
            };
        }
        if operand.is_empty() {
            return Err(bad());
        }
        if key == b' ' {
            key = if operand.iter().all(u8::is_ascii_digit) {
                b'p'
            } else if operand.starts_with(b"pts/")
                || operand.starts_with(b"/dev/")
                || operand.starts_with(b"tty") && operand.get(3).is_some_and(u8::is_ascii_digit)
            {
                b't'
            } else if p.user_id(operand).ok().flatten().is_some() {
                b'u'
            } else {
                b'c'
            };
        }
        match key {
            b'p' => selected.pids.push(
                std::str::from_utf8(operand)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .filter(|&n| n > 0 && n <= i32::MAX as u32)
                    .ok_or_else(|| {
                        let value = bu_diag::option_value(
                            std::os::unix::ffi::OsStrExt::from_bytes(operand),
                        );
                        io::Error::other(format!("failed to parse argument: '{value}'"))
                    })?,
            ),
            b'u' => selected.users.push(p.user_id(operand)?.ok_or_else(bad)?),
            b't' => selected
                .ttys
                .push(operand.strip_prefix(b"/dev/").unwrap_or(operand).to_vec()),
            _ => selected.commands.push(operand.to_vec()),
        }
    }
    if selected.pids.is_empty()
        && selected.users.is_empty()
        && selected.commands.is_empty()
        && selected.ttys.is_empty()
    {
        return Err(bad());
    }
    let mut failed = false;
    for s in p.select(|s| {
        s.pid != std::process::id()
            && s.pid > 0
            && s.pid <= i32::MAX as u32
            && (selected.pids.is_empty() || selected.pids.contains(&s.pid))
    })? {
        let tty = bu_proc::terminal(s.tty);
        let uid = bu_holds::uid(&p, s.pid);
        if !selected.matches(s.pid, &s.comm, uid, &tty) {
            continue;
        }
        if interactive || verbose {
            write!(out, "{tty} ")?;
            out.write_all(&bu_holds::user(&p, uid))?;
            write!(out, " {} ", s.pid)?;
            out.write_all(&s.comm)?;
            if interactive {
                write!(out, " ? ")?;
                out.flush()?;
                let mut answer = Vec::new();
                std::io::BufRead::read_until(&mut io::stdin().lock(), b'\n', &mut answer)?;
                if !matches!(answer.first(), Some(b'y' | b'Y')) {
                    continue;
                }
            } else {
                writeln!(out)?
            }
        }
        if dry {
            if !verbose {
                writeln!(out, "{}", s.pid)?
            }
            continue;
        }
        // A prompt may have outlived the selected process.
        if !p
            .stat(s.pid)
            .is_ok_and(|now| now.field(22) == s.field(22) && now.comm == s.comm)
        {
            continue;
        }
        let result = if nice {
            setpriority(Scope::Process, s.pid, value)
        } else {
            kill(s.pid as i32, value)
        };
        if let Err(e) = result {
            failed = true;
            eprintln!("{cmd}: {}: {e}", s.pid)
        }
    }
    if failed {
        Err(io::Error::other("action failed"))
    } else {
        Ok(())
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    entry(false, env!("CARGO_PKG_VERSION"), argv)
}
pub fn entry(nice: bool, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(nice, version, argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}: {e}", if nice { "snice" } else { "skill" });
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests;
