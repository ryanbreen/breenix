use super::Options;
use bu_proc::{Proc, Stat};
use bu_time::{Timestamp, Zone};
use std::{collections::BTreeMap, fs, io, rc::Rc, time::SystemTime};

// proc_stat(5): guest and guest_nice are already charged to user and nice.
type Cpu = [u64; 8];
#[derive(Default)]
pub struct History {
    snapshot: u64,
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
    children: u64,
    extra: Option<u64>,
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
    fn time(&self, o: &Options) -> u64 {
        self.ticks
            .saturating_add(if o.cumulative { self.children } else { 0 })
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
            b"TIME" | b"TIME+" => self.time(o).cmp(&b.time(o)),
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
            b"FLAGS" => self.field(9).cmp(&b.field(9)),
            b"ENVIRON" => self.status_text.cmp(&b.status_text),
            b"%CPU" => self.cpu.total_cmp(&b.cpu),
            _ => self.extra.cmp(&b.extra),
        }
    }
}
pub struct Frame {
    title: String,
    cpus: Vec<(Vec<u8>, Cpu)>,
    memory: [[u64; 4]; 2],
    first_pid: Option<i32>,
    total: u64,
    rows: Vec<Row>,
}

// Additional sort counters follow proc_pid_status(5), proc_pid_io(5)
// and proc_pid_smaps(5). Missing values sort before measured ones in ascending order.
fn counter(p: &Proc, pid: u32, fields: &bu_proc::Fields, key: &[u8]) -> Option<u64> {
    let get = |map: &bu_proc::Fields, k: &[u8]| {
        super::number::<u64>(
            map.get(k)?
                .trim_ascii()
                .split(u8::is_ascii_whitespace)
                .next()?,
        )
    };
    match key {
        b"DATA" => get(fields, b"VmData")?.checked_add(get(fields, b"VmStk")?),
        b"RSAN" => get(fields, b"RssAnon"),
        b"RSFD" => get(fields, b"RssFile"),
        b"RSSH" => get(fields, b"RssShmem"),
        b"SWAP" => get(fields, b"VmSwap"),
        b"USED" => get(fields, b"VmRSS")?.checked_add(get(fields, b"VmSwap")?),
        b"IOR" | b"IOW" | b"IOROP" | b"IOWOP" => {
            let name = match key {
                b"IOR" => b"read_bytes:".as_slice(),
                b"IOW" => b"write_bytes:",
                b"IOROP" => b"syscr:",
                _ => b"syscw:",
            };
            fs::read(p.process(pid).join("io"))
                .ok()?
                .split(|b| *b == b'\n')
                .find_map(|line| super::number(line.strip_prefix(name)?.trim_ascii()))
        }
        b"RSS" | b"PSS" | b"PSAN" | b"PSFD" | b"PSSH" | b"USS" => {
            let name = match key {
                b"RSS" => b"Rss".as_slice(),
                b"PSS" => b"Pss",
                b"PSAN" => b"Pss_Anon",
                b"PSFD" => b"Pss_File",
                _ => b"Pss_Shmem",
            };
            p.smaps(pid).ok()?.iter().try_fold(0u64, |n, m| {
                let value = if key == b"USS" {
                    get(&m.details, b"Private_Clean")?
                        .checked_add(get(&m.details, b"Private_Dirty")?)?
                } else {
                    get(&m.details, name)?
                };
                n.checked_add(value)
            })
        }
        _ => None,
    }
}

fn percent(n: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        100.0 * n as f64 / total as f64
    }
}
fn cpu_line(label: &[u8], delta: Cpu, mode: u8) -> Vec<u8> {
    let total = delta.iter().sum();
    let [us, ni, sy, id, wa, hi, si, st] = delta.map(|n| percent(n, total));
    let suffix = std::str::from_utf8(&label[3..]).unwrap_or_default();
    let suffix = if suffix.is_empty() { "(s)" } else { suffix };
    let label = format!("%Cpu{suffix:<3}:");
    if mode != 0 {
        return graph(&label, 100. - id, mode);
    }
    // Column stops and summary padding from the Linux batch capture.
    let mut line = label;
    for (value, name) in [
        (us, "us"),
        (sy, "sy"),
        (ni, "ni"),
        (id, "id"),
        (wa, "wa"),
        (hi, "hi"),
        (si, "si"),
        (st, "st"),
    ] {
        line.push_str(&format!("{value:5.1} {name},"));
    }
    line.pop();
    format!("{line:<80}").into_bytes()
}

