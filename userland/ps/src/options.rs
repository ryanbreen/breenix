use super::{Column, Row};
use std::io::{self, Error};

#[derive(Default)]
pub struct Options {
    pub columns: Vec<Column>,
    pub sort: Vec<(Column, bool)>,
    pub threads: bool,
    pub mixed: bool,
    pub environment: bool,
    pub signames: bool,
    pub date: Option<Vec<u8>>,
    pub quick: Vec<u32>,
    pub list_fields: bool,
    pub forest: bool,
    pub indent: bool,
    pub repeat: bool,
    pub height: Option<usize>,
    pub hide: bool,
    pub cumulative: bool,
    pub numeric: bool,
    pub comm: bool,
    pub width: Option<usize>,
    pub delimiter: Option<u8>,
    pub info: Option<&'static str>,
    all: bool,
    bsd: bool,
    others: bool,
    detached: bool,
    nonleaders: bool,
    attached: bool,
    terminal: bool,
    running: bool,
    invert: bool,
    filters: Vec<(u8, Vec<u8>)>,
}

static VERSION: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| bu_diag::version_line("ps", env!("CARGO_PKG_VERSION")));

const HELP: &str = "Usage: ps [aux | -ef | -eo FIELDS] [SELECTION] [--sort KEY,...]
-L or -T list tasks    m or -m include process summaries    H show each task
-q PID,... read only these processes, in order
-F extra columns   -l or l long output   s signals   v memory   X registers
-O fields add columns   e append environment   -D format start dates
-e all processes    -p PID,...     -u effective user    -U real user
-C command names    --ppid parents  -t terminals         -s sessions
-o fields with optional =heading   --no-headers         --forest
Prefix sort keys with - for descending order. Use --help for this summary.";

fn value<'a>(tail: &'a [u8], words: &mut impl Iterator<Item = &'a [u8]>) -> io::Result<&'a [u8]> {
    if tail.is_empty() {
        words
            .next()
            .ok_or_else(|| Error::other("missing option value"))
    } else {
        Ok(tail)
    }
}

fn parts(list: &[u8]) -> impl Iterator<Item = &[u8]> {
    list.split(|b| *b == b',' || b.is_ascii_whitespace())
        .filter(|v| !v.is_empty())
}

fn dimension(v: &[u8]) -> io::Result<usize> {
    std::str::from_utf8(v)
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| Error::other("invalid screen dimension"))
}
impl Options {
    pub fn needs(&self, keys: &[&str]) -> bool {
        self.columns
            .iter()
            .chain(self.sort.iter().map(|(c, _)| c))
            .any(|c| keys.contains(&c.key.as_str()))
    }
    fn quick_list(&mut self, list: &[u8]) -> io::Result<()> {
        let before = self.quick.len();
        for item in parts(list) {
            self.quick.push(
                std::str::from_utf8(item)
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .filter(|&n| n > 0)
                    .ok_or_else(|| Error::other("invalid process ID"))?,
            );
        }
        if before == self.quick.len() {
            return Err(Error::other("empty PID list"));
        }
        Ok(())
    }
    // ps(1), obsolete BSD sort keys.
    fn old_order(&mut self, list: &[u8]) -> io::Result<()> {
        let mut desc = false;
        for &key in list {
            let field = match key {
                b'+' | b'-' => {
                    desc = key == b'-';
                    continue;
                }
                b'c' => "comm",
                b'C' => "pcpu",
                b'f' => "flags",
                b'g' => "pgrp",
                b'G' => "tpgid",
                b'j' => "cutime",
                b'J' => "cstime",
                b'k' => "utime",
                b'm' => "min_flt",
                b'M' => "maj_flt",
                b'n' => "cmin_flt",
                b'N' => "cmaj_flt",
                b'o' => "session",
                b'p' => "pid",
                b'P' => "ppid",
                b'r' | b'R' => "rss",
                b's' => "size",
                b'S' => "share",
                b't' => "tty",
                b'T' => "start_time",
                b'U' | b'u' => "uid",
                b'v' => "vsize",
                b'y' => "priority",
                _ => return Err(Error::other("invalid sort key")),
            };
            self.sort.push((Column::new(field.as_bytes())?, desc));
            desc = false;
        }
        Ok(())
    }
    fn order(&mut self, list: &[u8]) -> io::Result<()> {
        if list.trim_ascii().is_empty() {
            return Err(Error::other("missing sort key"));
        }
        for k in list.split(|&c| c == b',') {
            let key = k
                .strip_prefix(b"-")
                .or_else(|| k.strip_prefix(b"+"))
                .unwrap_or(k);
            self.sort.push((Column::new(key)?, k.starts_with(b"-")));
        }
        Ok(())
    }

