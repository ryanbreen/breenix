//! Pin executable images and read them through the filesystem interface.
use crate::fs::vfs::{FileSystem, MountFlags, NodeKind, VNode};
use crate::fs::errno::Errno;
pub use crate::fs::permissions::Credentials;
use crate::process::credentials::ExecIdentity;
use crate::syscall::errno::{EACCES, EINTR, EIO, EISDIR};
#[cfg(not(test))]
use crate::exec_elf::{Image, MappedElf, Purpose};
#[cfg(not(test))]
use crate::fs::{namei::Resolved, vfs::{held_names::HeldName, mount, mount_table::{MountHold, MountPin}}};
#[cfg(not(test))]
use alloc::{sync::Arc, vec::Vec};

/// The file a process runs, held from exec to exit. `/proc/<pid>/exe` names
/// it as it is called now, and opens it when it has no name left
/// (proc_pid_exe(5)). The mount it was found through is busy meanwhile
/// (umount(2), EBUSY), and an open through the link has that mount's flags.
#[cfg(not(test))]
#[derive(Debug)]
pub struct Executable(Held);

#[cfg(not(test))]
#[derive(Debug)]
enum Held {
    File { name: Arc<HeldName>, node: Arc<VNode>, mount: MountHold },
    /// A program of memfd_create(2), which no pathname names.
    Memory(crate::ipc::shmem::RunningMemfd),
}

/// An exec lets go of the program that ran before after its mappings went:
/// then this is the file's last user, and the file is held for its next start.
#[cfg(not(test))]
impl Drop for Executable {
    fn drop(&mut self) {
        if let Held::File { node, .. } = &self.0 {
            super::path_cache::keep_closed(node);
        }
    }
}

#[cfg(not(test))]
impl Executable {
    /// The file `node`, which the directory `parent` of mount `mount` has as `name`.
    pub fn new(mount: usize, node: Arc<VNode>, parent: u64, name: &[u8]) -> Result<Arc<Self>, Errno> {
        Self::held(HeldName::new(mount, node.mount, node.ino, parent, name)?, node, mount::hold(mount, false)?)
    }

    fn held(name: Arc<HeldName>, node: Arc<VNode>, mount: MountHold) -> Result<Arc<Self>, Errno> {
        Self::shared(Held::File { name, node, mount })
    }

    fn shared(held: Held) -> Result<Arc<Self>, Errno> {
        Arc::try_new(Self(held)).map_err(|_| Errno(crate::syscall::errno::ENOMEM))
    }

    /// The program a pathname walk found. A walk through a descriptor's link
    /// has the name the file was opened by, not the link's, and the mount it
    /// was opened through, which can have left the table.
    fn resolved(found: &Resolved<Vec<u8>>, node: &Arc<VNode>) -> Result<Arc<Self>, Errno> {
        let opened = found.held.as_ref().and_then(crate::syscall::fs::regular_file).and_then(|(_, name)| name.cloned());
        let Some(name) = opened else {
            return Self::new(found.mount().map_or(node.mount, |mount| mount.0), node.clone(), found.parent, found.final_name());
        };
        let mount = match found.held.as_ref().and_then(|held| held.mount()) {
            Some(mount) => mount.again(),
            None => mount::hold(name.mount, false)?,
        };
        Self::held(name, node.clone(), mount)
    }

    /// The physical absolute pathname as of the last rename; for a memfd,
    /// "memfd:" and its name.
    pub fn path(&self) -> Result<Vec<u8>, Errno> {
        match &self.0 {
            Held::File { name, .. } => name.whole(),
            Held::Memory(memfd) => {
                let mut text = Vec::new();
                text.try_reserve_exact(6 + memfd.name().len()).map_err(|_| Errno(crate::syscall::errno::ENOMEM))?;
                text.extend_from_slice(b"memfd:");
                text.extend_from_slice(memfd.name());
                Ok(text)
            }
        }
    }

    /// The pathname as /proc shows it.
    pub(crate) fn shown(&self) -> Result<Vec<u8>, u64> {
        match &self.0 {
            Held::File { name, .. } => name.shown(),
            Held::Memory(memfd) => crate::fs::procfs::memfd_link(memfd.name()),
        }
    }

