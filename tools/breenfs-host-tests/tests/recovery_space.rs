use breenfs_host_tests::{
    block::{BlockDevice, BlockError},
    btree,
    commit::DeviceStore,
    format::{self, Inode, Root, Superblock, BLOCK_SIZE},
    ops::{self, Files},
    recording::{Event, RecordingDevice, SECTOR_SIZE},
    recover,
    recovery_service::{self, Action, Receipt},
    reserve::{Estimate, Stock},
};
use std::{
    collections::BTreeMap,
    fs,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

fn fixture(kind: &str) -> RecordingDevice {
    RecordingDevice::new(fixture_bytes(kind)).unwrap()
}

fn fixture_bytes(kind: &str) -> Vec<u8> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "breenfs-recovery-space-{}-{}-{kind}.img",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
    ));
    let generator = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/recovery_space.py"
    );
    let generated = Command::new("python3")
        .arg(generator)
        .arg(&path)
        .arg(kind)
        .output()
        .unwrap();
    assert!(generated.status.success(), "{generated:?}");
    let image = fs::read(&path).unwrap();
    fs::remove_file(path).unwrap();
    image
}

fn checker(device: &RecordingDevice, tag: &str) -> std::process::Output {
    let path = std::env::temp_dir().join(format!(
        "breenfs-recovery-full-{}-{tag}.img",
        std::process::id(),
    ));
    fs::write(&path, device.durable_image()).unwrap();
    let output = Command::new(env!("CARGO_BIN_FILE_BREENFS_breenfs-check"))
        .arg("--full")
        .arg(&path)
        .output()
        .unwrap();
    fs::remove_file(path).unwrap();
    output
}

