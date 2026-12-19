//! Breenix system and process state used by the basic commands.
#[cfg(target_os = "breenix")]
use std::io;

#[cfg(target_os = "breenix")]
extern "C" {
    fn uname(fields: *mut [[u8; 65]; 6]) -> i32;
    fn umask(mask: u32) -> u32;
}

#[cfg(target_os = "breenix")]
pub fn system_fields() -> io::Result<[std::ffi::OsString; 6]> {
    let mut fields = [[0; 65]; 6];
    // SAFETY: uname(2) writes six 65-byte fields to the exclusive array. Std
    // does not report the system's names.
    if unsafe { uname(&mut fields) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fields.map(|bytes| {
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        std::os::unix::ffi::OsStringExt::from_vec(bytes[..end].to_vec())
    }))
}

/// sethostname(2) takes a counted byte string. The box libc export is a stub.
#[cfg(target_os = "breenix")]
pub fn set_hostname(name: &[u8]) -> io::Result<()> {
    use libbreenix::syscall::{nr, raw};
    // SAFETY: sethostname(2) only reads name.len() bytes of the live slice.
    // Std cannot set the host name.
    let rc =
        unsafe { raw::syscall2(nr::SETHOSTNAME, name.as_ptr() as u64, name.len() as u64) } as i64;
    if rc < 0 {
        return Err(io::Error::from_raw_os_error(-rc as i32));
    }
    Ok(())
}

/// Changes the process-wide mask. Use only in a single-threaded command.
#[cfg(target_os = "breenix")]
pub fn replace_umask(mask: u32) -> u32 {
    // SAFETY: umask(2) takes one integer and cannot fail. Std has no file
    // mode mask.
    unsafe { umask(mask) }
}

#[cfg(target_os = "breenix")]
pub fn sync_storage() {
    // The box toolchain does not export a C sync entry point.
    // SAFETY: sync(2) takes no arguments and cannot fail. Std syncs only one
    // file.
    unsafe { libbreenix::syscall::raw::syscall0(libbreenix::syscall::nr::SYNC) };
}

/// Breenix lacks syncfs(2), so this is sync(2).
#[cfg(target_os = "breenix")]
pub fn sync_filesystem(_file: std::os::fd::BorrowedFd<'_>) -> io::Result<()> {
    sync_storage();
    Ok(())
}

#[cfg(target_os = "breenix")]
pub fn processor_count(all: bool) -> usize {
    if !all {
        // This follows the caller's affinity, as the rust-std suite checks.
        if let Ok(count) = std::thread::available_parallelism() {
            return count.get();
        }
    }
    cpuinfo_count().max(1)
}

#[cfg(any(target_os = "breenix", all(target_os = "linux", target_env = "musl")))]
pub(crate) fn cpuinfo_count() -> usize {
    std::fs::read_to_string("/proc/cpuinfo")
        .unwrap_or_default()
        .lines()
        .filter(|line| {
            line.split_once(':')
                .is_some_and(|(key, _)| key.trim() == "processor")
        })
        .count()
}
