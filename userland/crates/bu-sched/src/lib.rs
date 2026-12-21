//! Shared argument, thread selection and exec handling for taskset and chrt.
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
