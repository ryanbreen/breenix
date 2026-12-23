//! mount(2)'s `mountflags` word and tmpfs(5)'s option string, as pure parsing.
//!
//! The flag names and what each selects are mount(2)'s; their values are the
//! Linux system call ABI's, which the `mount` command already passes.
use crate::fs::{attrs::MountFlags, errno::Errno};
use crate::syscall::errno::EINVAL;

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
/// mount(2): MS_PRIVATE and MS_SLAVE, which ask that no mount or unmount here
/// reach another namespace, or that only a peer's reach this one. Every mount
/// here is private and none has a peer, so both are so already.
const MS_PRIVATE: u64 = 1 << 18;
const MS_SLAVE: u64 = 1 << 19;
/// mount(2): MS_UNBINDABLE and MS_SHARED. This kernel has no peer groups and
/// binds any mount, so a change to either propagation type is refused.
const PROPAGATION: u64 = 1 << 17 | MS_PRIVATE | MS_SLAVE | 1 << 20;
/// mount(2): MS_REC, which asks a bind for the submounts as well. Refused on
/// a bind: a plain bind in its place would silently leave them out. A change
/// of propagation type takes it, with the same effect either way.
const MS_REC: u64 = 0x4000;
/// mount(2): MS_MGC_VAL, in the top 16 bits of a 32-bit word, "is ignored if
/// specified".
const MS_MGC_VAL: u64 = 0xc0ed_0000;

const PER_MOUNT: u64 = MS_RDONLY | MS_NOSUID | MS_NODEV | MS_NOEXEC;

/// The one operation a call asks for (mount(2), DESCRIPTION).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    New,
    /// MS_REMOUNT; with MS_BIND, `mount_only`: the per-mount flags alone.
    Remount { mount_only: bool },
    /// MS_PRIVATE or MS_SLAVE, which every mount is already.
    Private,
    Bind,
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
    };
    if word >> 32 != 0 {
        return Err(Errno(EINVAL));
    }
    let operation = if word & PROPAGATION != 0 {
        // "The only other flags that can be specified while changing the
        // propagation type are MS_REC and MS_SILENT."
        return match word & !(MS_REC | MS_SILENT) {
            MS_PRIVATE | MS_SLAVE => Ok(Request { operation: Operation::Private, flags }),
            _ => Err(Errno(EINVAL)),
        };
    } else if word & MS_REMOUNT != 0 {
        Operation::Remount { mount_only: word & MS_BIND != 0 }
    } else if word & MS_BIND != 0 {
        if word & MS_REC != 0 {
            return Err(Errno(EINVAL));
        }
        return Ok(Request { operation: Operation::Bind, flags });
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
