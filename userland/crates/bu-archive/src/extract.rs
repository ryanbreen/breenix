//! Pass one validated component to each *at call. Replace leaves by
//! exclusive creation unless safely overwriting. Hard links refer only to
//! materialized members, and symlinks are installed after the last data write.
use super::*;
pub(crate) mod backup;
mod incremental;
mod links;
pub(crate) mod policy;
mod replace;
pub(crate) mod zip;
#[cfg(target_os = "breenix")]
use libbreenix::syscall::{nr, raw};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, CString},
    fs::{File, Permissions},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, PermissionsExt},
    },
    rc::Rc,
};

const FOLLOW_DIRECTORY: i32 = bu_sys::OpenFlags::DIRECTORY as i32;
const DIRECTORY: i32 = FOLLOW_DIRECTORY | bu_sys::OpenFlags::NOFOLLOW as i32;
#[cfg(target_os = "breenix")]
const NEW: i32 = 1 | 0x40 | 0x80 | bu_sys::OpenFlags::NOFOLLOW as i32;
#[cfg(target_os = "breenix")]
const INSPECT: i32 = 0x200000 | bu_sys::OpenFlags::NOFOLLOW as i32;

// POSIX openat, mkdirat, linkat, symlinkat, and mknodat.
// mkdirat(2) and mknodat(2) take mode_t, as in bu_sys::make_node.
extern "C" {
    #[cfg(target_os = "breenix")]
    fn fchownat(fd: i32, path: *const std::ffi::c_char, uid: u32, gid: u32, flags: i32) -> i32;
    fn openat(fd: i32, path: *const std::ffi::c_char, flags: i32, ...) -> i32;
    #[cfg(not(target_os = "breenix"))]
    fn mkdirat(fd: i32, name: *const std::ffi::c_char, mode: bu_sys::Mode) -> i32;
    fn unlinkat(fd: i32, name: *const std::ffi::c_char, flags: i32) -> i32;
    fn linkat(
        from: i32,
        old: *const std::ffi::c_char,
        to: i32,
        new: *const std::ffi::c_char,
        flags: i32,
    ) -> i32;
    #[cfg(not(target_os = "breenix"))]
    fn symlinkat(target: *const std::ffi::c_char, dir: i32, name: *const std::ffi::c_char) -> i32;
    fn fchown(fd: i32, uid: u32, gid: u32) -> i32;
    #[cfg(target_os = "freebsd")]
    fn mknodat(fd: i32, name: *const std::ffi::c_char, mode: bu_sys::Mode, dev: u64) -> i32;
    #[cfg(any(target_os = "linux", target_os = "breenix"))]
    fn mknodat(fd: i32, name: *const std::ffi::c_char, mode: u32, dev: u64) -> i32;
    #[cfg(target_os = "macos")]
    fn mkfifoat(fd: i32, name: *const std::ffi::c_char, mode: u16) -> i32;
}
// The E6 static library lacks the two hosted *at exports. Use the
// same negative errno convention as bu_sys::directory on this target.
#[cfg(target_os = "breenix")]
fn syscall_result(value: u64) -> Result<()> {
    match value as i64 {
        error @ ..=-1 => Err(io::Error::from_raw_os_error(-error as i32)),
        _ => Ok(()),
    }
}
fn check(rc: i32) -> Result<()> {
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn open(parent: &File, name: &CStr, flags: i32) -> Result<File> {
    // SAFETY: live directory and C string. A successful open transfers a new fd.
    let fd = unsafe { openat(parent.as_raw_fd(), name.as_ptr(), flags, 0o600u32) };
    check(fd)?;
    Ok(unsafe { File::from_raw_fd(fd) })
}
fn entry<'a>(parent: &'a File, name: &'a CStr) -> bu_sys::Entry<'a> {
    bu_sys::Entry {
        parent: Some(parent),
        name: path(name.to_bytes()),
    }
}

fn create_new(parent: &File, leaf: &CStr) -> Result<File> {
    #[cfg(target_os = "breenix")]
    return open(parent, leaf, NEW);
    #[cfg(not(target_os = "breenix"))]
    entry(parent, leaf).create_new(0o600)
}

fn directory(parent: &File, name: &CStr, create: bool) -> Result<File> {
    directory_with_flags(parent, name, create, DIRECTORY)
}
fn directory_with_flags(parent: &File, name: &CStr, create: bool, flags: i32) -> Result<File> {
    match open(parent, name, flags) {
        Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
            // SAFETY: name is a single terminated component under parent.
            #[cfg(target_os = "breenix")]
            syscall_result(unsafe {
                raw::syscall3(
                    nr::MKDIRAT,
                    parent.as_raw_fd() as u64,
                    name.as_ptr() as u64,
                    0o777,
                )
            })?;
            #[cfg(not(target_os = "breenix"))]
            check(unsafe { mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o777) })?;
            open(parent, name, flags)
        }
        result => result,
    }
}
fn unlink(parent: &File, name: &CStr, tar: bool) -> Result<()> {
    // SAFETY: a single terminated component. No directory or symlink traversal.
    match check(unsafe { unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) }) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e)
            if tar
                && matches!(
                    e.kind(),
                    io::ErrorKind::IsADirectory | io::ErrorKind::PermissionDenied
                ) =>
        {
            // Remove the leaf only if it is an empty directory.
            #[cfg(target_os = "breenix")]
            return check(unsafe { unlinkat(parent.as_raw_fd(), name.as_ptr(), 0x200) });
            #[cfg(not(target_os = "breenix"))]
            entry(parent, name).remove(true)
        }
        r => r,
    }
}

