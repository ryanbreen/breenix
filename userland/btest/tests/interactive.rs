//! Exercise the same PTY driver as bcapture on a Linux host.
#![cfg(target_os = "linux")]

#[path = "../src/terminal.rs"]
mod terminal;

use bu_case::{json::Json, Script};
use bu_screen::{Event, Terminal};
use std::{
    io::{self, Read, Write},
    process::Command,
    time::{Duration, Instant},
};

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