    fn filter(&mut self, kind: u8, list: &[u8]) -> io::Result<()> {
        if list.trim_ascii().is_empty()
            || list.starts_with(b",")
            || list.ends_with(b",")
            || list.windows(2).any(|s| s == b",,")
        {
            return Err(Error::other(if kind == b'p' {
                "empty PID list"
            } else {
                "empty selection"
            }));
        }
        for item in parts(list) {
            let mut v = item.to_vec();
            if matches!(kind, b'p' | b'P' | b's' | b'g') {
                v = std::str::from_utf8(item)
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
                    .ok_or_else(|| Error::other("invalid process ID"))?
                    .to_string()
                    .into_bytes();
            }
            if kind == b'C' && v.len() > 15 {
                // Match Breenix pid_path::command_name at a UTF-8 boundary.
                let mut end = 15;
                if let Ok(name) = std::str::from_utf8(&v) {
                    while !name.is_char_boundary(end) {
                        end -= 1;
                    }
                }
                v.truncate(end);
            }
            self.filters.push((kind, v));
        }
        Ok(())
    }
    pub fn matches(&self, row: &Row, uid: u32, tty: u32) -> bool {
        let s = &row.stat;
        let leader = row.field(6) == s.pid as i64;
        let selected = self.all
            || (self.nonleaders && !leader)
            || (self.attached && !leader && s.tty != 0)
            || (self.terminal && s.tty == tty)
            || self.filters.iter().any(|(kind, v)| match *kind {
                b'C' => *v == s.comm,
                b'p' => *v == s.pid.to_string().as_bytes(),
                b'P' => *v == s.ppid.to_string().as_bytes(),
                b'g' => *v == row.field(5).to_string().as_bytes(),
                b's' => *v == row.field(6).to_string().as_bytes(),
                b't' => {
                    let name = bu_proc::terminal(s.tty);
                    let t = v.strip_prefix(b"/dev/").unwrap_or(v);
                    t == name.as_bytes()
                        || name.strip_prefix("tty").is_some_and(|n| n.as_bytes() == t)
                        || (s.tty == 0 && t == b"-")
                }
                b'u' => *v == row.uid.to_string().as_bytes() || *v == row.user,
                b'U' => *v == row.ruid.to_string().as_bytes() || *v == row.ruser,
                b'G' => *v == row.rgid.to_string().as_bytes() || *v == row.rgroup,
                b'E' => *v == row.gid.to_string().as_bytes() || *v == row.group,
                _ => false,
            });
        let implicit =
            self.filters.is_empty() && !self.nonleaders && !self.attached && !self.terminal;
        let default = if self.bsd {
            (implicit || self.others || self.detached)
                && (self.others || row.uid == uid)
                && (self.detached || s.tty != 0)
        } else {
            implicit && s.tty == tty && row.uid == uid
        };
        (!self.running || s.state == b'R') && ((selected || default) != self.invert)
    }