fn full_check(device: &RecordingDevice, tag: &str) {
    let output = checker(device, tag);
    // The approved shrinking editor leaves underfull nodes. Exit 1 is
    // warnings-only; verify the actual warning, and reject any invariant error.
    assert!(matches!(output.status.code(), Some(0 | 1)), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let diagnostics = String::from_utf8(output.stdout).unwrap();
    assert!(
        diagnostics.lines().all(|line| line.starts_with("warning ")),
        "{diagnostics}"
    );
}

/// No route price: the evaluator's own work and restart bounds.
fn unpriced(_: recovery_service::Geometry) -> Result<Stock, recovery_service::Error> {
    Ok(Stock { blocks: 0, units: 0 })
}

fn floor(geometry: recovery_service::Geometry) -> Result<Stock, recovery_service::Error> {
    // This fixture has either no named root or a single detached root. The
    // slice-1 bound is repriced at the real settled SPACE level/node census.
    assert!(geometry.named_roots <= 1);
    let blocks = if geometry.named_roots == 0 {
        0
    } else {
        3 * Estimate {
            space_height: u64::from(geometry.space_root.level),
            space_nodes: geometry.space_nodes,
            space_changes: 884,
            ..Estimate::default()
        }
        .blocks()
        .unwrap()
    };
    Ok(Stock {
        blocks,
        units: blocks / 4,
    })
}

fn finish(device: &RecordingDevice, pinned: bool) -> Superblock {
    let mut installed = recover::recover(device, false).unwrap();
    let certificate = recovery_service::evaluate(device, &installed, &floor)
        .expect("the funded recovery must certify completion");
    assert!(device.events().is_empty());
    eprintln!(
        "completion {} -> {}: {:?}",
        installed.generation,
        certificate.handoff().generation,
        certificate.work()
    );
    let receipts = certificate.receipts();
    if pinned {
        // DEV-250(3): steps of up to 4,096 extents free adjacent blocks
        // that coalesce, so this fixture no longer splits SPACE; replay
        // stops at the first promotion a pinned reader defers.
        assert!(receipts
            .iter()
            .any(|step| matches!(step.action, Action::Promote { .. })));
    }
    let mut previous = installed.clone();
    let mut verify = |sb: &Superblock, step: &Receipt| {
        check_cut(device, sb, step);
        check_receipt_shape(device, &previous, sb, step);
        previous = sb.clone();
    };
    let result = recovery_service::replay(
        device,
        &mut installed,
        &certificate,
        || if pinned { 0 } else { u64::MAX },
        &floor,
        &mut verify,
    );
    if pinned {
        let promotion = receipts
            .iter()
            .find(|step| step.promotion_bound != 0)
            .unwrap();
        eprintln!(
            "first promotion after pin advances: generation={} start={:?} peak={:?} credit={:?}",
            promotion.generation,
            promotion.budget.before.free,
            promotion.budget.peak,
            promotion.free_credit
        );
        assert_eq!(
            result,
            Err(recovery_service::Error::Pinned(promotion.promotion_bound))
        );
        assert_eq!(recover::recover(device, false).unwrap(), installed);
        assert_eq!(installed.generation, promotion.generation);
        assert_eq!(installed.space_root, promotion.space_root);
        assert_eq!(
            device.durable_generations().last(),
            Some(&installed.generation)
        );
        let resumed = recovery_service::evaluate(device, &installed, &floor).unwrap();
        assert_eq!(resumed.receipts().first(), Some(promotion));
        recovery_service::replay(
            device,
            &mut installed,
            &resumed,
            || u64::MAX,
            &floor,
            &mut verify,
        )
        .unwrap();
    } else {
        result.expect("the funded recovery must complete");
    }
    assert_eq!(&installed, certificate.handoff());
    installed
}

fn check_cut(device: &RecordingDevice, sb: &Superblock, step: &Receipt) {
    assert_eq!(sb.generation, step.generation + 1);
    assert_eq!(sb.space_root, step.successor);
    assert_eq!(sb.free_blocks, step.budget.after.free.blocks);
    let store = DeviceStore(device);
    let runs = btree::range(
        &store,
        sb.space_root,
        ops::key(0xffff_ffff_ffff_ff20, format::FREE, 0),
        ops::key(0xffff_ffff_ffff_ff20, format::FREE, u64::MAX),
    )
    .unwrap();
    let actual = runs
        .iter()
        .map(|(_, bytes)| format::Free::decode(bytes).unwrap().length)
        .fold(
            Stock {
                blocks: 0,
                units: 0,
            },
            |mut sum, length| {
                sum.blocks += length;
                sum.units += length / 4;
                sum
            },
        );
    assert_eq!(step.budget.after.free, actual);
    let peak = step.budget.peak;
    assert_eq!(peak.blocks, 4 * peak.units);
    assert_eq!(peak.units, step.fs_allocations + step.space_allocations);
    assert!(peak.units <= sb.global_reserve / 4);
    assert!(peak.blocks <= step.budget.before.free.blocks);
    assert!(peak.units <= step.budget.before.free.units);
    assert_eq!(
        actual.blocks + peak.blocks,
        step.budget.before.free.blocks + step.free_credit.blocks
    );
    assert_eq!(
        actual.units + peak.units,
        step.budget.before.free.units + step.free_credit.units
    );
    assert!(step.space_edits <= 4 * (63_954 + 1 + 64) + 8 * (sb.global_reserve / 4));
    if let Action::Promote { count } = step.action {
        assert!((1..=16).contains(&count));
        assert_eq!(step.fs_allocations, 0);
        assert!(step.space_allocations > 0 && step.space_edits >= count as u64);
        assert!(step.promotion_bound <= sb.generation - 2);
        assert!(step.budget.after.free.units >= step.budget.before.free.units);
        assert!(step.budget.after.free.blocks >= step.budget.before.free.blocks);
        assert_ne!(step.budget.after.free, step.budget.before.free);
    }
    if let Action::Orphan { root, inode, limit }
    | Action::Trim {
        root, inode, limit, ..
    } = step.action
    {
        assert!(step.item_edits <= limit + 4 && limit <= 4096);
        assert!(step.fs_allocations > 0);
        assert!(step.space_allocations > 0);
        assert!(step.space_edits > step.ref_edits);
        assert!(step.pending_changes > 0);
        let r = self::root(device, sb, root);
        let actual = btree::range(
            &store,
            r.root,
            ops::key(inode, format::EXTENT, 0),
            ops::key(inode, format::EXTENT, u64::MAX),
        )
        .unwrap();
        let nblocks: u64 = actual
            .iter()
            .map(|(_, bytes)| u64::from(format::Extent::decode(bytes).unwrap().num_blocks))
            .sum();
        let recorded = btree::search(&store, r.root, ops::key(inode, format::INODE, 0)).unwrap();
        assert_eq!(
            recorded.map_or(0, |bytes| Inode::decode(&bytes).unwrap().nblocks),
            nblocks
        );
    }
}

fn check_receipt_shape(device: &RecordingDevice, before: &Superblock, after: &Superblock, step: &Receipt) {
    let store = DeviceStore(device);
    let items = |ptr| ops::items(&store, ptr).unwrap().into_iter().collect::<BTreeMap<_, _>>();
    let old = items(before.space_root);
    let new = items(after.space_root);
    let count = |tree: &BTreeMap<format::Key, Vec<u8>>, kind| {
        tree.keys().filter(|key| key.item_type == kind).count() as i64
    };
    let delta = |kind| count(&new, kind) - count(&old, kind);
    let changes = |kind| {
        old.iter().filter(|(key, value)| key.item_type == kind && new.get(key) != Some(value)).count()
            + new.keys().filter(|key| key.item_type == kind && !old.contains_key(key)).count()
    };
    assert_eq!(step.ref_delta, delta(format::REF));
    assert_eq!(step.dead_delta, delta(format::DEAD));
    assert_eq!(step.pending_delta, delta(format::PENDING));
    assert_eq!(step.pending_changes, changes(format::PENDING));
    assert_eq!(step.dead_edits as usize, changes(format::DEAD));
    assert!(step.ref_edits as usize >= changes(format::REF));
    let nodes = |sb: &Superblock| {
        breenfs_host_tests::txn::Transaction::new_owned(
            DeviceStore(device), sb.space_root, sb.generation + 1,
        ).unwrap().space_node_count() as i64
    };
    assert_eq!(step.space_splits as i64 - step.space_retirements as i64, nodes(after) - nodes(before));

    if let Action::Orphan { root: id, .. } | Action::Trim { root: id, .. } = step.action {
        let old_files = items(root(device, before, id).root);
        let new_files = items(root(device, after, id).root);
        let changed = old_files.iter().filter(|(key, value)| new_files.get(key) != Some(value)).count()
            + new_files.keys().filter(|key| !old_files.contains_key(key)).count();
        assert_eq!(step.item_edits, changed);
    }
}

fn file<'a>(device: &'a RecordingDevice, sb: &Superblock, id: u64) -> Files<'a, DeviceStore<'a>> {
    Files::new(DeviceStore(device), sb, id, false).unwrap()
}

