//! LP64 interfaces for resource, clock, IPC, and file advice commands.
use std::io;

#[cfg(any(target_os = "breenix", target_os = "linux"))]
pub fn limits(pid: i32, id: i32, new: Option<[u64; 2]>) -> io::Result<[u64; 2]> {
    extern "C" {
        fn prlimit(pid: i32, id: i32, new: *const [u64; 2], old: *mut [u64; 2]) -> i32;
    }
    let mut old = [0; 2];
    // SAFETY: both pairs remain live and disjoint. Null selects a query.
    if unsafe {
        prlimit(
            pid,
            id,
            new.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
            &mut old,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(old)
}
#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
pub fn limits(pid: i32, id: i32, new: Option<[u64; 2]>) -> io::Result<[u64; 2]> {
    use crate::shell::{limit, set_limit, Limit::*};
    if pid != 0 && pid != std::process::id() as i32 {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let r = match id {
        0 => Cpu,
        1 => FileSize,
        2 => Data,
        3 => Stack,
        4 => Core,
        6 => Processes,
        7 => Files,
        9 => AddressSpace,
        _ => return Err(io::ErrorKind::Unsupported.into()),
    };
    let old = limit(r)?;
    if let Some(n) = new {
        set_limit(r, n.map(|x| (x != u64::MAX).then_some(x)))?
    }
    Ok(old.map(|x| x.unwrap_or(u64::MAX)))
}
pub fn advise(fd: i32, offset: i64, length: i64, advice: i32) -> io::Result<()> {
    #[cfg(target_os = "breenix")]
    {
        #[cfg(target_arch = "aarch64")]
        const NR: u64 = 223;
        #[cfg(target_arch = "x86_64")]
        const NR: u64 = 221;
        // SAFETY: sys_fadvise takes four scalars and validates the descriptor.
        let r = unsafe {
            libbreenix::syscall::raw::syscall4(
                NR,
                fd as u64,
                offset as u64,
                length as u64,
                advice as u64,
            )
        } as i64;
        if r < 0 {
            return Err(io::Error::from_raw_os_error(-r as i32));
        }
    }
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn fcntl(fd: i32, cmd: i32, ...) -> i32;
        }
        let _ = (offset, length);
        // F_RDAHEAD and F_NOCACHE are descriptor-wide on Darwin.
        let (request, value) = match advice {
            1 => (45, 0),
            0 | 2 | 3 => (45, 1),
            _ => (48, 1),
        };
        // SAFETY: both file-control operations take one integer.
        if unsafe { fcntl(fd, request, value) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        extern "C" {
            fn posix_fadvise(fd: i32, offset: i64, length: i64, advice: i32) -> i32;
        }
        // SAFETY: the advice interface takes scalars and returns an errno directly.
        let e = unsafe { posix_fadvise(fd, offset, length, advice) };
        if e != 0 {
            return Err(io::Error::from_raw_os_error(e));
        }
    }
    Ok(())
}
pub fn clock(id: i32) -> io::Result<[[i64; 2]; 2]> {
    #[cfg(target_os = "macos")]
    let id = match id {
        0 => 0,
        1 => 6,
        4 => 4,
        _ => return Err(io::ErrorKind::Unsupported.into()),
    };
    #[cfg(target_os = "freebsd")]
    let id = match id {
        0 => 0,
        1 => 4,
        _ => return Err(io::ErrorKind::Unsupported.into()),
    };
    #[cfg(target_os = "breenix")]
    type Time = libbreenix::types::Timespec;
    #[cfg(not(target_os = "breenix"))]
    type Time = crate::os::abi::Time;
    extern "C" {
        fn clock_gettime(id: i32, t: *mut Time) -> i32;
        fn clock_getres(id: i32, t: *mut Time) -> i32;
    }
    let mut values = [[0; 2]; 2];
    // SAFETY: LP64 timespec is a pair of signed 64-bit words. Each call
    // writes one aligned pair, with no retained pointer.
    unsafe {
        if clock_gettime(id, values[0].as_mut_ptr().cast()) != 0
            || clock_getres(id, values[1].as_mut_ptr().cast()) != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(values)
}
#[cfg(not(target_os = "breenix"))]
pub fn private_ipc(memory: Option<u64>, semaphores: Option<i32>, mode: u32) -> io::Result<i32> {
    extern "C" {
        fn msgget(key: i32, flags: u32) -> i32;
        fn shmget(key: i32, size: u64, flags: u32) -> i32;
        fn semget(key: i32, n: i32, flags: u32) -> i32;
    }
    // SAFETY: all three IPC_PRIVATE creation calls take only scalar arguments.
    let id = unsafe {
        match (memory, semaphores) {
            (Some(size), _) => shmget(0, size, mode),
            (_, Some(n)) => semget(0, n, mode),
            _ => msgget(0, mode),
        }
    };
    if id < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(id)
    }
}
#[cfg(target_os = "linux")]
pub fn named_ipc(name: &std::ffi::CStr, size: Option<u64>, sem: bool, mode: u32) -> io::Result<()> {
    use std::{
        ffi::{c_char, c_void},
        os::fd::FromRawFd,
    };
    extern "C" {
        fn shm_open(name: *const c_char, flags: i32, mode: u32) -> i32;
        fn mq_open(name: *const c_char, flags: i32, ...) -> i32;
        fn sem_open(name: *const c_char, flags: i32, ...) -> *mut c_void;
        fn sem_close(p: *mut c_void) -> i32;
    }
    let flags = 0o300; // O_CREAT | O_EXCL
                       // SAFETY: the name remains terminated and live. The variadic arguments
                       // match sem_open(3) and mq_open(3). Linux queues return owned file descriptors.
    unsafe {
        if sem {
            let p = sem_open(name.as_ptr(), flags, mode, 0u32);
            if p.is_null() || p as isize == -1 || sem_close(p) < 0 {
                return Err(io::Error::last_os_error());
            }
        } else {
            let fd = if size.is_some() {
                shm_open(name.as_ptr(), flags | 2, mode)
            } else {
                mq_open(name.as_ptr(), flags, mode, std::ptr::null::<c_void>())
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let file = std::fs::File::from_raw_fd(fd);
            if let Some(n) = size {
                file.set_len(n)?
            }
        }
    }
    Ok(())
}
