//! What each promise of durability leaves on a disk that has a volatile write
//! cache, as AHCI, NVMe, and VirtIO disks have: a write is in the cache when it
//! completes, a flush moves the cache to the media, and a power cut loses the
//! cache, whole or in part. The filesystem, its journal, its checkpoints, the
//! page cache, and `syscall::synced` are the kernel's own.
use crate::{
    attrs::InodeAttrs,
    block::{cache::BufferCache, BlockDevice, BlockError},
    breenfs::{commit::{Committer, DeviceStore}, format::Superblock, ops::Files, recover, vfs::BreenFs},
    ipc::fd_flags::{O_DSYNC, O_SYNC},
    memory::file_map::{bind_host, sync_range},
    read_conformance::{Disk, NoWait},
    vfs::*,
};
use std::{collections::BTreeMap, sync::{Arc, Mutex}};

#[path = "../../../kernel/src/syscall/synced.rs"]
mod synced;
#[path = "../../../kernel/src/syscall/direct_io.rs"]
mod direct_io;
use crate::syscall_errno as errno;

const BLOCK: usize = 4096;
const TOTAL: u64 = 16384;
const NAME: &[u8] = b"promised";

struct Media {
    bytes: Vec<u8>,
    /// Each block written since the last flush, the newest bytes of it.
    cache: BTreeMap<u64, Vec<u8>>,
    flushes: u64,
}

struct VolatileDisk(Mutex<Media>);

impl VolatileDisk {
    /// The media after a power cut: what was flushed, and those blocks of the
    /// cache that the disk happened to write by itself.
    fn cut(&self, written: impl Fn(u64) -> bool) -> Vec<u8> {
        let media = self.0.lock().unwrap();
        let mut bytes = media.bytes.clone();
        for (&block, data) in media.cache.iter().filter(|(block, _)| written(**block)) {
            bytes[block as usize * BLOCK..][..BLOCK].copy_from_slice(data);
        }
        bytes
    }
}

impl BlockDevice for VolatileDisk {
    fn read_block(&self, block: u64, out: &mut [u8]) -> Result<(), BlockError> {
        let media = self.0.lock().unwrap();
        let at = block as usize * BLOCK;
        let stored = media.bytes.get(at..at + BLOCK).ok_or(BlockError::OutOfBounds)?;
        out.copy_from_slice(media.cache.get(&block).map_or(stored, |data| data));
        Ok(())
    }
    fn write_block(&self, block: u64, data: &[u8]) -> Result<(), BlockError> {
        assert!(block < TOTAL);
        self.0.lock().unwrap().cache.insert(block, data.to_vec());
        Ok(())
    }
    fn block_size(&self) -> usize { BLOCK }
    fn num_blocks(&self) -> u64 { TOTAL }
    fn flush(&self) -> Result<(), BlockError> {
        let mut media = self.0.lock().unwrap();
        for (block, data) in core::mem::take(&mut media.cache) {
            media.bytes[block as usize * BLOCK..][..BLOCK].copy_from_slice(&data);
        }
        media.flushes += 1;
        Ok(())
    }
}

type Volume = (Arc<VolatileDisk>, Arc<BreenFs<NoWait>>, Arc<VNode>);

/// An empty volume with or without a journal, and one new file on it.
fn volume(journal: bool) -> Volume {
    let plain = Disk { bytes: Mutex::new(vec![0; TOTAL as usize * BLOCK]), writable: true };
    let sb = Superblock { fs_uuid: [0x71; 16], generation: 1, slot: 1, total_blocks: TOTAL, global_reserve: 4096,
        next_root_id: 2, dirhash_key: [0x29; 16], ..Superblock::default() };
    let mut files = Files::format(DeviceStore(&plain), &sb).unwrap();
    files.fsync(&plain, &mut Committer::format(sb)).unwrap();
    drop(files);
    if journal {
        let chosen = recover::recover(&plain, true).unwrap();
        crate::breenfs::journal_apply::add_region(&plain, chosen, 2048).unwrap().unwrap();
    }
    let media = Media { bytes: plain.bytes.into_inner().unwrap(), cache: BTreeMap::new(), flushes: 0 };
    let disk = Arc::new(VolatileDisk(Mutex::new(media)));
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(NoWait)), 1268, 1).unwrap();
    let ino = fs.create(2, NAME, NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) }).unwrap();
    let node = fs.open(ino).unwrap();
    (disk, fs, node)
}

