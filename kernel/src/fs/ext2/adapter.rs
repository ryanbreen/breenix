//! Ext2 operations at the filesystem boundary. Credential policy stays in VFS.
use crate::fs::{
    attrs::{inode_flags, posix_acl::Acl, InodeAttrs, Kgid, Kuid, MountFlags},
    errno::Errno,
    ext2::{
        self,
        errno::errno,
        inode::Behind,
        live_inode::{FileHandle, MountPin},
        read_mount, sync_mount_guard, write_mount, Ext2Fs, Ext2Inode, RenameError,
    },
    permissions::Credentials,
    vfs::{
        swap_files, xattr,
        DirEnt, FileExtent, FileSystem, NewNode, NodeAttrs, NodeKind, NodeTimes, Remove, RenameMode, SetAttr,
        StatFs, Timestamp, VNode, MappingIo, WriteBytes, WriteError, WriteReq, WriteResult, Xattr, XattrSet,
    },
};
use crate::memory::file_map::RemovedFrom;
use crate::syscall::errno::*;
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::sync::atomic::Ordering;

pub struct Ext2Adapter {
    mount: MountPin,
    /// In the mount table.
    #[cfg(not(test))]
    mounted: Option<Mounted>,
}

/// What the mount table asks of a filesystem, with its lock held, and what a list of mounts
/// shows of it (`FileSystem::failure`): the guard can wait for the disk, and these are words.
#[cfg(not(test))]
struct Mounted {
    extent: crate::block::claims::Extent,
    /// Of one that mount(2) made.
    options: Option<Arc<ext2::volume::Options>>,
    stopped: Arc<crate::block::write_behind::Stopped>,
}
impl Ext2Adapter {
    pub fn new(mount: MountPin) -> Self {
        Self {
            mount,
            #[cfg(not(test))]
            mounted: None,
        }
    }

    /// The backend of `fs` in the mount table.
    #[cfg(not(test))]
    pub fn of(fs: &Ext2Fs) -> Self {
        let extent = crate::block::BlockDevice::extent(&*fs.device);
        let options = fs.volume.as_ref().map(|volume| volume.options.clone());
        Self { mount: fs.mount_pin, mounted: Some(Mounted { extent, options, stopped: fs.stopped.clone() }) }
    }

    pub fn attribute(&self, ino: u64, op: Xattr<'_>, cred: Option<&Credentials>) -> Result<usize, Errno> {
        match op {
            Xattr::Set { name, value, mode } => self.change_attribute(ino, op, name, Some(value), mode, cred),
            Xattr::Remove { name } => self.change_attribute(ino, op, name, None, XattrSet::Replace, cred),
            _ => self.read_attribute(ino, op, cred),
        }
    }

    /// Set the attribute `name` of inode `ino` to `value`, or remove it: what `op` asks for.
    fn change_attribute(
        &self, ino: u64, op: Xattr<'_>, name: &[u8], value: Option<&[u8]>, set: XattrSet, cred: Option<&Credentials>,
    ) -> Result<usize, Errno> {
        use crate::fs::{attrs::posix_acl, vfs::acl};
        let list = xattr::is_acl(name);
        let parsed = value.filter(|_| list).map(Acl::parse).transpose().map_err(Errno)?;
        let ino = ext2::ino32(ino)?;
        let mut guard = write_mount(self.mount).map_err(errno)?.wait_for_inode(ino).map_err(errno)?;
        let fs = guard.as_mut().ok_or(Errno(EIO))?;
        fs.ensure_writable().map_err(errno)?;
        let attrs = fs.attrs_of(ino, &fs.read_inode(ino).map_err(errno)?);
        let access = match cred {
            Some(cred) if acl::needed(attrs, cred) => fs.acl(ino, false)?.map(|(_, list)| list),
            _ => None,
        };
        xattr::check(&op, attrs, access.as_ref(), cred)?;
        if !fs.has_attributes() {
            return Err(Errno(EOPNOTSUPP));
        }
        // Pending times are in the inode before a change that sets its ctime.
        if list {
            let default = name == posix_acl::DEFAULT_NAME;
            let change = acl::change(default, parsed.as_ref(), set, attrs, cred, || {
                Ok(fs.acl(ino, false)?.ok_or(Errno(EIO))?.1.group_obj())
            })?;
            let mode = Some(change.mode);
            fs.flush_inode_times(ino).map_err(errno)?;
            match change.stored {
                // Only the mode says what a list of three entries does.
                acl::Stored::Keep if value.is_none() => Ok(()),
                acl::Stored::Keep | acl::Stored::Delete => fs.edit_list(ino, default, None, mode),
                acl::Stored::Store(list) => fs.edit_list(ino, default, Some(list), mode),
            }
            .map_err(errno)?;
            return Ok(0);
        }
        let present = fs.attribute(ino, name).map_err(errno)?.is_some();
        match set {
            XattrSet::Create if present => return Err(Errno(EEXIST)),
            XattrSet::Replace if !present => return Err(Errno(xattr::ENODATA)),
            _ => {}
        }
        fs.flush_inode_times(ino).map_err(errno)?;
        fs.edit_attribute(ino, name, value, None).map_err(errno)?;
        Ok(0)
    }

    fn read_attribute(&self, ino: u64, op: Xattr<'_>, cred: Option<&Credentials>) -> Result<usize, Errno> {
        let attrs = self.getattr(ino)?.attrs;
        let list = cred.and_then(|cred| crate::fs::vfs::acl::access(self, ino, attrs, cred));
        xattr::check(&op, attrs, list.as_ref(), cred)?;
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        let ino = ext2::ino32(ino)?;
        let bytes = match &op {
            Xattr::Get { name, .. } if xattr::is_acl(name) => {
                let default = *name == crate::fs::attrs::posix_acl::DEFAULT_NAME;
                fs.acl(ino, default)?.ok_or(Errno(xattr::ENODATA))?.1.encode().map_err(Errno)?
            }
            Xattr::Get { name, .. } => fs.attribute(ino, name).map_err(errno)?.ok_or(Errno(xattr::ENODATA))?,
            _ => fs.attributes(ino, &|name| xattr::visible(name, cred)).map_err(errno)?,
        };
        drop(guard);
        xattr::copy(op, &bytes)
    }

