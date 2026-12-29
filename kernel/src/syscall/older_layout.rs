//! The layouts of calls that x86-64 has beside their successors, made from the
//! successors' own (`older`).

/// Turn whole getdents64(2) records into those of getdents(2), in place. The
/// older record has the type in its last byte instead of before the name, so
/// each has the same length. False when they are not whole records.
pub(super) fn dirents(mut records: &mut [u8]) -> bool {
    const LENGTH: usize = 16;
    const TYPE: usize = 18;
    while !records.is_empty() {
        let Some(&[low, high]) = records.get(LENGTH..TYPE) else { return false };
        let length = usize::from(u16::from_ne_bytes([low, high]));
        if length <= TYPE + 1 || length > records.len() {
            return false;
        }
        let (record, rest) = records.split_at_mut(length);
        // The name ends in a zero byte at least, so the last byte is free once
        // the name has moved over the type.
        record[TYPE..].rotate_left(1);
        records = rest;
    }
    true
}

/// utimes(2) and futimesat(2): two `struct timeval` as the seconds and
/// nanoseconds of utimensat(2). None, EINVAL there, for microseconds that are
/// not less than a second.
pub(super) fn times(pairs: [[i64; 2]; 2]) -> Option<[[i64; 2]; 2]> {
    let valid = pairs.iter().all(|[_, micros]| (0..1_000_000).contains(micros));
    valid.then(|| pairs.map(|[seconds, micros]| [seconds, micros * 1000]))
}

/// ustat(2)'s `struct ustat`: an `int` of free blocks, a `long` of free inodes,
/// and two names of six bytes, which are always empty.
pub(super) fn ustat(blocks: u64, inodes: u64) -> [u8; 32] {
    let mut bytes = [0; 32];
    bytes[..4].copy_from_slice(&(blocks.min(i32::MAX as u64) as i32).to_ne_bytes());
    bytes[8..16].copy_from_slice(&inodes.to_ne_bytes());
    bytes
}