    /// `shown` for a list, which shows what it can of a pathname that is too long.
    pub(crate) fn listed(&self) -> Result<Vec<u8>, u64> {
        match &self.0 {
            Held::File { name, .. } => name.listed(),
            Held::Memory(_) => self.shown(),
        }
    }

    /// A read-only open of the file, as a walk through the link gives it.
    pub(crate) fn opened(&self) -> Result<crate::ipc::fd::FileDescriptor, Errno> {
        match &self.0 {
            Held::File { name, node, mount } => crate::syscall::fs::prepare_open_descriptor(
                super::file::OpenFile::new(node.filesystem.clone(), node.clone()),
                Some(name.clone()),
                None,
                0,
                Some(mount.again()),
            ),
            Held::Memory(memfd) => memfd.opened().map_err(|errno| Errno(errno as i32)),
        }
    }
}

/// Resolve and pin an image, returning its mapped ELF (or, for exec, its
/// `#!` line), the identity its set-ID bits confer, and the file itself.
/// Only the ELF headers pass through the kernel heap; segment bytes are read
/// straight into the new image's pages while the lease below is held.
/// Directories return EISDIR; syscall callers retain their historical EACCES.
#[cfg(not(test))]
pub fn load_image(
    path: impl AsRef<[u8]>,
    cred: &Credentials,
    killed: impl Fn() -> bool,
    purpose: Purpose,
) -> Result<(Image, ExecIdentity, Arc<Executable>), Errno> {
    load_program(Program::find(path.as_ref())?, cred, killed, purpose)
}

/// `load_image` for a program that is found already.
#[cfg(not(test))]
pub(crate) fn load_program(
    program: Program,
    cred: &Credentials,
    killed: impl Fn() -> bool,
    purpose: Purpose,
) -> Result<(Image, ExecIdentity, Arc<Executable>), Errno> {
    // Named before its own and its interpreter's bytes are read, which can take
    // long: a rename from here on moves the name.
    let exe = match &program {
        Program::File { resolved, node, .. } => Executable::resolved(resolved, node)?,
        Program::Memory(held) => Executable::shared(Held::Memory(memfd(held)?.run()
            .ok_or(Errno(EACCES))?.map_err(|errno| Errno(errno as i32))?))?,
    };
    let ((image, interpreter), identity) = with_image(
        program, cred, &killed, false, |size, read, source| {
            let mut header = [0; crate::exec_elf::ELF_HEADER];
            let prefix = size.min(header.len() as u64) as usize;
            read(0, &mut header[..prefix])?;
            if purpose == Purpose::Exec && header[..prefix].starts_with(b"#!") {
                let line = crate::exec_elf::read_shebang(&header[2..prefix], size, read)?;
                Ok((Image::Script(line), None))
            } else {
                let (elf, interpreter) = MappedElf::load(&header[..prefix], size, read, purpose, source)?;
                Ok((Image::Elf(elf), interpreter))
            }
        },
    )?;
    // Resolve the interpreter after the first lease is released. In
    // particular, a pathname can resolve back to the same inode.
    let image = match (image, interpreter) {
        (Image::Elf(elf), Some(program)) => {
            Image::Elf(elf.with_interpreter(&program, |interp, consume| {
                // An exec that confers an identity cannot use the caller's
                // working directory to pick the code running under that identity.
                if identity.any() && !interp.starts_with(b"/") {
                    return Err(Errno(EACCES));
                }
                // The program supplies the path and set-ID identity.
                with_image(Program::find(interp)?, cred, &killed, true, consume).map(|(plan, _)| plan)
            })?)
        }
        (image, _) => image,
    };
    Ok((image, identity, exe))
}

/// What a pathname walk found, to be read as an image.
#[cfg(not(test))]
pub(crate) enum Program {
    File { resolved: Resolved<Vec<u8>>, fs: Arc<dyn FileSystem>, node: Arc<VNode> },
    /// The descriptor of a memfd (memfd_create(2)).
    Memory(crate::fs::procfs::HeldFd),
}

