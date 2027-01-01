//! Names inside `/dev`, `/proc`, and `/sys` that something is mounted on, or that a bind shows
//! alone. What they name has no inode, and mounts are found by one: a number stands for the
//! pathname that the filesystem looks the entry up by.
//!
//! A number stays for good, so a walk needs no hold on it. What comes and goes with a process,
//! or with what any user makes, can get none (`lasts`), and there are `MOST` at most.
use crate::fs::errno::Errno;
use crate::syscall::errno::{EINVAL, ENOMEM, ENOSPC};
use alloc::{boxed::Box, string::String, vec::Vec};
use spin::Mutex;

const MOST: usize = 1024;

/// The pathname with the number 1, and so on.
static PLACES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Directories whose entries are made while the system runs.
const MADE_IN: [&str; 8] = [
    "/dev/fd/",
    "/dev/mqueue/",
    "/dev/pts/",
    "/dev/shm/",
    "/proc/net/bonding/",
    "/sys/class/net/",
    "/sys/devices/net/",
    "/sys/devices/virtual/net/",
];

/// Whether the entry `path` is there for as long as the system runs, or as a machine's part is.
fn lasts(path: &str) -> bool {
    let process = path.strip_prefix("/proc/").is_some_and(|name| name.starts_with(|first: char| first.is_ascii_digit()));
    !process && !MADE_IN.iter().any(|directory| path.starts_with(directory))
}

/// The number of `path`, if it has one.
pub fn number(path: &[u8]) -> Option<u64> {
    let at = PLACES.lock().iter().position(|place| place.as_bytes() == path)?;
    Some(at as u64 + 1)
}

/// The number of `path`, which is there, and its text. EINVAL for what does not last, and ENOSPC
/// when there are no more numbers.
pub fn keep(path: &str) -> Result<(u64, &'static str), Errno> {
    if !lasts(path) {
        return Err(Errno(EINVAL));
    }
    let mut text = String::new();
    text.try_reserve_exact(path.len()).map_err(|_| Errno(ENOMEM))?;
    text.push_str(path);
    let mut places = PLACES.lock();
    if let Some(at) = places.iter().position(|place| *place == path) {
        return Ok((at as u64 + 1, places[at]));
    }
    if places.len() == MOST {
        return Err(Errno(ENOSPC));
    }
    places.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
    let text: &'static str = Box::leak(text.into_boxed_str());
    places.push(text);
    Ok((places.len() as u64, text))
}

pub fn text(number: u64) -> Option<&'static str> {
    PLACES.lock().get(usize::try_from(number.checked_sub(1)?).ok()?).copied()
}
