
//! What the ext2 driver uses of BreenFS: its checksums.
#[path = "../../../kernel/src/fs/breenfs/crc32c.rs"]
pub mod crc32c;
mod preempt {
    pub fn preemption_point() {}
}