fn root(device: &RecordingDevice, sb: &Superblock, id: u64) -> Root {
    let bytes = btree::search(
        &DeviceStore(device),
        sb.space_root,
        ops::key(0xffff_ffff_ffff_ff10, format::ROOT, id),
    )
    .unwrap()
    .unwrap();
    Root::decode(&bytes).unwrap()
}

fn extent_count(device: &RecordingDevice, sb: &Superblock, root_id: u64, ino: u64) -> usize {
    let store = DeviceStore(device);
    let root = root(device, sb, root_id);
    btree::range(
        &store,
        root.root,
        ops::key(ino, format::EXTENT, 0),
        ops::key(ino, format::EXTENT, u64::MAX),
    )
    .unwrap()
    .len()
}

fn check_contents(device: &RecordingDevice, files: &Files<'_, DeviceStore<'_>>, ino: u64) {
    let mut read = [0; BLOCK_SIZE];
    assert_eq!(files.read(device, ino, 0, &mut read).unwrap(), BLOCK_SIZE);
    assert_eq!(read, [b'A'; BLOCK_SIZE]);
}

#[test]
fn single_root_writable_recovery_reclaims_1800_extents() {
    let disk = fixture("orphan");
    let before = recover::recover(&disk, false).unwrap();
    assert_eq!(file(&disk, &before, 1).free_capacity(), (4096, 1024));
    assert_eq!(extent_count(&disk, &before, 1, 16), 1800);
    // Recovery may reuse the old generation's blocks, so read them first.
    let preserved = file(&disk, &before, 1).inode(18).unwrap();
    let after = recover::recover(&disk, true).expect("bounded writable recovery");
    let completed = file(&disk, &after, 1);
    assert!(!completed.has_orphans());
    assert_eq!(extent_count(&disk, &after, 1, 16), 0);
    assert_eq!(completed.inode(18).unwrap(), preserved);
    check_contents(&disk, &completed, 18);
    full_check(&disk, "writable-orphan");
}

