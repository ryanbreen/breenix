//! Transport-independent SMB namespace and UFS attribute mapping.
use libsmb::msg::{
    access_mask as access, create_options as options, CreateDisposition, DirectoryEntry,
    FileAllInformation, FileFsFullSizeInformation, FileId, SetInfo,
};
use std::{collections::BTreeMap, time::Instant};
mod connection;
mod files;
pub use connection::Connection;
pub use files::{
    Statfs, OPERATION_TIMEOUT, O_DIRECTORY, O_RDWR, O_TRUNC, O_WRONLY,
};
pub use ufs_abi::payload::ROOT;
use ufs_abi::payload::{Attr, S_IFDIR, S_IFREG};

/// Backend calls must honor the deadline installed for the whole operation.
pub trait Backend {
    fn set_deadline(&mut self, deadline: Instant) -> Result<(), u32>;
    fn reconnect(&mut self, deadline: Instant) -> Result<(), u32>;
    fn read_at(&mut self, id: FileId, offset: u64, length: usize) -> Result<Vec<u8>, u32>;
    fn write_at(&mut self, id: FileId, offset: u64, data: &[u8]) -> Result<(), u32>;
    fn flush(&mut self, id: FileId) -> Result<(), u32>;
    fn query_fs_size(&mut self, id: FileId) -> Result<FileFsFullSizeInformation, u32>;
    fn open(
        &mut self,
        path: &str,
        access: u32,
        disposition: CreateDisposition,
        options: u32,
    ) -> Result<FileId, u32>;
    fn close(&mut self, id: FileId) -> Result<(), u32>;
    fn query_file(&mut self, id: FileId) -> Result<FileAllInformation, u32>;
    /// What the server says of the file at `path`, which is opened and closed for it.
    fn query_path(
        &mut self,
        path: &str,
        access: u32,
        disposition: CreateDisposition,
        options: u32,
    ) -> Result<FileAllInformation, u32> {
        with_open(self, path, access, disposition, options, |b, id| b.query_file(id))
    }
    /// Open the file at `path`, and what the server says of it. An error leaves nothing open.
    fn open_query(
        &mut self,
        path: &str,
        access: u32,
        disposition: CreateDisposition,
        options: u32,
    ) -> Result<(FileId, FileAllInformation), u32> {
        let id = self.open(path, access, disposition, options)?;
        match self.query_file(id) {
            Ok(info) => Ok((id, info)),
            Err(status) => {
                if !files::invalid_session(status) {
                    let _ = self.close(id);
                }
                Err(status)
            }
        }
    }
    fn list_batch(&mut self, id: FileId, restart: bool) -> Result<Vec<DirectoryEntry>, u32>;
    fn list_handle(&mut self, id: FileId) -> Result<Vec<DirectoryEntry>, u32>;
    fn set_info(&mut self, id: FileId, info: SetInfo<'_>) -> Result<(), u32>;
}
/// What `f` says of the file that is open at `path` for it alone.
fn with_open<B: Backend + ?Sized, T>(
    backend: &mut B,
    path: &str,
    access: u32,
    disposition: CreateDisposition,
    options: u32,
    f: impl FnOnce(&mut B, FileId) -> Result<T, u32>,
) -> Result<T, u32> {
    let id = backend.open(path, access, disposition, options)?;
    let result = f(backend, id);
    if result.as_ref().is_err_and(|e| files::invalid_session(*e)) {
        return result;
    }
    let close = backend.close(id);
    if let Err(status) = &close {
        if files::invalid_session(*status) {
            return Err(*status);
        }
    }
    match result {
        Ok(v) => close.map(|()| v),
        Err(e) => Err(e),
    }
}
fn client_error(e: libsmb::client::Error) -> u32 {
    match e {
        libsmb::client::Error::Status(s) => s.0,
        libsmb::client::Error::Io(_) => files::DISCONNECTED,
        libsmb::client::Error::Protocol => files::PROTOCOL,
    }
}
pub fn errno(status: u32) -> i32 {
    match status {
        0xc000_0008 => 9,
        0xc000_0034 | 0xc000_003a | 0xc000_000f => 2,
        0xc000_0022 | 0xc000_006d => 13,
        0xc000_00a2 => 30,
        0xc000_0035 => 17,
        0xc000_0101 => 39,
        0xc000_0103 => 20,
        0xc000_00ba => 21,
        0xc000_007f => 28,
        0xc000_0043 => 16,
        0xc000_000d | 0xc000_0033 => 22,
        0xc000_0106 => 36,
        files::STALE => 116,
        _ => 5,
    }
}
pub fn filetime_ns(t: u64) -> u64 {
    t.saturating_sub(116_444_736_000_000_000)
        .saturating_mul(100)
}
pub fn attr(node: u64, i: &FileAllInformation) -> Attr {
    Attr {
        node,
        size: i.end_of_file,
        mode: if i.directory {
            S_IFDIR | 0o755
        } else {
            S_IFREG | 0o644
        },
        nlink: i.links,
        uid: 0,
        gid: 0,
        atime_ns: filetime_ns(i.last_access_time),
        mtime_ns: filetime_ns(i.last_write_time),
    }
}
fn validate(name: &str) -> Result<(), i32> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > ufs_abi::NAME_MAX
        || name.contains(['/', '\\', ':', '\0'])
    {
        Err(22)
    } else {
        Ok(())
    }
}
fn within(path: &str, root: &str) -> bool {
    path == root || path.strip_prefix(root).is_some_and(|s| s.starts_with('\\'))
}
struct Node {
    path: String,
    parent: u64,
    /// The file's index number on the server, or 0 until it is known.
    file: u64,
}
struct DirectoryScan {
    id: Option<FileId>,
    first: bool,
    entries: Vec<DirectoryEntry>,
}
pub struct Namespace<B> {
    backend: B,
    nodes: BTreeMap<u64, Node>,
    paths: BTreeMap<String, u64>,
    cache: BTreeMap<u64, (u64, Attr)>,
    next: u64,
    handles: BTreeMap<u64, files::Handle>,
    next_handle: u64,
    connected: bool,
    /// When the request that is served must be done, if it takes more than one
    /// operation on the server.
    until: Option<Instant>,
    recoveries: u64,
    recovery_pending: bool,
    scans: BTreeMap<u64, DirectoryScan>,
    /// The local uid and gid that files and directories report (mount options `uid=` and `gid=`).
    owner: (u32, u32),
}
impl<B: Backend> Namespace<B> {
    pub fn new(backend: B) -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            ROOT,
            Node {
                path: String::new(),
                parent: ROOT,
                file: 0,
            },
        );
        let mut paths = BTreeMap::new();
        paths.insert(String::new(), ROOT);
        Self {
            backend,
            nodes,
            paths,
            cache: BTreeMap::new(),
            next: ROOT + 1,
            handles: BTreeMap::new(),
            next_handle: 1,
            connected: true,
            until: None,
            recoveries: 0,
            recovery_pending: false,
            scans: BTreeMap::new(),
            owner: (0, 0),
        }
    }
    /// Report files and directories as owned by `uid` and `gid`.
    ///
    /// The server checks access as the share's one account, so the kernel's
    /// mode checks need a local owner who may write; root's 0755 would refuse everyone else.
    pub fn owned_by(mut self, uid: u32, gid: u32) -> Self {
        self.owner = (uid, gid);
        self
    }
    fn attr(&self, node: u64, info: &FileAllInformation) -> Attr {
        Attr { uid: self.owner.0, gid: self.owner.1, ..attr(node, info) }
    }
    pub fn recovery_count(&self) -> u64 {
        self.recoveries
    }
    pub fn backend(&self) -> &B {
        &self.backend
    }
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }
    pub fn invalidate(&mut self) {
        self.cache.clear();
    }
    pub fn path(&self, node: u64) -> Result<&str, i32> {
        self.nodes.get(&node).map(|n| n.path.as_str()).ok_or(2)
    }
    pub fn parent(&self, node: u64) -> Result<(u64, String), i32> {
        if node == ROOT {
            return Err(2);
        }
        let n = self.nodes.get(&node).ok_or(2)?;
        let name = n.path.rsplit('\\').next().ok_or(2)?.to_owned();
        Ok((n.parent, name))
    }
    fn child(&self, parent: u64, name: &str) -> Result<String, i32> {
        validate(name)?;
        let p = self.path(parent)?;
        Ok(if p.is_empty() {
            name.to_owned()
        } else {
            format!("{p}\\{name}")
        })
    }
    /// The node of the file at `path`, whose index number is `file` (0 if not
    /// known). Another file at the path is another node: another machine
    /// renamed or deleted the old one, which whoever has it open still has.
    fn node(&mut self, path: String, parent: u64, file: u64) -> u64 {
        if let Some((&n, node)) = self.paths.get(&path).and_then(|n| Some((n, self.nodes.get_mut(n)?))) {
            if node.file == 0 {
                node.file = file;
            }
            if file == 0 || node.file == file {
                return n;
            }
            self.forget(&path);
        }
        let n = self.next;
        self.next += 1;
        self.paths.insert(path.clone(), n);
        self.nodes.insert(n, Node { path, parent, file });
        n
    }
    /// The node of a directory's entry. A listing can be older than what is
    /// known of the name, so when they differ the server says which file it is.
    /// None if that has to be asked after `late`.
    fn listed(&mut self, parent: u64, entry: &DirectoryEntry, late: Option<Instant>, now: u64) -> Result<Option<u64>, i32> {
        let path = self.child(parent, &entry.name)?;
        let known = self.paths.get(&path).map_or(0, |&node| self.file(node));
        if known != 0 && entry.file_id != 0 && known != entry.file_id {
            if late.is_some_and(|late| Instant::now() >= late) {
                return Ok(None);
            }
            match self.ask(path.clone(), parent, now) {
                Ok(attr) => return Ok(Some(attr.node)),
                Err(2) => return Ok(Some(self.node(path, parent, 0))),
                Err(error) => return Err(error),
            }
        }
        Ok(Some(self.node(path, parent, entry.file_id)))
    }
    fn with_handle<T>(
        &mut self,
        path: &str,
        access: u32,
        disp: CreateDisposition,
        opts: u32,
        mut f: impl FnMut(&mut B, FileId) -> Result<T, u32>,
    ) -> Result<T, i32> {
        self.operation(|s| {
            with_open(&mut s.backend, path, access, disp, opts, &mut f)
        })
    }
    /// The file at a name. What the server said less than a second ago answers
    /// for a file that nobody here has open; an open one can have lost its name.
    pub fn lookup(&mut self, parent: u64, name: &str, now: u64) -> Result<Attr, i32> {
        let path = self.child(parent, name)?;
        if let Some(a) = self.paths.get(&path).and_then(|&node| self.fresh(node, now)) {
            if self.held(a.node, 0).is_none() {
                return Ok(a);
            }
        }
        self.ask(path, parent, now)
    }
    /// What is remembered of a node for less than a second.
    fn fresh(&self, node: u64, now: u64) -> Option<Attr> {
        let &(at, a) = self.cache.get(&node)?;
        now.checked_sub(at).is_some_and(|age| age < 1_000_000_000).then_some(a)
    }
    /// The file that the server has at `path` now.
    fn ask(&mut self, path: String, parent: u64, now: u64) -> Result<Attr, i32> {
        let info = self.operation(|s| {
            s.backend.query_path(&path, access::READ_ATTRIBUTES, CreateDisposition::Open, 0)
        })?;
        let n = self.node(path, parent, info.index_number);
        let a = self.attr(n, &info);
        self.cache.insert(n, (now, a));
        Ok(a)
    }
    pub fn getattr(&mut self, node: u64, now: u64) -> Result<Attr, i32> {
        if let Some(a) = self.fresh(node, now) {
            return Ok(a);
        }
        if let Some(handle) = self.held(node, access::READ_ATTRIBUTES) {
            return self.held_attr(node, handle, None, now);
        }
        let path = self.path(node)?.to_owned();
        let file = self.file(node);
        let info = self.operation(|s| {
            s.backend.query_path(&path, access::READ_ATTRIBUTES, CreateDisposition::Open, 0)
                .and_then(|info| files::same(file, info))
        })?;
        let a = self.attr(node, &info);
        self.cache.insert(node, (now, a));
        Ok(a)
    }
    pub fn readdir(&mut self, node: u64) -> Result<Vec<DirectoryEntry>, i32> {
        let path = self.path(node)?.to_owned();
        self.with_handle(
            &path,
            access::LIST_DIRECTORY,
            CreateDisposition::Open,
            options::DIRECTORY_FILE,
            |b, h| b.list_handle(h),
        )
    }
    pub fn mkdir(&mut self, parent: u64, name: &str, now: u64) -> Result<Attr, i32> {
        let path = self.child(parent, name)?;
        self.invalidate();
        let info = self.operation(|s| {
            s.backend.query_path(&path, access::READ_ATTRIBUTES, CreateDisposition::Create, options::DIRECTORY_FILE)
        })?;
        let n = self.node(path, parent, info.index_number);
        let a = self.attr(n, &info);
        self.cache.insert(n, (now, a));
        Ok(a)
    }
    fn remove(&mut self, parent: u64, name: &str, dir: bool) -> Result<(), i32> {
        let path = self.child(parent, name)?;
        self.invalidate();
        self.with_handle(
            &path,
            access::DELETE,
            CreateDisposition::Open,
            if dir {
                options::DIRECTORY_FILE
            } else {
                options::NON_DIRECTORY_FILE
            },
            |b, h| b.set_info(h, SetInfo::Disposition(true)),
        )?;
        self.forget(&path);
        Ok(())
    }
    fn forget(&mut self, path: &str) {
        for handle in self.handles.values_mut() {
            if handle.path.as_ref().is_some_and(|p| within(p, path)) {
                handle.path = None;
            }
        }
        let dead: Vec<_> = self
            .nodes
            .iter()
            .filter(|(_, n)| within(&n.path, path))
            .map(|(&id, n)| (id, n.path.clone()))
            .collect();
        for (id, p) in dead {
            self.nodes.remove(&id);
            self.paths.remove(&p);
            self.cache.remove(&id);
            // Retire scan allocations and the remote handle with their node.
            if let Some(scan) = self.scans.remove(&id) {
                if let Some(file) = scan.id { let _ = self.backend.close(file); }
            }
        }
    }
    pub fn unlink(&mut self, p: u64, n: &str) -> Result<(), i32> {
        self.remove(p, n, false)
    }
    pub fn rmdir(&mut self, p: u64, n: &str) -> Result<(), i32> {
        self.remove(p, n, true)
    }
    pub fn rename(&mut self, from: u64, name: &str, to: u64, new: &str) -> Result<(), i32> {
        self.rename_as(from, name, to, new, true)
    }
    /// Rename, but EEXIST when `new` is taken: the server checks and renames in one step
    /// (MS-FSCC 2.4.37, ReplaceIfExists).
    pub fn rename_new(&mut self, from: u64, name: &str, to: u64, new: &str) -> Result<(), i32> {
        self.rename_as(from, name, to, new, false)
    }
    fn rename_as(&mut self, from: u64, name: &str, to: u64, new: &str, replace: bool) -> Result<(), i32> {
        let old = self.child(from, name)?;
        let dest = self.child(to, new)?;
        if old == dest {
            return if replace { Ok(()) } else { Err(17) };
        }
        self.invalidate();
        self.with_handle(&old, access::DELETE, CreateDisposition::Open, 0, |b, h| {
            b.set_info(
                h,
                SetInfo::Rename {
                    replace_if_exists: replace,
                    name: &dest,
                },
            )
        })?;
        self.forget(&dest);
        for handle in self.handles.values_mut() {
            if let Some(path) = &mut handle.path {
                if within(path, &old) {
                    *path = format!("{}{}", dest, &path[old.len()..]);
                }
            }
        }
        let changes: Vec<_> = self
            .nodes
            .iter()
            .filter(|(_, n)| within(&n.path, &old))
            .map(|(&id, n)| (id, n.path.clone()))
            .collect();
        for (id, p) in changes {
            self.paths.remove(&p);
            let n = self.nodes.get_mut(&id).unwrap();
            n.path = format!("{}{}", dest, &p[old.len()..]);
            if p == old {
                n.parent = to;
            }
            self.paths.insert(n.path.clone(), id);
        }
        Ok(())
    }
}

mod mount_options;
pub use mount_options::{
    parse_credentials, parse_mount_options, read_credentials, Credentials, MountOptions,
};

mod dispatch;

pub mod shares;
