use super::Options;
use bu_proc::{Proc, Stat};
use bu_time::{Timestamp, Zone};
use std::{collections::BTreeMap, fs, io, rc::Rc, time::SystemTime};

// proc_stat(5): guest and guest_nice are already charged to user and nice.
type Cpu = [u64; 8];
#[derive(Default)]
pub struct History {
    cpus: BTreeMap<Vec<u8>, Cpu>,
    // CPU ticks, minor faults and major faults at the previous sample.
    tasks: BTreeMap<(u32, i128), [u64; 3]>,
}
struct Row {
    stat: Stat,
    tgid: u32,
    status_number: Option<u32>,
    status_text: Rc<[u8]>,
    faults: [u64; 2],
    utilization: f64,
    user: Vec<u8>,
    args: Rc<[u8]>,
    shared: Option<u64>,
    ticks: u64,
    cpu: f64,
}
impl Row {
    // proc_pid_stat(5) field numbers. Breenix uses 4 KiB pages on both targets.
    fn field(&self, n: usize) -> i128 {
        self.stat.field(n).unwrap_or_default()
    }
    fn rss(&self) -> i128 {
        self.field(24).max(0) * 4
    }
    fn command(&self, args: bool) -> &[u8] {
        if args && !self.args.is_empty() {
            &self.args
        } else {
            &self.stat.comm
        }
    }
    fn compare(&self, b: &Self, o: &Options) -> std::cmp::Ordering {
        match &o.order[..] {
            b"PID" => self.stat.pid.cmp(&b.stat.pid),
            b"PPID" => self.stat.ppid.cmp(&b.stat.ppid),
            b"USER" => self.user.cmp(&b.user),
            b"UID" | b"GID" | b"RUID" | b"SUID" | b"NFD" | b"CODE" | b"RSLK" => {
                self.status_number.cmp(&b.status_number)
            }
            b"GROUP" | b"SUPGRPS" | b"RUSER" | b"SUSER" | b"SUPGIDS" | b"EXE" => {
                self.status_text.cmp(&b.status_text)
            }
            b"PR" => self.field(18).cmp(&b.field(18)),
            b"NI" => self.field(19).cmp(&b.field(19)),
            b"VIRT" => self.field(23).cmp(&b.field(23)),
            b"RES" | b"%MEM" => self.rss().cmp(&b.rss()),
            b"SHR" => self.shared.cmp(&b.shared),
            b"S" => self.stat.state.cmp(&b.stat.state),
            b"TIME" | b"TIME+" => self.ticks.cmp(&b.ticks),
            b"COMMAND" => self.command(o.args).cmp(b.command(o.args)),
            b"P" => self.field(39).cmp(&b.field(39)),
            b"NTH" => self.field(20).cmp(&b.field(20)),
            b"PGRP" => self.field(5).cmp(&b.field(5)),
            b"SID" => self.field(6).cmp(&b.field(6)),
            b"TTY" => self.stat.tty.cmp(&b.stat.tty),
            b"TPGID" => self.field(8).cmp(&b.field(8)),
            b"TGID" => self.tgid.cmp(&b.tgid),
            b"NMIN" => self.field(10).cmp(&b.field(10)),
            b"NMAJ" => self.field(12).cmp(&b.field(12)),
            b"VMN" => self.faults[0].cmp(&b.faults[0]),
            b"VMJ" => self.faults[1].cmp(&b.faults[1]),
            b"CLS" => self.field(41).cmp(&b.field(41)),
            b"STARTED" => self.field(22).cmp(&b.field(22)),
            b"ELAPSED" => b.field(22).cmp(&self.field(22)),
            b"%CUU" | b"%CUC" => self.utilization.total_cmp(&b.utilization),
            _ => self.cpu.total_cmp(&b.cpu),
        }
    }
}
pub struct Frame {
    title: String,
    cpus: Vec<Vec<u8>>,
    memory: [String; 2],
    total: u64,
    rows: Vec<Row>,
}

