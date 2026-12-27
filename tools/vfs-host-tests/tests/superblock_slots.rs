use crate::{
    attrs::InodeAttrs,
    block::{cache::BufferCache, BlockDevice, BlockError},
    breenfs::{
        commit::{slot_block, Error},
        format::{Superblock, BLOCK_SIZE},
        recover,
        vfs::{measurement::publication_waiter, BreenFs},
    },
    errno::Errno,
    read_conformance::{Disk, NoWait},
    syscall_errno::EIO,
    trait_adapter::Device,
    vfs::{FileSystem, NewNode},
};
use breenfs_host_tests::recording::{Event, RecordingDevice, SECTOR_SIZE};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotOperation {
    Write { start: u64, sectors: usize },
    Flush,
}

struct SlotDisk {
    recording: Device,
    operations: Mutex<Vec<SlotOperation>>,
    fail: Option<SlotOperation>,
    write_limit: usize,
}

impl SlotDisk {
    fn record(&self, operation: SlotOperation) -> Result<(), BlockError> {
        let mut operations = self.operations.lock().unwrap();
        let is_fault = self.fail == Some(operation)
            && (operation != SlotOperation::Flush || operations.contains(&SlotOperation::Flush));
        operations.push(operation);
        if is_fault {
            Err(BlockError::IoError)
        } else {
            Ok(())
        }
    }
}

impl BlockDevice for SlotDisk {
    fn block_size(&self) -> usize {
        self.recording.block_size()
    }
    fn num_blocks(&self) -> u64 {
        self.recording.num_blocks()
    }
    fn max_single_write_bytes(&self) -> usize {
        self.write_limit
    }
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.recording.read_block(block, bytes)
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.write_blocks(block, 1, bytes)
    }
    fn write_blocks(&self, start: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        let sectors_per_slot = (BLOCK_SIZE / self.block_size()) as u64;
        if (16 * sectors_per_slot..20 * sectors_per_slot).contains(&start)
            || start >= self.num_blocks() - 4 * sectors_per_slot
        {
            self.record(SlotOperation::Write {
                start,
                sectors: count,
            })?;
        }
        self.recording.write_blocks(start, count, bytes)
    }
    fn flush(&self) -> Result<(), BlockError> {
        self.record(SlotOperation::Flush)?;
        self.recording.flush()
    }
}