#[cfg(not(test))]
fn memfd(held: &crate::fs::procfs::HeldFd) -> Result<&crate::ipc::shmem::ShmFile, Errno> {
    crate::syscall::fs::memory_file(held).filter(|file| file.memfd_name().is_some()).ok_or(Errno(EACCES))
}

#[cfg(not(test))]
impl Program {
    fn find(path: &[u8]) -> Result<Self, Errno> {
        trace(b'1');
        let resolved = crate::fs::namei::resolve_bytes(path, true).map_err(|errno| {
            trace(b'!');
            Errno(errno as i32)
        })?;
        Self::at(resolved)
    }

    /// The program that a walk, or a descriptor, led to.
    pub(crate) fn at(mut resolved: Resolved<Vec<u8>>) -> Result<Self, Errno> {
        match resolved.target {
            crate::fs::namei::Target::Virtual if resolved.held.is_some() => {
                let held = resolved.held.take().ok_or(Errno(EACCES))?;
                memfd(&held)?;
                return Ok(Self::Memory(held));
            }
            crate::fs::namei::Target::Inode { .. } => {}
            crate::fs::namei::Target::Absent { .. } => {
                trace(b'!');
                return Err(Errno(crate::syscall::errno::ENOENT));
            }
            crate::fs::namei::Target::Virtual | crate::fs::namei::Target::User { .. } => {
                trace(b'!');
                return Err(Errno(EACCES));
            }
        }
        trace(b'2');
        let (fs, node) = super::names::target(&resolved).map_err(|errno| {
            trace(b'@');
            errno
        })?;
        Ok(Self::File { resolved, fs, node })
    }
}

/// `with_image` for a memfd. Its bytes are copied: a seal keeps them as they
/// are, and without one they are its writers', as a shared mapping's are. It is
/// on no mount, and its set-ID bits confer no identity.
#[cfg(not(test))]
fn with_memory<T>(
    held: &crate::fs::procfs::HeldFd,
    cred: &Credentials,
    killed: impl Fn() -> bool,
    require_read: bool,
    consume: impl for<'s> FnOnce(
        u64,
        &mut dyn FnMut(u64, &mut [u8]) -> Result<(), Errno>,
        Option<crate::exec_elf::Source<'s>>,
    ) -> Result<T, Errno>,
) -> Result<(T, ExecIdentity), Errno> {
    let object = memfd(held)?.object();
    let (mode, uid, gid, _) = object.metadata();
    let attrs = crate::fs::attrs::InodeAttrs::of(mode, uid, gid);
    if require_read && !cred.may(attrs, 4) {
        return Err(Errno(EACCES));
    }
    let flags = MountFlags { nosuid: true, ..MountFlags::default() };
    let identity = cred.may_exec_acl(attrs, None, flags).map_err(Errno)?;
    let mut read = |offset: u64, bytes: &mut [u8]| {
        if killed() {
            return Err(Errno(EINTR));
        }
        let _io = object.io_guard();
        if object.read_locked(offset, bytes) == bytes.len() { Ok(()) } else { Err(Errno(EIO)) }
    };
    Ok((consume(object.size(), &mut read, None)?, identity))
}

#[cfg(not(test))]
fn with_image<T>(
    program: Program,
    cred: &Credentials,
    killed: impl Fn() -> bool,
    require_read: bool,
    consume: impl for<'s> FnOnce(
        u64,
        &mut dyn FnMut(u64, &mut [u8]) -> Result<(), Errno>,
        Option<crate::exec_elf::Source<'s>>,
    ) -> Result<T, Errno>,
) -> Result<(T, ExecIdentity), Errno> {
    let (resolved, fs, node) = match program {
        Program::File { resolved, fs, node } => (resolved, fs, node),
        Program::Memory(held) => return with_memory(&held, cred, killed, require_read, consume),
    };
    let mount = pin(&resolved, &node)?;
    trace(b'3');
    trace(b'4');
    // Refuse directories before acquiring the regular-file transfer lease.
    let attrs = fs.getattr(node.ino).map_err(|errno| {
        trace(b'@');
        errno
    })?;
    trace(b'5');
    image_kind(attrs.kind)?;
    // The profiler names the program and interpreter images exec maps.
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    crate::profile::note_name(node.mount, node.ino, &resolved.name);
    // Retain mutation exclusion, then block new mmap bindings on this VNode.
    // Existing bindings retain their authority, checked before copying below.
    // The page-map lock is not held across I/O.
    // The same transfer serves exec's reads through the image's cache.
    let transfer = fs.mapping_io(&node)?;
    let _bindings = node.map.block_mapping_bindings().map_err(Errno)?;
    let flags = resolved.exec_flags(cred.space).ok_or(Errno(crate::syscall::errno::ENOENT))?;
    let source = crate::exec_elf::Source { node: &node, file: &*transfer, mount: &mount };
    let (image, identity) = read_image(fs.as_ref(), &node, flags, cred, killed, require_read,
        |size, read| consume(size, read, Some(source)))?;
    drop(_bindings);
    drop(transfer);
    Ok((image, identity))
}

