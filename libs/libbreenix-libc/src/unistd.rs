//! POSIX.1-2024 process, time and file-time functions that sit directly on the
//! kernel: the exec family over execve, wait/wait3/wait4, setuid, setgid and chroot,
//! sleep and usleep, gettimeofday, gethostname, ttyname, getpagesize, and
//! utime/utimes/futimens/utimensat over the kernel's utimensat.

use core::ffi::VaList;
use core::ptr::{null, null_mut};

const EINTR: i32 = 4;
const ENOEXEC: i32 = 8;
const ENOMEM: i32 = 12;
const EACCES: i32 = 13;
const EINVAL: i32 = 22;
const ENOTTY: i32 = 25;
const ERANGE: i32 = 34;
const ENAMETOOLONG: i32 = 36;
const ENOENT: i32 = 2;
// Breenix syscall errno ABI (kernel/src/syscall/errno.rs).
const ENOTDIR: i32 = 20;
const ENOSYS: i32 = 38;

const AT_FDCWD: i32 = -100;
const O_CLOEXEC: i32 = 0o2000000;
const AT_SYMLINK_NOFOLLOW: i32 = 0x100;
const CLOCK_REALTIME: i32 = 0;
const S_IFMT: u32 = 0o170000;
const S_IFCHR: u32 = 0o020000;

/// The shell execvp runs a file the kernel will not execute (POSIX: ENOEXEC).
const SHELL: &[u8] = b"/bin/sh\0";
/// PATH when the environment has none.
const DEFAULT_PATH: &[u8] = b"/usr/local/bin:/bin:/sbin";

mod nr {
    #[cfg(target_arch = "aarch64")]
    pub const UTIMENSAT: u64 = 88;
    #[cfg(target_arch = "x86_64")]
    pub const UTIMENSAT: u64 = 280;
    #[cfg(target_arch = "aarch64")]
    pub const WAIT4: u64 = 260;
    #[cfg(target_arch = "x86_64")]
    pub const WAIT4: u64 = 61;
    #[cfg(target_arch = "aarch64")]
    pub const SETUID: u64 = 146;
    #[cfg(target_arch = "x86_64")]
    pub const SETUID: u64 = 105;
    #[cfg(target_arch = "aarch64")]
    pub const SETGID: u64 = 144;
    #[cfg(target_arch = "x86_64")]
    pub const SETGID: u64 = 106;
    #[cfg(target_arch = "aarch64")]
    pub const GETUID: u64 = 174;
    #[cfg(target_arch = "x86_64")]
    pub const GETUID: u64 = 102;
    #[cfg(target_arch = "aarch64")]
    pub const GETEUID: u64 = 175;
    #[cfg(target_arch = "x86_64")]
    pub const GETEUID: u64 = 107;
    #[cfg(target_arch = "aarch64")]
    pub const GETGID: u64 = 176;
    #[cfg(target_arch = "x86_64")]
    pub const GETGID: u64 = 104;
    #[cfg(target_arch = "aarch64")]
    pub const GETEGID: u64 = 177;
    #[cfg(target_arch = "x86_64")]
    pub const GETEGID: u64 = 108;
    #[cfg(target_arch = "aarch64")]
    pub const CHROOT: u64 = 51;
    #[cfg(target_arch = "x86_64")]
    pub const CHROOT: u64 = 161;
}

extern "C" {
    static mut environ: *const *const u8;
    fn getenv(name: *const u8) -> *const u8;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Timeval {
    tv_sec: i64,
    tv_usec: i64,
}

fn set_errno(e: i32) {
    crate::pthread::set_errno(e)
}

unsafe fn c_len(s: *const u8) -> usize {
    let mut n = 0;
    while *s.add(n) != 0 {
        n += 1;
    }
    n
}

// ---------------------------------------------------------------------------------
// The exec family
// ---------------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn execv(path: *const u8, argv: *const *const u8) -> i32 {
    crate::execve(path, argv, environ)
}

/// Run `path` as a shell script: `sh path argv[1..]`, as execvp does for ENOEXEC.
unsafe fn exec_script(path: *const u8, argv: *const *const u8, envp: *const *const u8) -> i32 {
    let mut argc = 0usize;
    while !(*argv.add(argc)).is_null() {
        argc += 1;
    }
    let count = argc.max(1) + 2;
    let args = crate::malloc(count * core::mem::size_of::<*const u8>()) as *mut *const u8;
    if args.is_null() {
        set_errno(ENOMEM);
        return -1;
    }
    *args = SHELL.as_ptr();
    *args.add(1) = path;
    let mut out = 2;
    for i in 1..argc {
        *args.add(out) = *argv.add(i);
        out += 1;
    }
    *args.add(out) = null();
    crate::execve(SHELL.as_ptr(), args, envp);
    crate::free(args as *mut u8);
    -1
}

