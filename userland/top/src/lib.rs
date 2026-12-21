//! Task monitor from top(1), sections 1 through 6.
mod config;
mod fields;
mod frame;
mod inspect;
mod run;
mod topology;
mod window;
pub use frame::{clip, Frame, History};
pub use run::main;
use inspect::Inspect;
use std::time::Duration;
use window::{field, Window};

#[derive(Default)]
pub struct Options {
    pub batch: bool,
    pub smt_shift: Option<u32>,
    pub threads: bool,
    pub frames: Option<u32>,
    pub delay: Duration,
    pub help: bool,
    pub version: bool,
    pub list: bool,
    pub secure: bool,
    pub width: Option<usize>,
    summary_scale: usize,
    task_scale: usize,
    solaris: bool,
    task_time: usize,
    extra_width: i32,
    pub field_cursor: Option<usize>,
    moving: bool,
    windows: [Window; 4],
    current: usize,
    alternate: bool,
    palette: Option<window::Palette>,
    panel: Option<u8>,
    element: usize,
    messages: Vec<Vec<u8>>,
    inspect: Option<Inspect>,
    entries: Vec<Vec<u8>>,
    path: Option<std::path::PathBuf>,
    page: usize,
    parameter: u8,
    pub help_page: bool,
    pub readonly: bool,
    escape: bool,
    sequence: bool,
    self_indices: Vec<usize>,
    pids: Vec<u32>,
    input: Vec<u8>,
    prompt: Option<Prompt>,
    pub first: Option<i32>,
    /// The terminal owner supplies its PID because PID 0 selects self in
    /// top(1) but selects the process group in kill(2).
    pub monitor_pid: Option<i32>,
}
#[derive(Clone, Copy)]
enum Prompt {
    Window,
    Rename,
    Extra,
    Inspect,
    Find,
    Target(bool),
    User(bool),
    Delay,
    Limit,
    Locate,
    Other(bool),
    Signal(i32),
    Nice(u32),
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Save,
    Quit,
    Refresh,
    Resample,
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

// top(1) sections 1 and 3. Spelling and listing order from bcapture
// --linux top -O (procps 4.0.4). Keep field names case sensitive.
pub const FIELDS: &str = "PID PPID UID USER RUID RUSER SUID SUSER GID GROUP PGRP TTY TPGID SID PR NI nTH P %CPU TIME TIME+ %MEM VIRT SWAP RES CODE DATA SHR nMaj nMin nDRT S COMMAND WCHAN Flags CGROUPS SUPGIDS SUPGRPS TGID OOMa OOMs ENVIRON vMj vMn USED nsIPC nsMNT nsNET nsPID nsUSER nsUTS LXC RSan RSfd RSlk RSsh CGNAME NU LOGID EXE RSS PSS PSan PSfd PSsh USS ioR ioRop ioW ioWop AGID AGNI STARTED ELAPSED %CUU %CUC nsCGROUP nsTIME";
const UNAVAILABLE: &str = "Docker WCHAN CGROUPS OOMa OOMs nsIPC nsMNT nsNET nsPID nsUSER nsUTS LXC CGNAME NU LOGID AGID AGNI nsCGROUP nsTIME";
// top(1) section 5. Keep filters attached to names across field moves.
struct Predicate {
    name: &'static str,
    test: u8,
    value: Vec<u8>,
    exact: bool,
    invert: bool,
}
impl Predicate {
    fn parse(raw: &[u8], exact: bool) -> Option<Self> {
        let body = raw.strip_prefix(b"!").unwrap_or(raw);
        let at = body.iter().position(|c| b"=<>".contains(c))?;
        let name = field(&body[..at])?;
        let value = body[at + 1..].to_vec();
        if value.is_empty() {
            return None;
        }
        Some(Self {
            name,
            test: body[at],
            value: if exact {
                value
            } else {
                value.to_ascii_lowercase()
            },
            exact,
            invert: body.len() != raw.len(),
        })
    }
    fn numeric(&self, value: &[u8]) -> Option<f64> {
        match self.name {
            name if window::text(name) => return None,
            "TIME+" => {
                let text = std::str::from_utf8(value).ok()?;
                if let Some((minutes, seconds)) = text.split_once(':') {
                    return Some(minutes.parse::<f64>().ok()? * 60. + seconds.parse::<f64>().ok()?);
                }
            }
            name if window::memory(name) || window::counter(name) => {
                let units: &[u8] = if window::memory(name) {
                    b"mgtpe"
                } else {
                    b"kmgtpe"
                };
                let (&last, digits) = value.split_last()?;
                if let Some(i) = units.iter().position(|b| *b == last.to_ascii_lowercase()) {
                    return Some(number::<f64>(digits)? * 1024f64.powi(i as i32 + 1));
                }
            }
            _ => {}
        }
        number(value)
    }

