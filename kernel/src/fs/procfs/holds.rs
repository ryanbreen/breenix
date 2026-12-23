//! Per-process entries. Check the same process row that supplies the snapshot.
//! No filesystem call or sleeping cursor lock while PROCESS_MANAGER is held.
use super::{pid_path, text::Text, Hold};
use crate::fs::namei::{self, Mount, WorkingDir};
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::process::{namespace, privilege, process::Process, ProcessId};
use crate::syscall::{held_open::PathOnly, namespace::NamespaceFile};
use alloc::{string::String, vec::Vec};
use core::fmt::{self, Write};
pub(crate) type HeldFd = FileDescriptor;

fn rendered(args: fmt::Arguments<'_>) -> Result<Vec<u8>, u64> {
    super::text::render(args).map(String::into_bytes).map_err(|_| 12)
}

fn inspect<T>(pid: u64, f: impl FnOnce(&Process) -> Result<T, u64>) -> Result<T, u64> {
    with_manager(pid, |_, p| f(p))
}
fn with_manager<T>(
    pid: u64,
    f: impl FnOnce(&crate::process::manager::ProcessManager, &Process) -> Result<T, u64>,
) -> Result<T, u64> {
    let own = super::current_pid() == Some(pid);
    let identity = privilege::current_identity()?;
    let guard = crate::process::manager();
    let p = guard
        .as_ref()
        .and_then(|m| m.get_process(ProcessId::new(pid)))
        .filter(|p| !p.is_terminated())
        .ok_or(2u64)?;
    if !own && !privilege::may_inspect(&identity, &p.cred) {
        return Err(13);
    }
    f(guard.as_ref().ok_or(2u64)?, p)
}

fn parse(path: &str) -> Option<(u64, Hold)> {
    let (id, pid_path::Entry::Holds(h)) = pid_path::parse(path)? else {
        return None;
    };
    Some((
        match id {
            pid_path::Pid::Caller => super::current_pid()?,
            pid_path::Pid::Number(n) => n,
        },
        h,
    ))
}

pub(crate) fn authorize(path: &str) -> Result<(), u64> {
    if let Some((pid, h)) = parse(path) {
        if h.private() {
            inspect(pid, |_| Ok(()))?;
        }
    }
    Ok(())
}

/// The names in a process's `fd`, `fdinfo`, or `ns` directory.
pub(crate) fn list_held(path: &str) -> Option<Result<Vec<String>, u64>> {
    let (pid, hold) = parse(path)?;
    match hold {
        Hold::Fd | Hold::FdInfo => {}
        Hold::Ns => return Some(inspect(pid, |_| list_namespaces())),
        _ => return None,
    }
    Some(inspect(pid, |p| {
        let mut names = Vec::new();
        names
            .try_reserve_exact(p.fd_table.open_fd_count())
            .map_err(|_| 12u64)?;
        for n in p.fd_table.numbers() {
            names.push(super::text::render(format_args!("{n}")).map_err(|_| 12u64)?);
        }
        Ok(names)
    }))
}

fn list_namespaces() -> Result<Vec<String>, u64> {
    let mut names = Vec::new();
    names.try_reserve_exact(namespace::Link::NAMES.len()).map_err(|_| 12u64)?;
    for name in namespace::Link::NAMES {
        names.push(super::text::render(format_args!("{name}")).map_err(|_| 12u64)?);
    }
    Ok(names)
}

fn descriptor(pid: u64, n: i32) -> Result<HeldFd, u64> {
    inspect(pid, |p| {
        p.fd_table
            .get(n)
            .ok_or(2u64)?
            .try_snapshot()
            .map_err(|e| e as u64)
    })
}

/// The object a magic link names: an open descriptor, or a namespace of a
/// process the caller may inspect.
pub(crate) fn follow_fd(path: &str) -> Option<Result<HeldFd, u64>> {
    match parse(path)? {
        (pid, Hold::Link(n)) => Some(descriptor(pid, n)),
        (pid, Hold::NsLink(link)) => {
            Some(inspect(pid, |_| Ok(())).and_then(|()| NamespaceFile::opened(link.kind(), 0)))
        }
        _ => None,
    }
}