fn bytes() -> Vec<u8> {
    (0..5 * BLOCK + 77).map(|i| (i * 13 + i / BLOCK) as u8 | 1).collect()
}

/// A write as write(2) makes it, by a description with these status flags.
fn write(fs: &BreenFs<NoWait>, node: &VNode, status: u32) {
    let request = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    let written = fs.write(node, request, &bytes()).unwrap().bytes as u64;
    assert_eq!(synced::file(status, fs, node, 0, written), Ok(bytes().len() as u64));
}

/// The file as the next boot reads it, or None if it has no such name.
fn after_boot(image: Vec<u8>) -> Option<Vec<u8>> {
    let disk = Arc::new(Disk { bytes: Mutex::new(image), writable: true });
    let fs = BreenFs::mount_writable(disk, Arc::new(BufferCache::new(NoWait)), 1269, 1).unwrap();
    let node = fs.open(fs.lookup(2, NAME).ok()?).unwrap();
    let mut read = vec![0; 8 * BLOCK];
    let count = fs.read(&node, 0, &mut read).unwrap();
    read.truncate(count);
    Some(read)
}

/// The file is whole after a cut now, whatever the disk wrote of its cache.
fn assert_kept(way: &str, disk: &VolatileDisk) {
    let cuts: [&dyn Fn(u64) -> bool; 4] = [&|_| false, &|_| true, &|block| block % 2 == 0, &|block| block % 3 == 1];
    for (cut, written) in cuts.iter().enumerate() {
        assert!(after_boot(disk.cut(written)) == Some(bytes()), "{way}: cut {cut} lost the file's bytes");
    }
}

#[test]
fn every_promise_survives_a_cut_that_loses_the_disks_cache() {
    type Promise = fn(&BreenFs<NoWait>, &Arc<VNode>);
    let promises: [(&str, Promise); 7] = [
        ("fsync", |fs, node| { write(fs, node, 0); fs.fsync(node, false).unwrap(); }),
        ("fdatasync", |fs, node| { write(fs, node, 0); fs.fsync(node, true).unwrap(); }),
        ("O_SYNC", |fs, node| write(fs, node, O_SYNC)),
        ("O_DSYNC", |fs, node| write(fs, node, O_DSYNC)),
        ("sync and syncfs", |fs, node| { write(fs, node, 0); FileSystem::sync(fs).unwrap(); }),
        ("umount", |fs, node| { write(fs, node, 0); fs.shutdown("home", u64::MAX).unwrap(); }),
        ("msync", |fs, node| {
            let bytes = bytes();
            fs.resize(node, bytes.len() as u64, false, &|_| Ok(())).unwrap();
            let mapped = bind_host(node.clone(), bytes.len().next_multiple_of(BLOCK) as u64, true, true, true);
            for (at, byte) in bytes.iter().enumerate() {
                mapped.store(at as u64, *byte).unwrap();
            }
            sync_range(node, 0, bytes.len().div_ceil(BLOCK) as u64).unwrap();
        }),
    ];
    for journal in [false, true] {
        // Without a promise the bytes are in the cache at most: the disk forgets.
        let (disk, fs, node) = volume(journal);
        write(&fs, &node, 0);
        assert_ne!(after_boot(disk.cut(|_| false)), Some(bytes()), "the disk kept what nobody flushed");
        for (way, promise) in promises {
            let (disk, fs, node) = volume(journal);
            promise(&fs, &node);
            assert_kept(&format!("{way}, journal {journal}"), &disk);
        }
    }
}

