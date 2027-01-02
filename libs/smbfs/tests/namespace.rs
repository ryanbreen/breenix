use libsmb::msg::{
    CreateDisposition, DirectoryEntry, FileAllInformation, FileFsFullSizeInformation, FileId,
    SetInfo,
};
use smbfs::{Backend, Namespace, ROOT};
use std::collections::BTreeMap;

#[derive(Default)]
struct Fake {
    files: BTreeMap<String, bool>,
    handles: BTreeMap<u64, String>,
    access: BTreeMap<u64, u32>,
    next: u64,
    queries: usize,
    identities: BTreeMap<String, u64>,
    phantom: bool,
    batch_offsets: BTreeMap<u64, usize>,
    list_calls: usize,
    data: BTreeMap<String, Vec<u8>>,
    closes: usize,
    flushes: usize,
    writes: Vec<(u64, usize)>,
    basic: Option<(u64, u64, u64, u64, u32)>,
    reconnects: usize,
    drop_read: bool,
    protocol_read: bool,
    fail_reopen: Option<usize>,
    reopened: usize,
    fail_retry: bool,
    deadline: Option<std::time::Instant>,
    /// The server has no index numbers.
    no_index: bool,
    /// The connection is lost at the next query, and another machine puts this
    /// at the name meanwhile.
    drop_query: Option<Vec<u8>>,
    /// The same once a size is set.
    drop_size: Option<Vec<u8>>,
    replay_create: bool,
    /// How long the server takes to say what a file is.
    slow: std::time::Duration,
}
fn info(dir: bool) -> FileAllInformation {
    FileAllInformation {
        creation_time: 0,
        last_access_time: 116444736000000001,
        last_write_time: 116444736000000002,
        change_time: 0,
        attributes: 0,
        allocation_size: 0,
        end_of_file: 42,
        links: 1,
        delete_pending: false,
        directory: dir,
        index_number: 0,
        ea_size: 0,
        access: 0,
        position: 0,
        mode: 0,
        alignment: 0,
        name: String::new(),
    }
}
impl Backend for Fake {
    fn set_deadline(&mut self, deadline: std::time::Instant) -> Result<(), u32> {
        assert!(deadline > std::time::Instant::now());
        assert!(
            deadline.duration_since(std::time::Instant::now()) < std::time::Duration::from_secs(5)
        );
        self.deadline = Some(deadline);
        Ok(())
    }
    fn reconnect(&mut self, deadline: std::time::Instant) -> Result<(), u32> {
        assert_eq!(self.deadline, Some(deadline));
        self.reconnects += 1;
        self.handles.clear();
        self.access.clear();
        Ok(())
    }
    fn read_at(&mut self, id: FileId, offset: u64, length: usize) -> Result<Vec<u8>, u32> {
        assert!(self.handles.contains_key(&id.persistent), "stale read");
        if self.protocol_read {
            self.protocol_read = false;
            return Err(0xffff_fffe);
        }
        if self.drop_read || (self.reconnects > 0 && self.fail_retry) {
            self.drop_read = false;
            return Err(0xffff_ffff);
        }
        assert!(length <= ufs_abi::MAX_DATA);
        let data = self.data.get(&self.handles[&id.persistent]).unwrap();
        let at = (offset as usize).min(data.len());
        Ok(data[at..(at + length).min(data.len())].to_vec())
    }
    fn write_at(&mut self, id: FileId, offset: u64, bytes: &[u8]) -> Result<(), u32> {
        assert!(bytes.len() <= ufs_abi::payload::MAX_WRITE);
        self.writes.push((offset, bytes.len()));
        let data = self
            .data
            .entry(self.handles[&id.persistent].clone())
            .or_default();
        data.resize(data.len().max(offset as usize + bytes.len()), 0);
        data[offset as usize..offset as usize + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
    fn flush(&mut self, id: FileId) -> Result<(), u32> {
        assert!(self.handles.contains_key(&id.persistent), "stale flush");
        // MS-SMB2 3.3.5.11 requires write/append or add-file/add-subdirectory rights.
        if self.access[&id.persistent] & 6 == 0 {
            return Err(0xc0000022);
        }
        self.flushes += 1;
        Ok(())
    }
    fn query_fs_size(&mut self, id: FileId) -> Result<FileFsFullSizeInformation, u32> {
        assert!(self.handles.contains_key(&id.persistent));
        Ok(FileFsFullSizeInformation {
            total_allocation_units: 1000,
            caller_available_allocation_units: 300,
            actual_available_allocation_units: 400,
            sectors_per_allocation_unit: 8,
            bytes_per_sector: 512,
        })
    }
    fn open(
        &mut self,
        path: &str,
        access: u32,
        disposition: CreateDisposition,
        options: u32,
    ) -> Result<FileId, u32> {
        if self.reconnects > 0 {
            assert!(self.replay_create || matches!(disposition, CreateDisposition::Open));
            self.reopened += 1;
            if self.fail_reopen == Some(self.reopened) {
                return Err(0xffff_ffff);
            }
        }
        if matches!(disposition, CreateDisposition::Create) {
            if self.files.contains_key(path) {
                return Err(0xc0000035);
            }
            self.files.insert(
                path.into(),
                options & libsmb::msg::create_options::DIRECTORY_FILE != 0,
            );
        }
        if !self.files.contains_key(path)
            && !matches!(
                disposition,
                CreateDisposition::OpenIf | CreateDisposition::OverwriteIf
            )
        {
            return Err(0xc0000034);
        }
        if matches!(
            disposition,
            CreateDisposition::OpenIf | CreateDisposition::OverwriteIf
        ) {
            self.files.entry(path.into()).or_insert(false);
        }
        if matches!(
            disposition,
            CreateDisposition::Overwrite | CreateDisposition::OverwriteIf
        ) {
            self.data.insert(path.into(), Vec::new());
        }
        self.next += 1;
        self.handles.insert(self.next, path.into());
        self.access.insert(self.next, access);
        Ok(FileId {
            persistent: self.next,
            volatile: 0,
        })
    }
    fn close(&mut self, id: FileId) -> Result<(), u32> {
        assert!(self.handles.remove(&id.persistent).is_some(), "stale close");
        self.access.remove(&id.persistent);
        self.closes += 1;
        Ok(())
    }
    fn query_file(&mut self, id: FileId) -> Result<FileAllInformation, u32> {
        self.queries += 1;
        std::thread::sleep(self.slow);
        if let Some(theirs) = self.drop_query.take() {
            let path = self.handles[&id.persistent].clone();
            self.identities.insert(path.clone(), 77);
            self.swap(&path, &theirs);
            return Err(0xffff_ffff);
        }
        let path = &self.handles[&id.persistent];
        let mut i = info(self.files[path]);
        let next = self.identities.len() as u64 + 1;
        i.index_number = *self.identities.entry(path.clone()).or_insert(next);
        i.creation_time = i.index_number + 100;
        if self.no_index {
            i.index_number = 0;
        }

        if let Some(data) = self.data.get(path) {
            i.end_of_file = data.len() as u64;
        }
        Ok(i)
    }
    fn list_batch(&mut self, id: FileId, restart: bool) -> Result<Vec<DirectoryEntry>, u32> {
        self.list_calls += 1;
        let entries = self.list_handle(id)?;
        let at = self.batch_offsets.entry(id.persistent).or_default();
        if restart { *at = 0; }
        let end = (*at + 100).min(entries.len());
        let result = entries[*at..end].to_vec();
        *at = end;
        Ok(result)
    }
    fn list_handle(&mut self, id: FileId) -> Result<Vec<DirectoryEntry>, u32> {
        let path = &self.handles[&id.persistent];
        let prefix = if path.is_empty() {
            String::new()
        } else {
            format!("{path}\\")
        };
        let mut entries: Vec<_> = self
            .files
            .iter()
            .filter_map(|(name, dir)| {
                let tail = name.strip_prefix(&prefix)?;
                if tail.is_empty() || tail.contains('\\') {
                    return None;
                }
                Some(DirectoryEntry {
                    name: tail.into(),
                    file_id: self.identities.get(name).copied().unwrap_or(0),
                    creation_time: 0,
                    last_access_time: 0,
                    last_write_time: 0,
                    change_time: 0,
                    end_of_file: 0,
                    allocation_size: 0,
                    attributes: if *dir { 16 } else { 0 },
                })
            })
            .collect();
        if self.phantom {
            let mut e = entries[0].clone();
            e.name = "deleted-after-enumeration".into();
            entries.push(e);
        }
        Ok(entries)
    }
    fn set_info(&mut self, id: FileId, op: SetInfo<'_>) -> Result<(), u32> {
        let old = self.handles[&id.persistent].clone();
        match op {
            SetInfo::Disposition(true) => {
                if self
                    .files
                    .keys()
                    .any(|p| p.starts_with(&format!("{old}\\")))
                {
                    return Err(0xc0000101);
                }
                self.files.remove(&old);
            }
            SetInfo::Rename {
                name,
                replace_if_exists,
            } => {
                if !replace_if_exists && self.files.contains_key(name) {
                    return Err(0xc0000035);
                }
                self.files.remove(name);
                for path in self.handles.values_mut() {
                    if *path == old || path.starts_with(&format!("{old}\\")) {
                        *path = format!("{name}{}", &path[old.len()..]);
                    }
                }
                let moved: Vec<_> = self
                    .files
                    .iter()
                    .filter(|(p, _)| *p == &old || p.starts_with(&format!("{old}\\")))
                    .map(|(p, d)| (p.clone(), *d))
                    .collect();
                for (p, d) in moved {
                    self.files.remove(&p);
                    let new = format!("{name}{}", &p[old.len()..]);
                    if let Some(identity) = self.identities.remove(&p) {
                        self.identities.insert(new.clone(), identity);
                    }
                    if let Some(bytes) = self.data.remove(&p) {
                        self.data.insert(new.clone(), bytes);
                    }
                    self.files.insert(new, d);
                }
            }
            SetInfo::EndOfFile(size) => {
                self.data.entry(old.clone()).or_default().resize(size as usize, 0);
                if let Some(theirs) = self.drop_size.take() {
                    self.swap(&old, &theirs);
                    return Err(0xffff_ffff);
                }
            }
            SetInfo::Basic {
                creation_time,
                last_access_time,
                last_write_time,
                change_time,
                attributes,
            } => {
                self.basic = Some((
                    creation_time,
                    last_access_time,
                    last_write_time,
                    change_time,
                    attributes,
                ));
            }
            _ => unreachable!(),
        }
        Ok(())
    }
}
impl Fake {
    /// Another machine renames the file at `path` away and puts its own there.
    fn swap(&mut self, path: &str, theirs: &[u8]) {
        let away = format!("{path} (away)");
        for held in self.handles.values_mut().filter(|held| *held == path) {
            *held = away.clone();
        }
        let known = self.identities.len() as u64 + 1000;
        let id = self.identities.insert(path.into(), known).unwrap();
        self.identities.insert(away.clone(), id);
        let ours = self.data.insert(path.into(), theirs.to_vec()).unwrap_or_default();
        self.data.insert(away.clone(), ours);
        self.files.insert(away, false);
    }
}
fn setup() -> Namespace<Fake> {
    let mut b = Fake::default();
    for (p, d) in [
        ("", true),
        ("dir", true),
        ("dir\\child", true),
        ("dir\\child\\file", false),
        ("target", true),
    ] {
        b.files.insert(p.into(), d);
    }
    Namespace::new(b)
}
/// A new file that nobody has open.
fn created(fs: &mut Namespace<Fake>, name: &str) -> ufs_abi::payload::Attr {
    let (attr, handle) = fs.create(ROOT, name, 0, 0).unwrap();
    fs.release(handle).unwrap();
    attr
}
#[test]
fn nested_lookup_listing_and_cache() {
    let mut fs = setup();
    let dir = fs.lookup(ROOT, "dir", 0).unwrap();
    let child = fs.lookup(dir.node, "child", 0).unwrap();
    let file = fs.lookup(child.node, "file", 0).unwrap();
    assert_eq!(file.size, 42);
    assert_eq!(file.atime_ns, 100);
    assert_eq!(file.mtime_ns, 200);
    assert_eq!(
        fs.parent(file.node).unwrap(),
        (child.node, "file".to_owned())
    );
    assert_eq!(fs.parent(ROOT), Err(2));
    assert_eq!(fs.readdir(child.node).unwrap()[0].name, "file");
    let count = fs.backend().queries;
    fs.getattr(file.node, 999_999_999).unwrap();
    fs.lookup(child.node, "file", 999_999_999).unwrap();
    assert_eq!(fs.backend().queries, count);
    fs.lookup(child.node, "file", 1_000_000_000).unwrap();
    assert_eq!(fs.backend().queries, count + 1);
    fs.mkdir(ROOT, "new", 10).unwrap();
    fs.getattr(file.node, 10).unwrap();
    assert!(fs.backend().queries > count);
    assert!(fs.lookup(ROOT, "bad\\name", 0).is_err());
    assert!(fs.lookup(ROOT, "bad:name", 0).is_err());
    assert!(fs.lookup(ROOT, "bad\0name", 0).is_err());
    assert!(fs.lookup(ROOT, &"a".repeat(256), 0).is_err());
}
#[test]
fn mutations_and_rename_rekey_open_subtree() {
    let mut fs = setup();
    let dir = fs.lookup(ROOT, "dir", 0).unwrap();
    let child = fs.lookup(dir.node, "child", 0).unwrap();
    let file = fs.lookup(child.node, "file", 0).unwrap();
    assert_eq!(fs.rmdir(ROOT, "dir"), Err(39));
    let count = fs.backend().queries;
    assert_eq!(fs.rename_new(ROOT, "dir", ROOT, "target"), Err(17));
    assert_eq!(fs.path(file.node).unwrap(), "dir\\child\\file");
    fs.rename_new(ROOT, "dir", ROOT, "moved").unwrap();
    assert_eq!(fs.path(file.node).unwrap(), "moved\\child\\file");
    fs.rename(ROOT, "moved", ROOT, "target").unwrap();
    fs.getattr(file.node, 1).unwrap();
    assert!(fs.backend().queries > count);
    assert_eq!(fs.path(file.node).unwrap(), "target\\child\\file");
    assert_eq!(fs.lookup(child.node, "file", 1).unwrap().node, file.node);
    let count = fs.backend().queries;
    fs.unlink(child.node, "file").unwrap();
    fs.getattr(child.node, 1).unwrap();
    assert!(fs.backend().queries > count);
    let count = fs.backend().queries;
    fs.rmdir(dir.node, "child").unwrap();
    fs.getattr(dir.node, 1).unwrap();
    assert!(fs.backend().queries > count);
    fs.rmdir(ROOT, "target").unwrap();
}

#[test]
fn directory_fsync_obtains_flush_rights_without_changing_the_read_handle() {
    let mut fs = setup();
    let dir = fs.mkdir(ROOT, "save", 0).unwrap();
    let handle = fs.open(dir.node, 0).unwrap();
    let access = fs.backend().access.clone();
    assert!(access.values().all(|mask| mask & 6 == 0));
    let closes = fs.backend().closes;
    fs.fsync(handle).unwrap();
    assert_eq!(fs.backend().flushes, 1);
    assert_eq!(fs.backend().access, access);
    assert_eq!(fs.backend().closes, closes + 1);
    fs.release(handle).unwrap();
}

/// The kernel checks writes against these owners, so a path that missed the
/// mount's owner would leave an ordinary user unable to replace that file.
#[test]
fn mount_owner_is_reported_by_every_attribute_path() {
    let root = setup().getattr(ROOT, 0).unwrap();
    assert_eq!((root.uid, root.gid), (0, 0));
    let mut fs = setup().owned_by(1000, 1001);
    let owned = |a: ufs_abi::payload::Attr| (a.uid, a.gid) == (1000, 1001);
    let dir = fs.lookup(ROOT, "dir", 0).unwrap();
    assert!(owned(dir));
    assert!(owned(fs.getattr(ROOT, 0).unwrap()));
    assert!(owned(fs.mkdir(ROOT, "new", 0).unwrap()));
    let file = created(&mut fs, "drawing.png");
    assert!(owned(file));
    assert!(owned(fs.setattr(file.node, Some(0), None, 0).unwrap()));
}
#[test]
fn file_operations_preserve_bytes_metadata_and_lifetimes() {
    use smbfs::{O_RDWR, O_TRUNC};
    use ufs_abi::payload::{SetTimes, MAX_WRITE};
    let mut fs = setup();
    let a = created(&mut fs, "file");
    assert_eq!(fs.create(ROOT, "file", 0, 0), Err(17));
    let h = fs.open(a.node, O_RDWR).unwrap();
    let bytes: Vec<_> = (0..MAX_WRITE * 2 + 37).map(|i| (i % 251) as u8).collect();
    assert_eq!(fs.write(h, 19, &bytes).unwrap(), bytes.len());
    assert_eq!(
        fs.backend().writes,
        vec![
            (19, MAX_WRITE),
            (19 + MAX_WRITE as u64, MAX_WRITE),
            (19 + 2 * MAX_WRITE as u64, 37)
        ]
    );
    assert_eq!(fs.read(h, 19, bytes.len()).unwrap(), bytes);
    assert_eq!(fs.read(h, 23, 101).unwrap(), bytes[4..105]);
    assert!(fs.read(h, 19 + bytes.len() as u64, 1).unwrap().is_empty());
    fs.fsync(h).unwrap();
    assert_eq!(fs.backend().flushes, 1);
    let a = fs
        .setattr(
            a.node,
            Some(7),
            Some(SetTimes {
                atime_ns: Some(1200),
                mtime_ns: None,
            }),
            1,
        )
        .unwrap();
    assert_eq!(a.size, 7);
    assert_eq!(fs.backend().basic, Some((0, 116444736000000012, 0, 0, 0)));
    fs.setattr(
        a.node,
        None,
        Some(SetTimes {
            atime_ns: None,
            mtime_ns: Some(3400),
        }),
        2,
    )
    .unwrap();
    assert_eq!(fs.backend().basic, Some((0, 0, 116444736000000034, 0, 0)));
    let st = fs.statfs(ROOT).unwrap();
    assert_eq!(
        (st.bsize, st.blocks, st.bfree, st.bavail, st.namelen),
        (4096, 1000, 400, 300, 255)
    );
    let before = fs.backend().closes;
    fs.release(h).unwrap();
    fs.release(h).unwrap();
    assert_eq!(fs.backend().closes, before + 1);
    let h = fs.open(a.node, O_RDWR | O_TRUNC).unwrap();
    assert!(fs.read(h, 0, 10).unwrap().is_empty());
    fs.release(h).unwrap();
}

/// A program that saves a drawing under a new name writes into the file that
/// it created, also when another machine takes the name at that moment, and
/// can see that the name has another file now.
#[test]
fn a_created_file_is_written_through_the_handle_that_create_returned() {
    use ufs_abi::{payload::Attr, Op, Request};
    let mut fs = setup();
    let payload = [&0o644u32.to_le_bytes()[..], &1u32.to_le_bytes(), &4u16.to_le_bytes(), b"file"].concat();
    let reply = fs.serve(&Request { id: 1, op: Op::Create, node: ROOT, payload: &payload }, 0).unwrap();
    let (attr, handle) = reply.split_at(Attr::SIZE);
    let ours = Attr::decode(attr).unwrap().node;
    fs.backend_mut().swap("file", b"theirs");
    let data = [handle, &0u64.to_le_bytes(), b"ours and longer"].concat();
    fs.serve(&Request { id: 2, op: Op::Write, node: ours, payload: &data }, 0).unwrap();
    assert_eq!(fs.backend().data["file"], b"theirs");
    assert_eq!(fs.backend().data["file (away)"], b"ours and longer");
    // The program's own file is what fstat and ftruncate are about.
    assert_eq!(fs.getattr(ours, 0).unwrap().size, 15);
    assert_eq!(fs.setattr(ours, Some(4), None, 0).unwrap().size, 4);
    assert_eq!(fs.backend().data["file"], b"theirs");
    // The name has a file with another number.
    let theirs = fs.lookup(ROOT, "file", 0).unwrap();
    assert_eq!((theirs.node == ours, theirs.size), (false, 6));
    assert_eq!(fs.getattr(ours, 2_000_000_000).unwrap().size, 4);
    fs.release(u64::from_le_bytes(handle.try_into().unwrap())).unwrap();
}
/// Each open of a node reaches the same file, or none.
#[test]
fn a_node_that_is_open_never_becomes_another_file() {
    let mut fs = setup();
    let (attr, handle) = fs.create(ROOT, "file", smbfs::O_RDWR, 0).unwrap();
    fs.backend_mut().swap("file", b"theirs");
    let open = fs.backend().handles.len();
    assert_eq!(fs.open(attr.node, 0), Err(116));
    assert_eq!(fs.backend().handles.len(), open, "the other file is closed again");
    fs.release(handle).unwrap();
    // Nobody has it open: its time stamps are not those of the other file.
    let times = ufs_abi::payload::SetTimes { atime_ns: None, mtime_ns: Some(0) };
    assert_eq!(fs.setattr(attr.node, None, Some(times), 0), Err(116));
    assert_eq!(fs.backend().basic, None);
}

/// The connection is lost after the server made the file, and another machine
/// takes the name. EEXIST would send the kernel to that file, to empty it.
#[test]
fn a_create_that_was_interrupted_does_not_lead_to_another_file() {
    let mut fs = setup();
    fs.backend_mut().replay_create = true;
    fs.backend_mut().drop_query = Some(b"theirs".to_vec());
    assert_eq!(fs.create(ROOT, "file", smbfs::O_RDWR, 0), Err(5));
    assert_eq!((fs.backend().reconnects, &fs.backend().data["file"][..]), (1, &b"theirs"[..]));
    assert_eq!(fs.create(ROOT, "file", smbfs::O_RDWR, 0), Err(17));
}
/// Without index numbers two files can have one node. A size that is asked or
/// set through a handle is that of the handle's file.
#[test]
fn a_size_belongs_to_the_handle_on_a_server_without_index_numbers() {
    use ufs_abi::{payload::Attr, Op, Request};
    let mut fs = setup();
    fs.backend_mut().no_index = true;
    let (attr, ours) = fs.create(ROOT, "file", smbfs::O_RDWR, 0).unwrap();
    fs.write(ours, 0, b"ours").unwrap();
    fs.backend_mut().swap("file", b"theirs");
    assert_eq!(fs.lookup(ROOT, "file", 0).unwrap().node, attr.node);
    let theirs = fs.open(attr.node, smbfs::O_RDWR).unwrap();
    let mut ask = |op, payload: &[u8]| {
        let reply = fs.serve(&Request { id: 1, op, node: attr.node, payload }, 0)?;
        Ok::<_, i32>(Attr::decode(&reply).unwrap().size)
    };
    assert_eq!(ask(Op::Getattr, &ours.to_le_bytes()), Ok(4));
    assert_eq!(ask(Op::Getattr, &theirs.to_le_bytes()), Ok(6));
    assert_eq!(ask(Op::Getattr, &[]), Ok(6), "the name has the other file");
    assert_eq!(ask(Op::Setattr, &[0u64.to_le_bytes(), theirs.to_le_bytes()].concat()), Ok(0));
    assert_eq!(ask(Op::Getattr, &99u64.to_le_bytes()), Err(9));
    assert_eq!(fs.backend().data["file (away)"], b"ours");
    assert_eq!(fs.backend().data["file"], b"");
    // A size that is set by name is that of the file with the name.
    fs.setattr(attr.node, Some(2), None, 0).unwrap();
    assert_eq!(fs.backend().data["file (away)"], b"ours");
}
/// A truncation by name is not made again when the server may have done it and
/// the name can have another file by now.
#[test]
fn a_truncation_that_was_interrupted_does_not_empty_another_file() {
    for (no_index, theirs, result) in [(true, "theirs", Err(5)), (true, "", Ok(0)), (false, "theirs", Err(116))] {
        let mut fs = setup();
        fs.backend_mut().no_index = no_index;
        let (attr, handle) = fs.create(ROOT, "file", smbfs::O_RDWR, 0).unwrap();
        fs.write(handle, 0, b"ours").unwrap();
        fs.release(handle).unwrap();
        fs.backend_mut().drop_size = Some(theirs.into());
        assert_eq!(fs.setattr(attr.node, Some(0), None, 0).map(|attr| attr.size), result);
        assert_eq!(fs.backend().data["file"], theirs.as_bytes());
        assert_eq!(fs.backend().reconnects, 1);
    }
}
/// An append that follows such an open starts where the file ends.
#[test]
fn an_open_of_a_replaced_file_forgets_the_size_of_the_one_before() {
    let mut fs = setup();
    let attr = created(&mut fs, "file");
    fs.setattr(attr.node, Some(2), None, 0).unwrap();
    fs.backend_mut().swap("file", b"longer than that");
    fs.open(attr.node, smbfs::O_WRONLY).unwrap();
    assert_eq!(fs.getattr(attr.node, 0).unwrap().size, 16);
}
#[test]
fn a_listing_has_the_number_of_the_file_that_took_the_name() {
    use ufs_abi::{payload::Reader, Op, Request};
    let mut fs = setup();
    let (ours, _) = fs.create(ROOT, "file", 0, 0).unwrap();
    let listed = |fs: &mut Namespace<Fake>| {
        let reply = fs.serve(&Request { id: 1, op: Op::Readdir, node: ROOT, payload: &[0; 8] }, 0).unwrap();
        let mut r = Reader::new(&reply);
        loop {
            r.u64().unwrap();
            let node = r.u64().unwrap();
            r.u32().unwrap();
            if r.name().unwrap() == b"file" { return node; }
        }
    };
    let queries = fs.backend().queries;
    assert_eq!(listed(&mut fs), ours.node);
    assert_eq!(fs.backend().queries, queries, "the listing says enough");
    fs.backend_mut().swap("file", b"theirs");
    let theirs = listed(&mut fs);
    assert_ne!(theirs, ours.node);
    assert_eq!(fs.lookup(ROOT, "file", 0).unwrap().node, theirs);
}

/// Each name that got another file is asked for. The kernel waits 5 seconds for
/// a page of the listing, and other programs wait for the daemon meanwhile.
#[test]
fn a_listing_of_many_replaced_files_answers_in_time() {
    use ufs_abi::{payload::Reader, Op, Request};
    let mut fs = setup();
    let names: Vec<_> = (0..6).map(|i| format!("replaced-{i}")).collect();
    for name in &names {
        created(&mut fs, name);
        fs.backend_mut().swap(name, b"theirs");
    }
    fs.backend_mut().slow = std::time::Duration::from_secs(1);
    let (mut cookie, mut listed) = (0u64, Vec::new());
    loop {
        let began = std::time::Instant::now();
        let reply = fs.serve(&Request { id: 1, op: Op::Readdir, node: ROOT, payload: &cookie.to_le_bytes() }, 0).unwrap();
        assert!(began.elapsed() < smbfs::OPERATION_TIMEOUT, "the kernel gave up on this page");
        if reply.is_empty() { break; }
        let mut r = Reader::new(&reply);
        let mut used = 0;
        while used < reply.len() {
            cookie = r.u64().unwrap();
            let node = r.u64().unwrap();
            r.u32().unwrap();
            let name = String::from_utf8(r.name().unwrap().to_vec()).unwrap();
            used += 22 + name.len();
            listed.push((name, node));
        }
    }
    fs.backend_mut().slow = std::time::Duration::ZERO;
    for name in &names {
        let node = fs.lookup(ROOT, name, 0).unwrap().node;
        assert_eq!(listed.iter().filter(|entry| **entry == (name.clone(), node)).count(), 1, "{name}");
    }
}

#[test]
fn reconnect_reopens_held_paths_without_replaying_create_or_truncate() {
    use smbfs::{O_RDWR, O_TRUNC};
    let mut fs = setup();
    let a = created(&mut fs, "file");
    let h = fs.open(a.node, O_RDWR | O_TRUNC).unwrap();
    fs.write(h, 0, b"saved bytes").unwrap();
    let other = fs.open(a.node, 0).unwrap();
    fs.rename(ROOT, "file", ROOT, "renamed").unwrap();
    fs.backend_mut().drop_read = true;
    assert_eq!(fs.read(h, 0, 11).unwrap(), b"saved bytes");
    assert_eq!(fs.read(other, 6, 5).unwrap(), b"bytes");
    assert_eq!(fs.backend().reconnects, 1);
    assert_eq!(fs.recovery_count(), 1);
    assert_eq!(fs.backend().reopened, 2);
    fs.release(h).unwrap();
    fs.release(other).unwrap();
    assert!(fs.backend().handles.is_empty());
}

#[test]
fn second_connection_failure_invalidates_every_file_id() {
    for during_reopen in [true, false] {
        let mut fs = setup();
        let a = created(&mut fs, "file");
        let h = fs.open(a.node, smbfs::O_RDWR).unwrap();
        let other = fs.open(a.node, 0).unwrap();
        fs.write(h, 0, b"intact").unwrap();
        fs.backend_mut().drop_read = true;
        if during_reopen {
            fs.backend_mut().fail_reopen = Some(2);
        } else {
            fs.backend_mut().fail_retry = true;
        }
        assert_eq!(fs.read(h, 0, 6), Err(5));
        assert_eq!(fs.backend().reconnects, 1);
        assert_eq!(fs.recovery_count(), 0);
        let closes = fs.backend().closes;
        fs.release(h).unwrap();
        fs.release(other).unwrap();
        // Check that release discards the failed session's FileIds locally.
        assert_eq!(fs.backend().closes, closes);
        assert_eq!(fs.read(h, 0, 1), Err(9));
    }
}

#[test]
fn protocol_failure_returns_eio_then_recovers_on_the_next_operation() {
    let mut fs = setup();
    let a = created(&mut fs, "file");
    let h = fs.open(a.node, smbfs::O_RDWR).unwrap();
    fs.write(h, 0, b"intact").unwrap();
    fs.backend_mut().protocol_read = true;
    assert_eq!(fs.read(h, 0, 6), Err(5));
    assert_eq!(fs.backend().reconnects, 0, "do not replay an integrity failure");
    assert_eq!(fs.read(h, 0, 6).unwrap(), b"intact");
    assert_eq!(fs.backend().reconnects, 1);
    fs.release(h).unwrap();
}

#[test]
fn reconnect_rejects_a_replaced_file_without_blocking_other_handles() {
    let mut fs = setup();
    let a = created(&mut fs, "file");
    let h = fs.open(a.node, smbfs::O_RDWR).unwrap();
    fs.write(h, 0, b"original").unwrap();
    let b = created(&mut fs, "other");
    let other = fs.open(b.node, smbfs::O_RDWR).unwrap();
    fs.write(other, 0, b"unaffected").unwrap();
    // Another client atomically replaces this path while the transport is lost.
    fs.backend_mut().identities.insert("file".into(), 999);
    fs.backend_mut().data.insert("file".into(), b"replacement".to_vec());
    fs.backend_mut().drop_read = true;
    assert_eq!(fs.read(h, 0, 8), Err(5));
    assert_eq!(fs.write(h, 0, b"corrupt"), Err(5));
    assert_eq!(fs.backend().data["file"], b"replacement");
    assert_eq!(fs.read(other, 0, 10).unwrap(), b"unaffected");
    assert!(fs.lookup(ROOT, "target", 1).is_ok());
    fs.release(h).unwrap();
    fs.release(other).unwrap();
}

#[test]
fn readdir_uses_enumeration_metadata_and_skips_unrepresentable_names() {
    use ufs_abi::{Op, Request, payload::Reader};
    let mut fs = setup();
    for i in 0..1500 {
        fs.backend_mut().files.insert(format!("entry-{i:04}-{}", "x".repeat(60)), false);
    }
    fs.backend_mut().files.insert("z".repeat(300), false);
    fs.backend_mut().phantom = true;
    let queries = fs.backend().queries;
    let mut cookie = 0u64;
    let mut names = Vec::new();
    loop {
        let payload = cookie.to_le_bytes();
        let reply = fs.serve(&Request { id: 1, op: Op::Readdir, node: ROOT, payload: &payload }, 0).unwrap();
        if reply.is_empty() { break; }
        let mut r = Reader::new(&reply);
        let mut used = 0;
        while used < reply.len() {
            cookie = r.u64().unwrap();
            r.u64().unwrap();
            r.u32().unwrap();
            let name = std::str::from_utf8(r.name().unwrap()).unwrap();
            used += 22 + name.len();
            names.push(name.to_owned());
        }
    }
    assert_eq!(fs.backend().queries, queries, "no per-entry open/query/close");
    assert_eq!(names.len(), 1503);
    assert_eq!(fs.backend().list_calls, 17, "one pass over server batches");
    assert!(names.contains(&"deleted-after-enumeration".into()));
    assert!(names.iter().all(|n| n.len() <= 255));
}
