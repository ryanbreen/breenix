//! Daily mode from procps-ng top(1), sections 1, 2 and 4.
mod frame;
pub use frame::{clip, Frame, History};
use std::time::Duration;

#[derive(Default)]
pub struct Options {
    pub batch: bool,
    pub threads: bool,
    pub frames: Option<u32>,
    pub delay: Duration,
    pub help: bool,
    pids: Vec<u32>,
    order: Vec<u8>,
    ascending: bool,
    cores: bool,
    args: bool,
    input: Vec<u8>,
    prompt: Option<Prompt>,
    pub first: Option<i32>,
    /// The terminal owner supplies its PID because PID 0 selects self in
    /// top(1) but selects the process group in kill(2).
    pub monitor_pid: Option<i32>,
}
#[derive(Clone, Copy)]
enum Prompt {
    Target(bool),
    Signal(i32),
    Nice(u32),
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Quit,
    Kill(i32, Vec<u8>),
    Nice(u32, i32),
    Invalid,
}

fn number<T: std::str::FromStr>(v: &[u8]) -> Option<T> {
    std::str::from_utf8(v).ok()?.parse().ok()
}

// Error wording from suite/golden/ORACLE (procps). Keep offending bytes intact.
fn bad(label: &[u8], v: &[u8]) -> Vec<u8> {
    [label, b" '", v, b"'"].concat()
}

pub fn parse(args: &[&[u8]]) -> Result<Options, Vec<u8>> {
    // top(1) defaults, sort direction and maximum monitored PID count.
    let mut o = Options {
        delay: Duration::from_secs(3),
        order: b"%CPU".to_vec(),
        ..Options::default()
    };
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        let mut rest = arg
            .strip_prefix(b"-")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad(b"unexpected argument", arg))?;
        while let Some((&key, tail)) = rest.split_first() {
            let mut key = key;
            rest = tail;
            let mut attached = None;
            if key == b'-' {
                let mut pair = tail.splitn(2, |c| *c == b'=');
                let name = pair.next().unwrap();
                // Minimum prefixes also disambiguate deferred options such as
                // --idle-processes, --secure-mode and --single-cpu.
                key = [
                    ("batch-mode", 1, b'b'),
                    ("threads-show", 1, b'H'),
                    ("delay", 1, b'd'),
                    ("pid", 1, b'p'),
                    ("iterations", 2, b'n'),
                    ("sort-override", 2, b'o'),
                    ("help", 1, b'h'),
                ]
                .into_iter()
                .find(|(long, min, _)| name.len() >= *min && long.as_bytes().starts_with(name))
                .map(|(_, _, short)| short)
                .ok_or_else(|| bad(b"unknown option", arg))?;
                attached = pair.next();
                rest = b"";
            }
            match key {
                b'b' | b'H' | b'h' if attached.is_none() => {
                    match key {
                        b'b' => o.batch = true,
                        b'H' => o.threads = true,
                        _ => o.help = true,
                    }
                    continue;
                }
                b'n' | b'd' | b'p' | b'o' => (),
                _ => return Err(bad(b"unknown option", arg)),
            }
            let v = attached
                .or_else(|| {
                    if rest.is_empty() {
                        args.next()
                    } else {
                        Some(rest)
                    }
                })
                .ok_or_else(|| bad(b"missing value for", arg))?;
            rest = b"";
            match key {
                b'n' => {
                    o.frames = Some(
                        number::<i32>(v)
                            .filter(|&n| n > 0)
                            .ok_or_else(|| bad(b"bad iterations argument", v))?
                            as u32,
                    )
                }
                b'd' => {
                    o.delay = number::<f64>(v)
                        .and_then(|s| Duration::try_from_secs_f64(s).ok())
                        .filter(|d| d.as_nanos() <= i64::MAX as u128)
                        .ok_or_else(|| bad(b"bad delay interval", v))?
                }
                b'p' => {
                    for raw in v.split(|b| *b == b',') {
                        if o.pids.len() == 20 {
                            return Err(b"pid limit (20) exceeded".to_vec());
                        }
                        let pid = number::<u32>(raw)
                            .filter(|&id| id <= i32::MAX as u32)
                            .ok_or_else(|| bad(b"bad pid", raw))?;
                        o.pids.push(if pid == 0 { std::process::id() } else { pid });
                    }
                }
                _ => {
                    o.ascending = v.starts_with(b"-");
                    o.order = v
                        .strip_prefix(b"-")
                        .or_else(|| v.strip_prefix(b"+"))
                        .unwrap_or(v)
                        .to_ascii_uppercase();
                    if !matches!(
                        &o.order[..],
                        b"%CPU"
                            | b"%MEM"
                            | b"PID"
                            | b"PPID"
                            | b"USER"
                            | b"UID"
                            | b"PR"
                            | b"NI"
                            | b"VIRT"
                            | b"RES"
                            | b"SHR"
                            | b"S"
                            | b"TIME"
                            | b"TIME+"
                            | b"COMMAND"
                            | b"P"
                            | b"NTH"
                            | b"PGRP"
                            | b"SID"
                            | b"TTY"
                            | b"TPGID"
                            | b"TGID"
                            | b"NMIN"
                            | b"NMAJ"
                            | b"VMN"
                            | b"VMJ"
                            | b"CLS"
                            | b"GID"
                            | b"RUID"
                            | b"SUID"
                            | b"RUSER"
                            | b"SUSER"
                            | b"CODE"
                            | b"RSLK"
                            | b"NFD"
                            | b"GROUP"
                            | b"SUPGRPS"
                            | b"SUPGIDS"
                            | b"EXE"
                            | b"STARTED"
                            | b"ELAPSED"
                            | b"%CUU"
                            | b"%CUC"
                    ) {
                        let known = "AGID AGNI CGNAME CGROUPS DATA ENVIRON FLAGS LOGID LXC NU OOMA OOMS PSS PSAN PSFD PSSH RSS RSAN RSFD RSSH SWAP USED USS WCHAN IOR IOROP IOW IOWOP NDRT NSCGROUP NSIPC NSMNT NSNET NSPID NSTIME NSUSER NSUTS";
                        if known
                            .split_ascii_whitespace()
                            .any(|key| key.as_bytes() == o.order)
                        {
                            return Err(bad(b"unsupported field name", v));
                        }
                        return Err(bad(b"unrecognized field name", v));
                    }
                }
            }
        }
    }
    Ok(o)
}

