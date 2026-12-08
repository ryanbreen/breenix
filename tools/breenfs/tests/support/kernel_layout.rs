// Compile the independent kernel layout for byte-for-byte comparisons.
mod btree {
    pub(super) mod measurement {
        #[derive(Default)]
        pub struct EditCost {
            pub checksum_bytes: u64,
        }

        // This binary checks codec layout. Cost accounting is exercised in
        // breenfs-host-tests, where the real B-tree census is linked.
        pub fn edit_cost(update: impl FnOnce(&mut EditCost)) {
            update(&mut EditCost::default());
        }
    }
}
#[path = "../../../../kernel/src/fs/breenfs/crc32c.rs"]
pub mod crc32c;
// crc32c's checksum loops call the commit path's preemption point.
#[path = "../../../../kernel/src/fs/breenfs/preempt.rs"]
pub mod preempt;
#[path = "../../../../kernel/src/fs/breenfs/format.rs"]
pub mod format;