#[test]
fn fsync_publishes_whole_slots_between_flushes() {
    use SlotOperation::{Flush, Write};

    let image = crate::model::image();
    let previous = Superblock::decode(&image[17 * BLOCK_SIZE..18 * BLOCK_SIZE]).unwrap();
    let generation = previous.generation + 1;
    let slot = (previous.slot + 1) % 4;
    let sectors = BLOCK_SIZE / SECTOR_SIZE;
    let a = slot_block(previous.total_blocks, 0, slot) * sectors as u64;
    let b = slot_block(previous.total_blocks, 1, slot) * sectors as u64;
    let ring_a = Write { start: a, sectors };
    let ring_b = Write { start: b, sectors };
    for (write_limit, fail) in [
        (BLOCK_SIZE, None),
        (BLOCK_SIZE, Some(ring_b)),
        (BLOCK_SIZE, Some(Flush)),
        (0, None),
    ] {
        let disk = Arc::new(SlotDisk {
            recording: Device(Arc::new(RecordingDevice::new(image.clone()).unwrap())),
            operations: Mutex::new(Vec::new()),
            fail,
            write_limit,
        });
        let cache = Arc::new(BufferCache::new(NoWait));
        let fs = BreenFs::mount_writable(disk.clone(), cache.clone(), 77, 1).unwrap();
        let ino = fs
            .create(
                2,
                b"whole-slot",
                NewNode::Regular {
                    attrs: InodeAttrs::new(0o644, 0, 0),
                },
            )
            .unwrap();
        let file = fs.open(ino).unwrap();
        for start in [a, b] {
            for sector in start..start + sectors as u64 {
                let mut old = [0xff; SECTOR_SIZE];
                cache.read(disk.as_ref(), sector, &mut old).unwrap();
                assert_eq!(old, [0; SECTOR_SIZE]);
            }
        }

        let waiter = publication_waiter(&fs);
        assert_eq!(waiter.generation(), generation);
        assert_eq!(waiter.result(), None);
        let result = fs.fsync(&file, false);
        let attempts = disk.operations.lock().unwrap();
        let mut expected = vec![Flush];
        if write_limit == 0 {
            for start in [a, b] {
                expected.extend((start..start + sectors as u64).map(|sector| Write {
                    start: sector,
                    sectors: 1,
                }));
            }
        } else {
            expected.extend([ring_a, ring_b]);
        }
        if fail != Some(ring_b) {
            expected.push(Flush);
        }
        assert_eq!(*attempts, expected);
        drop(attempts);

        let durable = disk.recording.0.durable_image();
        if fail.is_none() {
            assert_eq!(result, Ok(()));
            assert_eq!(waiter.result(), Some(Ok(())));
            for start in [a, b] {
                for sector in start..start + sectors as u64 {
                    let offset = sector as usize * SECTOR_SIZE;
                    let mut bytes = [0; SECTOR_SIZE];
                    cache.read(disk.as_ref(), sector, &mut bytes).unwrap();
                    assert_eq!(bytes, durable[offset..offset + SECTOR_SIZE]);
                }
            }
        } else {
            assert_eq!(result, Err(Errno(EIO)));
            assert_eq!(waiter.result(), Some(Err(Error::EIO)));
            assert_eq!(fs.read_only(), Ok(true));
        }
        let recovery = |bytes| {
            recover::recover(
                &Device(Arc::new(RecordingDevice::new(bytes).unwrap())),
                false,
            )
            .unwrap()
        };
        if fail == Some(ring_b) {
            let mut between_rings = durable.clone();
            // Power can fail after ring A reaches the medium but before B.
            // Use the recorder's completed sectors to model that crash image.
            for event in disk.recording.0.events() {
                if let Event::Write { sector, bytes } = event {
                    if (a..a + sectors as u64).contains(&sector) {
                        let offset = sector as usize * SECTOR_SIZE;
                        between_rings[offset..offset + SECTOR_SIZE].copy_from_slice(&bytes);
                    }
                }
            }
            let recovered = recovery(between_rings);
            assert_eq!((recovered.generation, recovered.ring), (generation, 0));
        }
        let recovered = recovery(durable);
        assert_eq!(
            recovered.generation,
            if fail.is_none() {
                generation
            } else {
                previous.generation
            }
        );
    }
}

/// A disk with one block that cannot be read.
struct BadBlock {
    disk: Disk,
    block: u64,
}

impl BlockDevice for BadBlock {
    fn block_size(&self) -> usize {
        self.disk.block_size()
    }
    fn num_blocks(&self) -> u64 {
        self.disk.num_blocks()
    }
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        if block == self.block {
            return Err(BlockError::IoError);
        }
        self.disk.read_block(block, bytes)
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.disk.write_block(block, bytes)
    }
    fn flush(&self) -> Result<(), BlockError> {
        self.disk.flush()
    }
}

/// Six commits on a writable mount of `disk`.
fn commits(disk: &Arc<Disk>, name: &str) {
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(NoWait)), 78, 1).unwrap();
    for n in 0..6 {
        let attrs = InodeAttrs::new(0o644, 0, 0);
        let ino = fs.create(2, format!("{name}{n}").as_bytes(), NewNode::Regular { attrs }).unwrap();
        fs.fsync(&fs.open(ino).unwrap(), false).unwrap();
    }
}

fn disk(bytes: &[u8]) -> Arc<Disk> {
    Arc::new(Disk { bytes: Mutex::new(bytes.to_vec()), writable: true })
}

