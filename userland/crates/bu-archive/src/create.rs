use super::*;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::PathBuf,
};

pub fn account(file: &str, id: u32) -> Vec<u8> {
    let Ok(data) = fs::read(file) else {
        return vec![];
    };
    for line in data.split(|&c| c == b'\n') {
        let mut fields = line.split(|&c| c == b':');
        let name = fields.next().unwrap_or_default();
        if fields.nth(1).and_then(|n| digits(n, 10).ok()) == Some(id as u64) {
            return name.to_vec();
        }
    }
    vec![]
}
impl Options {
    pub(super) fn source_metadata(&self, p: &Path) -> Result<fs::Metadata> {
        if !self.dereference {
            return fs::symlink_metadata(p);
        }
        let m = fs::metadata(p)?;
        // Do not schedule removals below a link to another directory.
        if self.metadata.remove && m.is_dir() && fs::symlink_metadata(p)?.is_symlink() {
            return Err(bad("cannot remove files through a directory symlink"));
        }
        Ok(m)
    }
}

struct Link {
    first: Vec<u8>,
    expected: u64,
    stored: u64,
}

pub(super) struct Writer<'a, W> {
    o: &'a Options,
    previous: &'a tar::edit::Times,
    format: Format,
    out: Output<W>,
    failure: Option<io::Error>,
    dest: Option<Identity>,
    inodes: BTreeMap<Identity, u64>,
    links: BTreeMap<Identity, Link>,
    walk: ignore::Walk,
    pending: BTreeMap<Identity, Vec<(PathBuf, Entry)>>,
}
impl<W: Write> Writer<'_, W> {
    fn reject(&mut self, err: io::Error) -> Result<()> {
        if self.out.failed {
            return Err(err);
        }
        self.failure.get_or_insert(err);
        Ok(())
    }

    pub(super) fn reject_source(
        &mut self,
        name: &[u8],
        action: &str,
        err: io::Error,
    ) -> Result<()> {
        if self.out.failed {
            return Err(err);
        }
        if self.o.ignore_failed && action != "utime" && err.raw_os_error().is_some() {
            if self.o.warn("failed-read", true) {
                let mut out = io::stderr().lock();
                out.write_all(b"tar: ")?;
                out.write_all(&self.o.quoted(name))?;
                writeln!(
                    out,
                    ": Warning: Cannot {action}: {}",
                    bu_diag::file_error(&err)
                )?;
            }
            return Ok(());
        }
        self.reject(tar::edit::operand_error(
            name,
            format_args!("Cannot {action}: {}", bu_diag::file_error(&err)),
        )?)
    }

    pub(super) fn incremental_member(
        &mut self,
        root: &selection::Operand,
        name: &[u8],
        dump: Option<Vec<u8>>,
    ) -> Result<()> {
        match self.member(root, name, None, &mut Vec::new(), dump) {
            Err(e) if e.raw_os_error().is_some() => self.reject_source(name, "open", e),
            Err(e) => self.reject(e),
            Ok(()) => Ok(()),
        }
    }

    fn write(&mut self, p: &Path, mut e: Entry, original: &[u8]) -> Result<bool> {
        // Keep padded short reads out of the link table and removal queue.
        let mut complete = true;
        let mut data = None;
        let collect = self.o.xattrs.enabled && matches!(e.kind(), FILE | DIR) && !e.hard;
        if e.stored > 0 || collect {
            let mut file = match self.o.metadata.open(p) {
                Err(e) if self.o.ignore_failed => {
                    self.reject_source(original, "open", e)?;
                    return Ok(false);
                }
                result => result?,
            };
            let source = file.metadata()?;
            if (source.dev(), source.ino()) != e.id && self.o.tar {
                return Err(bad("source changed before reading"));
            }
            if collect {
                e.xattrs = self.o.xattrs.collect(&file)?;
            }
            let has_data = e.stored > 0;
            if has_data && self.o.sparse && matches!(self.format, Format::Gnu | Format::Pax) {
                tar::sparse::scan(&mut file, &mut e, self.o.metadata.raw)?
            }
            if self.format == Format::Crc {
                e.check = Some(cpio::sum((&mut file).take(e.size))?);
                file.rewind()?
            }
            data = has_data.then_some((file, source));
        }
        e.validate()?;
        if self.o.tar {
            if self.o.verbose {
                let name = if self.o.display.transformed {
                    &e.name
                } else {
                    original
                };
                display::listing(self.o, &e, self.out.pos / 512, name)?;
            }
            tar::header(&mut self.out, self.format, &e, &self.o.metadata)?;
            let inventory = e.dumpdir.as_ref().filter(|_| self.format == Format::Gnu);
            let size = inventory.map_or(e.stored, |data| data.len() as u64);
            if self.o.volume.multi && size != 0 {
                // Deliver preceding data before changing the offset used
                // by a volume switch inside the buffered writer.
                self.out.flush()?;
                self.o.volume.payload(self.out.pos, &e.name, size);
            }
            if let Some(data) = inventory {
                self.out.write_all(data)?;
                zeros(&mut self.out, pad(size, 512))?;
            }
        } else {
            cpio::header(&mut self.out, self.format, &e)?
        }
        if let Some((mut file, source)) = data {
            let start = self.out.pos;
            let copy = if let Some(map) = e.spans.take() {
                map.into_iter().try_for_each(|(off, len)| {
                    file.seek(SeekFrom::Start(off))?;
                    exact(&mut file, &mut self.out, len)
                })
            } else {
                exact(&mut file, &mut self.out, e.size)
            };
            let restored = self.o.metadata.restore(&file, &source);
            if let Err(err) = copy {
                complete = false;
                // A short source cannot retract a streamed header. Report
                // failure and fill its remaining bytes before the next one.
                if self.o.ignore_failed && !self.out.failed {
                    if self.o.warn("failed-read", true) && self.o.warn("file-shrank", true) {
                        io::stderr().write_all(
                            &[
                                b"tar: ",
                                original,
                                b": Warning: short read, padding with zeros\n",
                            ]
                            .concat(),
                        )?;
                    }
                } else {
                    self.reject(err)?;
                }
                let missing = e.stored - (self.out.pos - start);
                zeros(&mut self.out, missing)?;
            }
            zeros(&mut self.out, pad(e.stored, self.format.align()))?;
            if let Err(err) = restored {
                self.reject_source(original, "utime", err)?;
            }
        }
        if !self.o.tar && self.o.verbose {
            display::listing(self.o, &e, 0, &e.name)?;
        }
        Ok(complete)
    }
    fn different_device(&self, name: &[u8]) -> Result<()> {
        if self.o.warn("xdev", self.o.verbose) {
            io::stderr().write_all(
                &[
                    b"tar: ",
                    name,
                    b": file is on a different filesystem; not dumped\n",
                ]
                .concat(),
            )?;
        }
        Ok(())
    }

    fn member(
        &mut self,
        root: &selection::Operand,
        name: &[u8],
        parent_dev: Option<u64>,
        stack: &mut Vec<(Vec<u8>, Option<u64>)>,
        dumpdir: Option<Vec<u8>>,
    ) -> Result<()> {
        let selection = &self.o.selection;
        self.walk.parent(name);
        if root.excluded(selection, name) || self.walk.ignored(name)? {
            return Ok(());
        }
        if name.len() > PATH_LIMIT {
            return Err(bad("archive name too long"));
        }
        let p = root.base.join(path(name));
        let m = match self.o.source_metadata(&p) {
            Err(e) if self.o.ignore_failed => return self.reject_source(name, "stat", e),
            Err(e) if self.o.tar && e.kind() == io::ErrorKind::NotFound => {
                return Err(tar::edit::missing(name, "stat")?);
            }
            other => other?,
        };
        let id = (m.dev(), m.ino());
        if Some(id) == self.dest || self.o.volume.is_output(id) {
            if self.o.tar && self.o.warn("ignore-archive", true) {
                io::stderr().write_all(
                    &[
                        b"tar: ",
                        &self.o.quoted(name)[..],
                        b": archive cannot contain itself; not dumped\n",
                    ]
                    .concat(),
                )?;
            }
            return Ok(());
        }
        let kind = m.mode() & TYPE;
        if kind == DIR && self.o.dereference {
            self.walk.check_cycle(id)?;
        }
        let boundary = selection.one_fs && parent_dev.is_some_and(|dev| dev != m.dev());
        if boundary && kind != DIR {
            return self.different_device(name);
        }
        let tag = if self.o.tar && kind == DIR && !boundary {
            root.marker(selection, &p)
        } else {
            None
        };
        if let Some(tag) = tag.filter(|t| t.keep == selection::Keep::Nothing) {
            if self.o.warn("cachedir", self.o.verbose) {
                let slash = if name.ends_with(b"/") { &b""[..] } else { b"/" };
                tag.report(&[name, slash].concat())?;
            }
            return Ok(());
        }
        // Compare source times before --mtime. An older directory can
        // contain a newer file, so leave traversal to the recursion rules.
        if self.o.tar && kind != DIR && !selection.changed(&m) {
            if self.o.warn("file-unchanged", self.o.verbose) {
                io::stderr()
                    .write_all(&[b"tar: ", name, b": file is unchanged; not dumped\n"].concat())?;
            }
            return Ok(());
        }
        if self.o.tar && kind == SOCKET {
            if !self.o.warn("file-ignored", true) {
                return Ok(());
            }
            io::stderr().write_all(&[b"tar: ", name, b": socket ignored\n"].concat())?;
            return Ok(());
        }
        if !self.o.confirm("add", name)? {
            return Ok(());
        }
        let mut archive_name = name;
        if !self.o.absolute {
            while let Some(rest) = archive_name.strip_prefix(b"/") {
                archive_name = rest
            }
        }
        if !self.o.tar {
            while let Some(rest) = archive_name.strip_prefix(b"./") {
                archive_name = rest
            }
        }
        let size = if kind == FILE { m.len() } else { 0 };
        let mut e = Entry {
            name: self.o.rewrite(archive_name.to_vec(), 0)?,
            dumpdir,
            times: (self.o.incremental || self.format == Format::Pax)
                .then(|| [(m.atime(), m.atime_nsec()), (m.ctime(), m.ctime_nsec())]),
            mode: m.mode(),
            uid: self.o.uid.unwrap_or(m.uid()),
            gid: self.o.gid.unwrap_or(m.gid()),
            nlink: if kind == DIR && self.o.ignore_dirnlink {
                2
            } else {
                m.nlink()
            },
            id,
            mtime: (m.mtime(), m.mtime_nsec()),
            // FreeBSD stat(2) returns NODEV for ordinary files. Only
            // character and block devices have an archive device number.
            #[cfg(target_os = "freebsd")]
            rdev: if matches!(kind, CHAR | BLOCK) {
                m.rdev()
            } else {
                0
            },
            #[cfg(not(target_os = "freebsd"))]
            rdev: m.rdev(),
            size,
            stored: size,
            ..Entry::default()
        };
        let track_link = self.o.tar && !self.o.hard_dereference && kind == FILE && m.nlink() > 1;
        if self.o.tar {
            self.o.metadata.apply(&mut e, self.o.numeric, &m)?;
            if kind == DIR && !e.name.ends_with(b"/") {
                e.name.push(b'/')
            }
            if track_link {
                if let Some(old) = self.links.get(&id) {
                    e.hard = true;
                    e.link = self.o.rewrite(old.first.clone(), 2)?;
                    e.stored = 0;
                    e.size = 0
                }
            }
        } else {
            // cpio(5) limits old device and inode identities to a word
            // (binary) or six octal digits (odc).
            if self.o.ignore_dev {
                e.id.0 = 0
            } else if self.format == Format::Bin {
                e.id.0 &= 0xffff
            } else if self.format == Format::Odc {
                e.id.0 &= 0o777777
            }
            if self.o.renumber {
                let n = self.inodes.len() as u64;
                e.id.1 = *self.inodes.entry(id).or_insert(n)
            } else {
                e.id.1 &= match self.format {
                    Format::Bin => 65535,
                    Format::Odc => 0o777777,
                    _ => u32::MAX as u64,
                };
            }
            // cpio(5) new ASCII: hard-linked files carry data only on the last record.
            if kind == FILE && m.nlink() > 1 && matches!(self.format, Format::Newc | Format::Crc) {
                let group = self.pending.entry(id).or_default();
                group.push((p, e));
                if group.len() as u64 == m.nlink() {
                    self.group(id)?
                }
                return Ok(());
            }
        }
        if kind == SYM {
            e.link = self.o.rewrite(
                match fs::read_link(&p) {
                    Err(e) if self.o.ignore_failed => {
                        return self.reject_source(name, "readlink", e)
                    }
                    result => result?.as_os_str().as_bytes().to_vec(),
                },
                1,
            )?
        }
        // An unchanged directory may still contain changed descendants.
        // With -G or -g, append and update visit the children without
        // appending directory headers (GNU 1.35 appinc and updinc).
        let edit_dir = self.o.incremental && self.o.op != b'c' && kind == DIR;
        let recurse =
            self.o.tar && (!self.o.incremental || edit_dir) && m.is_dir() && root.recursive();
        // Open the directory before emitting its header or queuing removal.
        // Keep the iterator so traversal uses the same successful open.
        let mut entries = None;
        let mut names = None;
        if recurse && !boundary && tag.is_none() {
            let metadata = &self.o.metadata;
            match metadata.directory(&p, |err| self.reject_source(name, "utime", err)) {
                Ok(Some(list)) => names = Some(list),
                Ok(None) => match fs::read_dir(&p) {
                    Ok(dir) => entries = Some(dir),
                    Err(e) => return self.reject_source(name, "open", e),
                },
                Err(e) => return self.reject_source(name, "open", e),
            }
        }
        if !edit_dir && self.previous.older(&e.name, &m) {
            // Read the target, but remove only the directory entry originally named.
            let link = if self.o.dereference && self.o.metadata.remove {
                Some(fs::symlink_metadata(&p)?)
            } else {
                None
            };
            if !self.write(&p, e, name)? {
                return Ok(());
            }
            self.o.metadata.remember(&p, link.as_ref().unwrap_or(&m));
            if track_link {
                self.links
                    .entry(id)
                    .or_insert_with(|| Link {
                        first: archive_name.to_vec(),
                        expected: m.nlink(),
                        stored: 0,
                    })
                    .stored += 1;
            }
        }
        if recurse {
            let mut prefix = name.to_vec();
            if !prefix.ends_with(b"/") {
                prefix.push(b'/');
            }
            // Stop after the mount point's header, before checking tags or children.
            if boundary {
                return self.different_device(&prefix);
            }
            if let Some(tag) = tag {
                if self.o.warn("cachedir", self.o.verbose) {
                    tag.report(&prefix)?;
                }
                if tag.keep == selection::Keep::Marker {
                    prefix.extend_from_slice(tag.name());
                    stack.push((prefix, Some(m.dev())));
                }
                return Ok(());
            }
            self.walk.enter(self.o, root, &p, name, id)?;
            let mut children = vec![];
            let mut add = |leaf: &std::ffi::OsStr, ino| {
                let mut next = prefix.clone();
                next.extend_from_slice(leaf.as_bytes());
                children.push((next, ino));
            };
            if let Some(names) = names {
                for leaf in names {
                    let ino = if self.o.metadata.sort == tar::metadata::Sort::Inode {
                        fs::symlink_metadata(p.join(&leaf))?.ino()
                    } else {
                        0
                    };
                    add(&leaf, ino);
                }
            } else if let Some(entries) = entries {
                use std::os::unix::fs::DirEntryExt;
                for child in entries {
                    match child {
                        Ok(child) => add(&child.file_name(), child.ino()),
                        Err(err) => self.reject_source(name, "read", err)?,
                    }
                }
            }
            match self.o.metadata.sort {
                tar::metadata::Sort::Name => children.sort_unstable(),
                tar::metadata::Sort::Inode => children.sort_by_key(|item| item.1),
                tar::metadata::Sort::None => (),
            }
            stack.extend(
                children
                    .into_iter()
                    .rev()
                    .map(|(name, _)| (name, Some(m.dev()))),
            )
        }
        Ok(())
    }
    fn group(&mut self, id: Identity) -> Result<()> {
        let items = self.pending.remove(&id).unwrap_or_default();
        let count = items.len();
        for (i, (path, mut entry)) in items.into_iter().enumerate() {
            if i + 1 < count {
                entry.size = 0;
                entry.stored = 0
            }
            if let Err(err) = self.write(&path, entry, &[]) {
                self.reject(err)?;
            }
        }
        Ok(())
    }
}
pub(super) fn run(
    o: &Options,
    rejected: &mut Option<io::Error>,
    status: &mut ExitCode,
) -> Result<()> {
    let mut backup = o
        .incremental
        .then(|| tar::incremental::Backup::begin(o))
        .transpose()?;
    let file = (o.archive != b"-")
        .then(|| {
            o.backup.archive(path(&o.archive))?;
            if o.volume.multi {
                tar::volume::output(path(&o.archive))
            } else {
                File::options()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .read(o.tar && o.verify)
                    .open(path(&o.archive))
            }
        })
        .transpose()?;
    let dest = file
        .as_ref()
        .map(File::metadata)
        .transpose()?
        .map(|m| (m.dev(), m.ino()));
    let produce = |sink: &mut dyn Write| {
        archive(
            o,
            dest,
            sink,
            0,
            &tar::edit::Times::default(),
            backup.as_mut(),
            rejected,
        )
    };
    if o.tar && o.verify {
        let mut file = file.ok_or_else(|| bad("verification needs a named archive"))?;
        if !file.metadata()?.is_file() {
            return Err(bad("verification needs a seekable archive"));
        }
        let mut produce = produce;
        produce(&mut file)?;
        *status = tar::compare::verify(o, &mut file)?;
        if *status != ExitCode::SUCCESS {
            return Ok(());
        }
    } else {
        filter::write(o, file, produce)?;
    }
    o.selection.check_position()?;
    backup.map_or(Ok(()), |b| b.commit(o))
}

