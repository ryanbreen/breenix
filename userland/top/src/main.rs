use bu_proc::Proc;
use bu_screen::{Event, Screen, Terminal};
use bu_sys::{
    process::{kill, setpriority, Scope},
    signals::{signame, SIGHUP, SIGSYS, SIGTERM},
};
use std::{
    io::{self, IsTerminal, Write},
    os::fd::AsFd,
    process::ExitCode,
    time::{Duration, Instant},
};
use top::{Action, History, Options};

fn signal(raw: &[u8]) -> io::Result<i32> {
    if raw.is_empty() {
        return Ok(SIGTERM);
    }
    // signal(7) names and Linux signal numbers through SIGRTMAX.
    if let Some(n) = std::str::from_utf8(raw)
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|n| (1..=64).contains(n))
    {
        return Ok(n);
    }
    let name = raw.to_ascii_uppercase();
    let name = name.strip_prefix(b"SIG").unwrap_or(&name);
    (SIGHUP..=SIGSYS)
        .find(|&n| signame(n).trim_start_matches("SIG").as_bytes() == name)
        .ok_or(io::ErrorKind::InvalidInput.into())
}

fn batch(p: &Proc, o: &Options) -> io::Result<()> {
    // top(1) batch fallback width, same as bu-screen's PTY default.
    let columns = std::env::var("COLUMNS")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&n| n > 0);
    let mut history = History::start(p, o, bu_sys::wait_interval)?;
    let mut out = io::stdout().lock();
    let mut count = 0u64;
    loop {
        let mut frame = history.read(p, o)?;
        if count > 0 {
            writeln!(out)?
        }
        let width = columns
            .or_else(|| bu_sys::terminal_columns(out.as_fd()).filter(|&n| n > 0))
            .unwrap_or(80);
        for line in frame.lines(o, width.into()) {
            out.write_all(&line)?;
            writeln!(out)?;
        }
        out.flush()?;
        count += 1;
        if o.frames.map(u64::from) == Some(count) {
            return Ok(());
        }
        if !o.delay.is_zero() {
            bu_sys::wait_interval(o.delay.as_nanos() as u64)?
        }
    }
}

fn interactive(p: &Proc, mut o: Options) -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other("failed tty get"));
    }
    let mut tty = Terminal::open()?;
    o.monitor_pid = std::process::id().try_into().ok();
    let mut screen = Screen::new(io::stdout().lock(), false)?;
    let mut history = History::start(p, &o, bu_sys::wait_interval)?;
    let mut count = 0u64;
    let mut message: Option<Vec<u8>> = None;
    loop {
        let mut frame = history.read(p, &o)?;
        count += 1;
        let start = Instant::now();
        loop {
            let (height, width) = tty.size();
            let mut lines = frame.lines(&o, width);
            o.first = frame.first();
            let prompt = o.prompt();
            if let Some(text) = prompt.as_ref().or(message.as_ref()) {
                lines.truncate(height - 1);
                lines.push(top::clip(text, width));
            }
            screen.draw(height, width, &lines, prompt.is_some())?;
            if o.frames.map(u64::from) == Some(count) {
                return Ok(());
            }
            let timeout = if prompt.is_some() {
                Duration::MAX
            } else {
                o.delay.saturating_sub(start.elapsed())
            };
            match tty.wait(timeout)? {
                Event::Signal(_) | Event::Eof => return Ok(()),
                Event::Suspend => screen.suspend(&tty, prompt.is_some())?,
                Event::Resize => screen.invalidate(),
                Event::Timeout | Event::Key(b' ') if prompt.is_none() => break,
                Event::Timeout => continue,
                Event::Key(key) => {
                    message = None;
                    let result = match o.key(key) {
                        None => continue,
                        Some(Action::Quit) => return Ok(()),
                        Some(Action::Nice(pid, n)) => setpriority(Scope::Process, pid, n),
                        Some(Action::Kill(pid, raw)) => signal(&raw).and_then(|n| kill(pid, n)),
                        Some(Action::Invalid) => Err(io::ErrorKind::InvalidInput.into()),
                    };
                    match result {
                        Ok(()) => break,
                        Err(e) => message = Some(e.to_string().into_bytes()),
                    }
                }
            }
        }
    }
}

fn main() -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("top: {e}");
        return ExitCode::FAILURE;
    }
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let words = args
        .iter()
        .map(|s| s.as_encoded_bytes())
        .collect::<Vec<_>>();
    let p = Proc::new("/");
    let result = top::parse(&words).and_then(|o| {
        if o.help {
            writeln!(
                io::stdout(),
                "Usage: top [-bH] [-n frames] [-d seconds] [-p PID,...] [-o [+|-]field]
Show tasks by CPU use. -b prints snapshots, -H lists threads.
Keys: P CPU, M memory, 1 per CPU, c arguments, k signal, r nice, q quit.
Nice values are recorded but do not yet affect scheduling."
            )
        } else if o.batch {
            batch(&p, &o)
        } else {
            interactive(&p, o)
        }
        .map_err(|e| e.to_string().into_bytes())
    });
    if let Err(e) = result {
        let _ = io::stderr().write_all(&[b"top: ".as_slice(), &e, b"\n"].concat());
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