/// namespaces(7): the type and inode number a namespace link shows.
fn namespace_text(kind: namespace::Kind) -> Result<Vec<u8>, u64> {
    rendered(format_args!("{}:[{}]", kind.name(), kind.inode()))
}

pub(crate) fn held_node(fd: &HeldFd) -> Option<(usize, alloc::sync::Arc<crate::fs::vfs::VNode>)> {
    match &fd.kind {
        FdKind::RegularFile(file) => Some((
            file.name.as_ref().map_or(file.mount_id, |name| name.mount),
            file.open.node.clone(),
        )),
        FdKind::Directory(d) => {
            let dir = d.lock();
            Some((dir.namespace_mount, dir.open.node.clone()))
        }
        _ => None,
    }
}

fn directory(mount: usize, dir: alloc::sync::Arc<crate::fs::vfs::VNode>) -> WorkingDir {
    WorkingDir::Fs {
        mount: Mount(mount),
        dir,
    }
}

impl crate::fs::vfs::held_names::HeldName {
    /// The current pathname, with " (deleted)" once it no longer names the
    /// file: proc_pid_fd(5), proc_pid_maps(5).
    pub(crate) fn shown(&self) -> Result<Vec<u8>, u64> {
        let (mut path, inside) = namei::shown_path(self.text()?);
        if self.deleted(&path, inside) {
            path.try_reserve_exact(10).map_err(|_| 12u64)?;
            path.extend_from_slice(b" (deleted)");
        }
        Ok(path)
    }

    fn deleted(&self, path: &[u8], inside: bool) -> bool {
        let attrs = crate::fs::vfs::mount::filesystem(self.mount).and_then(|fs| fs.getattr(self.ino));
        match attrs {
            Ok(attrs) if attrs.nlink == 0 => true,
            // Another hard link can outlive this name.
            Ok(_) if inside => {
                let cred = crate::fs::permissions::Credentials::kernel();
                match namei::resolve_attrs_from(path, false, None, &cred) {
                    Ok(found) => !matches!(found.target, namei::Target::Inode { mount, ino, .. }
                        if mount.0 == self.mount && ino == self.ino),
                    Err(error) => matches!(error, 2 | 20), // ENOENT, ENOTDIR
                }
            }
            _ => false,
        }
    }
}

// proc_pid_cwd(5), proc_pid_root(5), proc_pid_fd(5). Display only.
pub(super) fn target(pid: u64, h: Hold) -> Result<Vec<u8>, u64> {
    if matches!(h, Hold::Cwd | Hold::Root) {
        let dir = inspect(pid, |p| {
            Ok(if h == Hold::Cwd {
                p.cwd.get()
            } else {
                p.cwd.root_dir()
            })
        })?;
        return namei::shown_dir(&dir);
    }
    match h {
        Hold::Link(n) => fd_target(descriptor(pid, n)?),
        Hold::NsLink(link) => {
            inspect(pid, |_| Ok(()))?;
            namespace_text(link.kind())
        }
        _ => Err(22),
    }
}

