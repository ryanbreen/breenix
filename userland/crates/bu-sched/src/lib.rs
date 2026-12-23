//! Shared argument, thread selection, and exec handling for the scheduling
//! commands: taskset, chrt, chcpu, coresched, and uclampset.
#![forbid(unsafe_code)]
use std::{ffi::OsStr, os::unix::process::CommandExt, process::Command};
use std::{ffi::OsString, io::Write};
pub fn number<T: std::str::FromStr>(s: &OsStr) -> Result<T, OsString> {
    s.to_str().and_then(|v| v.parse().ok()).ok_or_else(|| {
        let mut msg = OsString::from("invalid number: ");
        msg.push(s);
        msg
    })
}
pub fn execute(program: &str, argv: &[&OsStr]) -> Result<(), OsString> {
    let Some((cmd, args)) = argv.split_first() else {
        return Err("missing command".into());
    };
    let e = bu_sys::preserve_sigpipe(&mut Command::new(cmd))
        .args(args)
        .exec();
    let _ = std::io::stderr().lock().write_all(
        &[
            program.as_bytes(),
            b": cannot execute ",
            cmd.as_encoded_bytes(),
            format!(": {e}\n").as_bytes(),
        ]
        .concat(),
    );
    std::process::exit(if e.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}
/// Run a command in this process's place. It returns only on a failure, with
/// `PROGRAM: failed to execute CMD: REASON` written and the status to exit
/// with: 127 for a missing program and 126 for one that cannot run.
pub fn launch(program: &str, command: &OsStr, args: &[&OsStr]) -> u8 {
    let e = bu_sys::preserve_sigpipe(&mut Command::new(command)).args(args).exec();
    let _ = writeln!(
        std::io::stderr(),
        "{program}: failed to execute {}: {}",
        command.to_string_lossy(),
        bu_diag::file_error(&e)
    );
    if e.kind() == std::io::ErrorKind::NotFound {
        bu_diag::NOT_FOUND
    } else {
        bu_diag::CANNOT_EXECUTE
    }
}

/// The CPUs a list can name: Breenix's sets are one native word.
pub const CPUS: u64 = 64;

/// A CPU list: numbers and `FIRST-LAST[:STEP]` ranges, separated by commas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuList {
    /// The CPUs below [`CPUS`].
    pub mask: u64,
    /// Whether the list also names a CPU past them.
    pub beyond: bool,
}

/// Parse a CPU list. `None` is a list that does not parse; `strict` stops at
/// the first CPU past the last one instead of reading what follows.
pub fn cpu_list(text: &OsStr, strict: bool) -> Option<CpuList> {
    // A plain run of digits: str::parse alone would take a leading plus.
    fn number(word: &str) -> Option<u64> {
        word.bytes().all(|b| b.is_ascii_digit()).then(|| word.parse().ok())?
    }
    let mut list = CpuList { mask: 0, beyond: false };
    for item in text.to_str()?.split(',') {
        let (first, last, step) = match item.split_once('-') {
            None => {
                let cpu = number(item)?;
                (cpu, cpu, 1)
            }
            Some((first, rest)) => {
                let (last, step) = rest.split_once(':').unwrap_or((rest, "1"));
                (number(first)?, number(last)?, number(step)?)
            }
        };
        if first > last || step == 0 {
            return None;
        }
        list.beyond |= last >= CPUS;
        if strict && list.beyond {
            break;
        }
        let mut cpu = first;
        while cpu <= last.min(CPUS - 1) {
            list.mask |= 1 << cpu;
            cpu = cpu.saturating_add(step);
        }
    }
    Some(list)
}

// Breenix allocates PIDs and TIDs separately. Never redirect a live
// thread ID to the first member of a different process.
pub fn threads(pid: u32, all: bool) -> Result<Vec<u32>, OsString> {
    let proc = bu_proc::Proc::new("/");
    if all {
        let tids = proc
            .tasks(if pid == 0 { std::process::id() } else { pid })
            .map_err(|e| e.to_string())?;
        if tids.is_empty() {
            return Err(format!("no threads for pid {pid}").into());
        }
        return Ok(tids);
    }
    if pid == 0 {
        return Ok(vec![0]);
    }
    let tids = match proc.tasks(pid) {
        Ok(ids) => ids,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.to_string().into()),
    };
    if tids.is_empty() || tids.contains(&pid) {
        return Ok(vec![pid]);
    }
    match bu_sys::klog::sched_getscheduler(pid) {
        Err(e) if e.raw_os_error() == Some(bu_sys::errno::ESRCH) => Ok(vec![tids[0]]), // ESRCH: PID only
        Err(e) => Err(e.to_string().into()),
        Ok(_) => Err(format!("ambiguous process and thread id {pid}").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask(text: &str) -> Option<u64> {
        cpu_list(OsStr::new(text), false).map(|l| l.mask)
    }

    #[test]
    fn cpu_lists_match_the_reference() {
        assert_eq!(mask("0-6:2,9"), Some(0x255));
        assert_eq!(mask("1-3,2"), Some(0b1110));
        assert_eq!(mask("63"), Some(1 << 63));
        for bad in ["", "abc", "3-1", "1,", ",1", "1,,2", "1-", " 1", "+1", "0x1", "1:2", "1-3:0", "99999999999999999999999"] {
            assert_eq!(mask(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_strict_list_stops_at_the_first_cpu_past_the_last() {
        let strict = |text: &str| cpu_list(OsStr::new(text), true).map(|l| l.beyond);
        assert_eq!(strict("99,abc"), Some(true));
        assert_eq!(strict("0-99"), Some(true));
        assert_eq!(strict("99-1"), None);
        assert_eq!(cpu_list(OsStr::new("99,abc"), false), None);
        // A range far past the last CPU ends at it.
        assert_eq!(cpu_list(OsStr::new("62-18446744073709551615"), false), Some(CpuList { mask: 0b11 << 62, beyond: true }));
    }
}
