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
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
};

/// The scratch directories alive in this process and the run directory that
/// holds them. The lock serializes claiming and removing the run directory.
static RUN: Mutex<(usize, Option<PathBuf>)> = Mutex::new((0, None));
static NEXT_SCRATCH: AtomicUsize = AtomicUsize::new(0);

/// Claims a new run directory `<base>/breenfs-recovery-space-<pid>-<k>`.
/// `create_dir` is exclusive, so a directory left by an interrupted earlier
/// process that had this process id is skipped rather than reused.
fn claim_run_dir(base: &Path) -> PathBuf {
    let mut k = 0u64;
    loop {
        let run = base.join(format!("breenfs-recovery-space-{}-{k}", std::process::id()));
        match fs::create_dir(&run) {
            Ok(()) => return run,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => k += 1,
            Err(error) => panic!("claiming {}: {error}", run.display()),
        }
    }
}

/// One fixture's private directory, `<run>/<n>-<name>`.
/// The tests of this binary run on parallel threads of one process, so the
/// process id alone does not separate them: two tests that both built the
/// "trim" image once shared one path, and one test's cleanup removed the
/// other's image (NotFound). The counter gives each use its own directory.
/// `create_dir` refuses a directory that already exists, so a shared path
/// fails here instead of racing. Drop removes the directory, and the run
/// directory with the last one, also when the test panics.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let mut run = RUN.lock().unwrap_or_else(|e| e.into_inner());
        let (live, dir) = &mut *run;
        let parent = dir.get_or_insert_with(|| claim_run_dir(&std::env::temp_dir()));
        let n = NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("{n}-{name}"));
        if let Err(error) = fs::create_dir(&path) {
            panic!("fixture path {} is already in use: {error}", path.display());
        }
        *live += 1;
        Self(path)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let mut run = RUN.lock().unwrap_or_else(|e| e.into_inner());
        let removed = fs::remove_dir_all(&self.0);
        run.0 -= 1;
        if run.0 == 0 {
            if let Some(dir) = run.1.take() {
                let _ = fs::remove_dir(dir);
            }
        }
        if let Err(error) = removed {
            if !std::thread::panicking() {
                panic!("removing {}: {error}", self.0.display());
            }
        }
    }
}

fn fixture(kind: &str) -> RecordingDevice {
    let scratch = Scratch::new(kind);
    let path = scratch.file("fixture.img");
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
    fs::remove_file(&path).unwrap();
    RecordingDevice::new(image).unwrap()
}

fn full_check(device: &RecordingDevice, tag: &str) {
    let scratch = Scratch::new(&format!("full-{tag}"));
    let path = scratch.file("check.img");
    fs::write(&path, device.durable_image()).unwrap();
    let output = Command::new(env!("CARGO_BIN_FILE_BREENFS_breenfs-check"))
        .arg("--full")
        .arg(&path)
        .output()
        .unwrap();
    fs::remove_file(&path).unwrap();
    drop(scratch);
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
        assert!(receipts.iter().any(|step| step.space_splits != 0));
        assert!(receipts.iter().any(|step| step.space_retirements != 0));
        assert!(receipts
            .iter()
            .any(|step| matches!(step.action, Action::Promote { .. })));
    }
    let mut verify = |sb: &Superblock, step: &Receipt| check_cut(device, sb, step);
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
        assert!(step.item_edits <= limit && limit <= 16);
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

#[test]
fn concurrent_fixtures_of_one_kind_get_private_paths() {
    // Two live fixtures of one kind, as when two tests build "trim" at once.
    let first = Scratch::new("trim");
    let second = Scratch::new("trim");
    assert_ne!(first.0, second.0);
    let (a, b) = (first.file("fixture.img"), second.file("fixture.img"));
    fs::write(&a, b"first").unwrap();
    fs::write(&b, b"second").unwrap();
    assert_eq!(fs::read(&a).unwrap(), b"first");
    // One fixture's cleanup leaves the other's image in place.
    drop(second);
    assert!(!b.exists());
    assert_eq!(fs::read(&a).unwrap(), b"first");
    drop(first);
    assert!(!a.exists());
}

#[test]
fn a_stale_run_directory_with_this_pid_does_not_block_fixtures() {
    // An earlier process with this process id was interrupted with fixture
    // 1-trim live, leaving its run directory behind. The counter here
    // restarts at 0, so this run can ask for 1-trim again.
    let base = Scratch::new("stale-base");
    let earlier = claim_run_dir(&base.0);
    fs::create_dir(earlier.join("1-trim")).unwrap();
    let run = claim_run_dir(&base.0);
    assert_ne!(run, earlier);
    fs::create_dir(run.join("1-trim")).unwrap();
    assert!(earlier.join("1-trim").exists());
}
