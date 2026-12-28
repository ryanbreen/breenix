use breenfs_host_tests::{
    btree::{self, NodeStore},
    commit::{Committer, DeviceStore},
    format::{self, Key, Ref, Superblock, BLOCK_SIZE, NODE_SIZE},
    ops::Files,
    recording::RecordingDevice,
    recover,
    scrub::{BadAddress, Kind, Pace, Scrub, Store},
};
use std::{cell::{Cell, RefCell}, collections::BTreeMap, fs, process::Command, sync::OnceLock};

struct ReadStore<'a> {
    base: DeviceStore<'a>,
    flips: BTreeMap<u64, usize>,
    data_reads: RefCell<Vec<u64>>,
    /// The largest run that has a buffer.
    memory: usize,
    unreadable: Option<u64>,
    requests: Cell<u64>,
    io: Cell<usize>,
}
impl NodeStore for ReadStore<'_> {
    fn get(&self, addr: u64) -> Result<Vec<u8>, btree::Error> {
        self.io.set(self.io.get() + NODE_SIZE);
        self.requests.set(self.requests.get() + 1);
        let mut bytes = self.base.get(addr)?;
        if let Some(&offset) = self.flips.get(&addr) {
            bytes[offset] ^= 1;
        }
        Ok(bytes)
    }
    fn put(&mut self, _: u64, _: Vec<u8>) -> Result<(), btree::Error> {
        unreachable!()
    }
    fn alloc(&mut self) -> Result<u64, btree::Error> {
        unreachable!()
    }
}
impl Store for ReadStore<'_> {
    fn data(&self, addr: u64, blocks: usize) -> Result<Vec<u8>, btree::Error> {
        let range = addr..addr + blocks as u64;
        self.io.set(self.io.get() + blocks * BLOCK_SIZE);
        self.requests.set(self.requests.get() + 1);
        if blocks > self.memory {
            return Err(btree::Error::allocation(addr));
        }
        if self.unreadable.is_some_and(|bad| range.contains(&bad)) {
            return Err(btree::Error::Store);
        }
        self.data_reads.borrow_mut().extend(range.clone());
        let mut bytes = Store::data(&self.base, addr, blocks)?;
        for (&bad, &offset) in self.flips.range(range) {
            bytes[(bad - addr) as usize * BLOCK_SIZE + offset] ^= 1;
        }
        Ok(bytes)
    }
}
fn store(dev: &RecordingDevice) -> ReadStore<'_> {
    ReadStore {
        base: DeviceStore(dev),
        flips: BTreeMap::new(),
        data_reads: RefCell::new(Vec::new()),
        memory: usize::MAX,
        unreadable: None,
        requests: Cell::new(0),
        io: Cell::new(0),
    }
}
fn image() -> Vec<u8> {
    static IMAGE: OnceLock<Vec<u8>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("breenfs-scrub-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            // One multi-block REF, large enough to pause inside it and cap bad-address reporting.
            fs::write(dir.join("file"), vec![0x39; 70 * BLOCK_SIZE]).unwrap();
            let path = dir.with_extension("img");
            let output = Command::new(env!("CARGO_BIN_FILE_BREENFS_breenfs-mkfs"))
                .args([
                    "--no-journal",
                    "--size",
                    "67108864",
                    "--time",
                    "0",
                    "--uuid",
                    "00112233445566778899aabbccddeeff",
                    "--hash-key",
                    "000102030405060708090a0b0c0d0e0f",
                    "--populate",
                ])
                .arg(&dir)
                .arg(&path)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let bytes = fs::read(&path).unwrap();
            fs::remove_file(path).unwrap();
            fs::remove_dir_all(dir).unwrap();
            bytes
        })
        .clone()
}
fn allocations(s: &impl NodeStore, sb: &Superblock) -> Vec<(Key, Ref)> {
    btree::range(
        s,
        sb.space_root,
        Key {
            object: 0,
            item_type: 0,
            offset: 0,
        },
        Key {
            object: u64::MAX,
            item_type: u8::MAX,
            offset: u64::MAX,
        },
    )
    .unwrap()
    .into_iter()
    .filter(|(k, _)| k.item_type == format::REF)
    .map(|(k, b)| (k, Ref::decode(&b).unwrap()))
    .collect()
}
fn finish(scrub: &mut Scrub, s: &impl Store, sb: &Superblock) {
    for _ in 0..512 {
        if scrub.completion().is_some() {
            return;
        }
        assert!(
            scrub
                .step(s, sb.space_root, sb.generation, NODE_SIZE)
                .unwrap()
                <= NODE_SIZE
        );
    }
    panic!("scrub did not finish");
}
fn check(dev: &RecordingDevice, tag: &str) {
    let path = std::env::temp_dir().join(format!(
        "breenfs-scrub-check-{}-{tag}.img",
        std::process::id()
    ));
    fs::write(&path, dev.durable_image()).unwrap();
    let out = Command::new(env!("CARGO_BIN_FILE_BREENFS_breenfs-check"))
        .arg("--full")
        .arg(&path)
        .output()
        .unwrap();
    fs::remove_file(path).unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
}
#[test]
fn visits_allocations_once_and_names_corruption_without_writing() {
    let dev = RecordingDevice::new(image()).unwrap();
    let mut sb = recover::recover(&dev, false).unwrap();
    let mut committer = Committer::new(sb.clone());
    // DEAD is an allocation too, even though no root points at it.
    let mut txn = breenfs_host_tests::txn::Transaction::new_owned(
        DeviceStore(&dev),
        sb.space_root,
        sb.generation + 1,
    )
    .unwrap();
    let dead = txn.create_tree(sb.fs_uuid).unwrap();
    txn.release(dead.addr, 4, true).unwrap();
    sb = committer.commit(&dev, &mut txn, &BTreeMap::new()).unwrap();
    drop(txn);
    let s = store(&dev);
    let refs = allocations(&s, &sb);
    let expected_blocks = refs.iter().map(|(k, _)| k.offset).sum::<u64>() + 4;
    let expected_data: Vec<_> = refs
        .iter()
        .filter(|(_, r)| r.kind == 3)
        .flat_map(|(k, _)| k.object..k.object + k.offset)
        .collect();
    let node = refs.iter().find(|(_, r)| r.kind == 1).unwrap().0.object;
    let events = dev.events();
    let mut scrub = Scrub::new();
    assert_eq!(scrub.step(&s, sb.space_root, sb.generation, 0).unwrap(), 0);
    finish(&mut scrub, &s, &sb);
    assert_eq!(scrub.errors(), 0);
    assert_eq!(scrub.blocks(), expected_blocks);
    assert_eq!(*s.data_reads.borrow(), expected_data);
    assert_eq!(scrub.completion().unwrap().generation, sb.generation);
    let reads = s.data_reads.borrow().len();
    assert_eq!(
        scrub
            .step(&s, sb.space_root, sb.generation, NODE_SIZE)
            .unwrap(),
        0
    );
    assert_eq!(s.data_reads.borrow().len(), reads);
    for (addr, kind) in [
        (expected_data[0], Kind::Data),
        (node, Kind::Node),
        (dead.addr, Kind::Node),
        (sb.space_root.addr, Kind::Node),
    ] {
        let mut bad = store(&dev);
        bad.flips.insert(addr, 80);
        let mut scrub = Scrub::new();
        finish(&mut scrub, &bad, &sb);
        assert_eq!(scrub.errors(), 1);
        assert_eq!(
            scrub.bad(),
            &[BadAddress {
                address: addr,
                kind
            }]
        );
    }
    // A valid CRC cannot hide a misdirected or stale node header.
    for offset in [32, 40] {
        struct HeaderFault<'a> {
            s: ReadStore<'a>,
            addr: u64,
            offset: usize,
        }
        impl NodeStore for HeaderFault<'_> {
            fn get(&self, addr: u64) -> Result<Vec<u8>, btree::Error> {
                let mut b = self.s.get(addr)?;
                if addr == self.addr {
                    b[self.offset] ^= 1;
                    let crc = breenfs_host_tests::crc32c::checksum(&b[12..]);
                    b[8..12].copy_from_slice(&crc.to_le_bytes());
                }
                Ok(b)
            }
            fn put(&mut self, _: u64, _: Vec<u8>) -> Result<(), btree::Error> {
                unreachable!()
            }
            fn alloc(&mut self) -> Result<u64, btree::Error> {
                unreachable!()
            }
        }
        impl Store for HeaderFault<'_> {
            fn data(&self, addr: u64, blocks: usize) -> Result<Vec<u8>, btree::Error> {
                self.s.data(addr, blocks)
            }
        }
        let bad = HeaderFault {
            s: store(&dev),
            addr: node,
            offset,
        };
        let mut scrub = Scrub::new();
        finish(&mut scrub, &bad, &sb);
        assert_eq!(
            scrub.bad(),
            &[BadAddress {
                address: node,
                kind: Kind::Node
            }]
        );
    }
    let mut bad = store(&dev);
    for &addr in &expected_data[..65] {
        bad.flips.insert(addr, 80);
    }
    let mut scrub = Scrub::new();
    finish(&mut scrub, &bad, &sb);
    assert_eq!(scrub.errors(), 65);
    assert_eq!(scrub.bad().len(), 64);
    assert_eq!(
        scrub.bad().iter().map(|b| b.address).collect::<Vec<_>>(),
        expected_data[..64]
    );
    assert_eq!(dev.events(), events);
    assert!(!committer.read_only());
    check(&dev, "populated");
}
#[test]
fn each_batch_uses_the_latest_durable_allocation_after_reuse() {
    let dev = RecordingDevice::new(image()).unwrap();
    let mut sb = recover::recover(&dev, false).unwrap();
    let mut committer = Committer::new(sb.clone());
    let s = store(&dev);
    let refs = allocations(&s, &sb);
    let old: Vec<_> = refs
        .iter()
        .filter(|(_, r)| r.kind == 3)
        .flat_map(|(k, _)| k.object..k.object + k.offset)
        .collect();
    let mut scrub = Scrub::new();
    while s.data_reads.borrow().is_empty() {
        scrub
            .step(&s, sb.space_root, sb.generation, NODE_SIZE)
            .unwrap();
    }
    // Stop inside the long data REF, then replace it through real commits.
    assert!(s.data_reads.borrow().len() < old.len());
    let reads_before = s.data_reads.borrow().len();
    let unread: Vec<_> = old
        .iter()
        .copied()
        .filter(|a| !s.data_reads.borrow().contains(a))
        .collect();
    for n in 0..5 {
        let mut files = Files::new(DeviceStore(&dev), &sb, 1, true).unwrap();
        files.truncate(&dev, 16, 0, Default::default()).unwrap();
        files
            .write(
                &dev,
                16,
                0,
                &vec![0x61 + n; 70 * BLOCK_SIZE],
                Default::default(),
            )
            .unwrap();
        sb = files.fsync(&dev, &mut committer).unwrap();
        drop(files);
        // Promotion happens at commit, after allocation. Stop on the first
        // replacement that actually reuses the old run, before a later
        // replacement can release it again. The reuse assertion below stays exact.
        if allocations(&s, &sb).into_iter().any(|(k, r)| {
            r.kind == 3 && (k.object..k.object + k.offset).any(|a| unread.contains(&a))
        }) {
            break;
        }
    }
    let reused = allocations(&s, &sb)
        .into_iter()
        .any(|(k, r)| r.kind == 3 && (k.object..k.object + k.offset).any(|a| unread.contains(&a)));
    assert!(
        reused,
        "the fixture must actually overwrite formerly scrubbed allocations"
    );
    finish(&mut scrub, &s, &sb);
    assert!(
        s.data_reads.borrow()[reads_before..]
            .iter()
            .any(|a| unread.contains(a)),
        "the resumed scanner must read the reused, previously unscanned tail"
    );
    assert_eq!(scrub.errors(), 0);
    assert_eq!(scrub.completion().unwrap().generation, sb.generation);
    check(&dev, "reused");
}
#[test]
fn completion_is_recorded_by_the_next_commit_and_survives_later_commit_and_recovery() {
    let dev = RecordingDevice::new(image()).unwrap();
    let mut sb = recover::recover(&dev, false).unwrap();
    let mut s = store(&dev);
    let addr = allocations(&s, &sb)
        .into_iter()
        .find(|(_, r)| r.kind == 3)
        .unwrap()
        .0
        .object;
    s.flips.insert(addr, 80);
    let mut scrub = Scrub::new();
    finish(&mut scrub, &s, &sb);
    let done = scrub.completion().unwrap();
    assert_eq!(done.errors, 1);
    let mut committer = Committer::new(sb.clone());
    committer.record_scrub(done.generation, done.errors);
    assert_eq!(
        recover::recover(&dev, false).unwrap().last_scrub_generation,
        0
    );
    for n in 0..2 {
        let mut txn = breenfs_host_tests::txn::Transaction::new_owned(
            DeviceStore(&dev),
            sb.space_root,
            sb.generation + 1,
        )
        .unwrap();
        sb = committer.commit(&dev, &mut txn, &BTreeMap::new()).unwrap();
        assert_eq!(
            (sb.last_scrub_generation, sb.last_scrub_errors),
            (done.generation, 1)
        );
        drop(txn);
        check(&dev, &format!("record-{n}"));
    }
    let remounted = RecordingDevice::new(dev.durable_image()).unwrap();
    let recovered = recover::recover(&remounted, true).unwrap();
    assert_eq!(
        (recovered.last_scrub_generation, recovered.last_scrub_errors),
        (done.generation, 1)
    );
    // The split prepare/publish path used by the kernel preserves the same fields.
    let mut committer = Committer::new(recovered.clone());
    let mut files = Files::new(DeviceStore(&remounted), &recovered, 1, true).unwrap();
    let frozen = committer.freeze().unwrap();
    files.prepare_commit(u64::MAX).unwrap();
    let prepared = frozen.prepare_settled_files(&remounted, &mut files, &mut |_, _| false).unwrap();
    assert_eq!(
        (
            prepared.superblock().last_scrub_generation,
            prepared.superblock().last_scrub_errors
        ),
        (done.generation, 1)
    );
}

