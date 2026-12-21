use super::*;
use std::{collections::BTreeSet, io::Read};

#[test]
fn list_full_keeps_empty_arguments_and_non_utf8() {
    let mut output = Vec::new();
    let argv = [b"tool".to_vec(), vec![], vec![0xff]];
    write_args(&mut output, b"tool", &argv, false).unwrap();
    assert_eq!(output, b" tool  \xff");
}

fn write_args(out: &mut impl Write, comm: &[u8], argv: &[Vec<u8>], quote: bool) -> io::Result<()> {
    if argv.is_empty() {
        out.write_all(b" [")?;
        out.write_all(comm)?;
        out.write_all(b"]")?;
    }
    for arg in argv {
        out.write_all(b" ")?;
        if quote {
            out.write_all(&bu_quote::Style::Shell.quote_bytes(arg))?
        } else {
            out.write_all(arg)?
        }
    }
    Ok(())
}

/// The selector options. Only pgrep lists names and arguments (pgrep(1)),
/// so pkill and pidwait reject -l and -a as unknown, as the reference does.
pub fn options(list: bool) -> Vec<Spec> {
    let mut table = vec![
        Spec::new("env", None, Required),
        Spec::new("lightweight", Some('w'), Flag),
        Spec::new("logpidfile", Some('L'), Flag),
        Spec::new("queue", Some('q'), Required),
        Spec::new("ignore-ancestors", Some('A'), Flag),
        Spec::new("count", Some('c'), Flag),
        Spec::new("delimiter", Some('d'), Required),
        Spec::new("echo", Some('e'), Flag),
        Spec::new("full", Some('f'), Flag),
        Spec::new("pidfile", Some('F'), Required),
        Spec::new("pgroup", Some('g'), Required),
        Spec::new("group", Some('G'), Required),
        Spec::new("require-handler", Some('H'), Flag),
        Spec::new("ignore-case", Some('i'), Flag),
        Spec::new("mrelease", Some('m'), Flag),
        Spec::new("newest", Some('n'), Flag),
        Spec::new("oldest", Some('o'), Flag),
        Spec::new("older", Some('O'), Required),
        Spec::new("pid", Some('p'), Required),
        Spec::new("parent", Some('P'), Required),
        Spec::new("shell-quote", Some('Q'), Flag),
        Spec::new("runstates", Some('r'), Required),
        Spec::new("session", Some('s'), Required),
        Spec::new("terminal", Some('t'), Required),
        Spec::new("euid", Some('u'), Required),
        Spec::new("uid", Some('U'), Required),
        Spec::new("inverse", None, Flag),
        Spec::new("exact", Some('x'), Flag),
        Spec::new("cgroup", None, Required),
        Spec::new("nslist", None, Required),
        Spec::new("quiet", None, Flag),
        Spec::new("signal", None, Required),
        Spec::new("ns", None, Required),
    ];
    if list {
        table.push(Spec::new("list-full", Some('a'), Flag));
        table.push(Spec::new("list-name", Some('l'), Flag));
    }
    table
}

pub const HELP: &str =
    "Filter by process name or use -f for the command line. -x requires a whole match.
-i folds case, -A skips ancestors, -n picks the newest and -o the oldest.
-P parent  -p PID  -F PID file  -g group ID  -s session  -t terminal
-u effective user  -U real user  -G real group  -r states  -O minimum age in seconds
-H require a handler for --signal (default TERM)  -c print a count
pgrep: -l show names, -a show arguments, -Q quote them, -d set a separator, --quiet omit output
--env NAME[=VALUE],... selects by environment, --cgroup PATH,... by cgroup v2 path.
-L requires a locked -F file.
pgrep and pidwait: -w selects individual threads.
pkill: -q INTEGER queues a value. -SIGNAL or --signal selects the signal, -e reports deliveries
Use --inverse for the complement (-v also works outside pkill).";

