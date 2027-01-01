//! mount(2)'s `mountflags` word and tmpfs(5)'s option string, as pure parsing.
//!
//! The flag names and what each selects are mount(2)'s; their values are the
//! Linux system call ABI's, which the `mount` command already passes.
use crate::fs::{attrs::{inode_flags, MountFlags}, errno::Errno, vfs::mount_table::Kind};
use crate::syscall::errno::{EINVAL, ENOMEM};
use alloc::vec::Vec;

/// mount(2): mount read-only.
pub const MS_RDONLY: u64 = 1;
/// mount(2): ignore set-user-ID and set-group-ID bits at exec.
pub const MS_NOSUID: u64 = 2;
/// mount(2): no access to device special files.
pub const MS_NODEV: u64 = 4;
/// mount(2): no program execution.
pub const MS_NOEXEC: u64 = 8;
/// mount(2): change the flags and data of an existing mount.
pub const MS_REMOUNT: u64 = 0x20;
/// mount(2): make a directory subtree visible at another point.
pub const MS_BIND: u64 = 0x1000;
/// mount(2): relocate an existing mount.
pub const MS_MOVE: u64 = 0x2000;
/// mount(2): suppress kernel log messages. Accepted and ignored.
const MS_SILENT: u64 = 0x8000;
/// mount(2): the access-time policy this kernel already applies. Accepted
/// and ignored.
const MS_RELATIME: u64 = 1 << 21;
/// mount(2): how mounts and unmounts spread (`Kind`).
const MS_UNBINDABLE: u64 = 1 << 17;
const MS_PRIVATE: u64 = 1 << 18;
const MS_SLAVE: u64 = 1 << 19;
const MS_SHARED: u64 = 1 << 20;
const PROPAGATION: u64 = MS_UNBINDABLE | MS_PRIVATE | MS_SLAVE | MS_SHARED;
/// mount(2): MS_REC, which asks a bind, or a change of propagation type, for the
/// submounts as well.
const MS_REC: u64 = 0x4000;
/// mount(2): MS_MGC_VAL, in the top 16 bits of a 32-bit word, "is ignored if
/// specified".
const MS_MGC_VAL: u64 = 0xc0ed_0000;

/// mount(2): MS_NOATIME and MS_NODIRATIME.
const MS_NOATIME: u64 = 0x400;
const MS_NODIRATIME: u64 = 0x800;

const PER_MOUNT: u64 = MS_RDONLY | MS_NOSUID | MS_NODEV | MS_NOEXEC | MS_NOATIME | MS_NODIRATIME;

/// mount(2): MS_SYNCHRONOUS, MS_DIRSYNC, and MS_LAZYTIME, with their names in mount(8).
const DISK: [(u64, &[u8]); 3] = [(16, b",sync"), (128, b",dirsync"), (1 << 25, b",lazytime")];

/// The flags that only a filesystem on a disk takes, and the word without them.
/// A bind and a move ignore them.
pub fn disk_flags(word: u64) -> (u64, u64) {
    let all = DISK.iter().fold(0, |all, (flag, _)| all | flag);
    (word & all, word & !all)
}

/// `disk_flags` as options of the filesystem, each after a comma.
pub fn disk_words(flags: u64) -> Result<Vec<u8>, Errno> {
    let mut words = Vec::new();
    for (flag, name) in DISK {
        if flags & flag != 0 {
            words.try_reserve(name.len()).map_err(|_| Errno(ENOMEM))?;
            words.extend_from_slice(name);
        }
    }
    Ok(words)
}

/// The option `word` of a mount that has asked for `flags` so far
/// (`FileSystem::sync_flags`): what it asks for then, or None for another option.
fn at_once(word: &[u8], flags: u32) -> Option<u32> {
    let flags = match word {
        b"sync" => flags | inode_flags::SYNC,
        b"dirsync" => flags | inode_flags::DIRSYNC,
        b"async" => flags & !inode_flags::SYNC,
        _ => return None,
    };
    inode_flags::note(flags);
    Some(flags)
}

/// `FileSystem::sync_flags` of a filesystem that takes no other options.
pub fn sync_flags(data: &[u8]) -> Result<u32, Errno> {
    let words = data.split(|byte| *byte == b',').filter(|word| !word.is_empty());
    words.into_iter().try_fold(0, |flags, word| at_once(word, flags).ok_or(Errno(EINVAL)))
}

