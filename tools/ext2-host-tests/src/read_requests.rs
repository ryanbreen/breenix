//! How often a program that reads a file has the disk asked.
use crate::block::{BlockDevice, BlockError};
use crate::ext2::Ext2Fs;
use crate::images::{disk as disk_of, mount};
use crate::indexed::{e2fsprogs, folder};
use std::sync::{Arc, Mutex};

/// Counts requests, however long each is.
struct Runs(Box<dyn BlockDevice>, Arc<Mutex<usize>>);
impl BlockDevice for Runs {
    fn read_block(&self, block: u64, out: &mut [u8]) -> Result<(), BlockError> { self.read_blocks(block, 1, out) }
    fn read_blocks(&self, block: u64, count: usize, out: &mut [u8]) -> Result<(), BlockError> {
        *self.1.lock().unwrap() += 1;
        self.0.read_blocks(block, count, out)
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> { self.0.write_block(block, bytes) }
    fn block_size(&self) -> usize { self.0.block_size() }
    fn num_blocks(&self) -> u64 { self.0.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> { self.0.flush() }
}

/// Small pieces in a row, large ones, and small ones here and there.
#[test]
fn a_file_is_read_with_few_requests() {
    let folder = folder("read-ahead");
    let image = folder.join("image");
    let path = image.to_str().unwrap();
    assert_eq!(e2fsprogs("mke2fs", &["-q", "-F", "-t", "ext2", "-b", "4096", path, "8M"]).0, 0);
    let disk = disk_of(std::fs::read(&image).unwrap());
    let bytes: Vec<u8> = (0..2_000_123u32).map(|i| (i / 5) as u8).collect();
    let ino = {
        let mut fs = mount(&disk).unwrap();
        let ino = fs.create_node(2, "file", 0o100644, 0, 0, 0).unwrap();
        fs.write_file_range(ino, 0, &bytes).unwrap();
        fs.sync().unwrap();
        ino
    };
    // A fresh mount has none of it in memory, and holds its writes back or does not.
    let read = |held: bool, pieces: &mut dyn Iterator<Item = (usize, usize)>| {
        let requests = Arc::new(Mutex::new(0));
        let mut fs = mount(&disk).unwrap();
        let superblock = fs.superblock;
        fs = Ext2Fs::host_new(Box::new(Runs(Box::new(disk.clone()), requests.clone())), superblock, fs.block_groups);
        let fs = if held { fs.host_hold_back(1 << 20) } else { fs };
        let inode = fs.read_inode(ino).unwrap();
        *requests.lock().unwrap() = 0;
        for (at, len) in pieces {
            let end = (at + len).min(bytes.len());
            assert_eq!(fs.read_file_range(&inode, at as u64, len).unwrap(), bytes[at..end]);
        }
        let count = *requests.lock().unwrap();
        count
    };
    // The tests beside this one have the same small cache, and can take from it
    // what was read ahead. That only adds requests.
    let fewest = |most: usize, read: &dyn Fn() -> usize| {
        let mut fewest = usize::MAX;
        for _ in 0..200 {
            fewest = fewest.min(read());
            if fewest <= most { break; }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        fewest
    };
    for held in [true, false] {
        for (piece, most) in [(4096, 20), (1000, 20), (65536, 20), (1 << 20, 8)] {
            let count = fewest(most, &|| read(held, &mut (0..bytes.len()).step_by(piece).map(|at| (at, piece))));
            assert!(count <= most, "{count} requests for pieces of {piece}");
        }
        // Each piece, and the table of pointers.
        assert_eq!(fewest(4, &|| read(held, &mut [1_310_720, 393_216, 917_504].into_iter().map(|at| (at, 4096)))), 4);
    }
    std::fs::remove_dir_all(folder).unwrap();
}