pub(super) fn archive(
    o: &Options,
    dest: Option<Identity>,
    sink: &mut dyn Write,
    pos: u64,
    previous: &tar::edit::Times,
    backup: Option<&mut tar::incremental::Backup>,
    rejected: &mut Option<io::Error>,
) -> Result<()> {
    let format = o
        .format
        .unwrap_or(if o.tar { Format::Gnu } else { Format::Bin });
    let mut writer = Writer {
        o,
        previous,
        format,
        out: Output {
            inner: io::BufWriter::with_capacity(
                o.blocking.buffer(),
                progress::Records {
                    inner: sink,
                    options: o,
                },
            ),
            pos,
            failed: false,
        },
        failure: None,
        dest,
        inodes: BTreeMap::new(),
        links: BTreeMap::new(),
        walk: ignore::Walk::default(),
        pending: BTreeMap::new(),
    };
    if o.tar && pos == 0 && (o.volume.label.is_some() || format == Format::Pax) {
        tar::volume::header(&mut writer.out, o, 1, None)?;
    }
    if let Some(backup) = backup {
        backup.scan(o, dest, &mut writer)?;
    } else {
        for root in &o.files {
            writer.walk = ignore::Walk::default();
            let mut stack = vec![(root.name().to_vec(), None)];
            while let Some((item, parent_dev)) = stack.pop() {
                let start = writer.out.pos;
                if let Err(err) = writer.member(root, &item, parent_dev, &mut stack, None) {
                    // Defer a rejection before the header until completed members
                    // are removed. Stream failures still prevent removal.
                    if o.metadata.remove && !writer.out.failed && writer.out.pos == start {
                        rejected.get_or_insert(err);
                    } else {
                        writer.reject(err)?;
                    }
                }
            }
        }
    }
    while let Some(&id) = writer.pending.keys().next() {
        writer.group(id)?
    }
    if o.check_links {
        for link in writer
            .links
            .values()
            .filter(|link| link.stored < link.expected)
        {
            let mut err = io::stderr().lock();
            err.write_all("tar: Missing links to ‘".as_bytes())?;
            err.write_all(&o.quoted(&link.first))?;
            writeln!(err, "’.")?;
        }
    }
    let w = &mut writer.out;
    if o.tar {
        tar::edit::finish(w, o)?
    } else {
        cpio::finish(w, format)?;
        // GNU cpio default block size.
        zeros(w, pad(w.pos, 512))?;
        w.flush()?;
    }
    if !o.tar && !o.quiet {
        cpio::blocks(w.pos)
    }
    writer.failure.map_or(Ok(()), Err)
}

#[test]
fn one_file_system_keeps_mount_point_without_children() -> Result<()> {
    let mut o = Options {
        tar: true,
        numeric: true,
        ..Options::default()
    };
    o.selection.one_fs = true;
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let dev = fs::symlink_metadata(base.join("fixtures"))?.dev();
    let root = o.selection.operand(base.into(), b"fixtures".to_vec());
    let mut writer = Writer {
        o: &o,
        previous: &tar::edit::Times::default(),
        format: Format::Gnu,
        out: Output {
            inner: Vec::new(),
            pos: 0,
            failed: false,
        },
        failure: None,
        dest: None,
        inodes: BTreeMap::new(),
        links: BTreeMap::new(),
        walk: ignore::Walk::default(),
        pending: BTreeMap::new(),
    };
    let mut stack = Vec::new();
    writer.member(&root, root.name(), Some(dev ^ 1), &mut stack, None)?;
    let header = writer.out.inner;
    assert_eq!(header.len(), 512);
    assert!(header.starts_with(b"fixtures/\0"));
    assert_eq!(header[156], b'5');
    assert!(stack.is_empty());
    Ok(())
}
