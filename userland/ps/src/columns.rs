//! ps(1) standard specifiers. Field numbers refer to proc_pid_stat(5).
use super::{Options, Row};
use std::{
    cmp::Ordering,
    io::{self, Error},
};

// ps(1) standard keywords and C locale minimum widths from bcapture --linux.
// Internal preset and obsolete sort fields follow the standard list.
pub const FIELDS: &[(&str, &str, usize, bool)] = &[
    ("%cpu", "%CPU", 4, false),
    ("%mem", "%MEM", 4, false),
    ("ag_id", "AGID", 4, false),
    ("ag_nice", "AGNI", 4, false),
    ("args", "COMMAND", 27, true),
    ("blocked", "BLOCKED", 16, false),
    ("bsdstart", "START", 6, false),
    ("bsdtime", "TIME", 6, false),
    ("c", "C", 2, false),
    ("caught", "CAUGHT", 16, false),
    ("class", "CLS", 3, true),
    ("cls", "CLS", 3, true),
    ("cmd", "CMD", 27, true),
    ("comm", "COMMAND", 27, true),
    ("command", "COMMAND", 27, true),
    ("cp", "CP", 3, false),
    ("cpu", "CPU", 3, false),
    ("cpuid", "CPUID", 5, false),
    ("cputime", "TIME", 8, false),
    ("cputimes", "TIME", 7, false),
    ("cuc", "%CUC", 7, false),
    ("cuu", "%CUU", 6, false),
    ("docker", "DOCKER", 6, false),
    ("drs", "DRS", 5, false),
    ("egid", "EGID", 5, false),
    ("egroup", "EGROUP", 8, true),
    ("eip", "EIP", 16, false),
    ("esp", "ESP", 16, false),
    ("etime", "ELAPSED", 11, false),
    ("etimes", "ELAPSED", 7, false),
    ("environ", "ENVIRON", 27, true),
    ("euid", "EUID", 5, false),
    ("euser", "EUSER", 8, true),
    ("exe", "EXE", 27, true),
    ("f", "F", 1, false),
    ("fds", "FDS", 3, false),
    ("fgid", "FGID", 5, false),
    ("fgroup", "FGROUP", 8, true),
    ("flag", "F", 1, false),
    ("flags", "F", 1, false),
    ("fname", "COMMAND", 8, true),
    ("fuid", "FUID", 5, false),
    ("fuser", "FUSER", 8, true),
    ("gid", "GID", 5, false),
    ("group", "GROUP", 8, true),
    ("htprv", "HTPRV", 5, false),
    ("htshr", "HTSHR", 5, false),
    ("ignored", "IGNORED", 16, false),
    ("lastcpu", "C", 3, false),
    ("lstart", "STARTED", 24, false),
    ("lsession", "SESSION", 7, false),
    ("luid", "LUID", 4, false),
    ("lwp", "LWP", 7, false),
    ("lxc", "LXC", 3, false),
    ("machine", "MACHINE", 7, false),
    ("maj_flt", "MAJFL", 6, false),
    ("min_flt", "MINFL", 6, false),
    ("ni", "NI", 3, false),
    ("nice", "NI", 3, false),
    ("nlwp", "NLWP", 4, false),
    ("numa", "NUMA", 4, false),
    ("nwchan", "WCHAN", 5, false),
    ("oom", "OOM", 3, false),
    ("oomadj", "OOMADJ", 6, false),
    ("ouid", "OWNER", 5, false),
    ("pcap", "PCAP", 4, false),
    ("pcaps", "PCAPS", 5, false),
    ("pcpu", "%CPU", 4, false),
    ("pending", "PENDING", 16, false),
    ("pgid", "PGID", 7, false),
    ("pgrp", "PGRP", 7, false),
    ("pid", "PID", 7, false),
    ("pmem", "%MEM", 4, false),
    ("policy", "POL", 3, true),
    ("ppid", "PPID", 7, false),
    ("pri", "PRI", 3, false),
    ("psr", "PSR", 3, false),
    ("pss", "PSS", 5, false),
    ("rbytes", "RBYTES", 6, false),
    ("rchars", "RCHARS", 6, false),
    ("rgid", "RGID", 5, false),
    ("rgroup", "RGROUP", 8, true),
    ("rops", "ROPS", 4, false),
    ("rss", "RSS", 5, false),
    ("rssize", "RSS", 5, false),
    ("rsz", "RSZ", 5, false),
    ("rtprio", "RTPRIO", 6, false),
    ("ruid", "RUID", 5, false),
    ("ruser", "RUSER", 8, true),
    ("s", "S", 1, true),
    ("sched", "SCH", 3, false),
    ("seat", "SEAT", 4, false),
    ("sess", "SESS", 7, false),
    ("sgi_p", "P", 1, false),
    ("sgid", "SGID", 5, false),
    ("sgroup", "SGROUP", 8, true),
    ("sid", "SID", 7, false),
    ("sig", "PENDING", 16, false),
    ("sigcatch", "CAUGHT", 16, false),
    ("sigignore", "IGNORED", 16, false),
    ("sigmask", "BLOCKED", 16, false),
    ("size", "SIZE", 5, false),
    ("slice", "SLICE", 5, false),
    ("spid", "SPID", 7, false),
    ("stackp", "STACKP", 16, false),
    ("start", "STARTED", 8, false),
    ("start_time", "START", 5, false),
    ("stat", "STAT", 4, true),
    ("state", "S", 1, true),
    ("stime", "STIME", 5, false),
    ("suid", "SUID", 5, false),
    ("supgid", "SUPGID", 27, true),
    ("supgrp", "SUPGRP", 27, true),
    ("suser", "SUSER", 8, true),
    ("svgid", "SVGID", 5, false),
    ("svuid", "SVUID", 5, false),
    ("sz", "SZ", 5, false),
    ("tgid", "TGID", 7, false),
    ("thcount", "THCNT", 5, false),
    ("tid", "TID", 7, false),
    ("time", "TIME", 8, false),
    ("times", "TIME", 7, false),
    ("tname", "TTY", 8, true),
    ("tpgid", "TPGID", 7, false),
    ("trs", "TRS", 5, false),
    ("tt", "TT", 2, true),
    ("tty", "TTY", 8, true),
    ("ucmd", "CMD", 27, true),
    ("ucomm", "COMMAND", 27, true),
    ("uid", "UID", 5, false),
    ("uname", "USER", 8, true),
    ("unit", "UNIT", 4, false),
    ("user", "USER", 8, true),
    ("uss", "USS", 5, false),
    ("uunit", "UUNIT", 5, false),
    ("vsize", "VSZ", 6, false),
    ("vsz", "VSZ", 6, false),
    ("wbytes", "WBYTES", 6, false),
    ("wcbytes", "WCBYTES", 7, false),
    ("wchan", "WCHAN", 6, true),
    ("wchars", "WCHARS", 6, false),
    ("wops", "WOPS", 4, false),
    ("session", "SESS", 7, false),
    ("addr", "ADDR", 4, false),
    ("tmout", "TMOUT", 5, false),
    ("alarm", "ALARM", 5, false),
    ("cutime", "CUTIME", 6, false),
    ("cstime", "CSTIME", 6, false),
    ("utime", "UTIME", 5, false),
    ("cmin_flt", "CMINFL", 6, false),
    ("cmaj_flt", "CMAJFL", 6, false),
    ("share", "SHARE", 5, false),
    ("priority", "PRI", 3, false),
];
pub struct Column {
    pub key: String,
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
        // AIX descriptors, ps(1).
        let key = match key {
            "%C" => "pcpu",
            "%G" => "group",
            "%P" => "ppid",
            "%U" => "user",
            "%a" => "args",
            "%c" => "comm",
            "%g" => "rgroup",
            "%n" => "nice",
            "%p" => "pid",
            "%r" => "pgid",
            "%t" => "etime",
            "%u" => "ruser",
            "%x" => "time",
            "%y" => "tty",
            "%z" => "vsz",
            "fsuid" => "fuid",
            "fsuser" => "fuser",
            "fsgid" => "fgid",
            "fsgroup" => "fgroup",
            "svuser" => "suser",
            "svgroup" => "sgroup",
            "sig_block" => "blocked",
            "sig_ignore" => "ignored",
            "sig_catch" => "caught",
            "sig_pend" => "pending",
            "majflt" => "maj_flt",
            "minflt" => "min_flt",
            "label" | "context" => return Err(Error::other("SELinux unavailable")),
            "cgroup" | "cgroupns" | "cgname" => return Err(Error::other("cgroups unavailable")),
            s if s.ends_with("ns") => return Err(Error::other("namespaces unavailable")),
            _ => key,
        };
        let &(_, header, width, left) = FIELDS
            .iter()
            .find(|f| f.0 == key)
            .ok_or_else(|| Error::other("unknown format"))?;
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
    pub fn signal(&self) -> Option<&'static str> {
        Some(match self.key.as_str() {
            "sig" | "pending" => "pending",
            "sigmask" | "blocked" => "blocked",
            "sigignore" | "ignored" => "ignored",
            "sigcatch" | "caught" => "caught",
            _ => return None,
        })
    }
    fn number(&self, r: &Row) -> Option<i128> {
        let stat = |n| r.stat.field(n);
        let extra = |key: &str| r.details.numbers.get(key).copied().map(i128::from);
        match self.key.as_str() {
            "svuid" => return extra("suid"),
            "svgid" => return extra("sgid"),
            "trs" | "drs" => {
                // proc_pid_stat(5) gives byte offsets. Hidden bounds are both zero.
                let text = stat(27)? - stat(26)?;
                let bytes = if self.key == "trs" {
                    text
                } else {
                    stat(23)? - text
                };
                return Some(bytes / 1024);
            }
            "sz" => return Some(stat(23)? / 4096), // Breenix 4 KiB user pages
            "cpu" | "cpuid" | "lastcpu" | "psr" => return stat(39),
            "sched" => return stat(41),
            "rtprio" => return stat(40).filter(|n| *n != 0),
            "pri" => return Some(39 - stat(18)?), // ps(1) high first, inverse of 0..39 in proc_pid_stat(5)
            "priority" => return stat(18),
            "sysv_pri" => return Some(60 + stat(18)?),
            "min_flt" | "maj_flt" => {
                let n = if self.key == "min_flt" { 10 } else { 12 };
                return Some(stat(n)? + if r.cumulative { stat(n + 1)? } else { 0 });
            }
            "cmin_flt" => return stat(11),
            "cmaj_flt" => return stat(13),
            "utime" => return stat(14),
            "cutime" => return stat(16),
            "cstime" => return stat(17),
            "cp" => return Some((r.pcpu * 10.) as i128),
            // pid_stat::write reserves field 9 as zero. It does not track
            // the fork/exec or privilege history required by ps(1).
            "f" | "flags" | "flag" => return None,
            _ => (),
        }
        let value: i64 = match self.key.as_str() {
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
            _ => return extra(&self.key),
        };
        Some(value.into())
    }
    pub fn compare(&self, a: &Row, b: &Row) -> Ordering {
        match self.key.as_str() {
            "pcpu" | "%cpu" | "c" => a.pcpu.total_cmp(&b.pcpu),
            "pmem" | "%mem" => a.rss.cmp(&b.rss),
            "etime" | "etimes" => a.elapsed.cmp(&b.elapsed),
            "time" | "times" | "cputime" | "cputimes" | "bsdtime" => a.cpu.cmp(&b.cpu),
            "start" | "bsdstart" | "stime" | "start_time" | "lstart" => {
                a.field(22).cmp(&b.field(22))
            }
            "tt" | "tty" | "tname" => a.stat.tty.cmp(&b.stat.tty),
            "user" | "euser" | "uname" => a.uid.cmp(&b.uid),
            "ruser" => a.ruid.cmp(&b.ruid),
            "group" | "egroup" => a.gid.cmp(&b.gid),
            "rgroup" => a.rgid.cmp(&b.rgid),
            "args" | "cmd" | "command" => a.args.cmp(&b.args),
            "comm" | "ucmd" | "ucomm" => a.stat.comm.cmp(&b.stat.comm),
            "state" | "stat" | "s" => a.stat.state.cmp(&b.stat.state),
            "cuc" | "cuu" => self.utilization(a).total_cmp(&self.utilization(b)),
            "class" | "cls" | "policy" => a.field(41).cmp(&b.field(41)),
            _ => self.number(a).cmp(&self.number(b)).then_with(|| {
                a.details
                    .text
                    .get(self.key.as_str())
                    .cmp(&b.details.text.get(self.key.as_str()))
            }),
        }
    }
    fn utilization(&self, r: &Row) -> f64 {
        let children = if self.key == "cuc" {
            r.field(16) + r.field(17)
        } else {
            0
        };
        (r.field(14) + r.field(15) + children) as f64 * 100. / r.elapsed.max(1) as f64
    }
    pub fn render(&self, r: &Row, opt: &Options, prefix: &[u8], last: bool) -> Vec<u8> {
        let key = self.key.as_str();
        if (r.summary
            && matches!(
                key,
                "tid"
                    | "spid"
                    | "lwp"
                    | "psr"
                    | "cpu"
                    | "cpuid"
                    | "lastcpu"
                    | "stat"
                    | "state"
                    | "s"
                    | "ni"
                    | "nice"
                    | "pri"
                    | "priority"
                    | "sysv_pri"
                    | "class"
                    | "cls"
                    | "policy"
                    | "sched"
                    | "rtprio"
            ))
            || (opt.mixed
                && r.task
                && matches!(
                    key,
                    "pid"
                        | "tgid"
                        | "ppid"
                        | "pgid"
                        | "pgrp"
                        | "sid"
                        | "sess"
                        | "session"
                        | "tty"
                        | "tt"
                        | "tname"
                        | "nlwp"
                        | "thcount"
                        | "args"
                        | "command"
                        | "cmd"
                        | "comm"
                        | "ucmd"
                        | "ucomm"
                        | "rss"
                        | "vsz"
                        | "sz"
                        | "pmem"
                        | "%mem"
                ))
        {
            return vec![b'-'];
        }
        if let Some(signal) = self.signal() {
            let mask = if r.task {
                r.stat
                    .field(match signal {
                        "pending" => 31,
                        "blocked" => 32,
                        "ignored" => 33,
                        _ => 34,
                    })
                    .map(|n| n as u64)
            } else {
                r.details.numbers.get(signal).copied()
            };
            let Some(bits) = mask else { return vec![b'-'] };
            if !opt.signames {
                if self.width == 9 {
                    let high = if bits > u32::MAX.into() { "+" } else { "" };
                    return format!("{high}{:08x}", bits as u32).into_bytes();
                }
                return format!("{bits:016x}").into_bytes();
            }
            if bits == 0 {
                return vec![b'-'];
            }
            // signal(7) numbers are one-based.
            let mut names = (1..=64)
                .filter(|n| bits & (1u64 << (n - 1)) != 0)
                .map(|n| {
                    let name = bu_sys::signals::signame(n);
                    name.strip_prefix("SIG")
                        .map(str::to_owned)
                        .unwrap_or_else(|| n.to_string())
                })
                .collect::<Vec<_>>()
                .join(",")
                .into_bytes();
            if names.len() > self.width {
                names.truncate(self.width - 1);
                names.push(b'+')
            }
            return names;
        }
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
        let display = |prefix: &[u8], value: &[u8]| {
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
                _ => b,
            }));
            out
        };
        let command = |value: &[u8]| display(prefix, value);
        let percent = |ratio: f64| format!("{:.1}", (ratio * 10.).floor() / 10.);
        match self.key.as_str() {
            "user" | "euser" | "uname" => return name(r.uid, &r.user),
            "ruser" => return name(r.ruid, &r.ruser),
            "group" | "egroup" => return name(r.gid, &r.group),
            "rgroup" => return name(r.rgid, &r.rgroup),
            "fname" => return command(&r.stat.comm[..r.stat.comm.len().min(8)]),
            "comm" | "ucmd" | "ucomm" => return command(&r.stat.comm),
            "args" | "cmd" | "command" => {
                let value = if opt.comm { &r.stat.comm } else { &r.args };
                if opt.environment {
                    if let Some(env) = r.details.text.get("environ").filter(|v| !v.is_empty()) {
                        return command(&[value.as_slice(), b" ", env].concat());
                    }
                }
                return command(value);
            }
            "tt" | "tty" | "tname" => bu_proc::terminal(r.stat.tty),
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
            "lstart" => return r.long.clone(),
            "start" => r.started.clone(),
            "bsdstart" => r.bsdstart.clone(),
            "class" | "cls" | "policy" => match r.stat.field(41) {
                Some(0) => "TS",
                Some(1) => "FF",
                Some(2) => "RR",
                Some(3) => "B",
                Some(5) => "IDL",
                Some(6) => "DLN",
                _ => "-",
            }
            .into(), // ps(1), sched(7)
            "sgi_p" if r.stat.state != b'R' => "*".into(),
            "sgi_p" => r.stat.field(39).map_or("-".into(), |n| n.to_string()),
            "cuc" | "cuu" => format!("{:.3}", self.utilization(r)),
            _ => {
                let key = if opt.numeric {
                    match key {
                        "fuser" => "fuid",
                        "suser" => "suid",
                        "fgroup" => "fgid",
                        "sgroup" => "sgid",
                        "supgrp" => "supgid",
                        _ => key,
                    }
                } else {
                    key
                };
                if let Some(n) = r.details.numbers.get(key) {
                    return n.to_string().into_bytes();
                }
                if let Some(v) = r.details.text.get(key) {
                    return display(&[], v);
                }
                return vec![b'-'];
            }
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
