//! GNU tar 1.35 §3.8, Checkpoints. Pass archive names to the shell
//! through its environment to keep them separate from command text.
use super::*;
use bu_sys::signal::{sigaction, sigmask, sigprocmask, Sigaction, SignalSet, SIG_BLOCK};
use std::{ffi::OsStr, fs::File, process::Command, time::SystemTime};

pub(super) enum Action {
    Bell,
    Dot,
    Echo(Option<Vec<u8>>),
    Terminal(Vec<u8>),
    Exec(Vec<u8>),
    Pause(u64),
    Wait(i32),
    Totals,
}

static RECEIVED: AtomicU64 = AtomicU64::new(0);

extern "C" fn notify(sig: i32) {
    RECEIVED.fetch_or(sigmask(sig), Ordering::Relaxed);
    request(sig);
}

fn wait(sig: i32) -> Result<()> {
    let old = SignalSet::current()?;
    let mask = sigmask(sig);
    sigprocmask(SIG_BLOCK, Some(&mask), None)?;
    // sigsuspend must unblock the requested signal even when the caller
    // started with it masked.
    let mut unblocked = SignalSet::default();
    #[cfg(any(target_os = "linux", target_os = "breenix"))]
    if let Some(s) = bu_sys::Signal::from_number(sig) {
        unblocked.insert(s);
    }
    #[cfg(not(any(target_os = "linux", target_os = "breenix")))]
    for s in [
        bu_sys::Signal::HUP,
        bu_sys::Signal::INT,
        bu_sys::Signal::QUIT,
        bu_sys::Signal::USR1,
    ] {
        if s.number() == sig {
            unblocked.insert(s);
        }
    }
    let result = loop {
        if RECEIVED.fetch_and(!mask, Ordering::Relaxed) & mask != 0 {
            break Ok(());
        }
        if let Err(e) = old.suspend_without(unblocked) {
            if e.kind() != io::ErrorKind::Interrupted {
                break Err(e);
            }
        }
    };
    old.restore().and(result)
}

fn invalid(value: &[u8], reason: &[u8]) -> io::Error {
    let _ = io::stderr().write_all(&[b"tar: ", value, b": ", reason, b"\n"].concat());
    bad("Error is not recoverable: exiting now")
}

impl Progress {
    pub fn action(&mut self, arg: Vec<u8>) -> Result<()> {
        let mut pair = arg.splitn(2, |&b| b == b'=');
        let key = pair.next().unwrap_or_default();
        let mut value = pair.next().map(<[u8]>::to_vec);
        if let Some(text) = &mut value {
            if key != b"exec" {
                if text.len() >= 2 && matches!(text[0], b'"' | b'\'') && text.first() == text.last()
                {
                    text.pop();
                    text.remove(0);
                }
                names::unquote(text);
            }
        }
        let action = match (key, value) {
            (b"bell", None) => Action::Bell,
            (b"." | b"dot", None) => Action::Dot,
            (b"totals", None) => Action::Totals,
            (b"echo", s) => Action::Echo(s),
            (b"ttyout", Some(s)) => Action::Terminal(s),
            (b"exec", Some(s)) => Action::Exec(s),
            (b"sleep", Some(s)) => {
                Action::Pause(digits(&s, 10).map_err(|_| invalid(&arg, b"not a valid timeout"))?)
            }
            (b"wait", Some(s)) => Action::Wait(Self::signal_number(&s)?),
            _ => return Err(invalid(&arg, b"unknown checkpoint action")),
        };
        self.actions.push(action);
        if self.interval == 0 {
            self.interval = 10;
        }
        Ok(())
    }

    pub(super) fn start_actions(&self) -> Result<()> {
        for action in &self.actions {
            if let Action::Wait(sig) = action {
                sigaction(*sig, Some(&Sigaction::new(notify)), None)?;
            }
        }
        Ok(())
    }