/// execvp/execvpe: a file name without a slash is looked up in PATH (POSIX 2.9.1.1).
/// A file the kernel rejects as not executable (ENOEXEC) is run by the shell. EACCES on
/// one candidate does not end the search, but is reported if nothing else is found.
unsafe fn exec_search(file: *const u8, argv: *const *const u8, envp: *const *const u8) -> i32 {
    let file_len = c_len(file);
    if file_len == 0 {
        set_errno(ENOENT);
        return -1;
    }
    let name = core::slice::from_raw_parts(file, file_len);
    if name.contains(&b'/') {
        crate::execve(file, argv, envp);
        if crate::pthread::errno() == ENOEXEC {
            return exec_script(file, argv, envp);
        }
        return -1;
    }
    let path_var = getenv(b"PATH\0".as_ptr());
    let path = if path_var.is_null() { DEFAULT_PATH } else { core::slice::from_raw_parts(path_var, c_len(path_var)) };
    let mut buf = [0u8; 4096];
    let mut denied = false;
    for dir in path.split(|&b| b == b':') {
        // An empty element is the current directory.
        let dir: &[u8] = if dir.is_empty() { b"." } else { dir };
        if dir.len() + 1 + file_len + 1 > buf.len() {
            continue;
        }
        buf[..dir.len()].copy_from_slice(dir);
        buf[dir.len()] = b'/';
        buf[dir.len() + 1..dir.len() + 1 + file_len].copy_from_slice(name);
        buf[dir.len() + 1 + file_len] = 0;
        crate::execve(buf.as_ptr(), argv, envp);
        match crate::pthread::errno() {
            ENOEXEC => return exec_script(buf.as_ptr(), argv, envp),
            EACCES => denied = true,
            ENOENT | ENOTDIR => {}
            _ => return -1,
        }
    }
    set_errno(if denied { EACCES } else { ENOENT });
    -1
}

#[no_mangle]
pub unsafe extern "C" fn execvp(file: *const u8, argv: *const *const u8) -> i32 {
    exec_search(file, argv, environ)
}

#[no_mangle]
pub unsafe extern "C" fn execvpe(file: *const u8, argv: *const *const u8, envp: *const *const u8) -> i32 {
    exec_search(file, argv, envp)
}

/// Collect `first` and the variadic arguments up to the null pointer into an argv array,
/// then call `run` with it (and, for execle, the environment that follows the null).
unsafe fn with_arg_list(
    first: *const u8,
    mut ap: VaList,
    with_env: bool,
    run: &dyn Fn(*const *const u8, *const *const u8) -> i32,
) -> i32 {
    let mut count = 1usize;
    let mut probe = ap.clone();
    if !first.is_null() {
        while !probe.arg::<*const u8>().is_null() {
            count += 1;
        }
    }
    let args = crate::malloc((count + 1) * core::mem::size_of::<*const u8>()) as *mut *const u8;
    if args.is_null() {
        set_errno(ENOMEM);
        return -1;
    }
    *args = first;
    if !first.is_null() {
        for i in 1..count {
            *args.add(i) = ap.arg::<*const u8>();
        }
        ap.arg::<*const u8>();
    }
    *args.add(count) = null();
    let envp = if with_env { ap.arg::<*const *const u8>() } else { environ };
    let result = run(args, envp);
    crate::free(args as *mut u8);
    result
}

#[no_mangle]
pub unsafe extern "C" fn execl(path: *const u8, arg0: *const u8, mut args: ...) -> i32 {
    with_arg_list(arg0, args.as_va_list(), false, &|argv, envp| crate::execve(path, argv, envp))
}

#[no_mangle]
pub unsafe extern "C" fn execle(path: *const u8, arg0: *const u8, mut args: ...) -> i32 {
    with_arg_list(arg0, args.as_va_list(), true, &|argv, envp| crate::execve(path, argv, envp))
}

#[no_mangle]
pub unsafe extern "C" fn execlp(file: *const u8, arg0: *const u8, mut args: ...) -> i32 {
    with_arg_list(arg0, args.as_va_list(), false, &|argv, envp| exec_search(file, argv, envp))
}

/// fexecve: execve of the file open on `fd`, by its name in proc(5).
#[no_mangle]
pub unsafe extern "C" fn fexecve(fd: i32, argv: *const *const u8, envp: *const *const u8) -> i32 {
    const F_GETFD: i32 = 1;
    if fd < 0 || argv.is_null() || envp.is_null() {
        set_errno(EINVAL);
        return -1;
    }
    if crate::fcntl(fd, F_GETFD, 0) < 0 {
        return -1;
    }
    let mut digits = [0; 12];
    let number = decimal(fd, &mut digits);
    let mut path = [0; 32];
    let directory = b"/proc/self/fd/";
    path[..directory.len()].copy_from_slice(directory);
    path[directory.len()..directory.len() + number.len()].copy_from_slice(number);
    crate::execve(path.as_ptr(), argv, envp)
}