#[test]
fn each_step_bounds_and_charges_all_device_reads_including_navigation() {
    let dev = RecordingDevice::new(image()).unwrap();
    let sb = recover::recover(&dev, false).unwrap();
    let s = store(&dev);
    let mut scrub = Scrub::new();
    for _ in 0..512 {
        s.io.set(0);
        let charged = scrub.step(&s, sb.space_root, sb.generation, NODE_SIZE).unwrap();
        assert!(s.io.get() <= NODE_SIZE, "mount exclusion covered {} raw bytes", s.io.get());
        assert_eq!(charged, s.io.get(), "navigation I/O must be charged");
        if scrub.completion().is_some() {
            assert_eq!(scrub.errors(), 0);
            assert_eq!(s.data_reads.borrow().len(), 70);
            return;
        }
    }
    panic!("bounded scanner failed to progress");
}

/// A corrupt SPACE node is met on the way to the items below it and again at its
/// own REF. It is one error, however many addresses the report already lists.
#[test]
fn a_corrupt_space_node_counts_once_past_the_listed_addresses() {
    let dev = RecordingDevice::new(image()).unwrap();
    let mut sb = recover::recover(&dev, false).unwrap();
    let mut committer = Committer::new(sb.clone());
    let mut files = Files::new(DeviceStore(&dev), &sb, 1, true).unwrap();
    // Blocks apart from each other in the file: a REF each, for several leaves.
    for n in 0..900 {
        files.write(&dev, 16, (200 + 2 * n) * BLOCK_SIZE as u64, &[7; BLOCK_SIZE], Default::default()).unwrap();
    }
    sb = files.fsync(&dev, &mut committer).unwrap();
    drop(files);
    let refs = allocations(&store(&dev), &sb);
    let leaves: Vec<_> = refs.iter().filter(|(k, r)| r.kind == 2 && k.object != sb.space_root.addr).collect();
    assert!(leaves.len() > 2, "{} SPACE leaves", leaves.len());
    for (leaf, _) in leaves {
        let mut s = store(&dev);
        s.flips.insert(leaf.object, 80);
        let mut scrub = Scrub::new();
        while scrub.completion().is_none() {
            scrub.step(&s, sb.space_root, sb.generation, 16 * BLOCK_SIZE).unwrap();
        }
        assert_eq!(scrub.errors(), 1);
        // The same walk with every data block it can reach bad too.
        let reached = s.data_reads.take();
        assert!(reached.len() > 64);
        s.flips.extend(reached.iter().map(|&block| (block, 80)));
        let mut scrub = Scrub::new();
        while scrub.completion().is_none() {
            scrub.step(&s, sb.space_root, sb.generation, 16 * BLOCK_SIZE).unwrap();
        }
        assert_eq!(scrub.errors(), reached.len() as u64 + 1, "leaf {}", leaf.object);
        assert_eq!(scrub.bad().len(), 64);
    }
}

