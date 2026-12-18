//! showkey(1), medium-raw framing per console contract §9.3.
use bu_keyboard::*;
use bu_screen::{Event, InputMode, Terminal};
use std::{
    io::{self, IsTerminal, Write},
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
    let dev = Console::stdin()?;
    let saved = dev.mode()?;
    let mut tty = Terminal::open_input(InputMode::Raw)?;
    let result = (|| {
        match mode {
            b'k' => dev.set_mode(K_MEDIUMRAW)?,
            b's' => dev.set_mode(K_RAW)?,
            _ if !matches!(saved, K_XLATE | K_UNICODE) => dev.set_mode(K_XLATE)?,
            _ => (),
        }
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
        let timeout = if mode == b'a' {
            Duration::MAX
        } else if line {
            Duration::from_millis(100)
        } else {
            Duration::from_secs(10)
        };
        match tty.wait(timeout.saturating_sub(last.elapsed()))? {
            Event::Key(b) => {
                last = Instant::now();
                match mode {
                    b'a' => {
                        write!(out, "{b} 0{b:03o} 0x{b:02x}{end}")?;
                        if b == 4 {
                            break;
                        }
                    }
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
