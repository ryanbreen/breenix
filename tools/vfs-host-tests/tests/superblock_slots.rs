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

/// Ring B is the last four blocks of the volume, which can be smaller than its
/// partition: a volume without its ring A comes back at its newest commit, also
/// when a volume that was there before left the higher generations of its own
/// ring B. That one had `older` blocks fewer than the partition.
#[test]
fn a_volume_smaller_than_its_partition_keeps_its_second_ring() {
    for (padding, older) in [
        (1, None), (3, None), (4, None), (64, None),
        (1, Some(0)), (2, Some(0)), (3, Some(1)), (1, Some(3)), (4, Some(2)), (5, Some(3)),
        (64, Some(0)), (64, Some(1)), (64, Some(3)),
    ] {
        let mut image = crate::model::image();
        let volume = image.len() / BLOCK_SIZE;
        let partition = volume + padding;
        image.resize(partition * BLOCK_SIZE, 0);
        for slot in 0..4u8 {
            let Some(older) = older else { break };
            let left = Superblock {
                fs_uuid: [0xee; 16],
                generation: 1_000_000 + u64::from(slot),
                slot,
                ring: 1,
                total_blocks: (partition - older) as u64,
                ..Superblock::decode(&image[17 * BLOCK_SIZE..18 * BLOCK_SIZE]).unwrap()
            };
            // The volume's own ring B is over what was there.
            let block = partition - older - 4 + usize::from(slot);
            if !(volume - 4..volume).contains(&block) {
                image[block * BLOCK_SIZE..][..BLOCK_SIZE].copy_from_slice(&left.encode());
            }
        }
        let device = |bytes| Arc::new(Disk { bytes: Mutex::new(bytes), writable: true });
        let disk = device(image);
        commits(&disk, "first");
        commits(&disk, "second");
        let mut left = disk.bytes.lock().unwrap().clone();
        let newest = recover::recover(disk.as_ref(), false).unwrap().generation;
        left[16 * BLOCK_SIZE..20 * BLOCK_SIZE].fill(0);
        let disk = device(left);
        let found = recover::recover(disk.as_ref(), true).map(|sb| (sb.generation, sb.total_blocks));
        assert_eq!(found, Ok((newest, volume as u64)), "padding {padding} older {older:?}");
        commits(&disk, "third");
    }
}

/// A block that is in neither ring can be unreadable: recovery without ring A
/// does not need the blocks before ring B, nor a mount those after the volume.
#[test]
fn a_bad_block_outside_the_rings_does_not_end_recovery() {
    for (padding, from_end, ring_a) in [(0, 7, false), (0, 5, false), (64, 1, true)] {
        let mut image = crate::model::image();
        let newest = Superblock::decode(&image[17 * BLOCK_SIZE..18 * BLOCK_SIZE]).unwrap().generation;
        image.resize(image.len() + padding * BLOCK_SIZE, 0);
        if !ring_a {
            image[16 * BLOCK_SIZE..20 * BLOCK_SIZE].fill(0);
        }
        let block = (image.len() / BLOCK_SIZE - from_end) as u64;
        let disk = BadBlock { disk: Disk { bytes: Mutex::new(image), writable: true }, block };
        let found = recover::recover(&disk, true).map(|sb| sb.generation);
        assert_eq!(found, Ok(newest), "padding {padding}, {from_end} from the end");
    }
}
