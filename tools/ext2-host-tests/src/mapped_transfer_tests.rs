//! The kernel's mapped data transfer (`kernel/src/fs/ext2/mapped_transfer.rs`)
//! on a host disk image. Reserved blocks move to the device with no namespace
//! guard held, and a new block's pointer is published only after its whole
//! image was written; the barrier certifies only writes that precede it; and
//! a failed transfer publishes no pointer and returns its reservations.
use crate::block::{BlockDevice, BlockError};
use crate::ext2::mapped_io::{DataFile, PinnedDevice, MOUNT};
use crate::ext2::*;
use crate::ext2::mapped_io::file_map_host::MapState;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// MOUNT and the device hooks are shared; the checks take turns.
pub static SERIAL: Mutex<()> = Mutex::new(());
static CREATED: AtomicBool = AtomicBool::new(false);
static IN_CALLBACK: AtomicBool = AtomicBool::new(false);
static FLUSH_MAP: Mutex<Option<Arc<MapState>>> = Mutex::new(None);

#[derive(Default)]
struct State {
    sectors: BTreeMap<u64, [u8; 512]>,
    writes: Vec<u64>,
    // The write lands before reporting the injected one-shot error.
    fail: Option<u64>,
}

struct Disk(Arc<Mutex<State>>);
impl BlockDevice for Disk {
    fn read_block(&self, start: u64, out: &mut [u8]) -> Result<(), BlockError> {
        self.read_blocks(start, 1, out)
    }
    fn read_blocks(&self, start: u64, count: usize, out: &mut [u8]) -> Result<(), BlockError> {
        let s = self.0.lock().unwrap();
        for (offset, bytes) in out[..count * 512].chunks_exact_mut(512).enumerate() {
            bytes.copy_from_slice(s.sectors.get(&(start + offset as u64)).unwrap_or(&[0; 512]));
        }
        Ok(())
    }
    fn write_block(&self, start: u64, bytes: &[u8]) -> Result<(), BlockError> {
        if bytes[..512].iter().all(|byte| *byte == 0x5a) && !IN_CALLBACK.swap(true, Ordering::SeqCst) {
            // The first data sector's completion is held until a namespace
            // insertion on the same mount has finished.
            let mut guard = MOUNT.try_lock().expect("data write holds namespace");
            let fs = guard.as_mut().unwrap();
            let inode = fs.read_inode(12).unwrap();
            assert!(file::get_block_num(fs.device.as_ref(), &inode, &fs.superblock, 0).unwrap().is_none(),
                    "new data pointer published before initialization completed");
            fs.create_node(2, "concurrent-create", 0o100600, 0, 0, 0).unwrap();
            CREATED.store(true, Ordering::SeqCst);
        }
        let mut s = self.0.lock().unwrap();
        s.sectors.insert(start, bytes[..512].try_into().unwrap());
        s.writes.push(start);
        if s.fail == Some(start) { s.fail = None; Err(BlockError::IoError) } else { Ok(()) }
    }
    // Match ARM's sector-at-a-time write backend (the trait default).
    fn block_size(&self) -> usize { 512 }
    fn num_blocks(&self) -> u64 { u64::MAX }
    fn flush(&self) -> Result<(), BlockError> {
        if let Some(map) = FLUSH_MAP.lock().unwrap().take() {
            let _guard = MOUNT.try_lock().expect("device flush holds namespace");
            map.note_disk_write(0); // Metadata written after the barrier started.
        }
        Ok(())
    }
}

