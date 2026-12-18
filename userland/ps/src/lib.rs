//! Process snapshots per ps(1), proc_pid_stat(5) and proc_pid_status(5).
mod columns;
mod details;
mod options;
use bu_proc::{Proc, Stat};
use bu_time::{Timestamp, Zone};
use columns::Column;
use details::Details;
use options::Options;
use std::rc::Rc;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    time::SystemTime,
};

struct Row {
    tid: u32,
    stat: Stat,
    uid: u32,
    ruid: u32,
    gid: u32,
    rgid: u32,
    user: Vec<u8>,
    ruser: Vec<u8>,
    group: Vec<u8>,
    rgroup: Vec<u8>,
    args: Vec<u8>,
    cpu: i64,
    elapsed: i64,
    rss: i64,
    pcpu: f64,
    pmem: f64,
    short: String,
    long: Vec<u8>,
    started: String,
    bsdstart: String,
    details: Rc<Details>,
    summary: bool,
    task: bool,
    cumulative: bool,
}
impl Row {
    fn field(&self, n: usize) -> i64 {
        self.stat.field(n).unwrap_or_default() as i64
    }
}

fn names(file: &std::path::Path) -> BTreeMap<u32, Vec<u8>> {
    let mut map = BTreeMap::new();
    for line in fs::read(file).unwrap_or_default().split(|&b| b == b'\n') {
        let mut fields = line.split(|&b| b == b':');
        let name = fields.next().unwrap();
        if let Some(id) = fields
            .nth(1)
            .and_then(|s| std::str::from_utf8(s).ok()?.parse().ok())
        {
            map.entry(id).or_insert_with(|| name.to_vec());
        }
    }
    map
}