fn percent(n: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        100.0 * n as f64 / total as f64
    }
}
fn cpu_line(label: &[u8], delta: Cpu) -> Vec<u8> {
    let total = delta.iter().sum();
    let [us, ni, sy, id, wa, hi, si, st] = delta.map(|n| percent(n, total));
    let suffix = std::str::from_utf8(&label[3..]).unwrap_or_default();
    let suffix = if suffix.is_empty() { "(s)" } else { suffix };
    format!("%Cpu{suffix}: {us:4.1} us, {sy:4.1} sy, {ni:4.1} ni, {id:4.1} id, {wa:4.1} wa, {hi:4.1} hi, {si:4.1} si, {st:4.1} st").into_bytes()
}

fn title(p: &Proc, uptime: f64) -> io::Result<String> {
    let [a, b, c] = p.loadavg()?.averages;
    let minutes = uptime as u64 / 60;
    let days = minutes / 1440;
    let prefix = match days {
        0 => String::new(),
        1 => "1 day, ".into(),
        _ => format!("{days} days, "),
    };
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let zone = Zone::load(std::env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc());
    let stamp = Timestamp::new(now.as_secs() as i64, 0)
        .and_then(|t| zone.format(t, "%T"))
        .unwrap_or_default();
    Ok(format!(
        "top - {stamp} up {prefix}{}:{:02},  load average: {a:.2}, {b:.2}, {c:.2}",
        minutes / 60 % 24,
        minutes % 60
    ))
}

impl History {
    pub fn start(
        p: &Proc,
        o: &Options,
        wait: impl FnOnce(u64) -> io::Result<()>,
    ) -> io::Result<Self> {
        let mut history = Self::default();
        history.read(p, o)?;
        wait(200_000_000)?;
        Ok(history)
    }

