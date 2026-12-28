//! ftw and nftw (POSIX.1-2024 XSH ftw(), nftw(); ftw(3)).
//!
//! The names of a directory are read before the walk enters any of them, so at
//! most one directory is open at a time, whatever the depth, and each limit that
//! the caller gives is kept.

use core::ffi::{c_void, CStr};
use core::ptr::null_mut;

use crate::pthread::{errno, set_errno};
use crate::search::{tsearch, Node};

const ENOENT: i32 = 2;
const ENOMEM: i32 = 12;
const EACCES: i32 = 13;
const EINVAL: i32 = 22;

// <ftw.h>
const FTW_F: i32 = 0;
const FTW_D: i32 = 1;
const FTW_DNR: i32 = 2;
const FTW_NS: i32 = 3;
const FTW_SL: i32 = 4;
const FTW_DP: i32 = 5;
const FTW_SLN: i32 = 6;
const FTW_PHYS: i32 = 1;
const FTW_MOUNT: i32 = 2;
const FTW_DEPTH: i32 = 4;
const FTW_CHDIR: i32 = 8;

const AT_FDCWD: i32 = -100;
const AT_SYMLINK_NOFOLLOW: i32 = 0x100;
#[cfg(target_arch = "x86_64")]
const O_DIRECTORY: i32 = 0o200000;
#[cfg(target_arch = "aarch64")]
const O_DIRECTORY: i32 = 0o40000;
const O_CLOEXEC: i32 = 0o2000000;
const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFLNK: u32 = 0o120000;

/// `struct stat`, of which the walk reads three members.
#[repr(C)]
struct Stat([u64; 18]);

impl Stat {
    fn mode(&self) -> u32 {
        // st_mode is at byte 24, or on ARM64 at byte 16.
        self.0[if cfg!(target_arch = "x86_64") { 3 } else { 2 }] as u32 & S_IFMT
    }

    /// st_dev and st_ino.
    fn file(&self) -> [u64; 2] {
        [self.0[0], self.0[1]]
    }
}

#[repr(C)]
pub struct Ftw {
    base: i32,
    level: i32,
}

type Visit = unsafe extern "C" fn(*const u8, *const c_void, i32) -> i32;
type VisitNew = unsafe extern "C" fn(*const u8, *const c_void, i32, *mut Ftw) -> i32;

#[derive(Clone, Copy)]
enum Report {
    Ftw(Visit),
    Nftw(VisitNew),
}

/// Bytes that grow, and are freed at the end of their scope.
struct Buffer {
    data: *mut u8,
    len: usize,
    room: usize,
}

impl Buffer {
    const fn new() -> Self {
        Buffer { data: null_mut(), len: 0, room: 0 }
    }

    /// Add `text` and a null byte after it, which does not count.
    unsafe fn add(&mut self, text: &[u8]) -> Result<(), Stop> {
        let need = self.len + text.len() + 1;
        if need > self.room {
            let room = need.next_power_of_two().max(256);
            let data = crate::realloc(self.data, room);
            if data.is_null() {
                set_errno(ENOMEM);
                return Err(Stop(-1));
            }
            (self.data, self.room) = (data, room);
        }
        core::ptr::copy_nonoverlapping(text.as_ptr(), self.data.add(self.len), text.len());
        self.truncate(self.len + text.len());
        Ok(())
    }

    /// Keep the first `len` bytes, and put a null byte after them.
    unsafe fn truncate(&mut self, len: usize) {
        self.len = len;
        *self.data.add(len) = 0;
    }

    unsafe fn bytes(&self) -> &[u8] {
        if self.len == 0 { &[] } else { core::slice::from_raw_parts(self.data, self.len) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: data is null or an allocation of this buffer.
        unsafe { crate::free(self.data) };
    }
}

/// The value with which the walk ends early.
struct Stop(i32);

/// The directory that holds an object: its number in the walk, and how much of
/// the path names it.
#[derive(Clone, Copy)]
struct Holder {
    number: u64,
    path: usize,
}

struct Walk {
    report: Report,
    flags: i32,
    /// The directory where the walk began, open when it changes directories.
    start: i32,
    /// The number of the current directory, and of the last one that was read.
    current: u64,
    directories: u64,
    path: Buffer,
    device: u64,
    /// The directories that a walk which follows links has been to.
    seen: *mut Node,
}

unsafe extern "C" fn compare_files(a: *const c_void, b: *const c_void) -> i32 {
    (*a.cast::<[u64; 2]>()).cmp(&*b.cast::<[u64; 2]>()) as i32
}

impl Walk {
    fn has(&self, flag: i32) -> bool {
        self.flags & flag != 0
    }

