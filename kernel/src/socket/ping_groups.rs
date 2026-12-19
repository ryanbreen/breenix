//! icmp(7)'s `ping_group_range`: the groups whose members may open a datagram
//! ICMP socket. `/proc/sys/net/ipv4/ping_group_range` shows and sets it.

use crate::syscall::errno::EINVAL;
use core::sync::atomic::{AtomicU64, Ordering};

/// The highest group ID; (gid_t) -1 means "no change" to setregid(2).
pub const GID_MAX: u32 = u32::MAX - 1;

/// icmp(7): the default "1 0" contains no group.
const NOBODY: (u32, u32) = (1, 0);

/// The lowest group in the high half and the highest in the low one, so a
/// reader sees both bounds of one write.
static RANGE: AtomicU64 = AtomicU64::new(pack(NOBODY));

const fn pack((low, high): (u32, u32)) -> u64 {
    (low as u64) << 32 | high as u64
}

/// The lowest and highest group that may ping.
pub fn ping_groups() -> (u32, u32) {
    let range = RANGE.load(Ordering::Relaxed);
    ((range >> 32) as u32, range as u32)
}

/// Set the range. One that contains no group is stored as the default, as
/// Linux stores it. EINVAL past `GID_MAX`.
pub fn set_ping_groups(low: u32, high: u32) -> Result<(), i32> {
    if low > GID_MAX || high > GID_MAX {
        return Err(EINVAL);
    }
    let range = if low > high { NOBODY } else { (low, high) };
    RANGE.store(pack(range), Ordering::Relaxed);
    Ok(())
}
