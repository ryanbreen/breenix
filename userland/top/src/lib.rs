//! Task monitor from procps-ng top(1), sections 1, 2 and 4.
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
    pub version: bool,
    pub list: bool,
    pub secure: bool,
    pub width: Option<usize>,
    summary_scale: usize,
    task_scale: usize,
    active: bool,
    cumulative: bool,
    solaris: bool,
    filter: Option<Filter>,
    limit: usize,
    offset: usize,
    column: usize,
    pub field_cursor: Option<usize>,
    hidden: [bool; COLUMNS.len()],
    numeric_left: bool,
    text_right: bool,
    suppress_zero: bool,
    mark_sort: bool,
    forest: bool,
    collapsed: std::collections::BTreeSet<u32>,
    search: Vec<u8>,
    next_match: usize,
    predicates: Vec<Predicate>,
    color: bool,
    highlight: bool,
    reverse: bool,
    coordinates: bool,
    hide_load: bool,
    cpu_mode: u8,
    mem_mode: u8,
    pub help_page: bool,
    pub readonly: bool,
    escape: bool,
    sequence: bool,
    self_indices: Vec<usize>,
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
const UNAVAILABLE: &str = "nDRT WCHAN CGROUPS OOMa OOMs nsIPC nsMNT nsNET nsPID nsUSER nsUTS LXC CGNAME NU LOGID AGID AGNI nsCGROUP nsTIME";
// top(1) section 5, other filters operate on displayed field values.
// These are the cell boundaries of the captured default table.
const COLUMNS: [(&str, usize); 12] = [
    ("PID", 0),
    ("USER", 8),
    ("PR", 17),
    ("NI", 21),
    ("VIRT", 25),
    ("RES", 33),
    ("SHR", 40),
    ("S", 47),
    ("%CPU", 49),
    ("%MEM", 55),
    ("TIME+", 61),
    ("COMMAND", 71),
];