    unsafe fn stat(&self, stat: &mut Stat, flags: i32) -> Result<(), i32> {
        match crate::files::fstatat(self.start, self.path.data, (stat as *mut Stat).cast(), flags) {
            0 => Ok(()),
            _ => Err(errno()),
        }
    }

    /// With FTW_CHDIR, make the directory that holds an object the current one.
    unsafe fn change_to(&mut self, holder: Holder) -> Result<(), Stop> {
        if !self.has(FTW_CHDIR) || self.current == holder.number {
            return Ok(());
        }
        let mut done = crate::fchdir(self.start) == 0;
        if done && holder.path > 0 {
            let after = self.path.data.add(holder.path);
            let kept = after.replace(0);
            done = crate::chdir(self.path.data) == 0;
            *after = kept;
        }
        self.current = holder.number;
        if done { Ok(()) } else { Err(Stop(-1)) }
    }

    unsafe fn tell(&mut self, stat: &Stat, kind: i32, holder: Holder, level: i32) -> Result<(), Stop> {
        self.change_to(holder)?;
        let stat = (stat as *const Stat).cast();
        let status = match self.report {
            Report::Ftw(visit) => visit(self.path.data, stat, if kind == FTW_SLN { FTW_NS } else { kind }),
            Report::Nftw(visit) => visit(self.path.data, stat, kind, &mut Ftw { base: holder.path as i32, level }),
        };
        if status == 0 { Ok(()) } else { Err(Stop(status)) }
    }

    /// Whether a walk that follows links has come to this directory before.
    unsafe fn been_to(&mut self, stat: &Stat) -> Result<bool, Stop> {
        let file = crate::malloc(size_of::<[u64; 2]>()).cast::<[u64; 2]>();
        if !file.is_null() {
            file.write(stat.file());
            let node = tsearch(file.cast(), &mut self.seen, compare_files);
            if !node.is_null() && *node.cast::<*mut [u64; 2]>() == file {
                return Ok(false);
            }
            crate::free(file.cast());
            if !node.is_null() {
                return Ok(true);
            }
        }
        set_errno(ENOMEM);
        Err(Stop(-1))
    }

    /// Report the object at the path, and what is below it.
    unsafe fn visit(&mut self, holder: Holder, level: i32) -> Result<(), Stop> {
        let mut stat = Stat([0; 18]);
        let physical = if self.has(FTW_PHYS) { AT_SYMLINK_NOFOLLOW } else { 0 };
        let mut kind = FTW_F;
        if let Err(error) = self.stat(&mut stat, physical) {
            // A link to nothing is there itself.
            if error == ENOENT && physical == 0 && self.stat(&mut stat, AT_SYMLINK_NOFOLLOW).is_ok() {
                kind = FTW_SLN;
            } else if level > 0 && matches!(error, EACCES | ENOENT) {
                kind = FTW_NS;
            } else {
                set_errno(error);
                return Err(Stop(-1));
            }
        }
        if kind != FTW_NS && self.has(FTW_MOUNT) {
            if level == 0 {
                self.device = stat.file()[0];
            } else if stat.file()[0] != self.device {
                return Ok(());
            }
        }
        if kind == FTW_F && stat.mode() == S_IFDIR {
            return self.directory(&stat, holder, level);
        }
        if kind == FTW_F && stat.mode() == S_IFLNK {
            kind = FTW_SL;
        }
        self.tell(&stat, kind, holder, level)
    }