/// The data blocks of the image's one long file.
fn file_blocks(s: &impl NodeStore, sb: &Superblock) -> std::ops::Range<u64> {
    let (k, _) = allocations(s, sb).into_iter().find(|(k, r)| r.kind == 3 && k.offset >= 70).unwrap();
    k.object..k.object + k.offset
}

/// A 64 KiB pass reads the blocks of a file 16 at a time, still each of them once,
/// and counts the requests it makes, which is how a scrub knows its own.
#[test]
fn blocks_side_by_side_take_one_request() {
    let dev = RecordingDevice::new(image()).unwrap();
    let sb = recover::recover(&dev, false).unwrap();
    let s = store(&dev);
    let file = file_blocks(&s, &sb);
    s.requests.set(0);
    let mut scrub = Scrub::new();
    let mut passes = 0;
    while scrub.completion().is_none() {
        s.io.set(0);
        let charged = scrub.step(&s, sb.space_root, sb.generation, 16 * BLOCK_SIZE).unwrap();
        assert_eq!(charged, s.io.get());
        assert!(charged <= 16 * BLOCK_SIZE);
        passes += 1;
        assert!(passes < 64, "the scrub does not finish");
    }
    assert_eq!(scrub.errors(), 0);
    assert_eq!(*s.data_reads.borrow(), file.collect::<Vec<_>>());
    assert_eq!(scrub.reads(), s.requests.get());
    let nodes = allocations(&s, &sb).iter().filter(|(_, r)| r.kind != 3).count() as u64;
    // 70 blocks fill 5 runs, and at most one more where a pass ends inside one.
    assert!(scrub.reads() <= 2 * nodes + 6, "{} requests for {nodes} nodes and 70 blocks", scrub.reads());
}

