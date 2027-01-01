//! Synthetic nodes can be inspected even when generating their contents
//! would fail, block or consume a reserved diagnostic buffer.
use super::{fill_device_stat, fill_pty_slave_stat, stat_since_boot, Stat, S_IFDIR, S_IFLNK, S_IFREG};
use crate::fs::vfs::mount::{DEVFS_DEVICE, DEVPTS_DEVICE, PROCFS_DEVICE};
use crate::fs::{devfs, devptsfs, procfs};
use crate::syscall::errno::ENOENT;
use crate::ipc::{mqueue, shmem, object::IpcFile};

/// Hold replaceable objects across unlink or PTY number reuse. The remaining
/// synthetic names are stable (including process IDs, which are not reused).
pub(super) enum SyntheticNode {
    Named,
    Shared(shmem::ShmFile),
    Queue(mqueue::MqFile),
    Slave(alloc::sync::Arc<crate::tty::pty::PtyPair>),
}

impl SyntheticNode {
    pub(super) fn current_stat(&self, path: &str) -> Result<Stat, u64> {
        let mut st = stat_since_boot();
        match self {
            Self::Named => return stat(path),
            Self::Shared(file) => file.fill_stat(&mut st),
            Self::Queue(file) => mqueue::dev::fill_queue_stat(file, &mut st),
            Self::Slave(pair) => fill_pty_slave_stat(&mut st, pair),
        }
        Ok(st)
    }
}

pub(super) fn stat(path: &str) -> Result<Stat, u64> {
    lookup(path).map(|(st, _)| st)
}

pub(super) fn lookup(path: &str) -> Result<(Stat, SyntheticNode), u64> {
    let mut st = stat_since_boot();
    if let Some(result) = crate::ipc::mqueue::dev::stat_path(path, &mut st) {
        return result.map(|file| (st, file.map_or(SyntheticNode::Named, SyntheticNode::Queue)));
    }
    if let Some(result) = crate::ipc::shmem::stat_path(path, &mut st) {
        return result.map(|file| (st, file.map_or(SyntheticNode::Named, SyntheticNode::Shared)));
    }
    if let Some(folder) = devfs::entries::folder(path) {
        st.st_dev = DEVFS_DEVICE;
        st.st_ino = folder.ino;
        st.st_mode = devfs::entries::FOLDER_MODE;
        st.st_nlink = 2;
        return Ok((st, SyntheticNode::Named));
    }
    match path {
        "/dev" | "/dev/pts" => {
            st.st_dev = if path == "/dev/pts" { DEVPTS_DEVICE } else { DEVFS_DEVICE };
            st.st_ino = 1;
            st.st_mode = S_IFDIR | 0o755;
            st.st_nlink = 2;
        }
        _ if path.starts_with("/dev/pts/") => {
            let pair = devptsfs::lookup(&path[9..]).and_then(crate::tty::pty::get)
                .ok_or(ENOENT as u64)?;
            fill_pty_slave_stat(&mut st, &pair);
            return Ok((st, SyntheticNode::Slave(pair)));
        }
        _ if path == "/dev/bus" || path.starts_with("/dev/bus/") => match procfs::bus::lookup(path) {
            Some(procfs::bus::Node::Descriptors(address)) => crate::drivers::usbfs::fill_stat(&mut st, address),
            _ => fill_proc(&mut st, path)?,
        },
        _ if path == "/sys" || path.starts_with("/sys/") => {
            let node = procfs::sysfs::lookup(path).ok_or(ENOENT as u64)?;
            st.st_dev = procfs::sysfs::DEVICE;
            st.st_ino = node.inode();
            st.st_mode = node.mode();
            st.st_nlink = if node.directory() { 2 } else { 1 };
            if st.st_mode & super::S_IFMT == S_IFREG {
                st.st_size = procfs::ProcEntryType::Sysfs(node).size().unwrap_or(0) as i64;
            }
        }
        _ if path.starts_with("/dev/") => {
            if let Some((ino, target)) = devfs::links::lookup(path) {
                st.st_dev = 0xffff0002;
                st.st_ino = ino;
                st.st_mode = S_IFLNK | 0o777;
                st.st_size = target.len() as i64;
                st.st_nlink = 1;
                return Ok((st, SyntheticNode::Named));
            }
            let device = devfs::lookup(&path[5..]).ok_or(ENOENT as u64)?;
            fill_device_stat(&mut st, device.device_type, device.rdev());
        }
        _ => fill_proc(&mut st, path)?,
    }
    Ok((st, SyntheticNode::Named))
}

