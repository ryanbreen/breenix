//! Per-process entries. Check the same process row that supplies the snapshot.
//! No filesystem call or sleeping cursor lock while PROCESS_MANAGER is held.
use super::{pid_path, text::Text, Hold};
use crate::fs::namei::{working_dir_path_bytes, Mount, WorkingDir};
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::process::{privilege, process::Process, ProcessId};
use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::fmt::Write;
pub(crate) type HeldFd = FileDescriptor;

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

pub(crate) fn list_fds(path: &str) -> Option<Result<Vec<String>, u64>> {
    let (pid, Hold::Fd | Hold::FdInfo) = parse(path)? else {
        return None;
    };
    Some(inspect(pid, |p| {
        let mut names = Vec::new();
        names
            .try_reserve_exact(p.fd_table.open_fd_count())
            .map_err(|_| 12u64)?;
        for n in p.fd_table.numbers() {
            names.push(n.to_string());
        }
        Ok(names)
    }))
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

pub(crate) fn follow_fd(path: &str) -> Option<Result<HeldFd, u64>> {
    let (pid, Hold::Link(n)) = parse(path)? else {
        return None;
    };
    Some(descriptor(pid, n))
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

impl crate::ipc::fd::OpenName {
    pub(crate) fn path(&self) -> Result<Vec<u8>, u64> {
        let mut path = working_dir_path_bytes(&WorkingDir::Fs {
            mount: Mount(self.mount),
            dir: self.parent.clone(),
        })?;
        let fs = &self.parent.filesystem;
        let mut deleted = false;
        let renamed;
        let leaf = if fs.lookup(self.parent.ino, &self.leaf).ok() == Some(self.ino) {
            &self.leaf
        } else if fs.getattr(self.ino)?.nlink == 0 {
            deleted = true;
            &self.leaf
        } else {
            renamed = crate::fs::vfs::names::child_name(&self.parent, self.ino)?;
            &renamed
        };
        path.try_reserve(leaf.len() + 11).map_err(|_| 12u64)?;
        if !path.ends_with(b"/") {
            path.push(b'/');
        }
        path.extend_from_slice(leaf);
        if deleted {
            path.extend_from_slice(b" (deleted)");
        }
        Ok(path)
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
        return working_dir_path_bytes(&dir);
    }
    let Hold::Link(n) = h else { return Err(22) };
    use FdKind::*;
    Ok(match descriptor(pid, n)?.kind {
        RegularFile(f) => return f.name.as_ref().ok_or(2u64)?.path(),
        Directory(d) => {
            let dir = {
                let d = d.lock();
                directory(d.namespace_mount, d.open.node.clone())
            };
            return working_dir_path_bytes(&dir);
        }
        PipeRead(p) | PipeWrite(p) => format!("pipe:[{}]", p.lock().inode()),
        Socket(s) => format!("socket:[{}]", s.common.ino()),
        Device(d) => format!("/dev/{}", d.name()),
        StdIo(_) => "/dev/console".into(),
        FifoRead(path, ..)
        | FifoWrite(path, ..)
        | FifoReadWrite(path, ..)
        | ProcfsDirectory { path, .. } => path,
        DevfsDirectory { .. } => "/dev".into(),
        DevptsDirectory { .. } => "/dev/pts".into(),
        PtyMaster(_) => "/dev/ptmx".into(),
        PtySlave(_) => "/dev/tty".into(),
        Epoll(_) => "anon_inode:[eventpoll]".into(),
        ProcfsFile { .. } => "anon_inode:[proc]".into(),
        Ipc(_) => "anon_inode:[ipc]".into(),
    }
    .into_bytes())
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
        _ => fd.namespace_node.map_or((0, 0, 0), |n| (0, n.mount, n.ino)),
    };
    Ok(format!("pos:\t{pos}\nflags:\t0{flags:o}\nmnt_id:\t{mount}\nino:\t{ino}\n").into_bytes())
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
            Ok(format!("rchar: {r}\nwchar: {w}\nsyscr: {sr}\nsyscw: {sw}\nread_bytes: {rb}\nwrite_bytes: {wb}\ncancelled_write_bytes: 0\n").into_bytes())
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
            Ok(format!(
                "{} {} {} {} 0 {} 0\n",
                m.virtual_size.div_ceil(4096),
                m.resident_pages,
                shared,
                m.code.div_ceil(4096),
                data.div_ceil(4096)
            )
            .into_bytes())
        }
        Hold::Comm | Hold::Limits => {
            let limits = {
                let guard = crate::process::manager();
                let p = guard.as_ref().and_then(|m| m.get_process(id)).ok_or(2u64)?;
                if h == Hold::Comm {
                    return Ok(format!("{}\n", pid_path::command_name(&p.name)).into_bytes());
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
    let value = |v| {
        if v == crate::process::limits::INFINITY {
            "unlimited".to_string()
        } else {
            u64::to_string(&v)
        }
    };
    for (i, (name, units)) in ROWS.iter().enumerate() {
        let v = limits.get(i);
        writeln!(
            out,
            "Max {name:<21} {:<20} {:<20} {units}",
            value(v.soft),
            value(v.hard)
        )
        .map_err(|_| 12u64)?;
    }
    Ok(out.finish().into_bytes())
}
