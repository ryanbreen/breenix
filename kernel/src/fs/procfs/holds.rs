//! Per-process entries. Check the same process row that supplies the snapshot.
//! No filesystem call or sleeping cursor lock while PROCESS_MANAGER is held.
use super::{pid_path, text::Text, Hold};
use crate::fs::errno::Errno;
use crate::fs::namei::{self, Mount, WorkingDir};
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::fs::vfs::{exec::Executable, mount, mount_ops, names, path_cache};
use crate::process::pid_ns::PidNs;
use crate::process::user_ns::{MapOf, Over, UserNs};
use crate::process::{namespace, namespaces, privilege, process::Process, ProcessId};
use crate::syscall::errno::{ENAMETOOLONG, ENOENT, ENOTDIR};
use crate::syscall::{fs::regular_file, held_open::PathOnly, namespace::NamespaceFile};
use alloc::{string::String, vec::Vec};
use core::fmt::{self, Write};
pub(crate) type HeldFd = FileDescriptor;

pub(crate) fn rendered(args: fmt::Arguments<'_>) -> Result<Vec<u8>, u64> {
    super::text::render(args).map(String::into_bytes).map_err(|_| 12)
}

fn inspect<T>(pid: u64, f: impl FnOnce(&Process) -> Result<T, u64>) -> Result<T, u64> {
    with_manager(pid, |_, p| f(p))
}
fn with_manager<T>(
    pid: u64,
    f: impl FnOnce(&crate::process::manager::ProcessManager, &Process) -> Result<T, u64>,
) -> Result<T, u64> {
    let guard = crate::process::manager();
    let manager = guard.as_ref().ok_or(2u64)?;
    let id = ProcessId::new(pid);
    let p = manager.get_process(id).filter(|p| !p.is_terminated()).ok_or(2u64)?;
    if !privilege::may_look(manager, id) {
        return Err(13);
    }
    f(manager, p)
}

/// Which map `h` is.
fn map_of(h: Hold) -> Option<MapOf> {
    match h {
        Hold::UidMap => Some(MapOf::Users),
        Hold::GidMap => Some(MapOf::Groups),
        Hold::ProjidMap => Some(MapOf::Projects),
        _ => None,
    }
}

fn user_ns_of(pid: u64) -> Result<UserNs, u64> {
    let guard = crate::process::manager();
    let process = guard.as_ref().and_then(|manager| manager.get_process(ProcessId::new(pid)));
    Ok(process.filter(|process| !process.is_terminated()).ok_or(2u64)?.cred.user_ns.clone())
}

/// Whether `cred` may open `entry` for writing: `setgroups` takes CAP_SYS_ADMIN over the
/// namespace then too, as on Linux.
pub(crate) fn may_open_to_write(entry: super::ProcEntryType, cred: &crate::fs::permissions::Credentials) -> Result<(), u64> {
    let super::ProcEntryType::Holds(pid, Hold::Setgroups) = entry else { return Ok(()) };
    let of = user_ns_of(pid)?;
    if cred.has(crate::process::capability::SYS_ADMIN, Over::Owner(&of)) { Ok(()) } else { Err(13) }
}

/// write(2) of `text` at `position` to a file that `Hold::of_user_ns`, which `opener`
/// opened. A map is written whole and once, by `UserNs::write_map`'s rules.
pub(crate) fn write_user_ns(
    pid: u64, h: Hold, position: usize, text: &[u8], opener: &crate::fs::permissions::Credentials,
) -> Result<(), u64> {
    use crate::syscall::errno::{EINVAL, EPERM};
    // One write at a time.
    static WRITING: crate::irq_safe_mutex::IrqSafeMutex<()> = crate::irq_safe_mutex::IrqSafeMutex::new(());
    let writer = crate::fs::permissions::Credentials::current(false)?;
    let of = user_ns_of(pid)?;
    if position != 0 {
        return Err(EINVAL as u64);
    }
    let _one = WRITING.lock();
    let written = match map_of(h) {
        Some(which) => of.write_map(which, text, &writer.writer(), &opener.writer()),
        None => {
            let admin = |who: &crate::fs::permissions::Credentials| who.has(crate::process::capability::SYS_ADMIN, Over::Owner(&of));
            if admin(&writer) && admin(opener) { of.write_setgroups(text) } else { Err(EPERM) }
        }
    };
    written.map_err(|errno| errno as u64)
}