#[test]
fn large_orphan_completes_from_1024_units() {
    let disk = fixture("orphan");
    let before = recover::recover(&disk, false).unwrap();
    let original = file(&disk, &before, 1);
    assert_eq!(original.free_capacity(), (4096, 1024));
    assert!(original.has_orphans());
    let victim = btree::search(
        &DeviceStore(&disk),
        root(&disk, &before, 1).root,
        ops::key(16, format::INODE, 0),
    )
    .unwrap()
    .unwrap();
    assert_eq!(Inode::decode(&victim).unwrap().nblocks, 1800);
    assert_eq!(extent_count(&disk, &before, 1, 16), 1800);

    let preserved = original.inode(18).unwrap();
    let after = finish(&disk, true);
    let completed = file(&disk, &after, 1);
    assert!(!completed.has_orphans());
    assert!(completed.inode(16).is_err());
    assert_eq!(extent_count(&disk, &after, 1, 16), 0);
    assert_eq!(completed.inode(18).unwrap(), preserved);
    check_contents(&disk, &completed, 18);
    assert_eq!(recover::recover(&disk, false).unwrap(), after);
    full_check(&disk, "orphan");
}

#[test]
fn linked_trim_completes_on_detached_writable_root() {
    let disk = fixture("trim");
    let before = recover::recover(&disk, false).unwrap();
    let original = file(&disk, &before, 2);
    assert_eq!(original.pending_trim(16), Some(BLOCK_SIZE as u64));
    assert_eq!(original.inode(16).unwrap().nblocks, 40);
    assert_eq!(extent_count(&disk, &before, 2, 16), 40);

    let after = finish(&disk, false);
    let completed = file(&disk, &after, 2);
    assert_eq!(completed.pending_trim(16), None);
    assert_eq!(completed.inode(16).unwrap().size, BLOCK_SIZE as u64);
    assert_eq!(completed.inode(16).unwrap().nblocks, 1);
    assert_eq!(extent_count(&disk, &after, 2, 16), 1);
    assert_eq!(after.ro_compat & format::RO_COMPAT_TRIM, 0);
    check_contents(&disk, &completed, 16);
    assert_eq!(recover::recover(&disk, false).unwrap(), after);
    full_check(&disk, "trim");
}

#[derive(Clone, Copy, Debug)]
enum Cut {
    BeforeMetadataFlush,
    TornSlot,
    BeforeInstall,
}

struct Fault<'a> {
    disk: &'a RecordingDevice,
    cut: Cut,
    flushes: AtomicUsize,
}
impl BlockDevice for Fault<'_> {
    fn block_size(&self) -> usize {
        SECTOR_SIZE
    }
    fn num_blocks(&self) -> u64 {
        self.disk.num_blocks()
    }
    fn max_single_write_bytes(&self) -> usize {
        BLOCK_SIZE
    }

    fn read_block(&self, sector: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.disk.read_block(sector, bytes)
    }
    fn write_block(&self, sector: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.disk.write_block(sector, bytes)
    }
    fn write_blocks(&self, start: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        if matches!(self.cut, Cut::TornSlot) && self.flushes.load(Ordering::Relaxed) == 1 {
            self.disk.write_block(start, &bytes[..SECTOR_SIZE])?;
            return Err(BlockError::IoError);
        }
        self.disk.write_blocks(start, count, bytes)
    }
    fn flush(&self) -> Result<(), BlockError> {
        let flush = self.flushes.fetch_add(1, Ordering::Relaxed);
        if matches!(self.cut, Cut::BeforeMetadataFlush) && flush == 0 {
            return Err(BlockError::IoError);
        }
        self.disk.flush()?;
        if matches!(self.cut, Cut::BeforeInstall) && flush == 1 {
            return Err(BlockError::IoError);
        }
        Ok(())
    }
}

