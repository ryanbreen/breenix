//! psmisc fuser(1). Only process IDs go to stdout.
use bu_holds::{escaped, files, uid, user, Id};
use bu_proc::Proc;
use bu_sys::signals::SIGKILL;
use std::{
    collections::HashSet,
    ffi::OsStr,
    fs,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::FileTypeExt},
};

#[derive(Default)]
struct Options {
    verbose: bool,
    kill: bool,
    mount: bool,
    silent: bool,
}
fn run(
    p: &Proc,
    args: &[&[u8]],
    out: &mut dyn Write,
    err: &mut dyn Write,
    mut signal: impl FnMut(i32, i32) -> io::Result<()>,
) -> io::Result<u8> {
    let mut opts = Options::default();
    let mut operands = vec![];
    let mut words = args.iter().copied();
    while let Some(arg) = words.next() {
        let flags = match arg {
            b"--" => {
                operands.extend(words);
                break;
            }
            b"--help" | b"-h" => {
                writeln!(out,"Usage: fuser [-vkms] [-n file] NAME...\n-v include user, access and command   -m match the filesystem\n-k send SIGKILL to matching processes   -s suppress output")?;
                return Ok(0);
            }
            b"--version" | b"-V" => {
                writeln!(out, "fuser {}", env!("CARGO_PKG_VERSION"))?;
                return Ok(0);
            }
            b"--verbose" => b"v",
            b"--kill" => b"k",
            b"--mount" => b"m",
            b"--silent" => b"s",
            b"--namespace" => b"n",
            s if s.starts_with(b"--namespace=") => {
                namespace(&s[12..], err)?;
                if &s[12..] != b"file" {
                    return Ok(1);
                }
                continue;
            }
            s if s.starts_with(b"-") => &s[1..],
            _ => {
                operands.push(arg);
                continue;
            }
        };
        for (i, b) in flags.iter().enumerate() {
            match b {
                b'v' => opts.verbose = true,
                b'k' => opts.kill = true,
                b'm' | b'c' => opts.mount = true,
                b's' => opts.silent = true,
                b'n' => {
                    let name = if i + 1 < flags.len() {
                        &flags[i + 1..]
                    } else {
                        words
                            .next()
                            .ok_or_else(|| io::Error::other("expected namespace"))?
                    };
                    namespace(name, err)?;
                    if name != b"file" {
                        return Ok(1);
                    }
                    break;
                }
                _ => return Err(io::Error::other("unknown option")),
            }
        }
    }
    if operands.is_empty() {
        return Err(io::Error::other("expected a file name"));
    }
    let mut targets = vec![];
    for name in operands {
        match fs::metadata(OsStr::from_bytes(name)) {
            Ok(m) if opts.mount && m.file_type().is_block_device() => {
                err.write_all(&escaped(name))?;
                writeln!(err, ": use a mount point instead of a block device")?;
                return Ok(1);
            }
            Ok(m) => targets.push((name, Id::of(&m), false)),
            Err(e) => {
                err.write_all(&escaped(name))?;
                writeln!(err, ": {e}")?
            }
        }
    }
    let mut failed = false;
    let mut header = false;
    for s in
        p.select(|s| s.pid != std::process::id() && s.pid > 0 && i32::try_from(s.pid).is_ok())?
    {
        let held = files(p, s.pid);
        let mut selected = false;
        for (name, target, found) in &mut targets {
            let access = held
                .iter()
                .filter(|f| {
                    f.id.is_some_and(|id| {
                        if opts.mount {
                            id.device == target.device
                        } else {
                            id == *target
                        }
                    })
                })
                .map(|f| f.access)
                .collect::<HashSet<_>>();
            if access.is_empty() {
                continue;
            }
            selected = true;
            if !opts.silent {
                if opts.verbose && !header {
                    writeln!(err, "                     USER        PID ACCESS COMMAND")?;
                    header = true
                }
                if !*found {
                    err.write_all(&escaped(name))?;
                    write!(err, ":")?
                }
                if opts.verbose {
                    write!(err, " ")?;
                    err.write_all(&escaped(&user(p, uid(p, s.pid))))?;
                    write!(err, " ")?;
                }
                write!(out, "{:6}", s.pid)?;
                out.flush()?;
                if opts.verbose {
                    write!(err, " ")?
                }
                for &ch in b"fFrcem" {
                    if ch == b'F' && opts.verbose {
                        continue;
                    }
                    if ch == b'f' && access.contains(&b'F') && opts.verbose {
                        err.write_all(b"F")?
                    } else if access.contains(&ch) {
                        if opts.verbose || !matches!(ch, b'f' | b'F') {
                            err.write_all(&[ch])?
                        }
                    } else if opts.verbose {
                        err.write_all(b".")?
                    }
                }
                if opts.verbose {
                    write!(err, " ")?;
                    err.write_all(&escaped(&s.comm))?;
                    writeln!(err)?
                }
            }
            *found = true;
        }
        if selected && opts.kill {
            // Recheck proc_pid_stat(5) field 22 immediately before kill(2).
            let same = s.field(22).is_some()
                && p.stat(s.pid)
                    .is_ok_and(|now| now.pid == s.pid && now.field(22) == s.field(22));
            if !same {
                writeln!(err, "fuser: process {} changed during lookup", s.pid)?;
                failed = true
            } else if let Err(e) = signal(s.pid as i32, SIGKILL) {
                writeln!(err, "fuser: {}: {e}", s.pid)?;
                failed = true
            }
        }
    }
    let found = targets.iter().any(|t| t.2);
    if found && !opts.silent && !opts.verbose {
        writeln!(err)?
    }
    Ok(u8::from(!found || failed))
}
fn namespace(name: &[u8], err: &mut dyn Write) -> io::Result<()> {
    match name {
        b"file" => Ok(()),
        b"tcp" | b"udp" => {
            write!(err, "fuser: missing /proc/net/")?;
            err.write_all(name)?;
            writeln!(err, " socket table with inode numbers")
        }
        _ => Err(io::Error::other("unknown namespace")),
    }
}
fn main() -> std::process::ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("fuser: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let args = args
        .iter()
        .map(|a| a.as_encoded_bytes())
        .collect::<Vec<_>>();
    let mut err = io::stderr().lock();
    match run(
        &Proc::new("/"),
        &args,
        &mut io::stdout().lock(),
        &mut err,
        bu_sys::process::kill,
    ) {
        Ok(s) => s.into(),
        Err(e) => {
            let _ = writeln!(err, "fuser: {e}");
            1.into()
        }
    }
}
#[cfg(test)]
mod tests;
