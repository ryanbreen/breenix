//! Translate the 24.8 model interface to production FileSystem calls.
use crate::{
    attrs::InodeAttrs,
    block::{cache::BufferCache, BlockDevice, BlockError},
    breenfs::{abi::*, commit::DeviceStore, format, ops::Files, recover, vfs::BreenFs},
    errno::Errno as KernelErrno,
    read_conformance::NoWait,
    syscall_errno as errno,
    vfs::{self, FileSystem},
};
use breenfs_host_tests::{recording::RecordingDevice, *};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// The two host crates compile the same kernel block interface independently.
/// This bridge only converts their error types; I/O goes to the 24.8 recorder.
pub(crate) struct Device(pub(crate) Arc<RecordingDevice>);
fn block_error(error: breenfs_host_tests::block::BlockError) -> BlockError {
    use breenfs_host_tests::block::BlockError as E;
    match error {
        E::IoError => BlockError::IoError,
        E::KillClaimed => BlockError::KillClaimed,
        E::Unsupported => BlockError::Unsupported,
        E::VirtioRead(f) => BlockError::VirtioRead(crate::block::read_failure::VirtioReadFailure {
            reason: f.reason,
            stage: f.stage,
            device: f.device,
            sector: f.sector,
            bytes: f.bytes,
            thread: f.thread,
            context_count: f.context_count,
            kill_custody: f.kill_custody,
            in_irq_context: f.in_irq_context,
            interrupts_enabled: f.interrupts_enabled,
            timer_ready: f.timer_ready,
            gate_locked: f.gate_locked,
            gate_wedged: f.gate_wedged,
            pending_token: f.pending_token,
            completed_token: f.completed_token,
            waiter_thread: f.waiter_thread,
            completed_desc: f.completed_desc,
            completed_status: f.completed_status,
            used_idx: f.used_idx,
            last_used_idx: f.last_used_idx,
            device_status: f.device_status,
        }),
        E::AhciRead(error) => {
            use breenfs_host_tests::read_failure::AhciReadError as Source;
            use crate::block::read_failure::AhciReadError as Target;
            BlockError::AhciRead(match error {
                Source::Range => Target::Range,
                Source::BufferSize => Target::BufferSize,
                Source::NotSleepable => Target::NotSleepable,
                Source::EarlyBootPortOwned => Target::EarlyBootPortOwned,
                Source::CompletionNotReady => Target::CompletionNotReady,
                Source::Interrupted => Target::Interrupted,
                Source::WaitPublication => Target::WaitPublication,
                Source::AdmissionTimeout => Target::AdmissionTimeout,
                Source::ControllerAbsent => Target::ControllerAbsent,
                Source::Setup(reason) => Target::Setup(reason),
                Source::Issue(reason) => Target::Issue(reason),
                Source::Wait(reason) => Target::Wait(reason),
                Source::Finish(reason) => Target::Finish(reason),
            })
        }

        E::OutOfMemory => BlockError::OutOfMemory,
        E::OutOfBounds => BlockError::OutOfBounds,
    }
}
impl BlockDevice for Device {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> core::result::Result<(), BlockError> {
        breenfs_host_tests::block::BlockDevice::read_block(self.0.as_ref(), block, bytes)
            .map_err(block_error)
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> core::result::Result<(), BlockError> {
        breenfs_host_tests::block::BlockDevice::write_block(self.0.as_ref(), block, bytes)
            .map_err(block_error)
    }
    fn block_size(&self) -> usize {
        512
    }
    fn num_blocks(&self) -> u64 {
        breenfs_host_tests::block::BlockDevice::num_blocks(self.0.as_ref())
    }
    fn flush(&self) -> core::result::Result<(), BlockError> {
        breenfs_host_tests::block::BlockDevice::flush(self.0.as_ref()).map_err(block_error)
    }
}
fn error(error: KernelErrno) -> Error {
    let value = match error.0 {
        errno::ENOSYS => return Error::Unimplemented,
        errno::EPERM => Errno::EPERM,
        errno::EROFS => Errno::EROFS,
        errno::EBUSY => Errno::EBUSY,
        errno::ENOENT => Errno::ENOENT,
        61 => Errno::ENODATA,
        errno::EEXIST => Errno::EEXIST,
        errno::ENOTDIR => Errno::ENOTDIR,
        errno::EISDIR => Errno::EISDIR,
        errno::EINVAL => Errno::EINVAL,
        errno::EFBIG => Errno::EFBIG,
        errno::EMLINK => Errno::EMLINK,
        errno::ENAMETOOLONG => Errno::ENAMETOOLONG,
        errno::ENOTEMPTY => Errno::ENOTEMPTY,
        errno::EIO => Errno::EIO,
        errno::ENOMEM => Errno::ENOMEM,
        errno::ENOSPC => Errno::ENOSPC,
        other => panic!("unmodeled trait errno {other}"),
    };
    value.into()
}
fn timestamp(t: Time) -> vfs::Timestamp {
    vfs::Timestamp {
        sec: t.seconds,
        nsec: t.nanos,
    }
}
fn time(t: vfs::Timestamp) -> Time {
    Time {
        seconds: t.sec,
        nanos: t.nsec,
    }
}

pub(crate) struct TraitAdapter {
    device: Arc<Device>,
    mounted: Option<Arc<dyn FileSystem>>,
    root_id: u64,
    root_name: Vec<u8>,
    read_only: bool,
}
impl TraitAdapter {
    pub(crate) fn new(device: Arc<RecordingDevice>) -> Self {
        let device = Arc::new(Device(device));
        let mounted = Some(Self::mount(device.clone()));
        Self { device, mounted, root_id: 1, root_name: b"default".to_vec(), read_only: false }
    }
    fn mount(device: Arc<Device>) -> Arc<dyn FileSystem> {
        BreenFs::mount_writable(device, Arc::new(BufferCache::new(NoWait)), 71, 1).unwrap()
    }
    fn fs(&self) -> &dyn FileSystem {
        self.mounted.as_ref().unwrap().as_ref()
    }
    fn remove(
        &self,
        dir: u64,
        name: &[u8],
        directory: bool,
    ) -> core::result::Result<(), KernelErrno> {
        let fs = self.fs();
        let ino = fs.lookup(dir, name)?;
        fs.remove(
            dir,
            name,
            vfs::Remove {
                directory,
                expected: ino,
                owner: fs.getattr(ino)?.attrs.uid,
                parent: fs.getattr(dir)?.attrs,
            },
        )
    }
    fn apply(&mut self, op: &Operation) -> core::result::Result<Reply, KernelErrno> {
        let fs = self.fs();
        let attrs = |mode| InodeAttrs::new(mode, 0, 0);
        Ok(match &op.action {
            Action::Create { dir, name, mode } => Reply::Inode(fs.create(
                *dir,
                name,
                vfs::NewNode::Regular {
                    attrs: attrs(*mode),
                },
            )?),
            Action::Mkdir { dir, name, mode } => Reply::Inode(fs.create(
                *dir,
                name,
                vfs::NewNode::Directory {
                    attrs: attrs(*mode),
                },
            )?),
            Action::Symlink { dir, name, target } => Reply::Inode(fs.create(
                *dir,
                name,
                vfs::NewNode::Symlink {
                    attrs: attrs(0o777),
                    target,
                },
            )?),
            Action::Write { ino, offset, bytes } => {
                let node = fs.open(*ino)?;
                Reply::Written(
                    fs.write(
                        &node,
                        vfs::WriteReq {
                            at: vfs::WriteAt::Offset(*offset),
                            limit: u64::MAX,
                            clear_setid: false,
                        },
                        bytes,
                    )
                    .map_err(vfs::WriteError::errno)?
                    .bytes,
                )
            }
            Action::Truncate { ino, size } => {
                fs.resize(fs.open(*ino)?.as_ref(), *size, false, &|_| Ok(()))?;
                Reply::Done
            }
            Action::Link { ino, dir, name } => {
                fs.link(*ino, *dir, name, &|_, _| Ok(()))?;
                Reply::Done
            }
            Action::Unlink { dir, name } => {
                self.remove(*dir, name, false)?;
                Reply::Done
            }
            Action::Rmdir { dir, name } => {
                self.remove(*dir, name, true)?;
                Reply::Done
            }
            Action::Rename {
                from_dir,
                from,
                to_dir,
                to,
            } => {
                fs.rename(
                    *from_dir,
                    from,
                    *to_dir,
                    to,
                    vfs::RenameMode::Replace,
                    &|_, _, _, _| Ok(()),
                )?;
                Reply::Done
            }
            Action::Setattr { ino, attrs } => {
                fs.setattr(
                    *ino,
                    vfs::SetAttr {
                        expected: None,
                        mode: attrs.mode.map(|m| m as u16),
                        uid: attrs.uid.map(crate::fs::attrs::Kuid::stored),
                        gid: attrs.gid.map(crate::fs::attrs::Kgid::stored),
                        atime: attrs.atime.map(timestamp),
                        mtime: attrs.mtime.map(timestamp),
                    },
                )?;
                Reply::Done
            }
            Action::Setxattr { ino, name, value } => {
                fs.xattr(
                    *ino,
                    vfs::Xattr::Set {
                        name,
                        value,
                        mode: vfs::XattrSet::Upsert,
                    },
                )?;
                Reply::Done
            }
            Action::Removexattr { ino, name } => {
                fs.xattr(*ino, vfs::Xattr::Remove { name })?;
                Reply::Done
            }
            Action::Fsync { ino } => {
                fs.fsync(fs.open(*ino)?.as_ref(), false)?;
                Reply::Done
            }
            Action::Snapshot { name, .. } | Action::Clone { name } | Action::DeleteSnapshot { name } => {
                if name.len() > 255 { return Err(KernelErrno(errno::EINVAL)); }
                let mut request = SnapshotRequest { flags: match op.action {
                    Action::Snapshot { read_only: true, .. } => SNAPSHOT_READ_ONLY,
                    _ => 0,
                }, name_len: name.len() as u32, name: [0; 256] };
                request.name[..name.len()].copy_from_slice(name);
                let code = if matches!(op.action, Action::DeleteSnapshot { .. }) {
                    SNAPSHOT_DELETE
                } else { SNAPSHOT_CREATE };
                fs.ioctl(fs.open(fs.root()?)?.as_ref(), code, &request as *const _ as u64)?;
                Reply::Done
            }
            Action::Remount => {
                fs.sync()?;
                self.mounted = None; // Drop VNodes, mount state and buffer cache.
                self.mounted = Some(self.mount_selected()?);
                Reply::Done
            }
        })
    }
}
impl Fs for TraitAdapter {
    fn execute(&mut self, op: &Operation) -> Result<Reply> {
        if op.at.nanos >= 1_000_000_000 {
            return Err(Errno::EINVAL.into());
        }
        crate::time::with_unix_time(op.at.seconds as u64, || self.apply(op)).map_err(error)
    }
    fn state(&self) -> Result<State> {
        let fs = self.fs();
        self.state_of(fs, self.root_id)
    }
    fn roots(&self) -> Result<Roots> {
        // Drain the selected root through VFS before enumerating the durable
        // catalog. Each other root is observed through a named VFS mount.
        self.fs().sync().map_err(error)?;
        let sb = recover::recover(self.device.as_ref(), false).map_err(|_| Errno::EIO)?;
        let items = recover::space_items(&DeviceStore(self.device.as_ref()), &sb).map_err(|_| Errno::EIO)?;
        let mut roots = Roots::new();
        for (key, bytes) in items.into_iter().filter(|(key, _)| key.item_type == format::ROOT) {
            let root = format::Root::decode(&bytes).map_err(|_| Errno::EIO)?;
            let state = if key.offset == self.root_id {
                self.state()?
            } else {
                let data = [b"root=".as_slice(), &root.name].concat();
                let fs = BreenFs::mount_named(self.device.clone(), Arc::new(BufferCache::new(NoWait)),
                    72, Some(&data), false).map_err(error)?;
                self.state_of(fs.as_ref(), key.offset)?
            };
            roots.insert(root.name, RootState { read_only: root.flags & SNAPSHOT_READ_ONLY != 0, state });
        }
        Ok(roots)
    }
    fn select_root(&mut self, name: &[u8]) -> Result<()> {
        self.fs().sync().map_err(error)?;
        let sb = recover::recover(self.device.as_ref(), false).map_err(|_| Errno::EIO)?;
        let items = recover::space_items(&DeviceStore(self.device.as_ref()), &sb).map_err(|_| Errno::EIO)?;
        let (id, root) = items.into_iter().filter(|(key, _)| key.item_type == format::ROOT)
            .map(|(key, bytes)| format::Root::decode(&bytes).map(|root| (key.offset, root)))
            .collect::<core::result::Result<Vec<_>, _>>().map_err(|_| Errno::EIO)?
            .into_iter().find(|(_, root)| root.name == name).ok_or(Errno::ENOENT)?;
        self.mounted = None;
        self.root_id = id;
        self.root_name = root.name;
        self.read_only = root.flags & SNAPSHOT_READ_ONLY != 0;
        self.mounted = Some(self.mount_selected().map_err(error)?);
        Ok(())
    }
}
impl TraitAdapter {
    fn mount_selected(&self) -> core::result::Result<Arc<dyn FileSystem>, KernelErrno> {
        let data = [b"root=".as_slice(), &self.root_name].concat();
        Ok(BreenFs::mount_named(self.device.clone(), Arc::new(BufferCache::new(NoWait)),
            71, Some(&data), !self.read_only)?)
    }
    fn state_of(&self, fs: &dyn FileSystem, root_id: u64) -> Result<State> {
        // Only called after remount. Inspect allocation keys to bound sparse
        // reads (streams include 4-GiB holes); contents and metadata are read through
        // FileSystem, independently of the model and WriterAdapter.
        let sb = recover::recover(self.device.as_ref(), false).map_err(|_| Errno::EIO)?;
        let files =
            Files::new(DeviceStore(self.device.as_ref()), &sb, root_id, false).map_err(|_| Errno::EIO)?;
        let items = files.items().map_err(|_| Errno::EIO)?;
        let mut state = State::default();
        for (key, _) in items
            .iter()
            .filter(|(key, _)| key.item_type == format::INODE)
        {
            let ino = key.object;
            let attrs = fs.getattr(ino).map_err(error)?;
            if attrs.nlink == 0 {
                continue;
            }
            let contents = match attrs.kind {
                vfs::NodeKind::Directory => {
                    let mut entries = BTreeMap::new();
                    fs.readdir(ino, 0, &mut |entry, _| {
                        assert!(entries.insert(entry.name, entry.ino).is_none());
                        Ok(true)
                    })
                    .map_err(error)?;
                    for (name, child) in &entries {
                        assert_eq!(fs.lookup(ino, name).map_err(error)?, *child);
                    }
                    Contents::Directory {
                        parent: fs.parent(ino).map_err(error)?,
                        entries,
                    }
                }
                vfs::NodeKind::Symlink => Contents::Symlink(fs.readlink(ino).map_err(error)?),
                vfs::NodeKind::Regular => {
                    let node = fs.open(ino).map_err(error)?;
                    let mut pages = BTreeSet::new();
                    for (k, value) in items
                        .iter()
                        .filter(|(k, _)| k.object == ino && k.item_type == format::EXTENT)
                    {
                        let extent = format::Extent::decode(value).map_err(|_| Errno::EIO)?;
                        let first = k.offset / 4096;
                        let end = first + u64::from(extent.num_blocks);
                        pages.extend(first..end);
                        if first != 0 {
                            pages.insert(first - 1);
                        }
                        pages.insert(end);
                    }
                    pages.insert(0);
                    pages.insert(attrs.size / 4096);
                    if attrs.size != 0 {
                        pages.insert((attrs.size - 1) / 4096);
                    }
                    let mut bytes = BTreeMap::new();
                    for page in pages {
                        let offset = page * 4096;
                        let mut buf = [0xa5; 4096];
                        let count = fs.read(&node, offset, &mut buf).map_err(error)?;
                        assert_eq!(count as u64, attrs.size.saturating_sub(offset).min(4096));
                        assert!(buf[count..].iter().all(|b| *b == 0xa5), "a read wrote past its count ino={ino}");
                        for (index, value) in buf[..count]
                            .iter()
                            .copied()
                            .enumerate()
                            .filter(|(_, b)| *b != 0)
                        {
                            bytes.insert(offset + index as u64, value);
                        }
                    }
                    Contents::File {
                        size: attrs.size,
                        bytes,
                    }
                }
                _ => return Err(Error::Unimplemented),
            };
            let mut names = vec![
                0;
                fs.xattr(ino, vfs::Xattr::List { names: &mut [] })
                    .map_err(error)?
            ];
            assert_eq!(
                fs.xattr(ino, vfs::Xattr::List { names: &mut names })
                    .map_err(error)?,
                names.len()
            );
            let mut xattrs = BTreeMap::new();
            for name in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
                let mut value = vec![
                    0;
                    fs.xattr(
                        ino,
                        vfs::Xattr::Get {
                            name,
                            value: &mut []
                        }
                    )
                    .map_err(error)?
                ];
                assert_eq!(
                    fs.xattr(
                        ino,
                        vfs::Xattr::Get {
                            name,
                            value: &mut value
                        }
                    )
                    .map_err(error)?,
                    value.len()
                );
                assert!(xattrs.insert(name.to_vec(), value).is_none());
            }
            state.inodes.insert(
                ino,
                Inode {
                    metadata: Metadata {
                        mode: attrs.attrs.mode,
                        uid: attrs.attrs.uid.number(),
                        gid: attrs.attrs.gid.number(),
                        nlink: attrs.nlink.try_into().unwrap(),
                        atime: time(attrs.times.atime),
                        mtime: time(attrs.times.mtime),
                        ctime: time(attrs.times.ctime),
                        btime: time(attrs.times.btime.unwrap()),
                    },
                    contents,
                    xattrs,
                },
            );
        }
        Ok(state)
    }
}