fn snapshot(proc: &Proc, me: u32, opt: &Options) -> io::Result<Vec<Row>> {
    let etc = proc.procfs().parent().unwrap().join("etc");
    let users = names(&etc.join("passwd"));
    let groups = names(&etc.join("group"));
    let name = |map: &BTreeMap<u32, Vec<u8>>, id: u32| {
        map.get(&id)
            .cloned()
            .unwrap_or_else(|| id.to_string().into_bytes())
    };
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let zone = Zone::load(std::env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc());
    let date = |t, fmt| {
        Timestamp::new(t, 0)
            .and_then(|v| zone.format(v, fmt))
            .unwrap_or_default()
    };
    let today = date(now, "%Y%m%d");
    // proc_uptime(5) seconds to the 100 Hz ticks of Breenix pid_stat::USER_HZ.
    let uptime = fs::read_to_string(proc.procfs().join("uptime"))?
        .split_whitespace()
        .next()
        .and_then(|v| v.parse::<f64>().ok())
        .ok_or_else(|| io::Error::other("invalid uptime"))?;
    let ticks = (uptime * 100.).round() as i64;
    let total = proc
        .meminfo()?
        .get(b"MemTotal".as_slice())
        .copied()
        .unwrap_or_default();
    let mut rows = Vec::new();
    let stats = if opt.quick.is_empty() {
        proc.select(|_| true)?
    } else {
        let mut selected = vec![];
        for &pid in &opt.quick {
            match proc.stat(pid) {
                Ok(s) if s.pid == pid => selected.push(s),
                Ok(_) => (),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                    ) => {}
                Err(e) => return Err(e),
            }
        }
        selected
    };
    let mut statuses = BTreeMap::new();
    let empty = Rc::new(Details::default());
    for stat in stats {
        let status = match proc.status(stat.pid) {
            Ok(status) => status,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::PermissionDenied
                        | io::ErrorKind::InvalidData
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        };
        let ids = |key: &[u8]| {
            let mut nums = std::str::from_utf8(status.get(key)?)
                .ok()?
                .split_whitespace();
            Some((
                nums.next()?.parse::<u32>().ok()?,
                nums.next()?.parse::<u32>().ok()?,
            ))
        };
        let (Some((ruid, uid)), Some((rgid, gid))) = (ids(b"Uid"), ids(b"Gid")) else {
            continue;
        };
        let pid = stat.pid;
        let process_name = stat.comm.clone();
        statuses.insert(pid, status);
        let cmdline = proc.cmdline(pid).unwrap_or_default().join(&b' ');
        let mut tids = if opt.threads {
            match proc.tasks(pid) {
                Ok(v) => v,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                    ) =>
                {
                    if opt.mixed {
                        vec![]
                    } else {
                        continue;
                    }
                }
                Err(e) => return Err(e),
            }
        } else {
            vec![pid]
        };
        // procfs omits terminated tasks. Keep the zombie visible under
        // its PID when there is no longer an LWP to read.
        let read_tasks = opt.threads && !tids.is_empty();
        if tids.is_empty() && (opt.mixed || stat.state == b'Z') {
            tids.push(pid);
        }
        if opt.mixed && read_tasks {
            tids.insert(0, pid)
        }
        let mut leader = Some(stat);
        for (index, tid) in tids.into_iter().enumerate() {
            let summary = opt.mixed && index == 0;
            let task = read_tasks && !summary;
            let mut stat = if task {
                match proc.task_stat(pid, tid) {
                    Ok(v) => v,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::NotFound
                                | io::ErrorKind::PermissionDenied
                                | io::ErrorKind::InvalidData
                        ) =>
                    {
                        continue
                    }
                    Err(e) => return Err(e),
                }
            } else {
                leader.take().unwrap()
            };
            // Breenix allocates TIDs monotonically and bu-proc sorts them.
            // The leader's scheduler name can predate exec. Use the process
            // command for it, keeping the task's own accounting and LWP.
            if task && index == usize::from(opt.mixed) {
                stat.comm.clone_from(&process_name);
            }
            // PID filters refer to the thread group, even on a task row.
            stat.pid = pid;
            let f = |n| stat.field(n).unwrap_or_default() as i64;
            let elapsed = (ticks - f(22)).max(0);
            let cpu = f(14) + f(15) + if opt.cumulative { f(16) + f(17) } else { 0 };
            let pcpu = cpu as f64 * 100. / elapsed.max(1) as f64;
            // proc_pid_stat(5) RSS is pages. Breenix uses 4 KiB user pages on both targets.
            let rss = f(24) * 4;
            let pmem = rss as f64 * 100. / total.max(1) as f64;
            let start = now - elapsed / 100;
            let day = date(start, "%Y%m%d");
            let short = date(
                start,
                if today == day {
                    "%H:%M"
                } else if today.get(..4) == day.get(..4) {
                    "%b%d"
                } else {
                    "%Y"
                },
            );
            let started = date(start, if elapsed / 100 < 86400 { "%T" } else { "%b %e" });
            let bsdstart = date(
                start,
                if elapsed / 100 < 86400 {
                    "%H:%M"
                } else {
                    "%b%d"
                },
            );
            // Only feed valid format spans to bu-time. Preserve literal non-UTF-8 bytes.
            let mut long = Vec::new();
            for chunk in opt
                .date
                .as_deref()
                .unwrap_or(b"%a %b %e %T %Y")
                .utf8_chunks()
            {
                long.extend(date(start, chunk.valid()).bytes());
                long.extend(chunk.invalid());
            }
            let mut args = cmdline.clone();
            if args.is_empty() {
                args = [b"[".as_slice(), &stat.comm, b"]"].concat();
                if stat.state == b'Z' {
                    args.extend(b" <defunct>")
                }
            }
            rows.push(Row {
                tid,
                stat,
                uid,
                ruid,
                gid,
                rgid,
                user: name(&users, uid),
                ruser: name(&users, ruid),
                group: name(&groups, gid),
                rgroup: name(&groups, rgid),
                cpu,
                elapsed,
                rss,
                pcpu,
                pmem,
                short,
                long,
                started,
                bsdstart,
                summary,
                task,
                details: empty.clone(),
                cumulative: opt.cumulative,
                args,
            });
        }
    }
    if opt.quick.is_empty() {
        let caller = rows
            .iter()
            .find(|r| r.stat.pid == me)
            .ok_or_else(|| io::Error::other("missing caller status"))?;
        let (uid, tty) = (caller.uid, caller.stat.tty);
        // In mixed mode select the process once, including differently named tasks.
        let mut selected = false;
        rows.retain(|r| {
            if !opt.mixed || r.summary {
                selected = opt.matches(r, uid, tty);
            }
            selected
        });
    }
    // Read optional files only for selected processes, before sorting.
    let mut details = BTreeMap::new();
    for row in &mut rows {
        let pid = row.stat.pid;
        row.details = details
            .entry(pid)
            .or_insert_with(|| {
                Rc::new(Details::read(
                    proc,
                    pid,
                    opt,
                    &statuses[&pid],
                    &users,
                    &groups,
                ))
            })
            .clone();
    }
    if !opt.quick.is_empty() {
        return Ok(rows);
    }
    // A mixed listing sorts process summaries and keeps their tasks adjacent.
    let mut tasks = BTreeMap::<u32, Vec<Row>>::new();
    if opt.mixed {
        let (processes, threads): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| !r.task);
        rows = processes;
        for r in threads {
            tasks.entry(r.stat.pid).or_default().push(r)
        }
    }
    rows.sort_by(|a, b| {
        for (col, desc) in &opt.sort {
            let order = col.compare(a, b);
            if !order.is_eq() {
                return if *desc { order.reverse() } else { order };
            }
        }
        if opt.forest {
            a.field(22).cmp(&b.field(22))
        } else {
            std::cmp::Ordering::Equal
        }
    });
    if opt.mixed {
        rows = rows
            .into_iter()
            .flat_map(|r| {
                let children = tasks.remove(&r.stat.pid).unwrap_or_default();
                std::iter::once(r).chain(children)
            })
            .collect();
    }
    Ok(rows)
}

