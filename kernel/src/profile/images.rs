//! The profiling instrument's image records: which file each process had
//! mapped executable where, and when. It depends only on `core`, so
//! `tests/profile_images.rs` runs it on the host.
//!
//! A record is one of two kinds:
//!
//! - **In place** (`begin == ts`): the mapping was there at `ts`. Stop, exit
//!   and exit_group write these, each stamped while the process's mapping
//!   lock is held.
//! - **Changed** (`ENDED`): a munmap, mprotect, mremap, fixed mmap or execve
//!   might remove the mapping. It was there at `begin`, read under the
//!   mapping lock before the change, and gone by `ts`, read under the lock
//!   after it; `ts` is `u64::MAX` until that second read. A change that left
//!   it in place marks it `KEPT`, and the report ignores it.
//!
//! The report charges an EL0 sample to the first mapping seen in place at
//! or after the sample (`begin` for a changed record, `ts` otherwise), and
//! calls a sample inside a changed record's window ambiguous.

/// `Image::prot` flags above the protection bits.
pub const ENDED: u32 = 1 << 30;
pub const KEPT: u32 = 1 << 31;

/// One executable file mapping of a process: 64 bytes, as dumped.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Image {
    pub ts: u64,
    pub begin: u64,
    pub pid: u32,
    /// The protection bits, and `ENDED` and `KEPT`.
    pub prot: u32,
    pub start: u64,
    pub end: u64,
    /// File page index of `start`, or `u64::MAX` when it could not be read.
    pub pgoff: u64,
    pub mount: u64,
    pub ino: u64,
}
const _: () = assert!(core::mem::size_of::<Image>() == 64);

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

/// The index of the record among `records` that in-place record `image`
/// merges into; empty when `image` is added as a new record. The candidate is
/// the latest record of its process that covers any of its addresses, and it
/// merges only when it is an in-place record of the same mapping: after a
/// different mapping or a change at that address, the same mapping again is a
/// new lifetime, and merging it into the earlier record would move that record
/// past the other mapping's (claim-lint:ok: tests/profile_images.rs).
pub fn merge_slot(records: &[Image], image: &Image) -> Option<usize> {
    let index = records.iter().rposition(|seen| seen.shares_address(image))?;
    let seen = &records[index];
    (seen.prot & ENDED == 0 && seen.same_mapping(image)).then_some(index)
}