/// A run that the device cannot read, or that finds no memory, is read again
/// block by block: only the blocks at fault are named, and no lack of memory is.
#[test]
fn a_run_that_cannot_be_read_names_the_block_at_fault() {
    let dev = RecordingDevice::new(image()).unwrap();
    let sb = recover::recover(&dev, false).unwrap();
    let file = file_blocks(&store(&dev), &sb);
    let bad = |address: u64| BadAddress { address, kind: Kind::Data };
    let scrubbed = |s: &ReadStore| {
        let mut scrub = Scrub::new();
        for _ in 0..256 {
            if scrub.completion().is_some() {
                return (scrub.errors(), scrub.bad().to_vec(), scrub.blocks());
            }
            scrub.step(s, sb.space_root, sb.generation, 16 * BLOCK_SIZE).unwrap();
        }
        panic!("the scrub does not finish");
    };
    let (_, _, blocks) = scrubbed(&store(&dev));
    for at in [0, 1, 15, 16, 40, 69] {
        let mut s = store(&dev);
        s.unreadable = Some(file.start + at);
        s.flips.insert(file.start + 41, 80);
        assert_eq!(scrubbed(&s), (2, {
            let mut both = vec![bad(file.start + at), bad(file.start + 41)];
            both.sort_by_key(|bad| bad.address);
            both
        }, blocks));
    }
    let mut s = store(&dev);
    s.memory = 1;
    assert_eq!(scrubbed(&s), (0, vec![], blocks));
    assert_eq!(*s.data_reads.borrow(), file.collect::<Vec<_>>());
}

