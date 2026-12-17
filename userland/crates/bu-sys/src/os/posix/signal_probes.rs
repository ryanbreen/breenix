//! ARM64 macOS 27.0.1 and the pinned ARM64 Linux image.
use crate::signal::{signame, Signal, LAST_NAMED};
use std::{io, os::unix::process::ExitStatusExt, process::Command};

#[test]
fn signal_numbers() -> io::Result<()> {
    let list = Command::new("/bin/kill").arg("-l").output()?;
    assert!(list.status.success());
    let names = std::str::from_utf8(&list.stdout)
        .unwrap()
        .split_ascii_whitespace();
    assert_eq!(names.clone().count(), LAST_NAMED as usize);
    for (n, short) in (1..=LAST_NAMED).zip(names) {
        // Linux signal(7) gives SIGPOLL and SIGIO the same number.
        let short = if short == "POLL" { "IO" } else { short };
        let name = format!("SIG{short}");
        assert_eq!(signame(n), name, "signal {n}");
        assert!(
            super::abi::ROW_NAMES.contains(&name.as_str()),
            "missing host row {name}"
        );
        let signal = Signal::from_number(n).unwrap();
        assert_eq!((signal.number(), signal.name()), (n, name.as_str()));
    }
    Ok(())
}

#[test]
fn user_signal_exit() -> io::Result<()> {
    let sig = Signal::USR2.number();
    if std::env::var_os("SIGNAL_CHILD").is_some() {
        crate::process::kill(std::process::id() as i32, sig)?;
        panic!("USR2 returned");
    }
    let status = Command::new(std::env::current_exe()?)
        .args(["--exact", "os::posix::signal_probes::user_signal_exit"])
        .env("SIGNAL_CHILD", "1")
        .status()?;
    assert_eq!(status.signal(), Some(sig));
    Ok(())
}
