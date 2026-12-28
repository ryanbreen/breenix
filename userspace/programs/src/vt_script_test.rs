#[path = "vt_script_test/scripts.rs"]
mod scripts;
use std::io::{Read, Write};

fn main() {
    let name = std::env::args().nth(1).unwrap_or_default();
    if name == "--keys" {
        let fd = libbreenix::types::Fd::STDIN;
        let mut term = libbreenix::termios::Termios::default();
        libbreenix::termios::tcgetattr(fd, &mut term).expect("tcgetattr");
        libbreenix::termios::cfmakeraw(&mut term);
        libbreenix::termios::tcsetattr(fd, libbreenix::termios::TCSANOW, &term).expect("tcsetattr");
        let mut out = std::io::stdout().lock();
        // The terminal's answers come the way that its keys do.
        write!(out, "\x1b[5n").unwrap();
        out.flush().unwrap();
        let mut answer = [0u8; 4];
        std::io::stdin().read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"\x1b[0n");
        write!(out, "KEYS READY\r\n").unwrap();
        out.flush().unwrap();
        let mut buf = [0u8; 64];
        let mut count = 0;
        loop {
            let n = std::io::stdin().read(&mut buf).unwrap();
            if n == 0 { break; }
            for (i, byte) in buf[..n].iter().enumerate() {
                // Two that came in one read are two lines all the same.
                if i > 0 && *byte == 0x1b { write!(out, "\r\n").unwrap(); }
                write!(out, "{byte:02x}").unwrap();
            }
            write!(out, "\r\n").unwrap();
            count += 1;
            if count == 15 { write!(out, "\x1b[?1h\x1b=APPLICATION READY\r\n").unwrap(); }
            if count == 28 { write!(out, "\x1b[?1000;1006hMOUSE READY\r\n").unwrap(); }
            out.flush().unwrap();
        }
        return;
    }
    if name == "--session" || name == "--deaf" {
        if name == "--deaf" {
            use libbreenix::signal::{sigaction, Sigaction, SIGHUP};
            sigaction(SIGHUP, Some(&Sigaction::ignore()), None).expect("sigaction");
        }
        let session = libbreenix::process::getsid(0).expect("getsid");
        println!("SESSION {}", session.raw());
        while name == "--deaf" { let _ = libbreenix::signal::pause(); }
        return;
    }
    if name == "--size" {
        match libbreenix::termios::get_winsize(libbreenix::types::Fd::STDIN) {
            Ok(size) => println!("{} {}", size.ws_row, size.ws_col),
            Err(error) => { eprintln!("TIOCGWINSZ: {error}"); std::process::exit(1); }
        }
        return;
    }
    let Some(bytes) = scripts::script(&name) else { eprintln!("unknown script: {name}"); std::process::exit(1); };
    let mut out = std::io::stdout().lock();
    scripts::write_and_hold(&mut std::io::stdin(), &mut out, bytes).expect("script output and hold");
}