fn parse(path: &str) -> Option<(u64, Hold)> {
    let (id, pid_path::Entry::Holds(h)) = pid_path::parse(path)? else {
        return None;
    };
    Some((number(id)?, h))
}

fn number(id: pid_path::Pid) -> Option<u64> {
    match id {
        pid_path::Pid::Caller => super::current_pid(),
        pid_path::Pid::Number(n) => Some(n),
    }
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

/// The file a process runs (proc_pid_exe(5)): ENOENT once the process has
/// exited or when its program is in no file, and EACCES unless the caller may
/// inspect the process.
pub(super) fn program(pid: u64) -> Result<alloc::sync::Arc<Executable>, u64> {
    inspect(pid, |p| p.exe.clone().ok_or(2))
}

/// The object a magic link names: an open descriptor, the program of a process
/// the caller may inspect, or a namespace of one.
pub(crate) fn follow_fd(path: &str) -> Option<Result<HeldFd, u64>> {
    if let (id, pid_path::Entry::Exe) = pid_path::parse(path)? {
        return Some(program(number(id)?).and_then(|exe| exe.opened().map_err(u64::from)));
    }
    match parse(path)? {
        (pid, Hold::Link(n)) => Some(descriptor(pid, n)),
        (pid, Hold::NsLink(link)) => {
            Some(namespace_of(pid, link).and_then(|namespace| NamespaceFile::opened(namespace, 0)))
        }
        _ => None,
    }
}

fn namespace_of(pid: u64, link: namespace::Link) -> Result<namespaces::Namespace, u64> {
    inspect(pid, |p| p.namespace(link))
}

/// namespaces(7): the type and inode number a namespace link shows.
fn namespace_text(namespace: &namespaces::Namespace) -> Result<Vec<u8>, u64> {
    rendered(format_args!("{namespace:?}"))
}

/// The namespace file a bind mount shows, open.
pub(crate) fn mounted_object(object: &dyn mount::Pinned) -> Result<HeldFd, u64> {
    let file = object.as_any().downcast_ref::<NamespaceFile>().ok_or(22u64)?;
    NamespaceFile::opened(file.0.clone(), 0)
}

/// The directory `/proc/<pid>/root` or `/proc/<pid>/cwd` names, with its
/// process's mount namespace: a walk enters the directory itself, which a
/// pathname from the caller's root need not name.
pub(crate) fn follow_dir(path: &str) -> Option<Result<(WorkingDir, usize), u64>> {
    let (id, entry) = pid_path::parse(path)?;
    let root = match entry {
        pid_path::Entry::Holds(Hold::Root) => true,
        pid_path::Entry::Holds(Hold::Cwd) => false,
        _ => return None,
    };
    // A refusal is `target`'s to report.
    let held = inspect(number(id)?, |p| {
        Ok((if root { p.cwd.root_dir() } else { p.cwd.get() }, p.namespaces.space()))
    });
    held.ok().map(Ok)
}

pub(crate) fn held_node(fd: &HeldFd) -> Option<(usize, alloc::sync::Arc<crate::fs::vfs::VNode>)> {
    if let Some((node, name)) = regular_file(fd) {
        return Some((name.map_or(node.mount, |name| name.mount), node.clone()));
    }
    match &fd.kind {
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
    /// file: proc_pid_fd(5). ENAMETOOLONG for one that no program could be given.
    pub(crate) fn shown(&self) -> Result<Vec<u8>, u64> {
        self.pathname(true, Err(ENAMETOOLONG as u64))
    }

    /// `shown` for a list, as of proc_pid_maps(5), which has a line for the file all the same.
    pub(crate) fn listed(&self) -> Result<Vec<u8>, u64> {
        self.pathname(true, Ok(()))
    }

    /// The pathname from the top of the mount namespace, as `listed` has one that is too long.
    pub(crate) fn whole(&self) -> Result<Vec<u8>, Errno> {
        self.pathname(false, Ok(())).map_err(|errno| Errno(errno as i32))
    }

    /// `long` is the answer for a pathname that is too long, unless its last name will do.
    fn pathname(&self, shown: bool, long: Result<(), u64>) -> Result<Vec<u8>, u64> {
        let (parent, name) = self.place()?;
        let mounted = || !name.contains(&b'/') && mount::root_inode(self.mount) == Some(self.ino);
        let mut tries = 0;
        let path = loop {
            if parent == 0 && !mounted() {
                break Err(ENOENT as u64);
            }
            match namei::file_path(self.mount, parent, &name, shown) {
                // A rename above it can hide a name for a moment.
                Err(errno) if errno == ENOENT as u64 && tries < 16 => tries += 1,
                path => break path,
            }
        };
        let mut path = match path {
            Err(errno) if errno == ENAMETOOLONG as u64 => long.and_then(|()| Ok(names::unreachable(&name)?))?,
            Err(errno) if errno == ENOENT as u64 => names::unreachable(&name)?,
            path => path?,
        };
        if shown && self.deleted(parent, &name) {
            path.try_reserve_exact(10).map_err(|_| 12u64)?;
            path.extend_from_slice(b" (deleted)");
        }
        Ok(path)
    }

    fn deleted(&self, parent: u64, name: &[u8]) -> bool {
        let Ok(fs) = mount::filesystem(self.mount) else { return false };
        match fs.getattr(self.ino) {
            Ok(attrs) if attrs.nlink == 0 => true,
            // Another hard link can outlive this name.
            Ok(_) if name.contains(&b'/') => true,
            Ok(_) if parent != 0 => match fs.open(parent).and_then(|dir| path_cache::lookup_attrs(&dir, name)) {
                Ok(found) => found.is_none_or(|found| found.ino != self.ino),
                Err(error) => matches!(error.0, ENOENT | ENOTDIR),
            },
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
        Hold::NsLink(link) => namespace_text(&namespace_of(pid, link)?),
        _ => Err(22),
    }
}

pub(crate) fn fd_target(fd: HeldFd) -> Result<Vec<u8>, u64> {
    use FdKind::*;
    if let Some(held) = PathOnly::held(&fd.kind) {
        return fd_target(held.try_snapshot().map_err(|e| e as u64)?);
    }
    if let Some(namespace) = NamespaceFile::of(&fd.kind) {
        return namespace_text(namespace);
    }
    if let Some((_, name)) = regular_file(&fd) {
        return name.ok_or(2u64)?.shown();
    }
    let name = match &fd.kind {
        RegularFile(_) => return Err(2),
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
        FifoRead(path, ..) | FifoWrite(path, ..) | FifoReadWrite(path, ..) => path,
        // By the numbers of its own mount, as every folder of /proc.
        ProcfsDirectory { .. } => return namei::shown_dir(&crate::syscall::metadata::directory_of(fd)?),
        DevfsDirectory => "/dev",
        DevptsDirectory => "/dev/pts",
        PtyMaster(_) => "/dev/ptmx",
        PtySlave(_) => "/dev/tty",
        Epoll(_) => "anon_inode:[eventpoll]",
        ProcfsFile(_) => "anon_inode:[proc]",
        Ipc(object) => {
            if let Some(disk) = object.as_any().downcast_ref::<crate::fs::devfs::disk_file::DiskFile>() {
                return rendered(format_args!("/dev/{}", disk.device_type().name()));
            }
            if let Some(name) = object.as_any().downcast_ref::<crate::ipc::shmem::ShmFile>().and_then(|file| file.memfd_name()) {
                return memfd_link(name);
            }
            object.link_text()
        }
    };
    rendered(format_args!("{name}"))
}

/// What /proc shows for the memfd `name` (memfd_create(2)).
pub(crate) fn memfd_link(name: &[u8]) -> Result<Vec<u8>, u64> {
    joined(&[b"/memfd:", name, b" (deleted)"])
}

fn joined(parts: &[&[u8]]) -> Result<Vec<u8>, u64> {
    let mut text = Vec::new();
    text.try_reserve_exact(parts.iter().map(|part| part.len()).sum()).map_err(|_| 12u64)?;
    parts.iter().for_each(|part| text.extend_from_slice(part));
    Ok(text)
}

// proc_pid_fdinfo(5). O_CLOEXEC is a descriptor bit, not a status flag.
fn info(fd: HeldFd, pids: &PidNs) -> Result<Vec<u8>, u64> {
    use crate::ipc::fd::{flags::FD_CLOEXEC, status_flags::O_CLOEXEC};
    use FdKind::*;
    let flags = fd.status_flags()
        | if fd.flags & FD_CLOEXEC != 0 {
            O_CLOEXEC
        } else {
            0
        };
    let cookie = fd.open_description().stream_cursor.load(core::sync::atomic::Ordering::Acquire);
    let own = match &fd.kind {
        Ipc(object) => Some(object.clone()),
        _ => None,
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
        ProcfsFile(f) => (f.position() as u64, 0, f.inode),
        ProcfsDirectory { inode, .. } => (cookie, 0, inode),
        DevfsDirectory | DevptsDirectory => fd.namespace_node.map_or((cookie, 0, 0), |n| (cookie, n.mount, n.ino)),
        _ => match NamespaceFile::of(&fd.kind) {
            Some(namespace) => (0, 0, namespace.inode()),
            // A node has the mount that its file system began with, and a bind is another.
            None => {
                let mount = fd.mount().map(|held| held.id());
                fd.namespace_node.map_or((0, 0, 0), |n| (0, mount.unwrap_or(n.mount), n.ino))
            }
        },
    };
    rendered(format_args!("pos:\t{pos}\nflags:\t0{flags:o}\nmnt_id:\t{mount}\nino:\t{ino}\n{}", OwnLines(own, pids)))
}

/// The lines of fdinfo that only this kind of object has.
struct OwnLines<'a>(Option<alloc::sync::Arc<dyn crate::ipc::object::IpcFile>>, &'a PidNs);

impl core::fmt::Display for OwnLines<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let Some(object) = &self.0 else { return Ok(()) };
        match object.as_any().downcast_ref::<crate::syscall::pidfd::PidFd>() {
            Some(pidfd) => pidfd.describe(self.1, f),
            None => object.describe(f),
        }
    }
}

