//! Process selectors from pgrep(1) and killall(1). All patterns and output
//! stay in the byte domain, including arguments read from proc_pid_cmdline(5).
#![forbid(unsafe_code)]
mod killall;
mod select;
#[cfg(test)]
mod tests;
mod wait;

use bu_opt::{
    Arg::{Flag, Required},
    Parsed, Spec,
};
use bu_proc::{Proc, Stat};
use bu_regex::{Options, Regex};
use bu_sys::{process::kill, signal::*};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
    time::Duration,
};

fn syntax(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn number(raw: &[u8]) -> Option<u32> {
    std::str::from_utf8(raw).ok()?.parse().ok()
}

fn account(proc: &Proc, raw: &[u8], group: bool) -> io::Result<u32> {
    if let Some(n) = number(raw) {
        return Ok(n);
    }
    let id = if group {
        proc.group_id(raw)?
    } else {
        proc.user_id(raw)?
    };
    id.ok_or_else(|| syntax("unknown account"))
}

fn owner(proc: &Proc, pid: u32, key: &[u8], column: usize) -> Option<u32> {
    let status = proc.status(pid).ok()?;
    number(
        status
            .get(key)?
            .split(u8::is_ascii_whitespace)
            .filter(|s| !s.is_empty())
            .nth(column)?,
    )
}

fn signal(raw: &[u8]) -> Option<i32> {
    // signal(7): signal zero probes existence, real-time signals end at 64.
    if let Some(n) = number(raw) {
        return (n <= 64).then_some(n as i32);
    }
    let upper = raw.to_ascii_uppercase();
    let key = upper.strip_prefix(b"SIG").unwrap_or(&upper);
    match key {
        b"POLL" => Some(SIGIO),
        b"CLD" => Some(SIGCHLD),
        b"IOT" => Some(SIGABRT),
        _ => {
            (SIGHUP..=LAST_NAMED).find(|&n| signame(n).as_bytes().strip_prefix(b"SIG") == Some(key))
        }
    }
}

// proc_pid_stat(5), field 22, in clock ticks since boot.
fn start(row: &Stat) -> i128 {
    row.field(22).unwrap_or_default()
}

// Selection, and especially an interactive prompt, can outlive a PID.
fn still_selected(proc: &Proc, row: &Stat) -> bool {
    proc.stat(row.pid)
        .is_ok_and(|s| s.pid == row.pid && s.comm == row.comm && start(&s) == start(row))
}

fn wait_tick() {
    std::thread::park_timeout(Duration::from_secs(1)) // killall(1), --wait
}

fn wait_for(proc: &Proc, targets: Vec<(i32, i128)>, pidwait: bool) -> io::Result<()> {
    wait::wait(
        targets,
        |pid| {
            match kill(pid, 0) {
                Err(e) if e.raw_os_error() == Some(bu_sys::errno::ESRCH) => return Ok(None),
                Err(e) if e.kind() != io::ErrorKind::PermissionDenied => return Err(e),
                _ => (),
            }
            match proc.stat(pid as u32) {
                Ok(row) if pidwait && row.state == b'Z' => Ok(None),
                Ok(row) => Ok(Some(start(&row))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        },
        wait_tick,
    ) // killall(1), --wait
}

fn regex(pattern: &[u8], icase: bool) -> io::Result<Regex> {
    Regex::new_bytes(
        pattern,
        Options {
            icase,
            ..Options::default()
        },
    )
    .map_err(|_| syntax("invalid regular expression"))
}

fn matches(re: &Regex, subject: &[u8], exact: bool) -> io::Result<bool> {
    let span = re
        .find_bytes(subject)
        .map_err(|_| io::Error::other("regular expression failed"))?;
    Ok(span.is_some_and(|range| !exact || range == (0..subject.len())))
}

const COMMON: [Spec; 2] = [
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", Some('V'), Flag),
];

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("pgrep", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics(name);
    let all = name == "killall";
    let mut args: Vec<OsString> = argv.skip(1).collect();
    let prescanned = if name == "pkill" {
        take_signal_word(&mut args)
    } else {
        None
    };
    let (parsed, mut sig) = match parse_args(name, &args) {
        Ok((parsed, sig)) => (parsed, prescanned.unwrap_or(sig)),
        Err(e) => {
            let _ = io::stderr().write_all(&[name.as_bytes(), b": ", e.as_bytes(), b"\n"].concat());
            return ExitCode::from(if all { 1 } else { 2 });
        }
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => {
                return if all {
                    diag.report_help(&format!("{}\n", killall::HELP), 0)
                } else {
                    diag.report_help(
                        &format!("Usage: {name} [OPTIONS] [ERE]\n{}\n", select::HELP),
                        0,
                    )
                };
            }
            "version" => {
                return diag.report_version(version, 0);
            }
            "signal" => {
                let Some(n) = signal(opt.value.unwrap().as_bytes()) else {
                    eprintln!("{name}: invalid signal");
                    return ExitCode::from(if all { 1 } else { 2 });
                };
                sig = n;
            }
            _ => (),
        }
    }
    let proc = Proc::new("/");
    let result = if all {
        killall::run(&proc, parsed, sig)
    } else {
        select::run(&proc, name, parsed, sig)
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) if e.get_ref().is_some_and(|e| e.is::<select::Unlocked>()) => {
            eprintln!("{name}: pidfile not valid\nTry `{name} --help' for more information.");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("{name}: {e}");
            ExitCode::from(if all {
                1
            } else if e.kind() == io::ErrorKind::InvalidInput {
                2
            } else {
                3
            })
        }
    }
}

#[cfg(test)]
fn fixture(case: &str, comm: &str) -> (Proc, Stat) {
    let root = std::env::current_dir()
        .unwrap()
        .join(format!("../target/{case}-{}", std::process::id()));
    let proc = Proc::new(root);
    fs::create_dir_all(proc.process(42)).unwrap();
    fs::write(
        proc.process(42).join("stat"),
        format!("42 ({comm}) S 7 {}123", "0 ".repeat(17)),
    )
    .unwrap();
    let row = proc.stat(42).unwrap();
    (proc, row)
}

#[test]
fn reparented_worker_retains_identity() {
    let (proc, mut row) = fixture("worker", "daemon");
    row.ppid = 6;
    assert!(still_selected(&proc, &row));
    fs::write(
        proc.process(42).join("stat"),
        format!("42 (daemon) S 6 {}124", "0 ".repeat(17)),
    )
    .unwrap();
    assert!(!still_selected(&proc, &row));
    fs::remove_dir_all(proc.procfs().parent().unwrap()).unwrap();
}

fn parse_args<'a>(name: &str, args: &'a [OsString]) -> Result<(Parsed<'a>, i32), OsString> {
    let all = name == "killall";
    let mut table = if all {
        killall::options()
    } else {
        select::options(name == "pgrep")
    };
    table.extend(COMMON);
    if name != "pkill" && !all {
        table.push(Spec::short_only("inverse", 'v'));
    }
    // For killall only getopt knows which words are option values or follow
    // "--". pkill takes its signal word before parsing (take_signal_word).
    let shorthand = std::cell::Cell::new(None);
    let mut parsed = bu_opt::parse_native(
        &table,
        args,
        std::env::var_os("POSIXLY_CORRECT").is_some(),
        |word| {
            if all && shorthand.get().is_none() {
                shorthand.set(word.strip_prefix(b"-").and_then(signal));
                return shorthand.get().is_some();
            }
            false
        },
    )?;
    if let Some(sig) = shorthand.get() {
        let index = parsed
            .operands
            .iter()
            .position(|arg| arg.as_bytes().strip_prefix(b"-").and_then(signal) == Some(sig))
            .unwrap();
        parsed.operands.remove(index);
    }
    Ok((parsed, shorthand.get().unwrap_or(SIGTERM)))
}