fn fd_target(fd: HeldFd) -> Result<Vec<u8>, u64> {
    use FdKind::*;
    if let Some(held) = PathOnly::held(&fd.kind) {
        return fd_target(held.try_snapshot().map_err(|e| e as u64)?);
    }
    if let Some(kind) = NamespaceFile::of(&fd.kind) {
        return namespace_text(kind);
    }
    let name = match &fd.kind {
        RegularFile(f) => return f.name.as_ref().ok_or(2u64)?.shown(),
        Directory(d) => {
            let dir = {
                let d = d.lock();
                directory(d.namespace_mount, d.open.node.clone())
            };
            return namei::shown_dir(&dir);
        }
        PipeRead(p) | PipeWrite(p) => {
            let inode = p.lock().inode();
            return rendered(format_args!("pipe:[{inode}]"));
        }
        Socket(s) => return rendered(format_args!("socket:[{}]", s.common.ino())),
        Device(d) => return rendered(format_args!("/dev/{}", d.name())),
        StdIo(_) => "/dev/console",
        FifoRead(path, ..)
        | FifoWrite(path, ..)
        | FifoReadWrite(path, ..)
        | ProcfsDirectory { path, .. } => path,
        DevfsDirectory { .. } => "/dev",
        DevptsDirectory { .. } => "/dev/pts",
        PtyMaster(_) => "/dev/ptmx",
        PtySlave(_) => "/dev/tty",
        Epoll(_) => "anon_inode:[eventpoll]",
        ProcfsFile { .. } => "anon_inode:[proc]",
        Ipc(object) => {
            if let Some(disk) = object.as_any().downcast_ref::<crate::fs::devfs::disk_file::DiskFile>() {
                return rendered(format_args!("/dev/{}", disk.device_type().name()));
            }
            "anon_inode:[ipc]"
        }
    };
    rendered(format_args!("{name}"))
}

// proc_pid_fdinfo(5). O_CLOEXEC is a descriptor bit, not a status flag.
fn info(fd: HeldFd) -> Result<Vec<u8>, u64> {
    use crate::ipc::fd::{flags::FD_CLOEXEC, status_flags::O_CLOEXEC};
    use FdKind::*;
    let flags = fd.status_flags()
        | if fd.flags & FD_CLOEXEC != 0 {
            O_CLOEXEC
        } else {
            0
        };
    let (pos, mount, ino) = match fd.kind {
        RegularFile(f) => (
            *f.position.enter()?,
            f.name.as_ref().map_or(f.mount_id, |n| n.mount),
            f.inode_num,
        ),
        Directory(d) => {
            let d = d.lock();
            (d.position, d.namespace_mount, d.inode_num)
        }
        PipeRead(p) | PipeWrite(p) => (0, 0, p.lock().inode()),
        Socket(s) => (0, 0, s.common.ino()),
        ProcfsFile {
            position, inode, ..
        } => (position as u64, 0, inode),
        ProcfsDirectory {
            position, inode, ..
        } => (position, 0, inode),
        _ => match NamespaceFile::of(&fd.kind) {
            Some(kind) => (0, 0, kind.inode()),
            None => fd.namespace_node.map_or((0, 0, 0), |n| (0, n.mount, n.ino)),
        },
    };
    rendered(format_args!("pos:\t{pos}\nflags:\t0{flags:o}\nmnt_id:\t{mount}\nino:\t{ino}\n"))
}