    pub fn parse(args: Vec<&[u8]>, width: Option<usize>) -> io::Result<Self> {
        let mut opt = Self::default();
        let mut wide = false;
        let mut format = None;
        let (mut extra, mut full, mut long, mut scheduler, mut rss, mut processor, mut jobs) =
            (false, false, false, false, false, false, false);
        let mut task_column = None;
        let mut preload = false;
        opt.width = width;
        opt.height = std::env::var("LINES")
            .ok()
            .and_then(|v| dimension(v.as_bytes()).ok());
        let mut words = args.into_iter();
        while let Some(word) = words.next() {
            if word.is_empty() {
                return Err(Error::other("empty option"));
            }
            let mut split = word.splitn(2, |&x| x == b'=');
            let key = split.next().unwrap();
            let mut take = || {
                split
                    .next()
                    .or_else(|| words.next())
                    .ok_or_else(|| Error::other("missing option value"))
            };
            if key.starts_with(b"--") {
                match key {
                    b"--help" => opt.info = Some(HELP),
                    b"--version" => opt.info = Some(VERSION.as_str()),
                    b"--quick-pid" => opt.quick_list(take()?)?,
                    b"--date-format" => opt.date = Some(take()?.to_vec()),
                    b"--signames" => opt.signames = true,
                    b"--forest" => opt.forest = true,
                    b"--deselect" => opt.invert = true,
                    b"--no-headers" | b"--no-heading" => opt.hide = true,
                    b"--cumulative" => opt.cumulative = true,
                    b"--pid" => opt.filter(b'p', take()?)?,
                    b"--ppid" => opt.filter(b'P', take()?)?,
                    b"--sid" => opt.filter(b's', take()?)?,
                    b"--tty" => opt.filter(b't', take()?)?,
                    b"--user" => opt.filter(b'u', take()?)?,
                    b"--User" => opt.filter(b'U', take()?)?,
                    b"--group" => opt.filter(b'E', take()?)?,
                    b"--Group" => opt.filter(b'G', take()?)?,
                    b"--format" => opt.columns.extend(Column::list(take()?)?),
                    b"--cols" | b"--columns" | b"--width" => {
                        opt.width = Some(dimension(take()?)?);
                    }
                    b"--delimiter" => {
                        let [d] = take()? else {
                            return Err(Error::other("expected one delimiter"));
                        };
                        opt.delimiter = Some(*d)
                    }
                    b"--sort" => opt.order(take()?)?,
                    b"--headers" => opt.repeat = true,
                    b"--lines" | b"--rows" => opt.height = Some(dimension(take()?)?),
                    b"--context" => return Err(Error::other("SELinux unavailable")),
                    _ => return Err(Error::other("unknown option")),
                }
                continue;
            }
            let flags = word.strip_prefix(b"-").unwrap_or(word);
            // A standalone -au lacks the Unix user operand. Keep -u USER
            // and -au USER as selectors when an operand follows.
            let dashed_bsd = flags.starts_with(b"ax")
                || flags == b"aux"
                || (flags == b"au" && words.as_slice().first().is_none_or(|v| v.starts_with(b"-")));
            let unix = word.starts_with(b"-") && !dashed_bsd;
            if flags.is_empty() {
                return Err(Error::other("missing option"));
            }
            if flags.iter().all(u8::is_ascii_digit) {
                opt.bsd |= !unix;
                opt.filter(if unix { b'g' } else { b'p' }, flags)?;
                continue;
            }
            if let Some(s) = word.strip_prefix(b"+") {
                opt.filter(b's', s)?;
                continue;
            }
            opt.bsd |= !unix;
            for (i, &flag) in flags.iter().enumerate() {
                match (unix, flag) {
                    (false, b'k') => {
                        opt.order(value(&flags[i + 1..], &mut words)?)?;
                        break;
                    }
                    (true, b'H') => {
                        opt.forest = true;
                        opt.indent = true
                    }
                    (_, b'w') => {
                        // ps(1) wide output, then unlimited with the second w.
                        opt.width = if wide {
                            None
                        } else {
                            opt.width.map(|n| n.max(132))
                        };
                        wide = true;
                    }
                    (true, b'A' | b'e') => opt.all = true,
                    (true, b'a') => opt.attached = true,
                    (true, b'd') => opt.nonleaders = true,
                    (true, b'N') => opt.invert = true,
                    (false, b'a') => opt.others = true,
                    (false, b'x') => opt.detached = true,
                    (false, b'T') => opt.terminal = true,
                    (false, b'r') => opt.running = true,
                    (false, b'n') => opt.numeric = true,
                    (false, b'S') => opt.cumulative = true,
                    (false, b'c') => opt.comm = true,
                    (false, b'h') => opt.hide = true,
                    (false, b'f') => opt.forest = true,
                    (true, b'f') => full = true,
                    (true, b'F') => {
                        extra = true;
                        full = true
                    }
                    (true, b'j') => jobs = true,
                    (true, b'l') => long = true,
                    (true, b'c') => scheduler = true,
                    (true, b'y') => rss = true,
                    (true, b'P') => processor = true,
                    (false, b'g') => {} // ps(1) obsolete, meaningful only with SunOS personality
                    (false, b'L') => opt.list_fields = true,
                    (false, b'l') => {
                        format =
                            Some("f,uid,pid,ppid,priority,ni,vsz,rss,wchan,stat,tty,bsdtime,args")
                    }
                    (false, b's') => {
                        format =
                            Some("uid,pid,pending,blocked,ignored,caught,stat,tty,bsdtime,args")
                    }
                    (false, b'v') => {
                        format = Some("pid,tty,stat,bsdtime,maj_flt,trs,drs,rss,pmem,args")
                    }
                    (false, b'X') => {
                        format = Some("pid,stackp,esp,eip,tmout,alarm,stat,tty,bsdtime,args")
                    }
                    (true, b'D') => {
                        opt.date = Some(value(&flags[i + 1..], &mut words)?.to_vec());
                        break;
                    }
                    (_, b'q') => {
                        opt.quick_list(value(&flags[i + 1..], &mut words)?)?;
                        break;
                    }
                    (_, b'O') => {
                        let fields = value(&flags[i + 1..], &mut words)?;
                        if !unix
                            && (fields.starts_with(b"-")
                                || fields.starts_with(b"+")
                                || Column::list(fields).is_err())
                        {
                            opt.old_order(fields)?;
                        } else {
                            opt.columns.extend(Column::list(fields)?);
                            preload = true;
                        }
                        break;
                    }
                    (false, b't')
                        if i + 1 == flags.len()
                            && words
                                .as_slice()
                                .first()
                                .is_none_or(|v| v.starts_with(b"-") && *v != b"-") =>
                    {
                        opt.terminal = true
                    }
                    (false, b'u') => {
                        format = Some("user,pid,%cpu,%mem,vsz,rss,tty,stat,start_time,bsdtime,args")
                    }
                    (false, b'j') => {
                        format = Some("ppid,pid,pgid,sid,tty,tpgid,stat,uid,bsdtime,args")
                    }
                    (_, b'o') => {
                        opt.columns
                            .extend(Column::list(value(&flags[i + 1..], &mut words)?)?);
                        break;
                    }
                    (_, b'p' | b't')
                    | (true, b'C' | b'G' | b'g' | b's' | b'u' | b'U')
                    | (false, b'U') => {
                        let list = value(&flags[i + 1..], &mut words)?;
                        let kind = match (unix, flag) {
                            (false, b'U') => b'u',
                            (true, b'g')
                                if parts(list).all(|v| v.iter().all(u8::is_ascii_digit)) =>
                            {
                                b's'
                            }
                            (true, b'g') => b'E',
                            _ => flag,
                        };
                        opt.filter(kind, list)?;
                        break;
                    }
                    (_, b'V') => opt.info = Some(VERSION.as_str()),
                    (true, b'L' | b'T') => {
                        opt.threads = true;
                        task_column = Some(if flag == b'T' { "spid" } else { "lwp" });
                    }
                    (_, b'm') | (false, b'H') => {
                        opt.threads = true;
                        opt.mixed = flag == b'm';
                    }
                    (_, b'Z') | (true, b'M') => return Err(Error::other("SELinux unavailable")),
                    (false, b'e') => opt.environment = true,
                    _ => return Err(Error::other("unknown option")),
                }
            }
        }
        if !opt.quick.is_empty()
            && (opt.all
                || opt.others
                || opt.detached
                || opt.nonleaders
                || opt.attached
                || opt.terminal
                || opt.running
                || opt.invert
                || !opt.filters.is_empty()
                || !opt.sort.is_empty()
                || opt.forest)
        {
            return Err(Error::other(
                "quick selection conflicts with sorting, hierarchy or other selectors",
            ));
        }
        if opt.threads && opt.forest {
            return Err(Error::other("thread listing conflicts with hierarchy"));
        }
        if rss && !long {
            return Err(Error::other("-y requires -l"));
        }
        if preload {
            opt.columns.insert(0, Column::new(b"pid")?);
            opt.columns.extend(Column::list(b"s,tty,time,args")?);
        }
        if opt.columns.is_empty() {
            let bsd = opt.bsd && !full && !long && !jobs && task_column.is_none() && !processor;
            let mut fields = if let Some(f) = format {
                f.split(',').collect::<Vec<_>>()
            } else if bsd {
                vec!["pid", "tty", "stat", "bsdtime", "args"]
            } else {
                let mut keys = Vec::new();
                if long {
                    if !rss {
                        keys.push("f")
                    }
                    keys.push("s");
                }
                if full {
                    keys.push("user=UID")
                } else if long {
                    keys.push("uid")
                }
                keys.push("pid");
                if full || long {
                    keys.push("ppid")
                }
                if jobs {
                    keys.extend(["pgid", "sid"])
                }
                if scheduler {
                    keys.extend(["cls", "pri"])
                } else if full || long {
                    keys.push("c");
                    if long {
                        keys.extend(["pri", "ni"])
                    }
                }
                if long {
                    if rss {
                        keys.extend(["rss", "sz"])
                    } else {
                        keys.extend(["addr", "sz:2"])
                    }
                    keys.push("wchan");
                } else if extra {
                    keys.extend(["sz", "rss"])
                }
                if processor || extra {
                    keys.push("psr")
                }
                if full {
                    keys.push("stime")
                }
                keys.extend(["tty", "time", if full { "args=CMD" } else { "ucmd" }]);
                keys
            };
            if let Some(task) = task_column {
                if task == "lwp" && full {
                    let pos = fields
                        .iter()
                        .position(|&k| k == "c" || k == "cls")
                        .unwrap_or(0);
                    fields.insert(pos, task);
                    fields.insert(pos + 2, "nlwp");
                } else if let Some(pos) = fields.iter().position(|&k| k == "pid") {
                    fields.insert(pos + 1, task)
                }
            }
            opt.columns = Column::list(fields.join(",").as_bytes())?;
            // System V long format offsets the raw priority. Keep -c and
            // explicit -o pri on the inverse scale.
            if long && !scheduler {
                if let Some(pri) = opt.columns.iter_mut().find(|c| c.key == "pri") {
                    pri.key = "sysv_pri".into();
                }
            }
        }
        // Keep the fixed fields and the last heading visible on narrow terminals.
        let required = opt.columns.iter().map(|c| c.width + 1).sum::<usize>();
        let narrow = opt.columns.last().is_some_and(|last| {
            opt.width
                .is_some_and(|w| required - last.width - 1 + last.header.len() > w)
        });
        if narrow && !opt.signames {
            for c in &mut opt.columns {
                if c.signal().is_some() && c.width == 16 {
                    c.width = 9.max(c.header.len());
                }
            }
        }
        if opt.signames {
            for c in &mut opt.columns {
                if c.signal().is_some() {
                    c.left = true;
                    if c.width == 16 {
                        c.width = 27
                    }
                }
            }
        }
        Ok(opt)
    }
}