/// The suite's buffer-cache/fsync-flush reads `device_flushes`: it must rise
/// with the flushes that reach the disk, on a volume with a journal and on one
/// without. The persistent install's root is mounted without one, where the
/// journal's own count stays 0 however many fsyncs reach the disk.
#[test]
fn the_flush_count_follows_the_disk_with_and_without_a_journal() {
    for journal in [false, true] {
        let (disk, fs, node) = volume(journal);
        let count = |field| {
            let mut text = String::new();
            fs.mutation_costs("root", &mut text).unwrap();
            crate::journal_space::guest_flushes::root_flushes(&text, field).unwrap()
        };
        FileSystem::sync(fs.as_ref()).unwrap();
        let flushed = || disk.0.lock().unwrap().flushes;
        let (before, reached) = (count("device_flushes"), flushed());
        write(&fs, &node, 0);
        fs.fsync(&node, false).unwrap();
        assert!(flushed() > reached, "an fsync did not flush the disk");
        assert_eq!(count("device_flushes") - before, flushed() - reached, "journal {journal}");
        assert_eq!(count("journal_flushes") != 0, journal);
    }
}

/// What Debian's kernel gave for O_DIRECT reads of ext4 through read(2) and
/// pread(2), at places before, at, and after the end of files that end in the
/// middle of a block, at the end of one, and nowhere.
#[test]
fn a_direct_read_at_or_past_the_end_is_the_end_wherever_it_is() {
    use crate::ipc::fd::status_flags::O_DIRECT;
    const REFUSED: Result<usize, u64> = Err(errno::EINVAL as u64);
    let (_disk, fs, node) = volume(true);
    let read = |status, at, length: usize| {
        let length = direct_io::begin_read(status, fs.as_ref(), &node, at, length as u64)? as usize;
        fs.read(&node, at, &mut vec![0; length]).map_err(u64::from)
    };
    for (size, cases) in [
        (1300, &[
            (0, 100, REFUSED), (0, 512, Ok(512)), (0, 536, REFUSED), (0, 4096, Ok(1300)), (0, 4200, Ok(1300)),
            (512, 512, Ok(512)), (512, 4200, Ok(788)), (1000, 512, REFUSED), (1000, 4096, REFUSED),
            (1024, 100, REFUSED), (1024, 512, Ok(276)), (1024, 536, REFUSED), (1024, 4096, Ok(276)),
            // dd's last read, after the 276 bytes before it, and what is past it.
            (1300, 512, Ok(0)), (1300, 100, Ok(0)), (1301, 512, Ok(0)), (1536, 100, Ok(0)), (2000, 4200, Ok(0)), (9000, 512, Ok(0)),
        ][..]),
        (5000, &[
            (0, 4096, Ok(4096)), (0, 4200, REFUSED), (1024, 4096, Ok(3976)), (4096, 536, REFUSED), (4096, 4200, Ok(904)),
            (4096, 512, Ok(512)), (2000, 512, REFUSED), (5000, 512, Ok(0)), (5120, 512, Ok(0)),
        ][..]),
        (1024, &[(512, 4200, Ok(512)), (1000, 512, REFUSED), (1024, 512, Ok(0)), (1024, 100, Ok(0)), (1300, 512, Ok(0))][..]),
        (0, &[(0, 512, Ok(0)), (0, 100, Ok(0)), (1000, 512, Ok(0))][..]),
    ] {
        fs.resize(&node, size, false, &|_| Ok(())).unwrap();
        for &(at, length, wanted) in cases {
            assert_eq!(read(O_DIRECT, at, length), wanted, "{length} bytes at {at} of {size}");
            let plain = size.saturating_sub(at).min(length as u64) as usize;
            assert_eq!(read(0, at, length), Ok(plain), "{length} bytes at {at} of {size}, through the cache");
        }
    }
}
