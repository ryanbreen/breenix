//! showkey(1), medium-raw framing per console contract §9.3.
use bu_keyboard::*;
use bu_screen::{Event, InputMode, Terminal};
use std::{
    io::{self, IsTerminal, Read, Write},
    os::fd::AsFd,
    process::ExitCode,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Decoder {
    marker: Option<bool>,
    high: Option<u8>,
}
impl Decoder {
    fn feed(&mut self, b: u8) -> Option<(u8, bool)> {
        if let Some(up) = self.marker {
            if let Some(high) = self.high.take() {
                self.marker = None;
                return Some(((high << 7) | (b & 127), up));
            }
            self.high = Some(b & 127);
            return None;
        }
        if b & 127 == 0 {
            self.marker = Some(b >= 128);
            None
        } else {
            Some((b & 127, b >= 128))
        }
    }
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    command(
        "showkey",
        env!("CARGO_PKG_VERSION"),
        argv,
        "Usage: showkey [-k|-s|-a]
Show keycode presses and releases (-k), hexadecimal scan bytes (-s),
or translated bytes (-a). Stop after ten idle seconds or, for -a, Ctrl-D.",
        &[("ascii", b'a'), ("scancodes", b's'), ("keycodes", b'k')],
        run,
    )
}
fn run(args: Args) -> io::Result<()> {
    let mode = args.single(b"ksa")?.unwrap_or(b'k');
    if mode == b'a' {
        return ascii();
    }
    let dev = keyboard_stdin()?;
    let saved = dev.mode()?;
    let mut tty = Terminal::open_input(InputMode::Raw)?;
    let result = (|| {
        dev.set_mode(if mode == b'k' { K_MEDIUMRAW } else { K_RAW })?;
        let end = line_ending(&io::stderr());
        write!(io::stderr(), "Reading keyboard input{end}")?;
        show(&mut tty, mode, &mut io::stdout().lock())
    })();
    let restored = dev.set_mode(saved);
    tty.restore()?;
    restored?;
    result
}
// Raw input disables OPOST on the console. Keep redirected streams LF-only.
fn line_ending(stream: &impl IsTerminal) -> &'static str {
    if stream.is_terminal() {
        "\r\n"
    } else {
        "\n"
    }
}
fn show(tty: &mut Terminal, mode: u8, out: &mut (impl Write + IsTerminal)) -> io::Result<()> {
    let end = line_ending(out);
    // showkey(1) specifies the idle deadline and scan line gap.
    let mut last = Instant::now();
    let mut line = false;
    let mut decoder = Decoder::default();
    loop {
        let timeout = if line {
            Duration::from_millis(100)
        } else {
            Duration::from_secs(10)
        };
        match tty.wait(timeout.saturating_sub(last.elapsed()))? {
            Event::Key(b) => {
                last = Instant::now();
                match mode {
                    b's' => {
                        if line {
                            write!(out, " ")?
                        }
                        write!(out, "0x{b:02x}")?;
                        line = true
                    }
                    _ => {
                        if let Some((code, up)) = decoder.feed(b) {
                            write!(
                                out,
                                "keycode {code} {}{end}",
                                if up { "release" } else { "press" }
                            )?
                        }
                    }
                }
                out.flush()?;
            }
            Event::Timeout if line => {
                out.write_all(end.as_bytes())?;
                line = false
            }
            Event::Resize => (),
            _ => break,
        }
    }
    if line {
        out.write_all(end.as_bytes())?
    }
    Ok(())
}

const BANNER: &str = "\nPress any keys - Ctrl-D will terminate this program\n\n";

// One translated byte, in the reference's -a layout (case ascii-pipe).
fn ascii_line(out: &mut impl Write, b: u8, end: &str) -> io::Result<()> {
    write!(out, " \t{b:3} 0{b:03o} 0x{b:02x}{end}")
}

/// -a reads the terminal on standard input as the keymap translates it and
/// leaves the keyboard mode alone, so it needs no console.
fn ascii() -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(BANNER.as_bytes())?;
    out.flush()?;
    if let Err(e) = bu_sys::terminal_attributes(io::stdin().as_fd()) {
        return ascii_without_terminal(e, &mut out);
    }
    let mut tty = Terminal::open_input(InputMode::Raw)?;
    let end = line_ending(&out);
    let result = (|| loop {
        match tty.wait(Duration::MAX)? {
            Event::Key(b) => {
                ascii_line(&mut out, b, end)?;
                out.flush()?;
                if b == 4 {
                    return Ok(());
                }
            }
            Event::Resize => (),
            _ => return Ok(()),
        }
    })();
    tty.restore()?;
    result
}

/// Without a terminal on standard input the reference reports the failed
/// attribute read three times, shows the bytes it reads up to Ctrl-D or
/// end of input, reports the failed restore, and exits 0 (cases
/// ascii-no-terminal and ascii-pipe). Restoring needs saved attributes,
/// which the failed read never produced, so the restore is reported with
/// that read's error rather than attempted.
fn ascii_without_terminal(e: io::Error, out: &mut impl Write) -> io::Result<()> {
    let reason = bu_diag::file_error(&e);
    let mut err = io::stderr().lock();
    for _ in 0..3 {
        writeln!(err, "showkey: tcgetattr: {reason}")?;
    }
    for byte in io::stdin().lock().bytes() {
        let b = byte?;
        ascii_line(out, b, "\n")?;
        out.flush()?;
        if b == 4 {
            break;
        }
    }
    writeln!(err, "showkey: tcsetattr: {reason}")
}
#[test]
fn mixed_key_lengths() {
    let mut decoder = Decoder::default();
    let events: Vec<_> = [30, 158, 0, 129, 200, 128, 129, 200, 0, 129, 255]
        .into_iter()
        .filter_map(|b| decoder.feed(b))
        .collect();
    assert_eq!(
        events,
        [
            (30, false),
            (30, true),
            (200, false),
            (200, true),
            (255, false)
        ]
    );
}