    /// One read of the file from `off` into `parts` in turn, under one guard.
    fn read_parts(
        &self,
        node: &VNode,
        off: u64,
        parts: &mut dyn Iterator<Item = &mut [u8]>,
        atime: bool,
    ) -> Result<usize, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        let handle = self.pin_node(fs, node)?;
        let ino = handle.verify(fs).map_err(errno)?;
        let inode = regular_inode(fs, ino)?;
        let mut done = 0;
        for buf in parts {
            let bytes = match fs.read_file_range_coherent(ino, &inode, off.saturating_add(done as u64), buf.len()) {
                Ok(bytes) => bytes,
                Err(_) if done != 0 => break,
                Err(error) => return Err(errno(error)),
            };
            buf[..bytes.len()].copy_from_slice(&bytes);
            done += bytes.len();
            if bytes.len() < buf.len() {
                break;
            }
        }
        refresh(node, &inode)?;
        let update_atime = atime && done != 0 && !fs.is_read_only() && !fs.keeps_atime() && inode.needs_atime_update();
        drop(guard);
        if update_atime {
            // Reload under the raw write guard:
            // a timestamp update need not finish another inode's suffix work.
            // A completed read keeps its result if metadata I/O fails.
            let _ = (|| -> Result<(), Errno> {
                #[cfg(not(test))]
                let mut guard = ext2::fs_write_raw(ext2::slot_for(self.mount).map_err(errno)?)
                    .map_err(errno)?;
                #[cfg(test)]
                let mut guard = write_mount(self.mount).map_err(errno)?;
                let fs = guard.as_mut().ok_or(Errno(EIO))?;
                let ino = handle.verify(fs).map_err(errno)?;
                fs.update_atime(ino).map_err(errno)?;
                refresh(node, &fs.read_inode(ino).map_err(errno)?)
            })();
        }
        Ok(done)
    }

    /// Register the selected root and its generation binds without taking a
    /// backend lock under the mount table. The mounting caller already owns fs.
    pub fn register_root<B>(
        &self,
        fs: &Ext2Fs,
        flags: MountFlags,
        table: &mut crate::fs::vfs::mount_table::MountTable<B>,
        backend: impl Fn() -> B,
    ) -> Result<(), Errno> {
        let native = self.mount.mount_id;
        // An entry already holding this id refuses the root's insert; it and
        // its binds belong to someone else.
        let foreign = table.get(native).is_some();
        let registered = Self::insert_root(fs, native, flags, table, backend);
        if registered.is_err() && !foreign {
            // The caller still holds the table lock, so no one saw them.
            self.remove_root(table);
        }
        registered
    }
    /// Remove this mount's root and its generation binds, binds before the
    /// root that covers them, so the table does not keep a partial root (E1-15
    /// review M2).
    pub fn remove_root<B>(&self, table: &mut crate::fs::vfs::mount_table::MountTable<B>) {
        let native = self.mount.mount_id;
        loop {
            let bind = table.iter()
                .find(|entry| entry.id != native && entry.bind.is_some_and(|(id, _)| id == native))
                .map(|entry| entry.id);
            let Some(bind) = bind else { break };
            let _ = table.remove(bind, true);
        }
        if table.get(native).is_some() {
            let _ = table.remove(native, true);
        }
    }
    /// The flags of a mount of `fs` that is asked for with `flags`: a filesystem
    /// that its device or its features keep from writing is read-only.
    pub fn mount_flags(fs: &Ext2Fs, flags: MountFlags) -> MountFlags {
        MountFlags { read_only: flags.read_only || fs.is_read_only(), ..flags }
    }
    fn insert_root<B>(
        fs: &Ext2Fs,
        native: usize,
        flags: MountFlags,
        table: &mut crate::fs::vfs::mount_table::MountTable<B>,
        backend: impl Fn() -> B,
    ) -> Result<(), Errno> {
        use crate::fs::vfs::mount_table::Entry;
        let ns = fs.namespace();
        let flags = Self::mount_flags(fs, flags);
        table.insert(Entry::new(
            native,
            owned(b"/")?,
            "ext2",
            flags,
            backend(),
            ns.root.into(),
            None,
            None,
        )?)?;
        for (name, target) in generation_binds(ns) {
            let id = table.allocate_id()?;
            let mut path = Vec::new();
            path.try_reserve_exact(name.len() + 1)
                .map_err(|_| Errno(ENOMEM))?;
            path.push(b'/');
            path.extend_from_slice(name);
            let mut entry = Entry::new(
                id,
                path,
                "ext2",
                flags,
                backend(),
                target.into(),
                Some((native, target.into())),
                Some((native, ns.root.into())),
            )?;
            entry.bind = Some((native, target.into()));
            table.insert(entry)?;
        }
        Ok(())
    }

    /// Namespace translation under this adapter's storage guard.
    fn lookup_in(&self, fs: &Ext2Fs, dir: u64, name: &[u8]) -> Result<Option<u32>, Errno> {
        component(name)?;
        let (dir, inode) = directory(fs, dir)?;
        let ns = fs.namespace();
        if ns.hidden(dir, name) {
            return Err(Errno(ENOENT));
        }
        match ns.shared(dir, name) {
            Some(ino) => Ok(Some(ino)),
            None => fs.lookup_in_dir_bytes(&inode, name).map_err(errno),
        }
    }

    /// Construct an open from the inode already loaded or being created under
    /// this guard. No second inode lookup may fail after a name is published.
    fn open_loaded(&self, fs: &Ext2Fs, ino: u32, attrs: NodeAttrs) -> Result<Arc<VNode>, Errno> {
        let handle = fs.pin_loaded_inode(ino, attrs.size).map_err(errno)?;
        #[cfg(not(test))]
        let node = handle.object.vnode.reopen(
            attrs.times,
            Arc::try_new(handle.clone()).map_err(|_| Errno(ENOMEM))?,
        );
        #[cfg(test)]
        let node = VNode::new(
            self.mount.mount_id,
            ino.into(),
            handle.object.key.incarnation,
            attrs.size,
            attrs.times,
            Arc::new(Self::new(self.mount)),
            0,
            Arc::new(handle),
        )?;
        Arc::try_new(node).map_err(|_| Errno(ENOMEM))
    }

    fn pin_node(&self, fs: &Ext2Fs, node: &VNode) -> Result<FileHandle, Errno> {
        if node.mount != self.mount.mount_id {
            return Err(Errno(EXDEV));
        }
        let handle = fs.pin_inode(ext2::ino32(node.ino)?).map_err(errno)?;
        if handle.object.key.incarnation != node.incarnation {
            return Err(Errno(EIO));
        }
        handle.verify(fs).map_err(errno)?;
        Ok(handle)
    }
}

/// Bind targets exposed directly below the selected root. Raw partitions
/// retain their own directory tree and need no generation binds.
fn generation_binds(ns: ext2::generation::Namespace) -> impl Iterator<Item = (&'static [u8], u32)> {
    ext2::generation::SHARED_DIRS
        .into_iter()
        .enumerate()
        .map(move |(i, name)| {
            (
                name.as_bytes(),
                if ns.mutable[i] != 0 {
                    ns.mutable[i]
                } else if i == 0 {
                    ns.etc
                } else {
                    0
                },
            )
        })
        .chain([
            (b"root".as_slice(), ns.data),
            (ext2::generation::SHARED.as_bytes(), ns.shared),
        ])
        .filter(move |(_, ino)| ns.root != 2 && *ino != 0)
}

/// An owned copy of `bytes`, or ENOMEM (E1-15).
pub(super) fn owned(bytes: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len()).map_err(|_| Errno(ENOMEM))?;
    copy.extend_from_slice(bytes);
    Ok(copy)
}
fn component(name: &[u8]) -> Result<(), Errno> {
    if name.len() > 255 {
        return Err(Errno(ENAMETOOLONG));
    }
    if name.is_empty() || name.contains(&b'/') || name.contains(&0) || name == b"." || name == b".."
    {
        return Err(Errno(EINVAL));
    }
    Ok(())
}