#[derive(Default)]
struct Filter<'a> {
    env: Vec<&'a [u8]>,
    cgroup: Vec<&'a [u8]>,
    parent: Vec<u32>,
    pid: Vec<u32>,
    group: Vec<u32>,
    session: Vec<u32>,
    uid: Vec<u32>,
    euid: Vec<u32>,
    gid: Vec<u32>,
    states: Vec<u8>,
    tty: Vec<&'a [u8]>,
    handler: Option<i32>,
    before: Option<i128>,
}

fn includes(ids: &[u32], value: Option<u32>) -> bool {
    ids.is_empty() || value.is_some_and(|id| ids.contains(&id))
}

impl Filter<'_> {
    fn accepts(&self, proc: &Proc, pid: u32, row: &Stat) -> bool {
        // proc_pid_stat(5): pgrp, session and sigcatch. proc_pid_status(5):
        // the first two UID columns are real and effective respectively.
        let field = |n| row.field(n).and_then(|v| u32::try_from(v).ok());
        includes(&self.parent, Some(row.ppid))
            && includes(&self.pid, Some(pid))
            && includes(&self.group, field(5))
            && includes(&self.session, field(6))
            && (self.states.is_empty() || self.states.contains(&row.state))
            && (self.tty.is_empty() || self.tty.contains(&bu_proc::terminal(row.tty).as_bytes()))
            && self.before.is_none_or(|limit| start(row) < limit)
            && self.handler.is_none_or(|sig| {
                sig > 0
                    && row
                        .field(34)
                        .is_some_and(|mask| mask & (1i128 << (sig - 1)) != 0)
            })
            && (self.uid.is_empty() || includes(&self.uid, owner(proc, pid, b"Uid", 0)))
            && (self.euid.is_empty() || includes(&self.euid, owner(proc, pid, b"Uid", 1)))
            && (self.gid.is_empty() || includes(&self.gid, owner(proc, pid, b"Gid", 0)))
            && (self.cgroup.is_empty() || self.in_cgroup(proc, pid))
    }
    // cgroups(7): the cgroup v2 line of /proc/PID/cgroup is "0::PATH". An
    // unreadable file names no cgroup, so the process is not selected.
    fn in_cgroup(&self, proc: &Proc, pid: u32) -> bool {
        proc.read(format!("{pid}/cgroup")).is_ok_and(|data| {
            data.split(|&b| b == b'\n')
                .filter_map(|line| line.strip_prefix(b"0::"))
                .any(|path| self.cgroup.contains(&path))
        })
    }
}

#[derive(Debug)]
pub(super) struct Unlocked;
impl std::fmt::Display for Unlocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("pidfile not locked")
    }
}
impl std::error::Error for Unlocked {}

fn locked(file: &fs::File) -> io::Result<bool> {
    if bu_sys::procinfo::record_locked(std::os::fd::AsFd::as_fd(file))? {
        return Ok(true);
    }
    // Shared probes coexist, so concurrent readers cannot validate a stale PID.
    // The fresh description drops its lock on return from pidfile.
    match file.try_lock_shared() {
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(e)) => Err(e),
        Ok(()) => Ok(false),
    }
}

fn pidfile(path: &OsStr, require_lock: bool) -> io::Result<Vec<u32>> {
    let mut data = Vec::new();
    if path == "-" {
        if require_lock {
            // Probe a separate description so the caller's stdin lock and
            // current file position are unchanged (proc_pid_fd(5)). macOS
            // has no proc(5), and its /dev/stdin shares the description, so
            // reopen the file stdin names.
            #[cfg(not(target_os = "macos"))]
            let probe = fs::File::open(format!("/proc/{}/fd/0", std::process::id()))?;
            #[cfg(target_os = "macos")]
            let probe = match Proc::new("/").read_link("self/fd/0") {
                Ok(path) if path.is_absolute() => fs::File::open(path)?,
                _ => return Err(io::Error::other(Unlocked)),
            };
            if !probe.metadata()?.is_file() || !locked(&probe)? {
                return Err(io::Error::other(Unlocked));
            }
        }
        io::stdin().read_to_end(&mut data)?;
    } else {
        let mut file = fs::File::open(path)?;
        if require_lock && !locked(&file)? {
            return Err(io::Error::other(Unlocked));
        }
        file.read_to_end(&mut data)?;
    }
    let ids = data
        .split(u8::is_ascii_whitespace)
        .filter(|s| !s.is_empty())
        .map(|s| number(s).ok_or_else(|| syntax("invalid PID file")))
        .collect::<io::Result<Vec<_>>>()?;
    if ids.is_empty() {
        return Err(syntax("empty PID file"));
    }
    Ok(ids)
}

