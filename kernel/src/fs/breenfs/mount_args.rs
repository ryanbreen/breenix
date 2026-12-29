//! Pure validation for explicit breenfs disk mounts.
use crate::syscall::errno::{EINVAL, EPERM};

/// `admin` is the caller's CAP_SYS_ADMIN. `flags` holds mount(2)'s MS_RDONLY, MS_NOSUID, MS_NODEV, and MS_NOEXEC.
pub fn validate(admin: bool, flags: u64) -> Result<(), u64> {
    if !admin {
        return Err(EPERM as u64);
    }
    if flags & !0xf != 0 {
        return Err(EINVAL as u64);
    }
    Ok(())
}

/// The device a mount names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// `/dev/disk<N>` or `/dev/disk<N>p<M>`. Partitions count from 1, and 0
    /// stands for the whole disk.
    Disk(u8, u8),
    /// `/dev/loop<N>`.
    Loop(u8),
    /// `/dev/loop<N>p<M>`.
    LoopPart(u8, u8),
}

pub fn parse(admin: bool, flags: u64, source: &[u8]) -> Result<Source, u64> {
    validate(admin, flags)?;
    let on_loop = source.strip_prefix(b"/dev/loop");
    let numbers = on_loop.or_else(|| source.strip_prefix(b"/dev/disk")).ok_or(EINVAL as u64)?;
    let mut numbers = numbers.splitn(2, |&byte| byte == b'p');
    let device = numbers.next().and_then(decimal).ok_or(EINVAL as u64)?;
    let part = match numbers.next() {
        Some(part) => decimal(part).filter(|&part| part != 0).ok_or(EINVAL as u64)?,
        None => 0,
    };
    Ok(match (on_loop, part) {
        (None, part) => Source::Disk(device, part),
        (Some(_), 0) => Source::Loop(device),
        (Some(_), part) => Source::LoopPart(device, part),
    })
}

/// A number up to 255 without a sign or leading zeros.
fn decimal(digits: &[u8]) -> Option<u8> {
    if !digits.iter().all(u8::is_ascii_digit) || digits.len() > 1 && digits[0] == b'0' {
        return None;
    }
    core::str::from_utf8(digits).ok()?.parse().ok()
}

pub fn has_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"BREENFSS")
}

/// Parse optional mount data naming a filesystem root.
pub fn parse_root(data: Option<&[u8]>) -> Result<Option<&[u8]>, u64> {
    let data = match data {
        None | Some([]) => return Ok(None),
        Some(data) => data,
    };
    let name = data.strip_prefix(b"root=").ok_or(EINVAL as u64)?;
    if name.is_empty() || name.len() > 255 || name.iter().any(|b| matches!(b, 0 | b'/' | b',')) {
        return Err(EINVAL as u64);
    }
    Ok(Some(name))
}
