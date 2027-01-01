//! A mount of a new filesystem whose type a call names as text: mount(2) without MS_BIND and the
//! like, and fsconfig(2) with FSCONFIG_CMD_CREATE. A `ufs` mount is the daemon's own (`fs::ufs`).
use super::{
    disk_mount,
    mount_ops::{new_tmpfs, procfs, Onto},
    mount_request::{sync_flags, tmpfs_options},
    MountFlags,
};
use crate::fs::{breenfs, errno::Errno, permissions::Credentials, tmpfs::ram_pages};
use crate::process::{pid_ns::PidNs, privilege::{require, Operation}};
use crate::syscall::errno::*;
use alloc::vec::Vec;

/// A type that is mounted here, as /proc/mounts names it.
pub fn kind(fstype: &[u8]) -> Option<&'static str> {
    ["tmpfs", "proc", "breenfs"].into_iter().find(|kind| kind.as_bytes() == fstype).or_else(|| disk_mount::kind(fstype))
}

/// EINVAL for an `option` that a filesystem of `kind` does not have. fsconfig(2) asks for each on
/// its own.
pub fn check(kind: &'static str, option: &[u8], read_only: bool, cred: &Credentials) -> Result<(), Errno> {
    match kind {
        "tmpfs" => tmpfs_options(option, ram_pages()).map(|_| ()),
        "proc" => Err(Errno(EINVAL)),
        "breenfs" => sync_flags(option).map(|_| ()),
        _ => disk_mount::check(kind, option, read_only, cred),
    }
}

/// Mount a filesystem of `kind` at `onto`, with the options `data`, and with `words`, which are
/// those that mount(2) has flags for (`mount_request::disk_words`). The number of the mount.
///
/// What a user namespace's own capability mounts, the caller has checked. The others take the first
/// one's: a filesystem that reads a disk (user_namespaces(7), "Restrictions").
/// `cred` and `pids` are of who asked for the filesystem, which for a context is who opened it.
pub fn mount(
    kind: &'static str, source: Option<Vec<u8>>, onto: &Onto<'_>, flags: MountFlags, words: &[u8],
    data: Option<Vec<u8>>, cred: &Credentials, pids: PidNs,
) -> Result<usize, u64> {
    if matches!(kind, "tmpfs" | "proc") {
        if !words.is_empty() {
            return Err(EINVAL as u64);
        }
        let (source, data) = (source.unwrap_or_default(), data.unwrap_or_default());
        return match kind {
            "tmpfs" => Ok(new_tmpfs(onto.place(false, cred)?, source, flags, &data, cred)?),
            _ => procfs(onto, source, flags, &data, cred, pids),
        };
    }
    require(Operation::Administer)?;
    let source = source.ok_or(EFAULT as u64)?;
    if kind == "breenfs" {
        return breenfs::mount::mount(source, onto, flags, words, data.as_deref(), cred);
    }
    let mut options = data.unwrap_or_default();
    options.try_reserve(words.len()).map_err(|_| ENOMEM as u64)?;
    options.extend_from_slice(words);
    disk_mount::mount(kind, &source, onto, flags, &options, cred)
}
