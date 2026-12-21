//! procps-ng pidof(1).
#![forbid(unsafe_code)]
use bu_proc::Proc;
use std::{
    collections::BTreeSet,
    io::{self, Write},
    os::unix::fs::MetadataExt,
    process::ExitCode,
};
mod names;
use names::{matches_name, script};
fn run(argv: impl Iterator<Item = std::ffi::OsString>) -> io::Result<bool> {
    let proc = Proc::new("/");
    let me = std::process::id();
    let mut omit = BTreeSet::from([me]);
    let mut single = false;
    let mut quiet = false;
    let mut scripts = false;
    let mut threads = false;
    let mut hidden = false;
    let mut check_root = false;
    let mut sep = b" ".as_slice();
    let args: Vec<_> = argv.skip(1).collect();
    let mut words = args.iter().map(|v| v.as_encoded_bytes());
    let mut names = Vec::new();
    while let Some(a) = words.next() {
        match a {
            b"--" => {
                names.extend(words);
                break;
            }
            b"--help" | b"-h" => {
                bu_diag::stdout(|out| {
                    writeln!(out, "Usage: pidof [-scqtwx] [-o PID,...] [-S SEP] NAME...\n-s one result per name  -c same root  -q status only  -t threads\n-w include empty command lines  -x include interpreted scripts\n-o omit IDs or %PPID  -S or -d choose a separator (empty for NUL)")
                })?;
                return Ok(true);
            }
            b"--version" | b"-V" => {
                bu_diag::stdout(|out| {
                    writeln!(
                        out,
                        "{}",
                        bu_diag::version_line("pidof", env!("CARGO_PKG_VERSION"))
                    )
                })?;
                return Ok(true);
            }
            _ if !a.starts_with(b"-") || a == b"-" => {
                names.push(a);
                continue;
            }
            _ => (),
        }
        for (i, &flag) in a.iter().enumerate().skip(1) {
            match flag {
                b's' => single = true,
                b'q' => quiet = true,
                b'x' => scripts = true,
                b't' => threads = true,
                b'w' => hidden = true,
                b'c' => check_root = true,
                b'o' | b'S' | b'd' => {
                    let v = if a.len() > i + 1 {
                        &a[i + 1..]
                    } else {
                        words
                            .next()
                            .ok_or_else(|| io::Error::other("missing option value"))?
                    };
                    if flag == b'o' {
                        for id in v.split(|&b| b == b',') {
                            if id == b"%PPID" {
                                omit.insert(proc.stat(me)?.ppid);
                            } else if let Some(pid) = omit_id(id) {
                                omit.insert(pid);
                            }
                        }
                    } else {
                        sep = if v.is_empty() { b"\0" } else { v }
                    };
                    break;
                }
                _ => return Err(io::Error::other("unknown option")),
            }
        }
    }
    if names.is_empty() {
        return Ok(false);
    }
    let own = if check_root && bu_sys::user_ids().1 == 0 {
        Some(process_root(&proc, me)?)
    } else {
        None
    };
    let mut groups = vec![Vec::new(); names.len()];
    for stat in proc
        .select(|s| s.state != b'Z' && !omit.contains(&s.pid))?
        .into_iter()
        .rev()
    {
        if own.is_some() && process_root(&proc, stat.pid).ok() != own {
            continue;
        }
        let argv = proc.cmdline(stat.pid).unwrap_or_default();
        // An empty argv[0] still belongs to a userspace process. Only
        // a missing command line needs -w.
        if argv.is_empty() && !hidden {
            continue;
        }
        let program = argv.first().map(Vec::as_slice).unwrap_or_default();
        let use_comm = program.is_empty() || program.contains(&b' ');
        let exe = proc.read_link(format!("{}/exe", stat.pid)).ok();
        let script_name = if scripts {
            script(&argv, &stat.comm)
        } else {
            None
        };
        if let Some(i) = names.iter().position(|name| {
            (!program.is_empty() && matches_name(name, program))
                || (use_comm && *name == stat.comm.as_slice())
                || exe
                    .as_ref()
                    .is_some_and(|p| matches_name(name, p.as_os_str().as_encoded_bytes()))
                || script_name.is_some_and(|p| matches_name(name, p))
        }) {
            if threads {
                groups[i].extend(
                    proc.tasks(stat.pid)?
                        .into_iter()
                        .rev()
                        .filter(|t| !omit.contains(t)),
                )
            } else {
                groups[i].push(stat.pid)
            }
        }
    }
    let mut out = io::stdout().lock();
    let mut found = false;
    for group in groups {
        for pid in group {
            if quiet {
                return Ok(true);
            }
            if found {
                out.write_all(sep)?
            }
            write!(out, "{pid}")?;
            found = true;
            if single {
                break;
            }
        }
    }
    if found {
        writeln!(out)?
    }
    Ok(found)
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    match run(argv) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => bu_diag::Diagnostics("pidof").error(e, bu_diag::FAILURE),
    }
}

// The pinned reference (sysvinit-utils 3.14, bcapture --linux) reads each -o
// value like atoi(3) and reports no error for it: leading blanks and a sign,
// then the leading digits. "1x" omits 1; "abc", "" and a lone 0xff byte give
// 0, the scheduler's ID rather than a process's. A negative or oversized
// value is skipped.
fn omit_id(word: &[u8]) -> Option<u32> {
    let rest = word.trim_ascii_start();
    let (negative, rest) = match rest.split_first() {
        Some((b'-', tail)) => (true, tail),
        Some((b'+', tail)) => (false, tail),
        _ => (false, rest),
    };
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    let value = std::str::from_utf8(&rest[..digits]).ok()?;
    let value = if value.is_empty() { 0 } else { value.parse().ok()? };
    (!negative || value == 0).then_some(value)
}

#[test]
fn omit_values_read_like_atoi() {
    for (word, id) in [
        (&b"\xff"[..], Some(0)),
        (b"abc", Some(0)),
        (b"", Some(0)),
        (b"1x", Some(1)),
        (b" +7", Some(7)),
        (b"42", Some(42)),
        (b"-5", None),
        (b"99999999999", None),
    ] {
        assert_eq!(omit_id(word), id, "{word:?}");
    }
}

// pidof(1) ignores -c for non-root. Do not silently widen a privileged
// search if proc_pid_root(5) is unavailable.
fn process_root(proc: &Proc, pid: u32) -> io::Result<(u64, u64)> {
    proc.metadata(format!("{pid}/root"))
        .map(|m| (m.dev(), m.ino()))
        .map_err(|e| io::Error::other(format!("-c requires /proc/PID/root for pid {pid}: {e}")))
}

#[test]
fn missing_process_root() {
    let proc = Proc::new("suite");
    let err = process_root(&proc, 1).unwrap_err().to_string();
    assert!(err.contains("-c") && err.contains("/proc/PID/root") && err.contains("pid 1"));
}
