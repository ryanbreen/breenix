//! watch(1). Keep command execution, visible cells and terminal state separate.
#![forbid(unsafe_code)]
mod display;
mod options;
#[cfg(test)]
mod tests;
use bu_screen::{Event, InputMode, Screen, Terminal};
use display::Display;
use options::Options;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn execute(
    terminal: &Terminal,
    screen: &mut Screen<impl Write>,
    words: &[&OsStr],
    shell: &OsStr,
    direct: bool,
    (rows, cols): (usize, usize),
) -> io::Result<(Vec<u8>, bool)> {
    let mut cmd = if direct {
        let mut c = Command::new(words[0]);
        c.args(&words[1..]);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(shell);
        c
    };
    // One pipe keeps the byte order of writes across both descriptors.
    let (mut reader, writer) = io::pipe()?;
    let mut child = cmd
        .env("LINES", rows.to_string())
        .env("COLUMNS", cols.to_string())
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .spawn()?;
    drop(cmd);
    let mut data = Vec::new();
    // Allow room for UTF-8 and styling, then drain without retaining the
    // tail. Closing the pipe early would change the command's exit status.
    let limit = (rows * cols * 32).max(65536);
    let mut chunk = [0; 8192];
    let mut eof = false;
    loop {
        if terminal.stopping() {
            let _ = child.kill();
            child.wait()?;
            return Ok((data, false));
        }
        if terminal.suspend_requested() {
            screen.suspend(terminal, false)?;
        }
        if eof {
            if let Some(status) = child.try_wait()? {
                return Ok((data, !status.success()));
            }
            std::thread::sleep(Duration::from_millis(10));
            continue;
        }
        if !terminal.readable(&reader)? {
            continue;
        }
        match reader.read(&mut chunk) {
            Ok(0) => eof = true,
            Ok(n) => data.extend_from_slice(&chunk[..n.min(limit - data.len())]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn title(command: &OsStr, interval: Duration, cols: usize) -> Vec<u8> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let zone = bu_time::Zone::load(std::env::var("TZ").ok().as_deref())
        .unwrap_or_else(|_| bu_time::Zone::utc());
    let stamp = bu_time::Timestamp::new(now.as_secs() as i64, 0)
        .and_then(|time| zone.format(time, "%a %b %e %T %Y"))
        .unwrap_or_default();
    let host = bu_sys::system_fields()
        .ok()
        .map(|fields| {
            fields[1]
                .to_string_lossy()
                .chars()
                .filter(|c| c.is_ascii_graphic())
                .collect::<String>()
        })
        .unwrap_or_default();
    let right = if !host.is_empty() && host.len() + 2 + stamp.len() <= cols {
        format!("{host}: {stamp}")
    } else {
        stamp
    };
    if right.len() >= cols {
        return right.as_bytes()[..cols].to_vec();
    }
    let available = cols.saturating_sub(right.len() + 2);
    let mut text = format!("Every {:.1}s: ", interval.as_secs_f64()).into_bytes();
    text.extend_from_slice(command.as_bytes());
    let truncated = bu_locale::units(&text)
        .filter(|(c, _)| !c.is_control())
        .map(|(c, _)| bu_locale::wcwidth(c).max(0) as usize)
        .sum::<usize>()
        > available;
    let limit = if truncated {
        available.saturating_sub(3)
    } else {
        available
    };
    let mut width = 0;
    let mut line = Vec::new();
    for (c, bytes) in bu_locale::units(&text) {
        if c.is_control() {
            continue;
        }
        let n = bu_locale::wcwidth(c).max(0) as usize;
        if width + n > limit {
            break;
        }
        width += n;
        line.extend_from_slice(bytes);
    }
    if truncated && available >= 3 {
        line.extend_from_slice(b"...");
        width += 3;
    }
    line.extend(std::iter::repeat_n(b' ', cols - width - right.len()));
    line.extend_from_slice(right.as_bytes());
    line
}

fn run(opts: Options, words: &[&OsStr]) -> io::Result<u8> {
    let shell = words.join(OsStr::new(" "));
    let mut terminal = Terminal::open_in(InputMode::Cbreak)?;
    let mut screen = Screen::new(io::stdout().lock(), !opts.no_color)?;
    let mut display = Display::default();
    let mut stable = 0;
    let mut baseline = false;
    let signal = 'running: loop {
        let (rows, cols) = terminal.size();
        let start = Instant::now();
        let (data, failed) = execute(
            &terminal,
            &mut screen,
            words,
            &shell,
            opts.exec,
            (rows, cols),
        )?;
        if let Some(sig) = terminal.take_signal() {
            break sig;
        }
        let deadline = if opts.precise { start } else { Instant::now() } + opts.interval;
        let header = if opts.no_title { 0 } else { 2.min(rows) };
        let (mut lines, changed) = display.update(&data, rows - header, cols, &opts);
        if header > 0 {
            lines.insert(0, title(&shell, opts.interval, cols));
            if header == 2 {
                lines.insert(1, Vec::new());
            }
        }
        if failed && opts.beep {
            screen.bell();
        }
        let prompt = failed && opts.errexit;
        if prompt {
            // Pinned procps 4.0.4 prompt and status from suite/golden/error.
            let message = b"command exit with a non-zero status, press a key to exit";
            lines.resize(rows, Vec::new());
            lines[rows - 1] = message[..cols.min(message.len())].to_vec();
        }
        screen.draw(rows, cols, &lines, prompt)?;
        if baseline && !changed {
            stable += 1;
        } else {
            stable = 0;
        }
        baseline = true;
        if !prompt && ((opts.change && changed) || opts.equal == Some(stable)) {
            return Ok(0);
        }
        loop {
            let remaining = if prompt {
                Duration::MAX
            } else {
                deadline.saturating_duration_since(Instant::now())
            };
            match terminal.wait(remaining)? {
                Event::Signal(sig) => break 'running sig,
                Event::Key(_) | Event::Eof if prompt => return Ok(8),
                Event::Key(b'q' | 3) => return Ok(0),
                Event::Key(b' ') | Event::Timeout => break,
                Event::Suspend => screen.suspend(&terminal, prompt)?,
                Event::Resize => {
                    screen.invalidate();
                    if terminal.size() == (rows, cols) {
                        screen.draw(rows, cols, &lines, prompt)?;
                    }
                    if prompt {
                        continue;
                    }
                    display = Display::default();
                    baseline = false;
                    if !opts.no_rerun {
                        break;
                    }
                }
                _ => {}
            }
        }
    };
    // The reference exits successfully for INT and TERM, but the shell
    // sees SIGQUIT for the quit key. Release both guards before re-raising.
    if signal == bu_sys::signal::SIGQUIT {
        drop(screen);
        drop(terminal);
        bu_sys::process::kill(std::process::id() as i32, signal)?;
    }
    Ok(0)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    match options::parse(&args) {
        Ok(None) => ExitCode::SUCCESS,
        Err(message) => {
            let _ = io::stderr().write_all(&[&b"watch: "[..], message.as_bytes(), b"\n"].concat());
            ExitCode::FAILURE
        }
        Ok(Some((opts, words))) => match run(opts, &words) {
            Ok(n) => ExitCode::from(n),
            Err(e) => {
                eprintln!("watch: {e}");
                ExitCode::from(2)
            }
        },
    }
}