// ---------------------------------------------------------------------------------
// Waiting
// ---------------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn wait(status: *mut i32) -> i32 {
    crate::waitpid(-1, status, 0)
}

#[no_mangle]
pub unsafe extern "C" fn wait4(pid: i32, status: *mut i32, options: i32, usage: *mut u8) -> i32 {
    let r = libbreenix::raw::syscall4(nr::WAIT4, pid as i64 as u64, status as u64, options as u64, usage as u64);
    crate::syscall_result_to_c_int(r as i64)
}

#[no_mangle]
pub unsafe extern "C" fn wait3(status: *mut i32, options: i32, usage: *mut u8) -> i32 {
    wait4(-1, status, options, usage)
}

// ---------------------------------------------------------------------------------
// Credentials and the root directory
// ---------------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn getuid() -> u32 {
    unsafe { libbreenix::raw::syscall0(nr::GETUID) as u32 }
}

#[no_mangle]
pub extern "C" fn geteuid() -> u32 {
    unsafe { libbreenix::raw::syscall0(nr::GETEUID) as u32 }
}

#[no_mangle]
pub extern "C" fn getgid() -> u32 {
    unsafe { libbreenix::raw::syscall0(nr::GETGID) as u32 }
}

#[no_mangle]
pub extern "C" fn getegid() -> u32 {
    unsafe { libbreenix::raw::syscall0(nr::GETEGID) as u32 }
}

#[no_mangle]
pub extern "C" fn setuid(uid: u32) -> i32 {
    let r = unsafe { libbreenix::raw::syscall1(nr::SETUID, uid as u64) };
    crate::syscall_result_to_c_int(r as i64)
}

#[no_mangle]
pub extern "C" fn setgid(gid: u32) -> i32 {
    let r = unsafe { libbreenix::raw::syscall1(nr::SETGID, gid as u64) };
    crate::syscall_result_to_c_int(r as i64)
}

/// seteuid: setresuid with the real and the saved ID as they are. No ID is -1,
/// which there means the effective ID as it is.
#[no_mangle]
pub unsafe extern "C" fn seteuid(uid: u32) -> i32 {
    if uid == u32::MAX {
        set_errno(EINVAL);
        return -1;
    }
    crate::setresuid(u32::MAX, uid, u32::MAX)
}

#[no_mangle]
pub unsafe extern "C" fn setegid(gid: u32) -> i32 {
    if gid == u32::MAX {
        set_errno(EINVAL);
        return -1;
    }
    crate::setresgid(u32::MAX, gid, u32::MAX)
}

#[no_mangle]
pub unsafe extern "C" fn chroot(path: *const u8) -> i32 {
    let r = libbreenix::raw::syscall1(nr::CHROOT, path as u64);
    crate::syscall_result_to_c_int(r as i64)
}

// ---------------------------------------------------------------------------------
// Sleeping and the time of day
// ---------------------------------------------------------------------------------

/// sleep: the unslept seconds when a signal ends the sleep early, rounded up.
#[no_mangle]
pub unsafe extern "C" fn sleep(seconds: u32) -> u32 {
    let req = Timespec { tv_sec: seconds as i64, tv_nsec: 0 };
    let mut rem = Timespec { tv_sec: 0, tv_nsec: 0 };
    if crate::nanosleep(&req as *const _ as *const u8, &mut rem as *mut _ as *mut u8) == 0 {
        return 0;
    }
    if crate::pthread::errno() != EINTR {
        return seconds;
    }
    rem.tv_sec as u32 + (rem.tv_nsec > 0) as u32
}

#[no_mangle]
pub unsafe extern "C" fn usleep(usec: u32) -> i32 {
    let req = Timespec { tv_sec: (usec / 1_000_000) as i64, tv_nsec: (usec % 1_000_000) as i64 * 1000 };
    crate::nanosleep(&req as *const _ as *const u8, null_mut())
}

/// gettimeofday: CLOCK_REALTIME in microseconds. A timezone argument, which POSIX
/// leaves unspecified, is filled with UTC.
#[no_mangle]
pub unsafe extern "C" fn gettimeofday(tv: *mut u8, tz: *mut u8) -> i32 {
    if !tv.is_null() {
        let mut now = Timespec { tv_sec: 0, tv_nsec: 0 };
        if crate::clock_gettime(CLOCK_REALTIME, &mut now as *mut _ as *mut u8) != 0 {
            return -1;
        }
        (tv as *mut Timeval).write(Timeval { tv_sec: now.tv_sec, tv_usec: now.tv_nsec / 1000 });
    }
    if !tz.is_null() {
        (tz as *mut [i32; 2]).write([0, 0]);
    }
    0
}