/// What a mount of ext2, ext3, or ext4 asks for (ext4(5)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskWords {
    pub read_only: bool,
    pub noatime: bool,
    /// Do not look into a journal that was left with work to do.
    pub noload: bool,
    /// `FileSystem::sync_flags`.
    pub sync: u32,
}

impl DiskWords {
    /// EINVAL for an option that is not known, or that asks for what is not
    /// done. The others say how it is here: data and metadata are written at
    /// once, and a filesystem with an error takes no more writes.
    pub fn parse(data: &[u8], read_only: bool) -> Result<Self, Errno> {
        let mut words = Self { read_only, ..Self::default() };
        for word in data.split(|byte| *byte == b',').filter(|word| !word.is_empty()) {
            if let Some(sync) = at_once(word, words.sync) {
                words.sync = sync;
                continue;
            }
            match word {
                b"noatime" => words.noatime = true,
                b"atime" | b"relatime" => words.noatime = false,
                b"noload" | b"norecovery" => words.noload = true,
                b"nodiratime" | b"diratime" | b"lazytime" | b"nolazytime"
                | b"errors=continue" | b"errors=remount-ro" | b"bsddf" | b"check=none" | b"nocheck"
                | b"nogrpid" | b"sysvgroups" | b"noacl" | b"nouser_xattr" | b"noquota" | b"orlov" | b"oldalloc"
                | b"resuid=0" | b"resgid=0" | b"nodiscard" | b"block_validity"
                | b"data=ordered" | b"data=journal" | b"data=writeback"
                | b"barrier" | b"nobarrier" | b"barrier=0" | b"barrier=1" => {}
                _ => {
                    number(word.strip_prefix(b"commit=").ok_or(Errno(EINVAL))?, 10)?;
                }
            }
        }
        Ok(words)
    }
}

/// How FAT names without a long form are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// As Windows NT and its successors note it, in two bits of the entry.
    AsIs,
    Lower,
    Upper,
}

/// What a mount of a FAT filesystem asks for (mount(8), "Mount options for
/// fat" and "for vfat").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FatOptions {
    pub uid: u32,
    pub gid: u32,
    /// The permission bits that no file, and no directory, has.
    pub fmask: u32,
    pub dmask: u32,
    pub shown: Shown,
    /// Only names that end in EXE, COM, or BAT are programs.
    pub showexec: bool,
    /// Say yes to a change of owner or mode that the format cannot keep.
    pub quiet: bool,
    /// How many seconds the times on the disk are ahead of UTC.
    pub offset: i64,
    pub noatime: bool,
    /// `FileSystem::sync_flags`.
    pub sync: u32,
}

impl FatOptions {
    /// "The default is the uid and gid of the current process", and its umask.
    pub fn of(uid: u32, gid: u32, umask: u32) -> Self {
        let mask = umask & 0o777;
        Self { uid, gid, fmask: mask, dmask: mask, shown: Shown::AsIs, showexec: false, quiet: false, offset: 0, noatime: false, sync: 0 }
    }

