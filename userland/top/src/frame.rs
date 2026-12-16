use super::{
    fields::{Process, Row},
    window, Options, Window,
};
use bu_proc::Proc;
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
pub struct Frame {
    root: Proc,
    topology: std::cell::OnceCell<Option<super::topology::Topology>>,
    title: String,
    cpus: Vec<(Vec<u8>, Cpu)>,
    memory: [[u64; 4]; 2],
    first_pid: Option<i32>,
    total: u64,
    rows: Vec<Row>,
}

pub(super) fn percent(n: u64, total: u64) -> f64 {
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
            let process = Rc::new(Process::read(p, pid, &mut users));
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
                let age = (uptime * 100.0 - key.1 as f64).max(0.);
                rows.push(Row {
                    stat,
                    process: process.clone(),
                    faults: [minor.saturating_sub(min), major.saturating_sub(maj)],
                    age,
                    ticks,
                    children,
                    cpu,
                });
            }
        }
        self.tasks = tasks;
        self.cpus = current;
        Ok(Frame {
            topology: std::cell::OnceCell::new(),
            root: Proc::new(p.procfs().parent().unwrap()),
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

pub(super) fn memory_field(kib: u64, width: usize, scale: usize) -> String {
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
fn ordered<'a>(rows: &[&'a Row], o: &Window) -> Vec<(&'a Row, usize)> {
    if !o.forest {
        return rows.iter().map(|&r| (r, 0)).collect();
    }
    let ids = rows
        .iter()
        .map(|r| r.stat.pid)
        .collect::<std::collections::BTreeSet<_>>();
    let mut children = BTreeMap::<u32, Vec<&Row>>::new();
    let mut stack = Vec::new();
    for &row in rows.iter().rev() {
        let parent = if row.process.pid != row.stat.pid {
            row.process.pid
        } else {
            row.stat.ppid
        };
        if ids.contains(&parent) && parent != row.stat.pid {
            children.entry(parent).or_default().push(row);
        } else {
            stack.push((row, 0));
        }
    }
    if let Some(pid) = o.focus {
        stack = rows
            .iter()
            .find(|r| r.stat.pid == pid)
            .map(|&r| vec![(r, 0)])
            .unwrap_or_default();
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

// top(1) section 3b.
// Fixed widths from the captured batch table and top(1) §4a X.
// Reserve the headings first, then share remaining space among wide fields.
struct Table(Vec<(&'static str, usize)>);
impl Table {
    fn new(frame: &Frame, o: &Options, w: &Window, width: usize) -> Self {
        let mut cols = Vec::new();
        let mut room = width;
        let mut flex = Vec::new();
        for name in w.visible().skip(w.column) {
            let adjustable = match name {
                "GID" | "UID" | "RUID" | "SUID" | "LOGID" => 5,
                "USER" | "GROUP" | "SUSER" | "RUSER" | "TTY" | "Docker" | "LXC" => 8,
                "WCHAN" => 10,
                n if n.starts_with("ns") => 10,
                _ => 0,
            };
            let variable = matches!(
                name,
                "COMMAND" | "EXE" | "ENVIRON" | "SUPGIDS" | "SUPGRPS" | "CGROUPS"
            );
            let n = if adjustable > 0 {
                if o.extra_width >= 0 {
                    adjustable + o.extra_width as usize
                } else {
                    frame
                        .rows
                        .iter()
                        .map(|row| {
                            let data = row.value(&frame.root, w, name).format(
                                name,
                                width,
                                o,
                                frame.total,
                                1,
                            );
                            cells(&data, width).1
                        })
                        .max()
                        .unwrap_or(0)
                        .max(adjustable)
                }
            } else if variable {
                name.len().min(room)
            } else {
                match name {
                    "PID" | "PPID" | "PGRP" | "TPGID" | "TGID" | "SID" | "VIRT" => 7,
                    "PR" | "NI" | "CLS" => 3,
                    "S" => 1,
                    "%CPU" | "%MEM" => 5,
                    "TIME+" => 9,
                    "Flags" | "TIME" | "STARTED" | "ELAPSED" => 8,
                    _ => 6,
                }
            };
            if n == 0 || n > room || (!variable && n == room) {
                break;
            }
            if variable {
                flex.push(cols.len());
            }
            cols.push((name, n));
            room = room.saturating_sub(n + 1);
        }
        if !flex.is_empty() {
            let mut spare =
                width.saturating_sub(cols.iter().map(|(_, n)| n + 1).sum::<usize>() - 1);
            let mut count = flex.len();
            for i in flex {
                cols[i].1 += spare / count;
                spare -= spare / count;
                count -= 1;
            }
        }
        Self(cols)
    }

    fn line(
        &self,
        w: &Window,
        heading: bool,
        mut get: impl FnMut(&str, usize) -> Vec<u8>,
    ) -> Vec<u8> {
        let mut line = Vec::new();
        for &(name, n) in &self.0 {
            if !line.is_empty() {
                line.push(b' ');
            }
            let text = window::text(name);
            let mut raw = get(name, n);
            if !heading
                && w.suppress_zero
                && !text
                && matches!(raw.as_slice(), b"0" | b"0.0" | b"0.00")
            {
                raw.clear();
            }
            let (bytes, len) = truncated(&raw, n);
            let right = if text {
                !heading && w.text_right
            } else {
                heading || !w.numeric_left
            };
            let spaces = std::iter::repeat_n(b' ', n - len);
            let mark = w.mark_sort && name == w.order;
            if mark {
                line.extend(b"\x1b[7m");
            }
            if right {
                line.extend(spaces.clone());
            }
            line.extend(bytes);
            if !right {
                line.extend(spaces);
            }
            if mark {
                line.extend(b"\x1b[27m");
            }
        }
        line.truncate(line.trim_ascii_end().len());
        line
    }
}

fn adjacent(parts: &[Vec<u8>], width: usize) -> Vec<u8> {
    let n = width / parts.len();
    parts
        .iter()
        .map(|v| clip(v, n.saturating_sub(1)))
        .collect::<Vec<_>>()
        .join(&b' ')
}

impl Frame {
    fn cpu_lines(&self, w: &Options, width: usize, lines: &mut Vec<Vec<u8>>) {
        if !w.cores || self.cpus.len() < 2 {
            lines.push(cpu_line(&self.cpus[0].0, self.cpus[0].1, w.cpu_mode));
            return;
        }
        let mut items = Vec::new();
        let topology = if w.physical || w.hybrid != 0 {
            self.topology
                .get_or_init(|| {
                    super::topology::Topology::read(
                        &self.root,
                        w.smt_shift,
                        self.cpus[1..]
                            .iter()
                            .filter_map(|(label, _)| super::number(&label[3..])),
                    )
                })
                .as_ref()
        } else {
            None
        };
        if let Some(t) = topology.filter(|t| w.physical || t.hybrid) {
            for indices in t.groups.values() {
                if w.physical {
                    let mut total = [0; 8];
                    for &i in indices {
                        for (dst, v) in total.iter_mut().zip(self.cpus[i].1) {
                            *dst += v;
                        }
                    }
                    items.push(cpu_line(&self.cpus[indices[0]].0, total, w.cpu_mode));
                } else {
                    let big = indices.len() > 1;
                    if (w.hybrid == 2 && !big) || (w.hybrid == 3 && big) {
                        continue;
                    }
                    for &i in indices {
                        let mut line = cpu_line(&self.cpus[i].0, self.cpus[i].1, w.cpu_mode);
                        line[3] = if big { b'P' } else { b'E' };
                        items.push(line);
                    }
                }
            }
        } else {
            for group in self.cpus[1..].chunks(w.combine) {
                let mut label = group[0].0.clone();
                if group.len() > 1 {
                    label.push(b'-');
                    label.extend(&group.last().unwrap().0[3..]);
                }
                let mut sum = [0; 8];
                for (_, cpu) in group {
                    for (dst, val) in sum.iter_mut().zip(cpu) {
                        *dst += val;
                    }
                }
                items.push(cpu_line(&label, sum, w.cpu_mode));
            }
        }
        for group in items.chunks(w.adjacent) {
            lines.push(if group.len() == 1 {
                group[0].clone()
            } else {
                adjacent(group, width)
            });
        }
    }
    fn summary(&self, o: &Options, width: usize) -> Vec<Vec<u8>> {
        let mut counts = [0; 4];
        for r in self.rows.iter().filter(|r| r.process.matches(o)) {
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
            counts.iter().sum::<usize>()
        );
        let mut lines = Vec::new();
        if !o.hide_load {
            let mut title = self.title.as_bytes().to_vec();
            if o.alternate {
                title.splice(..3, o.name.iter().copied());
            }
            lines.push(title);
        }
        if o.cpu_mode != 3 {
            lines.push(summary.into_bytes());
            self.cpu_lines(o, width, &mut lines);
        }
        if o.mem_mode != 4 {
            let start = lines.len();
            let level = o.summary_scale;
            let unit = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"][level];
            for (i, values) in self.memory.iter().enumerate() {
                let name = if i == 0 { "Mem " } else { "Swap" };
                let label = format!("{unit} {name}:");
                if o.mem_mode == 3 && i == 1 {
                    break;
                }
                if matches!(o.mem_mode, 1 | 2) {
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
            if o.adjacent > 1 && lines.len() == start + 2 {
                let second = lines.pop().unwrap();
                lines[start] = adjacent(&[lines[start].clone(), second], width);
            }
        }
        for line in &mut lines {
            *line = o.style(0, clip(line, width));
        }
        lines.push(if o.coordinates {
            clip(
                format!("row {} column {}", o.offset.saturating_add(1), o.column + 1).as_bytes(),
                width,
            )
        } else {
            Vec::new()
        });
        lines
    }
    fn tasks(&self, o: &Options, w: &Window, width: usize) -> (Vec<u8>, Vec<(i32, Vec<u8>)>) {
        let prefix = if o.alternate {
            [w.name.as_slice(), b" "].concat()
        } else {
            Vec::new()
        };
        let table = Table::new(self, o, w, width.saturating_sub(cells(&prefix, width).1));
        let heading = table.line(w, true, |name, _| name.as_bytes().to_vec());
        let header = w.style(2, [clip(&prefix, width), heading].concat());
        let mut rows = self
            .rows
            .iter()
            .filter(|r| r.process.matches(w))
            .collect::<Vec<_>>();
        if w.ascending {
            rows.sort_by_cached_key(|r| (r.value(&self.root, w, w.order), r.stat.pid));
        } else {
            rows.sort_by_cached_key(|r| {
                (
                    std::cmp::Reverse(r.value(&self.root, w, w.order)),
                    r.stat.pid,
                )
            });
        }
        let cores = self.cpus.len().saturating_sub(1).max(1);
        let mut result = Vec::new();
        for (row, depth) in ordered(&rows, w) {
            if w.active && row.cpu == 0. {
                continue;
            }
            let cell = |name: &str, n: usize| {
                row.value(&self.root, w, name)
                    .format(name, n, o, self.total, cores)
            };
            if !w.predicates.iter().all(|p| {
                let n = table
                    .0
                    .iter()
                    .find(|(name, _)| *name == p.name)
                    .map_or(width, |(_, n)| *n);
                p.accepts(&cell(p.name, n))
            }) {
                continue;
            }
            let mut line = table.line(w, false, |name, n| {
                let bytes = cell(name, n);
                if name == "COMMAND" && depth > 0 {
                    [vec![b' '; depth.min(width) * 2], b"\x60- ".to_vec(), bytes].concat()
                } else {
                    bytes
                }
            });
            if !prefix.is_empty() {
                line = [vec![b' '; cells(&prefix, width).1], line].concat();
            }
            let running = w.highlight && row.stat.state == b'R';
            if running && (w.reverse || !w.no_bold) {
                let code = if w.reverse { b"\x1b[7m" } else { b"\x1b[1m" };
                line = [code.as_slice(), &line, b"\x1b[m"].concat();
            }
            result.push((
                row.stat.pid as i32,
                w.style(if running { 4 } else { 3 }, line),
            ));
        }
        (header, result)
    }
    pub fn first(&self) -> Option<i32> {
        self.first_pid
    }
    pub fn lines(&mut self, o: &Options, width: usize) -> Vec<Vec<u8>> {
        self.render(o, width, usize::MAX, None).0
    }
    pub fn interactive_lines(&mut self, o: &mut Options, width: usize) -> Vec<Vec<u8>> {
        self.screen(o, width, usize::MAX)
    }
    pub fn screen(&mut self, o: &mut Options, width: usize, height: usize) -> Vec<Vec<u8>> {
        if o.field_cursor.is_some() || o.palette.is_some() {
            let mut menu = if o.palette.is_some() {
                o.palette_menu()
            } else {
                o.field_menu()
            };
            let start = o
                .field_cursor
                .unwrap_or(0)
                .saturating_sub(height.saturating_sub(2));
            if start > 0 {
                menu.drain(1..=start);
            }
            return menu.into_iter().map(|l| clip(&l, width)).collect();
        }
        if o.inspect.is_some() {
            return o.inspect_lines(&self.root, width, height);
        }
        if o.combine > self.cpus.len().saturating_sub(1) {
            o.combine = 1;
        }
        let next = o.locate_next.take();
        let (mut lines, offset, page) = self.render(o, width, height, next);
        o.offset = offset;
        o.page = page;
        if let Some(key) = o.panel {
            let proc = self
                .rows
                .iter()
                .find(|r| Some(r.stat.pid as i32) == self.first_pid)
                .map(|r| r.process.as_ref());
            let panel = o.bottom(&self.root, proc, key, width, height);
            lines.truncate(height.saturating_sub(panel.len()));
            lines.extend(panel);
        }
        lines
    }
    fn render(
        &mut self,
        o: &Options,
        width: usize,
        height: usize,
        next: Option<bool>,
    ) -> (Vec<Vec<u8>>, usize, usize) {
        let mut lines = self.summary(o, width);
        let message = lines.len() - 1;
        self.first_pid = None;
        let mut offset = o.offset;
        let mut page = 0;
        let mut remaining = o.windows.iter().filter(|w| !w.off).count();
        for (i, w) in o.windows.iter().enumerate() {
            let current = i == o.current;
            if if o.alternate { w.off } else { !current } {
                continue;
            }
            let (heading, tasks) = self.tasks(o, w, width);
            let room = height.saturating_sub(lines.len());
            let allocation = if o.alternate {
                let n = room / remaining;
                remaining -= 1;
                n
            } else {
                room
            };
            if allocation == 0 {
                continue;
            }
            lines.push(heading);
            let limit = if w.limit == 0 {
                allocation - 1
            } else {
                w.limit.min(allocation - 1)
            };
            let mut skip = w.offset.min(tasks.len().saturating_sub(1));
            if current {
                if let Some(again) = next.filter(|_| !w.search.is_empty()) {
                    if let Some((at, _)) = tasks
                        .iter()
                        .enumerate()
                        .skip(skip + usize::from(again))
                        .find(|(_, (_, line))| line.windows(w.search.len()).any(|v| v == w.search))
                    {
                        skip = at;
                    } else {
                        let prefix = if again { b"another ".as_slice() } else { b"" };
                        lines[message] =
                            clip(&[prefix, b"\"", &w.search, b"\" not found"].concat(), width);
                    }
                }
                offset = skip;
                page = limit.min(tasks.len());
                if limit > 0 {
                    self.first_pid = tasks.get(skip).map(|r| r.0);
                }
            }
            lines.extend(
                tasks
                    .into_iter()
                    .skip(skip)
                    .take(limit)
                    .map(|(_, line)| line),
            );
        }
        (lines, offset, page)
    }
}