fn directory(fs: &Ext2Fs, ino: u64) -> Result<(u32, Ext2Inode), Errno> {
    let ino = ext2::ino32(ino)?;
    let inode = fs.read_inode(ino).map_err(errno)?;
    if !inode.is_dir() {
        return Err(Errno(ENOTDIR));
    }
    if inode.i_links_count == 0 {
        return Err(Errno(ENOENT));
    }
    Ok((ino, inode))
}

fn kind(inode: &Ext2Inode) -> Result<NodeKind, Errno> {
    Ok(match inode.file_type() {
        ext2::FileType::Regular => NodeKind::Regular,
        ext2::FileType::Directory => NodeKind::Directory,
        ext2::FileType::SymLink => NodeKind::Symlink,
        ext2::FileType::CharDevice => NodeKind::CharDevice,
        ext2::FileType::BlockDevice => NodeKind::BlockDevice,
        ext2::FileType::Fifo => NodeKind::Fifo,
        ext2::FileType::Socket => NodeKind::Socket,
        ext2::FileType::Unknown => return Err(Errno(EIO)),
    })
}

pub(super) fn attributes(fs: &Ext2Fs, ino: u64, inode: &Ext2Inode) -> Result<NodeAttrs, Errno> {
    Ok(NodeAttrs { attrs: fs.attrs_of(ext2::ino32(ino)?, inode), ..without_lists(ino, inode)? })
}

/// The attributes of an inode that has no access control list, or for a use
/// that does not check rights.
fn without_lists(ino: u64, inode: &Ext2Inode) -> Result<NodeAttrs, Errno> {
    let time = |sec: u32| Timestamp {
        sec: sec.into(),
        nsec: 0,
    };
    Ok(NodeAttrs {
        ino,
        kind: kind(inode)?,
        attrs: inode.attrs(),
        nlink: inode.i_links_count.into(),
        size: inode.size(),
        blocks: inode.sectors(),
        rdev: ext2::create_node::node_device(inode),
        times: NodeTimes {
            atime: time(inode.i_atime),
            mtime: time(inode.i_mtime),
            ctime: time(inode.i_ctime),
            btime: None,
        },
        // Other i_flags bits (mke2fs's indexed directories) stay on disk unreported.
        flags: inode.i_flags & inode_flags::SUPPORTED,
    })
}

fn read_attributes(fs: &Ext2Fs, ino: u32) -> Result<NodeAttrs, Errno> {
    let writable = !fs.is_read_only();
    let now = writable.then(|| fs.read_inode(ino)).transpose().map_err(errno)?;
    if let Some(inode) = now.filter(|_| fs.superblock.inode_size() == 128) {
        return attributes(fs, ino.into(), &inode);
    }
    let (disk, [atime, mtime, ctime]) = Ext2Inode::read_with_time_extra(
        fs.device.as_ref(),
        ino,
        &fs.superblock,
        &fs.block_groups,
    )
    .map_err(|_| Errno(EIO))?;
    let inode = now.unwrap_or(disk);
    let mut attrs = attributes(fs, ino.into(), &inode)?;
    // The disk's finer half belongs to the seconds that the disk has. A time
    // that is still to be written has none.
    let decode = |time: &mut Timestamp, (seconds, disk): (u32, u32), extra: u32| {
        let nsec = extra >> 2;
        if nsec >= 1_000_000_000 {
            return Err(Errno(EIO));
        }
        if seconds == disk {
            *time = Timestamp { sec: i64::from(seconds as i32) + (i64::from(extra & 3) << 32), nsec };
        }
        Ok(())
    };
    decode(&mut attrs.times.atime, (inode.i_atime, disk.i_atime), atime)?;
    decode(&mut attrs.times.mtime, (inode.i_mtime, disk.i_mtime), mtime)?;
    decode(&mut attrs.times.ctime, (inode.i_ctime, disk.i_ctime), ctime)?;
    Ok(attrs)
}

fn regular_inode(fs: &Ext2Fs, ino: u32) -> Result<Ext2Inode, Errno> {
    let inode = fs.read_inode(ino).map_err(errno)?;
    if inode.is_dir() {
        return Err(Errno(EISDIR));
    }
    if !inode.is_file() {
        return Err(Errno(EINVAL));
    }
    Ok(inode)
}

fn refresh(node: &VNode, inode: &Ext2Inode) -> Result<(), Errno> {
    node.resized(inode.size());
    *node.times.lock() = without_lists(node.ino, inode)?.times;
    Ok(())
}

fn seconds(time: Timestamp) -> Result<u32, Errno> {
    if time.nsec >= 1_000_000_000 {
        return Err(Errno(EINVAL));
    }
    u32::try_from(time.sec).map_err(|_| Errno(EOVERFLOW))
}

fn rename_errno(error: RenameError) -> Errno {
    Errno(match error {
        RenameError::NotFound => ENOENT,
        RenameError::NotDirectory => ENOTDIR,
        RenameError::IsDirectory => EISDIR,
        RenameError::NotEmpty => ENOTEMPTY,
        RenameError::Invalid => EINVAL,
        RenameError::Busy => EBUSY,
        RenameError::NoSpace => ENOSPC,
        RenameError::TooManyLinks => EMLINK,
        RenameError::Io => EIO,
        RenameError::NoMemory => ENOMEM,
    })
}