    fn expand(&self, mut text: &[u8], record: u64, writing: bool) -> Result<Vec<u8>> {
        let mut out = vec![];
        let elapsed = self.start.map(|t| t.elapsed()).unwrap_or_default();
        while let Some(i) = text.iter().position(|&b| b == b'%') {
            out.extend_from_slice(&text[..i]);
            text = &text[i + 1..];
            let mut arg = None;
            if text.starts_with(b"{") {
                if let Some(end) = text.iter().position(|&b| b == b'}') {
                    arg = Some(&text[1..end]);
                    text = &text[end + 1..];
                }
            }
            let Some((&code, tail)) = text.split_first() else {
                out.push(b'%');
                break;
            };
            text = tail;
            match code {
                b'u' => write!(out, "{record}")?,
                b's' => out.extend_from_slice(if writing { b"write" } else { b"read" }),
                b'd' => write!(out, "{}", elapsed.as_secs())?,
                b't' | b'c' => {
                    let now = SystemTime::now()
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .map_err(|_| bad("invalid clock"))?;
                    let stamp = bu_time::Timestamp::new(now.as_secs() as i64, now.subsec_nanos())
                        .map_err(|_| bad("invalid time"))?;
                    let zone = bu_time::Zone::load(std::env::var("TZ").ok().as_deref())
                        .unwrap_or_else(|_| bu_time::Zone::utc());
                    let fmt = if code == b'c' {
                        "%Y-%m-%d %H:%M:%S"
                    } else {
                        std::str::from_utf8(arg.unwrap_or(b"%c"))
                            .map_err(|_| bad("invalid checkpoint time format"))?
                    };
                    out.extend(
                        zone.format(stamp, fmt)
                            .map_err(|_| bad("invalid checkpoint time format"))?
                            .bytes(),
                    );
                    if code == b'c' {
                        write!(
                            out,
                            ": {}s, {}: {}",
                            elapsed.as_secs(),
                            if writing { "wrote" } else { "read" },
                            self.transfer()
                        )?;
                        pad_line(&mut out, None)?;
                        out.push(b'\r');
                    }
                }
                b'T' => {
                    let label = arg
                        .and_then(|labels| labels.split(|&b| b == b',').nth(usize::from(writing)));
                    out.extend_from_slice(label.unwrap_or(if writing { b"W" } else { b"R" }));
                    write!(out, ": {}", self.transfer())?;
                }
                b'*' => pad_line(&mut out, arg)?,
                _ => out.extend_from_slice(&[b'%', code]),
            }
            if out.len() > EXT_LIMIT {
                return Err(bad("checkpoint message too large"));
            }
        }
        out.extend_from_slice(text);
        Ok(out)
    }
}

// GNU tar §3.8, %*. Use the conventional 80-column fallback.
fn pad_line(out: &mut Vec<u8>, arg: Option<&[u8]>) -> Result<()> {
    let width = match arg {
        Some(n) => number(digits(n, 10)?)?,
        None => std::env::var("COLUMNS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(80usize),
    };
    if width > EXT_LIMIT {
        return Err(bad("checkpoint width too large"));
    }
    let used = out
        .rsplit(|&b| b == b'\r' || b == b'\n')
        .next()
        .unwrap_or_default()
        .len();
    out.resize(out.len() + width.saturating_sub(used), b' ');
    Ok(())
}

impl Options {
    pub(super) fn checkpoint_actions(&self, record: u64, writing: bool) -> Result<()> {
        let p = &self.progress;
        for action in &p.actions {
            match action {
                Action::Dot => {
                    let mut out = self.messages();
                    out.write_all(b".")?;
                    out.flush()?;
                }
                Action::Echo(None) => {
                    let verb = if writing { "Write" } else { "Read" };
                    writeln!(io::stderr(), "tar: {verb} checkpoint {record}")?;
                }
                Action::Echo(Some(text)) => {
                    let message = p.expand(text, record, writing)?;
                    io::stderr().write_all(&[b"tar: ", &message[..], b"\n"].concat())?;
                }
                Action::Terminal(_) | Action::Bell => {
                    if let Ok(mut tty) = File::options().write(true).open("/dev/tty") {
                        if let Action::Terminal(text) = action {
                            tty.write_all(&p.expand(text, record, writing)?)?;
                        } else {
                            tty.write_all(b"\x07")?;
                        }
                    }
                }
                Action::Exec(cmd) => {
                    self.messages().flush()?;
                    let format = match self.format {
                        Some(Format::Pax) => "posix",
                        Some(Format::Ustar) => "ustar",
                        Some(Format::V7) => "v7",
                        _ => "gnu",
                    };
                    let op = match self.op {
                        tar::DELETE => "--delete".to_owned(),
                        tar::TEST_LABEL => "--test-label".to_owned(),
                        c => format!("-{}", c as char),
                    };
                    Command::new("/bin/sh")
                        .arg("-c")
                        .arg(OsStr::from_bytes(cmd))
                        .env("TAR_VERSION", env!("CARGO_PKG_VERSION"))
                        .env("TAR_ARCHIVE", OsStr::from_bytes(&self.archive))
                        .env(
                            "TAR_BLOCKING_FACTOR",
                            (self.blocking.size / 512).to_string(),
                        )
                        .env("TAR_CHECKPOINT", record.to_string())
                        .env("TAR_SUBCOMMAND", op)
                        .env("TAR_FORMAT", format)
                        .status()?;
                }
                // Only an explicit user-requested sleep=N action pauses tar.
                Action::Pause(seconds) => {
                    std::thread::sleep(std::time::Duration::from_secs(*seconds))
                }
                Action::Wait(sig) => wait(*sig)?,
                Action::Totals => p.print_total(writing)?,
            }
        }
        Ok(())
    }
}
