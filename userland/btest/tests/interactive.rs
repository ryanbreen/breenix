//! Exercise the same PTY driver as bcapture on a Linux host.
#![cfg(target_os = "linux")]

#[path = "../src/terminal.rs"]
pub mod terminal;

use bu_case::{json::Json, Script};
use bu_screen::{Event, Terminal};
use std::{
    io::{self, Read, Write},
    process::Command,
    time::{Duration, Instant},
};

#[test]
fn signal_at_launch() {
    use std::os::unix::process::ExitStatusExt;
    // The btest worker writes '+' before blocking for input.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_btest"));
    cmd.arg("__fixture");
    bu_sys::prepare_case_child(&mut cmd, &[]);
    let script = Script::parse(Json::parse(r#"[{"signal":15},{"exit":true}]"#).unwrap()).unwrap();
    let (status, out, _) = terminal::run(
        &mut cmd,
        &script,
        Instant::now() + Duration::from_secs(3),
        None,
    )
    .unwrap();
    assert_eq!(status.signal(), Some(libbreenix::signal::SIGTERM));
    assert!(std::str::from_utf8(&out).unwrap().contains("1|+\n"));
}

#[test]
fn resize_at_launch() {
    if std::env::var_os("PTY_SIZE").is_some() {
        let size = libbreenix::termios::get_winsize(libbreenix::Fd::STDOUT).unwrap();
        println!("child saw {}x{}", size.ws_row, size.ws_col);
        return;
    }
    let script = Script::parse(
        Json::parse(r#"[{"resize":true,"rows":30,"cols":100},{"exit":true}]"#).unwrap(),
    )
    .unwrap();
    let mut correct = 0;
    for _ in 0..20 {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.env("PTY_SIZE", "1")
            .args(["--exact", "resize_at_launch", "--nocapture"]);
        bu_sys::prepare_case_child(&mut cmd, &[]);
        let (status, out, err) = terminal::run(
            &mut cmd,
            &script,
            Instant::now() + Duration::from_secs(3),
            None,
        )
        .unwrap();
        assert!(status.success(), "{err:?}");
        let record = std::str::from_utf8(&out).unwrap();
        // Check both sides of exec: the launch geometry and the child's first ioctl.
        if record.starts_with("before 30x100 ") && record.contains("child saw 30x100") {
            correct += 1;
        }
    }
    assert_eq!(correct, 20);
}

#[test]
fn terminal_names() {
    if let Ok(term) = std::env::var("PTY_TERM") {
        assert_eq!(Terminal::open().is_ok(), term != "dumb", "{term}");
        return;
    }
    for term in [
        "vt220",
        "rxvt",
        "vt102",
        "screen.xterm-256color",
        "foot",
        "alacritty",
        "dumb",
    ] {
        let (_master, slave) = bu_sys::process::terminal_pair().unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "terminal_names"])
            .env("TERM", term)
            .env("PTY_TERM", term)
            .stdin(slave);
        bu_sys::launch::new_session(&mut cmd, true);
        let result = cmd.output().unwrap();
        assert!(
            result.status.success(),
            "{term}: {}",
            String::from_utf8_lossy(&result.stdout)
        );
    }
}

#[test]
fn interactive() {
    if std::env::var_os("PTY_CHILD").is_some() {
        let mut tty = Terminal::open().unwrap();
        let mut pipe = Vec::new();
        io::stdin().read_to_end(&mut pipe).unwrap();
        assert_eq!(pipe, b"a\xff");
        print!("\x1b[2J\x1b[3;5H\x1b[31mready");
        io::stdout().flush().unwrap();
        loop {
            match tty.wait(Duration::MAX).unwrap() {
                Event::Resize => {
                    assert_eq!(tty.window(), (18, 64));
                    print!("\x1b[18t");
                    io::stdout().flush().unwrap();
                    for b in b"\x1b[8;18;64t" {
                        assert_eq!(tty.wait(Duration::MAX).unwrap(), Event::Key(*b));
                    }
                    print!("\x1b[4;2Hresized");
                    io::stdout().flush().unwrap();
                }
                Event::Key(255) => {
                    print!("\x1b[6;1Hgot byte");
                    io::stdout().flush().unwrap();
                }
                Event::Signal(15) => return,
                event => panic!("{event:?}"),
            }
        }
    }

    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.env("PTY_CHILD", "1")
        .env("TERM", "bterm")
        .args(["--exact", "interactive", "--nocapture"]);
    bu_sys::prepare_case_child(&mut cmd, &[]);
    let script = Script::parse(
        Json::parse(
            r#"[
        {"wait":"ready","row":3,"col":5},{"screen":true,"colors":true},
        {"resize":true,"rows":18,"cols":64},{"wait":"resized","row":4,"col":2},
        {"send":{"hex":"ff"}},{"wait":"got byte","row":6,"col":1},
        {"signal":15},{"exit":true}
    ]"#,
        )
        .unwrap(),
    )
    .unwrap();
    let (status, out, err) = terminal::run(
        &mut cmd,
        &script,
        Instant::now() + Duration::from_secs(3),
        Some(b"a\xff"),
    )
    .unwrap();
    assert!(status.success(), "{err:?}");
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("screen 24x80 cursor 3 10"));
    assert!(out.contains("style 3 5 (Color { r: 205, g: 49, b: 49 }"));
    assert!(out.contains("during 24x80 0:4:bf:a30:"));
    let original = out
        .lines()
        .next()
        .unwrap()
        .strip_prefix("before 24x80 ")
        .unwrap();
    assert!(out.contains(&format!("after 18x64 {original}")));
}

