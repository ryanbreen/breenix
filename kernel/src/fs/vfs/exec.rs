//! Pin executable images and read them through the filesystem interface.
use crate::fs::vfs::{FileSystem, MountFlags, NodeKind, VNode};
use crate::fs::errno::Errno;
pub use crate::fs::permissions::Credentials;
use crate::process::credentials::ExecIdentity;
use crate::syscall::errno::{EACCES, EINTR, EIO, EISDIR};
#[cfg(not(test))]
use crate::exec_elf::{Image, MappedElf, Purpose};
#[cfg(not(test))]
use crate::fs::{namei::Resolved, vfs::{held_names::HeldName, mount, mount_table::MountHold}};
#[cfg(not(test))]
use alloc::{sync::Arc, vec::Vec};

/// The file a process runs, held from exec to exit. `/proc/<pid>/exe` names
/// it as it is called now, and opens it when it has no name left
/// (proc_pid_exe(5)). The mount it was found through is busy meanwhile
/// (umount(2), EBUSY), and an open through the link has that mount's flags.
#[cfg(not(test))]
#[derive(Debug)]
pub struct Executable {
    pub(crate) name: Arc<HeldName>,
    node: Arc<VNode>,
    mount: MountHold,
}

#[cfg(not(test))]
impl Executable {
    /// The file `node`, which `path`, a physical absolute pathname, found in
    /// mount `mount`.
    pub fn new(mount: usize, node: Arc<VNode>, path: &[u8]) -> Result<Arc<Self>, Errno> {
        Self::held(HeldName::new(mount, node.ino, path)?, node, mount::hold(mount, false)?)
    }

    fn held(name: Arc<HeldName>, node: Arc<VNode>, mount: MountHold) -> Result<Arc<Self>, Errno> {
        Arc::try_new(Self { name, node, mount }).map_err(|_| Errno(crate::syscall::errno::ENOMEM))
    }

    /// The program a pathname walk found. A walk through a descriptor's link
    /// has the name the file was opened by, not the link's, and the mount it
    /// was opened through, which can have left the table.
    fn resolved(found: &Resolved<Vec<u8>>, node: &Arc<VNode>) -> Result<Arc<Self>, Errno> {
        let opened = found.held.as_ref().and_then(|held| match &held.kind {
            crate::ipc::fd::FdKind::RegularFile(file) => file.name.clone(),
            _ => None,
        });
        let Some(name) = opened else {
            return Self::new(found.mount().map_or(node.mount, |mount| mount.0), node.clone(), &found.path);
        };
        let mount = match found.held.as_ref().and_then(|held| held.mount()) {
            Some(mount) => mount.again(),
            None => mount::hold(name.mount, false)?,
        };
        Self::held(name, node.clone(), mount)
    }

    /// The physical absolute pathname as of the last rename.
    pub fn path(&self) -> Result<Vec<u8>, Errno> {
        self.name.text()
    }

    /// A read-only open of the file, as a walk through the link gives it.
    pub(crate) fn opened(&self) -> Result<crate::ipc::fd::FileDescriptor, Errno> {
        crate::syscall::fs::prepare_open_descriptor(
            super::file::OpenFile::new(self.node.filesystem.clone(), self.node.clone()),
            Some(self.name.clone()),
            None,
            0,
            Some(self.mount.again()),
        )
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
    let program = Program::find(path.as_ref())?;
    // Named before its own and its interpreter's bytes are read, which can take
    // long: a rename from here on moves the name.
    let exe = Executable::resolved(&program.resolved, &program.node)?;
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
struct Program {
    resolved: Resolved<Vec<u8>>,
    fs: Arc<dyn FileSystem>,
    node: Arc<VNode>,
}

#[cfg(not(test))]
impl Program {
    fn find(path: &[u8]) -> Result<Self, Errno> {
        trace(b'1');
        let resolved = crate::fs::namei::resolve_bytes(path, true).map_err(|errno| {
            trace(b'!');
            Errno(errno as i32)
        })?;
        match resolved.target {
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
        Ok(Self { resolved, fs, node })
    }
}

#[cfg(not(test))]
fn with_image<T>(
    Program { resolved, fs, node }: Program,
    cred: &Credentials,
    killed: impl Fn() -> bool,
    require_read: bool,
    consume: impl for<'s> FnOnce(
        u64,
        &mut dyn FnMut(u64, &mut [u8]) -> Result<(), Errno>,
        Option<crate::exec_elf::Source<'s>>,
    ) -> Result<T, Errno>,
) -> Result<(T, ExecIdentity), Errno> {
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
    crate::profile::note_name(node.mount, node.ino, &resolved.path);
    // Retain mutation exclusion, then block new mmap bindings on this VNode.
    // Existing bindings retain their authority, checked before copying below.
    // The page-map lock is not held across I/O.
    // The same transfer serves exec's reads through the image's cache.
    let transfer = fs.mapping_io(&node)?;
    let _bindings = node.map.block_mapping_bindings().map_err(Errno)?;
    let flags = resolved.exec_flags(cred.space).ok_or(Errno(crate::syscall::errno::ENOENT))?;
    let source = crate::exec_elf::Source { node: &node, file: &*transfer };
    let (image, identity) = read_image(fs.as_ref(), &node, flags, cred, killed, require_read,
        |size, read| consume(size, read, Some(source)))?;
    drop(_bindings);
    drop(transfer);
    Ok((image, identity))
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
    if node.map.may_change_exec_image() {
        execution.mode &= !0o6000;
    }
    let identity = cred.may_exec_acl(execution, acl.as_ref(), flags).map_err(|errno| {
        trace(b'$');
        Errno(errno)
    })?;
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