/// ualarm: setitimer(ITIMER_REAL) in microseconds, both below one second.
#[no_mangle]
pub unsafe extern "C" fn ualarm(first: u32, interval: u32) -> u32 {
    if first >= 1_000_000 || interval >= 1_000_000 {
        set_errno(EINVAL);
        return u32::MAX;
    }
    let time = |usec: u32| crate::CTimeval { tv_sec: 0, tv_usec: i64::from(usec) };
    let new = crate::CItimerval { it_interval: time(interval), it_value: time(first) };
    let mut old = crate::CItimerval { it_interval: time(0), it_value: time(0) };
    if crate::setitimer(0, &new, &mut old) != 0 {
        return u32::MAX;
    }
    (old.it_value.tv_sec * 1_000_000 + old.it_value.tv_usec) as u32
}

/// settimeofday: the time, where one is given. There is no kernel timezone, so
/// a call that gives one fails.
#[no_mangle]
pub unsafe extern "C" fn settimeofday(tv: *const u8, tz: *const u8) -> i32 {
    if !tz.is_null() {
        set_errno(if tv.is_null() { ENOSYS } else { EINVAL });
        return -1;
    }
    if tv.is_null() {
        return 0;
    }
    let tv = *tv.cast::<Timeval>();
    if !(0..1_000_000).contains(&tv.tv_usec) {
        set_errno(EINVAL);
        return -1;
    }
    let time = Timespec { tv_sec: tv.tv_sec, tv_nsec: tv.tv_usec * 1000 };
    crate::locale::clocks::clock_settime(CLOCK_REALTIME, (&time as *const Timespec).cast())
}

// ---------------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------------

/// gethostname: the node name uname reports; ENAMETOOLONG when it and its terminator
/// do not fit (our choice where POSIX.1-2024 leaves truncation unspecified).
#[no_mangle]
pub unsafe extern "C" fn gethostname(name: *mut u8, len: usize) -> i32 {
    let mut uts: crate::utsname = core::mem::zeroed();
    if crate::uname(&mut uts) != 0 {
        return -1;
    }
    let node = &uts.nodename;
    let n = node.iter().position(|&b| b == 0).unwrap_or(node.len());
    if n + 1 > len {
        set_errno(ENAMETOOLONG);
        return -1;
    }
    core::ptr::copy_nonoverlapping(node.as_ptr(), name, n);
    *name.add(n) = 0;
    0
}

/// gethostid: the four bytes of /etc/hostid, or else the node's IPv4 address with
/// its halves exchanged. 0 when there is neither.
#[no_mangle]
pub unsafe extern "C" fn gethostid() -> i64 {
    let mut id = [0; 4];
    let fd = crate::open(c"/etc/hostid".as_ptr().cast(), O_CLOEXEC, 0);
    if fd >= 0 {
        let n = crate::read(fd, id.as_mut_ptr(), id.len());
        crate::close(fd);
        if n == id.len() as isize {
            return i64::from(i32::from_ne_bytes(id));
        }
    }
    let mut node = [0; 256];
    if gethostname(node.as_mut_ptr(), node.len()) != 0 {
        return 0;
    }
    let address = crate::netdb::ipv4(&node[..c_len(node.as_ptr())]);
    address.map_or(0, |address| i64::from(i32::from_ne_bytes(address).rotate_left(16)))
}

/// get_current_dir_name: getcwd into memory for the caller to free, or $PWD where
/// that names the same directory.
#[no_mangle]
pub unsafe extern "C" fn get_current_dir_name() -> *mut u8 {
    let pwd = getenv(c"PWD".as_ptr().cast());
    if !pwd.is_null() && *pwd == b'/' {
        let (mut named, mut current) = ([0u64; 18], [0u64; 18]);
        // st_dev and st_ino are the first two members of struct stat.
        if crate::stat(pwd, named.as_mut_ptr().cast()) == 0
            && crate::stat(c".".as_ptr().cast(), current.as_mut_ptr().cast()) == 0
            && named[..2] == current[..2]
        {
            return crate::string::strdup(pwd);
        }
    }
    crate::getcwd(null_mut(), 0)
}

#[no_mangle]
pub extern "C" fn getpagesize() -> i32 {
    4096
}

#[no_mangle]
pub extern "C" fn getdtablesize() -> i32 {
    let mut limit = [0u64; 2];
    // RLIMIT_NOFILE is 7.
    if unsafe { crate::getrlimit(7, limit.as_mut_ptr() as *mut _) } == 0 && limit[0] < i32::MAX as u64 {
        limit[0] as i32
    } else {
        1024
    }
}

