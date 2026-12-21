//! Process relationships and display modes from pstree(1).
#![forbid(unsafe_code)]
use bu_proc::Proc;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, IsTerminal, Write},
};

#[derive(Default)]
struct Options {
    args: bool,
    pids: bool,
    uid: bool,
    parents: bool,
    highlight: bool,
    pgids: bool,
    numeric: bool,
    separate: bool,
    unicode: bool,
}

type Lines = Vec<Vec<u8>>;

impl Options {
    // Keep the first line separate until the parent has chosen the junction.
    fn join(&self, label: Vec<u8>, width: usize, children: Vec<Lines>) -> Lines {
        let mut rows = vec![label];
        let mut groups: Vec<(usize, Lines)> = Vec::new();
        for child in children {
            if !self.separate && !self.args && !self.pids {
                if let Some((n, _)) = groups.iter_mut().find(|(_, other)| *other == child) {
                    *n += 1;
                    continue;
                }
            }
            groups.push((1, child));
        }
        let count = groups.len();
        let [single, first, middle, end, bar] = if self.unicode {
            ["───", "─┬─", "├─", "└─", "│ "]
        } else {
            ["---", "-+-", "|-", "`-", "| "]
        };
        for (i, (copies, child)) in groups.into_iter().enumerate() {
            let more = i + 1 < count;
            let prefix = if copies > 1 {
                format!("{copies}*[")
            } else {
                String::new()
            };
            let height = child.len();
            for (j, line) in child.into_iter().enumerate() {
                let inline = !self.args && i == 0 && j == 0;
                let mut row = if inline {
                    rows.pop().unwrap()
                } else {
                    vec![b' '; if self.args { 2 } else { width + 1 }]
                };
                let joint = match (inline, j == 0, more) {
                    (true, _, true) => first,
                    (true, _, false) => single,
                    (_, true, true) => middle,
                    (_, true, false) => end,
                    (_, _, true) => bar,
                    _ => "  ",
                };
                row.extend(joint.as_bytes());
                if j == 0 {
                    row.extend(prefix.as_bytes())
                } else {
                    row.resize(row.len() + prefix.len(), b' ')
                }
                row.extend(line);
                if copies > 1 && j + 1 == height {
                    row.push(b']')
                }
                rows.push(row);
            }
        }
        rows
    }
}

fn append_escaped(label: &mut Vec<u8>, bytes: &[u8]) {
    for &b in bytes {
        if (32..=126).contains(&b) {
            label.push(b);
        } else {
            write!(label, "\\{b:03o}").unwrap();
        }
    }
}

// Labels are printable ASCII. Each UTF-8 tree joint occupies one cell,
// and the highlighting sequences take no cells.
fn clip(line: &mut Vec<u8>, width: usize) {
    if line.len() <= width {
        return;
    }
    let mut pos = 0;
    let mut cells = 0;
    let mut bold = false;
    let mut cut = (0, false);
    while pos < line.len() {
        if line[pos..].starts_with(b"\x1b[1m") || line[pos..].starts_with(b"\x1b[0m") {
            bold = line[pos + 2] == b'1';
            pos += 4;
            continue;
        }
        if cells == width.saturating_sub(3) {
            cut = (pos, bold);
        }
        if cells == width {
            line.truncate(cut.0);
            if cut.1 {
                line.extend(b"\x1b[0m");
            }
            line.extend(&b"..."[..width.min(3)]);
            break;
        }
        pos += 1;
        while pos < line.len() && line[pos] & 0xc0 == 0x80 {
            pos += 1;
        }
        cells += 1;
    }
}

