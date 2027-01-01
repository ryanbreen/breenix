//! One line of `/proc/<pid>/mountinfo`, as proc_pid_mountinfo(5) lays it out.
use crate::fs::{attrs::MountFlags, errno::Errno, vfs::mount_table::Propagation};
use crate::syscall::errno::ENOMEM;
use alloc::vec::Vec;

/// The fields in the page's order.
pub struct Line<'a> {
    /// (1) mount ID.
    pub id: usize,
    /// (2) parent ID, or the mount's own for the root of the tree.
    pub parent: usize,
    /// (3) st_dev's major and minor numbers for files on this filesystem.
    pub device: (u64, u64),
    /// (4) the directory in the filesystem which forms the root of this mount.
    pub root: &'a [u8],
    /// (5) the mount point relative to the process's root directory.
    pub point: &'a [u8],
    /// (6) per-mount options.
    pub flags: MountFlags,
    /// (7) what the optional fields say.
    pub propagation: Propagation,
    /// (9) filesystem type.
    pub kind: &'a str,
    /// (10) mount source, which `push_source` prints.
    pub source: &'a [u8],
    /// (11) per-superblock options.
    pub super_options: &'a str,
}

pub fn push_line(out: &mut Vec<u8>, line: &Line<'_>) -> Result<(), Errno> {
    number(out, line.id as u64)?;
    text(out, b" ")?;
    number(out, line.parent as u64)?;
    text(out, b" ")?;
    number(out, line.device.0)?;
    text(out, b":")?;
    number(out, line.device.1)?;
    text(out, b" ")?;
    escaped(out, line.root)?;
    text(out, b" ")?;
    escaped(out, line.point)?;
    text(out, b" ")?;
    text(out, line.flags.options().as_bytes())?;
    text(out, line.flags.time_options().as_bytes())?;
    let Propagation { peers, master, unbindable } = line.propagation;
    for (name, group) in [(&b" shared:"[..], peers), (b" master:", master)] {
        if group != 0 {
            text(out, name)?;
            number(out, group.into())?;
        }
    }
    if unbindable {
        text(out, b" unbindable")?;
    }
    // (8) a single hyphen ends the optional fields.
    text(out, b" - ")?;
    text(out, line.kind.as_bytes())?;
    text(out, b" ")?;
    push_source(out, line.source, line.kind)?;
    text(out, b" ")?;
    text(out, line.super_options.as_bytes())?;
    text(out, b"\n")
}

/// `st_dev`'s major and minor numbers (makedev(3)), in the encoding stat(2)
/// callers already decode it with.
pub const fn device_numbers(dev: u64) -> (u64, u64) {
    (
        (dev >> 8) & 0xfff | (dev >> 32) & 0xffff_f000,
        dev & 0xff | (dev >> 12) & 0xffff_ff00,
    )
}

/// Text that reports a failed allocation as an error.
#[derive(Default)]
pub struct Text(pub Vec<u8>);

impl core::fmt::Write for Text {
    fn write_str(&mut self, part: &str) -> core::fmt::Result {
        text(&mut self.0, part.as_bytes()).map_err(|_| core::fmt::Error)
    }
}

/// The error of a refused allocation, or of a `Text` that could not grow.
pub fn out_of_memory<E>(_: E) -> Errno {
    Errno(ENOMEM)
}

fn text(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), Errno> {
    out.try_reserve(bytes.len()).map_err(|_| Errno(ENOMEM))?;
    out.extend_from_slice(bytes);
    Ok(())
}

/// A mount's source. One without, such as /proc, is called after its kind, as a
/// Debian system does.
pub fn push_source(out: &mut Vec<u8>, source: &[u8], kind: &str) -> Result<(), Errno> {
    escaped(out, if source.is_empty() { kind.as_bytes() } else { source })
}

/// A field with the octal escapes fstab(5) and getmntent(3) give a space, a
/// tab, a newline, and a backslash, since fields are separated by spaces.
pub fn escaped(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), Errno> {
    for &byte in bytes {
        match byte {
            b' ' | b'\t' | b'\n' | b'\\' => {
                text(out, &[b'\\', b'0' + (byte >> 6), b'0' + (byte >> 3 & 7), b'0' + (byte & 7)])?
            }
            _ => text(out, &[byte])?,
        }
    }
    Ok(())
}

fn number(out: &mut Vec<u8>, mut value: u64) -> Result<(), Errno> {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            return text(out, &digits[at..]);
        }
    }
}
