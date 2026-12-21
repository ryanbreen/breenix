//! macOS backend, also FreeBSD's for the XSI calls. Neither has Linux's
//! index scan of the IPC tables, so only removal by identifier is offered.
use super::Ipc;
use std::io::{Error, ErrorKind, Result};

extern "C" {
    fn msgctl(id: i32, op: i32, record: *mut u64) -> i32;
    fn semctl(id: i32, index: i32, op: i32, ...) -> i32;
    fn shmctl(id: i32, op: i32, record: *mut u64) -> i32;
    fn msgget(key: i32, flags: i32) -> i32;
    fn semget(key: i32, count: i32, flags: i32) -> i32;
    fn shmget(key: i32, size: usize, flags: i32) -> i32;
}

fn result(value: i32) -> Result<u64> {
    if value < 0 {
        Err(Error::last_os_error())
    } else {
        Ok(value as u64)
    }
}

pub fn control(kind: Ipc, id: i32, op: i32, record: &mut [u64; 16]) -> Result<u64> {
    // IPC_RMID is 0 here too. The scan and record requests are Linux's.
    if op != 0 {
        return Err(ErrorKind::Unsupported.into());
    }
    let record = record.as_mut_ptr();
    // SAFETY: IPC_RMID reads no record, and the exclusive buffer is valid.
    result(unsafe {
        match kind {
            Ipc::Queue => msgctl(id, op, record),
            Ipc::Semaphore => semctl(id, 0, op),
            Ipc::Memory => shmctl(id, op, record),
        }
    })
}

pub fn create(kind: Ipc, size: u64, mode: u32) -> Result<i32> {
    const IPC_PRIVATE: i32 = 0;
    let mode = mode as i32;
    let invalid = || Error::from(ErrorKind::InvalidInput);
    // SAFETY: these calls take scalar arguments only.
    let id = result(unsafe {
        match kind {
            Ipc::Queue => msgget(IPC_PRIVATE, mode),
            Ipc::Semaphore => semget(IPC_PRIVATE, size.try_into().map_err(|_| invalid())?, mode),
            Ipc::Memory => shmget(IPC_PRIVATE, size.try_into().map_err(|_| invalid())?, mode),
        }
    })?;
    Ok(id as i32)
}

pub fn semaphore(_id: i32, _index: u64, _op: i32) -> Result<u64> {
    // The four query numbers differ from Linux's, and only a scan uses them.
    Err(ErrorKind::Unsupported.into())
}

pub fn missing(error: &Error) -> bool {
    error.raw_os_error().is_some() && error.kind() == ErrorKind::InvalidInput
}

#[cfg(target_os = "macos")]
pub use counters::{boot_time, memory};

#[cfg(target_os = "macos")]
mod counters {
    use std::ffi::CStr;
    use std::io::{Error, ErrorKind, Result};

    extern "C" {
        fn mach_host_self() -> u32;
        fn host_statistics64(host: u32, flavor: i32, info: *mut u32, count: *mut u32) -> i32;
        fn host_page_size(host: u32, size: *mut usize) -> i32;
        fn sysctlbyname(
            name: *const std::ffi::c_char,
            out: *mut u8,
            len: *mut usize,
            new: *const u8,
            size: usize,
        ) -> i32;
    }

    /// The first revision of mach/vm_statistics.h's vm_statistics64.
    #[repr(C)]
    #[derive(Default)]
    struct Statistics {
        free: u32,
        active: u32,
        inactive: u32,
        wired: u32,
        events: [u64; 9],
        purgeable: u32,
        speculative: u32,
        transfers: [u64; 4],
        compressor: u32,
        throttled: u32,
        external: u32,
        internal: u32,
        uncompressed: u64,
    }

    /// sysctl(3) for a fixed-size value.
    fn sysctl<const N: usize>(name: &CStr) -> Result<[u8; N]> {
        let mut value = [0; N];
        let mut len = N;
        // SAFETY: sysctlbyname(3) reads the terminated name and writes at
        // most len bytes into the private buffer. A null new value reads.
        let status = unsafe {
            sysctlbyname(
                name.as_ptr(),
                value.as_mut_ptr(),
                &mut len,
                std::ptr::null(),
                0,
            )
        };
        if status < 0 {
            return Err(Error::last_os_error());
        }
        if len != N {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(value)
    }

    /// Memory counters in KiB under their proc_meminfo(5) names, so free(1)
    /// and vmstat(8) read one record on Linux, macOS, and Breenix. Mach's
    /// host statistics lack shared memory, buffer, and reclaimable slab
    /// counters, so the record omits Shmem, Buffers, and SReclaimable.
    /// Cached is the file-backed pages. Available is what remains outside
    /// wired, compressed, and nonpurgeable anonymous pages.
    pub fn memory() -> Result<Vec<(&'static str, u64)>> {
        const HOST_VM_INFO64: i32 = 4;
        let mut stats = Statistics::default();
        let mut count = (size_of::<Statistics>() / 4) as u32;
        let mut page = 0usize;
        // SAFETY: each call writes at most count 32-bit words into the
        // exclusive record, or one page size. Std reports neither.
        unsafe {
            let host = mach_host_self();
            if host_statistics64(host, HOST_VM_INFO64, (&raw mut stats).cast(), &mut count) != 0
                || host_page_size(host, &mut page) != 0
            {
                return Err(Error::other("host statistics unavailable"));
            }
        }
        let kib = |pages: u32| u64::from(pages) * page as u64 / 1024;
        let total = u64::from_ne_bytes(sysctl(c"hw.memsize")?) / 1024;
        // sys/sysctl.h xsw_usage: total, available, used, page size, encrypted.
        let swap: [u8; 32] = sysctl(c"vm.swapusage")?;
        let word = |n: usize| u64::from_ne_bytes(swap[n * 8..n * 8 + 8].try_into().unwrap()) / 1024;
        let held = kib(stats.wired)
            + kib(stats.compressor)
            + kib(stats.internal.saturating_sub(stats.purgeable));
        Ok(vec![
            ("MemTotal", total),
            ("MemFree", kib(stats.free)),
            ("MemAvailable", total.saturating_sub(held)),
            ("Cached", kib(stats.external)),
            ("SwapTotal", word(0)),
            ("SwapFree", word(1)),
            ("Active", kib(stats.active)),
            ("Inactive", kib(stats.inactive)),
        ])
    }

    /// kern.boottime as seconds and microseconds since the epoch.
    pub fn boot_time() -> Result<(i64, i64)> {
        // struct timeval: 64-bit seconds and 32-bit microseconds, padded.
        let value: [u8; 16] = sysctl(c"kern.boottime")?;
        let seconds = i64::from_ne_bytes(value[..8].try_into().unwrap());
        let micros = i32::from_ne_bytes(value[8..12].try_into().unwrap());
        Ok((seconds, i64::from(micros)))
    }
}
