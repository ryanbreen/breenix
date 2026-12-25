//! The links of /dev. The descriptors' are of proc_pid_fd(5): resolve through
//! namei so procfs checks the caller and holds the actual descriptor,
//! including pipes and deleted files. A socket needs a directory on a disk or
//! in memory, so syslogd's is `/run/log`, and syslog(3) finds it at `/dev/log`.
use alloc::vec::Vec;

// Inodes in the devfs static range after console-serial and the new devices.
pub const LINKS: [(&str, u64, &str); 5] = [
    ("fd", 49, "/proc/self/fd"),
    ("stdin", 50, "/proc/self/fd/0"),
    ("stdout", 51, "/proc/self/fd/1"),
    ("stderr", 52, "/proc/self/fd/2"),
    ("log", 55, "/run/log"),
];

pub fn lookup(path: &str) -> Option<(u64, &'static str)> {
    let name = path.strip_prefix("/dev/")?;
    LINKS.iter().find(|entry| entry.0 == name).map(|&(_, ino, link)| (ino, link))
}

pub fn target(path: &str) -> Option<Result<Vec<u8>, u64>> {
    lookup(path).map(|(_, link)| {
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(link.len()).map_err(|_| 12u64)?; // POSIX ENOMEM
        bytes.extend_from_slice(link.as_bytes());
        Ok(bytes)
    })
}