fn line(out: &mut dyn Write, opt: &Options, row: Option<&Row>, prefix: &[u8]) -> io::Result<()> {
    let mut buf = Vec::new();
    for (i, col) in opt.columns.iter().enumerate() {
        let v = match row {
            Some(r) => col.render(r, opt, prefix, i + 1 == opt.columns.len()),
            None => col.header.clone(),
        };
        let pad = col.width.saturating_sub(v.len());
        if i > 0 {
            buf.push(opt.delimiter.unwrap_or(b' '))
        }
        if !col.left && opt.delimiter.is_none() {
            buf.resize(buf.len() + pad, b' ')
        }
        // Fixed fields may exceed the terminal. Only clip trailing text
        // when there is space left for it.
        if row.is_some() && col.left && i + 1 == opt.columns.len() {
            if let Some(width) = opt.width.filter(|&w| w > buf.len()) {
                buf.extend(v.into_iter().take(width - buf.len()));
                continue;
            }
        }
        buf.extend(v);
        if col.left && i + 1 < opt.columns.len() && opt.delimiter.is_none() {
            buf.resize(buf.len() + pad, b' ')
        }
    }
    out.write_all(&buf)?;
    out.write_all(b"\n")
}

fn execute(
    proc: &Proc,
    me: u32,
    args: Vec<&[u8]>,
    width: Option<usize>,
    out: &mut dyn Write,
) -> io::Result<bool> {
    let opt = Options::parse(args, width)?;
    if opt.list_fields {
        for &(key, header, _, _) in columns::FIELDS {
            writeln!(out, "{key:13}{header}")?;
        }
        return Ok(true);
    }
    if let Some(info) = opt.info {
        bu_diag::stdout(|out| writeln!(out, "{info}"))?;
        return Ok(true);
    }
    let rows = snapshot(proc, me, &opt)?;
    let headings = !opt.hide && opt.columns.iter().any(|c| !c.header.is_empty());
    if headings {
        line(out, &opt, None, b"")?
    }
    let page = opt.height.unwrap_or(24).saturating_sub(1).max(1);
    let mut printed = 0usize;
    let mut emit = |r: &Row, prefix: &[u8]| -> io::Result<()> {
        if headings && opt.repeat && printed > 0 && printed % page == 0 {
            line(out, &opt, None, b"")?
        }
        printed += 1;
        line(out, &opt, Some(r), prefix)
    };
    if !opt.forest {
        for r in &rows {
            emit(r, b"")?
        }
        return Ok(!rows.is_empty());
    }
    let mut children = BTreeMap::<u32, Vec<&Row>>::new();
    let ids: BTreeSet<_> = rows.iter().map(|r| r.stat.pid).collect();
    for r in &rows {
        children.entry(r.stat.ppid).or_default().push(r)
    }
    let mut seen = BTreeSet::new();
    // Start with selected roots. A second pass catches cycles due to PID reuse.
    for root in rows
        .iter()
        .filter(|r| !ids.contains(&r.stat.ppid))
        .chain(&rows)
    {
        let mut stack = vec![(root, Vec::new(), false, false)];
        while let Some((r, mut indent, child, more)) = stack.pop() {
            if !seen.insert(r.tid) {
                continue;
            }
            if child && opt.indent {
                indent.extend(b"  ");
                emit(r, &indent)?;
            } else if child {
                indent.extend(b" \\_ ");
                emit(r, &indent)?;
                indent.truncate(indent.len() - 4);
                indent.extend(if more { b" |  " } else { b"    " });
            } else {
                emit(r, b"")?
            }
            if r.tid != r.stat.pid {
                continue;
            }
            if let Some(kids) = children.get(&r.stat.pid) {
                for (i, &kid) in kids.iter().enumerate().rev() {
                    stack.push((
                        kid,
                        indent.clone(),
                        opt.indent || r.stat.pid != 1,
                        i + 1 < kids.len(),
                    ))
                }
            }
        }
    }
    Ok(!rows.is_empty())
}

#[cfg(test)]
mod tests;

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("ps: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let args: Vec<_> = argv.skip(1).collect();
    let words = args.iter().map(|arg| arg.as_encoded_bytes()).collect();
    use std::{io::IsTerminal, os::fd::AsFd};
    let width = std::env::var("COLUMNS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .or_else(|| {
            io::stdout()
                .is_terminal()
                .then(|| bu_sys::terminal_columns(io::stdout().as_fd()))
                .flatten()
                .filter(|&n| n > 0)
                .map(usize::from)
        });
    match execute(
        &Proc::new("/"),
        std::process::id(),
        words,
        width,
        &mut io::stdout().lock(),
    ) {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::FAILURE,
        Err(e) => {
            if e.to_string() == "empty PID list" {
                eprintln!("error: list of process IDs must follow -p\n\nUsage:\n ps [options]\n\n Try 'ps --help <simple|list|output|threads|misc|all>'\n  or 'ps --help <s|l|o|t|m|a>'\n for additional help text.\n\nFor more details see ps(1).");
                return std::process::ExitCode::FAILURE;
            }
            bu_diag::Diagnostics("ps").error(e, bu_diag::FAILURE)
        }
    }
}
