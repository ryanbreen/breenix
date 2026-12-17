//! GNU tar 1.35, Performing Backups and Restoring Files, and appendix E,
//! Format of the Incremental Snapshot Files. Read formats 0–2, write 2.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Metadata, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    time::{SystemTime, UNIX_EPOCH},
};

type Time = (i64, i64);
struct Directory {
    id: Identity,
    contents: Option<Vec<u8>>,
}

#[derive(Default)]
struct Snapshot {
    cutoff: Option<Time>,
    dirs: BTreeMap<Vec<u8>, Directory>,
}

fn invalid() -> io::Error {
    bad("invalid incremental snapshot")
}

fn take<'a>(data: &mut &'a [u8], end: u8) -> Result<&'a [u8]> {
    let pos = data.iter().position(|&c| c == end).ok_or_else(invalid)?;
    let value = &data[..pos];
    *data = &data[pos + 1..];
    Ok(value)
}

fn decimal<T: std::str::FromStr>(s: &[u8]) -> Result<T> {
    std::str::from_utf8(s)
        .ok()
        .and_then(|v| v.parse().ok())
        .ok_or_else(invalid)
}

fn time(sec: &[u8], ns: &[u8]) -> Result<Time> {
    let nano = decimal(ns)?;
    if !(0..1_000_000_000).contains(&nano) {
        return Err(invalid());
    }
    Ok((decimal(sec)?, nano))
}

// GNU tar, Quoting Member Names. The old text formats quote controls,
// backslashes, and non-printing bytes with C escapes and octal digits.
fn unquote(mut s: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some((&c, rest)) = s.split_first() {
        s = rest;
        if c != b'\\' {
            out.push(c);
            continue;
        }
        let (&esc, rest) = s.split_first().ok_or_else(invalid)?;
        s = rest;
        out.push(match esc {
            b'n' => b'\n',
            b't' => b'\t',
            b'r' => b'\r',
            b'a' => 7,
            b'b' => 8,
            b'v' => 11,
            b'f' => 12,
            b'0'..=b'7' => {
                let mut n = esc - b'0';
                for _ in 0..2 {
                    let Some((&digit @ b'0'..=b'7', rest)) = s.split_first() else {
                        break;
                    };
                    n = n.checked_mul(8).ok_or_else(invalid)? + (digit - b'0');
                    s = rest;
                }
                n
            }
            other => other,
        });
    }
    Ok(out)
}

impl Snapshot {
    fn parse(mut b: &[u8]) -> Result<Self> {
        let mut old = Self::default();
        if b.is_empty() {
            return Ok(old);
        }
        let first = take(&mut b, b'\n')?;
        let version = if first.starts_with(b"GNU tar-") {
            match first.rsplit(|&c| c == b'-').next() {
                Some(b"1") => 1,
                Some(b"2") => 2,
                _ => return Err(invalid()),
            }
        } else {
            0
        };
        old.cutoff = Some(match version {
            0 => time(first, b"0")?,
            1 => {
                let mut line = take(&mut b, b'\n')?;
                time(take(&mut line, b' ')?, line)?
            }
            _ => time(take(&mut b, 0)?, take(&mut b, 0)?)?,
        });
        let mut budget = unpack::METADATA_LIMIT;
        while !b.is_empty() {
            let (name, id, contents) = if version == 2 {
                if !matches!(take(&mut b, 0)?, b"0" | b"1") {
                    return Err(invalid());
                }
                time(take(&mut b, 0)?, take(&mut b, 0)?)?;
                let id = (decimal(take(&mut b, 0)?)?, decimal(take(&mut b, 0)?)?);
                let name = take(&mut b, 0)?;
                let start = b;
                while !take(&mut b, 0)?.is_empty() {}
                let data = &start[..start.len() - b.len()];
                // The record terminator follows the dumpdir terminator.
                // GNU 1.35 rejects a file missing it (shortform probe).
                if !take(&mut b, 0)?.is_empty() {
                    return Err(invalid());
                }
                dumpdir::validate_snapshot(data).map_err(|_| invalid())?;
                (name.to_vec(), id, Some(data.to_vec()))
            } else {
                let mut line = take(&mut b, b'\n')?;
                line = line.strip_prefix(b"+").unwrap_or(line);
                if version == 1 {
                    time(take(&mut line, b' ')?, take(&mut line, b' ')?)?;
                }
                let id = (
                    decimal(take(&mut line, b' ')?)?,
                    decimal(take(&mut line, b' ')?)?,
                );
                (unquote(line)?, id, None)
            };
            if name.is_empty() || name.len() > PATH_LIMIT || name.contains(&0) {
                return Err(invalid());
            }
            // Account for the tree node and allocator in addition to byte fields.
            budget = budget
                .checked_sub(192 + name.len() + contents.as_ref().map_or(0, Vec::len))
                .ok_or_else(invalid)?;
            old.dirs.insert(name, Directory { id, contents });
        }
        Ok(old)
    }