#[test]
fn cleanup_crash_cuts_reopen_and_recertify() {
    for cut in [Cut::BeforeMetadataFlush, Cut::TornSlot, Cut::BeforeInstall] {
        let disk = fixture("trim");
        let before = recover::recover(&disk, false).unwrap();
        let certificate = recovery_service::evaluate(&disk, &before, &floor).unwrap();
        let first = certificate.receipts()[0];
        let mut installed = before.clone();
        let fault = Fault {
            disk: &disk,
            cut,
            flushes: AtomicUsize::new(0),
        };
        let result = recovery_service::replay(
            &fault,
            &mut installed,
            &certificate,
            || u64::MAX,
            &floor,
            |_, _| panic!("the first publication was interrupted"),
        );
        assert!(
            matches!(result, Err(recovery_service::Error::Commit(_))),
            "{cut:?}: {result:?}"
        );
        assert_eq!(installed, before);
        let mut image = disk.durable_image();
        if matches!(cut, Cut::TornSlot) {
            // One sector escaped the volatile cache. Replay exactly the
            // partial slot command, leaving the rest of the slot as it was.
            let Some(Event::Write { sector, bytes }) = disk.events().pop() else {
                panic!("cut must interrupt a slot write")
            };
            let offset = sector as usize * SECTOR_SIZE;
            image[offset..offset + SECTOR_SIZE].copy_from_slice(&bytes);
            // The v1 header is smaller than a sector; completing its first
            // sector over a zeroed slot can publish a valid copy.
        }
        let reopened = RecordingDevice::new(image).unwrap();
        let mut selected = recover::recover(&reopened, false).unwrap();
        match cut {
            Cut::BeforeMetadataFlush => assert_eq!(selected, before),
            Cut::TornSlot | Cut::BeforeInstall => {
                assert_eq!(selected.generation, first.generation + 1);
                assert_eq!(selected.space_root, first.successor);
                check_cut(&reopened, &selected, &first);
            }
        }
        let remaining = recovery_service::evaluate(&reopened, &selected, &floor).unwrap();
        assert!(reopened.events().is_empty());
        recovery_service::replay(
            &reopened,
            &mut selected,
            &remaining,
            || u64::MAX,
            &floor,
            |sb, step| check_cut(&reopened, sb, step),
        )
        .unwrap();
        assert_eq!(&selected, certificate.handoff());
        let files = file(&reopened, &selected, 2);
        assert_eq!(files.pending_trim(16), None);
        assert_eq!(files.inode(16).unwrap().nblocks, 1);
        check_contents(&reopened, &files, 16);
        full_check(&reopened, &format!("{cut:?}"));
    }
}

#[test]
fn pending_release_cannot_fund_its_own_promotion() {
    let disk = fixture("low");
    let selected = recover::recover(&disk, false).unwrap();
    let files = file(&disk, &selected, 2);
    assert_eq!(files.pending_trim(16), Some(BLOCK_SIZE as u64));
    assert_eq!(files.free_capacity(), (4096, 0));
    let error = recovery_service::evaluate(&disk, &selected, &floor).err();
    assert_eq!(error, Some(recovery_service::Error::RecoverySpace));
    assert!(disk.events().is_empty());
    check_contents(&disk, &files, 16);
    full_check(&disk, "low");
}

#[test]
fn dead_backlog_handoff_prices_one_reap() {
    for (kind, count) in [("dead-64", 64), ("dead-4096", 4096)] {
        let disk = fixture(kind);
        let selected = recover::recover(&disk, false).unwrap();
        assert_eq!(
            breenfs_host_tests::space::dead_nodes(&DeviceStore(&disk), selected.space_root)
                .unwrap()
                .len(),
            count
        );
        let certificate = recovery_service::evaluate(&disk, &selected, &floor).unwrap();
        assert!(certificate.receipts().is_empty());
        assert_eq!(certificate.handoff(), &selected);
        let first = certificate.first_deferred_reap().unwrap();
        assert_eq!(first.action, Action::Reap);
        assert_eq!(first.dead_edits, 1);
        assert!(first.space_edits > first.dead_edits);
        assert_eq!(first.fs_allocations, 0);
        assert_eq!(first.budget.before.free.units, 1024);
        assert_eq!(certificate.work().attempts, 1);
        assert!(certificate.work().items <= 4_194_304);
        assert!(certificate.work().fetches <= 524_288);
        assert!(certificate.work().peak_bytes <= 32 * 1024 * 1024);
        assert!(disk.events().is_empty());
        check_contents(&disk, &file(&disk, &selected, 1), 18);
        eprintln!("{count} DEAD entries at handoff: {:?}", certificate.work());
    }
}