pub fn clean(name: &[u8], strip: usize, absolute: bool) -> Result<Vec<u8>> {
    let mut parts = vec![];
    for part in name.split(|&c| c == b'/').filter(|p| !p.is_empty()) {
        match part {
            b".." => {
                if !absolute || parts.pop().is_none() {
                    return Err(bad("member escapes extraction directory"));
                }
            }
            _ => parts.push(part),
        }
    }
    let parts: Vec<_> = parts
        .into_iter()
        .skip(strip)
        .filter(|s| *s != b".")
        .collect();
    let name = parts.join(&b'/');
    if name.len() > PATH_LIMIT || name.contains(&0) {
        return Err(bad("invalid extraction path"));
    }
    Ok(name)
}
struct Attr {
    mode: u32,
    owner: Option<(u32, u32)>,
    time: Option<(i64, i64)>,
}
impl Attr {
    // Do not follow the final link when restoring ownership or timestamps.
    fn apply_at(&self, dir: &File, name: &CStr) -> Result<()> {
        if let Some((uid, gid)) = self.owner {
            #[cfg(target_os = "breenix")]
            // SAFETY: live dirfd, terminated name, and AT_SYMLINK_NOFOLLOW.
            check(unsafe { fchownat(dir.as_raw_fd(), name.as_ptr(), uid, gid, 0x100) })?;
            #[cfg(not(target_os = "breenix"))]
            entry(dir, name).set_owner_nofollow(uid, gid)?;
        }
        if let Some((tv_sec, tv_nsec)) = self.time {
            bu_sys::set_link_times_at(dir.as_fd(), name, bu_sys::Timespec { tv_sec, tv_nsec })?;
        }
        Ok(())
    }
    fn apply_member(&self, file: &File, tar_name: Option<&[u8]>) -> Result<()> {
        if let Some((uid, gid)) = self.owner {
            // SAFETY: open descriptor and scalar account IDs.
            if let Err(err) = check(unsafe { fchown(file.as_raw_fd(), uid, gid) }) {
                let Some(name) = tar_name else {
                    return Err(err);
                };
                let failure = replace::message(
                    name,
                    &format!(
                        "Cannot change ownership to uid {uid}, gid {gid}: {}",
                        bu_diag::file_error(&err)
                    ),
                );
                // Still restore ordinary permissions and times. Never
                // activate set-ID bits under a different owner.
                let safe = Self {
                    mode: self.mode & !0o6000,
                    owner: None,
                    time: self.time,
                };
                safe.apply(file)?;
                return Err(failure);
            }
        }
        self.apply(file)
    }
    fn apply(&self, file: &File) -> Result<()> {
        file.set_permissions(Permissions::from_mode(self.mode))?;
        if let Some(t) = self.time {
            bu_sys::datetime::set_fd_times(file.as_raw_fd(), t, t)?
        }
        Ok(())
    }
}