    /// EINVAL for an option that is not known, or that asks for what is not
    /// done. Others say how it is here.
    pub fn parse(data: &[u8], base: Self) -> Result<Self, Errno> {
        let mut options = base;
        let mask = |value| match number(value, 8)? {
            mask @ 0..=0o777 => Ok(mask as u32),
            _ => Err(Errno(EINVAL)),
        };
        for word in data.split(|byte| *byte == b',').filter(|word| !word.is_empty()) {
            if let Some(sync) = at_once(word, options.sync) {
                options.sync = sync;
                continue;
            }
            let (name, value) = match word.iter().position(|byte| *byte == b'=') {
                Some(at) => (&word[..at], Some(&word[at + 1..])),
                None => (word, None),
            };
            match (name, value) {
                (b"uid", Some(value)) => options.uid = id(value)?,
                (b"gid", Some(value)) => options.gid = id(value)?,
                (b"umask", Some(value)) => (options.fmask, options.dmask) = (mask(value)?, mask(value)?),
                (b"fmask", Some(value)) => options.fmask = mask(value)?,
                (b"dmask", Some(value)) => options.dmask = mask(value)?,
                (b"shortname", Some(value)) => {
                    options.shown = match value {
                        b"mixed" | b"winnt" => Shown::AsIs,
                        b"lower" => Shown::Lower,
                        b"win95" => Shown::Upper,
                        _ => return Err(Errno(EINVAL)),
                    }
                }
                (b"showexec", None) => options.showexec = true,
                (b"quiet", None) => options.quiet = true,
                (b"tz", Some(b"UTC")) => options.offset = 0,
                (b"time_offset", Some(value)) => {
                    let (sign, minutes) = match value.strip_prefix(b"-") {
                        Some(minutes) => (-1, minutes),
                        None => (1, value),
                    };
                    let minutes = number(minutes, 10)?;
                    if minutes > 24 * 60 {
                        return Err(Errno(EINVAL));
                    }
                    options.offset = sign * minutes as i64 * 60;
                }
                (b"noatime", None) => options.noatime = true,
                (b"atime" | b"relatime", None) => options.noatime = false,
                (b"utf8" | b"uni_xlate" | b"nodiratime" | b"diratime" | b"lazytime" | b"nolazytime", None)
                | (b"flush" | b"nodiscard" | b"nodots" | b"usefree", None)
                | (b"utf8", Some(b"1" | b"true" | b"yes"))
                | (b"iocharset", Some(b"utf8"))
                | (b"codepage", Some(b"437"))
                | (b"check", Some(b"n" | b"normal" | b"r" | b"relaxed"))
                | (b"errors", Some(b"remount-ro")) => {}
                _ => return Err(Errno(EINVAL)),
            }
        }
        Ok(options)
    }

    /// The options as /proc/mounts shows them.
    pub fn show(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        if self.noatime {
            out.write_str(",noatime")?;
        }
        if self.uid != 0 {
            write!(out, ",uid={}", self.uid)?;
        }
        if self.gid != 0 {
            write!(out, ",gid={}", self.gid)?;
        }
        let shown = match self.shown {
            Shown::AsIs => "mixed",
            Shown::Lower => "lower",
            Shown::Upper => "win95",
        };
        write!(out, ",fmask={:04o},dmask={:04o},codepage=437,iocharset=utf8,shortname={}", self.fmask, self.dmask, shown)?;
        for (on, name) in [(self.showexec, ",showexec"), (self.quiet, ",quiet")] {
            out.write_str(if on { name } else { "" })?;
        }
        if self.offset != 0 {
            write!(out, ",time_offset={}", self.offset / 60)?;
        }
        out.write_str(",errors=remount-ro")
    }
}

/// The propagation type that is asked for by one of its four flags.
pub fn propagation(flag: u64) -> Option<Kind> {
    match flag {
        MS_SHARED => Some(Kind::Shared),
        MS_PRIVATE => Some(Kind::Private),
        MS_SLAVE => Some(Kind::Slave),
        MS_UNBINDABLE => Some(Kind::Unbindable),
        _ => None,
    }
}

/// The one operation a call asks for (mount(2), DESCRIPTION).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    New,
    /// MS_REMOUNT; with MS_BIND, `mount_only`: the per-mount flags alone. `times`: the word has
    /// an access-time flag.
    Remount { mount_only: bool, times: bool },
    /// MS_SHARED, MS_PRIVATE, MS_UNBINDABLE, or MS_SLAVE; with `below` for the mounts on that
    /// one too (MS_REC).
    Propagation { to: Kind, below: bool },
    /// With `below`, the mounts below the directory too (MS_REC).
    Bind { below: bool },
    Move,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub operation: Operation,
    /// The per-mount flags the word carries. A bind and a move ignore them.
    pub flags: MountFlags,
}