fn cutoff(proc: &Proc, secs: &[u8]) -> io::Result<i128> {
    let age = number(secs).ok_or_else(|| syntax("invalid age"))?;
    let uptime = String::from_utf8_lossy(&proc.read("uptime")?).into_owned();
    let seconds = uptime
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
        .ok_or_else(|| io::Error::other("invalid uptime"))?;
    // proc_pid_stat(5) and sysconf(3), libc crate _SC_CLK_TCK.
    let hz =
        bu_sys::configuration::system(2)?.ok_or_else(|| io::Error::other("missing clock rate"))?;
    Ok(((seconds - f64::from(age)) * hz as f64) as i128)
}

pub fn run(proc: &Proc, name: &str, args: Parsed<'_>, sig: i32) -> io::Result<bool> {
    let list = name == "pgrep";
    let send = name == "pkill";
    let has = |name: &str| args.options.iter().any(|o| o.name == name);
    let threads = has("lightweight");
    if threads && send {
        return Err(syntax("-w is unavailable with pkill"));
    }
    if has("logpidfile") && !has("pidfile") {
        return Err(syntax("-L requires -F"));
    }
    let mut queue = None;
    let mut filter = Filter::default();
    let mut delim = b"\n".as_slice();
    let me = std::process::id();
    let mut criteria = false;
    let mut exclude = BTreeSet::from([me]);
    for opt in &args.options {
        let raw = opt.value.unwrap_or_default().as_bytes();
        let words = raw.split(|&b| b == b',');
        match opt.name {
            "env" => {
                for word in words {
                    if word.is_empty() || word.starts_with(b"=") {
                        return Err(syntax("missing environment name"));
                    }
                    filter.env.push(word);
                }
            }
            "queue" => {
                if !send {
                    return Err(syntax("-q requires pkill"));
                }
                queue = Some(
                    std::str::from_utf8(raw)
                        .ok()
                        .and_then(|s| s.parse::<i32>().ok())
                        .ok_or_else(|| syntax("invalid queue value"))?,
                );
                continue;
            }
            "ns" | "nslist" => return Err(syntax("namespace selection is unavailable")),
            "cgroup" => filter.cgroup.extend(words),
            "mrelease" => return Err(syntax("process_mrelease is unavailable")),
            "delimiter" | "shell-quote" | "quiet" if !list => {
                return Err(syntax("output option requires pgrep"))
            }
            "echo" if !send => return Err(syntax("-e requires pkill")),
            "delimiter" => {
                delim = raw;
                continue;
            }
            "ignore-ancestors" => {
                let mut id = me;
                while let Ok(row) = proc.stat(id) {
                    id = row.ppid;
                    if id == 0 || !exclude.insert(id) {
                        break;
                    }
                }
                continue;
            }
            "pidfile" => {
                if has("pid") {
                    return Err(syntax("cannot combine -F and -p"));
                }
                filter
                    .pid
                    .extend(pidfile(opt.value.unwrap(), has("logpidfile"))?)
            }
            "parent" | "pid" | "pgroup" | "session" => {
                for word in words {
                    let mut id = number(word).ok_or_else(|| syntax("invalid process ID"))?;
                    if id == 0 && matches!(opt.name, "pgroup" | "session") {
                        let field = if opt.name == "pgroup" { 5 } else { 6 };
                        id = proc
                            .stat(me)?
                            .field(field)
                            .ok_or_else(|| io::Error::other("missing process ID"))?
                            as u32
                    }
                    match opt.name {
                        "parent" => filter.parent.push(id),
                        "pid" => filter.pid.push(id),
                        "session" => filter.session.push(id),
                        _ => filter.group.push(id),
                    }
                }
            }
            "euid" | "uid" | "group" => {
                for word in words {
                    let id = account(proc, word, opt.name == "group")?;
                    match opt.name {
                        "uid" => filter.uid.push(id),
                        "euid" => filter.euid.push(id),
                        _ => filter.gid.push(id),
                    }
                }
            }
            "terminal" => filter.tty.extend(words),
            "runstates" => {
                for word in words {
                    if word.len() != 1 {
                        return Err(syntax("invalid process state"));
                    }
                    filter.states.push(word[0])
                }
            }
            "require-handler" => filter.handler = Some(sig),
            "older" => filter.before = Some(cutoff(proc, raw)?),
            "oldest" | "newest" => (),
            _ => continue,
        }
        criteria = true;
    }
    let inverse = has("inverse");
    let newest = has("newest");
    let oldest = has("oldest");
    if [inverse, newest, oldest].into_iter().filter(|&b| b).count() > 1 {
        return Err(syntax("choose only one of -n, -o and --inverse"));
    }
    let re = match args.operands.as_slice() {
        [word] => Some(regex(word.as_bytes(), has("ignore-case"))?),
        [] if criteria => None,
        _ => return Err(syntax("provide one pattern or a selection criterion")),
    };
    let full = has("full");
    let mut rows = Vec::new();
    let mut groups = std::collections::BTreeMap::new();
    for leader in
        proc.select(|s| s.pid > 0 && s.pid <= i32::MAX as u32 && !exclude.contains(&s.pid))?
    {
        let pid = leader.pid;
        // proc_pid_environ(5): only the kernel decides access. An unreadable
        // environment is unknown, even for inverse selection.
        let env_match = if filter.env.is_empty() {
            true
        } else {
            let Ok(data) = proc.read(format!("{pid}/environ")) else {
                continue;
            };
            data.split(|&b| b == 0).any(|entry| {
                let Some(eq) = entry.iter().position(|&b| b == b'=') else {
                    return false;
                };
                filter.env.contains(&entry) || filter.env.contains(&&entry[..eq])
            })
        };
        let candidates = if threads {
            let mut tasks = Vec::new();
            for tid in proc.tasks(pid).unwrap_or_default() {
                if let Ok(task) = proc.task_stat(pid, tid) {
                    if task.pid == tid {
                        groups.insert(tid, pid);
                        tasks.push(task);
                    }
                }
            }
            tasks
        } else {
            vec![leader]
        };
        for row in candidates {
            let mut selected = env_match && filter.accepts(proc, pid, &row);
            let argv = if (selected && full) || has("list-full") || has("shell-quote") {
                proc.cmdline(pid).unwrap_or_default()
            } else {
                vec![]
            };
            if let Some(re) = &re {
                if selected {
                    selected = if full {
                        matches(re, &argv.join(&b' '), has("exact"))?
                    } else {
                        matches(re, &row.comm, has("exact"))?
                    }
                }
            }
            if selected != inverse {
                rows.push((row, argv))
            }
        }
    }
    if newest || oldest {
        rows.sort_unstable_by_key(|(row, _)| (start(row), row.pid));
        if newest {
            rows.reverse()
        }
        rows.truncate(1)
    }
    let mut out = io::stdout().lock();
    let count = has("count");
    if count && !send {
        writeln!(out, "{}", rows.len())?
    }
    if !send && !list {
        if threads {
            // A TID need not be a process ID. Probe its original task directory.
            wait::wait(
                rows.iter()
                    .map(|(r, _)| ((groups[&r.pid], r.pid), start(r)))
                    .collect(),
                |(pid, tid)| match proc.task_stat(pid, tid) {
                    Ok(row) if row.state != b'Z' => Ok(Some(start(&row))),
                    Ok(_) => Ok(None),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                    Err(e) => Err(e),
                },
                wait_tick,
            )?;
        } else {
            wait_for(
                proc,
                rows.iter().map(|(r, _)| (r.pid as i32, start(r))).collect(),
                true,
            )?;
        }
        return Ok(!rows.is_empty());
    }
    if send {
        let selected = rows.len();
        let success = deliver(
            proc,
            rows,
            sig,
            has("echo") && !count,
            &mut out,
            |pid, sig| match queue {
                // macOS lacks sigqueue. SIGKILL cannot have a handler
                // that observes the payload, so deliver it directly.
                #[cfg(target_os = "macos")]
                Some(_) if sig == SIGKILL => kill(pid, sig),
                Some(value) => bu_sys::procinfo::sigqueue(pid, sig, value),
                None => kill(pid, sig),
            },
        )?;
        if count {
            writeln!(out, "{selected}")?;
        }
        return Ok(success);
    }
    let mut success = false;
    for (row, argv) in rows {
        if !count && !has("quiet") {
            if success {
                out.write_all(delim)?
            }
            write!(out, "{}", row.pid)?;
            if has("list-full") || has("shell-quote") {
                write_listing(&mut out, &row.comm, Some(&argv), has("shell-quote"))?;
            } else if has("list-name") {
                write_listing(&mut out, &row.comm, None, false)?;
            }
        }
        success = true;
    }
    if success && list && !count && !has("quiet") {
        writeln!(out)?
    }
    Ok(success)
}