// GNU tar, --numeric-owner. Resolve local account names once and
// fall back to the recorded number if the name isn't known here.
#[derive(Default)]
pub(super) struct Accounts(OnceCell<BTreeMap<Vec<u8>, u32>>);
impl Accounts {
    pub(super) fn resolve(&self, file: &str, name: &[u8], fallback: u32) -> u32 {
        use std::io::BufRead;
        if name.is_empty() {
            return fallback;
        }
        if let Some(ids) = self.0.get() {
            return ids.get(name).copied().unwrap_or(fallback);
        }
        let mut cache = BTreeMap::new();
        let Ok(table) = File::open(file) else {
            return fallback;
        };
        // Bound individual records and the reverse cache independently.
        // When it fills, keep scanning for the requested name.
        let mut input = io::BufReader::new(table);
        let mut budget = Some(EXT_LIMIT);
        let mut line = Vec::new();
        loop {
            line.clear();
            match input
                .by_ref()
                .take(EXT_LIMIT as u64)
                .read_until(b'\n', &mut line)
            {
                Ok(0) => break,
                Err(_) => return fallback,
                _ => {}
            }
            if line.len() == EXT_LIMIT && !line.ends_with(b"\n") {
                if input.skip_until(b'\n').is_err() {
                    return fallback;
                }
                continue;
            }
            let mut fields = line.trim_ascii_end().split(|&b| b == b':');
            let key = fields.next().unwrap_or_default();
            let Some(id) = fields.nth(1).and_then(bu_sys::identity::parse::id) else {
                continue;
            };
            // Use the same per-name overhead as unpack::charge.
            budget = budget.and_then(|n| n.checked_sub(96 + key.len()));
            if budget.is_some() {
                cache.entry(key.to_vec()).or_insert(id);
            } else if name == key {
                return cache.get(name).copied().unwrap_or(id);
            }
        }
        let id = cache.get(name).copied().unwrap_or(fallback);
        if budget.is_some() {
            self.0.get_or_init(|| cache);
        }
        id
    }
}

#[test]
fn lookup_beyond_archive_extension_limit() {
    let path = std::env::temp_dir().join(format!("tar-accounts-{}", std::process::id()));
    let mut table = File::create_new(&path).unwrap();
    table.write_all(&vec![b'\n'; EXT_LIMIT]).unwrap();
    table.write_all(b"late:x:42:42::/:/bin/sh\n").unwrap();
    let id = Accounts::default().resolve(path.to_str().unwrap(), b"late", 7);
    std::fs::remove_file(path).unwrap();
    assert_eq!(id, 42);
}

struct PendingLink {
    target: Vec<u8>,
    attr: Attr,
    installed: OnceCell<Vec<u8>>,
}
fn hard_link(source: &File, old: &CStr, parent: &File, leaf: &CStr) -> Result<()> {
    // SAFETY: both names remain terminated under live directory descriptors.
    // linkat(2) without AT_SYMLINK_FOLLOW links the leaf itself.
    check(unsafe {
        linkat(
            source.as_raw_fd(),
            old.as_ptr(),
            parent.as_raw_fd(),
            leaf.as_ptr(),
            0,
        )
    })
}