struct Predicate {
    index: usize,
    test: u8,
    value: Vec<u8>,
    exact: bool,
    invert: bool,
}
impl Predicate {
    fn parse(raw: &[u8], exact: bool) -> Option<Self> {
        let body = raw.strip_prefix(b"!").unwrap_or(raw);
        let at = body.iter().position(|c| b"=<>".contains(c))?;
        let index = COLUMNS
            .iter()
            .position(|(field, _)| field.as_bytes() == &body[..at])?;
        let value = body[at + 1..].to_vec();
        if value.is_empty() {
            return None;
        }
        Some(Self {
            index,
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
        match COLUMNS[self.index].0 {
            "USER" | "S" | "COMMAND" => return None,
            "TIME+" => {
                let text = std::str::from_utf8(value).ok()?;
                if let Some((minutes, seconds)) = text.split_once(':') {
                    return Some(minutes.parse::<f64>().ok()? * 60. + seconds.parse::<f64>().ok()?);
                }
            }
            "VIRT" | "RES" | "SHR" => {
                let (&last, digits) = value.split_last()?;
                if let Some(i) = b"mgtpe"
                    .iter()
                    .position(|b| *b == last.to_ascii_lowercase())
                {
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
    // top(1) defaults. -A is exclusive and selects these same built-ins.
    let mut o = Options {
        delay: Duration::from_secs(3),
        order: b"%CPU".to_vec(),
        summary_scale: 1,
        ..Options::default()
    };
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
                            && !words
                                .peek()
                                .is_some_and(|w| w.first().is_some_and(u8::is_ascii_digit))
                        {
                            Some(&b""[..])
                        } else {
                            words.next()
                        }
                    })
                    .ok_or_else(|| bad(b"option requires an argument --", &[key]))?;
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
                        o.ascending = v.starts_with(b"-");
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
                        if !FIELDS
                            .split_ascii_whitespace()
                            .any(|f| f.as_bytes() == field)
                            && field != b"nFD"
                        {
                            return Err(bad(b"unrecognized field name", v));
                        }
                        o.order = field.to_ascii_uppercase();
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
                b'b' => o.batch = true,
                b'H' => o.threads = true,
                b'c' => o.args = true,
                b'1' => o.cores = true,
                b'S' => o.cumulative = true,
                b's' => o.secure = true,
                b'i' => o.active = true,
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
    pub fn field_menu(&self) -> Vec<Vec<u8>> {
        let mut lines =
            vec![b"Fields: arrows move, space or d toggles, s sorts, q returns".to_vec()];
        for (i, (field, _)) in COLUMNS.iter().enumerate() {
            lines.push(
                format!(
                    "{} {} {field} {}",
                    if self.field_cursor == Some(i) {
                        ">"
                    } else {
                        " "
                    },
                    if self.hidden[i] { " " } else { "*" },
                    if field.as_bytes() == self.order {
                        "(sort)"
                    } else {
                        ""
                    }
                )
                .into_bytes(),
            );
        }
        lines
    }
    pub fn key(&mut self, key: u8) -> Option<Action> {
        // ECMA-48 CSI and SS3 sequences are single keys. Do not execute
        // numeric parameters or function-key finals as top commands.
        if self.sequence {
            if (0x40..=0x7e).contains(&key) {
                self.sequence = false;
                if let Some(cursor) = &mut self.field_cursor {
                    match key {
                        b'A' => *cursor = cursor.saturating_sub(1),
                        b'B' => *cursor = (*cursor + 1).min(COLUMNS.len() - 1),
                        b'H' => *cursor = 0,
                        b'F' => *cursor = COLUMNS.len() - 1,
                        _ => (),
                    }
                    return None;
                }
                match key {
                    b'A' => self.offset = self.offset.saturating_sub(1),
                    b'B' => self.offset = self.offset.saturating_add(1),
                    b'H' => {
                        self.offset = 0;
                        self.column = 0;
                        self.search.clear();
                    }
                    b'C' => self.column = (self.column + 1).min(COLUMNS.len() - 1),
                    b'D' => self.column = self.column.saturating_sub(1),
                    _ => (),
                }
            }
            return None;
        }
        if std::mem::take(&mut self.escape) && matches!(key, b'[' | b'O') {
            self.sequence = true;
            return None;
        }
        if key == 27 {
            self.escape = true;
        }
        if let Some(i) = self.field_cursor {
            match key {
                b'q' => self.field_cursor = None,
                b'd' | b' ' => {
                    self.hidden[i] = !self.hidden[i];
                    self.column = 0;
                }
                b's' => {
                    self.order = COLUMNS[i].0.as_bytes().to_vec();
                    self.ascending = false;
                }
                _ => (),
            }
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
                            self.next_match = 0;
                            self.offset = 0;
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
            b'f' => self.field_cursor = Some(0),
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
            b'&' if !self.search.is_empty() => self.next_match = self.next_match.saturating_add(1),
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
            b'm' => self.mem_mode = (self.mem_mode + 1) % 4,
            b'u' | b'U' => self.prompt = Some(Prompt::User(key == b'U')),
            b'n' | b'#' => self.prompt = Some(Prompt::Limit),
            b'd' | b's' if !self.secure => self.prompt = Some(Prompt::Delay),
            b'=' | b'+' => {
                self.pids.clear();
                self.filter = None;
                self.limit = 0;
                self.offset = 0;
                self.active = false;
                self.column = 0;
                self.predicates.clear();
                self.search.clear();
                self.collapsed.clear();
                return Some(Action::Resample);
            }
            b'P' | b'M' | b'N' | b'T' => {
                self.order = match key {
                    b'P' => b"%CPU".as_slice(),
                    b'M' => b"%MEM",
                    b'N' => b"PID",
                    _ => b"TIME+",
                }
                .to_vec();
                self.ascending = false;
            }
            b'<' | b'>' => {
                let mut names = COLUMNS.iter().map(|(name, _)| name.as_bytes());
                let index = names.clone().position(|n| n == self.order).unwrap_or(0);
                if let Some(field) = names.nth(if key == b'<' {
                    index.saturating_sub(1)
                } else {
                    index + 1
                }) {
                    self.order = field.to_vec();
                }
            }
            b'1' => self.cores = !self.cores,
            b'c' => self.args = !self.args,
            b'k' | b'r' if !self.secure => self.prompt = Some(Prompt::Target(key == b'k')),
            _ => (),
        }
        None
    }
}

#[cfg(test)]
mod tests;