/// Decode `word`. A bit that would ask for a behavior this kernel does not
/// have is EINVAL rather than silently dropped, except under a bind and a
/// move, where mount(2) says the remaining bits are ignored.
pub fn parse(word: u64) -> Result<Request, Errno> {
    let word = if word & 0xffff_0000 == MS_MGC_VAL { word & !MS_MGC_VAL } else { word };
    let flags = MountFlags {
        read_only: word & MS_RDONLY != 0,
        nosuid: word & MS_NOSUID != 0,
        nodev: word & MS_NODEV != 0,
        noexec: word & MS_NOEXEC != 0,
        noatime: word & MS_NOATIME != 0,
        nodiratime: word & MS_NODIRATIME != 0,
    };
    if word >> 32 != 0 {
        return Err(Errno(EINVAL));
    }
    let operation = if word & PROPAGATION != 0 {
        // "The only other flags that can be specified while changing the
        // propagation type are MS_REC and MS_SILENT."
        let to = propagation(word & !(MS_REC | MS_SILENT)).ok_or(Errno(EINVAL))?;
        return Ok(Request { operation: Operation::Propagation { to, below: word & MS_REC != 0 }, flags });
    } else if word & MS_REMOUNT != 0 {
        Operation::Remount {
            mount_only: word & MS_BIND != 0,
            times: word & (MS_NOATIME | MS_NODIRATIME | MS_RELATIME) != 0,
        }
    } else if word & MS_BIND != 0 {
        return Ok(Request { operation: Operation::Bind { below: word & MS_REC != 0 }, flags });
    } else if word & MS_MOVE != 0 {
        return Ok(Request { operation: Operation::Move, flags });
    } else {
        Operation::New
    };
    if word & !(PER_MOUNT | MS_REMOUNT | MS_BIND | MS_SILENT | MS_RELATIME) != 0 {
        return Err(Errno(EINVAL));
    }
    Ok(Request { operation, flags })
}

pub const PAGE: u64 = 4096;

/// What a tmpfs mount's data asks for (tmpfs(5), "Mount options"). An
/// option that was not given stays unset. 0 in `pages` or `inodes` removes the
/// limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TmpfsOptions {
    /// size= or nr_blocks=, in pages.
    pub pages: Option<u64>,
    /// nr_inodes=.
    pub inodes: Option<u64>,
    /// mode=, the root directory's permission bits.
    pub mode: Option<u16>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

/// Parse tmpfs(5)'s comma-separated options on a machine with `ram_pages`
/// pages. Refuses (EINVAL) an option this tmpfs does not implement: huge=
/// and mpol=.
pub fn tmpfs_options(data: &[u8], ram_pages: u64) -> Result<TmpfsOptions, Errno> {
    let mut options = TmpfsOptions::default();
    for word in data.split(|byte| *byte == b',').filter(|word| !word.is_empty()) {
        let (name, value) = match word.iter().position(|byte| *byte == b'=') {
            Some(at) => (&word[..at], &word[at + 1..]),
            // This kernel has no swap to disable.
            None if word == b"noswap" => continue,
            None => return Err(Errno(EINVAL)),
        };
        match name {
            b"size" => options.pages = Some(match value.strip_suffix(b"%") {
                Some(percent) => ram_pages
                    .checked_mul(number(percent, 10)?)
                    .ok_or(Errno(EINVAL))?
                    / 100,
                None => scaled(value)?.div_ceil(PAGE),
            }),
            b"nr_blocks" => options.pages = Some(scaled(value)?),
            b"nr_inodes" => options.inodes = Some(scaled(value)?),
            b"mode" => {
                let mode = number(value, 8)?;
                if mode > 0o7777 {
                    return Err(Errno(EINVAL));
                }
                options.mode = Some(mode as u16);
            }
            b"uid" => options.uid = Some(id(value)?),
            b"gid" => options.gid = Some(id(value)?),
            _ => return Err(Errno(EINVAL)),
        }
    }
    Ok(options)
}

/// A number with tmpfs(5)'s k, m, or g suffix: Ki, Mi, or Gi.
fn scaled(text: &[u8]) -> Result<u64, Errno> {
    let (digits, shift) = match text.split_last() {
        Some((b'k' | b'K', rest)) => (rest, 10),
        Some((b'm' | b'M', rest)) => (rest, 20),
        Some((b'g' | b'G', rest)) => (rest, 30),
        _ => (text, 0),
    };
    number(digits, 10)?.checked_mul(1 << shift).ok_or(Errno(EINVAL))
}

fn id(text: &[u8]) -> Result<u32, Errno> {
    u32::try_from(number(text, 10)?).map_err(|_| Errno(EINVAL))
}

fn number(text: &[u8], radix: u32) -> Result<u64, Errno> {
    if text.is_empty() {
        return Err(Errno(EINVAL));
    }
    text.iter().try_fold(0u64, |value, byte| {
        let digit = (*byte as char).to_digit(radix).ok_or(Errno(EINVAL))?;
        value
            .checked_mul(radix.into())
            .and_then(|value| value.checked_add(digit.into()))
            .ok_or(Errno(EINVAL))
    })
}
