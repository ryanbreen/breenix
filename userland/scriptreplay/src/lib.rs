//! scriptreplay(1) and script(1), classic and advanced timing formats.
#![forbid(unsafe_code)]
use bu_opt::{
    getopt_native,
    Arg::{Flag, Required},
    Spec,
};
use bu_screen::{Decoder, Input, InputMode, Key, Terminal};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
    time::{Duration, Instant},
};

const OPTIONS: &[Spec] = &[
    Spec::new("timing", Some('t'), Required),
    Spec::new("log-timing", Some('T'), Required),
    Spec::new("typescript", Some('s'), Required),
    Spec::new("log-in", Some('I'), Required),
    Spec::new("log-out", Some('O'), Required),
    Spec::new("log-io", Some('B'), Required),
    Spec::new("cr-mode", Some('c'), Required),
    Spec::new("divisor", Some('d'), Required),
    Spec::new("maxdelay", Some('m'), Required),
    Spec::new("stream", Some('x'), Required),
    Spec::new("summary", None, Flag),
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", Some('V'), Flag),
];
const HELP: &str = "Usage: scriptreplay [OPTIONS] TIMING [LOG [DIVISOR]]
Replay recorded bytes. No recorded commands are executed.
  -t, --timing FILE       read delays and lengths here (also -T, --log-timing)
  -s, --typescript FILE   read output here (also -O, --log-out)
  -I, --log-in FILE       read input here
  -B, --log-io FILE       read interleaved data here
  -x, --stream NAME       select out, in, info or signal
  -c, --cr-mode MODE      change CR to LF always, never or auto (input only)
  -d, --divisor N         play at N times normal speed
  -m, --maxdelay SEC      cap a delay after scaling (zero removes the cap)
      --summary           print session details from advanced timing
  -h, --help              show this guide
  -V, --version           identify this build
Space pauses or resumes. Up and Down adjust speed. Right advances one record.";

fn bad(reason: &str, word: &OsStr) -> OsString {
    let mut msg = OsString::from(format!("{reason}: '"));
    msg.push(word);
    msg.push("'");
    msg
}
fn decimal(s: &[u8]) -> Option<f64> {
    std::str::from_utf8(s)
        .ok()?
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite() && *n >= 0.0)
}
fn open(path: &OsStr) -> Result<BufReader<File>, OsString> {
    File::open(path).map(BufReader::new).map_err(|e| {
        let mut msg = OsString::from("cannot open ");
        msg.push(path);
        msg.push(format!(": {}", bu_diag::file_error(&e)));
        msg
    })
}
fn data(path: &OsStr) -> Result<BufReader<File>, OsString> {
    let mut file = open(path)?;
    // The initial "Script started" line isn't included in timing lengths.
    file.skip_until(b'\n')
        .map_err(|e| OsString::from(e.to_string()))?;
    Ok(file)
}

struct Playback {
    speed: f64,
    cap: f64,
    paused: bool,
    keys: Decoder,
    tty: Option<Terminal>,
}
impl Playback {
    fn reraise(&mut self, sig: i32) -> io::Result<()> {
        // Drop restores both termios and the inherited signal action.
        self.tty = None;
        bu_sys::process::kill(std::process::id() as i32, sig)?;
        // Continue after SIGCONT or an ignored signal.
        self.tty = Some(Terminal::open_input(InputMode::Cbreak)?);
        Ok(())
    }