    pub fn read(&mut self, p: &Proc, o: &Options) -> io::Result<Frame> {
        let mut current = BTreeMap::new();
        let mut cpus = Vec::new();
        let mut elapsed = 0;
        for (key, values) in p.system_stat()? {
            if !key.starts_with(b"cpu") || !key[3..].iter().all(u8::is_ascii_digit) {
                continue;
            }
            let now: Cpu = values
                .get(..8)
                .and_then(|s| s.try_into().ok())
                .ok_or(io::ErrorKind::InvalidData)?;
            let prev = self.cpus.get(&key).copied().unwrap_or_default();
            let delta = std::array::from_fn(|i| now[i].saturating_sub(prev[i]));
            if key == b"cpu" {
                elapsed = delta.iter().sum();
            }
            cpus.push(cpu_line(&key, delta));
            current.insert(key, now);
        }
        if !current.contains_key(b"cpu".as_slice()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let cores = cpus.len().saturating_sub(1).max(1);
        let mem = p.meminfo()?;
        // proc_meminfo(5) KiB, top(1) summary in MiB, used per free(1).
        let m = |name: &str| mem.get(name.as_bytes()).copied().unwrap_or_default();
        let total = m("MemTotal");
        let mib = |n: u64| n as f64 / 1024.;
        let available = m("MemAvailable");
        let swap = m("SwapTotal");
        let free = m("SwapFree");
        let memory = [
            format!(
                "MiB Mem : {:8.1} total, {:8.1} free, {:8.1} used, {:8.1} buff/cache",
                mib(total),
                mib(m("MemFree")),
                mib(total.saturating_sub(available)),
                mib(m("Buffers") + m("Cached") + m("SReclaimable"))
            ),
            format!(
                "MiB Swap: {:8.1} total, {:8.1} free, {:8.1} used. {:8.1} avail Mem",
                mib(swap),
                mib(free),
                mib(swap.saturating_sub(free)),
                mib(available)
            ),
        ];
        let uptime = fs::read_to_string(p.procfs().join("uptime"))?
            .split_ascii_whitespace()
            .next()
            .and_then(|s| s.parse::<f64>().ok())
            .ok_or(io::ErrorKind::InvalidData)?;
        let mut tasks = BTreeMap::new();
        let mut rows = Vec::new();
        let mut users = BTreeMap::new();
        for leader in p.select(|_| true)? {
            let pid = leader.pid;
            let selected = o.pids.is_empty() || o.pids.contains(&pid);
            let stats = if o.threads {
                let ids = match p.tasks(pid) {
                    Ok(ids) => ids,
                    Err(e) if gone(&e) => continue,
                    Err(e) => return Err(e),
                };
                if !selected && !ids.iter().any(|tid| o.pids.contains(tid)) {
                    continue;
                }
                let mut group = Vec::new();
                for tid in ids {
                    match p.task_stat(pid, tid) {
                        Ok(s) => group.push(s),
                        Err(e) if gone(&e) => continue,
                        Err(e) => return Err(e),
                    }
                }
                group
            } else if selected {
                vec![leader]
            } else {
                continue;
            };
            // proc_pid_status(5): second UID is effective. proc_pid_statm(5):
            // shared is the third page count, absent on pre-KB kernels.
            let mut status = p.status(pid).unwrap_or_default();
            let value = |field: &[u8], index: usize| {
                super::number::<u32>(
                    status
                        .get(field)?
                        .split(|b| b.is_ascii_whitespace())
                        .filter(|s| !s.is_empty())
                        .nth(index)?,
                )
            };
            let mut username = |uid: Option<u32>| match uid {
                Some(id) => users
                    .entry(id)
                    .or_insert_with(|| p.user(id).unwrap_or_else(|_| id.to_string().into_bytes()))
                    .clone(),
                None => b"?".to_vec(),
            };
            let user = username(value(b"Uid", 1));
            let status_number = match o.order.as_slice() {
                b"GID" => value(b"Gid", 1),
                b"RUID" => value(b"Uid", 0),
                b"SUID" => value(b"Uid", 2),
                b"NFD" => value(b"FdCount", 0),
                b"CODE" => value(b"VmCode", 0),
                b"RSLK" => value(b"VmLck", 0),
                _ => value(b"Uid", 1),
            };
            let group = |id: u32| p.group(id).unwrap_or_else(|_| id.to_string().into_bytes());
            let status_text: Rc<[u8]> = match o.order.as_slice() {
                b"GROUP" => value(b"Gid", 1).map(group).unwrap_or_default(),
                b"SUPGRPS" => status
                    .get(b"Groups".as_slice())
                    .into_iter()
                    .flat_map(|s| s.split(u8::is_ascii_whitespace))
                    .filter_map(super::number)
                    .map(group)
                    .collect::<Vec<_>>()
                    .join(&b','),
                b"RUSER" => username(value(b"Uid", 0)),
                b"SUSER" => username(value(b"Uid", 2)),
                b"SUPGIDS" => status.remove(b"Groups".as_slice()).unwrap_or_default(),
                b"EXE" => fs::read_link(p.process(pid).join("exe"))
                    .unwrap_or_default()
                    .into_os_string()
                    .into_encoded_bytes(),
                _ => Vec::new(),
            }
            .into();
            let shared = fs::read_to_string(p.process(pid).join("statm"))
                .ok()
                .and_then(|s| {
                    s.split_ascii_whitespace()
                        .nth(2)?
                        .parse::<u64>()
                        .ok()?
                        .checked_mul(4)
                });
            // A process may have many threads but only one argument vector.
            let args: Rc<[u8]> = p.cmdline(pid).unwrap_or_default().join(&b' ').into();
            for stat in stats {
                let ticks = (stat.field(14).unwrap_or(0) + stat.field(15).unwrap_or(0)) as u64;
                let key = (stat.pid, stat.field(22).unwrap_or(0));
                // top(1) Irix mode: one busy CPU is 100%, even on SMP.
                // Count from task creation for a new (task ID, start time) pair.
                let minor = stat.field(10).unwrap_or_default() as u64;
                let major = stat.field(12).unwrap_or_default() as u64;
                let [before, min, maj] = self.tasks.get(&key).copied().unwrap_or_default();
                let cpu = percent(ticks.saturating_sub(before), elapsed) * cores as f64;
                tasks.insert(key, [ticks, minor, major]);
                let children = if o.order == b"%CUC" {
                    stat.field(16).unwrap_or_default() + stat.field(17).unwrap_or_default()
                } else {
                    0
                };
                let age = (uptime * 100.0 - key.1 as f64).max(1.0);
                rows.push(Row {
                    stat,
                    tgid: pid,
                    status_number,
                    status_text: status_text.clone(),
                    faults: [minor.saturating_sub(min), major.saturating_sub(maj)],
                    utilization: (ticks as f64 + children as f64) / age,
                    user: user.clone(),
                    args: args.clone(),
                    shared,
                    ticks,
                    cpu,
                });
            }
        }
        self.tasks = tasks;
        self.cpus = current;
        Ok(Frame {
            title: title(p, uptime)?,
            cpus,
            memory,
            total,
            rows,
        })
    }
}
fn gone(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
    )
}