    fn changed(&self, m: &Metadata) -> bool {
        self.cutoff
            .is_none_or(|t| (m.mtime(), m.mtime_nsec()) >= t || (m.ctime(), m.ctime_nsec()) >= t)
    }
}

pub(crate) struct Backup {
    previous: Snapshot,
    output: Vec<u8>,
    file: Option<Identity>,
}

fn identity(m: &Metadata) -> Identity {
    (m.dev(), m.ino())
}

impl Backup {
    pub(crate) fn begin(o: &Options) -> Result<Self> {
        let mut previous = Snapshot::default();
        let mut file = None;
        if let Some(snapshot) = o
            .snapshot
            .as_deref()
            .filter(|p| *p != Path::new("/dev/null"))
        {
            let archive = path(&o.archive);
            if o.archive != b"-" && snapshot == archive {
                return Err(bad("archive is the snapshot"));
            }
            match fs::symlink_metadata(snapshot) {
                Ok(m) => {
                    if !m.is_file() {
                        return Err(bad("expected a regular snapshot file"));
                    }
                    file = Some(identity(&m));
                    if o.archive != b"-"
                        && fs::metadata(archive).is_ok_and(|m| Some(identity(&m)) == file)
                    {
                        return Err(bad("archive is the snapshot"));
                    }
                    if o.level != Some(0) {
                        let input =
                            bytes(&mut File::open(snapshot)?, m.len(), unpack::METADATA_LIMIT)?;
                        previous = Snapshot::parse(&input)?;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        let start = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| invalid())?;
        let output = format!(
            "GNU tar-1.35-2\n{}\0{}\0",
            start.as_secs(),
            start.subsec_nanos()
        )
        .into_bytes();
        Ok(Self {
            previous,
            output,
            file,
        })
    }

    // Commit only after the filter and archive writer both succeeded.
    pub(crate) fn commit(self, o: &Options) -> Result<()> {
        let Some(dest) = o
            .snapshot
            .as_deref()
            .filter(|p| *p != Path::new("/dev/null"))
        else {
            return Ok(());
        };
        // Catch two different spellings of a previously absent file, too.
        if self.file.is_none() && dest.try_exists()? {
            return Err(bad("snapshot appeared during archive creation"));
        }
        let tmp = dest.with_file_name(format!(".tar-snapshot-{}", std::process::id()));
        if tmp == dest {
            return Err(bad("snapshot staging name collision"));
        }
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = file
            .write_all(&self.output)
            .and_then(|_| file.sync_all())
            .and_then(|_| fs::rename(&tmp, dest));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    // inc-list: directory members precede file bodies. Sort each directory
    // by raw name, and preserve file order within each directory.
    pub(crate) fn scan(
        &mut self,
        o: &Options,
        dest: Option<Identity>,
        writer: &mut create::Writer<'_, impl Write>,
    ) -> Result<()> {
        let mut headers = vec![];
        // Ignore only the device part of snapshot comparisons. Keep
        // physical identities for cycle checks, output, and mount boundaries.
        let key = |id: Identity| if o.no_device { (0, id.1) } else { id };
        let by_id: BTreeMap<_, _> = self
            .previous
            .dirs
            .iter()
            .map(|(name, dir)| (key(dir.id), name))
            .collect();
        let mut inventories = vec![];
        let mut budget = unpack::METADATA_LIMIT;
        for root in &o.files {
            let name = root.name();
            if root.excluded(&o.selection, name) {
                continue;
            }
            let m = match o.source_metadata(&root.base.join(path(name))) {
                Ok(m) => m,
                Err(e) => {
                    writer.reject_source(name, "stat", e)?;
                    continue;
                }
            };
            if [self.file, dest].contains(&Some(identity(&m))) {
                continue;
            }
            if !m.is_dir() {
                if self.previous.changed(&m) {
                    headers.push((root, name.to_vec(), None))
                }
                continue;
            }
            let mut name = name.to_vec();
            while name.len() > 1 && name.ends_with(b"/") {
                name.pop();
            }
            let mut walk = ignore::Walk::default();
            let mut dirs = vec![(name.clone(), name, m, false)];
            while let Some((name, prior, m, boundary)) = dirs.pop() {
                let p = root.base.join(path(&name));
                if boundary || !root.recursive() {
                    headers.push((root, name, None));
                    continue;
                }
                let id = identity(&m);
                walk.parent(&name);
                walk.enter(o, root, &p, &name, id)?;
                let old = self
                    .previous
                    .dirs
                    .get(&prior)
                    .filter(|d| key(d.id) == key(id));
                if old.is_none() || prior != name {
                    let (class, msg): (&str, &[u8]) =
                        if old.is_none() && !self.previous.dirs.contains_key(&name) {
                            ("new-directory", b": Directory is new\n")
                        } else {
                            ("rename-directory", b": Directory has been renamed\n")
                        };
                    if o.warn(class, o.verbose) {
                        io::stderr().write_all(&[b"tar: ", &name[..], msg].concat())?;
                    }
                }
                let tag = root.marker(&o.selection, &p);
                if let Some(tag) = tag {
                    if o.warn("cachedir", o.verbose) {
                        tag.report(&name)?;
                    }
                    if tag.keep == selection::Keep::Nothing {
                        headers.push((root, name, None));
                        continue;
                    }
                }
                let mut children = BTreeSet::new();
                let mut scratch = unpack::METADATA_LIMIT;
                let entries = match fs::read_dir(&p) {
                    Ok(entries) => entries,
                    Err(e) => {
                        writer.reject_source(&name, "open", e)?;
                        continue;
                    }
                };
                let mut complete = true;
                for item in entries {
                    let item = match item {
                        Ok(item) => item,
                        Err(e) => {
                            writer.reject_source(&name, "read", e)?;
                            complete = false;
                            continue;
                        }
                    };
                    let leaf = item.file_name().as_bytes().to_vec();
                    // Only the sorted names live for this directory's scan.
                    scratch = scratch
                        .checked_sub(96 + leaf.len())
                        .ok_or_else(|| bad("incremental metadata limit exceeded"))?;
                    children.insert(leaf);
                }
                let mut data = vec![];
                let mut renames = vec![];
                let mut subdirs = vec![];
                let previous = old.and_then(|d| d.contents.as_deref());
                let names = previous.map(dumpdir::names);
                for leaf in &children {
                    let next = join(&name, leaf);
                    if next.len() > PATH_LIMIT {
                        writer.reject_source(&next, "stat", bad("archive name too long"))?;
                        complete = false;
                        continue;
                    }
                    if root.excluded(&o.selection, &next) || walk.ignored(&next)? {
                        record(&mut data, b'N', leaf);
                        continue;
                    }
                    let child = match o.source_metadata(&p.join(path(leaf))) {
                        Ok(child) => child,
                        Err(e) => {
                            writer.reject_source(&next, "stat", e)?;
                            complete = false;
                            continue;
                        }
                    };
                    let skipped = tag
                        .is_some_and(|t| t.keep != selection::Keep::Marker || t.name() != leaf)
                        || [self.file, dest].contains(&Some(identity(&child)))
                        || child.mode() & TYPE == SOCKET;
                    let cross = o.selection.one_fs && child.dev() != m.dev();
                    let code = if skipped {
                        b'N'
                    } else if child.is_dir() {
                        if o.dereference {
                            walk.check_cycle(identity(&child))?;
                        }
                        let mut source = join(&prior, leaf);
                        // Only move a vanished sibling into a fresh name. For
                        // overlapping moves, store a full copy instead.
                        if old.is_some() && !self.previous.dirs.contains_key(&source) {
                            if let Some(&from) = by_id.get(&key(identity(&child))) {
                                if let Some(old_leaf) = path(from).file_name().filter(|s| {
                                    path(from).parent() == Some(path(&prior))
                                        && !children.contains(s.as_bytes())
                                }) {
                                    source = from.clone();
                                    record(&mut renames, b'R', &join(&name, old_leaf.as_bytes()));
                                    record(&mut renames, b'T', &next);
                                }
                            }
                        }
                        budget = budget
                            .checked_sub(256 + next.len() + source.len())
                            .ok_or_else(|| bad("incremental metadata limit exceeded"))?;
                        subdirs.push((next, source, child, cross));
                        b'D'
                    } else if !cross
                        && o.selection.changed(&child)
                        && (old.is_none()
                            || names
                                .as_ref()
                                .is_some_and(|s| !s.contains_key(leaf.as_slice()))
                            || self.previous.changed(&child))
                    {
                        b'Y'
                    } else {
                        b'N'
                    };
                    record(&mut data, code, leaf);
                }
                dirs.extend(subdirs.into_iter().rev());
                budget = budget
                    .checked_sub(192 + name.len() + data.len() + 1 + renames.len())
                    .ok_or_else(|| bad("incremental metadata limit exceeded"))?;
                // NFS flag 0 for local filesystems. Rename instructions
                // belong to the archive only, never to a snapshot.
                write!(
                    self.output,
                    "0\0{}\0{}\0{}\0{}\0",
                    m.mtime(),
                    m.mtime_nsec(),
                    id.0,
                    id.1
                )?;
                let start = self.output.len();
                self.output.extend_from_slice(&name);
                self.output.push(0);
                self.output.extend_from_slice(&data);
                // Replay Y records in traversal order after the sorted headers.
                // No second queue of full paths for every file is needed.
                inventories.push((root, start..self.output.len()));
                self.output.extend_from_slice(&[0, 0]);
                data.extend_from_slice(&renames);
                data.push(0);
                // A partial inventory would authorize deletion of unseen children.
                headers.push((root, name, complete.then_some(data)));
            }
        }
        // inc-cross: sort explicit operands with directory headers,
        // then emit the files found by walking those directories.
        headers.sort_by(|a, b| a.1.cmp(&b.1));
        for (root, name, data) in headers {
            writer.incremental_member(root, &name, data)?;
        }
        for (root, range) in inventories {
            let mut data = &self.output[range];
            let name = take(&mut data, 0)?;
            for (code, leaf) in dumpdir::records(data) {
                if code == b'Y' {
                    writer.incremental_member(root, &join(name, leaf), None)?;
                }
            }
        }
        Ok(())
    }
}

fn join(parent: &[u8], leaf: &[u8]) -> Vec<u8> {
    if parent.ends_with(b"/") {
        [parent, leaf].concat()
    } else {
        [parent, b"/", leaf].concat()
    }
}
fn record(out: &mut Vec<u8>, code: u8, name: &[u8]) {
    out.push(code);
    out.extend_from_slice(name);
    out.push(0);
}