    fn wait(&mut self, delay: f64) -> io::Result<()> {
        let mut remaining = delay;
        let mut budget = if self.cap == 0.0 {
            f64::INFINITY
        } else {
            self.cap
        };
        loop {
            let seconds = (remaining / self.speed).min(budget);
            if !self.paused && seconds <= 0.0 {
                return Ok(());
            }
            let duration = if self.paused {
                Duration::MAX
            } else {
                Duration::try_from_secs_f64(seconds)
                    .map_err(|_| io::Error::other("delay out of range"))?
            };
            let Some(tty) = &mut self.tty else {
                let ns = u64::try_from(duration.as_nanos())
                    .map_err(|_| io::Error::other("delay out of range"))?;
                return bu_sys::wait_interval(ns);
            };
            let start = Instant::now();
            let event = self.keys.read(tty, duration)?;
            if !self.paused {
                let elapsed = start.elapsed().as_secs_f64();
                remaining -= elapsed * self.speed;
                budget -= elapsed;
            }
            // Step size and key meanings from scriptreplay(1), KEY BINDINGS.
            match event {
                Input::Key(Key::Byte(b' ')) => self.paused = !self.paused,
                Input::Key(Key::Right) | Input::Timeout => return Ok(()),
                Input::Key(Key::Up) => self.speed += 0.1,
                Input::Key(Key::Down) => self.speed = (self.speed - 0.1).max(0.1),
                Input::Signal(sig) => self.reraise(sig)?,
                // Unlike SIGSTOP, SIGTSTP lets an orphaned group keep running.
                Input::Suspend => self.reraise(bu_sys::signal::SIGTSTP)?,
                Input::Eof => {
                    self.tty = None;
                    self.paused = false;
                }
                _ => (),
            }
        }
    }
}

#[derive(Default)]
struct Logs {
    combined: Option<BufReader<File>>,
    input: Option<BufReader<File>>,
    output: Option<BufReader<File>>,
}
fn split(bytes: &[u8]) -> (&[u8], &[u8]) {
    match bytes.iter().position(u8::is_ascii_whitespace) {
        Some(i) => (&bytes[..i], &bytes[i + 1..]),
        None => (bytes, &[]),
    }
}
fn play(
    path: &OsStr,
    timing: BufReader<File>,
    mut logs: Logs,
    stream: u8,
    cr: &[u8],
    mut clock: Playback,
    summary: bool,
) -> io::Result<()> {
    let mut out = io::stdout().lock();
    let mut buf = [0; 8192];
    let mut delay = 0.0;
    for (index, line) in timing.split(b'\n').enumerate() {
        let line = line?;
        let invalid = |field: &str| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}: line {}: timing file error: invalid {field}",
                    path.to_string_lossy(),
                    index + 1
                ),
            )
        };
        let (first, rest) = split(&line);
        let (kind, time, body) = match first {
            [k @ (b'H' | b'S' | b'I' | b'O')] => {
                let (t, b) = split(rest);
                (*k, t, b)
            }
            _ => (if stream == b'I' { b'I' } else { b'O' }, first, rest),
        };
        let Some(seconds) = decimal(time) else {
            // The reference treats an unrecognized first line as an empty replay.
            if index == 0 && !matches!(first, b"I" | b"O") {
                break;
            }
            return Err(invalid("delay"));
        };
        let mut count = if matches!(kind, b'I' | b'O') {
            std::str::from_utf8(body.trim_ascii())
                .ok()
                .and_then(|n| n.parse::<usize>().ok())
                .ok_or_else(|| invalid("byte count"))?
        } else {
            0
        };
        delay += seconds;
        let show = kind == stream;
        if show && !summary {
            clock.wait(delay)?;
            delay = 0.0;
        }
        if matches!(kind, b'H' | b'S') {
            if show {
                let (label, value) = split(body);
                // Field widths and trailing newline from the Linux captures.
                if kind == b'H' {
                    out.write_all(&b"          "[..10usize.saturating_sub(label.len())])?;
                }
                out.write_all(label)?;
                if kind == b'H' {
                    out.write_all(b":")?;
                }
                out.write_all(b"  ")?;
                out.write_all(value)?;
                out.write_all(b"\n")?;
            }
            continue;
        }
        let separate = if kind == b'I' {
            &mut logs.input
        } else {
            &mut logs.output
        };
        let Some(reader) = logs.combined.as_mut().or(separate.as_mut()) else {
            continue;
        };
        // In a combined file the unselected stream still advances the offset.
        while count > 0 {
            let wanted = count.min(buf.len());
            let n = reader.read(&mut buf[..wanted])?;
            if n == 0 {
                break;
            }
            count -= n;
            if show {
                if cr == b"always" || (cr == b"auto" && kind == b'I') {
                    for b in &mut buf[..n] {
                        if *b == b'\r' {
                            *b = b'\n'
                        }
                    }
                }
                out.write_all(&buf[..n])?;
            }
        }
        if show {
            out.flush()?;
        }
    }
    drop(clock);
    writeln!(out)
}

