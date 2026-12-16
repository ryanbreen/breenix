//! psmisc fuser(1). Only process IDs go to stdout.
mod network;
use bu_holds::{
    escaped, files,
    net::{Names, Protocol, Sockets},
    uid, user, Id,
};
use bu_proc::Proc;
use bu_sys::signals::SIGKILL;
use network::{namespace, Query};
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
enum Target {
    File(Id),
    Network(Query),
}
fn operand(arg: &[u8], space: Option<Option<Protocol>>) -> (&[u8], Option<Protocol>) {
    if let Some(explicit) = space {
        return (arg, explicit);
    }
    // fuser(1) accepts a suffix only when it is unambiguous.
    let Some(i) = arg.iter().position(|&b| b == b'/') else {
        return (arg, None);
    };
    if let Ok(Some(proto)) = namespace(&arg[i + 1..]) {
        if i != 0
            && fs::symlink_metadata(OsStr::from_bytes(arg))
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            return (&arg[..i], Some(proto));
        }
    }
    (arg, None)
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
    let mut space = None;
    let mut words = args.iter().copied();
    while let Some(arg) = words.next() {
        let flags = match arg {
            b"--" => {
                operands.extend(words.map(|arg| operand(arg, space)));
                break;
            }
            b"--help" | b"-h" => {
                writeln!(out,"Usage: fuser [-vks] [-m | -n file|tcp|udp] NAME...\nFor TCP or UDP use PORT[,PEER[,PORT]] or PORT/tcp and PORT/udp.\n-v include user, access and command   -m match the filesystem\n-k send SIGKILL to matching processes   -s suppress output")?;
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
                space = Some(namespace(&s[12..])?);
                continue;
            }
            s if s.starts_with(b"-") => &s[1..],
            _ => {
                operands.push(operand(arg, space));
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
                    space = Some(namespace(name)?);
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
    let mut names = None;
    let mut protocols = vec![];
    for (name, proto) in operands {
        if let Some(proto) = proto {
            if opts.mount {
                return Err(io::Error::other(
                    "cannot combine mount and socket selection",
                ));
            }
            let Some(query) = Query::parse(
                proto,
                name,
                names.get_or_insert_with(|| Names::read(p)),
                err,
            )?
            else {
                continue;
            };
            let mut label = escaped(name);
            label.push(b'/');
            label.extend(proto.name().as_bytes());
            if !protocols.contains(&proto) {
                protocols.push(proto);
            }
            targets.push((label, Target::Network(query), vec![]));
            continue;
        }
        match fs::metadata(OsStr::from_bytes(name)) {
            Ok(m) if opts.mount && m.file_type().is_block_device() => {
                err.write_all(&escaped(name))?;
                writeln!(err, ": use a mount point instead of a block device")?;
                return Ok(1);
            }
            Ok(m) => targets.push((escaped(name), Target::File(Id::of(&m)), vec![])),
            Err(e) => {
                err.write_all(&escaped(name))?;
                writeln!(err, ": {e}")?
            }
        }
    }
    if targets.is_empty() {
        return Ok(1);
    }
    let mut sockets = Sockets::default();
    for proto in protocols {
        sockets.load_inet(p, proto)?;
    }
    let processes =
        p.select(|s| s.pid != std::process::id() && s.pid > 0 && i32::try_from(s.pid).is_ok())?;
    for s in &processes {
        let held = files(p, s.pid);
        for (_, target, hits) in &mut targets {
            let access = held
                .iter()
                .filter(|f| match target {
                    Target::Network(query) => sockets
                        .lookup(f)
                        .is_some_and(|socket| query.matches(socket)),
                    Target::File(target) => f.id.is_some_and(|id| {
                        if opts.mount {
                            id.device == target.device
                        } else {
                            id == *target
                        }
                    }),
                })
                .map(|f| f.access)
                .collect::<HashSet<_>>();
            if access.is_empty() {
                continue;
            }
            hits.push((s, access));
        }
    }
    let mut failed = false;
    let mut header = false;
    let mut signalled = HashSet::new();
    let mut found = false;
    for (name, target, hits) in targets {
        if hits.is_empty() {
            continue;
        }
        found = true;
        for (i, (s, access)) in hits.into_iter().enumerate() {
            if !opts.silent {
                if opts.verbose && !header {
                    writeln!(err, "                     USER        PID ACCESS COMMAND")?;
                    header = true
                }
                if i == 0 {
                    err.write_all(&name)?;
                    write!(err, ":")?
                }
                // bcapture --linux, psmisc 23.7: socket labels occupy 20 columns.
                if matches!(target, Target::Network(_)) && (i == 0 || opts.verbose) {
                    let pad = 20usize.saturating_sub(if i == 0 { name.len() + 1 } else { 0 });
                    write!(err, "{:pad$}", "")?;
                }
                if opts.verbose {
                    write!(err, " ")?;
                    let login = escaped(&user(p, uid(p, s.pid)));
                    err.write_all(&login)?;
                    let pad = 8usize.saturating_sub(login.len());
                    write!(err, "{:pad$}", "")?;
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
            if opts.kill && signalled.insert(s.pid) {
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
        if !opts.silent && !opts.verbose {
            writeln!(err)?
        }
    }
    Ok(u8::from(!found || failed))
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
