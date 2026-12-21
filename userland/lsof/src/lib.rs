//! lsof(8). Positive selectors form a union. Exclusions take priority.
#![forbid(unsafe_code)]
mod network;
use bu_holds::{
    escaped, files,
    net::{Names, Protocol, Socket, Sockets},
    uid, user, Id,
};
use bu_proc::Proc;
use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs,
    io::{self, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt},
    },
    path::Path,
};

#[derive(Default)]
struct Selection {
    pids: Vec<(u32, bool)>,
    users: Vec<(u32, bool)>,
    objects: HashMap<Id, Vec<usize>>,
    devices: HashMap<(u64, u64), Vec<usize>>,
    operands: usize,
    terse: bool,
    and: bool,
    internet: Vec<network::Filter>,
    display: network::Display,
}
fn warn(err: &mut dyn Write, path: &Path, error: io::Error) -> io::Result<()> {
    write!(err, "lsof: WARNING: ")?;
    err.write_all(&escaped(path.as_os_str().as_bytes()))?;
    writeln!(err, ": {error}")
}
impl Selection {
    // +D follows neither descendant symlinks nor mount points. Collect
    // identities, not strings: the same object may be held under an alias.
    fn add(&mut self, p: &Proc, path: &Path, recurse: bool, err: &mut dyn Write) -> io::Result<()> {
        let index = self.operands;
        self.operands += 1;
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(e) if !recurse => {
                // The reference's form for a named file it cannot stat.
                write!(err, "lsof: status error on ")?;
                err.write_all(&escaped(path.as_os_str().as_bytes()))?;
                return writeln!(err, ": {}", bu_diag::file_error(&e));
            }
            Err(e) => return warn(err, path, e),
        };
        let id = Id::of(&meta);
        let block = meta.file_type().is_block_device();
        if !recurse && (block || meta.is_dir()) {
            // The live macOS system has no proc(5) table; a fixture root does.
            let mounts = if p.native() {
                bu_sys::mounts()?
            } else {
                bu_sys::Mount::parse(&fs::read(p.procfs().join("mounts"))?)?
            };
            for mount in mounts {
                if block {
                    if !Path::new(&mount.source).is_absolute()
                        || !fs::metadata(&mount.source).is_ok_and(|m| {
                            m.file_type().is_block_device() && m.rdev() == meta.rdev()
                        })
                    {
                        continue;
                    }
                    self.devices
                        .entry(Id::of(&fs::metadata(mount.target)?).device)
                        .or_default()
                        .push(index);
                } else if fs::metadata(mount.target).is_ok_and(|m| Id::of(&m) == id) {
                    self.devices.entry(id.device).or_default().push(index);
                    return Ok(());
                }
            }
        }
        self.objects.entry(id).or_default().push(index);
        if !recurse {
            return Ok(());
        }
        if !meta.is_dir() {
            return Err(io::Error::other("+D requires a directory"));
        }
        let mut dirs = vec![(path.to_owned(), id)];
        let mut visited = HashSet::new();
        while let Some((dir, id)) = dirs.pop() {
            if !visited.insert(id) {
                continue;
            }
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) => {
                    warn(err, &dir, e)?;
                    continue;
                }
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(e) => {
                        warn(err, &dir, e)?;
                        continue;
                    }
                };
                let m = match entry.metadata() {
                    Ok(m) => m,
                    Err(e) => {
                        warn(err, &entry.path(), e)?;
                        continue;
                    }
                };
                let key = Id::of(&m);
                if m.is_symlink() || key.device != id.device {
                    continue;
                }
                self.objects.entry(key).or_default().push(index);
                if m.is_dir() {
                    dirs.push((entry.path(), key))
                }
            }
        }
        Ok(())
    }
    fn list(&self, p: &Proc, out: &mut dyn Write) -> io::Result<u8> {
        let mut sockets = Sockets::default();
        // An ordinary listing can still show the raw descriptor link if
        // its table is unavailable. An explicit selection needs that table.
        for proto in [Protocol::Tcp, Protocol::Udp] {
            if let Err(e) = sockets.load_inet(p, proto) {
                if self.internet.iter().any(|filter| filter.accepts(proto)) {
                    return Err(e);
                }
            }
        }
        if !self.terse {
            let _ = sockets.load_unix(p);
        }
        let mut addresses = vec![false; self.internet.len()];
        let mut found = false;
        let header = [
            "COMMAND", "PID", "USER", "FD", "TYPE", "DEVICE", "SIZE/OFF", "NODE", "NAME",
        ]
        .map(|s| s.as_bytes().to_vec());
        let mut widths = header.each_ref().map(Vec::len);
        let mut rows = vec![header];
        let mut matched = vec![false; self.operands];
        let mut remaining_pids: HashSet<_> = self
            .pids
            .iter()
            .filter_map(|&(n, exclude)| (!exclude).then_some(n))
            .collect();
        let mut remaining_users: HashSet<_> = self
            .users
            .iter()
            .filter_map(|&(n, exclude)| (!exclude).then_some(n))
            .collect();
        let all = self.internet.is_empty()
            && self.operands == 0
            && self.users.iter().all(|v| v.1)
            && self.pids.iter().all(|v| v.1);
        for s in p.select(|_| true)? {
            let id = uid(p, s.pid);
            let login = user(p, id);

            if self.pids.contains(&(s.pid, true))
                || self
                    .users
                    .iter()
                    .any(|&(v, exclude)| exclude && Some(v) == id)
            {
                continue;
            }
            let pid_hit = self.pids.contains(&(s.pid, false));
            let user_hit = self.users.iter().any(|&(v, _)| Some(v) == id);
            // A named file that could not be resolved still forms a list,
            // one that no open file matches.
            let files_named = !self.internet.is_empty() || self.operands > 0;
            // With -a, a process must pass each list it was given. Without
            // it, any one list selects it.
            let process_passes = (!self.pids.iter().any(|v| !v.1) || pid_hit)
                && (!self.users.iter().any(|v| !v.1) || user_hit);
            let selected = if self.and {
                process_passes && !files_named
            } else {
                all || pid_hit || user_hit
            };
            if self.and && !process_passes || !self.and && !selected && !files_named {
                continue;
            }
            let mut printed = false;
            for f in files(p, s.pid) {
                let socket = sockets.lookup(&f);
                let mut internet_hits = Vec::new();
                if let Some(Socket::Inet(s)) = socket {
                    for (i, filter) in self.internet.iter().enumerate() {
                        if filter.matches(s) {
                            internet_hits.push(i);
                        }
                    }
                }
                let mut object_hits: Vec<usize> = Vec::new();
                if let Some(key) = f.id {
                    object_hits.extend(
                        self.objects
                            .get(&key)
                            .into_iter()
                            .chain(self.devices.get(&key.device))
                            .flatten(),
                    );
                }
                let include = if self.and {
                    selected
                        || files_named
                            && (self.internet.is_empty() || !internet_hits.is_empty())
                            && (self.operands == 0 || !object_hits.is_empty())
                } else {
                    selected || !internet_hits.is_empty() || !object_hits.is_empty()
                };
                if !include {
                    continue;
                }
                for i in internet_hits {
                    addresses[i] = true;
                }
                for index in object_hits {
                    matched[index] = true;
                }
                remaining_pids.remove(&s.pid);
                if let Some(uid) = id {
                    remaining_users.remove(&uid);
                }
                found = true;
                if self.terse {
                    if !printed {
                        writeln!(out, "{}", s.pid)?;
                        printed = true;
                    }
                    continue;
                }
                let [kind, device, size, node, name] =
                    if let (Some(socket), Some(ino)) = (socket, f.inode) {
                        self.display.columns(socket, ino)
                    } else {
                        let device = f.rdev.or_else(|| f.id.map(|key| key.device));
                        // A mapped pathname can now refer to a replacement file.
                        let size = if f.fd == "mem" {
                            fs::metadata(&f.path)
                                .ok()
                                .filter(|m| Some(Id::of(m)) == f.id)
                                .map(|m| m.len())
                        } else {
                            f.size
                        };
                        [
                            f.kind.as_bytes().to_vec(),
                            device
                                .map_or_else(|| "-".into(), |(a, b)| format!("{a},{b}"))
                                .into_bytes(),
                            size.map(|n| n.to_string())
                                .or_else(|| f.pos.map(|pos| format!("0t{pos}")))
                                .unwrap_or_else(|| "-".into())
                                .into_bytes(),
                            f.inode
                                .map_or_else(|| "-".into(), |n| n.to_string())
                                .into_bytes(),
                            escaped(f.path.as_os_str().as_bytes()),
                        ]
                    };
                let row = [
                    escaped(&s.comm),
                    s.pid.to_string().into_bytes(),
                    escaped(&login),
                    f.fd.into_bytes(),
                    kind,
                    device,
                    size,
                    node,
                    name,
                ];
                for (width, value) in widths.iter_mut().zip(&row) {
                    *width = (*width).max(value.len());
                }
                rows.push(row);
            }
        }
        if found && !self.terse {
            for row in rows {
                for (i, value) in row.iter().enumerate() {
                    let pad = widths[i] - value.len();
                    if i == 0 {
                        out.write_all(value)?;
                        write!(out, "{:pad$}", "")?;
                    } else {
                        if i == 8 {
                            write!(out, " ")?;
                        } else {
                            write!(out, " {:pad$}", "")?;
                        }
                        out.write_all(value)?;
                    }
                }
                writeln!(out)?;
            }
        }
        Ok(u8::from(
            !found
                || addresses.contains(&false)
                || matched.contains(&false)
                || !remaining_pids.is_empty()
                || !remaining_users.is_empty(),
        ))
    }
}
fn run(p: &Proc, args: &[&[u8]], out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    let mut select = Selection::default();
    select.display.names = Names::read(p);
    let mut words = args.iter().copied().peekable();
    let mut literal = false;
    while let Some(arg) = words.next() {
        if literal || !matches!(arg.first(), Some(b'-' | b'+')) {
            select.add(p, Path::new(OsStr::from_bytes(arg)), false, err)?;
            continue;
        }
        match arg {
            b"--" => {
                literal = true;
                continue;
            }
            b"-h" | b"-?" | b"--help" => {
                bu_diag::stdout(|out| {
                    writeln!(out,"Usage: lsof [-anPt] [-i [ADDRESS]] [-p PID,...] [-u USER,...] [+D DIR] [FILE...]\n-i select Internet sockets, optionally by [4][TCP|UDP][@HOST][:PORT,...]\n-t list process IDs once   +D search a directory tree\n-p select processes   -u select logins or numeric IDs   ^ excludes a list entry\n-a require every selection list to match   -n keep numeric addresses   -P keep numeric ports")
                })?;
                return Ok(0);
            }
            b"-v" | b"--version" => {
                bu_diag::stdout(|out| {
                    writeln!(
                        out,
                        "{}",
                        bu_diag::version_line("lsof", env!("CARGO_PKG_VERSION"))
                    )
                })?;
                return Ok(0);
            }
            _ => (),
        }
        for (i, &flag) in arg.iter().enumerate().skip(1) {
            match (arg[0], flag) {
                (b'-', b't') => select.terse = true,
                (b'-', b'a') => select.and = true,
                (b'-', b'n') => select.display.numeric_hosts = true,
                (b'-', b'P') => select.display.numeric_ports = true,
                (b'-', b'i') => {
                    let value = if i + 1 < arg.len() {
                        &arg[i + 1..]
                    } else {
                        words
                            .next_if(|v| !matches!(v.first(), Some(b'-' | b'+')))
                            .unwrap_or_default()
                    };
                    match network::Filter::parse(value, &select.display.names) {
                        Ok(filter) => select.internet.push(filter),
                        Err(reason) => {
                            write!(err, "lsof: {reason} in: -i ")?;
                            err.write_all(&escaped(value))?;
                            writeln!(err)?;
                            return Ok(1);
                        }
                    }
                    break;
                }
                (b'+', b'D') | (b'-', b'p' | b'u') => {
                    let value = if i + 1 < arg.len() {
                        &arg[i + 1..]
                    } else {
                        words
                            .next()
                            .ok_or_else(|| io::Error::other("missing option value"))?
                    };
                    if flag == b'D' {
                        select.add(p, Path::new(OsStr::from_bytes(value)), true, err)?;
                        break;
                    }
                    for item in value.split(|&b| b == b',') {
                        let exclude = item.starts_with(b"^");
                        let raw = item.strip_prefix(b"^").unwrap_or(item);
                        if raw.is_empty() {
                            return Err(io::Error::other("empty selection"));
                        }
                        if flag == b'p' {
                            let id = std::str::from_utf8(raw)
                                .ok()
                                .and_then(|v| v.parse().ok())
                                .ok_or_else(|| io::Error::other("invalid PID"))?;
                            select.pids.push((id, exclude))
                        } else {
                            let Some(id) = p.user_id(raw)? else {
                                write!(err, "lsof: can't get UID for ")?;
                                err.write_all(&escaped(raw))?;
                                writeln!(err)?;
                                return Ok(1);
                            };
                            select.users.push((id, exclude))
                        }
                    }
                    break;
                }
                _ => return Err(io::Error::other("unknown option")),
            }
        }
    }
    select.list(p, out)
}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("lsof: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let args = argv.skip(1).collect::<Vec<_>>();
    let args = args
        .iter()
        .map(|a| a.as_encoded_bytes())
        .collect::<Vec<_>>();
    let mut err = io::stderr().lock();
    match run(&Proc::new("/"), &args, &mut io::stdout().lock(), &mut err) {
        Ok(s) => s.into(),
        Err(e) => {
            let _ = writeln!(err, "lsof: {e}");
            1.into()
        }
    }
}
#[cfg(test)]
mod tests;
