//! flock(1), flock(2). Keep the open description alive while waiting.
#![forbid(unsafe_code)]
use bu_run::*;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use bu_sys::process::{LOCK_EX as EX, LOCK_NB as NB, LOCK_SH as SH, LOCK_UN as UN};
use bu_sys::{launch, signal::*};
use std::{
    ffi::OsStr,
    fs::{File, OpenOptions},
    io::{self, Write},
    os::fd::AsRawFd,
    process::{Command, ExitCode},
    time::{Duration, Instant},
};
// Breenix flock(2).
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const SH: i32 = 1;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const EX: i32 = 2;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const NB: i32 = 4;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
const UN: i32 = 8;
fn timed(fd: i32, op: i32, d: Duration) -> io::Result<()> {
    let error = |_| io::Error::other("cannot configure lock timer");
    sigaction(SIGALRM, Some(&Sigaction::counted()), None).map_err(error)?;
    let timer = Itimerval {
        it_value: Timeval {
            tv_sec: d
                .as_secs()
                .try_into()
                .map_err(|_| io::Error::other("timeout too large"))?,
            tv_usec: d.subsec_micros().max(1).into(),
        },
        ..Default::default()
    };
    setitimer(ITIMER_REAL, &timer, None).map_err(error)?;
    let result = launch::lock_number(fd, op);
    setitimer(ITIMER_REAL, &Itimerval::default(), None).map_err(error)?;
    result
}
fn number<T: std::str::FromStr>(a: &OsStr) -> T {
    a.to_str()
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| usage("flock", "invalid number"))
}
fn open(path: &OsStr) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(path)
        .or_else(|_| File::open(path))
}
fn run(argv: impl Iterator<Item = std::ffi::OsString>) -> io::Result<i32> {
    let args: Vec<_> = argv.skip(1).collect();
    const HELP:&str="[-xesuonF] [-w SECONDS] [-E CODE] FILE COMMAND [ARG]...\nOr FILE -c SCRIPT, FD or --fd FD COMMAND. -x/-e exclusive, -s shared, -u unlock. -n returns immediately on conflict, -w limits waiting, -E chooses conflict status. -o closes the child descriptor, -F replaces the locker. --verbose reports acquisition.";
    let p = options(
        "flock",
        env!("CARGO_PKG_VERSION"),
        &args,
        [
            Spec::new("exclusive", Some('x'), Flag),
            Spec::short_only("exclusive", 'e'),
            Spec::new("shared", Some('s'), Flag),
            Spec::new("unlock", Some('u'), Flag),
            Spec::new("nonblocking", Some('n'), Flag),
            Spec::new("nb", None, Flag),
            Spec::new("timeout", Some('w'), Required),
            Spec::new("wait", None, Required),
            Spec::new("conflict-exit-code", Some('E'), Required),
            Spec::new("close", Some('o'), Flag),
            Spec::new("no-fork", Some('F'), Flag),
            Spec::new("verbose", None, Flag),
            Spec::new("fd", None, Required),
        ],
        HELP,
    );
    let (mut op, mut nb, mut code, mut wait) = (EX, false, 1u8, None);
    let (mut close, mut replace, mut verbose, mut explicit) = (false, false, false, None);
    for o in p.options {
        match o.name {
            "exclusive" => op = EX,
            "shared" => op = SH,
            "unlock" => op = UN,
            "nonblocking" | "nb" => nb = true,
            "timeout" | "wait" => {
                wait = Some(
                    seconds(o.value.unwrap()).unwrap_or_else(|| usage("flock", "invalid timeout")),
                )
            }
            "conflict-exit-code" => code = number(o.value.unwrap()),
            "close" => close = true,
            "no-fork" => replace = true,
            "verbose" => verbose = true,
            _ => explicit = Some(number::<i32>(o.value.unwrap())),
        }
    }
    if close && replace {
        usage("flock", "--close and --no-fork are incompatible")
    }
    let file;
    let (fd, words) = if let Some(n) = explicit {
        (n, &p.operands[..])
    } else {
        let Some((path, tail)) = p.operands.split_first() else {
            usage("flock", "missing file or descriptor")
        };
        if tail.is_empty() {
            (number(path), tail)
        } else {
            file = open(path).unwrap_or_else(|e| {
                let mut message = std::ffi::OsString::from("cannot open lock file ");
                message.push(path);
                message.push(": ");
                message.push(file_error(&e));
                fail("flock", message, 66)
            });
            (file.as_raw_fd(), tail)
        }
    };
    let start = Instant::now();
    let result = match wait {
        Some(d) if !nb && !d.is_zero() => timed(fd, op, d),
        _ => launch::lock_number(fd, if nb || wait.is_some() { op | NB } else { op }),
    };
    if let Err(e) = result {
        if e.kind() == io::ErrorKind::WouldBlock
            || (wait.is_some() && e.kind() == io::ErrorKind::Interrupted)
        {
            return Ok(code.into());
        }
        if e.raw_os_error() == Some(bu_sys::errno::EBADF) {
            // EBADF
            fail("flock", file_error(&e), 65)
        }
        return Err(e);
    }
    if verbose {
        if let Err(e) = writeln!(
            io::stdout().lock(),
            "flock: getting lock took {:.6} seconds",
            start.elapsed().as_secs_f64()
        ) {
            let _ = writeln!(
                io::stderr().lock(),
                "flock: write error: {}",
                file_error(&e)
            );
            // A timing report must not prevent execution or mask the command status.
            if words.is_empty() {
                return Ok(1);
            }
        }
    }
    if words.is_empty() {
        return Ok(0);
    }
    let mut cmd = if matches!(words[0].as_encoded_bytes(), b"-c" | b"--command") {
        if words.len() != 2 {
            usage("flock", "-c requires one command")
        }
        let mut c = Command::new(std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into()));
        c.arg("-c").arg(words[1]);
        c
    } else {
        let mut child = command("flock", words);
        // A symlink install resolves /proc/self/exe to bu, losing the applet name.
        if child.get_program() == "/proc/self/exe" {
            use std::os::unix::process::CommandExt;
            child.arg0("flock");
        }
        child
    };
    launch::inherit(fd, close)?;
    if replace {
        exec("flock", cmd)
    }
    Ok(status(
        bu_sys::preserve_sigpipe(&mut cmd)
            .status()
            .unwrap_or_else(|e| launch_error("flock", &cmd, e)),
    ))
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    ExitCode::from(run(argv).unwrap_or_else(|e| fail("flock", file_error(&e), 71)) as u8)
}