fn block(bytes: &mut [u8], n: usize) -> &mut [u8] {
    &mut bytes[n * BLOCK_SIZE..][..BLOCK_SIZE]
}

/// The generation and the size that a writable recovery of `bytes` chooses. One
/// that is refused has written nothing.
fn recovered(bytes: &[u8]) -> Result<(u64, usize), Error> {
    let disk = disk(bytes);
    let found = recover::recover(disk.as_ref(), true);
    if found.is_err() {
        assert!(*disk.bytes.lock().unwrap() == bytes, "a refused recovery wrote");
    }
    found.map(|sb| (sb.generation, sb.total_blocks as usize))
}

/// The model's image with `spare` blocks after it, its newest superblock, and
/// how many blocks it has.
fn padded(spare: usize) -> (Vec<u8>, Superblock, usize) {
    let mut image = crate::model::image();
    let newest = Superblock::decode(&image[17 * BLOCK_SIZE..18 * BLOCK_SIZE]).unwrap();
    let volume = image.len() / BLOCK_SIZE;
    image.resize((volume + spare) * BLOCK_SIZE, 0);
    (image, newest, volume)
}

/// `sb` at `generation` as a copy for ring B, of a volume of `blocks` blocks.
fn ring_b(sb: &Superblock, uuid: [u8; 16], generation: u64, blocks: usize) -> Vec<u8> {
    let slot = (generation % 4) as u8;
    Superblock { fs_uuid: uuid, generation, slot, ring: 1, total_blocks: blocks as u64, ..sb.clone() }.encode().to_vec()
}

/// Ring B is the last four blocks of the volume, which can be smaller than its
/// partition: the newest commit comes back from there when its copy in ring A is
/// damaged. What is after the volume stays as it was, whatever it looks like.
#[test]
fn a_volume_smaller_than_its_partition_keeps_its_second_ring() {
    for spare in [1, 3, 4, 64] {
        let (mut image, _, volume) = padded(spare);
        for n in volume..volume + spare {
            block(&mut image, n).fill(n as u8);
            // Data that begins as a superblock does is still not the volume's.
            block(&mut image, n)[..8].copy_from_slice(b"BREENFSS");
        }
        let after = image[volume * BLOCK_SIZE..].to_vec();
        let disk = disk(&image);
        commits(&disk, "first");
        commits(&disk, "second");
        let mut left = disk.bytes.lock().unwrap().clone();
        let newest = recover::recover(disk.as_ref(), false).unwrap();
        block(&mut left, 16 + usize::from(newest.slot)).fill(0xa5);
        let disk = self::disk(&left);
        let found = recover::recover(disk.as_ref(), true).map(|sb| (sb.generation, sb.total_blocks));
        assert_eq!(found, Ok((newest.generation, volume as u64)), "{spare} spare blocks");
        commits(&disk, "third");
        assert!(disk.bytes.lock().unwrap()[volume * BLOCK_SIZE..] == after, "{spare} spare blocks were written");
    }
}

/// Without ring A, the copies for ring B among the partition's last four blocks
/// say how large the volume is: a volume that fills its partition comes back from
/// them. A smaller one does if a kernel before this left a copy there, which can
/// be old, and is refused if not.
#[test]
fn ring_b_alone_says_the_size_only_from_the_end_of_the_partition() {
    for (spare, copy, comes_back) in [(0, false, true), (4, true, true), (64, true, true), (1, false, false), (64, false, false)] {
        let (mut image, sb, volume) = padded(spare);
        if copy {
            block(&mut image, volume + spare - 4 + usize::from(sb.slot))
                .copy_from_slice(&ring_b(&sb, sb.fs_uuid, sb.generation, volume));
        }
        let disk = disk(&image);
        commits(&disk, "after the copy");
        let newest = recover::recover(disk.as_ref(), false).unwrap().generation;
        let mut image = disk.bytes.lock().unwrap().clone();
        image[16 * BLOCK_SIZE..20 * BLOCK_SIZE].fill(0);
        let expected = if comes_back { Ok((newest, volume)) } else { Err(Error::NoGeneration) };
        assert_eq!(recovered(&image), expected, "{spare} spare blocks, copy {copy}");
    }
}