    fn accepts(&self, field: &[u8]) -> bool {
        let folded;
        let field = if self.exact {
            field
        } else {
            folded = field.to_ascii_lowercase();
            &folded
        };
        let matched = match self.test {
            b'=' => field.windows(self.value.len()).any(|s| s == self.value),
            op => {
                let order = self
                    .numeric(field)
                    .zip(self.numeric(&self.value))
                    .and_then(|(a, b)| a.partial_cmp(&b))
                    .unwrap_or_else(|| field.cmp(&self.value));
                if op == b'<' {
                    order.is_lt()
                } else {
                    order.is_gt()
                }
            }
        };
        matched != self.invert
    }
}

const LONG: &[(&str, u8)] = &[
    ("apply-defaults", b'A'),
    ("batch-mode", b'b'),
    ("cmdline-toggle", b'c'),
    ("delay", b'd'),
    ("scale-summary-mem", b'E'),
    ("scale-task-mem", b'e'),
    ("threads-show", b'H'),
    ("help", b'h'),
    ("idle-toggle", b'i'),
    ("iterations", b'n'),
    ("list-fields", b'O'),
    ("sort-override", b'o'),
    ("pid", b'p'),
    ("accum-time-toggle", b'S'),
    ("secure-mode", b's'),
    ("filter-any-user", b'U'),
    ("filter-only-euser", b'u'),
    ("version", b'V'),
    ("width", b'w'),
    ("single-cpu-toggle", b'1'),
];

struct Filter {
    uid: u32,
    any: bool,
    invert: bool,
}
impl Filter {
    fn new(raw: &[u8], any: bool) -> Option<Self> {
        let name = raw.strip_prefix(b"!").unwrap_or(raw);
        if name.is_empty() {
            return None;
        }
        let uid = number(name).or_else(|| {
            std::fs::read("/etc/passwd")
                .ok()?
                .split(|b| *b == b'\n')
                .find_map(|line| {
                    let mut fields = line.split(|b| *b == b':');
                    if fields.next()? != name {
                        return None;
                    }
                    number(fields.nth(1)?)
                })
        })?;
        Some(Self {
            uid,
            any,
            invert: name.len() != raw.len(),
        })
    }
}

fn delay(v: &[u8]) -> Result<Duration, Vec<u8>> {
    let mut raw = v.to_vec();
    if let Some(i) = raw.iter().position(|b| *b == b',') {
        raw[i] = b'.';
    }
    let seconds = number::<f64>(&raw).ok_or_else(|| bad(b"bad delay interval", v))?;
    if seconds < 0. {
        return Err(b"-d requires positive argument".to_vec());
    }
    Duration::try_from_secs_f64(seconds)
        .ok()
        .filter(|d| d.as_nanos() <= i64::MAX as u128)
        .ok_or_else(|| bad(b"bad delay interval", v))
}

pub fn parse(args: &[&[u8]]) -> Result<Options, Vec<u8>> {
    parse_with(args, Options::defaults())
}

fn parse_with(args: &[&[u8]], mut o: Options) -> Result<Options, Vec<u8>> {
    if args.len() != 1
        && args
            .iter()
            .any(|arg| matches!(*arg, b"-A" | b"--apply-defaults"))
    {
        return Err(b"-A must be used alone".to_vec());
    }
    let mut delay_set = false;
    let mut words = args.iter().copied().peekable();
    while let Some(arg) = words.next() {
        let mut rest = arg
            .strip_prefix(b"-")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad(b"unknown option", arg))?;
        while let Some((&short, tail)) = rest.split_first() {
            let mut key = short;
            rest = tail;
            let mut attached = None;
            if key == b'-' {
                let mut pair = tail.splitn(2, |c| *c == b'=');
                let name = pair.next().unwrap();
                let mut possible = LONG
                    .iter()
                    .filter(|(long, _)| long.as_bytes().starts_with(name));
                key = possible
                    .next()
                    .filter(|_| possible.next().is_none())
                    .ok_or_else(|| bad(b"unrecognized option", arg))?
                    .1;
                attached = pair.next();
                rest = b"";
                if attached.is_some() && !b"ndpoEeUuw".contains(&key) {
                    return Err(bad(b"unrecognized option", arg));
                }
            }
            if b"ndpoEeUuw".contains(&key) {
                let v = attached
                    .or_else(|| {
                        if !rest.is_empty() {
                            Some(rest)
                        } else if key == b'w'
                            && !words.peek().is_some_and(|w| {
                                w.starts_with(b"=") || w.first().is_some_and(u8::is_ascii_digit)
                            })
                        {
                            Some(&b""[..])
                        } else {
                            words.next()
                        }
                    })
                    .ok_or_else(|| bad(b"option requires an argument --", &[key]))?;
                // top(1) §1 permits spaces on either side of '='.
                let v = if v == b"=" || (attached.is_some() && v.is_empty()) {
                    words.next().unwrap_or_default()
                } else if attached.is_none() {
                    v.strip_prefix(b"=").unwrap_or(v)
                } else {
                    v
                };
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
                        o.delay = delay(v)?;
                        delay_set = true;
                    }
                    b'w' => {
                        o.width = Some(if v.is_empty() {
                            0
                        } else {
                            number(v)
                                .filter(|n| (1..=512).contains(n))
                                .ok_or_else(|| bad(b"bad width arg", v))?
                        })
                    }
                    b'E' | b'e' => {
                        let scale = b"kmgtpe"
                            .iter()
                            .position(|c| v.eq_ignore_ascii_case(&[*c]))
                            .filter(|n| key == b'E' || *n < 5)
                            .ok_or_else(|| bad(b"bad memory scaling arg", v))?;
                        if key == b'E' {
                            o.summary_scale = scale;
                        } else {
                            o.task_scale = scale;
                        }
                    }
                    b'o' => {
                        if matches!(v.first(), Some(b'+' | b'-')) {
                            o.ascending = v.starts_with(b"-");
                        }
                        let field = v
                            .strip_prefix(b"-")
                            .or_else(|| v.strip_prefix(b"+"))
                            .unwrap_or(v);
                        if UNAVAILABLE
                            .split_ascii_whitespace()
                            .any(|f| f.as_bytes() == field)
                        {
                            return Err(bad(b"unsupported field name", v));
                        }
                        o.order = window::field(field)
                            .ok_or_else(|| bad(b"unrecognized field name", v))?;
                        o.forest = false;
                    }
                    b'p' => {
                        if v.is_empty() {
                            return Err(b"-p argument missing".to_vec());
                        }
                        for raw in v.strip_suffix(b",").unwrap_or(v).split(|b| *b == b',') {
                            if o.pids.len() == 20 {
                                return Err(b"pid limit (20) exceeded".to_vec());
                            }
                            let pid = number::<u32>(raw)
                                .filter(|&id| id <= i32::MAX as u32)
                                .ok_or_else(|| bad(b"bad pid", raw))?;
                            if pid == 0 {
                                o.self_indices.push(o.pids.len());
                            }
                            o.pids.push(if pid == 0 { std::process::id() } else { pid });
                        }
                    }
                    _ => {
                        if v.is_empty() {
                            return Err([b"-".as_slice(), &[key], b" argument missing"].concat());
                        }
                        if o.filter.is_some() {
                            return Err(b"conflicting process selections (U/p/u)".to_vec());
                        }
                        o.filter = Some(
                            Filter::new(v, key == b'U').ok_or_else(|| b"Invalid user".to_vec())?,
                        );
                    }
                }
                continue;
            }
            match key {
                b'A' if args.len() == 1 && matches!(arg, b"-A" | b"--apply-defaults") => (),
                b'b' => {
                    o.batch = true;
                    // Saved terminal styles have no place in batch output.
                    for w in &mut o.windows {
                        w.color = false;
                        w.mark_sort = false;
                        w.highlight = false;
                    }
                }
                b'H' => o.threads = true,
                b'c' => o.args = !o.args,
                b'1' => o.cores = !o.cores,
                b'S' => o.cumulative = !o.cumulative,
                b's' => o.secure = true,
                b'i' => o.active = !o.active,
                b'h' => {
                    o.help = true;
                    return Ok(o);
                }
                b'V' => {
                    o.version = true;
                    return Ok(o);
                }
                b'O' => {
                    o.list = true;
                    return Ok(o);
                }
                _ => return Err(bad(b"invalid option --", &[key])),
            }
        }
    }
    if o.secure && delay_set {
        return Err(br#"-d disallowed in "secure" mode"#.to_vec());
    }
    if !o.pids.is_empty() && o.filter.is_some() {
        return Err(b"conflicting process selections (U/p/u)".to_vec());
    }
    Ok(o)
}

