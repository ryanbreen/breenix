//! Exercise the command on a real slave, including states that cannot
//! be expressed in the replay driver's fixed 38400-baud record.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use bu_sys::{
    process,
    terminal::{cc, DISABLED},
    terminal_attributes,
};
use std::{io, os::fd::AsFd, process::Command};

#[test]
fn save_and_restore() -> io::Result<()> {
    let (_master, slave) = process::terminal_pair()?;
    let run = |args: &[&str]| -> io::Result<Vec<u8>> {
        let out = Command::new(env!("CARGO_BIN_EXE_stty"))
            .args(args)
            .stdin(slave.try_clone()?)
            .output()?;
        assert!(out.status.success(), "{args:?}: {out:?}");
        Ok(out.stdout)
    };
    run(&["9600", "tab2", "intr", "0xfa", "eol", "undef", "-echo"])?;
    let saved = run(&["-g"])?;
    let attrs = terminal_attributes(slave.as_fd())?;
    assert_eq!(attrs.c_cc[cc::VINTR], 250);
    assert_eq!(attrs.c_cc[cc::VEOL], DISABLED);
    assert_eq!(run(&["speed"])?, b"9600\n");
    assert!(run(&["-a"])?
        .split(u8::is_ascii_whitespace)
        .any(|w| w == b"tab2"));
    run(&["38400", "sane", "-tabs"])?;
    assert_ne!(terminal_attributes(slave.as_fd())?, attrs);
    run(&[std::str::from_utf8(&saved).unwrap().trim()])?;
    assert_eq!(terminal_attributes(slave.as_fd())?, attrs);
    Ok(())
}
