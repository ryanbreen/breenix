use super::{Column, Row};
use std::io::{self, Error};

#[derive(Default)]
pub struct Options {
    pub columns: Vec<Column>,
    pub sort: Vec<(Column, bool)>,
    pub threads: bool,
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

const HELP: &str = "Usage: ps [aux | -ef | -eo FIELDS] [SELECTION] [--sort KEY,...]
-L list threads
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
                b'C' => *v == row.process_name,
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
                    b"--version" => opt.info = Some(concat!("ps ", env!("CARGO_PKG_VERSION"))),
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
                    (true, b'f') => format = Some("user=UID,pid,ppid,c,stime,tty,time,args=CMD"),
                    (true, b'j') => format = Some("pid,pgid,sid,tty,time,ucmd"),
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
                    (_, b'V') => opt.info = Some(concat!("ps ", env!("CARGO_PKG_VERSION"))),
                    (true, b'L') => opt.threads = true,
                    (true, b'T') | (_, b'm') | (false, b'H') => {
                        return Err(Error::other("thread data unavailable (/proc/PID/task)"))
                    }
                    (_, b'Z') | (true, b'M') => return Err(Error::other("SELinux unavailable")),
                    (false, b'e') => {
                        return Err(Error::other("environment unavailable (/proc/PID/environ)"))
                    }
                    _ => return Err(Error::other("unknown option")),
                }
            }
        }
        if opt.columns.is_empty() {
            let default = if opt.threads {
                "pid,lwp,tty,time,ucmd"
            } else if opt.bsd {
                "pid,tty,stat,bsdtime,args"
            } else {
                "pid,tty,time,ucmd"
            };
            let fields = format.unwrap_or(default);
            opt.columns = Column::list(fields.as_bytes())?;
            if opt.threads && format.is_some() {
                let keys = fields.split(',').collect::<Vec<_>>();
                if let Some(c) = keys.iter().position(|&k| k == "c") {
                    opt.columns.insert(c + 1, Column::new(b"nlwp")?);
                    opt.columns.insert(c, Column::new(b"lwp")?);
                } else if let Some(pid) = keys.iter().position(|&k| k == "pid") {
                    opt.columns.insert(pid + 1, Column::new(b"lwp")?);
                }
            }
        }
        Ok(opt)
    }
}