// DEV-240(2) applies legacy classification to cuts holding one ROOT. The
// "low" TRIM fixture holds a second, detached ROOT and keeps main's path.
#[test]
fn legacy_zero_units_full_check_reports_recovery_space() {
    let disk = fixture("orphan-low");
    let output = checker(&disk, "legacy-rs1");
    let findings = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(4), "{findings}");
    assert!(findings.lines().any(|line| line.starts_with("error RS1 recovery-space ")),
            "{findings}");
}

#[test]
fn legacy_zero_units_refuses_writable_before_repair() {
    let disk = fixture("orphan-low");
    let selected = recover::recover(&disk, false).unwrap();
    assert_eq!(file(&disk, &selected, 1).free_capacity(), (4096, 0));
    check_contents(&disk, &file(&disk, &selected, 1), 18);
    let result = recover::recover(&disk, true);
    let writes = disk.events().len();
    assert_eq!(writes, 0, "writable recovery wrote or flushed before refusing");
    assert_eq!(result, Err(breenfs_host_tests::commit::Error::EIO));
}

#[test]
fn streaming_space_census_counts_fetches_without_retaining_each_buffer() {
    let disk = fixture("wide-space");
    let selected = recover::recover(&disk, false).unwrap();
    let certificate = recovery_service::evaluate(&disk, &selected, &floor).unwrap();
    assert!(certificate.work().fetches > 512);
    assert!(certificate.work().peak_bytes < 2 * 1024 * 1024);
    assert_eq!(certificate.handoff(), &selected);
    assert!(disk.events().is_empty());
}

#[test]
fn recovery_reuses_fragmented_free_index_for_each_step() {
    let disk = fixture("wide-free-orphan");
    let mut installed = recover::recover(&disk, false).unwrap();
    let original = file(&disk, &installed, 1);
    let free = original.free_capacity();
    assert_eq!(free, (24_576, 1_024));
    assert_eq!(extent_count(&disk, &installed, 1, 16), 1);
    drop(original);
    let certificate = recovery_service::evaluate(&disk, &installed, &floor).unwrap();
    assert!(disk.events().is_empty());
    assert!(certificate.receipts().len() > 1);
    // The census already retains the FREE index. Trial scratch can hold the
    // edited paths and encoded nodes without a second copy of the 7,851 runs.
    assert!(certificate.work().peak_bytes < 4 * 1024 * 1024, "{:?}", certificate.work());
    recovery_service::replay(&disk, &mut installed, &certificate, || u64::MAX, &floor,
        |cut, receipt| check_cut(&disk, cut, receipt)).unwrap();
    assert_eq!(&installed, certificate.handoff());
    assert_eq!(extent_count(&disk, &installed, 1, 16), 0);
}