fn graph(label: &str, value: f64, mode: u8) -> Vec<u8> {
    let cells = (value.clamp(0., 100.) * 0.4).round() as usize;
    let fill = if mode == 1 { "|" } else { "#" };
    format!("{label} {value:5.1}% [{:<40}]", fill.repeat(cells)).into_bytes()
}

fn title(p: &Proc, uptime: f64, boot: Option<u64>) -> io::Result<String> {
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
    let stamp = Timestamp::new(
        boot.map_or(now.as_secs(), |t| t.saturating_add(uptime as u64)) as i64,
        0,
    )
    .and_then(|t| zone.format(t, "%T"))
    .unwrap_or_default();
    let hours = minutes / 60 % 24;
    let elapsed = if hours == 0 {
        format!("{} min", minutes % 60)
    } else {
        format!("{hours:2}:{:02}", minutes % 60)
    };
    // Breenix has no utmp sessions.
    Ok(format!(
        "top - {stamp} up {prefix}{elapsed},  0 users,  load average: {a:.2}, {b:.2}, {c:.2}"
    ))
}

impl History {
    pub fn start(
        p: &Proc,
        o: &Options,
        wait: impl FnOnce(u64) -> io::Result<()>,
    ) -> io::Result<Self> {
        let mut history = Self::default();
        history.resample(p, o, wait)?;
        Ok(history)
    }

    // A newly visible task may already have a lifetime of CPU ticks.
    // Take the baseline in the new selection, preserving replay position.
    pub fn resample(
        &mut self,
        p: &Proc,
        o: &Options,
        wait: impl FnOnce(u64) -> io::Result<()>,
    ) -> io::Result<()> {
        self.read(p, o)?;
        wait(200_000_000)
    }

