//! pthread_setname_np(3) and pthread_getname_np(3): prctl(2) for the calling
//! thread, and /proc/self/task/TID/comm for another. errno stays as it was.
use super::{current, find, EINTR, EINVAL, ESRCH, REGISTRY};
use core::sync::atomic::Ordering::Relaxed;
use libbreenix::process::{PR_GET_NAME, PR_SET_NAME};
use libbreenix::syscall::{nr, raw};

const ERANGE: i32 = 34;
/// The longest name and its NUL.
const SIZE: usize = 16;
const AT_FDCWD: u64 = -100i64 as u64;
const O_WRONLY: u64 = 1;
const O_CLOEXEC: u64 = 0o2000000;

/// "/proc/self/task/ID/comm" and a NUL.
struct Path([u8; 40]);

impl Path {
    fn of(id: u32) -> Self {
        let mut path = [0; 40];
        let head = b"/proc/self/task/";
        path[..head.len()].copy_from_slice(head);
        let digits = id.checked_ilog10().map_or(1, |power| power as usize + 1);
        let mut rest = id;
        for place in path[head.len()..head.len() + digits].iter_mut().rev() {
            *place = b'0' + (rest % 10) as u8;
            rest /= 10;
        }
        path[head.len() + digits..][..5].copy_from_slice(b"/comm");
        Self(path)
    }
}

/// The kernel's ID of thread `handle`, and whether it is the caller.
unsafe fn task(handle: usize) -> Result<(u32, bool), i32> {
    REGISTRY.lock();
    let thread = find(handle);
    let id = if thread.is_null() { 0 } else { (*thread).id.load(Relaxed) };
    REGISTRY.unlock();
    if id == 0 { Err(ESRCH) } else { Ok((id, thread == current())) }
}

fn done(result: u64) -> Result<usize, i32> {
    let result = result as i64;
    if result < 0 { Err(-result as i32) } else { Ok(result as usize) }
}

/// Open the thread's comm file, and give it to `with`.
unsafe fn comm(id: u32, flags: u64, with: impl Fn(u64) -> u64) -> Result<usize, i32> {
    let path = Path::of(id);
    let file = done(raw::syscall4(nr::OPENAT, AT_FDCWD, path.0.as_ptr() as u64, flags | O_CLOEXEC, 0))? as u64;
    let result = loop {
        match done(with(file)) {
            Err(EINTR) => {}
            result => break result,
        }
    };
    raw::syscall1(nr::CLOSE, file);
    result
}

fn status(result: Result<usize, i32>) -> i32 {
    result.map_or_else(|errno| errno, |_| 0)
}

/// ERANGE for a name of more than 15 bytes, and EINVAL for a null pointer.
#[no_mangle]
pub unsafe extern "C" fn pthread_setname_np(handle: usize, name: *const u8) -> i32 {
    if name.is_null() {
        return EINVAL;
    }
    let mut len = 0;
    while *name.add(len) != 0 {
        len += 1;
        if len == SIZE {
            return ERANGE;
        }
    }
    status(task(handle).and_then(|(id, own)| match own {
        true => done(raw::syscall5(nr::PRCTL, PR_SET_NAME as u64, name as u64, 0, 0, 0)),
        false => comm(id, O_WRONLY, |file| raw::syscall3(nr::WRITE, file, name as u64, len as u64)),
    }))
}

/// ERANGE for a buffer of less than 16 bytes.
#[no_mangle]
pub unsafe extern "C" fn pthread_getname_np(handle: usize, buffer: *mut u8, size: usize) -> i32 {
    if size < SIZE {
        return ERANGE;
    }
    status(task(handle).and_then(|(id, own)| {
        if own {
            return done(raw::syscall5(nr::PRCTL, PR_GET_NAME as u64, buffer as u64, 0, 0, 0));
        }
        let len = comm(id, 0, |file| raw::syscall3(nr::READ, file, buffer as u64, SIZE as u64))?;
        // The file ends with a newline of its own.
        *buffer.add(len.saturating_sub(1)) = 0;
        Ok(0)
    }))
}
