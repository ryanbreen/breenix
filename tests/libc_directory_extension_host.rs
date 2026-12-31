//! Exercise the real extension transaction against sector write failures on ARM hosts.
extern crate alloc;
extern crate self as spin;
pub struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {
    pub fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0.lock().unwrap()
    }
}
mod block {
    pub mod write_behind {
        #[derive(Clone, Copy, PartialEq)]
        #[allow(dead_code)]
        pub enum Role {
            Data,
            Counts,
        }
    }
    #[derive(Debug)]
    pub enum BlockError {
        IoError,
        OutOfMemory,
    }
    pub trait BlockDevice: Send + Sync {
        fn is_read_only(&self) -> bool;
        fn identity(&self) -> usize {
            self as *const Self as *const () as usize
        }
        fn block_size(&self) -> usize;
        fn num_blocks(&self) -> u64;
        fn flush(&self) -> Result<(), BlockError>;
        fn read_block(&self, sector: u64, bytes: &mut [u8]) -> Result<(), BlockError>;
        fn write_block(&self, sector: u64, bytes: &[u8]) -> Result<(), BlockError>;
        fn write_blocks(&self, start: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
            let mut sectors = (start..).zip(bytes.chunks_exact(self.block_size())).take(count);
            sectors.try_for_each(|(sector, bytes)| self.write_block(sector, bytes))
        }
        #[allow(dead_code)] // `Extension` has its own.
        fn write_as(&self, _: write_behind::Role, start: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
            self.write_blocks(start, count, bytes)
        }
        fn holds_back(&self) -> bool {
            false
        }
        #[allow(dead_code)] // As above.
        fn keep_freed(&self, _: u64, _: &mut [u8]) {}
        #[allow(dead_code)] // As above.
        fn check_place(&self, _: u64, _: usize) -> Result<(), BlockError> {
            Ok(())
        }
    }
}
struct Ext2Superblock;
impl Ext2Superblock {
    fn block_size(&self) -> usize {
        512
    }
}
struct Ext2BlockGroupDesc {
    bg_block_bitmap: u32,
}
/// One with its blocks in the older form.
struct Ext2Inode {
    i_block: [u32; 15],
    i_faddr: u32,
}
impl Ext2Inode {
    fn has_extents(&self, _: &Ext2Superblock) -> bool {
        false
    }
}
/// tools/ext2-host-tests has folders in extents.
mod extents {
    use super::{BlockDevice, BlockError, Ext2Inode, Ext2Superblock};
    type Run = Result<(Option<u32>, u32), BlockError>;
    pub fn run<B: BlockDevice + ?Sized>(_: &B, _: &Ext2Inode, _: &Ext2Superblock, _: u32) -> Run {
        unreachable!()
    }
    pub fn way<B: BlockDevice + ?Sized>(_: &B, _: &Ext2Inode, _: &Ext2Superblock, _: u32) -> Result<[u32; 5], BlockError> {
        unreachable!()
    }
}
#[path = "../kernel/src/fs/ext2/directory_extension.rs"]
mod directory_extension;
use block::{BlockDevice, BlockError};
struct Disk {
    bytes: Mutex<[[u8; 512]; 5]>,
    writes: Mutex<usize>,
    trace: Mutex<Vec<u64>>,
    fail: usize,
    restore_fail: bool,
    read_only: bool,
}
impl BlockDevice for Disk {
    fn is_read_only(&self) -> bool {
        self.read_only
    }
    fn block_size(&self) -> usize {
        512
    }
    fn num_blocks(&self) -> u64 {
        5
    }
    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
    fn read_block(&self, n: u64, b: &mut [u8]) -> Result<(), BlockError> {
        b[..512].copy_from_slice(&self.bytes.lock()[n as usize]);
        Ok(())
    }
    fn write_block(&self, n: u64, b: &[u8]) -> Result<(), BlockError> {
        let mut count = self.writes.lock();
        *count += 1;
        self.trace.lock().push(n);
        if self.restore_fail && *count > self.fail && n == 1 {
            return Err(BlockError::IoError);
        }
        // A reported error can follow bytes reaching the disk.
        self.bytes.lock()[n as usize].copy_from_slice(&b[..512]);
        if *count == self.fail {
            Err(BlockError::IoError)
        } else {
            Ok(())
        }
    }
}
#[test]
fn partial_inode_or_pointer_failure_restores_before_recycling() {
    for fail in 1..=3 {
        let disk = Disk {
            bytes: Mutex::new([[0; 512]; 5]),
            writes: Mutex::new(0),
            trace: Mutex::new(Vec::new()),
            fail,
            restore_fail: false,
            read_only: true,
        };
        let transaction = directory_extension::Extension::new(
            &disk,
            &Ext2Superblock,
            &[Ext2BlockGroupDesc { bg_block_bitmap: 0 }],
        )
        .unwrap();
        assert_eq!(transaction.identity(), disk.identity());
        assert!(transaction.is_read_only());
        assert_eq!(transaction.num_blocks(), 5);
        transaction.flush().unwrap();
        transaction.write_block(0, &[1; 512]).unwrap();
        transaction.write_block(1, &[2; 512]).unwrap();
        transaction.write_block(2, &[3; 512]).unwrap();
        assert_eq!(*disk.bytes.lock(), [[0; 512]; 5]);
        assert_eq!(transaction.publish(&[]), Err(true));
        assert_eq!(*disk.bytes.lock(), [[0; 512]; 5]);
    }
}
#[test]
fn failed_reference_restore_retains_allocation() {
    let disk = Disk {
        bytes: Mutex::new([[0; 512]; 5]),
        writes: Mutex::new(0),
        trace: Mutex::new(Vec::new()),
        fail: 2,
        restore_fail: true,
        read_only: false,
    };
    let transaction = directory_extension::Extension::new(
        &disk,
        &Ext2Superblock,
        &[Ext2BlockGroupDesc { bg_block_bitmap: 0 }],
    )
    .unwrap();
    transaction.write_block(0, &[1; 512]).unwrap();
    transaction.write_block(1, &[2; 512]).unwrap();
    assert_eq!(transaction.publish(&[]), Err(false));
    assert_eq!(disk.bytes.lock()[0], [1; 512]);
}

#[test]
fn publish_initializes_double_indirect_children_before_references() {
    let disk = Disk {
        bytes: Mutex::new([[0; 512]; 5]),
        writes: Mutex::new(0),
        trace: Mutex::new(Vec::new()),
        fail: usize::MAX,
        restore_fail: false,
        read_only: false,
    };
    let transaction = directory_extension::Extension::new(
        &disk,
        &Ext2Superblock,
        &[Ext2BlockGroupDesc { bg_block_bitmap: 0 }],
    )
    .unwrap();
    transaction.write_block(0, &[1; 512]).unwrap();
    let mut root = [0; 512];
    root[..4].copy_from_slice(&2u32.to_le_bytes());
    let mut child = [0; 512];
    child[..4].copy_from_slice(&3u32.to_le_bytes());
    // The parent is staged first, as set_block_num does when adding a new subtree.
    transaction.write_block(1, &root).unwrap();
    transaction.write_block(2, &child).unwrap();
    transaction.write_block(3, &[0x55; 512]).unwrap();
    transaction.write_block(4, &[0x77; 512]).unwrap();
    let mut inode = Ext2Inode { i_block: [0; 15], i_faddr: 0 };
    inode.i_block[13] = 1;
    let order = transaction.block_order(&inode, &Ext2Superblock, 12 + 128, 3).unwrap();
    transaction.publish(&order).unwrap();
    assert_eq!(*disk.trace.lock(), [0, 3, 2, 1, 4]);
}