    pub fn read(&mut self, p: &Proc, o: &Options) -> io::Result<Frame> {
        let snapshot;
        let p = if o.readonly {
            snapshot = Proc::new(p.procfs().parent().unwrap().join(self.snapshot.to_string()));
            self.snapshot += 1;
            &snapshot
        } else {
            p
        };
        let mut current = BTreeMap::new();
        let mut cpus = Vec::new();
        let mut elapsed = 0;
        let mut boot = None;
        for (key, values) in p.system_stat()? {
            if key == b"btime" && o.readonly {
                boot = values.first().copied();
            }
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
            cpus.push((key.clone(), delta));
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
        let available = m("MemAvailable");
        let swap = m("SwapTotal");
        let free = m("SwapFree");
        let memory = [
            [
                total,
                m("MemFree"),
                total.saturating_sub(available),
                m("Buffers") + m("Cached") + m("SReclaimable"),
            ],
            [swap, free, swap.saturating_sub(free), available],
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
            if let Some(filter) = &o.filter {
                let matched =
                    (0..4).any(|i| (filter.any || i == 1) && value(b"Uid", i) == Some(filter.uid));
                if matched == filter.invert {
                    continue;
                }
            }
            let extra = counter(p, pid, &status, &o.order);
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
                b"ENVIRON" => fs::read(p.process(pid).join("environ")).unwrap_or_default(),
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
                let children = (stat.field(16).unwrap_or_default()
                    + stat.field(17).unwrap_or_default())
                .max(0) as u64;
                let lifetime = if o.order == b"%CUC" {
                    ticks.saturating_add(children)
                } else {
                    ticks
                };
                let age = (uptime * 100.0 - key.1 as f64).max(1.0);
                rows.push(Row {
                    stat,
                    tgid: pid,
                    status_number,
                    status_text: status_text.clone(),
                    faults: [minor.saturating_sub(min), major.saturating_sub(maj)],
                    utilization: lifetime as f64 / age,
                    user: user.clone(),
                    args: args.clone(),
                    shared,
                    ticks,
                    children,
                    extra,
                    cpu,
                });
            }
        }
        self.tasks = tasks;
        self.cpus = current;
        Ok(Frame {
            title: title(p, uptime, boot)?,
            first_pid: None,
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
fn truncated(raw: &[u8], limit: usize) -> (Vec<u8>, usize) {
    let result = cells(raw, limit);
    if result.0.len() >= raw.len() || limit == 0 {
        return result;
    }
    let (mut bytes, n) = cells(raw, limit - 1);
    bytes.push(b'+');
    (bytes, n + 1)
}
pub fn clip(raw: &[u8], limit: usize) -> Vec<u8> {
    cells(raw, limit).0
}

fn memory_field(kib: u64, width: usize, scale: usize) -> String {
    let mut text = kib.to_string();
    let mut value = kib as f64;
    for (level, suffix) in ['m', 'g', 't', 'p', 'e'].into_iter().enumerate() {
        if level >= scale && text.len() <= width {
            break;
        }
        value /= 1024.;
        text = format!("{value:.1}{suffix}");
    }
    text
}

// Preserve sibling sort order and bound traversal even when a procfs
// snapshot straddles a reparenting or PID reuse.
fn ordered<'a>(rows: &'a [Row], o: &Options) -> Vec<(&'a Row, usize)> {
    if !o.forest {
        return rows.iter().map(|r| (r, 0)).collect();
    }
    let ids = rows
        .iter()
        .map(|r| r.stat.pid)
        .collect::<std::collections::BTreeSet<_>>();
    let mut children = BTreeMap::<u32, Vec<&Row>>::new();
    let mut stack = Vec::new();
    for row in rows.iter().rev() {
        let parent = if row.tgid != row.stat.pid {
            row.tgid
        } else {
            row.stat.ppid
        };
        if ids.contains(&parent) && parent != row.stat.pid {
            children.entry(parent).or_default().push(row);
        } else {
            stack.push((row, 0));
        }
    }
    let mut result = Vec::new();
    while let Some((row, depth)) = stack.pop() {
        result.push((row, depth));
        if !o.collapsed.contains(&row.stat.pid) {
            if let Some(group) = children.remove(&row.stat.pid) {
                stack.extend(group.into_iter().map(|child| (child, depth + 1)));
            }
        }
    }
    result
}

// top(1) section 3b. Fixed columns occupy whole fields, COMMAND takes
// the remaining cells. Keep byte lengths separate from display widths.
struct Table(Vec<(usize, usize)>);
impl Table {
    fn new(o: &Options, width: usize) -> Self {
        let mut columns = Vec::new();
        let mut used = 0;
        for (i, (_, start)) in super::COLUMNS.iter().enumerate().skip(o.column) {
            if o.hidden[i] {
                continue;
            }
            let n = super::COLUMNS
                .get(i + 1)
                .map_or(width.saturating_sub(used), |(_, next)| next - start - 1);
            if used + n > width || (used + n == width && i != 11) || n == 0 {
                break;
            }
            columns.push((i, n));
            used += n + 1;
        }
        Self(columns)
    }
    fn assemble(&self, o: &Options, fields: &[Vec<u8>], heading: bool) -> Vec<u8> {
        let mut line = Vec::new();
        for &(i, n) in &self.0 {
            if !line.is_empty() {
                line.push(b' ');
            }
            let text = matches!(i, 1 | 7 | 11);
            let mut raw = fields[i].as_slice();
            if !heading && o.suppress_zero && !text && matches!(raw, b"0" | b"0.0") {
                raw = b"";
            }
            let (bytes, len) = truncated(raw, n);
            let right = if text {
                !heading && o.text_right
            } else {
                heading || !o.numeric_left
            };
            let spaces = std::iter::repeat_n(b' ', n - len);
            if right {
                line.extend(spaces.clone());
            }
            line.extend(bytes);
            if !right {
                line.extend(spaces);
            }
        }
        line.truncate(line.trim_ascii_end().len());
        line
    }
}

impl Frame {
    pub fn first(&self) -> Option<i32> {
        self.first_pid
    }
    pub fn lines(&mut self, o: &Options, width: usize) -> Vec<Vec<u8>> {
        self.render(o, width).0
    }

    pub fn interactive_lines(&mut self, o: &mut Options, width: usize) -> Vec<Vec<u8>> {
        let Some(next) = o.locate_next.take() else {
            return self.lines(o, width);
        };
        // Locate is a one-time scroll. Commit the new offset only on a hit.
        let limit = std::mem::take(&mut o.limit);
        let (lines, first) = self.render(o, width);
        o.limit = limit;
        let found = lines[first..]
            .iter()
            .enumerate()
            .skip(usize::from(next))
            .find(|(_, line)| line.windows(o.search.len()).any(|v| v == o.search));
        if let Some((distance, _)) = found {
            o.offset += distance;
            return self.lines(o, width);
        }
        let mut view = self.lines(o, width);
        let prefix = if next { b"another ".as_slice() } else { b"" };
        view[first - 2] = clip(&[prefix, b"\"", &o.search, b"\" not found"].concat(), width);
        view
    }

    fn render(&mut self, o: &Options, width: usize) -> (Vec<Vec<u8>>, usize) {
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
        let mut lines = Vec::new();
        if !o.hide_load {
            lines.push(self.title.as_bytes().to_vec());
        }
        if o.cpu_mode != 3 {
            lines.push(summary.into_bytes());
            let range = if o.cores && self.cpus.len() > 1 {
                &self.cpus[1..]
            } else {
                &self.cpus[..1]
            };
            for (label, delta) in range {
                lines.push(cpu_line(label, *delta, o.cpu_mode));
            }
        }
        if o.mem_mode != 3 {
            let level = o.summary_scale;
            let unit = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"][level];
            for (i, values) in self.memory.iter().enumerate() {
                let name = if i == 0 { "Mem " } else { "Swap" };
                let label = format!("{unit} {name}:");
                if o.mem_mode != 0 {
                    lines.push(graph(&label, percent(values[2], values[0]), o.mem_mode));
                    continue;
                }
                let [total, free, used, last] = values.map(|v| {
                    if level == 0 {
                        format!("{v:8}")
                    } else {
                        format!("{:8.1}", v as f64 / 1024f64.powi(level as i32))
                    }
                });
                let tail = if i == 0 {
                    format!(", {last} buff/cache     ")
                } else {
                    format!(". {last} avail Mem ")
                };
                lines.push(
                    format!("{label} {total} total, {free} free, {used} used{tail}").into_bytes(),
                );
            }
        }
        lines.push(if o.coordinates {
            format!("row {} column {}", o.offset.saturating_add(1), o.column + 1).into_bytes()
        } else {
            Vec::new()
        });
        let table = Table::new(o, width);
        let names = super::COLUMNS.map(|(name, _)| name.as_bytes().to_vec());
        let heading = table.assemble(o, &names, true);
        lines.push(heading);
        self.first_pid = None;
        let limit = if o.limit == 0 { usize::MAX } else { o.limit };
        let cores = self.cpus.len().saturating_sub(1).max(1);
        let mut skip = o.offset;
        let mut shown = 0;
        let first_task = lines.len();
        for (r, depth) in ordered(&self.rows, o) {
            if o.active && r.cpu == 0. {
                continue;
            }
            let shared = r
                .shared
                .map(|v| memory_field(v, 6, o.task_scale))
                .unwrap_or_else(|| "-".into());
            // Breenix pid_stat::USER_HZ = 100, TIME+ in hundredths.
            let time = format!(
                "{}:{:02}.{:02}",
                r.time(o) / 6000,
                r.time(o) / 100 % 60,
                r.time(o) % 100
            );
            let mut command = Vec::new();
            if depth > 0 {
                command.resize(depth.min(width) * 2, b' ');
                command.extend(b"\x60- ");
            }
            command.extend_from_slice(r.command(o.args));
            let cpu = if o.solaris {
                r.cpu / cores as f64
            } else {
                r.cpu
            };
            let fields = [
                r.stat.pid.to_string().into_bytes(),
                r.user.clone(),
                if r.field(18) == -100 {
                    b"rt".to_vec()
                } else {
                    r.field(18).to_string().into_bytes()
                },
                r.field(19).to_string().into_bytes(),
                memory_field((r.field(23) / 1024) as u64, 7, o.task_scale).into_bytes(),
                memory_field(r.rss() as u64, 6, o.task_scale).into_bytes(),
                shared.into_bytes(),
                vec![r.stat.state],
                format!("{cpu:.1}").into_bytes(),
                format!("{:.1}", percent(r.rss() as u64, self.total)).into_bytes(),
                time.into_bytes(),
                command,
            ];
            if !o.predicates.iter().all(|p| p.accepts(&fields[p.index])) {
                continue;
            }
            let line = table.assemble(o, &fields, false);
            if skip > 0 {
                skip -= 1;
                continue;
            }
            if shown >= limit {
                break;
            }
            shown += 1;
            if self.first_pid.is_none() {
                self.first_pid = r.stat.pid.try_into().ok();
            }
            let style: &[u8] = if o.highlight && r.stat.state == b'R' {
                if o.reverse {
                    b"\x1b[7m".as_slice()
                } else {
                    b"\x1b[1m"
                }
            } else if o.color {
                b"\x1b[32m"
            } else {
                b""
            };
            lines.push(if style.is_empty() {
                line
            } else {
                [style, &line, b"\x1b[m"].concat()
            });
        }
        for line in &mut lines[..first_task - 1] {
            *line = clip(line, width);
        }
        if o.mark_sort {
            let header = &mut lines[first_task - 1];
            if let Some((start, end)) = table
                .0
                .iter()
                .scan(0, |pos, &(i, n)| {
                    let start = *pos;
                    *pos += n + 1;
                    Some((i, start, *pos - 1))
                })
                .find(|(i, _, _)| super::COLUMNS[*i].0.as_bytes() == o.order)
                .map(|(_, a, b)| (a, b.min(header.len())))
            {
                header.splice(end..end, b"\x1b[m".iter().copied());
                header.splice(start..start, b"\x1b[7m".iter().copied());
            }
        }
        (lines, first_task)
    }
}
