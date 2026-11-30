//! The profiling instrument's image records: which file each process had
//! mapped executable where, and when. It depends only on `core`, so
//! `tests/profile_images.rs` runs it on the host.

/// One executable file mapping of a process, as it was at `ts`: 56 bytes, as
/// dumped.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Image {
    pub ts: u64,
    pub pid: u32,
    pub prot: u32,
    pub start: u64,
    pub end: u64,
    /// File page index of `start`, or `u64::MAX` when it could not be read.
    pub pgoff: u64,
    pub mount: u64,
    pub ino: u64,
}
const _: () = assert!(core::mem::size_of::<Image>() == 56);

impl Image {
    /// The same file mapped at the same place in the same process.
    pub fn same_mapping(&self, other: &Image) -> bool {
        self.pid == other.pid
            && self.start == other.start
            && self.end == other.end
            && self.pgoff == other.pgoff
            && self.mount == other.mount
            && self.ino == other.ino
    }

    /// Whether `other` is a record of this process covering any of this
    /// record's addresses.
    fn shares_address(&self, other: &Image) -> bool {
        self.pid == other.pid && self.start < other.end && other.start < self.end
    }
}

/// The index of the record among `records` that `image` merges into; empty
/// when `image` is added as a new record. The candidate is the latest record
/// of its process that covers any of its addresses: after a different
/// mapping at that address, the same mapping again is a new lifetime, and
/// merging it into the earlier record would move that record past the other
/// mapping's (claim-lint:ok: tests/profile_images.rs).
pub fn merge_slot(records: &[Image], image: &Image) -> Option<usize> {
    let index = records.iter().rposition(|seen| seen.shares_address(image))?;
    records[index].same_mapping(image).then_some(index)
}