/// A superblock of another volume at the partition's end refuses the mount, as
/// it would say the size if ring A were lost later. Nothing is written.
#[test]
fn another_volume_at_the_end_of_the_partition_refuses_the_mount() {
    for (spare, generation, blocks_less, same_uuid) in [(1, 3, 0, false), (2, 3, 0, false), (4, 2, 0, false),
        (64, 1_000_001, 0, false), (64, 2, 4, false), (64, 2, 0, true)]
    {
        let (mut image, sb, volume) = padded(spare);
        let partition = volume + spare;
        // The first spare block has other data, when there is room for both.
        block(&mut image, volume).fill(0x77);
        let uuid = if same_uuid { sb.fs_uuid } else { [0xee; 16] };
        block(&mut image, partition - 4 + (generation % 4) as usize)
            .copy_from_slice(&ring_b(&sb, uuid, generation, partition - blocks_less));
        assert_eq!(recovered(&image), Err(Error::UuidMismatch), "{spare} spare blocks, generation {generation}");
    }
}

/// An older volume's ring B before the partition's last four blocks is never
/// taken for this volume's, though its roots are whole.
#[test]
fn an_older_ring_b_before_the_end_of_the_partition_is_not_chosen() {
    for (blocks_less, bad) in [(4, true), (4, false), (3, false), (1, false)] {
        let (mut image, sb, volume) = padded(64);
        let old = volume + 64 - blocks_less;
        for generation in sb.generation + 1..sb.generation + 5 {
            block(&mut image, old - 4 + (generation % 4) as usize)
                .copy_from_slice(&ring_b(&sb, sb.fs_uuid, generation, old));
        }
        let disk = disk(&image);
        commits(&disk, "new");
        let mut left = disk.bytes.lock().unwrap().clone();
        left[16 * BLOCK_SIZE..20 * BLOCK_SIZE].fill(0);
        if !bad {
            assert_eq!(recovered(&left), Err(Error::NoGeneration), "older volume {blocks_less} blocks less");
            continue;
        }
        // Each of the last four blocks, whichever a mount of before marked.
        for from_end in 1..5 {
            let disk = BadBlock { disk: Disk { bytes: Mutex::new(left.clone()), writable: true },
                block: (volume + 64 - from_end) as u64 };
            assert!(recover::recover(&disk, true).is_err(), "bad block {from_end} from the end");
            assert!(*disk.disk.bytes.lock().unwrap() == left, "a refused recovery wrote");
        }
    }
}

/// A block that is in neither ring can be unreadable, also when ring A is lost.
/// One of the partition's last four refuses the mount, as it can hide another
/// volume's superblock.
#[test]
fn a_bad_block_outside_the_rings_does_not_end_recovery() {
    for (spare, from_end, ring_a) in [(0, 7, false), (0, 5, false), (64, 5, true), (64, 1, true)] {
        let (mut image, sb, volume) = padded(spare);
        if !ring_a {
            image[16 * BLOCK_SIZE..20 * BLOCK_SIZE].fill(0);
        }
        let disk = BadBlock { disk: Disk { bytes: Mutex::new(image), writable: true },
            block: (volume + spare - from_end) as u64 };
        let found = recover::recover(&disk, true).map(|sb| sb.generation);
        let expected = if spare != 0 && from_end <= 4 { Err(Error::BlockRead(BlockError::IoError)) } else { Ok(sb.generation) };
        assert_eq!(found, expected, "{spare} spare blocks, {from_end} from the end");
    }
}