fn execute(
    proc: &Proc,
    me: u32,
    args: Vec<&[u8]>,
    columns: Option<u16>,
    out: &mut dyn Write,
) -> io::Result<bool> {
    let mut opt = Options {
        unicode: ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|s| !s.is_empty()))
            .is_some_and(|s| s.to_ascii_lowercase().contains("utf")),
        ..Default::default()
    };
    let mut target = None;
    for arg in args {
        let flags: &[u8] = match arg {
            b"--arguments" => b"a",
            b"--show-pids" => b"p",
            b"--show-parents" => b"s",
            b"--uid-changes" => b"u",
            b"--highlight-all" | b"--hightlight-all" => b"h",
            b"--numeric-sort" => b"n",
            b"--compact-not" => b"c",
            b"--show-pgids" => b"g",
            b"--ascii" => b"A",
            b"--unicode" => b"U",
            b"--hide-threads" => b"T",
            b"--security-context" => b"Z",
            b"--ns-changes" | b"--ns-sort" => b"S",
            _ if arg.starts_with(b"--ns-sort=") => b"S",
            b"--help" => {
                bu_diag::stdout(|out| {
                    writeln!(out,"Usage: pstree [-apuhsngcAU] [PID | USER]\n-p IDs  -a arguments  -u user changes  -s ancestors  -h highlight caller\n-n PID order  -g process groups  -c expand duplicates  -A ASCII  -U Unicode")
                })?;
                return Ok(true);
            }
            b"-V" | b"--version" => {
                bu_diag::stdout(|out| {
                    writeln!(
                        out,
                        "{}",
                        bu_diag::version_line("pstree", env!("CARGO_PKG_VERSION"))
                    )
                })?;
                return Ok(true);
            }
            _ if arg.starts_with(b"-") => &arg[1..],
            _ if target.is_none() => {
                target = Some(arg);
                continue;
            }
            _ => return Err(io::Error::other("expected one pid or user")),
        };
        for flag in flags {
            match flag {
                b'a' => opt.args = true,
                b'p' => opt.pids = true,
                b'u' => opt.uid = true,
                b's' => opt.parents = true,
                b'h' => opt.highlight = true,
                b'g' => opt.pgids = true,
                b'n' => opt.numeric = true,
                b'c' => opt.separate = true,
                b'A' => opt.unicode = false,
                b'U' => opt.unicode = true,
                b'T' => (),
                b't' => return Err(io::Error::other("thread data unavailable (/proc/PID/task)")),
                b'Z' => return Err(io::Error::other("SELinux unavailable")),
                b'N' | b'S' => return Err(io::Error::other("namespaces unavailable")),
                _ => return Err(io::Error::other("unknown option")),
            }
        }
    }
    let mut nodes = BTreeMap::new();
    let mut children = BTreeMap::<u32, Vec<u32>>::new();
    for s in proc.select(|_| true)? {
        children.entry(s.ppid).or_default().push(s.pid);
        nodes.insert(s.pid, s);
    }
    let mut users = BTreeMap::new();
    if opt.uid || target.is_some_and(|v| !v.iter().all(u8::is_ascii_digit)) {
        for &pid in nodes.keys() {
            if let Some(id) = proc.status(pid).ok().and_then(|v| {
                Some(
                    v.get(b"Uid".as_slice())?
                        .split(u8::is_ascii_whitespace)
                        .next()?
                        .to_vec(),
                )
            }) {
                users.insert(pid, id);
            }
        }
    }
    let username = |uid: &Vec<u8>| {
        std::str::from_utf8(uid)
            .ok()
            .and_then(|v| v.parse().ok())
            .and_then(|n| proc.user(n).ok())
            .unwrap_or_else(|| uid.clone())
    };
    let mut roots = match target {
        None => vec![1], // pstree(1) starts at init
        Some(v) if !v.is_empty() && v.iter().all(u8::is_ascii_digit) => {
            vec![std::str::from_utf8(v)
                .unwrap()
                .parse()
                .map_err(|_| io::Error::other("invalid PID"))?]
        }
        Some(name) => {
            // A matching ancestor already prints its whole subtree, including
            // descendants reached through processes owned by another user.
            let mut ids = Vec::new();
            let mut stack: Vec<_> = nodes
                .values()
                .filter(|s| !nodes.contains_key(&s.ppid))
                .map(|s| s.pid)
                .collect();
            while let Some(pid) = stack.pop() {
                if users.get(&pid).is_some_and(|u| username(u) == name) {
                    ids.push(pid);
                } else if let Some(kids) = children.get(&pid) {
                    stack.extend(kids);
                }
            }
            ids.sort_unstable();
            if ids.is_empty() {
                return Err(io::Error::other("no matching processes"));
            }
            ids
        }
    };
    let mut highlight = BTreeSet::new();
    if opt.highlight
        && io::stdout().is_terminal()
        && std::env::var_os("TERM").is_some_and(|t| t != "dumb")
    {
        let mut cur = me;
        while let Some(s) = nodes.get(&cur) {
            if !highlight.insert(cur) {
                break;
            }
            cur = s.ppid;
        }
    }
    if opt.parents {
        if roots.len() != 1 {
            return Err(io::Error::other("-s needs a PID"));
        }
        let mut seen = BTreeSet::new();
        while let Some(s) = nodes.get(&roots[0]) {
            if !nodes.contains_key(&s.ppid) || !seen.insert(s.pid) {
                break;
            }
            children.insert(s.ppid, vec![s.pid]);
            roots[0] = s.ppid;
        }
    }
    if !opt.numeric {
        for ids in children.values_mut() {
            ids.sort_by(|a, b| nodes[a].comm.cmp(&nodes[b].comm))
        }
    }
    for root in roots {
        if !nodes.contains_key(&root) {
            continue;
        }
        // Explicit postorder also bounds traversal when the snapshot spans PID reuse.
        let mut stack = vec![(root, false)];
        let mut seen = BTreeSet::new();
        let mut done = BTreeMap::new();
        while let Some((pid, visited)) = stack.pop() {
            let kids = children.get(&pid).into_iter().flatten();
            if !visited {
                if seen.insert(pid) {
                    stack.push((pid, true));
                    stack.extend(kids.map(|&id| (id, false)));
                }
                continue;
            }
            let s = &nodes[&pid];
            let mut label = Vec::new();
            append_escaped(&mut label, &s.comm);
            let mut attrs = Vec::new();
            if opt.pids {
                attrs.push(pid.to_string().into_bytes())
            }
            if opt.pgids {
                attrs.push(s.field(5).unwrap().to_string().into_bytes())
            } // proc_pid_stat(5)
            if opt.uid {
                if let Some(id) = users.get(&pid) {
                    let changed = if pid == root {
                        id != b"0"
                    } else {
                        Some(id) != users.get(&s.ppid)
                    };
                    if changed {
                        attrs.push(username(id))
                    }
                }
            }
            if !attrs.is_empty() {
                label.push(if opt.args { b',' } else { b'(' });
                label.extend(attrs.join(&b','));
                if !opt.args {
                    label.push(b')')
                }
            }
            let width = label.len();
            if highlight.contains(&pid) {
                label = [b"\x1b[1m".as_slice(), &label, b"\x1b[0m"].concat()
            }
            if opt.args {
                for arg in proc.cmdline(pid).unwrap_or_default().into_iter().skip(1) {
                    label.push(b' ');
                    append_escaped(&mut label, &arg)
                }
            }
            let branches = kids.filter_map(|id| done.remove(id)).collect();
            done.insert(pid, opt.join(label, width, branches));
        }
        for mut line in done.remove(&root).unwrap_or_default() {
            if let Some(width) = columns {
                clip(&mut line, width.into());
            }
            out.write_all(&line)?;
            out.write_all(b"\n")?
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests;

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("pstree: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let args: Vec<_> = argv.skip(1).collect();
    let words = args.iter().map(|arg| arg.as_encoded_bytes()).collect();
    use std::os::fd::AsFd;
    let columns = io::stdout()
        .is_terminal()
        .then(|| bu_sys::terminal_columns(io::stdout().as_fd()))
        .flatten()
        .filter(|&n| n > 0);
    match execute(
        &Proc::new("/"),
        std::process::id(),
        words,
        columns,
        &mut io::stdout().lock(),
    ) {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::FAILURE,
        Err(e) => bu_diag::Diagnostics("pstree").error(e, bu_diag::FAILURE),
    }
}
