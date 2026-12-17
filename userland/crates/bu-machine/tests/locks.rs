#![cfg(target_os = "linux")]

use bu_machine::process::{record_lock_owner, record_locked};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, AsRawFd},
    process::{Command, Stdio},
};

// fcntl_locking(2), with the Breenix F_SETLK and F_WRLCK inputs from
// suite_files_io. The parent checks the kernel's reported PID independently.
#[test]
fn record_lock_reports_the_child() -> io::Result<()> {
    if let Some(path) = std::env::var_os("BU_LOCK_FILE") {
        let file = File::options().write(true).open(path)?;
        let mut record = [0u64; 4];
        record[0] = 1;
        // SAFETY: a live descriptor and an aligned whole-file write lock.
        let rc = unsafe {
            libbreenix::syscall::raw::syscall3(
                libbreenix::syscall::nr::FCNTL,
                file.as_raw_fd() as u64,
                6,
                record.as_ptr() as u64,
            )
        };
        assert_eq!(rc, 0);
        io::stdout().write_all(b"!")?;
        io::stdout().flush()?;
        io::stdin().read_exact(&mut [0])?;
        return Ok(());
    }
    let path = std::env::temp_dir().join(format!("bu-lock-{}", std::process::id()));
    let file = File::create_new(&path)?;
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--exact", "record_lock_reports_the_child", "--nocapture"])
        .env("BU_LOCK_FILE", &path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut out = child.stdout.take().unwrap();
    let mut byte = [0];
    while byte != [b'!'] {
        out.read_exact(&mut byte)?;
    }
    let owner = record_lock_owner(file.as_fd());
    child.stdin.take().unwrap().write_all(b"!")?;
    assert!(child.wait()?.success());
    std::fs::remove_file(path)?;
    assert_eq!(owner?, Some(child.id() as i32));
    assert!(!record_locked(file.as_fd())?);
    Ok(())
}