#[test]
fn wide_space_orphan_recovers_and_restarts_at_each_cut() {
    let disk = fixture("wide-orphan");
    let mut installed = recover::recover(&disk, false).unwrap();
    let initial = file(&disk, &installed, 1);
    assert!(initial.has_orphans());
    assert_eq!(extent_count(&disk, &installed, 1, 16), 1);
    let space_nodes = initial.reservation_paths(18).unwrap().space_nodes;
    assert!(space_nodes > 2_563);

    let started = Instant::now();
    // At 2,560 units this cut is below R (whole-tree SPACE pricing), so
    // writable recovery refuses it (DEV-250(2e)). The restart work bound is
    // the evaluator's, checked here with no route price.
    assert_eq!(recovery_service::evaluate(&disk, &installed, &recovery_service::single_root_price).err(),
        Some(recovery_service::Error::RecoverySpace));
    let certificate = recovery_service::evaluate(&disk, &installed, &unpriced)
        .expect("a sparse SPACE tree must not exhaust the restart work budget");
    let evaluation = started.elapsed();
    assert!(disk.events().is_empty());
    let mut cuts = 0;
    let mut restart_time = Duration::ZERO;
    let replay_started = Instant::now();
    recovery_service::replay(
        &disk,
        &mut installed,
        &certificate,
        || u64::MAX,
        &unpriced,
        |cut, _| {
            let started = Instant::now();
            cuts += 1;
            let selected = recover::recover(&disk, false).unwrap();
            assert_eq!(&selected, cut);
            let restart = recovery_service::evaluate(&disk, &selected, &unpriced).unwrap();
            assert_eq!(restart.handoff(), certificate.handoff());
            restart_time += started.elapsed();
        },
    ).unwrap();
    let replay = replay_started.elapsed().saturating_sub(restart_time);
    eprintln!("{space_nodes} SPACE nodes, {cuts} cuts: host evaluation {evaluation:?}, replay {replay:?}");
    assert!(cuts > 1);
    assert!(!file(&disk, &installed, 1).has_orphans());
    assert_eq!(extent_count(&disk, &installed, 1, 16), 0);
    // Format invariants hold; the only error is RS1, since the unpriced
    // schedule ends below R (DEV-250(2e)).
    let output = checker(&disk, "wide-orphan");
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let diagnostics = String::from_utf8(output.stdout).unwrap();
    let errors: Vec<_> = diagnostics.lines().filter(|line| !line.starts_with("warning ")).collect();
    assert!(errors.len() == 1 && errors[0].starts_with("error RS1 recovery-space "), "{errors:?}");
}

#[test]
fn unmetered_point_edit_keeps_its_production_change_count() {
    let disk = fixture("hold-slack");
    let selected = recover::recover(&disk, false).unwrap();
    let r = root(&disk, &selected, 1);
    let mut pointer = r.root;
    let mut txn = breenfs_host_tests::txn::Transaction::new_owned(
        DeviceStore(&disk), selected.space_root, selected.generation + 1,
    ).unwrap();
    let key = ops::key(17, format::INODE, 0);
    let bytes = btree::search(&DeviceStore(&disk), pointer, key).unwrap().unwrap();
    let mut inode = Inode::decode(&bytes).unwrap();
    inode.mode ^= 0o100;
    let changed = inode.encode();
    let before = txn.changes();
    assert_eq!(txn.insert(&mut pointer, key, &changed).unwrap().as_deref(), Some(bytes.as_slice()));
    // The two COW nodes contribute a preparation and release each, and
    // the point edit contributes its completion. Metering adds no change.
    assert_eq!(txn.changes() - before, 5);
    assert_eq!(btree::search(&txn.view(), pointer, key).unwrap().as_deref(), Some(changed.as_slice()));
    assert!(!txn.poisoned());
}

#[test]
fn single_root_recovery_budget_follows_wider_geometry() {
    let disk = fixture("wide-growth-orphan");
    let installed = recover::recover(&disk, false).unwrap();
    let files = file(&disk, &installed, 1);
    assert!(files.has_orphans());
    assert!(files.reservation_paths(18).unwrap().space_nodes > 4_889);
    assert_eq!(recovery_service::evaluate(&disk, &installed, &recovery_service::single_root_price).err(),
        Some(recovery_service::Error::RecoverySpace), "below R at whole-tree SPACE pricing");
    let certificate = recovery_service::evaluate(&disk, &installed, &unpriced)
        .expect("the larger geometry funds and admits the orphan cleanup");
    assert!(certificate.handoff().generation > installed.generation);
    assert!(disk.events().is_empty());
}

#[test]
fn full_check_distinguishes_invalid_stock_from_recovery_space() {
    let disk = fixture("invalid-stock");
    assert!(recover::recover(&disk, false).is_ok());
    assert_eq!(recover::recover(&disk, true), Err(breenfs_host_tests::commit::Error::EIO));
    assert!(disk.events().is_empty());
    let output = checker(&disk, "invalid-stock");
    let findings = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(4), "{findings}");
    assert!(findings.lines().any(|line| line.starts_with("error RS2 recovery-evaluate ")
        && line.contains("Invalid")), "{findings}");
    assert!(!findings.contains("RS1 recovery-space"), "{findings}");
}

