use super::*;
use bu_proc::Stat;
use bu_regex::Regex;
use std::time::Instant;
type Key = (u32, u32, i128);
struct Task {
    stat: Stat,
    uid: u32,
    cmd: Vec<u8>,
    io_available: bool,
    counts: [u64; 6],
    stack: (u64, u64),
    fds: usize,
    // Only displayed observations of the same process incarnation count.
    memory: (i128, i128, i128),
}
type Tasks = BTreeMap<Key, Task>;
fn value(fields: &bu_proc::Fields, k: &[u8]) -> u64 {
    fields
        .get(k)
        .and_then(|v| words(v).next())
        .and_then(|v| parse(v).ok())
        .unwrap_or(0)
}
fn matches(re: &Option<Regex>, name: &[u8]) -> Result<bool> {
    match re {
        Some(r) => r.is_match_bytes(name).map_err(|_| bad()),
        None => Ok(true),
    }
}
fn selection(p: &Proc, o: &Args) -> Result<Vec<Stat>> {
    let Some(v) = o.value(b'p').filter(|&v| v != b"ALL") else {
        return p.select(|_| true);
    };
    let mut stats = vec![];
    for id in v.split(|&c| c == b',') {
        let pid = if id == b"SELF" {
            std::process::id()
        } else {
            parse(id)?
        };
        match p.stat(pid) {
            Ok(s) => stats.push(s),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    Ok(stats)
}
fn sample(
    p: &Proc,
    o: &Args,
    filter: &Option<Regex>,
    group: &Option<Regex>,
    user: Option<u32>,
) -> Result<Tasks> {
    let mut result = Tasks::new();
    for s in selection(p, o)? {
        let pid = s.pid;
        if !matches(group, &s.comm)? {
            continue;
        }
        let mut stats = vec![s];
        if o.has(b't') {
            for tid in p.tasks(pid).unwrap_or_default() {
                if tid != pid {
                    if let Ok(t) = p.task_stat(pid, tid) {
                        stats.push(t)
                    }
                }
            }
        }
        let Ok(status) = p.status(pid) else { continue };
        let uid = value(&status, b"Uid") as u32;
        if user.is_some_and(|id| id != uid) {
            continue;
        }
        for stat in stats {
            if !matches(filter, &stat.comm)? {
                continue;
            }
            let cmd = if o.has(b'l') {
                p.cmdline(pid).unwrap_or_default().join(&b' ')
            } else {
                vec![]
            };
            let cmd = if cmd.is_empty() {
                stat.comm.clone()
            } else {
                cmd
            };
            let dir = if pid == stat.pid {
                p.process(pid)
            } else {
                p.process(pid).join(format!("task/{}", stat.pid))
            };
            let mut counts = [0; 6];
            let mut stack = (value(&status, b"VmStk"), 0);
            if o.has(b's') {
                if let Some(m) = p
                    .smaps(stat.pid)
                    .unwrap_or_default()
                    .iter()
                    .find(|m| m.path == b"[stack]")
                {
                    stack = (
                        m.end.saturating_sub(m.start) / 1024,
                        value(&m.details, b"Rss"),
                    );
                }
            }
            let mut io_available = false;
            if o.has(b'd') {
                if let Ok(data) = fs::read(dir.join("io")) {
                    io_available = true;
                    for line in lines(&data) {
                        let mut fields = words(line);
                        let i = match fields.next() {
                            Some(b"read_bytes:") => 0,
                            Some(b"write_bytes:") => 1,
                            Some(b"cancelled_write_bytes:") => 2,
                            _ => continue,
                        };
                        counts[i] = parse(fields.next().ok_or_else(invalid)?)?;
                    }
                }
            }
            let thread = if pid != stat.pid {
                p.status(stat.pid).ok()
            } else {
                None
            };
            let info = thread.as_ref().unwrap_or(&status);
            counts[3] = value(info, b"voluntary_ctxt_switches");
            counts[4] = value(info, b"nonvoluntary_ctxt_switches");

            counts[5] = fs::read(dir.join("schedstat"))
                .ok()
                .and_then(|v| parse(words(&v).nth(1)?).ok())
                .unwrap_or(0);
            let fds = if o.has(b'v') {
                fs::read_dir(dir.join("fd")).map(|d| d.count()).unwrap_or(0)
            } else {
                0
            };
            result.insert(
                (pid, stat.pid, stat.field(22).unwrap_or_default()),
                Task {
                    stack,
                    stat,
                    cmd,
                    uid,
                    io_available,
                    counts,
                    fds,
                    memory: (0, 0, 0),
                },
            );
        }
    }
    Ok(result)
}
const MODES: &[(u8, &str)] = &[
    (b'u', "   %usr %system  %guest   %wait    %CPU   CPU"),
    (b'r', " minflt/s  majflt/s     VSZ     RSS   %MEM"),
    (b'd', "  kB_rd/s   kB_wr/s kB_ccwr/s iodelay"),
    (b'w', "  cswch/s nvcswch/s"),
    (b's', "StkSize StkRef"),
    (b'v', "threads   fd-nr"),
    (b'R', "prio policy"),
];
struct View<'a> {
    p: &'a Proc,
    o: &'a Args,
    cpus: usize,
    mem: u64,
}
impl View<'_> {
    fn print(
        &self,
        w: &mut impl Write,
        now: &Tasks,
        prev: &Tasks,
        dt: f64,
        label: &str,
    ) -> Result<()> {
        let o = self.o;
        let mut modes: Vec<_> = MODES.iter().copied().filter(|&(c, _)| o.has(c)).collect();
        if modes.is_empty() {
            modes.push(MODES[0])
        }
        let width = if o.has(b'h') { modes.len() } else { 1 };
        for block in modes.chunks(width) {
            let who = if o.has(b'U') { "USER" } else { "UID" };
            let id = if o.has(b't') { "TGID       TID" } else { "PID" };
            write!(w, "\n{label:<10} {who:>7} {id:>9}")?;
            for (_, title) in block {
                write!(w, " {title}")?
            }
            writeln!(w, "  Command")?;
            for (key, t) in now {
                let old = prev.get(key);
                let stat = |i| t.stat.field(i).unwrap_or(0);
                let diff = |i| {
                    stat(i)
                        .saturating_sub(old.and_then(|v| v.stat.field(i)).unwrap_or(0))
                        .max(0) as f64
                };
                let c = delta(t.counts, old.map(|t| t.counts).unwrap_or_default());
                let mut fields = Vec::new();
                let size = |n: i128| {
                    if o.has(b'X') && n >= 1024 {
                        format!("{:.1}M", n as f64 / 1024.)
                    } else {
                        n.to_string()
                    }
                };
                let mut active = false;
                let dec = o.dec;
                for &(mode, _) in block {
                    match mode {
                        b'u' => {
                            let u = diff(14);
                            let sys = diff(15);
                            let guest = diff(43);
                            active |= u + sys > 0.;
                            let n = if o.has(b'I') {
                                self.cpus.max(1) as f64
                            } else {
                                1.
                            };
                            write!(
                                fields,
                                " {:7.dec$} {:7.dec$} {:7.dec$} {:7.dec$} {:7.dec$} {:5}",
                                (u - guest).max(0.) / dt,
                                sys / dt,
                                guest / dt,
                                c[5] as f64 / 1e7 / dt,
                                (u + sys) / dt / n,
                                stat(39)
                            )?
                        }
                        b'r' => {
                            let (vsz, rss) = if label == "Average:" {
                                let (v, r, n) = t.memory;
                                (v.saturating_add(n / 2) / n, r.saturating_add(n / 2) / n)
                            } else {
                                (stat(23) / 1024, stat(24).saturating_mul(4))
                            };
                            active |= diff(10) + diff(12) > 0.;
                            write!(
                                fields,
                                " {:9.dec$} {:9.dec$} {:7} {:7} {:6.dec$}",
                                diff(10) / dt,
                                diff(12) / dt,
                                size(vsz),
                                size(rss),
                                ratio(rss as f64 * 100., self.mem as f64)
                            )?
                        }
                        b'd' => {
                            let available = t.io_available && old.is_none_or(|p| p.io_available);
                            active |= !available || c[..3].iter().any(|&v| v > 0);
                            for n in &c[..3] {
                                let rate = if available {
                                    *n as f64 / 1024. / dt
                                } else {
                                    -1.
                                };
                                write!(fields, " {rate:9.dec$}")?
                            }
                            write!(fields, " {:7.0}", diff(42))?
                        }
                        b'w' => {
                            active |= c[3] != 0 || c[4] != 0;
                            write!(
                                fields,
                                " {:9.dec$} {:9.dec$}",
                                c[3] as f64 / dt,
                                c[4] as f64 / dt
                            )?
                        }
                        b's' => {
                            active = true;
                            write!(fields, " {:7} {:6}", t.stack.0, t.stack.1)?
                        }
                        b'v' => {
                            active = true;
                            write!(fields, " {:7} {:7}", stat(20), t.fds)?
                        }
                        _ => {
                            active = true;
                            write!(
                                fields,
                                " {:4} {:6}",
                                stat(40),
                                match stat(41) {
                                    0 => "NORMAL",
                                    1 => "FIFO",
                                    2 => "RR",
                                    3 => "BATCH",
                                    5 => "IDLE",
                                    6 => "DEADLINE",
                                    _ => "?",
                                }
                            )?
                        }
                    }
                }
                if !active && !o.has(b'p') {
                    continue;
                }
                write!(w, "{label:<10} ")?;
                if o.has(b'U') {
                    w.write_all(
                        &self
                            .p
                            .user(t.uid)
                            .unwrap_or_else(|_| t.uid.to_string().into_bytes()),
                    )?
                } else {
                    write!(w, "{:7}", t.uid)?
                }
                write!(w, " {:9}", key.0)?;
                if o.has(b't') {
                    write!(w, " {:9}", key.1)?
                }
                w.write_all(&fields)?;
                write!(w, "  ")?;
                w.write_all(&t.cmd)?;
                writeln!(w)?
            }
        }
        w.flush()
    }
}
pub(super) fn run(o: &Args, w: &mut impl Write) -> Result<()> {
    if !o.operands.is_empty() {
        return Err(bad());
    }
    let re = |c| {
        o.value(c)
            .map(|v| Regex::new_bytes(v, Default::default()).map_err(|_| bad()))
            .transpose()
    };
    let filter = re(b'C')?;
    let group = re(b'G')?;
    let p = root();
    let user = o
        .value(b'U')
        .map(|name| p.user_id(name)?.ok_or_else(bad))
        .transpose()?;
    let get = || sample(&p, o, &filter, &group, user);
    let cpus = p
        .system_stat()?
        .iter()
        .filter(|(k, _)| k.starts_with(b"cpu") && k.len() > 3)
        .count();
    let mem = if o.has(b'r') {
        *p.meminfo()?
            .get(b"MemTotal".as_slice())
            .ok_or_else(invalid)?
    } else {
        0
    };
    let view = View {
        p: &p,
        o,
        cpus,
        mem,
    };
    header(w, seconds()?, cpus, &live_system()?)?;
    let first = if o.interval() > 0 {
        get()?
    } else {
        Tasks::new()
    };
    let start = Instant::now();
    let mut last = start;
    let mut prev = None;
    for _ in 0..o.count() {
        if o.interval() > 0 {
            wait(o.interval())?
        }
        let mut now = get()?;
        let previous = prev.as_ref().unwrap_or(&first);
        if o.has(b'r') && o.interval() > 0 {
            for (key, t) in &mut now {
                let (v, r, n) = previous.get(key).map(|p| p.memory).unwrap_or_default();
                t.memory = (
                    v.saturating_add(t.stat.field(23).unwrap_or(0) / 1024),
                    r.saturating_add(t.stat.field(24).unwrap_or(0).saturating_mul(4)),
                    n + 1,
                );
            }
        }
        let dt = if o.interval() == 0 {
            uptime(&p)?
        } else {
            last.elapsed().as_secs_f64().max(1e-9)
        };
        last = Instant::now();
        let label = if o.has(b'H') {
            seconds()?.to_string()
        } else {
            stamp(seconds()?, "%T")?
        };
        view.print(w, &now, previous, dt, &label)?;
        prev = Some(now);
    }
    if o.interval() > 0 && !o.has(b'h') {
        if let Some(now) = prev {
            view.print(
                w,
                &now,
                &first,
                start.elapsed().as_secs_f64().max(1e-9),
                "Average:",
            )?
        }
    }
    Ok(())
}