/// The mount an image was found through. One found through a descriptor's link has the
/// descriptor's.
#[cfg(not(test))]
fn pin(found: &Resolved<Vec<u8>>, node: &VNode) -> Result<MountPin, Errno> {
    match found.held.as_ref().and_then(|held| held.mount()) {
        Some(held) => Ok(held.pin().clone()),
        None => mount::pin(found.mount().map_or(node.mount, |mount| mount.0)),
    }
}

fn image_kind(kind: NodeKind) -> Result<(), Errno> {
    match kind {
        NodeKind::Regular => Ok(()),
        NodeKind::Directory => {
            trace(b'#');
            Err(Errno(EISDIR))
        }
        _ => Err(Errno(EACCES)),
    }
}

/// The caller retains the image lease through this attribute snapshot and the reads `consume` makes.
/// Disk-only host tests exercise the same policy and byte reads without mappings.
pub(crate) fn read_image<T>(
    fs: &dyn FileSystem,
    node: &VNode,
    flags: MountFlags,
    cred: &Credentials,
    killed: impl Fn() -> bool,
    require_read: bool,
    consume: impl FnOnce(u64, &mut dyn FnMut(u64, &mut [u8]) -> Result<(), Errno>) -> Result<T, Errno>,
) -> Result<(T, ExecIdentity), Errno> {
    let attrs = fs.getattr(node.ino).map_err(|errno| {
        trace(b'@');
        errno
    })?;
    image_kind(attrs.kind)?;
    let acl = crate::fs::vfs::acl::access(fs, node.ino, attrs.attrs, cred);
    if require_read && !cred.may_acl(attrs.attrs, acl.as_ref(), 4) {
        return Err(Errno(EACCES));
    }
    let mut execution = attrs.attrs;
    // Shared write authority (even currently read-only) or dirty cache pages
    // can alter the copied bytes without a filesystem mutation. They confer
    // no set-ID identity, matching the former exclusive exec read.
    let changing = node.map.may_change_exec_image();
    if changing {
        execution.mode &= !0o6000;
    }
    let mut identity = cred.may_exec_acl(execution, acl.as_ref(), flags).map_err(|errno| {
        trace(b'$');
        Errno(errno)
    })?;
    if !changing && !flags.nosuid {
        identity.capabilities = crate::fs::vfs::capability::of(node, cred);
    }
    trace(b'6');
    let mut read = |mut offset: u64, bytes: &mut [u8]| {
        for mut chunk in bytes.chunks_mut(64 * 1024) {
            while !chunk.is_empty() {
                if killed() {
                    return Err(Errno(EINTR));
                }
                let n = fs.read(node, offset, chunk).map_err(|errno| {
                    trace(b'%');
                    errno
                })?;
                if n == 0 || n > chunk.len() {
                    trace(b'%');
                    return Err(Errno(EIO));
                }
                offset += n as u64;
                chunk = &mut chunk[n..];
            }
        }
        Ok(())
    };
    let image = consume(attrs.size, &mut read)?;
    trace(b'7');
    Ok((image, identity))
}

// Retain ARM's bounded exec breadcrumbs at the shared loader's actual stages.
fn trace(marker: u8) {
    #[cfg(all(target_arch = "aarch64", not(test)))]
    crate::arch_impl::aarch64::trace::trace_exec(marker);
    #[cfg(any(not(target_arch = "aarch64"), test))]
    let _ = marker;
}