impl Options {
    /// Map -p0 to the recorded monitor when reading numbered snapshots.
    pub fn replay(&mut self, root: &std::path::Path) -> std::io::Result<()> {
        self.readonly = true;
        if !self.self_indices.is_empty() {
            let pid = std::fs::read_link(root.join("0/proc/self"))?;
            let id = number(pid.as_os_str().as_encoded_bytes())
                .ok_or(std::io::ErrorKind::InvalidData)?;
            for &i in &self.self_indices {
                self.pids[i] = id;
            }
        }
        Ok(())
    }

    /// top(1) -w. Some(0) denotes a bare -w, which consults the environment.
    pub fn dimensions(&self, height: usize, width: usize) -> (usize, usize) {
        let env = |key| {
            std::env::var(key)
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|n| *n > 0)
        };
        let max = if self.batch { 512 } else { width.min(512) };
        let rows = if self.batch { usize::MAX } else { height };
        match self.width {
            None => (rows, width.min(512)),
            Some(0) => (
                env("LINES").unwrap_or(rows).min(rows),
                env("COLUMNS").unwrap_or(max).min(max),
            ),
            Some(n) => (rows, n.min(max)),
        }
    }

    pub fn prompt(&self) -> Option<Vec<u8>> {
        let label = match self.prompt? {
            Prompt::Window => "Window (1-4): ".into(),
            Prompt::Rename => "Window name: ".into(),
            Prompt::Extra => "Extra width (negative for automatic): ".into(),
            Prompt::Inspect => format!("Inspect PID [{}]: ", self.first.unwrap_or_default()),
            Prompt::Find => "Find: ".into(),
            Prompt::User(any) => if any {
                "Any user: "
            } else {
                "Effective user: "
            }
            .into(),
            Prompt::Delay => "Delay in seconds: ".into(),
            Prompt::Locate => "Locate: ".into(),
            Prompt::Other(_) => "Filter (FIELD=value): ".into(),
            Prompt::Limit => "Maximum tasks: ".into(),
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
    pub fn pending_escape(&self) -> bool {
        self.escape
            && (self.field_cursor.is_some() || self.inspect.is_some() || self.palette.is_some())
    }
    pub fn cancel_menu(&mut self) {
        self.escape = false;
        if self.field_cursor.is_some() {
            self.field_key(27);
        } else if self.palette.is_some() {
            self.palette_key(27);
        } else if self.inspect.is_some() {
            self.inspect_key(27);
        }
    }
    pub fn key(&mut self, key: u8) -> Option<Action> {
        // ECMA-48 CSI and SS3 sequences are single keys. Do not execute
        // numeric parameters or function-key finals as top commands.
        if self.sequence {
            if key.is_ascii_digit() {
                self.parameter = self.parameter.saturating_mul(10).saturating_add(key - b'0');
            } else if (0x40..=0x7e).contains(&key) {
                self.sequence = false;
                self.navigate(key);
            }
            return None;
        }
        if std::mem::take(&mut self.escape) && matches!(key, b'[' | b'O') {
            self.sequence = true;
            self.parameter = 0;
            return None;
        }
        if key == 27 {
            self.escape = true;
            if self.pending_escape() && self.prompt.is_none() {
                return None;
            }
        }
        if self.field_cursor.is_some() {
            self.field_key(key);
            return None;
        }
        if self.palette.is_some() {
            self.palette_key(key);
            return None;
        }
        if self.inspect.is_some() && self.prompt.is_none() {
            self.inspect_key(key);
            return None;
        }
        if self.help_page {
            self.help_page = false;
            return None;
        }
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
                        Prompt::Window => match number::<usize>(&raw) {
                            Some(n @ 1..=4) => self.current = n - 1,
                            _ => return Some(Action::Invalid),
                        },
                        // Breenix display limit, in cells, for the window label.
                        Prompt::Rename if !raw.is_empty() => self.name = clip(&raw, 12),
                        Prompt::Rename => (),
                        Prompt::Extra => {
                            let Some(n) = number::<i32>(&raw) else {
                                return Some(Action::Invalid);
                            };
                            self.extra_width = n.clamp(-1, 512);
                        }
                        Prompt::Inspect => {
                            let pid = if raw.is_empty() {
                                self.first
                            } else {
                                number(&raw)
                            };
                            let Some(pid) = pid.filter(|n| *n > 0) else {
                                return Some(Action::Invalid);
                            };
                            self.inspect = Some(Inspect::new(pid));
                        }
                        Prompt::Find => {
                            if let Some(view) = &mut self.inspect {
                                view.find(raw);
                            }
                        }
                        Prompt::User(any) => {
                            self.filter = if raw.is_empty() {
                                None
                            } else {
                                let Some(filter) = Filter::new(&raw, any) else {
                                    return Some(Action::Invalid);
                                };
                                Some(filter)
                            };
                            self.pids.clear();
                            self.offset = 0;
                            return Some(Action::Resample);
                        }
                        Prompt::Delay => {
                            if !raw.is_empty() {
                                let Ok(d) = delay(&raw) else {
                                    return Some(Action::Invalid);
                                };
                                self.delay = d;
                                return Some(Action::Refresh);
                            }
                        }
                        Prompt::Locate => {
                            self.search = raw;
                            self.locate_next = (!self.search.is_empty()).then_some(false);
                        }
                        Prompt::Other(exact) => {
                            if !raw.is_empty() {
                                let Some(filter) = Predicate::parse(&raw, exact) else {
                                    return Some(Action::Invalid);
                                };
                                self.predicates.push(filter);
                                self.offset = 0;
                            }
                        }
                        Prompt::Limit => {
                            if !raw.is_empty() {
                                let Some(limit) = number(&raw) else {
                                    return Some(Action::Invalid);
                                };
                                self.limit = limit;
                            }
                        }
                        Prompt::Target(kill) => {
                            let pid = if raw.is_empty() {
                                self.first
                            } else {
                                let Some(id) = number::<i32>(&raw) else {
                                    return Some(Action::Invalid);
                                };
                                match id {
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
                c if !c.is_ascii_control() && self.input.len() < 512 => self.input.push(c),
                _ => (),
            }
            return None;
        }
        match key {
            b'q' | 3 => return Some(Action::Quit),
            b'h' | b'?' => self.help_page = true,
            b'H' => {
                self.threads = !self.threads;
                return Some(Action::Resample);
            }
            b'W' => return Some(Action::Save),
            b'Y' => self.prompt = Some(Prompt::Inspect),
            b'X' => self.prompt = Some(Prompt::Extra),
            b'g' => self.prompt = Some(Prompt::Window),
            b'G' => self.prompt = Some(Prompt::Rename),
            b'A' => self.alternate = !self.alternate,
            b'a' | b'w' if self.alternate => self.cycle(key),
            b'-' if self.alternate => self.off = !self.off,
            b'_' if self.alternate => {
                for w in &mut self.windows {
                    w.off = !w.off;
                }
            }
            b'B' => self.no_bold = !self.no_bold,
            b'Z' => self.open_palette(),
            b'f' => self.field_cursor = Some(0),
            b'F' if self.forest => {
                self.focus = if self.focus.is_some() {
                    None
                } else {
                    self.first.map(|p| p as u32)
                };
                self.offset = 0;
            }
            // top(1) §§4a, 4d, 5e. ASCII control codes.
            5 => self.task_time = (self.task_time + 1) % 5,
            1 | 7 | 11 | 12 | 14 | 15 | 16 | 21 => {
                self.panel = (self.panel != Some(key)).then_some(key);
                self.element = 0;
            }
            9 => self.element = self.element.wrapping_add(1),
            b'4' => {
                self.cores = true;
                self.adjacent = self.adjacent % 8 + 1;
                self.combine = 1;
            }
            b'!' => {
                self.cores = true;
                self.physical = false;
                self.hybrid = 0;
                self.combine = self.combine.saturating_mul(2);
            }
            b'^' => {
                self.physical = !self.physical;
                self.hybrid = 0;
                self.cores = true;
                self.combine = 1;
            }
            b'5' => {
                self.physical = false;
                self.hybrid = (self.hybrid + 1) % 4;
                self.cores = true;
                self.combine = 1;
            }
            // top(1) §§4a-b require autogroups and NUMA node counters.
            b'2' | b'3' | 18 => return Some(Action::Invalid),
            b'J' => self.numeric_left = !self.numeric_left,
            b'j' => self.text_right = !self.text_right,
            b'0' => self.suppress_zero = !self.suppress_zero,
            b'x' => self.mark_sort = !self.mark_sort,
            b'V' => self.forest = !self.forest,
            b'v' if self.forest => {
                if let Some(id) = self.first {
                    let pid = id as u32;
                    if !self.collapsed.remove(&pid) {
                        self.collapsed.insert(pid);
                    }
                }
            }
            b'L' => self.prompt = Some(Prompt::Locate),
            b'&' if !self.search.is_empty() => self.locate_next = Some(true),
            b'o' | b'O' => self.prompt = Some(Prompt::Other(key == b'O')),
            b'z' => self.color = !self.color,
            b'y' => self.highlight = !self.highlight,
            b'b' => self.reverse = !self.reverse,
            b'C' => self.coordinates = !self.coordinates,
            b'i' => self.active = !self.active,
            b'S' => self.cumulative = !self.cumulative,
            b'I' => self.solaris = !self.solaris,
            b'R' => self.ascending = !self.ascending,
            b'E' => self.summary_scale = (self.summary_scale + 1) % 6,
            b'e' => self.task_scale = (self.task_scale + 1) % 5,
            b'l' => self.hide_load = !self.hide_load,
            b't' => self.cpu_mode = (self.cpu_mode + 1) % 4,
            b'm' => self.mem_mode = (self.mem_mode + 1) % 5,
            b'u' | b'U' => self.prompt = Some(Prompt::User(key == b'U')),
            b'n' | b'#' => self.prompt = Some(Prompt::Limit),
            b'd' | b's' if !self.secure => self.prompt = Some(Prompt::Delay),
            b'=' | b'+' => {
                self.pids.clear();
                self.panel = None;
                if key == b'+' {
                    for w in &mut self.windows {
                        w.reset();
                    }
                } else {
                    self.reset();
                }
                return Some(Action::Resample);
            }
            b'P' | b'M' | b'N' | b'T' => {
                self.order = match key {
                    b'P' => "%CPU",
                    b'M' => "%MEM",
                    b'N' => "PID",
                    _ => "TIME+",
                };
                self.ascending = false;
                self.forest = false;
            }
            b'<' | b'>' => self.move_sort(key),
            b'1' => {
                self.cores = !self.cores;
                self.combine = 1;
                self.adjacent = 1;
            }
            b'c' => self.args = !self.args,
            b'k' | b'r' if !self.secure => self.prompt = Some(Prompt::Target(key == b'k')),
            _ => (),
        }
        None
    }
}

#[cfg(test)]
mod tests;