// pkill in the pinned image (procps 4.0.4, bcapture --linux probes) takes
// the first word of the form -SIGNAL from anywhere in its arguments, an
// option's value or a word after "--" included. A later one reaches option
// parsing, and a word naming no signal stays where it is.
fn take_signal_word(args: &mut Vec<OsString>) -> Option<i32> {
    let word = |w: &OsString| w.as_bytes().strip_prefix(b"-").and_then(signal);
    let i = args.iter().position(|w| word(w).is_some())?;
    word(&args.remove(i))
}

#[test]
fn pkill_takes_the_first_signal_word_anywhere() {
    for (words, expected, rest) in [
        (&["-q", "-42", "alpha"][..], Some(42), &["-q", "alpha"][..]),
        (&["-u", "-9", "alpha"], Some(9), &["-u", "alpha"]),
        (&["-F", "-9", "alpha"], Some(9), &["-F", "alpha"]),
        (&["--", "-9", "alpha"], Some(9), &["--", "alpha"]),
        (&["alpha", "-HUP"], Some(SIGHUP), &["alpha"]),
        (&["-9", "-15", "alpha"], Some(9), &["-15", "alpha"]),
        (&["-x", "-FOO", "alpha"], None, &["-x", "-FOO", "alpha"]),
    ] {
        let mut args = words.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(take_signal_word(&mut args), expected, "{words:?}");
        assert_eq!(args, rest, "{words:?}");
    }
}

#[test]
fn signal_position_respects_values_and_terminator() {
    for (name, words, expected) in [
        ("killall", ["-e", "-WINCH", "alpha"], SIGWINCH),
        ("killall", ["-q", "alpha", "-0"], 0),
        ("killall", ["-u", "-9", "alpha"], SIGTERM),
        ("killall", ["-v", "--", "-9"], SIGTERM),
    ] {
        let args = Vec::from(words.map(OsString::from));
        let (parsed, sig) = parse_args(name, &args).unwrap();
        assert_eq!(sig, expected);
        assert_eq!(
            parsed.operands,
            [if words[1] == "--" { "-9" } else { "alpha" }]
        );
    }
}

fn printable(bytes: &[u8], command_line: bool) -> Vec<u8> {
    let mut text = Vec::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for ch in chunk.valid().chars() {
            let c = match ch {
                '\n' if command_line => ' ',
                c if c.is_control() => '?',
                c => c,
            };
            text.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        }
        text.extend_from_slice(chunk.invalid());
    }
    text
}
