use crate::{Action, History, Options};
use bu_proc::Proc;
use bu_screen::{Event, InputMode, Screen, Terminal};
use bu_sys::{
    process::{kill, setpriority, Scope},
    signal::{signame, LAST_NAMED, SIGHUP, SIGTERM},
};
use std::{
    io::{self, IsTerminal, Write},
    os::fd::AsFd,
    process::ExitCode,
    time::{Duration, Instant},
};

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
    (SIGHUP..=LAST_NAMED)
        .find(|&n| signame(n).trim_start_matches("SIG").as_bytes() == name)
        .ok_or(io::ErrorKind::InvalidInput.into())
}

fn batch(p: &Proc, o: &Options) -> io::Result<()> {
    let mut history = History::start(p, o, bu_sys::wait_interval)?;
    let mut out = io::stdout().lock();
    let mut count = 0u64;
    loop {
        let mut frame = history.read(p, o)?;
        if count > 0 {
            writeln!(out)?
        }
        // top(1) uses the terminal unless -w overrides it.
        let width = bu_sys::terminal_columns(out.as_fd())
            .filter(|&n| n > 0)
            .unwrap_or(80);
        let (rows, width) = o.dimensions(usize::MAX, width.into());
        for line in frame.lines(o, width).into_iter().take(rows) {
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
    if !io::stdin().is_terminal() {
        return Err(io::Error::other("failed tty get"));
    }
    let mut tty = Terminal::open_in(InputMode::Prompt)?;
    o.monitor_pid = std::process::id().try_into().ok();
    let redirected = !io::stdout().is_terminal();
    let mut screen = Screen::primary(io::stdout().lock(), false);
    let mut history = History::start(p, &o, bu_sys::wait_interval)?;
    let mut count = 0u64;
    let mut message: Option<Vec<u8>> = None;
    loop {
        let mut frame = history.read(p, &o)?;
        count += 1;
        let start = Instant::now();
        loop {
            let (rows, columns) = tty.window();
            let (height, width) = o.dimensions(rows, columns);
            let mut lines = frame.screen(&mut o, width, height);
            o.first = frame.first();
            if o.help_page {
                lines = HELP
                    .lines()
                    .chain(INTERACTIVE.lines())
                    .map(|s| crate::clip(s.as_bytes(), width))
                    .collect();
                if o.secure || o.readonly {
                    lines.insert(0, b"Read-only process controls".to_vec());
                }
            }
            let prompt = o.prompt();
            if let Some(text) = prompt.as_ref().or(message.as_ref()) {
                let index = lines
                    .iter()
                    .position(Vec::is_empty)
                    .unwrap_or(lines.len() - 1)
                    .min(height - 1);
                lines[index] = if prompt.is_some() {
                    crate::clip(text, width)
                } else {
                    text.clone()
                };
            }
            // Cursor moves alone don't separate rows for a pipe or file.
            if redirected {
                for line in &mut lines {
                    line.push(b'\n');
                }
            }
            screen.draw(height, width, &lines, prompt.is_some())?;
            if o.frames.map(u64::from) == Some(count) {
                return Ok(());
            }
            // The escape byte also introduces cursor-key sequences. Poll for
            // a queued continuation before treating it as menu cancellation.
            let timeout = if o.pending_escape() {
                Duration::ZERO
            } else if o.paused() {
                Duration::MAX
            } else {
                o.delay.saturating_sub(start.elapsed())
            };
            match tty.wait(timeout)? {
                Event::Signal(_) | Event::Eof => return Ok(()),
                Event::Suspend => screen.suspend(&tty, prompt.is_some())?,
                Event::Resize => screen.invalidate(),
                Event::Timeout if o.pending_escape() => o.cancel_menu(),
                Event::Timeout | Event::Key(b' ' | b'\n' | b'\r') if !o.paused() => break,
                Event::Timeout => continue,
                Event::Key(key) => {
                    message = None;
                    let result = match o.key(key) {
                        None => continue,
                        Some(Action::Save) => {
                            let info = match o.save() {
                                Ok(()) => b"Settings saved".to_vec(),
                                Err(e) => e.to_string().into_bytes(),
                            };
                            message = Some(o.message(info, width));
                            continue;
                        }
                        Some(Action::Quit) => return Ok(()),
                        Some(Action::Refresh) => break,
                        Some(Action::Resample) => {
                            history.resample(p, &o, bu_sys::wait_interval)?;
                            break;
                        }
                        Some(Action::Nice(..) | Action::Kill(..)) if o.readonly => {
                            Err(io::ErrorKind::PermissionDenied.into())
                        }
                        Some(Action::Nice(pid, n)) => setpriority(Scope::Process, pid, n),
                        Some(Action::Kill(pid, raw)) => signal(&raw).and_then(|n| kill(pid, n)),
                        Some(Action::Invalid) => Err(io::ErrorKind::InvalidInput.into()),
                    };
                    match result {
                        Ok(()) => break,
                        Err(e) => message = Some(o.message(e.to_string().into_bytes(), width)),
                    }
                }
            }
        }
    }
}

const INTERACTIVE: &str = "A split, a/w cycle, g select, G rename, -/_ visibility, + reset all
  W save, Z palette, X width, B bold, Y inspect, F focus tree
  Ctrl-K command, Ctrl-N environment, Ctrl-U groups, Ctrl-L log, Ctrl-O filters
  4 adjacent, ! combine, ^ cores, 5 hybrid, Ctrl-E time, Tab panel item";

const HELP: &str = "Usage: top [-AbcHhiOSsV1] [-d seconds] [-n frames] [-w[columns]]
           [-E kmgtpe] [-e kmgtp] [-o [+|-]field] [-p PID,... | -u user | -U user]
  -A   use built-in defaults alone     -b   print snapshots
  -c   show arguments                  -H   list threads
  -i   hide idle tasks                 -1   split CPU totals by core
  -E   set summary memory units        -e   set task memory units
  -O   list fields                     -o   sort by field
  -S   include reaped child time       -s   block signal, nice and delay changes
  -u   match effective user            -U   match any user ID (! excludes)
  -V   print version                   -h   show help
Keys: P CPU, M memory, N PID, T time, R reverse, < > change sort, q quit
  1 c H i S E e toggle corresponding options, I divide CPU by core count
  l t m change summaries, n limit tasks, = reset filters, u U filter
  k signal, r nice, d/s delay, space refresh, h help
  f fields, x sort highlight, J/j alignment, 0 hide zeros, y/b/z row styles
  V tree, v fold, o/O filters, L locate, & next, arrows scroll, C position
Nice values are recorded without changing scheduling weights.";

// Breenix generate_cpuinfo on x86 reports the logical index as core id.
// As in lscpu, decode the SMT shift from CPUID (Intel SDM 2A, leaf 0BH).
#[cfg(target_arch = "x86_64")]
fn apic_shift() -> Option<u32> {
    if bu_sys::cpu::cpuid(0, 0).eax < 0x0b {
        return None;
    }
    let r = bu_sys::cpu::cpuid(0x0b, 0);
    ((r.ecx >> 8) & 0xff == 1 && r.ebx & 0xffff != 0).then_some(r.eax & 31)
}

pub(crate) fn run(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    // A reader such as head closing the pipe ends top successfully.
    if let Err(e) = bu_sys::ignore_sigpipe() {
        eprintln!("top: {e}");
        return ExitCode::FAILURE;
    }
    let args = argv.skip(1).collect::<Vec<_>>();
    let words = args
        .iter()
        .map(|s| s.as_encoded_bytes())
        .collect::<Vec<_>>();
    let result = Options::startup(&words, bu_sys::user_ids().1 == 0).and_then(|mut o| {
        let snapshots = std::env::var_os("BREENIX_TOP_SNAPSHOTS").map(std::path::PathBuf::from);
        let p = Proc::new(snapshots.as_deref().unwrap_or(std::path::Path::new("/")));
        let output = if o.help {
            writeln!(io::stdout(), "{HELP}")
        } else if o.list {
            writeln!(io::stdout(), "{}", crate::FIELDS.replace(' ', "\n"))
        } else if o.version {
            writeln!(
                io::stdout(),
                "{}",
                bu_diag::version_line("top", env!("CARGO_PKG_VERSION"))
            )
        } else {
            if let Some(root) = snapshots {
                o.replay(&root).map_err(|e| e.to_string().into_bytes())?;
            }
            #[cfg(target_arch = "x86_64")]
            if !o.readonly {
                o.smt_shift = apic_shift();
            }
            if o.batch {
                batch(&p, &o)
            } else {
                interactive(&p, o)
            }
        };
        match output {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            result => result.map_err(|e| e.to_string().into_bytes()),
        }
    });
    if let Err(e) = result {
        let _ = io::stderr().write_all(&[b"top: ".as_slice(), &e, b"\n"].concat());
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