#[test]
fn single_root_allowance_is_main_less_the_hold() {
    use breenfs_host_tests::reserve::{Ledger, SingleRoot};
    let ledger = Ledger::new(4096);
    let contract = SingleRoot {
        live: Stock { blocks: 5_600, units: 1_400 },
        floor: Stock { blocks: 92, units: 23 },
    };
    // DEV-250(2a): main's 5,600 - 4,096 = 1,504 blocks, and the unit guard
    // 4 * (1,400 - H) with H = max(4,096 / 4, 23) = 1,024 also allows 1,504.
    // No per-block unit charge: data placement is not priced ahead.
    assert_eq!(ledger.available_single_root(5_600, contract), 1_504);
    // At U = H the guard binds: the ordinary allowance is 0 blocks.
    let at_hold = SingleRoot { live: Stock { blocks: 5_600, units: 1_024 }, ..contract };
    assert_eq!(ledger.available_single_root(5_600, at_hold), 0);
}

// DEV-250(3): far above R, recovery reclaims a large orphan in a few
// publications, as main reclaims it in one transaction, instead of one
// receipt per 16 extents.
#[test]
fn single_root_large_orphan_uses_few_publications_above_the_floor() {
    let disk = fixture("orphan");
    let mut installed = recover::recover(&disk, false).unwrap();
    assert_eq!(file(&disk, &installed, 1).free_capacity(), (4096, 1024));
    assert_eq!(extent_count(&disk, &installed, 1, 16), 1800);
    let certificate = recovery_service::evaluate(&disk, &installed, &recovery_service::single_root_price)
        .unwrap();
    // Each of the 1,800 extents sits in its own FS leaf, so a step costs
    // about a unit per extent: 1,024 units fund 512-extent steps and
    // promotions. The 16-item slice took more than 100 receipts.
    assert!(certificate.receipts().len() <= 8, "{:?}", certificate.receipts().iter().map(|r| (r.action, r.budget.before.free.units, r.budget.after.free.units)).collect::<Vec<_>>());
    recovery_service::replay(&disk, &mut installed, &certificate, || u64::MAX,
        &recovery_service::single_root_price, |cut, receipt| check_cut(&disk, cut, receipt)).unwrap();
    assert_eq!(&installed, certificate.handoff());
    let completed = file(&disk, &installed, 1);
    assert!(!completed.has_orphans());
    assert!(completed.free_capacity().1 >= completed.single_root_floor().unwrap().units);
}

#[test]
fn writable_selection_reads_space_once_per_node() {
    use std::sync::atomic::AtomicU64;
    struct Counts<'a>(&'a RecordingDevice, AtomicU64);
    impl BlockDevice for Counts<'_> {
        fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            self.1.fetch_add(1, Ordering::Relaxed);
            self.0.read_block(block, buf)
        }
        fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
            self.0.write_block(block, buf)
        }
        fn block_size(&self) -> usize { self.0.block_size() }
        fn num_blocks(&self) -> u64 { self.0.num_blocks() }
        fn flush(&self) -> Result<(), BlockError> { self.0.flush() }
    }

    let disk = fixture("wide-space");
    let selected = recover::recover(&disk, false).unwrap();
    let nodes = file(&disk, &selected, 1).reservation_paths(18).unwrap().space_nodes;
    let counted = Counts(&disk, AtomicU64::new(0));
    assert_eq!(recover::recover(&counted, false).unwrap(), selected);
    let reads = counted.1.load(Ordering::Relaxed);
    let sectors_per_node = format::NODE_SIZE as u64 / SECTOR_SIZE as u64;
    let bound = (nodes + 1) * sectors_per_node + 8 * BLOCK_SIZE as u64 / SECTOR_SIZE as u64;
    assert!(reads <= bound, "{reads} sector reads, bounded by {bound} for {nodes} SPACE nodes");
}
