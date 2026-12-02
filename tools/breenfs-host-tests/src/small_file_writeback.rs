//! bbench small-files through the production filesystem and buffer cache.
use super::*;
use crate::block::cache::bound_for_memory;
use std::sync::Mutex as HostMutex;

// origin/main 71732f370 on the same fixture and worker schedule, with
// its 64 KiB device limit and no pooled window.
const MAIN_DEVICE_WRITES: u64 = 12_810;
const SECTOR: usize = 512;
const SHARDS: usize = 100;
const FILES_PER_SHARD: usize = 100;
const PAYLOAD: [u8; 128] = [0xa5; 128];

#[path = "small_files_stat.rs"]
mod small_files_stat;

struct CountingDisk {
    bytes: HostMutex<Vec<u8>>,
    writes: AtomicU64,
}

impl BlockDevice for CountingDisk {
    fn block_size(&self) -> usize {
        SECTOR
    }

    fn num_blocks(&self) -> u64 {
        (self.bytes.lock().unwrap().len() / SECTOR) as u64
    }

    fn max_single_write_bytes(&self) -> usize {
        484 * 1024
    }

    fn max_write_window_bytes(&self) -> usize {
        16 * self.max_single_write_bytes()
    }

    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.read_blocks(block, 1, bytes)
    }

    fn read_blocks(&self, first: u64, count: usize, bytes: &mut [u8]) -> Result<(), BlockError> {
        let start = first as usize * SECTOR;
        assert_eq!(bytes.len(), count * SECTOR);
        bytes.copy_from_slice(&self.bytes.lock().unwrap()[start..start + bytes.len()]);
        Ok(())
    }

    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.write_blocks(block, 1, bytes)
    }

    fn write_blocks(&self, first: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        let start = first as usize * SECTOR;
        assert_eq!(bytes.len(), count * SECTOR);
        self.bytes.lock().unwrap()[start..start + bytes.len()].copy_from_slice(bytes);
        self.writes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
}

fn small_files_mount(id: usize) -> (Arc<BreenFs<YieldWait>>, Arc<CountingDisk>) {
    let mut sb = superblock(175);
    sb.total_blocks = 32 * 1024;
    let disk = Arc::new(CountingDisk {
        bytes: HostMutex::new(alloc::vec![0; sb.total_blocks as usize * BLOCK_SIZE]),
        writes: AtomicU64::new(0),
    });
    let mut formatted = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    formatted
        .fsync(disk.as_ref(), &mut Committer::format(sb))
        .unwrap();
    drop(formatted);
    let cache = Arc::new(BufferCache::with_capacity(
        YieldWait,
        bound_for_memory(2 << 30),
    ));
    let fs = BreenFs::mount_writable(disk.clone(), cache, id, 1).unwrap();
    measurement::fix_dirtyable(&fs, 8192);
    (fs, disk)
}

#[test]
fn bbench_small_files_stays_within_main_device_writes() {
    let (fs, disk) = small_files_mount(3_464_174);
    let directory = || NewNode::Directory {
        attrs: InodeAttrs::new(0o700, 0, 0),
    };
    let before = disk.writes.load(Ordering::Relaxed);
    let sample = fs.create(ROOT_DIR, b"small-files", directory()).unwrap();
    let shards: Vec<_> = (0..SHARDS)
        .map(|shard| {
            fs.create(
                sample,
                alloc::format!("{shard:04x}").as_bytes(),
                directory(),
            )
            .unwrap()
        })
        .collect();
    let names: Vec<_> = (0..FILES_PER_SHARD)
        .map(|entry| alloc::format!("artifact-{entry:04x}.o"))
        .collect();

    // Advance the ordinary worker's clock at fixed file boundaries. Both
    // builds see the same schedule and include directory setup in the count.
    let mut now = 0;
    let mut worker_tick = || {
        now += crate::commit_policy::COMMIT_INTERVAL_NS;
        measurement::service_at(&fs, now).unwrap();
    };
    for &dir in &shards {
        for name in &names {
            let mut opened = None;
            fs.create_open(
                dir,
                name.as_bytes(),
                NodeKind::Regular,
                &|_| Ok(InodeAttrs::new(0o600, 0, 0)),
                &mut |node| {
                    opened = Some(node);
                    Ok(())
                },
            )
            .unwrap();
            write_at(&fs, &opened.unwrap(), 0, &PAYLOAD);
        }
        worker_tick();
    }
    let created = disk.writes.load(Ordering::Relaxed) - before;
    for &dir in &shards {
        for name in &names {
            let ino = fs.lookup(dir, name.as_bytes()).unwrap();
            assert_eq!(fs.getattr(ino).unwrap().size, PAYLOAD.len() as u64);
        }
        worker_tick();
    }
    let statted = disk.writes.load(Ordering::Relaxed) - before - created;
    for &dir in &shards {
        for name in &names {
            fs.unlink_file(dir, name.as_bytes(), &|_, _| Ok(()))
                .unwrap()
                .unwrap();
        }
        worker_tick();
    }
    let total = disk.writes.load(Ordering::Relaxed) - before;
    println!(
        "small-files device writes: create={created} stat={statted} unlink={} total={total}",
        total - created - statted
    );
    assert!(
        total <= MAIN_DEVICE_WRITES,
        "{total} device writes exceed main's {MAIN_DEVICE_WRITES}"
    );
}