pub struct Root {
    users: Accounts,
    groups: Accounts,
    tar: bool,
    root: File,
    mask: u32,
    privileged: bool,
    parents: bool,
    files: BTreeSet<Vec<u8>>,
    symlinks: BTreeMap<Vec<u8>, Rc<PendingLink>>,
    dirs: BTreeMap<Vec<u8>, Attr>,
    active: Vec<Vec<u8>>,
}
impl Root {
    pub fn new(dir: &Path, opts: &Options) -> Result<Self> {
        let privileged = bu_sys::user_ids().1 == 0;
        if !opts.tar && opts.uid.is_some() {
            if opts.no_owner {
                return Err(bad("-R conflicts with --no-preserve-owner"));
            }
            if !privileged {
                return Err(bad("-R requires privilege on copy-in"));
            }
        }
        let root = File::open(dir)?;
        let mask = bu_sys::replace_umask(0);
        bu_sys::replace_umask(mask);
        Ok(Self {
            users: Accounts::default(),
            groups: Accounts::default(),
            tar: opts.tar,
            root,
            mask,
            privileged,
            parents: opts.tar || opts.parents,
            files: BTreeSet::new(),
            symlinks: BTreeMap::new(),
            dirs: BTreeMap::new(),
            active: vec![],
        })
    }
    pub(super) fn enter_top(&mut self, top: &[u8]) -> Result<()> {
        // An earlier member may have written a file or queued a symlink here.
        if self.files.contains(top) || self.symlinks.contains_key(top) {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        // Follow links in the command-line destination. Member walks
        // start at the resulting descriptor and still use DIRECTORY.
        let mut dir = if top.starts_with(b"/") {
            File::open("/")?
        } else {
            self.root.try_clone()?
        };
        for part in top.split(|&b| b == b'/').filter(|p| !p.is_empty()) {
            dir = directory_with_flags(&dir, &CString::new(part)?, true, FOLLOW_DIRECTORY)?;
        }
        self.root = dir;
        Ok(())
    }
    fn parent(&self, name: &[u8], create: bool) -> Result<(File, CString)> {
        let mut pieces = name.split(|&c| c == b'/');
        let leaf = pieces
            .next_back()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("empty member"))?;
        let mut dir = self.root.try_clone()?;
        let mut prefix = vec![];
        for part in pieces {
            if !prefix.is_empty() {
                prefix.push(b'/')
            }
            prefix.extend_from_slice(part);
            if self.symlinks.contains_key(&prefix) {
                return Err(bad("symbolic link in member path"));
            }
            dir = directory(&dir, &CString::new(part)?, create)?;
        }
        Ok((dir, CString::new(leaf)?))
    }
    fn restore_directory(&self, name: &[u8], attr: &Attr) -> Result<()> {
        let (parent, leaf) = self.parent(name, false)?;
        attr.apply_member(&directory(&parent, &leaf, false)?, self.tar.then_some(name))
    }
    pub(super) fn root_xattrs(&self, o: &Options, e: &Entry) {
        if !matches!(
            o.extraction.choice,
            Some("no-overwrite-dir" | "keep-old-files" | "skip-old-files")
        ) {
            tar::xattrs::restore(o, &self.root, e);
        }
    }
    pub fn add(&mut self, o: &Options, e: &Entry, r: &mut impl Read) -> Result<()> {
        let (parent, leaf) = self.parent(&e.name, self.parents)?;
        if !o.tar && !o.unconditional && e.kind() != DIR {
            #[cfg(target_os = "breenix")]
            let existing = open(&parent, &leaf, INSPECT);
            #[cfg(not(target_os = "breenix"))]
            let existing = entry(&parent, &leaf).status();
            let newer = match existing {
                #[cfg(target_os = "breenix")]
                Ok(old) => old.metadata()?.mtime() >= e.mtime.0,
                #[cfg(not(target_os = "breenix"))]
                Ok(old) => old.st_mtime >= e.mtime.0,
                Err(err) if err.kind() == io::ErrorKind::NotFound => false,
                Err(err) => return Err(err),
            };
            if newer {
                io::stderr().write_all(
                    &[
                        b"cpio: ",
                        &e.name[..],
                        b" not created: newer or same age version exists\n",
                    ]
                    .concat(),
                )?;
                return Ok(());
            }
        }
        let mut mode = e.mode & 0o7777;
        if !self.privileged || !o.preserve || o.no_owner {
            mode &= !0o6000
        }
        if o.tar && !o.preserve && (!self.privileged || o.extraction.mask) {
            mode &= !self.mask
        }
        let restore_owner = (self.privileged || o.extraction.same_owner) && !o.no_owner;
        let owner = if o.tar && restore_owner && !o.numeric {
            (
                self.users.resolve("/etc/passwd", &e.user, e.uid),
                self.groups.resolve("/etc/group", &e.group, e.gid),
            )
        } else if o.tar {
            (e.uid, e.gid)
        } else {
            (o.uid.unwrap_or(e.uid), o.gid.unwrap_or(e.gid))
        };
        let attr = Attr {
            mode,
            owner: restore_owner.then_some(owner),
            time: (o.tar && !o.extraction.touch || o.times).then_some(e.mtime),
        };
        if e.hard && e.name == e.link && self.files.contains(&e.name) {
            return Ok(());
        }
        let pending = if e.hard {
            let link = self.symlinks.get(&e.link).cloned();
            if link.is_none() && !self.files.contains(&e.link) {
                return Err(bad("hard link target is not an extracted file"));
            }
            link
        } else {
            None
        };
        if matches!(e.kind(), CHAR | BLOCK) && !self.privileged {
            return Err(bad("device requires privilege"));
        }
        if e.name == b"." && e.kind() == DIR && o.extraction.top.is_some() {
            self.root_xattrs(o, e);
            if !matches!(
                o.extraction.choice,
                Some("no-overwrite-dir" | "keep-old-files" | "skip-old-files")
            ) {
                self.dirs.insert(e.name.clone(), attr);
            }
            if o.incremental {
                self.restore(o, e)?;
            }
            return Ok(());
        }
        let mut existing = None;
        if o.tar {
            match self.prepare(o, e, &parent, &leaf)? {
                replace::Action::Skip => return Ok(()),
                replace::Action::Reuse(file) => existing = Some(file),
                replace::Action::Create => {}
            }
            if e.kind() != DIR {
                self.dirs.remove(&e.name);
            }
        }
        if let Some(link) = pending {
            self.files.remove(&e.name);
            self.symlinks.insert(e.name.clone(), link);
            return Ok(());
        }
        self.symlinks.remove(&e.name);
        self.files.remove(&e.name);
        if e.kind() == DIR {
            let dir = directory(&parent, &leaf, true)?;
            tar::xattrs::restore(o, &dir, e);
            self.dirs.insert(e.name.clone(), attr);
            // Incremental archives put directory inventories before file
            // bodies. Apply the inventory now and leave attributes for finish.
            if o.incremental {
                return self.restore(o, e);
            }
            if self.tar && !o.extraction.delay && self.active.last() != Some(&e.name) {
                self.active.push(e.name.clone());
            }
            return Ok(());
        }
        if e.kind() == SYM {
            self.symlinks.insert(
                e.name.clone(),
                Rc::new(PendingLink {
                    target: e.link.clone(),
                    attr,
                    installed: OnceCell::new(),
                }),
            );
            return Ok(());
        }
        if e.hard {
            let (source, old) = self.parent(&e.link, false)?;
            if !self.tar {
                unlink(&parent, &leaf, false)?;
            }
            hard_link(&source, &old, &parent, &leaf)?;
        } else if e.kind() == FILE {
            if !self.tar {
                unlink(&parent, &leaf, false)?;
            }
            let clear_old = existing.is_some() && e.has_xattrs;
            let mut file = match existing {
                Some(file) => file,
                None => create_new(&parent, &leaf)?,
            };
            if let Some(map) = &e.spans {
                use io::{Seek, SeekFrom};
                for &(offset, len) in map {
                    file.seek(SeekFrom::Start(offset))?;
                    exact(r, &mut file, len)?
                }
                file.set_len(e.size)?
            } else {
                exact(r, &mut file, e.stored)?
            }
            if clear_old {
                o.xattrs.clear_old(&file, e);
            }
            tar::xattrs::restore(o, &file, e);
            attr.apply_member(&file, self.tar.then_some(&e.name))?;
        } else {
            if !matches!(e.kind(), CHAR | BLOCK | FIFO | SOCKET) {
                return Err(bad("unknown special file"));
            }
            if !self.tar {
                unlink(&parent, &leaf, false)?;
            }
            // Only the extraction thread creates files. Apply the masked mode
            // at creation to avoid a symlink-following chmod.
            let previous = bu_sys::replace_umask(0);
            // SAFETY: mknodat creates the node without opening it. Only this component
            // is passed to the kernel, relative to the verified parent.
            #[cfg(not(target_os = "macos"))]
            let created = check(unsafe {
                mknodat(
                    parent.as_raw_fd(),
                    leaf.as_ptr(),
                    (e.kind() | mode) as _,
                    e.rdev,
                )
            });
            #[cfg(target_os = "macos")]
            let created = if e.kind() == FIFO {
                check(unsafe { mkfifoat(parent.as_raw_fd(), leaf.as_ptr(), mode as u16) })
            } else {
                Err(bad("host does not support mknodat"))
            };
            bu_sys::replace_umask(previous);
            created?;
            return attr.apply_at(&parent, &leaf);
        }
        self.files.insert(e.name.clone());
        Ok(())
    }
    pub fn finish(mut self) -> Result<()> {
        let mut failure = None;
        for (name, link) in std::mem::take(&mut self.symlinks) {
            let result = (|| {
                let (parent, leaf) = self.parent(&name, false)?;
                let target = CString::new(link.target.as_slice())?;
                if !self.tar {
                    unlink(&parent, &leaf, false)?;
                }
                if let Some(first) = link.installed.get() {
                    let (dir, old) = self.parent(first, false)?;
                    return hard_link(&dir, &old, &parent, &leaf);
                }
                // SAFETY: both strings outlive the call. symlinkat stores target verbatim.
                #[cfg(target_os = "breenix")]
                syscall_result(unsafe {
                    raw::syscall3(
                        nr::SYMLINKAT,
                        target.as_ptr() as u64,
                        parent.as_raw_fd() as u64,
                        leaf.as_ptr() as u64,
                    )
                })?;
                #[cfg(not(target_os = "breenix"))]
                {
                    // Both hosts mask symlink permissions. Restore the mask
                    // before propagating any failure from symlinkat.
                    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
                    let mask = bu_sys::replace_umask(0);
                    let result = check(unsafe {
                        symlinkat(target.as_ptr(), parent.as_raw_fd(), leaf.as_ptr())
                    });
                    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
                    bu_sys::replace_umask(mask);
                    result?;
                }
                link.installed.get_or_init(|| name.clone());
                link.attr.apply_at(&parent, &leaf)
            })();
            if let Err(err) = result {
                failure.get_or_insert(err);
            }
        }
        // Reverse byte order places descendants before parents.
        for (name, attr) in self.dirs.iter().rev() {
            if let Err(err) = self.restore_directory(name, attr) {
                failure.get_or_insert(err);
            }
        }
        failure.map_or(Ok(()), Err)
    }
}