/// The st_mode and st_rdev of `fd`'s or `path`'s file.
unsafe fn mode_and_rdev(fd: i32, path: *const u8) -> Option<(u32, u64)> {
    let mut st = [0u64; 18];
    let r = if path.is_null() {
        crate::fstat(fd, st.as_mut_ptr() as *mut u8)
    } else {
        crate::stat(path, st.as_mut_ptr() as *mut u8)
    };
    if r != 0 {
        return None;
    }
    let bytes = st.as_ptr() as *const u8;
    #[cfg(target_arch = "aarch64")]
    let (mode, rdev) = (*(bytes.add(16) as *const u32), *(bytes.add(32) as *const u64));
    #[cfg(target_arch = "x86_64")]
    let (mode, rdev) = (*(bytes.add(24) as *const u32), *(bytes.add(40) as *const u64));
    Some((mode, rdev))
}

/// Look in `dir` (a directory path ending in '/') for a character device numbered
/// `rdev`, leaving its full path in `out`.
unsafe fn find_device(dir: &[u8], rdev: u64, out: &mut [u8; 256]) -> bool {
    let mut dirpath = [0u8; 64];
    dirpath[..dir.len()].copy_from_slice(dir);
    // O_RDONLY | O_DIRECTORY | O_CLOEXEC
    #[cfg(target_arch = "aarch64")]
    let flags = 0o40000 | 0o2000000;
    #[cfg(target_arch = "x86_64")]
    let flags = 0o200000 | 0o2000000;
    let fd = crate::open(dirpath.as_ptr(), flags, 0);
    if fd < 0 {
        return false;
    }
    let mut buf = [0u8; 2048];
    let mut found = false;
    'scan: loop {
        let n = crate::getdents64(fd, buf.as_mut_ptr(), buf.len());
        if n <= 0 {
            break;
        }
        let mut off = 0usize;
        while off < n as usize {
            let rec = buf.as_ptr().add(off);
            let reclen = *(rec.add(16) as *const u16) as usize;
            let name = rec.add(19);
            let name_len = c_len(name);
            if reclen == 0 {
                break 'scan;
            }
            off += reclen;
            if dir.len() + name_len + 1 > out.len() || *name == b'.' {
                continue;
            }
            out[..dir.len()].copy_from_slice(dir);
            core::ptr::copy_nonoverlapping(name, out.as_mut_ptr().add(dir.len()), name_len);
            out[dir.len() + name_len] = 0;
            if let Some((mode, dev)) = mode_and_rdev(-1, out.as_ptr()) {
                if mode & S_IFMT == S_IFCHR && dev == rdev {
                    found = true;
                    break 'scan;
                }
            }
        }
    }
    crate::close(fd);
    found
}

/// ttyname_r: the path in /dev/pts or /dev of the terminal open on `fd`.
#[no_mangle]
pub unsafe extern "C" fn ttyname_r(fd: i32, buf: *mut u8, len: usize) -> i32 {
    if crate::isatty(fd) == 0 {
        return crate::pthread::errno();
    }
    let rdev = match mode_and_rdev(fd, null()) {
        Some((mode, rdev)) if mode & S_IFMT == S_IFCHR => rdev,
        Some(_) => return ENOTTY,
        None => return crate::pthread::errno(),
    };
    let mut path = [0u8; 256];
    if !find_device(b"/dev/pts/", rdev, &mut path) && !find_device(b"/dev/", rdev, &mut path) {
        return ENOTTY;
    }
    let n = c_len(path.as_ptr());
    if n + 1 > len {
        return ERANGE;
    }
    core::ptr::copy_nonoverlapping(path.as_ptr(), buf, n + 1);
    0
}

static mut TTYNAME: [u8; 256] = [0; 256];

#[no_mangle]
pub unsafe extern "C" fn ttyname(fd: i32) -> *mut u8 {
    let buf = core::ptr::addr_of_mut!(TTYNAME) as *mut u8;
    match ttyname_r(fd, buf, 256) {
        0 => buf,
        e => {
            set_errno(e);
            null_mut()
        }
    }
}

// ---------------------------------------------------------------------------------
// File times
// ---------------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn utimensat(dirfd: i32, path: *const u8, times: *const u8, flags: i32) -> i32 {
    let r = libbreenix::raw::syscall4(nr::UTIMENSAT, dirfd as i64 as u64, path as u64, times as u64, flags as u64);
    crate::syscall_result_to_c_int(r as i64)
}

#[no_mangle]
pub unsafe extern "C" fn futimens(fd: i32, times: *const u8) -> i32 {
    utimensat(fd, null(), times, 0)
}

/// Microsecond times as nanosecond ones; EINVAL for a microsecond count out of range.
unsafe fn from_timevals(tv: *const Timeval, out: &mut [Timespec; 2]) -> Result<*const u8, ()> {
    if tv.is_null() {
        return Ok(null());
    }
    for (i, slot) in out.iter_mut().enumerate() {
        let t = *tv.add(i);
        if !(0..1_000_000).contains(&t.tv_usec) {
            set_errno(EINVAL);
            return Err(());
        }
        *slot = Timespec { tv_sec: t.tv_sec, tv_nsec: t.tv_usec * 1000 };
    }
    Ok(out.as_ptr() as *const u8)
}