/// The kernel's scrub thread against a disk that takes `read_ns` for a pass, with
/// wakes on the ticks of a clock, and `others` saying when someone else uses the
/// disk: the bytes read, and when each pass started with what budget.
fn paced(seconds: u64, read_ns: u64, tick_ns: u64, others: impl Fn(u64) -> bool) -> (u64, Vec<(u64, usize)>) {
    let (mut now, mut total, mut passes) = (0u64, 0, Vec::new());
    let mut pace = Pace::new(now);
    let mut before = now;
    while now < seconds * 1_000_000_000 {
        let budget = pace.budget();
        passes.push((now, budget));
        now += read_ns;
        total += budget as u64;
        let seen = (before..now).step_by(100_000).any(&others);
        before = now;
        let due = pace.after(now, budget, seen);
        if due > now {
            now = due.next_multiple_of(tick_ns);
        }
    }
    (total, passes)
}

#[test]
fn a_scrub_keeps_its_rate_on_an_idle_disk_and_gives_way_on_a_busy_one() {
    const SECOND: u64 = 1_000_000_000;
    // Alone, whatever the clock's tick and as slow as the disk may be for it.
    for (read_ns, tick_ns) in [(100_000, 1), (300_000, 1_000_000), (1_200_000, 1_000_000), (300_000, 4_000_000)] {
        let (total, _) = paced(10, read_ns, tick_ns, |_| false);
        let rate = total / 10;
        assert!((49_000_000..=50_100_000).contains(&rate), "{rate} bytes/s with a tick of {tick_ns} ns");
    }
    // Someone else reads all the time from 1 s to 2 s.
    let (_, passes) = paced(3, 300_000, 1_000_000, |now| (SECOND..2 * SECOND).contains(&now));
    let taken = |from: u64, to: u64| passes.iter().filter(move |(at, _)| (from..to).contains(at));
    // One pass may be under way, or already chosen, when the others come.
    let late: Vec<_> = taken(SECOND, 2 * SECOND).skip(1).filter(|(_, budget)| *budget > NODE_SIZE).collect();
    assert!(late.is_empty(), "{late:?}");
    let count = taken(SECOND, 2 * SECOND).count() as u64;
    assert!(count <= SECOND / Pace::GIVE_WAY_NS + 1, "{count} passes in one second of other reads");
    // The time given away is not made up for, and the rate comes back at once.
    let after: usize = taken(2 * SECOND, 3 * SECOND).map(|(_, budget)| *budget).sum();
    assert!((48_500_000..=50_300_000).contains(&after), "{after} bytes in the second after");
}