pub(super) fn read(pid: u64, h: Hold) -> Result<Vec<u8>, u64> {
    let id = ProcessId::new(pid);
    match h {
        Hold::Info(n) => info(descriptor(pid, n)?),
        // proc_pid_environ(5). Read the initial string interval after argv.
        Hold::Environ => inspect(pid, |p| {
            let mut data = Vec::new();
            if let Some((addr, args, len)) = p.cmdline_area {
                data.try_reserve_exact(len as usize).map_err(|_| 12u64)?;
                let space = p.address_space.as_ref().ok_or(2u64)?;
                let tables = space.tables();
                tables
                    .table
                    .as_ref()
                    .ok_or(2u64)?
                    .read_user_bytes(addr + args, len, &mut data);
            }
            Ok(data)
        }),
        // proc_pid_io(5). No delayed-write cancellation accounting.
        Hold::Io => with_manager(pid, |manager, p| {
            let [r, w, sr, sw, rb, wb] = crate::task::usage::group(manager, &p.cpu).io;
            rendered(format_args!("rchar: {r}\nwchar: {w}\nsyscr: {sr}\nsyscw: {sw}\nread_bytes: {rb}\nwrite_bytes: {wb}\ncancelled_write_bytes: 0\n"))
        }),
        Hold::Maps | Hold::Smaps => {
            let (space, path) = inspect(pid, |p| {
                Ok((p.address_space.clone().ok_or(2u64)?, p.exe_path.clone()))
            })?;
            super::maps::report(
                &space,
                path.as_deref().map(Vec::as_slice).unwrap_or_default(),
                h == Hold::Smaps,
            )
        }
        // proc_pid_mountinfo(5): the mounts as named from the process's root.
        Hold::Mountinfo => {
            let root = {
                let guard = crate::process::manager();
                let process = guard.as_ref().and_then(|m| m.get_process(id));
                process.filter(|p| !p.is_terminated()).ok_or(2u64)?.cwd.root_dir()
            };
            crate::fs::vfs::mount_ops::info(&namei::physical_path(&root)?).map_err(|e| e.0 as u64)
        }
        // proc_pid_statm(5), in pages. lib and dt are obsolete.
        Hold::Statm => {
            let space = crate::memory::address_space::space_of(pid).ok_or(2u64)?;
            let m = crate::memory::address_space::MemorySnapshot::of(&space);
            let mapping = space.read();
            let data = mapping.image_data_size
                + m.heap as u64
                + m.stack as u64
                + mapping
                    .vmas
                    .iter()
                    .filter(|v| v.prot.bits() & 2 != 0)
                    .map(|v| v.size())
                    .sum::<u64>();
            let shared = super::maps::file_pages(&mapping, &space);
            rendered(format_args!(
                "{} {} {} {} 0 {} 0\n",
                m.virtual_size.div_ceil(4096),
                m.resident_pages,
                shared,
                m.code.div_ceil(4096),
                data.div_ceil(4096)
            ))
        }
        // proc_pid_personality(5): the execution domain, in hexadecimal.
        Hold::Personality => inspect(pid, |p| rendered(format_args!("{:08x}\n", p.persona))),
        Hold::Comm | Hold::Limits => {
            let limits = {
                let guard = crate::process::manager();
                let p = guard.as_ref().and_then(|m| m.get_process(id)).ok_or(2u64)?;
                if h == Hold::Comm {
                    return rendered(format_args!("{}\n", pid_path::command_name(&p.name)));
                }
                p.limits.clone()
            };
            limit_rows(&limits)
        }
        _ => Err(40),
    }
}

// proc_pid_limits(5), getrlimit(2) and libc RLIMIT_* order.
fn limit_rows(limits: &crate::process::limits::Limits) -> Result<Vec<u8>, u64> {
    const ROWS: [(&str, &str); crate::process::limits::COUNT] = [
        ("CPU time", "seconds"),
        ("file size", "bytes"),
        ("data size", "bytes"),
        ("stack size", "bytes"),
        ("core file size", "bytes"),
        ("resident set", "bytes"),
        ("processes", "processes"),
        ("open files", "files"),
        ("locked memory", "bytes"),
        ("address space", "bytes"),
        ("file locks", "locks"),
        ("pending signals", "signals"),
        ("msgqueue size", "bytes"),
        ("nice priority", ""),
        ("realtime priority", ""),
        ("realtime timeout", "us"),
    ];
    let mut out = Text::with_capacity(1400).map_err(|_| 12u64)?;
    writeln!(
        out,
        "{:<25} {:<20} {:<20} Units",
        "Limit", "Soft Limit", "Hard Limit"
    )
    .map_err(|_| 12u64)?;
    struct Value(u64);
    impl fmt::Display for Value {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            if self.0 == crate::process::limits::INFINITY {
                f.pad("unlimited")
            } else {
                fmt::Display::fmt(&self.0, f)
            }
        }
    }
    for (i, (name, units)) in ROWS.iter().enumerate() {
        let v = limits.get(i);
        writeln!(
            out,
            "Max {name:<21} {:<20} {:<20} {units}",
            Value(v.soft),
            Value(v.hard)
        )
        .map_err(|_| 12u64)?;
    }
    Ok(out.finish().into_bytes())
}
