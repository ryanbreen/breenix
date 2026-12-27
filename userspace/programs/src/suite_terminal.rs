//! Programs that a suite drives at a terminal of their own.
use libbreenix::{process, pty, termios};
use std::{fs::OpenOptions, os::unix::process::CommandExt};

/// Run a program as the leader of a session on a new pseudo-terminal, with its
/// standard error elsewhere. For each step, wait until the terminal has shown
/// `wait` since the step before, then type `send`. Returns what it showed.
pub fn on_terminal(argv: &[&str], env: &[(&str, &str)], steps: &[(&[u8], &[u8])]) -> Vec<u8> {
    let (master, path) = pty::openpty().unwrap();
    let path = std::str::from_utf8(pty::slave_path_bytes(&path)).unwrap().to_string();
    let tty = || OpenOptions::new().read(true).write(true).open(&path).unwrap();
    let size = termios::Winsize { ws_row: 24, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 };
    termios::set_winsize(master, &size).unwrap();
    let mut command = std::process::Command::new(argv[0]);
    command.args(&argv[1..]).envs(env.iter().copied());
    command.stdin(tty()).stdout(tty()).stderr(std::process::Stdio::null());
    unsafe {
        command.pre_exec(|| {
            process::setsid().map_err(|_| std::io::Error::other("setsid"))?;
            termios::set_controlling_terminal(libbreenix::Fd::STDIN)
                .map_err(|_| std::io::Error::other("the controlling terminal"))
        });
    }
    let mut child = command.spawn().unwrap();
    drop(command);
    // Read what is there. False once the program has closed the terminal (EIO).
    let more = |shown: &mut Vec<u8>, wait: &[u8]| {
        let mut ready = [libbreenix::io::PollFd::new(master, libbreenix::io::poll_events::POLLIN)];
        assert_eq!(libbreenix::io::poll(&mut ready, 4000).unwrap(), 1, "no {:?} in {:?}",
            String::from_utf8_lossy(wait), String::from_utf8_lossy(shown));
        let mut bytes = [0u8; 4096];
        let n = libbreenix::io::read(master, &mut bytes).unwrap_or(0);
        shown.extend_from_slice(&bytes[..n]);
        n != 0
    };
    let (mut shown, mut from) = (Vec::new(), 0);
    for (wait, send) in steps {
        from += loop {
            if let Some(at) = shown[from..].windows(wait.len()).position(|window: &[u8]| window == *wait) {
                break at + wait.len();
            }
            assert!(more(&mut shown, wait), "the program ended: {:?}", String::from_utf8_lossy(&shown));
        };
        libbreenix::io::write(master, send).unwrap();
    }
    while more(&mut shown, b"end") {}
    assert!(child.wait().unwrap().code().is_some(), "{:?}", String::from_utf8_lossy(&shown));
    shown
}