fn run(argv: impl Iterator<Item = std::ffi::OsString>) -> Result<(), OsString> {
    let args = argv.skip(1).collect::<Vec<_>>();
    let parsed = getopt_native(OPTIONS, &args).map_err(|mut e| {
        e.push("\nTry 'scriptreplay --help' for more information.");
        e
    })?;
    let (mut timing, mut input, mut output, mut combined, mut divisor) =
        (None, None, None, None, None);
    let mut stream = None;
    let mut summary = false;
    let mut cr = b"auto".as_slice();
    let mut cap = 0.0;
    for opt in parsed.options {
        let v = opt.value.unwrap_or_default();
        match opt.name {
            "help" => {
                bu_diag::stdout(|out| writeln!(out, "{HELP}")).map_err(|e| e.to_string())?;
                return Ok(());
            }
            "version" => {
                bu_diag::stdout(|out| {
                    writeln!(out, "{}", bu_diag::version_line("scriptreplay", env!("CARGO_PKG_VERSION")))
                })
                .map_err(|e| e.to_string())?;
                return Ok(());
            }
            "timing" | "log-timing" => timing = Some(v),
            "log-out" | "typescript" => output = Some(v),
            "log-in" => input = Some(v),
            "log-io" => combined = Some(v),
            "divisor" => divisor = Some(v),
            "maxdelay" => {
                cap = decimal(v.as_bytes())
                    .ok_or_else(|| bad("failed to parse maximal delay argument", v))?
            }
            "summary" => summary = true,
            "cr-mode" => match v.as_bytes() {
                b"always" | b"never" | b"auto" => cr = v.as_bytes(),
                _ => return Err(bad("unsupported mode name", v)),
            },
            "stream" => {
                stream = Some(match v.as_bytes() {
                    b"in" => b'I',
                    b"out" => b'O',
                    b"info" => b'H',
                    b"signal" => b'S',
                    _ => return Err(bad("unsupported stream name", v)),
                })
            }
            _ => unreachable!(),
        }
    }
    let mut words = parsed.operands.into_iter();
    let path = timing
        .or_else(|| words.next())
        .ok_or("timing file not specified")?;
    let times = open(path)?;
    if output.is_none() && combined.is_none() {
        output = words.next();
    }
    let positional = words.next();
    if words.next().is_some() {
        return Err(
            "unexpected number of arguments\nTry 'scriptreplay --help' for more information."
                .into(),
        );
    }
    let speed = if let Some(v) = divisor.or(positional) {
        decimal(v.as_bytes())
            .filter(|n| *n > 0.0)
            .ok_or_else(|| bad("failed to parse number", v))?
    } else {
        1.0
    };
    let mut logs = Logs::default();
    if !summary {
        if input.is_none() && output.is_none() && combined.is_none() {
            output = Some(OsStr::new("typescript"))
        }
        logs.combined = combined.map(data).transpose()?;
        logs.input = input.map(data).transpose()?;
        logs.output = output.map(data).transpose()?;
    }
    let kind = if summary {
        b'H'
    } else {
        stream.unwrap_or(
            if input.is_some() && output.is_none() && combined.is_none() {
                b'I'
            } else {
                b'O'
            },
        )
    };
    let tty = if !summary && io::stdin().is_terminal() {
        Some(Terminal::open_input(InputMode::Cbreak).map_err(|e| OsString::from(e.to_string()))?)
    } else {
        None
    };
    play(
        path,
        times,
        logs,
        kind,
        cr,
        Playback {
            speed,
            cap,
            paused: false,
            keys: Decoder::default(),
            tty,
        },
        summary,
    )
    .map_err(|e| e.to_string().into())
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    if let Err(msg) = run(argv) {
        let _ = io::stderr().write_all(&[b"scriptreplay: ", msg.as_bytes(), b"\n"].concat());
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
