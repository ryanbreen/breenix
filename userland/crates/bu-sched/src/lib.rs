//! Shared argument, thread selection and exec handling for taskset and chrt.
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
    let e = Command::new(cmd).args(args).exec();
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
// Breenix scheduler calls take thread IDs. Resolve the process leader
// through proc_pid_task(5) before changing any policy or affinity.
pub fn threads(pid: u32, all: bool) -> Result<Vec<u32>, OsString> {
    if pid == 0 && !all {
        return Ok(vec![0]);
    }
    let mut tids = bu_proc::Proc::new("/")
        .tasks(if pid == 0 { std::process::id() } else { pid })
        .map_err(|e| e.to_string())?;
    if tids.is_empty() {
        return Err(format!("no threads for pid {pid}").into());
    }
    if !all {
        tids.truncate(1)
    }
    Ok(tids)
}
