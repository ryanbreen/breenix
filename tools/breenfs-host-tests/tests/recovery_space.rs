use breenfs_host_tests::{
    block::{BlockDevice, BlockError},
    btree,
    commit::{Committer, DeviceStore},
    format::{self, Inode, Root, Superblock, BLOCK_SIZE},
    ops::{self, Files},
    recording::{Event, RecordingDevice, SECTOR_SIZE},
    recover,
    recovery_service::{self, Action, Policy, Receipt},
    reserve::{Estimate, Stock},
};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
    time::Instant,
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
    RecordingDevice::new(fixture_bytes(kind)).unwrap()
}

fn fixture_bytes(kind: &str) -> Vec<u8> {
    generated_bytes("recovery_space.py", kind)
}

fn generated_bytes(script: &str, kind: &str) -> Vec<u8> {
    let scratch = Scratch::new(kind);
    let path = scratch.file("fixture.img");
    let generator = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(script);
    let generated = Command::new("python3")
        .arg(generator)
        .arg(&path)
        .arg(kind)
        .output()
        .unwrap();
    assert!(generated.status.success(), "{generated:?}");
    let image = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    image
}

fn checker(device: &RecordingDevice, tag: &str) -> std::process::Output {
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

/// DEV-251(1): below R the evaluator certifies only a non-decreasing
/// schedule back to R. The "low-8" cut holds 8 COW units and an eligible
/// 256-block PENDING run, so one promotion reaches a price of 56 units.
fn promotion_price(_: recovery_service::Geometry) -> Result<Stock, recovery_service::Error> {
    Ok(Stock { blocks: 4 * 56, units: 56 })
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

fn item_count(device: &RecordingDevice, sb: &Superblock, root_id: u64, ino: u64, kind: u8) -> usize {
    let root = root(device, sb, root_id);
    btree::range(&DeviceStore(device), root.root, ops::key(ino, kind, 0), ops::key(ino, kind, u64::MAX))
        .unwrap()
        .len()
}

// DEV-251(1): a one-ROOT cut holding R mounts writable with no schedule
// evaluated or published, and the writer's cleanup service then reclaims the
// crash-left orphan. #3542 review: each durable cut the bounded orphan
// service publishes is one a crash can leave, so each passes the full checker
// (F7: a TRIM item records its inode's size). A step removes at most 16
// extent or xattr items of the orphan (DEV-226), including the step that
// finishes it, and the other file's bytes are untouched.
#[test]
fn bounded_orphan_service_cuts_check_and_bound_xattr_removal() {
    let xattrs = 40;
    let disk = fixture(&format!("orphan-2048-x{xattrs}"));
    let before = recover::recover(&disk, false).unwrap();
    let original = file(&disk, &before, 1);
    assert!(original.free_capacity().1 >= original.single_root_floor().unwrap().units);
    assert!(original.has_orphans());
    let preserved = original.inode(18).unwrap();
    drop(original);
    let mounted = recover::recover(&disk, true).expect("writable at R");
    assert_eq!(mounted, before, "the mount published cleanup");
    let count = |sb: &Superblock| {
        (item_count(&disk, sb, 1, 16, format::EXTENT), item_count(&disk, sb, 1, 16, format::XATTR))
    };
    let mut previous: (usize, usize) = count(&mounted);
    assert_eq!(previous, (1800, xattrs));
    full_check(&disk, "orphan-xattr-start");
    let mut files = Files::new(DeviceStore(&disk), &mounted, 1, true).unwrap();
    let mut committer = Committer::new(mounted);
    let mut publications = 0;
    while files.has_orphans() {
        let sb = files.fsync(&disk, &mut committer).unwrap();
        files.next_generation(DeviceStore(&disk), &sb).unwrap();
        publications += 1;
        let now = count(&sb);
        let removed = (previous.0 + previous.1).saturating_sub(now.0 + now.1);
        assert!(removed <= 16, "publication {publications} removed {removed} items: {previous:?} -> {now:?}");
        // The first cut holds the orphan mid-cleanup; the ones that drop
        // the last extent and the xattrs are the other partial shapes.
        if publications == 1 || (previous.0 != 0 && now.0 == 0) || (now.0 == 0 && now.1 != 0) {
            full_check(&disk, &format!("orphan-step-{publications}"));
        }
        previous = now;
        assert!(publications <= (1800 + 40) / 16 + 4, "{previous:?} left");
    }
    assert_eq!(previous, (0, 0));
    drop(files);
    let after = recover::recover(&disk, false).unwrap();
    let completed = file(&disk, &after, 1);
    assert!(!completed.has_orphans());
    assert!(completed.inode(16).is_err());
    assert_eq!(completed.pending_trim(16), None);
    assert_eq!(after.ro_compat & format::RO_COMPAT_TRIM, 0);
    assert_eq!(completed.inode(18).unwrap(), preserved);
    check_contents(&disk, &completed, 18);
    full_check(&disk, "orphan-xattr-done");
}

// DEV-251(1): below R, replay of the certified promotion stops at a pinned
// reader before any write and resumes from the installed cut.
#[test]
fn below_r_promotion_defers_to_a_pinned_reader() {
    let disk = fixture("low-8");
    let mut installed = recover::recover(&disk, false).unwrap();
    assert_eq!(file(&disk, &installed, 2).free_capacity(), (4096, 8));
    let certificate = recovery_service::evaluate(&disk, &installed, &promotion_price).unwrap();
    assert!(disk.events().is_empty());
    let receipts = certificate.receipts();
    assert!(matches!(receipts, [step] if matches!(step.action, Action::Promote { .. })), "{receipts:?}");
    let promotion = receipts[0];
    assert!(promotion.budget.after.free.units >= 56);

    let before = installed.clone();
    let result = recovery_service::replay(&disk, &mut installed, &certificate, || 0, &promotion_price,
        |_, _| panic!("a pinned reader defers the promotion"));
    assert_eq!(result, Err(recovery_service::Error::Pinned(promotion.promotion_bound)));
    assert_eq!(installed, before);
    assert_eq!(recover::recover(&disk, false).unwrap(), before);

    let resumed = recovery_service::evaluate(&disk, &installed, &promotion_price).unwrap();
    assert_eq!(resumed.receipts(), receipts);
    let mut previous = installed.clone();
    recovery_service::replay(&disk, &mut installed, &resumed, || u64::MAX, &promotion_price, |sb, step| {
        check_cut(&disk, sb, step);
        check_receipt_shape(&disk, &previous, sb, step);
        previous = sb.clone();
    })
    .unwrap();
    assert_eq!(&installed, certificate.handoff());
    assert!(file(&disk, &installed, 2).free_capacity().1 >= 56);
    full_check(&disk, "below-r-promotion");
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
fn below_r_crash_cuts_reopen_and_recertify() {
    for cut in [Cut::BeforeMetadataFlush, Cut::TornSlot, Cut::BeforeInstall] {
        let disk = fixture("low-8");
        let before = recover::recover(&disk, false).unwrap();
        let certificate = recovery_service::evaluate(&disk, &before, &promotion_price).unwrap();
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
            &promotion_price,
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
        let remaining = recovery_service::evaluate(&reopened, &selected, &promotion_price).unwrap();
        assert!(reopened.events().is_empty());
        recovery_service::replay(
            &reopened,
            &mut selected,
            &remaining,
            || u64::MAX,
            &promotion_price,
            |sb, step| check_cut(&reopened, sb, step),
        )
        .unwrap();
        assert_eq!(&selected, certificate.handoff());
        // The handoff is at R: the TRIM stays for the mounted writer.
        let files = file(&reopened, &selected, 2);
        assert!(files.free_capacity().1 >= 56);
        assert_eq!(files.pending_trim(16), Some(BLOCK_SIZE as u64));
        check_contents(&reopened, &files, 16);
        full_check(&reopened, &format!("{cut:?}"));
    }
}

/// DEV-272: a below-R0 cut that design 2.5's best fit certifies in three
/// promotions. A crash right after the first leaves a cut still below R0;
/// reopened cold, it must certify the same remaining steps and mount
/// writable. Best fit puts the second promotion's SPACE copy in the exact
/// 4-block range the first left at block 25, so block 47 joins the 7-block
/// run. origin/main passes this check too.
#[test]
fn below_r0_best_fit_reopen_after_first_publication_keeps_the_certified_schedule() {
    let disk = RecordingDevice::new(generated_bytes("node_goal_restart.py", "best-fit-restart")).unwrap();
    let start = recover::recover(&disk, false).unwrap();
    full_check(&disk, "best-fit-restart-start");
    assert_eq!(file(&disk, &start, 1).free_capacity(), (24, 6));
    let price = recovery_service::single_root_price;
    let certificate = recovery_service::evaluate(&disk, &start, &price).unwrap();
    assert!(disk.events().is_empty());
    let receipts = certificate.receipts().to_vec();
    let actions: Vec<_> = receipts.iter().map(|step| step.action).collect();
    assert_eq!(&actions[..2], [Action::Promote { count: 1 }, Action::Promote { count: 16 }], "{actions:?}");
    assert!(receipts.len() >= 3, "{actions:?}");

    let mut cuts = Vec::new();
    let mut installed = start.clone();
    recovery_service::replay(&disk, &mut installed, &certificate, || u64::MAX, &price, |sb, step| {
        check_cut(&disk, sb, step);
        cuts.push(disk.durable_image());
    })
    .unwrap();
    assert_eq!(&installed, certificate.handoff());

    let reopened = RecordingDevice::new(cuts.swap_remove(0)).unwrap();
    let first = recover::recover(&reopened, false).unwrap();
    check_cut(&reopened, &first, &receipts[0]);
    assert_eq!(file(&reopened, &first, 1).free_capacity(), (27, 6));
    let resumed = recovery_service::evaluate(&reopened, &first, &price);
    assert_eq!(resumed.as_ref().map(|c| c.receipts()), Ok(&receipts[1..]));
    assert!(reopened.events().is_empty());
    let mounted = recover::recover(&reopened, true).unwrap();
    assert_eq!(&mounted, certificate.handoff());
    full_check(&reopened, "best-fit-restart");
}

/// DEV-271: the #3575 review's fragmented one-ROOT cut (60 FREE node units
/// against an R0 of 61) with its two FREE runs' sizes swapped, (24, 64) and
/// (229, 179). Design 2.5's best fit spends the 64-block run and origin/main
/// recovers the cut; a node goal at the SPACE root's end, block 208, spends
/// block 229, the start of the run the 9-block release must join. Best fit
/// fails on the unswapped cut, which `Policy::KeepJoins` recovers (#3576).
#[test]
fn below_r0_recovery_places_nodes_by_best_fit() {
    let kind = "fragmented-seed-mirror";
    let disk = RecordingDevice::new(generated_bytes("fragmented_seed.py", kind)).unwrap();
    let start = recover::recover(&disk, false).unwrap();
    full_check(&disk, &format!("{kind}-start"));
    assert_eq!(start.space_root.level, 1);
    assert_eq!(file(&disk, &start, 1).free_capacity(), (243, 60));
    let mounted = recover::recover(&disk, true).unwrap();
    assert!(mounted.generation > start.generation);
    // The full checker's RS1 test holds the mounted cut to R0 at its own tree
    // heights: recovery can leave a shorter SPACE tree with a lower R0.
    full_check(&disk, kind);
}

/// The writable mount of `image` cut after each superblock it writes, before
/// each flush, and in the middle of the nodes: once with every write before
/// the cut on the disk, and once with only the last one since the flush
/// before it, as a reordering cache can leave them. Each cut must mount
/// writable again. `RecordingDevice` refuses a write over a block
/// that one of the two newest durable generations reaches.
fn recovers_from_each_cut(image: &[u8], tag: &str) {
    let disk = RecordingDevice::new(image.to_vec()).unwrap();
    let start = recover::recover(&disk, false).unwrap();
    recover::recover(&disk, true).unwrap();
    full_check(&disk, tag);
    let events = disk.events();
    let (mut arrived, mut durable) = (image.to_vec(), image.to_vec());
    let put = |image: &mut Vec<u8>, event: &Event| {
        if let Event::Write { sector, bytes } = event {
            let at = *sector as usize * SECTOR_SIZE;
            image[at..at + SECTOR_SIZE].copy_from_slice(bytes);
        }
    };
    let (mut blocks, mut cuts) = (0, 0);
    for (n, event) in events.iter().enumerate() {
        put(&mut arrived, event);
        if matches!(event, Event::Flush) {
            durable.copy_from_slice(&arrived);
        }
        let block = |event: Option<&Event>| match event {
            Some(Event::Write { sector, .. }) => Some(sector / (BLOCK_SIZE / SECTOR_SIZE) as u64),
            _ => None,
        };
        let next = events.get(n + 1);
        let superblock = block(Some(event)).is_some_and(|block| block < 20 || block >= start.total_blocks - 4);
        if block(Some(event)) == block(next) {
            continue;
        }
        blocks += 1;
        if !superblock && next != Some(&Event::Flush) && blocks % 32 != 0 {
            continue;
        }
        let mut alone = durable.clone();
        for event in events[..=n].iter().rev().take_while(|other| block(Some(other)) == block(Some(event))) {
            put(&mut alone, event);
        }
        for (order, cut) in [("in order", arrived.clone()), ("alone", alone)] {
            let reopened = RecordingDevice::new(cut).unwrap();
            let again = recover::recover(&reopened, true)
                .unwrap_or_else(|error| panic!("{tag}: write {n} {order}: {error:?}"));
            assert!(again.generation >= start.generation);
            // The full checker's RS1 test holds the mounted cut to R0. One
            // process for each 8th cut keeps this test to seconds.
            if cuts % 8 == 0 {
                full_check(&reopened, &format!("{tag}-{n}"));
            }
            cuts += 1;
        }
    }
    assert!(cuts >= 8, "{tag}: only {cuts} cuts");
}

/// #3576: two volumes just below R0 whose releases fund a writable mount,
/// though design 2.5's best fit spends the one FREE run that a release must
/// join. BestFit certifies neither; KeepJoins does, from every power cut.
#[test]
fn a_volume_below_r0_keeps_the_run_a_release_joins() {
    for (script, kind) in [("fragmented_seed.py", "fragmented-seed"), ("node_goal_restart.py", "node-goal-restart")] {
        let image = generated_bytes(script, kind);
        let disk = RecordingDevice::new(image.clone()).unwrap();
        let start = recover::recover(&disk, false).unwrap();
        let price = recovery_service::single_root_price;
        let refused = recovery_service::certify(&disk, &start, &price, Policy::BestFit, &|| false);
        assert_eq!(refused.err(), Some(recovery_service::Error::RecoverySpace), "{kind}");
        let certificate = recovery_service::evaluate(&disk, &start, &price).unwrap();
        assert_eq!(certificate.policy(), Policy::KeepJoins);
        assert!(disk.events().is_empty());
        recovers_from_each_cut(&image, kind);
    }
}

/// #3576: a deleted file whose blocks no commit has released yet is what a
/// volume below R0 has to give back, but its first release costs FREE. The
/// schedule spends it, waits for the release, and ends above R0; each power
/// cut on the way, below the units it started with too, mounts writable.
#[test]
fn a_volume_below_r0_spends_free_that_a_deleted_file_repays() {
    let image = fixture_bytes("orphan-100");
    let disk = RecordingDevice::new(image.clone()).unwrap();
    let start = recover::recover(&disk, false).unwrap();
    let certificate = recovery_service::evaluate(&disk, &start, &recovery_service::single_root_price).unwrap();
    let first = &certificate.receipts()[0];
    assert!(matches!(first.action, Action::Orphan { .. }), "{first:?}");
    assert!(first.budget.after.free.units < first.budget.before.free.units);
    let last = certificate.receipts().last().unwrap();
    assert!(last.budget.after.free.units >= last.budget.after.deletion_floor.units);
    recovers_from_each_cut(&image, "orphan-100");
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

// DEV-251(1, 2): R depends on the tree heights, not on the 2,563 SPACE
// nodes, so this wide cut holds R. It mounts writable without evaluation,
// and the writer's first service step reclaims the one-extent orphan.
#[test]
fn wide_space_orphan_mounts_at_r_and_one_service_step_reclaims_it() {
    let disk = fixture("wide-orphan");
    let installed = recover::recover(&disk, false).unwrap();
    let initial = file(&disk, &installed, 1);
    assert!(initial.has_orphans());
    assert_eq!(extent_count(&disk, &installed, 1, 16), 1);
    assert!(initial.reservation_paths(18).unwrap().space_nodes > 2_563);
    assert!(initial.free_capacity().1 >= initial.single_root_floor().unwrap().units);
    drop(initial);

    let started = Instant::now();
    let mounted = recover::recover(&disk, true).expect("writable at R");
    eprintln!("wide SPACE writable recovery {:?}", started.elapsed());
    assert_eq!(mounted, installed);
    let mut files = Files::new(DeviceStore(&disk), &mounted, 1, true).unwrap();
    let mut committer = Committer::new(mounted);
    files.fsync(&disk, &mut committer).unwrap();
    assert!(!files.has_orphans());
    drop(files);
    let after = recover::recover(&disk, false).unwrap();
    assert_eq!(extent_count(&disk, &after, 1, 16), 0);
    full_check(&disk, "wide-orphan");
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