/// `/proc/mounts`: the caller's (proc_pid_mounts(5)).
pub(super) fn own_mounts() -> Result<Vec<u8>, u64> {
    match super::current_pid() {
        Some(pid) => read(pid, Hold::Mounts, &PidNs::FIRST),
        None => mount::mounts_text(mount::INITIAL, b"/").map_err(|e| e.0 as u64),
    }
}

/// `length` bytes of the memory of `p` from `at` on, as far as they are there.
fn own_bytes(p: &Process, at: u64, length: u64) -> Result<Vec<u8>, u64> {
    let mut data = Vec::new();
    data.try_reserve_exact(length as usize).map_err(|_| 12u64)?;
    let tables = p.address_space.as_ref().ok_or(2u64)?.tables();
    tables.table.as_ref().ok_or(2u64)?.read_user_bytes(at, length, &mut data);
    Ok(data)
}

pub(super) fn read(pid: u64, h: Hold, pids: &PidNs) -> Result<Vec<u8>, u64> {
    let id = ProcessId::new(pid);
    match h {
        Hold::Info(n) => info(descriptor(pid, n)?, pids),
        // By the reader's own user namespace (user_namespaces(7)).
        Hold::UidMap | Hold::GidMap | Hold::ProjidMap | Hold::Setgroups => {
            let reader = namespaces::user_ns();
            let of = user_ns_of(pid)?;
            let Some(which) = map_of(h) else { return rendered(format_args!("{}", of.setgroups_text())) };
            let mut out = Text::default();
            of.map_text(which, &reader, &mut out).map_err(|_| 12u64)?;
            Ok(out.finish().into_bytes())
        }
        // proc_pid_environ(5). Read the initial string interval after argv.
        Hold::Environ => inspect(pid, |p| {
            p.cmdline_area.map_or(Ok(Vec::new()), |area| own_bytes(p, area.strings + area.args, area.env))
        }),
        // proc_pid_auxv(5): the vector as exec left it on the stack, with its AT_NULL.
        Hold::Auxv => inspect(pid, |p| {
            let Some(area) = p.cmdline_area else { return Ok(Vec::new()) };
            let mut data = own_bytes(p, area.auxv, area.strings - area.auxv)?;
            let pairs = data.chunks_exact(16).position(|pair| pair[..8] == [0; 8]).map_or(0, |last| last + 1);
            data.truncate(16 * pairs);
            Ok(data)
        }),
        // An open of it is `super::memory`'s.
        Hold::Mem => Err(5),
        // proc_pid_io(5). No delayed-write cancellation accounting.
        Hold::Io => with_manager(pid, |manager, p| {
            let [r, w, sr, sw, rb, wb] = crate::task::usage::group(manager, &p.cpu).io;
            rendered(format_args!("rchar: {r}\nwchar: {w}\nsyscr: {sr}\nsyscw: {sw}\nread_bytes: {rb}\nwrite_bytes: {wb}\ncancelled_write_bytes: 0\n"))
        }),
        Hold::Maps | Hold::Smaps => {
            let (space, exe) = inspect(pid, |p| {
                Ok((p.address_space.clone().ok_or(2u64)?, p.exe.clone()))
            })?;
            let label = exe.map(|exe| exe.listed()).transpose()?.unwrap_or_default();
            super::maps::report(&space, &label, h == Hold::Smaps)
        }
        // proc_pid_mountinfo(5), proc_pid_mounts(5): the mounts of the
        // process's mount namespace, as named from its root.
        Hold::Mountinfo | Hold::Mounts => {
            let (root, space) = {
                let guard = crate::process::manager();
                let process = guard.as_ref().and_then(|m| m.get_process(id));
                let process = process.filter(|p| !p.is_terminated()).ok_or(2u64)?;
                (process.cwd.root_dir(), process.namespaces.space())
            };
            let (space, root) = namei::placed(&root, space)?;
            let text = if h == Hold::Mounts { mount::mounts_text(space, &root) } else { mount_ops::info(space, &root) };
            text.map_err(|e| e.0 as u64)
        }
        // proc_pid_statm(5), in pages. lib and dt are obsolete.
        Hold::Statm => {
            let space = crate::memory::address_space::space_of(pid).ok_or(2u64)?;
            let m = crate::memory::address_space::MemorySnapshot::of(&space);
            let mapping = space.read();
            let data = mapping.image_data_size
                + m.heap
                + m.stack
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
        #[cfg(target_arch = "aarch64")]
        Hold::Syscall => {
            // The registers are read in the hold that allowed it: a target that
            // turns private afterward has shown what it held before. The scheduler
            // ranks above the process manager, so its lock is only tried here.
            let seen = loop {
                let tried = inspect(pid, |p| {
                    let thread = p.main_thread.as_ref().ok_or(2u64)?;
                    Ok(crate::task::scheduler::try_blocked_at(thread.id()))
                })?;
                match tried {
                    Some(seen) => break seen,
                    None => core::hint::spin_loop(),
                }
            };
            match seen {
                None => rendered(format_args!("running\n")),
                Some((None, sp, pc)) => rendered(format_args!("-1 {sp:#x} {pc:#x}\n")),
                Some((Some([number, a, b, c, d, e, f]), sp, pc)) => rendered(format_args!(
                    "{number} {a:#x} {b:#x} {c:#x} {d:#x} {e:#x} {f:#x} {sp:#x} {pc:#x}\n"
                )),
            }
        }
        Hold::Comm | Hold::Limits => {
            let limits = {
                let guard = crate::process::manager();
                let p = guard.as_ref().and_then(|m| m.get_process(id)).ok_or(2u64)?;
                if h == Hold::Comm {
                    return super::comm_line(&p.comm).map_err(|_| 12);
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