impl Options {
    pub fn prompt(&self) -> Option<Vec<u8>> {
        let label = match self.prompt? {
            Prompt::Target(kill) => format!(
                "{} PID {}: ",
                if kill { "Kill" } else { "Renice" },
                self.first.map(|id| format!("[{id}]")).unwrap_or_default()
            ),
            Prompt::Signal(pid) => format!("Signal for {pid} [TERM]: "),
            Prompt::Nice(pid) => format!("Nice for {pid}: "),
        };
        Some([label.as_bytes(), &self.input].concat())
    }
    pub fn key(&mut self, key: u8) -> Option<Action> {
        if let Some(prompt) = self.prompt {
            // ASCII ESC, BS and DEL, plus terminal line endings.
            match key {
                27 => {
                    self.prompt = None;
                    self.input.clear();
                }
                8 | 127 => {
                    self.input.pop();
                }
                b'\r' | b'\n' => {
                    let raw = std::mem::take(&mut self.input);
                    self.prompt = None;
                    match prompt {
                        Prompt::Target(kill) => {
                            let pid = if raw.is_empty() {
                                self.first
                            } else {
                                match number::<i32>(&raw)? {
                                    0 => self.monitor_pid,
                                    n if n < 0 => self.first,
                                    n => Some(n),
                                }
                            };
                            if let Some(id) = pid.filter(|&id| id > 0) {
                                self.prompt = Some(if kill {
                                    Prompt::Signal(id)
                                } else {
                                    Prompt::Nice(id as u32)
                                });
                            }
                        }
                        Prompt::Signal(_) if raw == b"0" => return None,
                        Prompt::Signal(pid) => return Some(Action::Kill(pid, raw)),
                        Prompt::Nice(pid) => {
                            // top(1) cancels on empty input. Range per getpriority(2).
                            if raw.is_empty() {
                                return None;
                            }
                            let value = number(&raw);
                            return Some(match value.filter(|n| (-20..=19).contains(n)) {
                                Some(n) => Action::Nice(pid, n),
                                None => Action::Invalid,
                            });
                        }
                    }
                }
                c if c.is_ascii_graphic() && self.input.len() < 32 => self.input.push(c),
                _ => (),
            }
            return None;
        }
        match key {
            b'q' | 3 => return Some(Action::Quit),
            b'P' | b'M' => {
                self.order = if key == b'P' { b"%CPU" } else { b"%MEM" }.to_vec();
                self.ascending = false;
            }
            b'1' => self.cores = !self.cores,
            b'c' => self.args = !self.args,
            b'k' | b'r' => self.prompt = Some(Prompt::Target(key == b'k')),
            _ => (),
        }
        None
    }
}

#[cfg(test)]
mod tests;
