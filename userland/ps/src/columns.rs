//! ps(1) standard specifiers. Field numbers refer to proc_pid_stat(5).
use super::{Options, Row};
use std::{
    cmp::Ordering,
    io::{self, Error},
};

pub struct Column {
    key: String,
    pub header: Vec<u8>,
    pub width: usize,
    pub left: bool,
}
impl Column {
    pub fn list(list: &[u8]) -> io::Result<Vec<Self>> {
        let mut result = vec![];
        for item in list.split(|&b| b == b',') {
            let mut parts = item.splitn(2, |&b| b == b'=');
            let names = parts.next().unwrap().trim_ascii();
            if names.is_empty() {
                return Err(Error::other("missing format"));
            }
            for key in names
                .split(u8::is_ascii_whitespace)
                .filter(|k| !k.is_empty())
            {
                result.push(Self::new(key)?);
            }
            if let Some(title) = parts.next() {
                let col = result.last_mut().unwrap();
                col.header = title.to_vec();
                col.width = col.width.max(title.len());
            }
        }
        Ok(result)
    }

    pub fn new(key: &[u8]) -> io::Result<Self> {
        let mut parts = key.splitn(2, |&b| b == b':');
        let key = std::str::from_utf8(parts.next().unwrap())
            .map_err(|_| Error::other("unknown format"))?;
        // Minimum widths follow the C locale procps captures in suite/golden.
        let (header, width, left) = match key {
            "pid" | "tgid" => ("PID", 7, false),
            "ppid" => ("PPID", 7, false),
            "pgrp" | "pgid" => ("PGID", 7, false),
            "sess" | "session" | "sid" => ("SID", 7, false),
            "tpgid" => ("TPGID", 7, false),
            "uid" | "euid" => ("UID", 5, false),
            "ruid" => ("RUID", 5, false),
            "gid" | "egid" => ("GID", 5, false),
            "rgid" => ("RGID", 5, false),
            "user" | "euser" | "uname" => ("USER", 8, true),
            "ruser" => ("RUSER", 8, true),
            "group" | "egroup" => ("GROUP", 8, true),
            "rgroup" => ("RGROUP", 8, true),
            "comm" | "args" | "cmd" | "command" | "ucomm" => ("COMMAND", 27, true),
            "ucmd" => ("CMD", 27, true),
            "tty" | "tname" => ("TTY", 8, true),
            "state" | "s" => ("S", 1, true),
            "stat" => ("STAT", 4, true),
            "c" => ("C", 2, false),
            "pcpu" | "%cpu" => ("%CPU", 4, false),
            "pmem" | "%mem" => ("%MEM", 4, false),
            "vsize" | "vsz" => ("VSZ", 6, false),
            "rss" | "rssize" | "rsz" => ("RSS", 5, false),
            "ni" | "nice" => ("NI", 3, false),
            "nlwp" | "thcount" => ("NLWP", 4, false),
            "etime" => ("ELAPSED", 11, false),
            "etimes" => ("ELAPSED", 7, false),
            "time" | "cputime" => ("TIME", 8, false),
            "times" | "cputimes" => ("TIME", 7, false),
            "bsdtime" => ("TIME", 6, false),
            "stime" => ("STIME", 5, false),
            "start_time" => ("START", 5, false),
            "lstart" => ("STARTED", 24, false),
            "label" | "context" => return Err(Error::other("SELinux unavailable")),
            "cgroup" | "cgroupns" | "cgname" => return Err(Error::other("cgroups unavailable")),
            "lwp" => ("LWP", 7, false),
            "tid" => ("TID", 7, false),
            "spid" => ("SPID", 7, false),
            s if s.ends_with("ns") => return Err(Error::other("namespaces unavailable")),
            _ => return Err(Error::other("unknown format")),
        };
        let width = if let Some(n) = parts.next() {
            std::str::from_utf8(n)
                .ok()
                .and_then(|v| v.parse().ok())
                .filter(|n| (1..=65536).contains(n))
                .ok_or_else(|| Error::other("invalid column width"))?
        } else {
            width
        };
        Ok(Self {
            key: key.into(),
            header: header.as_bytes().to_vec(),
            width,
            left,
        })
    }
    fn number(&self, r: &Row) -> Option<i64> {
        Some(match self.key.as_str() {
            "pid" | "tgid" => r.stat.pid.into(),
            "lwp" | "tid" | "spid" => r.tid.into(),
            "ppid" => r.stat.ppid.into(),
            "pgrp" | "pgid" => r.field(5),
            "sess" | "session" | "sid" => r.field(6),
            "tpgid" => r.field(8),
            "uid" | "euid" => r.uid.into(),
            "ruid" => r.ruid.into(),
            "gid" | "egid" => r.gid.into(),
            "rgid" => r.rgid.into(),
            "ni" | "nice" => r.field(19),
            "nlwp" | "thcount" => r.field(20),
            "vsize" | "vsz" => r.field(23) / 1024,
            "rss" | "rssize" | "rsz" => r.rss,
            "etimes" => r.elapsed / 100,
            "times" | "cputimes" => r.cpu / 100,
            "c" => r.pcpu as i64,
            _ => return None,
        })
    }
    pub fn compare(&self, a: &Row, b: &Row) -> Ordering {
        match self.key.as_str() {
            "pcpu" | "%cpu" | "c" => a.pcpu.total_cmp(&b.pcpu),
            "pmem" | "%mem" => a.rss.cmp(&b.rss),
            "etime" | "etimes" => a.elapsed.cmp(&b.elapsed),
            "time" | "times" | "cputime" | "cputimes" | "bsdtime" => a.cpu.cmp(&b.cpu),
            "stime" | "start_time" | "lstart" => a.field(22).cmp(&b.field(22)),
            "tty" | "tname" => a.stat.tty.cmp(&b.stat.tty),
            "user" | "euser" | "uname" => a.uid.cmp(&b.uid),
            "ruser" => a.ruid.cmp(&b.ruid),
            "group" | "egroup" => a.gid.cmp(&b.gid),
            "rgroup" => a.rgid.cmp(&b.rgid),
            "args" | "cmd" | "command" => a.args.cmp(&b.args),
            "comm" | "ucmd" | "ucomm" => a.stat.comm.cmp(&b.stat.comm),
            "state" | "stat" | "s" => a.stat.state.cmp(&b.stat.state),
            _ => self.number(a).cmp(&self.number(b)),
        }
    }
    pub fn render(&self, r: &Row, opt: &Options, prefix: &[u8], last: bool) -> Vec<u8> {
        if let Some(n) = self.number(r) {
            return n.to_string().into_bytes();
        }
        let name = |id: u32, text: &Vec<u8>| {
            if opt.numeric {
                return id.to_string().into_bytes();
            }
            let mut v = text.clone();
            if v.len() > self.width {
                v.truncate(self.width - 1);
                v.push(b'+')
            }
            v
        };
        // Escape only for display. Selection and sorting use the original bytes.
        let command = |value: &[u8]| {
            let mut out = prefix.to_vec();
            if !last {
                out.truncate(self.width);
            }
            let limit = if last {
                value.len()
            } else {
                self.width - out.len()
            };
            out.extend(value.iter().take(limit).map(|&b| match b {
                0..=31 | 127 => b'.',
                128..=255 => b'?',
                _ => b,
            }));
            out
        };
        let percent = |ratio: f64| format!("{:.1}", (ratio * 10.).floor() / 10.);
        match self.key.as_str() {
            "user" | "euser" | "uname" => return name(r.uid, &r.user),
            "ruser" => return name(r.ruid, &r.ruser),
            "group" | "egroup" => return name(r.gid, &r.group),
            "rgroup" => return name(r.rgid, &r.rgroup),
            "comm" | "ucmd" | "ucomm" => return command(&r.stat.comm),
            "args" | "cmd" | "command" => {
                return command(if opt.comm { &r.stat.comm } else { &r.args })
            }
            "tty" | "tname" => bu_proc::terminal(r.stat.tty),
            "state" | "s" => return vec![r.stat.state],
            "stat" => {
                let mut state = vec![r.stat.state];
                if r.field(19) < 0 {
                    state.push(b'<')
                } else if r.field(19) > 0 {
                    state.push(b'N')
                }
                if r.field(6) == r.stat.pid as i64 {
                    state.push(b's')
                }
                if r.field(20) > 1 {
                    state.push(b'l')
                }
                if r.stat.tty != 0 && r.field(5) == r.field(8) {
                    state.push(b'+')
                }
                return state;
            }
            "%cpu" | "pcpu" => percent(r.pcpu),
            "%mem" | "pmem" => percent(r.pmem),
            "etime" => duration(r.elapsed / 100, true),
            "time" | "cputime" => duration(r.cpu / 100, false),
            "bsdtime" => format!("{}:{:02}", r.cpu / 6000, r.cpu / 100 % 60),
            "stime" | "start_time" => r.short.clone(),
            "lstart" => r.long.clone(),
            _ => unreachable!(),
        }
        .into_bytes()
    }
}

fn duration(t: i64, elapsed: bool) -> String {
    let mut s = format!("{:02}:{:02}", t / 60 % 60, t % 60);
    if !elapsed || t >= 3600 {
        s = format!("{:02}:{s}", t / 3600 % 24)
    }
    if t >= 86400 {
        s = format!("{}-{s}", t / 86400)
    }
    s
}