impl FileSystem for Ext2Adapter {
    fn keeps_size(&self) -> bool { true }
    fn kind(&self) -> Result<&'static str, Errno> {
        Ok("ext2")
    }

    fn disk(&self) -> Option<usize> {
        self.extent().map(|extent| extent.disk)
    }

    fn extent(&self) -> Option<crate::block::claims::Extent> {
        #[cfg(not(test))]
        if let Some(mounted) = &self.mounted {
            return Some(mounted.extent);
        }
        let guard = read_mount(self.mount).ok()?;
        guard.as_ref().map(|fs| crate::block::BlockDevice::extent(&*fs.device))
    }

    #[cfg(not(test))]
    fn stacked(&self) -> bool {
        ext2::volume::stacked(self.mount)
    }

    #[cfg(not(test))]
    fn unmountable(&self) -> bool {
        self.mounted.as_ref().is_some_and(|mounted| mounted.options.is_some())
    }

    #[cfg(not(test))]
    fn failure(&self) -> Option<(&'static str, i32)> {
        let stopped = match &self.mounted {
            Some(mounted) => mounted.stopped.is_set(),
            None => read_mount(self.mount).ok()?.as_ref()?.check_written().is_err(),
        };
        stopped.then_some(("ext2", EIO))
    }

    #[cfg(not(test))]
    fn shows_read_only(&self) -> Result<bool, Errno> {
        match &self.mounted {
            Some(mounted) => Ok(mounted.stopped.is_read_only() || mounted.stopped.is_set()),
            None => self.read_only(),
        }
    }

    fn map_extents(&self, node: &VNode, start: u64, limit: usize) -> Result<(u32, Vec<FileExtent>), Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        let ino = self.pin_node(fs, node)?.verify(fs).map_err(errno)?;
        Ok((fs.superblock.block_size() as u32, fs.places(ino, start, limit).map_err(errno)?))
    }

    fn maps_attributes(&self) -> bool {
        true
    }

    fn attribute_extent(&self, node: &VNode) -> Result<Option<FileExtent>, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        fs.attribute_place(self.pin_node(fs, node)?.verify(fs).map_err(errno)?).map_err(errno)
    }

    fn version(&self, node: &VNode) -> Result<u32, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        let ino = self.pin_node(fs, node)?.verify(fs).map_err(errno)?;
        Ok(fs.read_inode(ino).map_err(errno)?.i_generation)
    }

    fn is_whole(&self, node: &VNode) -> Result<bool, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        let inode = regular_inode(fs, self.pin_node(fs, node)?.verify(fs).map_err(errno)?)?;
        let mut blocks = 0;
        ext2::file::for_each_data_run(fs.device.as_ref(), &inode, &fs.superblock, 0, 0, |_, count| blocks += u64::from(count))
            .map_err(|error| errno(ext2::block_group::device_error("Failed to read mapped block pointer")(error)))?;
        Ok(blocks == inode.size().div_ceil(fs.superblock.block_size() as u64))
    }

    #[cfg(not(test))]
    fn has_stopped(&self) -> bool {
        ext2::slot_for(self.mount).is_ok_and(|slot| slot.no_stores.load(Ordering::Acquire))
    }

    #[cfg(not(test))]
    fn unmounted(&self) {
        ext2::volume::retire(self.mount);
    }

    #[cfg(not(test))]
    fn remount(&self, read_only: bool, data: &[u8]) -> Result<(), Errno> {
        ext2::volume::remount(self.mount, read_only, data)
    }

    #[cfg(not(test))]
    fn sync_flags(&self) -> u32 {
        match &self.mounted {
            Some(mounted) => mounted.options.as_ref().map_or(0, |options| options.sync.load(Ordering::Relaxed)),
            None => read_mount(self.mount).map_or(0, |guard| guard.as_ref().map_or(0, Ext2Fs::sync_flags)),
        }
    }

    #[cfg(not(test))]
    fn super_options(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        let options = self.mounted.as_ref().and_then(|mounted| mounted.options.as_ref());
        let noatime = options.is_some_and(|options| options.noatime.load(Ordering::Relaxed));
        out.write_str(if noatime { ",noatime" } else { "" })
    }

    fn root(&self) -> Result<u64, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        Ok(guard.as_ref().ok_or(Errno(EIO))?.namespace().root.into())
    }

    fn statfs(&self) -> Result<StatFs, Errno> {
        #[cfg(not(test))]
        ext2::settle(self.mount);
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        let stats = fs.statfs();
        Ok(StatFs {
            magic: 0xef53,
            block_size: stats.block_size,
            blocks: stats.blocks,
            free_blocks: stats.free_blocks,
            // The allocator does not enforce the image's reserved-block count.
            available_blocks: stats.free_blocks,
            inodes: stats.inodes,
            free_inodes: stats.free_inodes,
            max_name_len: 255,
            flags: MountFlags {
                read_only: fs.is_read_only() || fs.check_written().is_err(),
                ..MountFlags::default()
            },
        })
    }

    fn sync(&self) -> Result<(), Errno> {
        #[cfg(not(test))]
        {
            // Stage the dirty-handle snapshot before the device barrier,
            // retaining service exclusion and inode-ordered leases.
            let handles = {
                let guard = read_mount(self.mount).map_err(errno)?;
                let fs = guard.as_ref().ok_or(Errno(EIO))?;
                fs.check_written().map_err(errno)?;
                if fs.is_read_only() { return Ok(()); }
                fs.dirty_handles().map_err(errno)
            };
            let _sync = handles.as_ref().ok()
                .map(|handles| crate::memory::file_map::SyncMaps::new(handles));
            // What can be staged is, and the barrier runs in any case. The
            // caller gets the first failure.
            let mut staged = Ok(());
            if let Ok(handles) = &handles {
                match crate::memory::file_map::writeback_buffer() {
                    Ok(mut bytes) => for handle in handles {
                        staged = staged.and(crate::memory::file_map::stage_range_with_buffer(handle, 0, u64::MAX, &mut bytes));
                    },
                    Err(error) => staged = Err(errno(error)),
                }
            }
            let flushed = ext2::mapped_io::sync_mount(self.mount, handles.as_deref().unwrap_or(&[]));
            let listed = handles.as_ref().map(|_| ()).map_err(|error| *error);
            return listed.and(staged).and(flushed.map_err(errno));
        }
        #[cfg(test)]
        {
            let guard = sync_mount_guard(self.mount).map_err(errno)?;
            let fs = guard.as_ref().ok_or(Errno(EIO))?;
            fs.check_written().and_then(|()| fs.sync()).map_err(errno)
        }
    }

    fn check_live(&self) -> Result<(), Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        let (superblock, groups) = fs.persisted_metadata().map_err(errno)?;
        if groups.is_empty() || superblock.block_size() == 0
            || !fs.read_inode(fs.namespace().root).map_err(errno)?.is_dir() {
            return Err(Errno(EIO));
        }
        Ok(())
    }

    #[cfg(feature = "watchdog_fault_inject")]
    fn hold_writer(&self, held: &dyn Fn()) -> Result<(), Errno> {
        let guard = write_mount(self.mount).map_err(errno)?;
        guard.as_ref().ok_or(Errno(EIO))?;
        held();
        Ok(())
    }

    fn init_service(&self) -> Result<(), Errno> {
        #[cfg(not(test))]
        ext2::writeback::init().map_err(errno)?;
        Ok(())
    }

    fn shutdown(&self, name: &str, deadline: u64) -> Result<(), Errno> {
        #[cfg(not(test))]
        { ext2::shutdown_mount(self.mount, name, deadline).map_err(errno) }
        #[cfg(test)]
        { let _ = (name, deadline); Err(Errno(EOPNOTSUPP)) }
    }

    fn report(&self, report: crate::fs::vfs::Report, name: &str, text: &mut alloc::string::String) -> Result<(), Errno> {
        #[cfg(not(test))]
        { ext2::report_mount(self.mount, report, name, text).map_err(errno) }
        #[cfg(test)]
        { let _ = (report, name, text); Err(Errno(EOPNOTSUPP)) }
    }

    fn read_only(&self) -> Result<bool, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        Ok(fs.is_read_only() || fs.check_written().is_err())
    }

    fn max_file_size(&self) -> Result<u64, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        Ok(guard.as_ref().ok_or(Errno(EIO))?.max_file_size())
    }

    fn getattr(&self, ino: u64) -> Result<NodeAttrs, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        read_attributes(fs, ext2::ino32(ino)?)
    }

    fn setattr(&self, ino: u64, attrs: SetAttr) -> Result<(), Errno> {
        let ino = ext2::ino32(ino)?;
        // Validate before changing pending times or on-disk metadata.
        let atime = attrs.atime.map(seconds).transpose()?;
        let mtime = attrs.mtime.map(seconds).transpose()?;
        let mut guard = write_mount(self.mount)
            .map_err(errno)?
            .wait_for_inode(ino)
            .map_err(errno)?;
        let fs = guard.as_mut().ok_or(Errno(EIO))?;
        fs.ensure_writable().map_err(errno)?;
        let mut inode = fs.read_inode(ino).map_err(errno)?;
        let now = fs.attrs_of(ino, &inode);
        if attrs.expected.is_some_and(|expected| expected != now) {
            return Err(Errno(EAGAIN));
        }
        fs.flush_inode_times(ino).map_err(errno)?;
        // Flushing pending times can update the inode's stored timestamps.
        inode = fs.read_inode(ino).map_err(errno)?;
        // The permission bits are entries of the access list too, which can be
        // in a block of its own.
        let listed = attrs.mode.filter(|_| now.has_access_acl());
        let mut held = Vec::new();
        if let Some(mode) = listed {
            held.try_reserve_exact(fs.superblock.inode_size()).map_err(|_| Errno(ENOMEM))?;
            fs.change_access(ino, mode.into(), now.mode).map_err(errno)?;
            inode = fs.read_inode(ino).map_err(errno)?;
        }
        let was = inode;
        if let Some(mode) = attrs.mode {
            inode.i_mode = (inode.i_mode & 0o170000) | (mode & 0o7777);
        }
        inode.set_owner(
            attrs.uid.map_or(inode.uid(), Kuid::number),
            attrs.gid.map_or(inode.gid(), Kgid::number),
        );
        if let Some(time) = atime {
            inode.i_atime = time;
        }
        if let Some(time) = mtime {
            inode.i_mtime = time;
        }
        inode.update_timestamps(false, false, true);
        // Also a time that is set to the second that it had loses its fraction.
        let times = Behind::Times { mtime: mtime.is_some(), atime: atime.is_some() };
        let written = fs.write_inode_as(ino, &inode, times, listed.is_some().then_some(&mut held));
        if written.is_err() && listed.is_some() {
            fs.take_back_mode(ino, &was, &held);
        }
        written.map_err(errno)
    }

    fn posix_acl(&self, ino: u64, default: bool) -> Result<Option<(InodeAttrs, Acl)>, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        guard.as_ref().ok_or(Errno(EIO))?.acl(ext2::ino32(ino)?, default)
    }

    fn inherit_acls(&self, dir: u64, ino: u64, bits: u32) -> Result<(), Errno> {
        let ino = ext2::ino32(ino)?;
        let mut guard = write_mount(self.mount).map_err(errno)?.wait_for_inode(ino).map_err(errno)?;
        let fs = guard.as_mut().ok_or(Errno(EIO))?;
        fs.ensure_writable().map_err(errno)?;
        let Some((_, list)) = fs.acl(ext2::ino32(dir)?, true)? else { return Ok(()) };
        fs.inherit(ino, &list, bits)
    }

    fn inode_flags(&self) -> u32 {
        inode_flags::SUPPORTED
    }

    /// ext2 keeps these flags in i_flags at their own values; the other
    /// i_flags bits stay as they are.
    fn set_inode_flags(&self, ino: u64, expected: u32, flags: u32) -> Result<(), Errno> {
        if flags & !inode_flags::SUPPORTED != 0 {
            return Err(Errno(EINVAL));
        }
        let ino = ext2::ino32(ino)?;
        let mut guard = write_mount(self.mount)
            .map_err(errno)?
            .wait_for_inode(ino)
            .map_err(errno)?;
        let fs = guard.as_mut().ok_or(Errno(EIO))?;
        fs.ensure_writable().map_err(errno)?;
        fs.flush_inode_times(ino).map_err(errno)?;
        let mut inode = fs.read_inode(ino).map_err(errno)?;
        if inode.i_flags & inode_flags::SUPPORTED != expected {
            return Err(Errno(EAGAIN));
        }
        inode.i_flags = inode.i_flags & !inode_flags::SUPPORTED | flags;
        inode.update_timestamps(false, false, true);
        fs.write_inode(ino, &inode).map_err(errno)
    }

    fn open(&self, ino: u64) -> Result<Arc<VNode>, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        let ino = ext2::ino32(ino)?;
        self.open_loaded(fs, ino, read_attributes(fs, ino)?)
    }

    fn lookup(&self, dir: u64, name: &[u8]) -> Result<u64, Errno> {
        component(name)?;
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        self.lookup_in(fs, dir, name)?
            .map(u64::from)
            .ok_or(Errno(ENOENT))
    }

    fn lookup_open(&self, dir: &VNode, name: &[u8]) -> Result<Arc<VNode>, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        self.pin_node(fs, dir)?;
        let ino = self.lookup_in(fs, dir.ino, name)?.ok_or(Errno(ENOENT))?;
        self.open_loaded(fs, ino, read_attributes(fs, ino)?)
    }

    fn touch(&self, node: &VNode, read: bool) {
        #[cfg(not(test))]
        if let Some(handle) = node.pin::<FileHandle>() { handle.object.touch(read); }
        #[cfg(test)]
        let _ = (node, read);
    }

    fn parent(&self, dir: u64) -> Result<u64, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        let (dir, inode) = directory(fs, dir)?;
        let record = fs.lookup_in_dir_bytes(&inode, b"..").map_err(errno)?
            .ok_or(Errno(EIO))?;
        fs.namespace().entry(dir, b"..", record)
            .map(u64::from).ok_or(Errno(EIO))
    }

    fn readdir(
        &self,
        dir: u64,
        cookie: u64,
        sink: &mut dyn FnMut(DirEnt, u64) -> Result<bool, Errno>,
    ) -> Result<u64, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        let (dir, inode) = directory(fs, dir)?;
        let ns = fs.namespace();
        let data = fs.read_directory(&inode).map_err(errno)?;
        let mut next = cookie;
        for record in ext2::raw_entries(&data) {
            let record = record.map_err(errno)?;
            if (record.offset as u64) < cookie {
                continue;
            }
            if record.name == b"." || record.name == b".." {
                next = record.next as u64;
                continue;
            }
            let Some(ino) = ns.entry(dir, record.name, record.inode) else {
                next = record.next as u64;
                continue;
            };
            let name = owned(record.name)?;
            let child = fs.read_inode(ino).map_err(errno)?;
            if !sink(DirEnt {
                ino: ino.into(),
                kind: kind(&child)?,
                name,
            }, record.next as u64)? {
                return Ok(next);
            }
            next = record.next as u64;
        }
        // A shared store has no placeholder in older generation directories.
        // Synthetic cookies occupy a separate range so physical growth cannot
        // repeat a previously accepted bind entry.
        if dir == ns.root {
            for (index, (name, ino)) in generation_binds(ns).enumerate() {
                let position = (1u64 << 62) + index as u64;
                if position < cookie {
                    continue;
                }
                if fs
                    .lookup_in_dir_bytes(&inode, name)
                    .map_err(errno)?
                    .is_some()
                {
                    continue;
                }
                let child = fs.read_inode(ino).map_err(errno)?;
                if !sink(DirEnt {
                    ino: ino.into(),
                    kind: kind(&child)?,
                    name: owned(name)?,
                }, position + 1)? {
                    return Ok(next);
                }
                next = position + 1;
            }
        }
        Ok(next)
    }

    fn create(&self, dir: u64, name: &[u8], node: NewNode<'_>) -> Result<u64, Errno> {
        component(name)?;
        let mut guard = write_mount(self.mount).map_err(errno)?;
        let fs = guard.as_mut().ok_or(Errno(EIO))?;
        fs.ensure_writable().map_err(errno)?;
        let (dir, _) = directory(fs, dir)?;
        let (attrs, kind, dev) = match node {
            NewNode::Directory { attrs } => {
                return fs
                    .create_directory_in(
                        dir,
                        name,
                        (attrs.mode & 0o7777) as u16,
                        attrs.uid.number(),
                        attrs.gid.number(),
                    )
                    .map(u64::from)
                    .map_err(errno)
            }
            NewNode::Symlink { attrs, target } => {
                if target.contains(&0) {
                    return Err(Errno(EINVAL));
                }
                return fs
                    .create_symlink_node_in(
                        target,
                        dir,
                        name,
                        (attrs.mode & 0o7777) as u16,
                        attrs.uid.number(),
                        attrs.gid.number(),
                    )
                    .map(u64::from)
                    .map_err(errno);
            }
            NewNode::Regular { attrs } => (attrs, ext2::EXT2_S_IFREG, 0),
            NewNode::CharDevice { attrs, rdev } => (attrs, ext2::EXT2_S_IFCHR, rdev),
            NewNode::BlockDevice { attrs, rdev } => (attrs, ext2::EXT2_S_IFBLK, rdev),
            NewNode::Fifo { attrs } => (attrs, ext2::EXT2_S_IFIFO, 0),
            NewNode::Socket { attrs } => (attrs, ext2::EXT2_S_IFSOCK, 0),
        };
        let dev = u32::try_from(dev).map_err(|_| Errno(EOVERFLOW))?;
        fs.create_node(
            dir,
            name,
            kind | (attrs.mode & 0o7777) as u16,
            attrs.uid.number(),
            attrs.gid.number(),
            dev,
        )
        .map(u64::from)
        .map_err(errno)
    }

    fn create_open(
        &self,
        dir: u64,
        name: &[u8],
        kind: NodeKind,
        check: &dyn Fn(NodeAttrs) -> Result<crate::fs::attrs::InodeAttrs, Errno>,
        prepare: &mut dyn FnMut(Arc<VNode>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        component(name)?;
        let mut guard = write_mount(self.mount).map_err(errno)?;
        let fs = guard.as_mut().ok_or(Errno(EIO))?;
        fs.ensure_writable().map_err(errno)?;
        let (dir, parent) = directory(fs, dir)?;
        if self.lookup_in(fs, dir.into(), name)?.is_some() {
            return Err(Errno(EEXIST));
        }
        let attrs = check(attributes(fs, dir.into(), &parent)?)?;
        let file_type = match kind {
            NodeKind::Regular => ext2::EXT2_S_IFREG,
            NodeKind::Socket => ext2::EXT2_S_IFSOCK,
            _ => return Err(Errno(EOPNOTSUPP)),
        };
        let mode = file_type | (attrs.mode & 0o7777) as u16;
        let inode = ext2::create_node::node_inode(mode, attrs.uid.number(), attrs.gid.number(), 0);
        let mut preparation_error = None;
        fs.create_node_prepared(dir, name, mode, attrs.uid.number(), attrs.gid.number(), 0, |fs, ino| {
            without_lists(ino.into(), &inode)
                .and_then(|attrs| self.open_loaded(fs, ino, attrs))
                .and_then(prepare)
                .map_err(|error| {
                    preparation_error = Some(error);
                    // Transport the typed callback error through ext2's
                    // internal string API and restore it at this boundary.
                    "No memory for ext2 inode object"
                })
        }).map_err(|error| preparation_error.unwrap_or_else(|| errno(error)))
    }

    fn link(&self, ino: u64, dir: u64, name: &[u8], check: &crate::fs::vfs::LinkCheck<'_>) -> Result<(), Errno> {
        component(name)?;
        let mut guard = write_mount(self.mount).map_err(errno)?;
        let fs = guard.as_mut().ok_or(Errno(EIO))?;
        let (dir, parent) = directory(fs, dir)?;
        let source = fs.read_inode(ext2::ino32(ino)?).map_err(errno)?;
        check(attributes(fs, dir.into(), &parent)?, attributes(fs, ino, &source)?)?;
        fs.link_in_dir(ext2::ino32(ino)?, dir, name).map_err(errno)
    }

    fn remove(&self, dir: u64, name: &[u8], which: Remove) -> Result<(), Errno> {
        component(name)?;
        // Removal must remain possible without waiting for free allocations.
        let mut guard = sync_mount_guard(self.mount).map_err(errno)?;
        let parent = {
            let fs = guard.as_ref().ok_or(Errno(EIO))?;
            let (ino, _) = directory(fs, dir)?;
            fs.pin_inode(ino).map_err(errno)?
        };
        guard = guard.wait_for_entry_data(&parent, name).map_err(errno)?;
        let fs = guard.as_mut().ok_or(Errno(EIO))?;
        let dir = parent.verify(fs).map_err(errno)?;
        let (_, parent_inode) = directory(fs, dir.into())?;
        let victim = self.lookup_in(fs, dir.into(), name)?.ok_or(Errno(ENOENT))?;
        // The visible entry may be a generation bind rather than its raw
        // placeholder. Reject directory unlink before comparing retry inputs.
        if !which.directory && fs.read_inode(victim).map_err(errno)?.is_dir() {
            return Err(Errno(EISDIR));
        }
        if u64::from(victim) != which.expected
            || fs.attrs_of(dir, &parent_inode) != which.parent
            || fs.read_inode(victim).map_err(errno)?.uid() != which.owner.number()
        {
            return Err(Errno(EAGAIN));
        }
        swap_files::may_unlink(self.mount.mount_id, victim.into())?;
        // No guard release between the precondition and the namespace writes.
        if !which.directory {
            return fs.unlink_in_dir(dir, name).map_err(errno);
        }
        let held = fs.held_inode(victim);
        fs.remove_directory_in(dir, name).map_err(errno)?;
        // For whoever holds it: `..` still leads to the parent, which is held
        // too, since the inode table would give it another incarnation.
        if let Some(held) = held {
            let incarnation = parent.object.key.incarnation;
            let hold: Option<Arc<dyn core::any::Any + Send + Sync>> = match held.map.keeps_above(&parent.object.map) {
                true => Arc::try_new(parent).ok().map(|parent| parent as _),
                false => None,
            };
            let from = RemovedFrom::new(dir.into(), incarnation, name, hold);
            if let Some(from) = from {
                held.map.set_removed(from);
            }
        }
        Ok(())
    }

    fn rename(
        &self,
        from_dir: u64,
        from: &[u8],
        to_dir: u64,
        to: &[u8],
        mode: RenameMode,
        check: &crate::fs::vfs::RenameCheck<'_>,
    ) -> Result<(), Errno> {
        if mode == RenameMode::Exchange {
            return Err(Errno(EINVAL));
        }
        component(from)?;
        component(to)?;
        let mut guard = write_mount(self.mount).map_err(errno)?;
        let (old, new) = {
            let fs = guard.as_ref().ok_or(Errno(EIO))?;
            let (from_dir, _) = directory(fs, from_dir)?;
            let (to_dir, _) = directory(fs, to_dir)?;
            (
                fs.pin_inode(from_dir).map_err(errno)?,
                fs.pin_inode(to_dir).map_err(errno)?,
            )
        };
        guard = guard.wait_for_entry_data(&old, from).map_err(errno)?;
        guard = guard.wait_for_entry_data(&new, to).map_err(errno)?;
        let fs = guard.as_mut().ok_or(Errno(EIO))?;
        fs.ensure_writable().map_err(errno)?;
        let (from_dir, parent) = directory(fs, old.verify(fs).map_err(errno)?.into())?;
        let (to_dir, dest_parent) = directory(fs, new.verify(fs).map_err(errno)?.into())?;
        let source = fs.lookup_in_dir_bytes(&parent, from).map_err(errno)?.ok_or(Errno(ENOENT))?;
        let source_attrs = attributes(fs, source.into(), &fs.read_inode(source).map_err(errno)?)?;
        let victim = fs.lookup_in_dir_bytes(&dest_parent, to).map_err(errno)?
            .map(|ino| attributes(fs, ino.into(), &fs.read_inode(ino).map_err(errno)?)).transpose()?;
        check(attributes(fs, from_dir.into(), &parent)?, attributes(fs, to_dir.into(), &dest_parent)?, source_attrs, victim)?;
        if mode == RenameMode::NoReplace {
            let dest = fs
                .read_inode(new.verify(fs).map_err(errno)?)
                .map_err(errno)?;
            if fs.lookup_in_dir_bytes(&dest, to).map_err(errno)?.is_some() {
                return Err(Errno(EEXIST));
            }
        }
        // No guard release between the absence check and the namespace writes.
        fs.rename(&old, from, &new, to, false).map_err(rename_errno)
    }

    fn readlink(&self, ino: u64) -> Result<Vec<u8>, Errno> {
        let guard = read_mount(self.mount).map_err(errno)?;
        guard
            .as_ref()
            .ok_or(Errno(EIO))?
            .read_symlink_bytes(ext2::ino32(ino)?)
            .map_err(errno)
    }

    fn read(&self, node: &VNode, off: u64, buf: &mut [u8]) -> Result<usize, Errno> {
        self.read_atime(node, off, buf, true)
    }
    fn read_atime(&self, node: &VNode, off: u64, buf: &mut [u8], atime: bool) -> Result<usize, Errno> {
        self.read_parts(node, off, &mut core::iter::once(buf), atime)
    }
    fn read_pieces(&self, node: &VNode, off: u64, pieces: &mut [Vec<u8>], atime: bool) -> Result<usize, Errno> {
        self.read_parts(node, off, &mut pieces.iter_mut().map(Vec::as_mut_slice), atime)
    }

    fn advise_dontneed(&self, node: &VNode, offset: u64, len: u64) {
        let _ = (|| -> Result<(), Errno> {
            let guard = read_mount(self.mount).map_err(errno)?;
            let fs = guard.as_ref().ok_or(Errno(EIO))?;
            let handle = self.pin_node(fs, node)?;
            let inode = regular_inode(fs, handle.verify(fs).map_err(errno)?)?;
            fs.device
                .release_clean_data(&inode, &fs.superblock, offset, len)
                .map_err(|_| Errno(EIO))?;
            Ok(())
        })();
    }

    fn write_from(&self, node: &VNode, req: WriteReq, buf: WriteBytes<'_>) -> Result<WriteResult, WriteError> {
        /// What is written at a time: no more than the mount has room for when
        /// its guard is given.
        const PIECE: usize = ext2::STEP_BYTES;
        swap_files::may_write(self.mount.mount_id, node.ino)?;
        let ino = ext2::ino32(node.ino)?;
        let mut copied = Vec::new();
        if buf.as_slice().is_none() {
            let room = buf.len().min(PIECE);
            copied.try_reserve_exact(room).map_err(|_| Errno(ENOMEM))?;
            copied.resize(room, 0);
        }
        let mut guard = write_mount(self.mount)
            .map_err(errno)?
            .wait_for_inode(ino)
            .map_err(errno)?;
        let fs = guard.as_mut().ok_or(Errno(EIO))?;
        let handle = self.pin_node(fs, node)?;
        fs.ensure_writable().map_err(errno)?;
        let inode = regular_inode(fs, handle.verify(fs).map_err(errno)?)?;
        // Append uses the on-disk size under the same write guard as the write,
        // including when another open VNode extended the file.
        let offset = req.at.offset(inode.size())?;
        // Match resource::write_length, with the append EOF protected by this
        // guard too. Empty writes leave the inode's privilege bits alone.
        if !buf.is_empty() && req.limit != u64::MAX && offset >= req.limit {
            return Err(WriteError::FileSizeLimit);
        }
        let length = if req.limit == u64::MAX {
            buf.len()
        } else {
            (buf.len() as u64).min(req.limit.saturating_sub(offset)) as usize
        };
        if length != 0
            && offset
                .checked_add(length as u64)
                .is_none_or(|end| end > fs.max_file_size())
        {
            return Err(Errno(EFBIG).into());
        }
        // No other write to the file comes between two pieces, which are under
        // one guard while there is room for it and no reader waits. As write(2)
        // reports a transfer that an error cuts short, the bytes before it
        // count. A piece that fails may have changed some of its blocks, so it
        // is stored again block by block, up to the one that fails: the count
        // is of the bytes that the file has.
        let block = fs.superblock.block_size();
        let (mut done, mut by_block) = (0, false);
        let written = loop {
            let fs = guard.as_mut().ok_or(Errno(EIO))?;
            let at = offset + done as u64;
            let rest = length - done;
            let single = (block - (at % block as u64) as usize).min(rest);
            let count = if by_block { single } else { rest.min(PIECE) };
            let bytes = match buf.as_slice() {
                Some(bytes) => &bytes[done..done + count],
                None => {
                    buf.copy_to(done, &mut copied[..count]);
                    &copied[..count]
                }
            };
            match fs.write_file_range_as(ino, at, bytes, req.clear_setid) {
                Ok(bytes) => done += bytes,
                Err(_) if count > single => {
                    by_block = true;
                    continue;
                }
                Err(error) if done == 0 => break Err(error),
                Err(_) => break Ok(done),
            }
            if done == length {
                break Ok(done);
            }
            #[cfg(not(test))]
            if guard.is_wanted() {
                if let Some(Ok(inode)) = guard.as_ref().map(|fs| fs.read_inode(ino)) {
                    refresh(node, &inode)?;
                }
                match guard.give_way(&handle) {
                    Ok(next) => guard = next,
                    Err(_) => return Ok(WriteResult { offset, bytes: done, limited: false }),
                }
            }
        };
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        let result = written
            .map(|bytes| WriteResult {
                offset,
                bytes,
                limited: bytes == length && length < buf.len(),
            })
            .map_err(errno).map_err(WriteError::from);
        if let Ok(inode) = fs.read_inode(ino) {
            refresh(node, &inode)?;
        }
        result
    }

    fn preallocate(
        &self, node: &VNode, offset: u64, len: u64, clear_setid: bool,
    ) -> Result<(), Errno> {
        swap_files::may_write(self.mount.mount_id, node.ino)?;
        let ino = ext2::ino32(node.ino)?;
        let acquire = || write_mount(self.mount).and_then(|guard| guard.wait_for_inode(ino)).map_err(errno);
        let mut guard = acquire()?;
        let fs = guard.as_mut().ok_or(Errno(EIO))?;
        let handle = self.pin_node(fs, node)?;
        let mut allocation = ext2::write::Preallocation::new(fs, ino, offset, len).map_err(errno)?;
        let failure = loop {
            if crate::task::thread::current_kill_pending() {
                break Errno(EINTR);
            }
            let fs = guard.as_mut().ok_or(Errno(EIO))?;
            fs.ensure_writable().map_err(errno)?;
            let ino = handle.verify(fs).map_err(errno)?;
            let epoch = handle.object.size_epoch.load(Ordering::Acquire);
            // The last batch publishes the larger size. The Hole room the EOF
            // transition needs is reserved first, under this guard, so a
            // reservation that fails is this call's ENOMEM, not a success
            // whose newly valid mapped pages stay absent.
            let before = fs.read_inode(ino).map_err(errno)?.size();
            let end = offset.saturating_add(len);
            if end > before {
                node.map.prepare_resize(before, end).map_err(|_| Errno(ENOMEM))?;
            }
            match allocation.advance(fs, ino, epoch, clear_setid) {
                Ok(false) => {}
                Ok(true) => {
                    allocation.succeeded(fs);
                    let inode = fs.read_inode(ino).map_err(errno)?;
                    return refresh(node, &inode);
                }
                Err(error) => {
                    fs.read_again(ino, before, 0);
                    break errno(error);
                }
            }
            drop(guard);
            // Give other mount users a turn at the same boundary at which
            // a pending kill can end this syscall.
            ext2::writeback::pause(1_000_000);
            guard = acquire()?;
        };
        // The blocks past the end of the file go back, by this call or, if it
        // cannot, by the service, which the end of the allocation asks.
        drop(allocation);
        if let Some(Ok(Some(ticket))) = guard.as_mut().map(|fs| fs.begin_give_back(ino)) {
            let _ = guard.finish_shrink(ticket);
        }
        Err(failure)
    }

    fn resize(
        &self, node: &VNode, size: u64, clear_setid: bool,
        check: &dyn Fn(NodeAttrs) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        swap_files::may_write(self.mount.mount_id, node.ino)?;
        let ino = ext2::ino32(node.ino)?;
        let mut guard = write_mount(self.mount)
            .map_err(errno)?
            .wait_for_inode(ino)
            .map_err(errno)?;
        let fs = guard.as_mut().ok_or(Errno(EIO))?;
        let handle = self.pin_node(fs, node)?;
        fs.ensure_writable().map_err(errno)?;
        let inode = regular_inode(fs, handle.verify(fs).map_err(errno)?)?;
        check(attributes(fs, node.ino, &inode)?)?;
        if size > fs.max_file_size() {
            return Err(Errno(EFBIG));
        }
        let ticket = fs.begin_resize_file_as(ino, size, clear_setid).map_err(errno)?;
        if let Some(ticket) = ticket {
            guard = guard.finish_shrink(ticket).map_err(errno)?;
        }
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        refresh(
            node,
            &fs.read_inode(handle.verify(fs).map_err(errno)?)
                .map_err(errno)?,
        )
    }

    fn fsync(&self, node: &VNode, _data_only: bool) -> Result<(), Errno> {
        let guard = sync_mount_guard(self.mount).map_err(errno)?;
        let fs = guard.as_ref().ok_or(Errno(EIO))?;
        fs.check_written().map_err(errno)?;
        let handle = self.pin_node(fs, node)?;
        if node.map.has_dirty() {
            // Keep ext2's existing fsync/fdatasync behavior: write dirty shared
            // pages, then flush data and metadata through the pinned transfer.
            drop(guard);
            return crate::memory::file_map::sync_range(node, 0, u64::MAX);
        }
        fs.check_shrink(handle.verify(fs).map_err(errno)?)
            .map_err(errno)?;
        // The disk empties its cache while others use the mount.
        let barrier = fs.barrier();
        drop(guard);
        barrier.wait().map_err(errno)
    }

    fn writeback_pages(
        &self,
        node: &VNode,
        page: u64,
        bytes: &[u8],
        io: &dyn MappingIo,
    ) -> Result<(), Errno> {
        #[cfg(not(test))]
        {
            let file = io
                .as_any()
                .downcast_ref::<ext2::mapped_io::DataFile>()
                .ok_or(Errno(EIO))?;
            ext2::mapped_io::writeback_pages(node, page, bytes, file).map_err(errno)
        }
        #[cfg(test)]
        {
            let _ = (node, page, bytes, io);
            Err(Errno(EOPNOTSUPP))
        }
    }

    fn mapping_io(&self, node: &VNode) -> Result<Box<dyn MappingIo>, Errno> {
        #[cfg(not(test))]
        {
            let handle = {
                let guard = read_mount(self.mount).map_err(errno)?;
                self.pin_node(guard.as_ref().ok_or(Errno(EIO))?, node)?
            };
            Ok(
                Box::try_new(ext2::mapped_io::DataFile::open(&handle).map_err(errno)?)
                    .map_err(|_| Errno(ENOMEM))?,
            )
        }
        #[cfg(test)]
        {
            let _ = node;
            Err(Errno(EOPNOTSUPP))
        }
    }

    fn clear_mapping_privilege(&self, node: &VNode) -> Result<(), Errno> {
        #[cfg(not(test))]
        {
            let mut guard = write_mount(self.mount).map_err(errno)?;
            let fs = guard.as_mut().ok_or(Errno(EIO))?;
            let handle = self.pin_node(fs, node)?;
            let ino = handle.verify(fs).map_err(errno)?;
            fs.drop_content_privilege(ino).map_err(errno)
        }
        #[cfg(test)]
        {
            let _ = node;
            Err(Errno(EOPNOTSUPP))
        }
    }

    fn request_eviction(&self) {
        #[cfg(not(test))]
        ext2::request_map_eviction();
    }

    #[cfg(not(test))]
    fn reserves(&self) -> bool { true }

    #[cfg(not(test))]
    fn reserve(&self, node: &VNode, page: u64) -> Result<(), Errno> {
        let io = self.mapping_io(node)?;
        let file = io.as_any().downcast_ref::<ext2::mapped_io::DataFile>().ok_or(Errno(EIO))?;
        file.give_blocks(page).map_err(errno)?;
        // While this has the file, nobody changes its size.
        node.map.note_reserved(page);
        Ok(())
    }

    fn xattr_as(&self, ino: u64, op: Xattr<'_>, cred: Option<&Credentials>) -> Result<usize, Errno> {
        self.attribute(ino, op, cred)
    }
}