// Only display printable cells. Keep the bytes of each non-character.
fn cells(raw: &[u8], limit: usize) -> (Vec<u8>, usize) {
    let mut out = Vec::new();
    let mut width = 0;
    for (c, bytes) in bu_locale::units(raw) {
        let n = bu_locale::wcwidth(c).max(0) as usize;
        let n = if c.is_control() { 1 } else { n };
        if width + n > limit {
            break;
        }
        if c.is_control() {
            out.push(b'?')
        } else {
            out.extend_from_slice(bytes)
        }
        width += n;
    }
    (out, width)
}
pub fn clip(raw: &[u8], limit: usize) -> Vec<u8> {
    cells(raw, limit).0
}

fn memory_field(kib: u64, width: usize) -> String {
    let mut text = kib.to_string();
    let mut value = kib as f64;
    for suffix in ['m', 'g', 't', 'p', 'e'] {
        if text.len() <= width {
            break;
        }
        value /= 1024.;
        text = format!("{value:.1}{suffix}");
    }
    text
}

impl Frame {
    pub fn first(&self) -> Option<i32> {
        self.rows.first()?.stat.pid.try_into().ok()
    }
    pub fn lines(&mut self, o: &Options, width: usize) -> Vec<Vec<u8>> {
        self.rows.sort_by(|a, b| {
            let ord = a.compare(b, o);
            (if o.ascending { ord } else { ord.reverse() })
                .then_with(|| a.stat.pid.cmp(&b.stat.pid))
        });
        let mut counts = [0; 4];
        for r in &self.rows {
            counts[match r.stat.state {
                b'R' => 0,
                b'T' | b't' => 2,
                b'Z' => 3,
                _ => 1,
            }] += 1;
        }
        let [running, sleeping, stopped, zombie] = counts;
        let label = if o.threads { "Threads" } else { "Tasks" };
        let summary = format!(
            "{label}: {:3} total, {running:3} running, {sleeping:3} sleeping, \
             {stopped:3} stopped, {zombie:3} zombie",
            self.rows.len()
        );
        let mut lines = vec![self.title.as_bytes().to_vec(), summary.into_bytes()];
        if o.cores && self.cpus.len() > 1 {
            lines.extend_from_slice(&self.cpus[1..]);
        } else {
            lines.push(self.cpus[0].clone());
        }
        lines.extend(self.memory.iter().map(|s| s.as_bytes().to_vec()));
        lines.push(Vec::new());
        lines.push(
            b"    PID USER      PR  NI    VIRT    RES    SHR S  %CPU  %MEM     TIME+ COMMAND"
                .to_vec(),
        );
        for r in &self.rows {
            let mut line = format!("{:7} ", r.stat.pid).into_bytes();
            let (name, n) = cells(&r.user, 8);
            line.extend(name);
            line.extend(std::iter::repeat_n(b' ', 8 - n));
            let shared = r
                .shared
                .map(|v| memory_field(v, 6))
                .unwrap_or_else(|| "-".into());
            // Breenix pid_stat::USER_HZ = 100, TIME+ in hundredths.
            let time = format!(
                "{}:{:02}.{:02}",
                r.ticks / 6000,
                r.ticks / 100 % 60,
                r.ticks % 100
            );
            line.extend(
                format!(
                    " {:>3} {:3} {:>7} {:>6} {shared:>6} {} {:5.1} {:5.1} {time:>9} ",
                    if r.field(18) == -100 {
                        "rt".into()
                    } else {
                        r.field(18).to_string()
                    },
                    r.field(19),
                    memory_field((r.field(23) / 1024) as u64, 7),
                    memory_field(r.rss() as u64, 6),
                    r.stat.state as char,
                    r.cpu,
                    percent(r.rss() as u64, self.total)
                )
                .as_bytes(),
            );
            line.extend(clip(r.command(o.args), width));
            lines.push(line)
        }
        lines.into_iter().map(|l| clip(&l, width)).collect()
    }
}
