//! resize(1), XTerm Control Sequences (XTWINOPS, DECSC/DECRC, CUP, DSR).
#![forbid(unsafe_code)]
use bu_screen::{Event, Terminal};
use bu_sys::terminal::{set_window_size, window_size, Winsize};
use std::{
    env,
    fs::File,
    io::{self, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    process::ExitCode,
    time::{Duration, Instant},
};

const USAGE: &str = "Usage: resize [-c | -u] [-s [ROWS COLUMNS]]\n\
Query the terminal, set its window size and print shell assignments.\n\
-c selects C shell, -u selects Bourne shell, -s uses window operations.\n\
With dimensions, request a resize first. Use -v for version information.";

fn number(bytes: &[u8]) -> io::Result<u16> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| io::Error::other("invalid terminal dimensions"))
}

fn query(
    tty: &mut File,
    keys: &mut Terminal,
    request: &[u8],
    prefix: &[u8],
    end: u8,
) -> io::Result<(u16, u16)> {
    tty.write_all(request)?;
    let start = Instant::now();
    let mut reply = Vec::new();
    // Local bound on a terminal that ignores window operations. A pair of
    // u16 values uses at most ten digits plus the CSI and separators.
    while reply.len() < prefix.len() + 12 {
        match keys.wait(Duration::from_secs(1).saturating_sub(start.elapsed()))? {
            Event::Resize => continue,
            Event::Key(b) if b == end => {
                let fields = reply
                    .strip_prefix(prefix)
                    .ok_or_else(|| io::Error::other("unexpected terminal reply"))?;
                let mut pair = fields.splitn(2, |&b| b == b';');
                return Ok((
                    number(pair.next().unwrap_or_default())?,
                    number(pair.next().unwrap_or_default())?,
                ));
            }
            Event::Key(b) => reply.push(b),
            Event::Timeout => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "Time out occurred"))
            }
            _ => return Err(io::Error::other("terminal query interrupted")),
        }
    }
    Err(io::Error::other("oversized terminal reply"))
}

fn measure(sun: bool, request: Option<(u16, u16)>) -> io::Result<Winsize> {
    let mut tty = File::options().read(true).write(true).open("/dev/tty")?;
    let old = window_size(tty.as_fd()).unwrap_or_default();
    let mut keys = Terminal::open()?;
    if let Some((r, c)) = request {
        write!(tty, "\x1b[8;{r};{c}t")?;
    }
    let (rows, cols) = if sun {
        query(&mut tty, &mut keys, b"\x1b[18t", b"\x1b[8;", b't')?
    } else {
        // CUP clamps to the last cell. Restore the saved cursor on errors too.
        let pos = query(
            &mut tty,
            &mut keys,
            b"\x1b7\x1b[9999;9999H\x1b[6n",
            b"\x1b[",
            b'R',
        );
        tty.write_all(b"\x1b8")?;
        pos?
    };
    if rows == 0 || cols == 0 {
        return Err(io::Error::other("zero terminal dimension"));
    }
    let scale = |pixels: u16, cells: u16, new: u16| {
        pixels.checked_div(cells).unwrap_or(0).saturating_mul(new)
    };
    let mut size = Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: scale(old.ws_xpixel, old.ws_col, cols),
        ws_ypixel: scale(old.ws_ypixel, old.ws_row, rows),
    };
    if sun {
        // Character-only terminals may answer 18 but have no pixel report.
        match query(&mut tty, &mut keys, b"\x1b[14t", b"\x1b[4;", b't') {
            Ok((h, w)) => {
                size.ws_xpixel = w;
                size.ws_ypixel = h;
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut => (),
            Err(e) => return Err(e),
        }
    }
    set_window_size(tty.as_fd(), &size).map_err(|_| io::Error::other("cannot set window size"))?;
    Ok(size)
}

/// The reference's one-line synopsis, which it prints alone for a usage error.
const SYNOPSIS: &str = "Usage: resize [-v] [-u] [-c] [-s [rows cols]]";

/// A usage error prints the synopsis without the command's name.
enum Failure {
    Usage,
    Error(io::Error),
}
impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Self::Error(e)
    }
}

fn run(argv: impl Iterator<Item = std::ffi::OsString>) -> Result<(), Failure> {
    let mut sun = false;
    let mut csh = None;
    let mut args = argv.skip(1).peekable();
    while let Some(word) = args.next_if(|s| s.as_bytes().starts_with(b"-")) {
        match word.as_bytes() {
            b"-s" => sun = true,
            b"-c" if csh.is_none() => csh = Some(true),
            b"-u" if csh.is_none() => csh = Some(false),
            b"-v" | b"--version" => {
                return Ok(writeln!(
                    io::stdout(),
                    "{}",
                    bu_diag::version_line("resize", env!("CARGO_PKG_VERSION"))
                )?)
            }
            b"--help" => return Ok(writeln!(io::stdout(), "{USAGE}")?),
            _ => return Err(Failure::Usage),
        }
    }
    let request = match args.collect::<Vec<_>>().as_slice() {
        [] => None,
        [r, c] if sun => Some(
            number(r.as_bytes())
                .and_then(|r| Ok((r, number(c.as_bytes())?)))
                .map_err(|_| Failure::Usage)?,
        ),
        [_, _] => {
            return Err(io::Error::other("Can't set window size under VT100 emulation").into())
        }
        _ => return Err(Failure::Usage),
    };
    let csh = csh.unwrap_or_else(|| {
        use bu_sys::identity::session::{account_by_uid, real_uid};
        let shell = env::var_os("SHELL")
            .or_else(|| account_by_uid("/".as_ref(), real_uid()).map(|a| a.shell.into()));
        shell.is_some_and(|s| {
            matches!(
                s.as_bytes().rsplit(|b| *b == b'/').next(),
                Some(b"csh" | b"tcsh")
            )
        })
    });
    let Winsize {
        ws_row: r,
        ws_col: c,
        ..
    } = measure(sun, request)?;
    // Shell syntax and unset TERM behaviour from xterm resize via bcapture.
    let mut out = io::stdout().lock();
    if env::var_os("TERM").is_none() {
        writeln!(
            out,
            "{}",
            if csh {
                "setenv TERM xterm;"
            } else {
                "TERM=xterm;\nexport TERM;"
            }
        )?;
    }
    Ok(if csh {
        writeln!(
            out,
            "set noglob;\nsetenv COLUMNS '{c}';\nsetenv LINES '{r}';\nunset noglob;"
        )
    } else {
        writeln!(out, "COLUMNS={c};\nLINES={r};\nexport COLUMNS LINES;")
    }?)
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    match run(argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Usage) => {
            eprintln!("{SYNOPSIS}");
            ExitCode::FAILURE
        }
        Err(Failure::Error(e)) => {
            eprintln!("resize: {e}");
            ExitCode::FAILURE
        }
    }
}
