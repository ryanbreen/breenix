//! prtstat(1), with one-based field numbers from proc_pid_stat(5).
#![forbid(unsafe_code)]
use bu_proc::{Proc, Stat};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

const FIELDS: &str = "pid comm state ppid pgrp session tty_nr tpgid flags minflt cminflt majflt cmajflt utime stime cutime cstime priority nice num_threads itrealvalue starttime vsize rss rsslim startcode endcode startstack kstkesp kstkeip signal blocked sigignore sigcatch wchan nswap cnswap exit_signal processor rt_priority policy delayaccr_blkio_ticks guest_time cguest_time";

fn report(w: &mut impl Write, s: &Stat, raw: bool) -> io::Result<()> {
    let f = |i| s.field(i).unwrap_or_default();
    if raw {
        for (i, k) in FIELDS.split_whitespace().enumerate() {
            let n = i + 1;
            if (31..=34).contains(&n) {
                continue;
            }
            let v = match n {
                2 => s.comm.clone(),
                3 => vec![s.state],
                9 => format!("{:x}", f(n)).into_bytes(),
                _ => f(n).to_string().into_bytes(),
            };
            if n % 2 == 1 {
                write!(w, "{k:>12}: ")?;
                w.write_all(&v)?;
                write!(
                    w,
                    "{:width$}\t",
                    "",
                    width = 15usize.saturating_sub(v.len())
                )?;
            } else {
                write!(w, "{k:>22}: ")?;
                w.write_all(&v)?;
                writeln!(w)?;
            }
        }
        return Ok(());
    }
    let state = match s.state {
        b'R' => "running",
        b'S' => "sleeping",
        b'D' => "disk sleep",
        b'Z' => "zombie",
        b'T' => "stopped",
        b't' => "tracing stop",
        b'I' => "idle",
        b'X' => "dead",
        _ => "unknown",
    };
    let policy = match f(41) {
        0 => "normal",
        1 => "FIFO",
        2 => "round robin",
        3 => "batch",
        5 => "idle",
        6 => "deadline",
        _ => "unknown",
    };
    write!(w, "Process: ")?;
    w.write_all(&s.comm)?;
    writeln!(
        w,
        "{:width$}\t\tState: {} ({state})",
        "",
        s.state as char,
        width = 14usize.saturating_sub(s.comm.len())
    )?;
    writeln!(
        w,
        "  CPU#:  {:<3}\t\tTTY: {}:{}\tThreads: {}",
        f(39),
        (s.tty >> 8) & 0xfff,
        (s.tty & 255) | ((s.tty >> 12) & 0xfff00),
        f(20)
    )?;
    writeln!(w,"Process, Group and Session IDs\n  Process ID: {}\t\t  Parent ID: {}\n    Group ID: {}\t\t Session ID: {}\n  T Group ID: {}",s.pid,s.ppid,f(5),f(6),f(8))?;
    writeln!(w,"\nPage Faults\n  This Process    (minor major): {:8}  {:8}\n  Child Processes (minor major): {:8}  {:8}",f(10),f(12),f(11),f(13))?;
    let seconds = |i| f(i) as f64 / 100.;
    writeln!(w,"CPU Times\n  This Process    (user system guest blkio): {:6.2} {:6.2} {:6.2} {:6.2}\n  Child processes (user system guest):       {:6.2} {:6.2} {:6.2}",seconds(14),seconds(15),seconds(43),seconds(42),seconds(16),seconds(17),seconds(44))?;
    writeln!(
        w,
        "Memory\n  Vsize: {:10} kB\n  RSS:   {:10} kB\t\t RSS Limit: {} MB",
        f(23) / 1000,
        f(24).saturating_mul(4096) / 1000,
        f(25) / 1_000_000
    )?;
    writeln!(w,"  Code Start:  {:#x}\t\t Code Stop:  {:#x}\n  Stack Start: {:#x}\n  Stack Pointer (ESP): {:10}\t Inst Pointer (EIP): {:10}",f(26),f(27),f(28),f(29),f(30))?;
    writeln!(
        w,
        "Scheduling\n  Policy: {policy}\n  Nice:   {} \t\t RT Priority: {}{}",
        f(19),
        f(40),
        if f(40) == 0 { " (non RT)" } else { "" }
    )
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut raw = false;
    let mut ids = vec![];
    for a in argv.skip(1) {
        match a.as_encoded_bytes() {
            b"--version" | b"-V" => {
                println!(
                    "{}",
                    bu_diag::version_line("prtstat", env!("CARGO_PKG_VERSION"))
                );
                return ExitCode::SUCCESS;
            }
            b"--help" | b"-h" => {
                println!("Usage: prtstat [-r|--raw] PID...\nShow process statistics, or print individual fields with -r.");
                return ExitCode::SUCCESS;
            }
            b"-r" | b"--raw" => raw = true,
            _ => match a.to_str().and_then(|v| v.parse::<u32>().ok()) {
                Some(id) => ids.push(id),
                None => {
                    eprintln!("prtstat: expected a process ID");
                    return ExitCode::FAILURE;
                }
            },
        }
    }
    if ids.is_empty() {
        eprintln!("You must provide at least one PID.\nUsage: prtstat [-r] PID...");
        return ExitCode::FAILURE;
    }
    // Only a test build (feature `fixture-root`) reads a recorded tree.
    #[cfg(feature = "fixture-root")]
    let p = Proc::new(std::env::var_os("BREENIX_SYSROOT").unwrap_or_else(|| "/".into()));
    #[cfg(not(feature = "fixture-root"))]
    let p = Proc::new("/");
    for id in ids {
        match p.stat(id) {
            Ok(s) => {
                if report(&mut io::stdout().lock(), &s, raw).is_err() {
                    return ExitCode::FAILURE;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                eprintln!("Process with pid {id} does not exist.")
            }
            Err(e) => {
                eprintln!("prtstat: {id}: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}