#[no_mangle]
pub unsafe extern "C" fn utimes(path: *const u8, tv: *const u8) -> i32 {
    let mut ts = [Timespec { tv_sec: 0, tv_nsec: 0 }; 2];
    match from_timevals(tv as *const Timeval, &mut ts) {
        Ok(times) => utimensat(AT_FDCWD, path, times, 0),
        Err(()) => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn lutimes(path: *const u8, tv: *const u8) -> i32 {
    let mut ts = [Timespec { tv_sec: 0, tv_nsec: 0 }; 2];
    match from_timevals(tv as *const Timeval, &mut ts) {
        Ok(times) => utimensat(AT_FDCWD, path, times, AT_SYMLINK_NOFOLLOW),
        Err(()) => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn futimes(fd: i32, tv: *const u8) -> i32 {
    let mut ts = [Timespec { tv_sec: 0, tv_nsec: 0 }; 2];
    match from_timevals(tv as *const Timeval, &mut ts) {
        Ok(times) => utimensat(fd, null(), times, 0),
        Err(()) => -1,
    }
}

/// utime: whole-second times from a struct utimbuf, or the current time for null.
#[no_mangle]
pub unsafe extern "C" fn utime(path: *const u8, times: *const [i64; 2]) -> i32 {
    if times.is_null() {
        return utimensat(AT_FDCWD, path, null(), 0);
    }
    let t = *times;
    let ts = [Timespec { tv_sec: t[0], tv_nsec: 0 }, Timespec { tv_sec: t[1], tv_nsec: 0 }];
    utimensat(AT_FDCWD, path, ts.as_ptr() as *const u8, 0)
}

// ---------------------------------------------------------------------------------
// Process times, process control and assertion failures
// ---------------------------------------------------------------------------------

mod nr_more {
    #[cfg(target_arch = "aarch64")]
    pub const TIMES: u64 = 153;
    #[cfg(target_arch = "x86_64")]
    pub const TIMES: u64 = 100;
}

/// times: the process's and its waited-for children's CPU times in clock ticks, and
/// the elapsed ticks since an arbitrary point.
#[no_mangle]
pub unsafe extern "C" fn times(buf: *mut u8) -> i64 {
    let r = libbreenix::raw::syscall1(nr_more::TIMES, buf as u64) as i64;
    if (-4095..0).contains(&r) {
        set_errno(-r as i32);
        return -1;
    }
    r
}

/// prctl(2)'s requests about the child subreaper, a parent's end, the thread's name, capabilities,
/// no_new_privs, and seccomp. Each reads the arguments its page gives it, and an unsupported
/// request does not read any (C17 7.16.1.1).
#[no_mangle]
pub unsafe extern "C" fn prctl(option: i32, mut args: ...) -> i32 {
    use libbreenix::process as pr;
    let longs = match option {
        pr::PR_SET_CHILD_SUBREAPER | pr::PR_GET_CHILD_SUBREAPER | pr::PR_GET_SECUREBITS | pr::PR_GET_SECCOMP => 0,
        pr::PR_GET_PDEATHSIG | pr::PR_GET_KEEPCAPS | pr::PR_GET_DUMPABLE | pr::PR_SET_NAME | pr::PR_GET_NAME => 0,
        pr::PR_SET_PDEATHSIG | pr::PR_SET_DUMPABLE | pr::PR_SET_KEEPCAPS | pr::PR_CAPBSET_READ | pr::PR_CAPBSET_DROP => 1,
        pr::PR_SET_SECUREBITS | pr::PR_SET_SECCOMP => 1,
        pr::PR_SET_NO_NEW_PRIVS | pr::PR_GET_NO_NEW_PRIVS | pr::PR_CAP_AMBIENT => 4,
        _ => { set_errno(ENOSYS); return -1; }
    };
    let mut given = [0u64; 4];
    match option {
        pr::PR_SET_CHILD_SUBREAPER => given[0] = args.arg::<i32>() as u64,
        pr::PR_GET_CHILD_SUBREAPER | pr::PR_GET_PDEATHSIG => given[0] = args.arg::<*mut i32>() as u64,
        pr::PR_SET_NAME | pr::PR_GET_NAME => given[0] = args.arg::<*mut u8>() as u64,
        _ => for slot in &mut given[..longs] { *slot = args.arg::<i64>() as u64; }
    }
    // PR_SET_SECCOMP(2const): the filter mode (2) has a struct sock_fprog
    // pointer after it, and strict mode has nothing.
    if option == pr::PR_SET_SECCOMP && given[0] == 2 {
        given[1] = args.arg::<*const SockFprog>() as u64;
    }
    let [a, b, c, d] = given;
    if matches!(option, pr::PR_SET_CHILD_SUBREAPER | pr::PR_GET_CHILD_SUBREAPER) {
        return crate::syscall_result_to_c_int(pr::child_subreaper(option, a));
    }
    let result = libbreenix::raw::syscall5(libbreenix::syscall::nr::PRCTL, option as u64, a, b, c, d);
    crate::syscall_result_to_c_int(result as i64)
}

/// struct sock_filter of seccomp(2): one filter instruction.
#[repr(C)]
pub struct SockFilter {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

/// struct sock_fprog of seccomp(2): how many instructions, and the first.
#[repr(C)]
pub struct SockFprog {
    pub len: u16,
    pub filter: *mut SockFilter,
}

extern "C" {
    fn abort() -> !;
}

/// Write `parts` to standard error with write(2), so the report does not depend on
/// stdio's state.
unsafe fn write_stderr(parts: &[&[u8]]) {
    for part in parts {
        let mut rest = *part;
        while !rest.is_empty() {
            let n = crate::write(2, rest.as_ptr(), rest.len());
            if n <= 0 {
                return;
            }
            rest = &rest[n as usize..];
        }
    }
}

/// The digits of `n`, without a sign.
fn decimal(n: i32, digits: &mut [u8; 12]) -> &[u8] {
    let mut n = n.unsigned_abs();
    let mut i = digits.len();
    loop {
        i -= 1;
        digits[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            return &digits[i..];
        }
    }
}

/// The failure path of assert (include/assert.h).
#[no_mangle]
pub unsafe extern "C" fn __breenix_assert_fail(expr: *const u8, file: *const u8, line: i32, func: *const u8) -> ! {
    let text = |p: *const u8| if p.is_null() { &b"?"[..] } else { core::slice::from_raw_parts(p, c_len(p)) };
    write_stderr(&[text(file), b":", decimal(line, &mut [0; 12]), b": ", text(func), b": assertion failed: ", text(expr), b"\n"]);
    abort()
}

// ---------------------------------------------------------------------------------
// Device nodes and vfork
// ---------------------------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn mknodat(dirfd: i32, path: *const u8, mode: u32, dev: u64) -> i32 {
    let r = libbreenix::raw::syscall4(libbreenix::syscall::nr::MKNODAT, dirfd as i64 as u64, path as u64,
                                      mode as u64, dev);
    crate::syscall_result_to_c_int(r as i64)
}

#[no_mangle]
pub unsafe extern "C" fn mknod(path: *const u8, mode: u32, dev: u64) -> i32 {
    mknodat(AT_FDCWD, path, mode, dev)
}

/// vfork: a fork. Everything a vfork child may do (POSIX: only _exit or an exec
/// function) behaves the same in a forked child, which simply does not borrow the
/// parent's memory while it runs.
#[no_mangle]
pub extern "C" fn vfork() -> i32 {
    crate::fork()
}

// ---------------------------------------------------------------------------------
// Resource limits and setting clocks
// ---------------------------------------------------------------------------------

/// prlimit: get and/or set a process's resource limit (pid 0 is the caller).
#[no_mangle]
pub unsafe extern "C" fn prlimit(pid: i32, resource: i32, new: *const [u64; 2], old: *mut [u64; 2]) -> i32 {
    let r = libbreenix::raw::syscall4(libbreenix::syscall::nr::PRLIMIT64, pid as i64 as u64, resource as u64,
                                      new as u64, old as u64);
    crate::syscall_result_to_c_int(r as i64)
}

#[no_mangle]
pub unsafe extern "C" fn setrlimit(resource: i32, rlim: *const [u64; 2]) -> i32 {
    prlimit(0, resource, rlim, null_mut())
}


// ---------------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------------

/// creat: open for writing only, made or emptied. A cancellation point.
#[no_mangle]
pub unsafe extern "C" fn creat(path: *const u8, mode: u32) -> i32 {
    const O_WRONLY: i32 = 1;
    const O_TRUNC: i32 = 0o1000;
    crate::open_point(path, O_WRONLY | O_CREAT | O_TRUNC, mode)
}

/// struct flock of <fcntl.h>.
#[repr(C)]
struct Flock {
    kind: i16,
    whence: i16,
    start: i64,
    len: i64,
    pid: i32,
}

/// lockf: a write lock of fcntl on the bytes from the file's offset on. F_LOCK is a
/// cancellation point.
#[no_mangle]
pub unsafe extern "C" fn lockf(fd: i32, function: i32, size: i64) -> i32 {
    // F_ULOCK, F_LOCK, F_TLOCK, and F_TEST of <unistd.h>.
    const FUNCTIONS: [(i32, i16); 4] = [(F_SETLK, F_UNLCK), (F_SETLKW, F_WRLCK), (F_SETLK, F_WRLCK), (F_GETLK, F_WRLCK)];
    const F_GETLK: i32 = 5;
    const F_SETLK: i32 = 6;
    const F_SETLKW: i32 = 7;
    const F_WRLCK: i16 = 1;
    const F_UNLCK: i16 = 2;
    const SEEK_CUR: i16 = 1;
    let Some(&(command, kind)) = usize::try_from(function).ok().and_then(|at| FUNCTIONS.get(at)) else {
        set_errno(EINVAL);
        return -1;
    };
    let mut lock = Flock { kind, whence: SEEK_CUR, start: 0, len: size, pid: 0 };
    if crate::fcntl(fd, command, &mut lock as *mut Flock as u64) < 0 {
        return -1;
    }
    // F_GETLK changes the type unless another process holds none of the bytes.
    if command == F_GETLK && lock.kind != F_UNLCK {
        set_errno(EACCES);
        return -1;
    }
    0
}

/// syncfs(2).
#[no_mangle]
pub unsafe extern "C" fn syncfs(fd: i32) -> i32 {
    crate::syscall_result_to_c_int(libbreenix::raw::syscall1(libbreenix::syscall::nr::SYNCFS, fd as u64) as i64)
}

/// swab: exchange the bytes of each pair. The last byte of an odd count stays out.
#[no_mangle]
pub unsafe extern "C" fn swab(from: *const u8, to: *mut u8, count: isize) {
    for at in (0..count & !1).step_by(2) {
        let pair = from.offset(at).cast::<[u8; 2]>().read();
        to.offset(at).cast::<[u8; 2]>().write([pair[1], pair[0]]);
    }
}

// ---------------------------------------------------------------------------------
// Unique temporary files and directories
// ---------------------------------------------------------------------------------

const EEXIST: i32 = 17;
const O_RDWR: i32 = 2;
const O_CREAT: i32 = 0o100;
const O_EXCL: i32 = 0o200;
/// The flags mkostemp's caller may add (O_APPEND, O_CLOEXEC, O_SYNC and the like);
/// the access mode, creation and truncation flags are mkostemp's own.
const O_CALLER_FLAGS_MASK: i32 = !(0o3 | O_CREAT | O_EXCL | 0o1000);
const LETTERS: &[u8; 62] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// Replace the `XXXXXX` that ends the first `len - suffix` bytes of `template` with
/// random letters and digits until `create` succeeds, trying names until one does not
/// exist (EEXIST). EINVAL when the template does not end that way.
unsafe fn make_unique(template: *mut u8, suffix: usize, create: &dyn Fn(*const u8) -> i32) -> i32 {
    let len = c_len(template);
    if len < 6 + suffix {
        set_errno(EINVAL);
        return -1;
    }
    let xs = template.add(len - suffix - 6);
    if core::slice::from_raw_parts(xs, 6) != b"XXXXXX" {
        set_errno(EINVAL);
        return -1;
    }
    for _ in 0..1000 {
        let mut random = [0u8; 6];
        // Temporary names must work before the entropy pool is ready.
        if crate::getrandom(random.as_mut_ptr(), 6, libbreenix::syscall::GRND_INSECURE) != 6 {
            return -1;
        }
        for (i, r) in random.iter().enumerate() {
            *xs.add(i) = LETTERS[*r as usize % LETTERS.len()];
        }
        let result = create(template);
        if result >= 0 || crate::pthread::errno() != EEXIST {
            return result;
        }
    }
    set_errno(EEXIST);
    -1
}

#[no_mangle]
pub unsafe extern "C" fn mkostemps(template: *mut u8, suffix: i32, flags: i32) -> i32 {
    if suffix < 0 {
        set_errno(EINVAL);
        return -1;
    }
    let flags = (flags & O_CALLER_FLAGS_MASK) | O_RDWR | O_CREAT | O_EXCL;
    make_unique(template, suffix as usize, &|path| crate::open(path, flags, 0o600))
}

#[no_mangle]
pub unsafe extern "C" fn mkostemp(template: *mut u8, flags: i32) -> i32 {
    mkostemps(template, 0, flags)
}

#[no_mangle]
pub unsafe extern "C" fn mkstemps(template: *mut u8, suffix: i32) -> i32 {
    mkostemps(template, suffix, 0)
}

#[no_mangle]
pub unsafe extern "C" fn mkstemp(template: *mut u8) -> i32 {
    mkostemps(template, 0, 0)
}

#[no_mangle]
pub unsafe extern "C" fn mkdtemp(template: *mut u8) -> *mut u8 {
    if make_unique(template, 0, &|path| crate::mkdir(path, 0o700)) < 0 {
        return null_mut();
    }
    template
}
