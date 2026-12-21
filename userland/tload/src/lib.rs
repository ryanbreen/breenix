//! tload(1). Keep samples in load units so resizing can rescale the history.
#![forbid(unsafe_code)]
#[cfg(not(target_os = "breenix"))]
use bu_sys::load_averages;
use std::{
    collections::VecDeque,
    ffi::OsString,
    io::{self, Write},
    os::fd::AsFd,
    process::ExitCode,
};
#[cfg(target_os = "breenix")]
fn load_averages() -> io::Result<[f64; 3]> {
    let data = std::fs::read("/proc/loadavg")?;
    let mut words = data
        .split(u8::is_ascii_whitespace)
        .filter(|w| !w.is_empty());
    let mut a = [0.; 3];
    for n in &mut a {
        *n = words
            .next()
            .and_then(|s| std::str::from_utf8(s).ok()?.parse::<f64>().ok())
            .filter(|x| x.is_finite() && *x >= 0.)
            .ok_or_else(|| io::Error::other("invalid load averages"))?
    }
    Ok(a)
}
fn graph(output: impl Write + AsFd, delay: u32, scale: Option<usize>) -> io::Result<()> {
    let mut samples = VecDeque::new();
    let fd = output.as_fd().try_clone_to_owned()?;
    let mut display = bu_screen::Screen::primary(output, false);
    loop {
        let size = bu_sys::terminal::window_size(fd.as_fd()).unwrap_or_default();
        let rows = match size.ws_row {
            0 => 24,
            n => usize::from(n),
        };
        let cols = match size.ws_col {
            0 => 80,
            n => usize::from(n),
        };
        if rows * cols > 4_194_304 {
            return Err(io::Error::other("terminal too large"));
        }
        let [now, five, fifteen] = load_averages()?;
        samples.push_back(now);
        samples.drain(..samples.len().saturating_sub(cols));
        let peak = samples.iter().copied().fold(1., f64::max);
        let tick = scale.unwrap_or_else(|| ((rows - 1) as f64 / peak).max(1.) as usize);
        let mut lines = vec![vec![b' '; cols]; rows];
        for (x, &n) in samples.iter().enumerate() {
            let height = (n * tick as f64).round() as usize;
            for (i, line) in lines.iter_mut().rev().enumerate() {
                line[x] = match ((i + 1) % tick == 0, i < height) {
                    (true, true) => b'=',
                    (true, false) => b'-',
                    (false, true) => b'*',
                    _ => b' ',
                };
            }
        }
        let label = format!(" {now:.2}, {five:.2}, {fifteen:.2}");
        for (b, c) in lines[0].iter_mut().zip(label.bytes()) {
            *b = c
        }
        display.draw(rows, cols, &lines, false)?;
        bu_sys::wait_interval(u64::from(delay) * 1_000_000_000)?;
    }
}
fn run(argv: impl Iterator<Item = OsString>) -> io::Result<()> {
    let (mut scale, mut delay, mut path) = (None, 5, None);
    let mut args = argv.skip(1);
    let bad = || io::Error::other("expected a positive scale or delay and at most one terminal");
    while let Some(a) = args.next() {
        let s = a.as_encoded_bytes();
        match s {
            b"-h" | b"--help" => {
                println!("Usage: tload [-s SCALE] [-d SECONDS] [TTY]\nGraph recent load with SCALE rows per unit. Refresh every five seconds by default.");
                return Ok(());
            }
            b"-V" | b"--version" => {
                println!(
                    "{}",
                    bu_diag::version_line("tload", env!("CARGO_PKG_VERSION"))
                );
                return Ok(());
            }
            b"--" => {
                if path.is_none() {
                    path = args.next()
                }
                if args.next().is_some() {
                    return Err(bad());
                }
                break;
            }
            [b'-', ..] => {
                let (opt, v) = [b"--scale".as_slice(), b"--delay", b"-s", b"-d"]
                    .into_iter()
                    .find_map(|opt| Some((opt, s.strip_prefix(opt)?)))
                    .ok_or_else(bad)?;
                let next;
                let value = if v.is_empty() {
                    next = args.next().ok_or_else(bad)?;
                    next.to_str()
                } else {
                    std::str::from_utf8(if opt.len() > 2 {
                        v.strip_prefix(b"=").ok_or_else(bad)?
                    } else {
                        v
                    })
                    .ok()
                };
                let n = match value.map(|t| (t, t.parse::<u32>())) {
                    Some((_, Ok(n))) if n > 0 => n,
                    Some((t, Err(_))) => {
                        return Err(io::Error::other(format!("failed to parse argument: '{t}'")))
                    }
                    _ => return Err(bad()),
                };
                if opt == b"-d" || opt == b"--delay" {
                    delay = n
                } else {
                    scale = Some(n as usize)
                }
            }
            _ if path.is_none() => path = Some(a),
            _ => return Err(bad()),
        }
    }
    match path {
        Some(path) => graph(
            std::fs::File::options().write(true).open(path)?,
            delay,
            scale,
        ),
        None => graph(io::stdout().lock(), delay, scale),
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tload: {e}");
            ExitCode::FAILURE
        }
    }
}
