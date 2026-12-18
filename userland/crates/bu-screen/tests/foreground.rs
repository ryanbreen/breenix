#![cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
use bu_screen::{InputMode, Terminal};
use bu_sys::{launch, process, terminal_attributes};
use std::{io, os::fd::AsFd, process::Command};

#[test]
fn foreground_restore() -> io::Result<()> {
    if std::env::var_os("SCREEN_CHILD").is_some() {
        let stdin = io::stdin();
        let saved = terminal_attributes(stdin.as_fd())?;
        let tty = Terminal::open_input(InputMode::Editor)?;
        assert_ne!(terminal_attributes(stdin.as_fd())?, saved);
        // Exercise the registered exit hook without running Drop.
        std::mem::forget(tty);
        return Ok(());
    }
    // Like breplay, observe through the master after the session leader
    // exits. The slave descriptor can be revoked at session teardown.
    let (master, slave) = process::terminal_pair()?;
    let saved = terminal_attributes(slave.as_fd())?;
    assert_eq!(terminal_attributes(master.as_fd())?, saved);
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(["--exact", "foreground_restore"])
        .env("SCREEN_CHILD", "1")
        .stdin(slave);
    launch::new_session(&mut cmd, true);
    let out = cmd.output()?;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(terminal_attributes(master.as_fd())?, saved);
    Ok(())
}
