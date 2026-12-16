//! lsof(8). Positive selectors form a union. Exclusions take priority.
use bu_holds::{escaped, files, uid, user, Id};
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
            Err(e) => return warn(err, path, e),
        };
        let id = Id::of(&meta);
        let block = meta.file_type().is_block_device();
        if !recurse && (block || meta.is_dir()) {
            for mount in bu_sys::mounts_at(&p.procfs().join("mounts"))? {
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
        let mut found = false;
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
        let all =
            self.operands == 0 && self.users.iter().all(|v| v.1) && self.pids.iter().all(|v| v.1);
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
            let selected = all
                || self.pids.contains(&(s.pid, false))
                || self.users.iter().any(|&(v, _)| Some(v) == id);
            if !selected && self.objects.is_empty() && self.devices.is_empty() {
                continue;
            }
            let mut printed = false;
            for f in files(p, s.pid) {
                let mut include = selected;
                if let Some(key) = f.id {
                    for &index in self
                        .objects
                        .get(&key)
                        .into_iter()
                        .chain(self.devices.get(&key.device))
                        .flatten()
                    {
                        matched[index] = true;
                        include = true;
                    }
                }
                if !include {
                    continue;
                }
                remaining_pids.remove(&s.pid);
                if let Some(uid) = id {
                    remaining_users.remove(&uid);
                }
                if !found && !self.terse {
                    writeln!(out, "COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME")?
                }
                found = true;
                if self.terse {
                    if !printed {
                        writeln!(out, "{}", s.pid)?;
                        printed = true;
                    }
                    continue;
                }
                out.write_all(&escaped(&s.comm))?;
                write!(out, " {} ", s.pid)?;
                out.write_all(&escaped(&login))?;
                write!(out, " {} {} ", f.fd, f.kind)?;
                if let Some(id) = f.id {
                    write!(out, "{},{} ", id.device.0, id.device.1)?
                } else {
                    write!(out, "- ")?
                }
                if let Some(size) = f.size {
                    write!(out, "{size} ")?
                } else if let Some(pos) = f.pos {
                    write!(out, "0t{pos} ")?
                } else {
                    write!(out, "- ")?
                }
                if let Some(ino) = f.inode {
                    write!(out, "{ino} ")?
                } else {
                    write!(out, "- ")?
                }
                out.write_all(&escaped(f.path.as_os_str().as_bytes()))?;
                writeln!(out)?
            }
        }
        Ok(u8::from(
            !found
                || matched.contains(&false)
                || !remaining_pids.is_empty()
                || !remaining_users.is_empty(),
        ))
    }
}
fn run(p: &Proc, args: &[&[u8]], out: &mut dyn Write, err: &mut dyn Write) -> io::Result<u8> {
    let mut select = Selection::default();
    let mut words = args.iter().copied();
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
                writeln!(out,"Usage: lsof [-nPt] [-p PID,...] [-u USER,...] [+D DIR] [FILE...]\n-t list process IDs once   +D search a directory tree\n-p select processes   -u select logins or numeric IDs   ^ excludes a list entry\n-n keep numeric addresses   -P keep numeric ports")?;
                return Ok(0);
            }
            b"-v" | b"--version" => {
                writeln!(out, "lsof {}", env!("CARGO_PKG_VERSION"))?;
                return Ok(0);
            }
            _ => (),
        }
        for (i, &flag) in arg.iter().enumerate().skip(1) {
            match (arg[0], flag) {
                (b'-', b't') => select.terse = true,
                // Socket links have inode numbers only until proc_pid_net(5) is available.
                (b'-', b'n' | b'P') => (),
                (b'-', b'i') => {
                    writeln!(err,"lsof: missing /proc/net/tcp and /proc/net/udp socket tables with inode numbers")?;
                    return Ok(1);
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
fn main() -> std::process::ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        eprintln!("lsof: {e}");
        return std::process::ExitCode::FAILURE;
    }
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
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