fn deliver(
    proc: &Proc,
    mut rows: Vec<(Stat, Vec<Vec<u8>>)>,
    sig: i32,
    echo: bool,
    out: &mut impl Write,
    mut send_signal: impl FnMut(i32, i32) -> io::Result<()>,
) -> io::Result<bool> {
    rows.retain(|(row, _)| {
        if !still_selected(proc, row) {
            return false;
        }
        if let Err(e) = send_signal(row.pid as i32, sig) {
            eprintln!("pkill: {}: {e}", row.pid);
            return false;
        }
        true
    });
    if echo {
        for (row, _) in &rows {
            out.write_all(&printable(&row.comm, false))?;
            writeln!(out, " killed (pid {})", row.pid)?;
        }
    }
    Ok(!rows.is_empty())
}

#[test]
fn broken_echo_does_not_interrupt_delivery() {
    let (proc, row) = fixture("echo", "worker");
    fs::create_dir(proc.process(43)).unwrap();
    fs::write(proc.process(43).join("stat"), "43 (worker) S 7 0 0 0").unwrap();
    let rows = vec![(row, vec![]), (proc.stat(43).unwrap(), vec![])];
    let mut sent = Vec::new();
    let result = deliver(&proc, rows, SIGTERM, true, &mut &mut [][..], |pid, _| {
        sent.push(pid);
        Ok(())
    });
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::WriteZero);
    assert_eq!(sent, [42, 43]);
    fs::remove_dir_all(proc.procfs().parent().unwrap()).unwrap();
}

fn write_listing(
    out: &mut impl Write,
    comm: &[u8],
    argv: Option<&[Vec<u8>]>,
    quote: bool,
) -> io::Result<()> {
    if let Some(args) = argv {
        let mut raw = Vec::new();
        write_args(&mut raw, comm, args, quote)?;
        out.write_all(&printable(&raw, !args.is_empty()))
    } else {
        out.write_all(b" ")?;
        out.write_all(&printable(comm, false))
    }
}

#[test]
fn listing_keeps_one_line_and_printable_utf8() {
    let mut output = Vec::new();
    let comm = b"nl\nnm";
    let args = vec![
        "café".as_bytes().to_vec(),
        vec![],
        b"a\nb\x1b[31m\xff".to_vec(),
    ];
    write_listing(&mut output, comm, Some(&args), false).unwrap();
    write_listing(&mut output, comm, None, false).unwrap();
    write_listing(&mut output, comm, Some(&[]), false).unwrap();
    assert_eq!(output, b" caf\xc3\xa9  a b?[31m\xff nl?nm [nl?nm]");
}
