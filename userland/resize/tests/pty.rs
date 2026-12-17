//! Check both the shell output and the PTY geometry after an XTWINOPS reply.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use bu_sys::{
    launch, process,
    terminal::{poll_terminal, window_size, Winsize},
};
use std::{
    io::{self, Read, Write},
    os::fd::AsFd,
    process::{Command, Stdio},
};

#[test]
fn character_and_pixel_reports() -> io::Result<()> {
    let (mut master, slave) = process::terminal_pair()?;
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_resize"));
    cmd.args(["-s", "-u"])
        .env("TERM", "xterm")
        .stdin(slave)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    launch::new_session(&mut cmd, true);
    let child = cmd.spawn()?;
    for (request, reply) in [
        (b"\x1b[18t", b"\x1b[8;31;94t".as_slice()),
        (b"\x1b[14t", b"\x1b[4;620;940t".as_slice()),
    ] {
        assert!(poll_terminal(master.as_fd(), None, false, 2000)?.0);
        let mut bytes = [0; 5];
        master.read_exact(&mut bytes)?;
        assert_eq!(&bytes, request);
        master.write_all(reply)?;
    }
    let output = child.wait_with_output()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"COLUMNS=94;\nLINES=31;\nexport COLUMNS LINES;\n"
    );
    // macOS revokes the slave on session exit. The master retains the
    // final geometry, including the pixel fields, on both hosts.
    assert_eq!(
        window_size(master.as_fd())?,
        Winsize {
            ws_row: 31,
            ws_col: 94,
            ws_xpixel: 940,
            ws_ypixel: 620,
        }
    );
    Ok(())
}