/// A `groups`-group image: groups of 8192 blocks with 7000 free each, the
/// root directory in block 700, and blocks 1..750 of group 0 in use.
fn image(groups: u32) -> (Ext2Fs, Arc<Mutex<State>>) {
    let mut sb = [0; 1024];
    for (offset, value) in [(0, groups * 2000u32), (4, groups * 8192), (16, 1989), (20, 1),
                            (32, 8192), (40, 2000), (76, 1), (84, 11)] {
        sb[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    sb[56..58].copy_from_slice(&0xef53u16.to_le_bytes());
    sb[88..90].copy_from_slice(&256u16.to_le_bytes());
    let superblock = Ext2Superblock::from_bytes(&sb).unwrap();
    let mut descriptors = Vec::new();
    for group in 0..groups {
        let mut bytes = [0u8; 32];
        for (offset, value) in [(0, group * 8192 + 100), (4, group * 8192 + 101), (8, group * 8192 + 102)] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[12..14].copy_from_slice(&7000u16.to_le_bytes());
        if group == groups - 1 { bytes[14..16].copy_from_slice(&1989u16.to_le_bytes()); }
        // SAFETY: the descriptor is a packed 32-byte disk structure.
        descriptors.push(unsafe { std::ptr::read_unaligned(bytes.as_ptr() as *const Ext2BlockGroupDesc) });
    }
    let state = Arc::new(Mutex::new(State::default()));
    let disk = Disk(state.clone());
    let mut used = [0u8; 1024];
    for block in 1..750 { used[(block - 1) / 8] |= 1 << ((block - 1) % 8); }
    file::write_ext2_block(&disk, 100, 1024, &used).unwrap();
    // Reserved inodes are not allocation candidates.
    let mut bitmap = [0; 1024]; bitmap[0] = 255; bitmap[1] = 7;
    file::write_ext2_block(&disk, (groups - 1) * 8192 + 101, 1024, &bitmap).unwrap();
    let mut parent = Ext2Inode::new_directory(0o755);
    parent.i_size = 1024; parent.i_blocks = 2; parent.i_block[0] = 700;
    parent.write_to(&disk, 2, &superblock, &descriptors).unwrap();
    let mut entries = vec![0; 1024]; entries[4..6].copy_from_slice(&1024u16.to_le_bytes());
    dir::add_directory_entry(&mut entries, 2, ".", EXT2_FT_DIR).unwrap();
    dir::add_directory_entry(&mut entries, 2, "..", EXT2_FT_DIR).unwrap();
    file::write_ext2_block(&disk, 700, 1024, &entries).unwrap();
    superblock.write_to(&disk).unwrap();
    Ext2BlockGroupDesc::write_table(&disk, &superblock, &descriptors).unwrap();
    state.lock().unwrap().writes.clear();
    let fs = Ext2Fs::host_new(Box::new(Disk(state.clone())), superblock, descriptors);
    (fs, state)
}

/// A regular file `name` of `size` bytes with no blocks, and its transfer.
fn mapped(fs: &mut Ext2Fs, state: &Arc<Mutex<State>>, size: u32) -> (u32, DataFile) {
    let ino = fs.create_node(2, "mapped", 0o100600, 0, 0, 0).unwrap();
    // The image reserves inodes 1..11, so the mapping is inode 12.
    assert_eq!(ino, 12);
    let mut inode = fs.read_inode(ino).unwrap();
    inode.i_size = size;
    fs.write_inode(ino, &inode).unwrap();
    let device = Arc::new(PinnedDevice(Box::new(Disk(state.clone()))));
    (ino, DataFile::new(0, ino, device, inode, fs.superblock))
}

fn check_disk_counts(fs: &Ext2Fs) {
    let disk = Ext2BlockGroupDesc::read_table(fs.device.as_ref(), &fs.superblock).unwrap();
    for (disk, memory) in disk.iter().zip(&fs.block_groups) {
        let actual = disk.bg_free_blocks_count;
        let expected = memory.bg_free_blocks_count;
        assert_eq!(actual, expected, "on-disk group free count differs after mapped transfer");
    }
}

fn install(fs: Ext2Fs) {
    CREATED.store(false, Ordering::SeqCst);
    IN_CALLBACK.store(false, Ordering::SeqCst);
    *MOUNT.lock().unwrap() = Some(fs);
}

#[test]
fn reserved_blocks_transfer_without_namespace_and_publish_after_data() {
    let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (mut fs, state) = image(1);
    let (ino, data) = mapped(&mut fs, &state, 16384);
    install(fs);
    assert_eq!(data.write(0, &[0x5a; 16384]).unwrap(), 16384);
    assert!(CREATED.load(Ordering::SeqCst));
    {
        let guard = MOUNT.lock().unwrap();
        let fs = guard.as_ref().unwrap();
        let inode = fs.read_inode(ino).unwrap();
        let bytes = file::read_file_range(fs.device.as_ref(), &inode, &fs.superblock, 0, 16384).unwrap();
        assert_eq!(bytes, [0x5a; 16384]);
        let blocks = inode.i_blocks;
        assert_eq!(blocks, 34); // 16 data blocks and one indirect block.
        check_disk_counts(fs);
        assert!(fs.read_directory(&fs.read_inode(2).unwrap()).unwrap().windows(17).any(|s| s == b"concurrent-create"));
        assert!(!state.lock().unwrap().writes.is_empty());
    }

    // A barrier that saw a metadata write start after it does not certify.
    *FLUSH_MAP.lock().unwrap() = Some(data.map().clone());
    data.sync(0, u64::MAX).unwrap();
    assert_eq!(data.map().disk_epoch(), 0, "barrier certified metadata submitted after it started");
    data.sync(0, u64::MAX).unwrap();
    assert_eq!(data.map().disk_epoch(), u64::MAX);

    // Repeating a clean snapshot performs reads and comparisons only,
    // including through the indirect root the first transfer installed.
    state.lock().unwrap().writes.clear();
    assert_eq!(data.write(0, &[0x5a; 16384]).unwrap(), 16384);
    assert!(state.lock().unwrap().writes.is_empty(), "identical writeback rewrote clean data or metadata");
    {
        let mut guard = MOUNT.lock().unwrap();
        let fs = guard.as_mut().unwrap();
        let mut inode = fs.read_inode(ino).unwrap();
        inode.i_mode |= 0o6010;
        fs.write_inode(ino, &inode).unwrap();
    }
    data.write(0, &[0x5a; 16384]).unwrap();
    let guard = MOUNT.lock().unwrap();
    let mode = guard.as_ref().unwrap().read_inode(ino).unwrap().i_mode;
    assert_eq!(mode & 0o6000, 0, "identical mapped writeback retained set-ID bits");
}

#[test]
fn failed_transfer_publishes_no_pointer_and_returns_its_reservations() {
    let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // A new inode with a partially completed data request retains no pointer
    // to that uninitialized block, and its reservations are released.
    let (mut fs, state) = image(1);
    let (ino, failed) = mapped(&mut fs, &state, 4096);
    let free = fs.block_groups[0].bg_free_blocks_count;
    state.lock().unwrap().fail = Some(1500);
    install(fs);
    assert!(failed.write(0, &[0x5a; 4096]).is_err());
    {
        let guard = MOUNT.lock().unwrap();
        let fs = guard.as_ref().unwrap();
        let inode = fs.read_inode(ino).unwrap();
        let pointers = inode.i_block;
        let count = inode.i_blocks;
        assert_eq!(pointers, [0; 15]);
        assert_eq!(count, 0);
        let after = fs.block_groups[0].bg_free_blocks_count;
        assert_eq!(after, free);
        check_disk_counts(fs);
    }
    assert_eq!(failed.write(0, &[0x5a; 4096]).unwrap(), 4096);
}

#[test]
fn counts_move_between_groups_with_an_unchanged_total() {
    let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // Movement between groups changes both descriptors even with no net
    // change in the superblock's free total.
    let (mut fs, _) = image(2);
    fs.superblock.s_free_blocks_count = 14000;
    let before = fs.block_groups.clone();
    fs.block_groups[0].bg_free_blocks_count -= 1;
    fs.block_groups[1].bg_free_blocks_count += 1;
    persist_mapped_counts(&mut fs, &before).unwrap();
    check_disk_counts(&fs);
}

/// Leave `free` blocks of the first group.
fn leave_free(fs: &mut Ext2Fs, free: u16) {
    let mut bitmap = [0xff; 1024];
    for block in 0..free { bitmap[250 + usize::from(block) / 8] &= !(1 << (block % 8)); }
    file::write_ext2_block(fs.device.as_ref(), 100, 1024, &bitmap).unwrap();
    fs.block_groups[0].bg_free_blocks_count = free;
    fs.superblock.s_free_blocks_count = free.into();
    fs.superblock.write_to(fs.device.as_ref()).unwrap();
    Ext2BlockGroupDesc::write_table(fs.device.as_ref(), &fs.superblock, &fs.block_groups).unwrap();
}

/// A page has all of its blocks, and those that lead to them, before a store
/// into it, or the store gets the error: with the disk full, nothing is wrong
/// with the filesystem.
#[test]
fn a_page_without_room_for_its_map_is_no_error_of_the_filesystem() {
    let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // Pages in the inode, behind one block of pointers, and behind two.
    for (page, needs) in [(0, 4), (4, 5), (100, 6)] {
        for write in [false, true] {
            for free in 0..=needs {
                let (mut fs, state) = image(1);
                let (ino, data) = mapped(&mut fs, &state, 1 << 20);
                leave_free(&mut fs, free);
                install(fs);
                let bytes = [7; 4096];
                let result = if write { data.write(page * 4096, &bytes).map(|_| ()) } else { data.give_blocks(page) };
                let what = format!("page {page}, write {write}, {free} free");
                assert_eq!(result.is_ok(), free == needs, "{what}");
                if let Err(error) = result {
                    assert_eq!(errno::errno(error), crate::fs::errno::Errno(crate::syscall::errno::ENOSPC), "{what}");
                }
                if free == needs {
                    // With the disk full, what was reserved can be written.
                    assert_eq!(data.write(page * 4096, &bytes), Ok(4096), "{what}");
                    data.give_blocks(page).unwrap();
                }
                let guard = MOUNT.lock().unwrap();
                let fs = guard.as_ref().unwrap();
                fs.check_written().unwrap();
                fs.ensure_writable().unwrap();
                check_disk_counts(fs);
                let inode = fs.read_inode(ino).unwrap();
                assert_eq!(inode.i_blocks / 2 + u32::from(fs.block_groups[0].bg_free_blocks_count), free.into(), "{what}");
                if free == needs {
                    let now = file::read_file_range(fs.device.as_ref(), &inode, &fs.superblock, page * 4096, 4096).unwrap();
                    assert_eq!(now, bytes, "{what}");
                }
            }
        }
    }
}

/// A reservation is the blocks', and not the page's: the ones that it gets as the
/// file grows, where nobody stored, need no room to be written back.
#[test]
fn a_page_that_grew_on_a_full_disk_is_written_back() {
    let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (mut fs, state) = image(1);
    let (ino, small) = mapped(&mut fs, &state, 1024);
    leave_free(&mut fs, 1);
    install(fs);
    small.give_blocks(0).unwrap();
    let grown = {
        let mut guard = MOUNT.lock().unwrap();
        let fs = guard.as_mut().unwrap();
        assert_eq!({ fs.block_groups[0].bg_free_blocks_count }, 0, "the disk is not full");
        let mut inode = fs.read_inode(ino).unwrap();
        inode.i_size = 4096;
        fs.write_inode(ino, &inode).unwrap();
        DataFile::new(0, ino, Arc::new(PinnedDevice(Box::new(Disk(state.clone())))), inode, fs.superblock)
    };
    // As fsync does it, with the one byte that was stored.
    let mut bytes = [0; 4096];
    bytes[7] = 7;
    assert_eq!(grown.write(0, &bytes), Ok(4096));
    grown.sync(0, 1).unwrap();
    // A store into one of the new blocks is the one that finds the disk full.
    let full = Err(crate::fs::errno::Errno(crate::syscall::errno::ENOSPC));
    assert_eq!(grown.give_blocks(0).map_err(errno::errno), full);
    let guard = MOUNT.lock().unwrap();
    let fs = guard.as_ref().unwrap();
    fs.check_written().unwrap();
    check_disk_counts(fs);
    let inode = fs.read_inode(ino).unwrap();
    assert_eq!({ inode.i_blocks }, 2);
    assert_eq!(file::read_file_range(fs.device.as_ref(), &inode, &fs.superblock, 0, 4096).unwrap(), bytes);
}

/// Each block of a write in another group, and so with another bitmap: the step
/// has room for them all, and never goes to the disk itself.
#[test]
fn a_write_across_many_groups_does_not_wait_for_the_disk_with_the_mount() {
    let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    const GROUPS: u32 = 300;
    let (mut fs, state) = image(GROUPS);
    for group in 0..GROUPS {
        let mut bitmap = [0xff; 1024];
        bitmap[500] = 0xfe;
        fs.block_groups[group as usize].bg_free_blocks_count = 1;
        file::write_ext2_block(fs.device.as_ref(), group * 8192 + 100, 1024, &bitmap).unwrap();
    }
    fs.superblock.s_free_blocks_count = GROUPS;
    let ino = fs.create_node(2, "wide", 0o100600, 0, 0, 0).unwrap();
    // The least that a mount holds back.
    let mut fs = fs.host_hold_back(0);
    for piece in 0..2 {
        while !fs.device.has_room() { fs.device.make_room().unwrap(); }
        let before = state.lock().unwrap().writes.len();
        let offset = piece * STEP_BYTES as u64;
        assert_eq!(fs.write_file_range(ino, offset, &[9; STEP_BYTES]).unwrap(), STEP_BYTES);
        assert_eq!(state.lock().unwrap().writes.len(), before, "the step went to the disk");
    }
    fs.sync().unwrap();
    assert_eq!(fs.read_file_range(&fs.read_inode(ino).unwrap(), 0, 1 << 20).unwrap(), [9; 2 * STEP_BYTES]);
}
