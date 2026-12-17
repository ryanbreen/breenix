//! Breenix system and process state used by the basic commands.
use std::io;

/// Intel SDM volume 2A, CPUID. The caller selects a supported leaf and subleaf.
#[cfg(target_arch = "x86_64")]
pub fn cpuid(leaf: u32, index: u32) -> std::arch::x86_64::CpuidResult {
    // SAFETY: CPUID is available at user privilege on Breenix x86-64.
    unsafe { std::arch::x86_64::__cpuid_count(leaf, index) }
}

extern "C" {
    fn getgid() -> u32;
    fn uname(fields: *mut [[u8; 65]; 6]) -> i32;
    fn umask(mask: u32) -> u32;
    fn sched_getaffinity(pid: i32, len: usize, mask: *mut u8) -> i32;
}

pub fn real_gid() -> u32 {
    // SAFETY: getgid has no arguments.
    unsafe { getgid() }
}

pub fn system_fields() -> io::Result<[std::ffi::OsString; 6]> {
    let mut fields = [[0; 65]; 6];
    // SAFETY: Breenix utsname consists of six consecutive 65-byte fields.
    if unsafe { uname(&mut fields) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fields.map(|bytes| {
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        std::os::unix::ffi::OsStringExt::from_vec(bytes[..end].to_vec())
    }))
}

/// sethostname(2) takes a counted byte string. The box libc export is a stub.
pub fn set_hostname(name: &[u8]) -> io::Result<()> {
    #[cfg(target_os = "breenix")]
    {
        use libbreenix::syscall::{nr, raw};
        // SAFETY: the slice stays readable for the entire synchronous call.
        let rc = unsafe { raw::syscall2(nr::SETHOSTNAME, name.as_ptr() as u64, name.len() as u64) }
            as i64;
        if rc < 0 {
            return Err(io::Error::from_raw_os_error(-rc as i32));
        }
        Ok(())
    }
    #[cfg(not(target_os = "breenix"))]
    {
        extern "C" {
            fn sethostname(name: *const u8, len: usize) -> i32;
        }
        // SAFETY: the call reads only the supplied slice.
        if unsafe { sethostname(name.as_ptr(), name.len()) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// Changes the process-wide mask. Use only in a single-threaded command.
pub fn replace_umask(mask: u32) -> u32 {
    // SAFETY: the mask is passed by value.
    unsafe { umask(mask) }
}

pub fn sync_storage() {
    // The box toolchain does not export a C sync entry point.
    // SAFETY: SYNC takes no arguments or pointers.
    unsafe { libbreenix::syscall::raw::syscall0(libbreenix::syscall::nr::SYNC) };
}

pub fn processor_count(all: bool) -> usize {
    if !all {
        let mut mask = [0u8; 128];
        // SAFETY: pid zero selects this process and the buffer has len writable bytes.
        if unsafe { sched_getaffinity(0, mask.len(), mask.as_mut_ptr()) } == 0 {
            let count = mask.iter().map(|b| b.count_ones() as usize).sum::<usize>();
            if count > 0 {
                return count;
            }
        }
    }
    std::fs::read_to_string("/proc/cpuinfo")
        .unwrap_or_default()
        .lines()
        .filter(|line| {
            line.split_once(':')
                .is_some_and(|(key, _)| key.trim() == "processor")
        })
        .count()
        .max(1)
}