/// Whether `path` is a regular file, which a writer keeps its mount writable by.
pub(super) fn is_regular(path: &str) -> bool {
    stat(path).is_ok_and(|stat| stat.st_mode & super::S_IFMT == S_IFREG)
}

/// What a mount with the flags `on` refuses whoever opens `path` (mount(2)): with MS_RDONLY
/// writing to a regular file, and making one, and with MS_NODEV a device. A device of a
/// read-only mount is written elsewhere.
pub(super) fn may_open_on(path: &str, flags: u32, on: crate::fs::attrs::MountFlags) -> Result<(), u64> {
    use crate::syscall::errno::{EACCES, EROFS};
    /// Without O_DIRECTORY, which is a part of it.
    const O_TMPFILE: u32 = 0x40_0000;
    if !on.read_only && !on.nodev {
        return Ok(());
    }
    let writes = flags & 3 != super::O_RDONLY || flags & super::O_TRUNC != 0;
    let refused = match stat(path).map(|stat| stat.st_mode & super::S_IFMT) {
        Ok(S_IFREG) => on.read_only && writes,
        Ok(S_IFDIR) => on.read_only && flags & O_TMPFILE != 0,
        Ok(super::S_IFCHR | super::S_IFBLK) => return if on.nodev { Err(EACCES as u64) } else { Ok(()) },
        // Files are made in these two directories alone.
        Err(_) => {
            on.read_only && flags & super::O_CREAT != 0
                && (shmem::is_shm_path(path) || mqueue::dev::virtual_entry(path).is_some())
        }
        Ok(_) => false,
    };
    if refused { Err(EROFS as u64) } else { Ok(()) }
}

pub(super) fn proc_mode(path: &str) -> u32 {
    match path {
        "/proc/console/check" | "/proc/fbcon/check" | "/proc/kmsg" => 0o400,
        "/proc/breenix/input-replay" => 0o600,
        _ => 0o444,
    }
}

fn fill_proc(st: &mut Stat, path: &str) -> Result<(), u64> {
    st.st_dev = PROCFS_DEVICE;
    st.st_nlink = 1;
    if let Some((ino, uid, gid, access)) = procfs::link_owner(path) {
        st.st_ino = ino;
        // bcapture --linux ls proc-self-fd (coreutils 9.7-3).
        st.st_mode = S_IFLNK | if let Some((read, write)) = access {
            st.st_size = 64;
            0o100 | (u32::from(read) << 8) | (u32::from(write) << 7)
        } else {
            0o777
        };
        st.st_uid = uid;
        st.st_gid = gid;
        return Ok(());
    }
    let directory = if path == "/proc" {
        true
    } else {
        let entry = procfs::file_entry(path).ok_or(ENOENT as u64)?;
        st.st_ino = entry.entry_type.inode();
        st.st_size = entry.entry_type.size().unwrap_or(0) as i64;
        entry.entry_type.is_directory()
    };
    (st.st_uid, st.st_gid) = procfs::owner(path);
    if directory {
        st.st_mode = S_IFDIR | 0o555;
        st.st_nlink = 2;
    } else if let Some(attrs) = procfs::receive_counters_attrs(path)
        .or_else(|| procfs::sysctl_attrs(path))
        .or_else(|| procfs::pid_setting_attrs(path))
    {
        st.st_mode = attrs.mode;
        st.st_uid = attrs.uid;
        st.st_gid = attrs.gid;
    } else {
        st.st_mode = S_IFREG | proc_mode(path);
    }
    Ok(())
}