    unsafe fn directory(&mut self, stat: &Stat, holder: Holder, level: i32) -> Result<(), Stop> {
        if !self.has(FTW_PHYS) && self.been_to(stat)? {
            return Ok(());
        }
        let fd = crate::openat(self.start, self.path.data, O_DIRECTORY | O_CLOEXEC, 0);
        if fd < 0 {
            return if errno() == EACCES { self.tell(stat, FTW_DNR, holder, level) } else { Err(Stop(-1)) };
        }
        let mut names = Buffer::new();
        let mut read = if self.has(FTW_DEPTH) { Ok(()) } else { self.tell(stat, FTW_D, holder, level) };
        if read.is_ok() {
            read = read_names(fd, &mut names);
        }
        let error = errno();
        crate::close(fd);
        set_errno(error);
        read?;

        let length = self.path.len;
        self.directories += 1;
        let number = self.directories;
        // The root's own name ends with the slash.
        let slash: &[u8] = if self.path.bytes().ends_with(b"/") { b"" } else { b"/" };
        let inside = Holder { number, path: length + slash.len() };
        for name in names.bytes().split(|&b| b == 0).filter(|name| !name.is_empty()) {
            self.path.add(slash)?;
            self.path.add(name)?;
            self.visit(inside, level + 1)?;
            self.path.truncate(length);
        }
        if self.has(FTW_DEPTH) { self.tell(stat, FTW_DP, holder, level) } else { Ok(()) }
    }
}

/// The names in the directory open on `fd`, each with a null byte after it.
unsafe fn read_names(fd: i32, names: &mut Buffer) -> Result<(), Stop> {
    let mut records = [0u64; 512];
    loop {
        let len = crate::getdents64(fd, records.as_mut_ptr().cast(), size_of_val(&records));
        if len <= 0 {
            return if len == 0 { Ok(()) } else { Err(Stop(-1)) };
        }
        let mut at = 0;
        while at < len as usize {
            // d_reclen is at byte 16 of a record, and d_name at byte 19.
            let record = records.as_ptr().cast::<u8>().add(at);
            at += usize::from(record.add(16).cast::<u16>().read_unaligned());
            let name = CStr::from_ptr(record.add(19).cast()).to_bytes();
            if name != b"." && name != b".." {
                names.add(name)?;
                names.len += 1;
            }
        }
    }
}

unsafe fn walk(path: *const u8, report: Report, flags: i32) -> i32 {
    let mut path = CStr::from_ptr(path.cast()).to_bytes();
    while path.len() > 1 && path.ends_with(b"/") {
        path = &path[..path.len() - 1];
    }
    if path.is_empty() {
        set_errno(ENOENT);
        return -1;
    }
    let base = path.iter().rposition(|&b| b == b'/').map_or(0, |slash| slash + 1);
    let saved = errno();
    let start = if flags & FTW_CHDIR == 0 {
        AT_FDCWD
    } else {
        match crate::open(c".".as_ptr().cast(), O_DIRECTORY | O_CLOEXEC, 0) {
            fd if fd < 0 => return -1,
            fd => fd,
        }
    };
    // Number 0 is the directory where the walk began, and 1 the one that holds
    // its first object.
    let mut walk = Walk {
        report, flags, start, current: 0, directories: 1, path: Buffer::new(), device: 0, seen: null_mut(),
    };
    let holder = Holder { number: u64::from(base > 0), path: base };
    let mut result = walk.path.add(path).and_then(|()| walk.visit(holder, 0));
    let mut error = if matches!(result, Err(Stop(-1))) { errno() } else { saved };
    if start >= 0 {
        if walk.current != 0 && crate::fchdir(start) != 0 && result.is_ok() {
            error = errno();
            result = Err(Stop(-1));
        }
        crate::close(start);
    }
    while !walk.seen.is_null() {
        let file = *walk.seen.cast::<*mut u8>();
        crate::search::tdelete(file.cast(), &mut walk.seen, compare_files);
        crate::free(file);
    }
    drop(walk);
    set_errno(error);
    result.map_or_else(|Stop(status)| status, |()| 0)
}

#[no_mangle]
pub unsafe extern "C" fn ftw(path: *const u8, visit: Visit, _limit: i32) -> i32 {
    walk(path, Report::Ftw(visit), 0)
}

#[no_mangle]
pub unsafe extern "C" fn nftw(path: *const u8, visit: VisitNew, _limit: i32, flags: i32) -> i32 {
    if flags & !(FTW_PHYS | FTW_MOUNT | FTW_DEPTH | FTW_CHDIR) != 0 {
        set_errno(EINVAL);
        return -1;
    }
    walk(path, Report::Nftw(visit), flags)
}