#[test]
fn background_job() {
    use libbreenix::{process::*, signal::*, termios::*, Fd};
    use std::os::unix::process::CommandExt;

    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "background_job", "--nocapture"])
        .env("TERM", "xterm");
    let pid = std::process::id() as i32;
    match std::env::var("PTY_ROLE").as_deref() {
        Ok("job") => {
            let mut tty = Terminal::open().unwrap();
            // Return the terminal to the shell before handling termination.
            tcsetpgrp(Fd::STDIN, getsid(0).unwrap().raw() as i32).unwrap();
            kill(pid, SIGSTOP).unwrap();
            assert_eq!(
                tty.wait(Duration::from_secs(2)).unwrap(),
                Event::Signal(SIGTERM)
            );
        }
        Ok("shell") => {
            let mut job = cmd.env("PTY_ROLE", "job").process_group(0).spawn().unwrap();
            let child = job.id() as i32;
            let stopped = |signal| {
                let mut status = 0;
                waitpid(child, &mut status, WUNTRACED).unwrap();
                assert!(wifstopped(status));
                assert_eq!(wstopsig(status), signal);
            };
            let mut attrs = Termios::default();
            stopped(SIGTTOU);
            tcgetattr(Fd::STDIN, &mut attrs).unwrap();
            assert_ne!(attrs.c_lflag & lflag::ECHO, 0);
            tcsetpgrp(Fd::STDIN, child).unwrap();
            kill(child, SIGCONT).unwrap();
            stopped(SIGSTOP);
            attrs.c_lflag &= !lflag::ECHO;
            tcsetattr(Fd::STDIN, TCSANOW, &attrs).unwrap();
            kill(child, SIGTERM).unwrap();
            kill(child, SIGCONT).unwrap();
            assert!(job.wait().unwrap().success());
            let mut after = Termios::default();
            tcgetattr(Fd::STDIN, &mut after).unwrap();
            assert_eq!(after.c_lflag, attrs.c_lflag);
        }
        _ => {
            cmd.env("PTY_ROLE", "shell");
            bu_sys::prepare_case_child(&mut cmd, &[]);
            let script = Script::parse(Json::parse(r#"[{"exit":true}]"#).unwrap()).unwrap();
            let (status, _, err) = terminal::run(
                &mut cmd,
                &script,
                Instant::now() + Duration::from_secs(5),
                None,
            )
            .unwrap();
            assert!(status.success(), "{}", String::from_utf8_lossy(&err));
        }
    }
}
