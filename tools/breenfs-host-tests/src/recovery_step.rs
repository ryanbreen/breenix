//! D10 slice 1 supplies fixed settled receipts to the production decision.
//! The recording disk supplies REAL DEAD records and publication, independent
//! of reachability of the arithmetic trace on a level-1, 79-node SPACE tree.
use super::super::{
    commit::DeviceStore,
    reserve::{PricedCut, SettledStep, StepKind, Stock},
    space::{self, Error},
    txn::Transaction,
};
use super::*;
use crate::{recording::RecordingDevice, test_image};

const REAP: Stock = Stock {
    blocks: 636,
    units: 159,
};
const FLOOR: Stock = Stock {
    blocks: 1908,
    units: 477,
};
const BLOCK_SLACK: u64 = 10_000;

fn stock(units: u64) -> Stock {
    Stock {
        blocks: BLOCK_SLACK + 4 * units,
        units,
    }
}

fn cut(units: u64, deletion_floor: Stock) -> PricedCut {
    PricedCut {
        generation: 1,
        free: stock(units),
        deletion_floor,
    }
}

fn reap(before: PricedCut, after: PricedCut) -> SettledStep {
    SettledStep {
        before,
        after,
        peak: REAP,
        kind: StepKind::Ordinary,
    }
}

fn disk_with_dead(count: u64) -> (Arc<RecordingDevice>, Superblock) {
    let disk = Arc::new(RecordingDevice::new(test_image::image()).unwrap());
    let initial = recover::recover(disk.as_ref(), false).unwrap();
    let store = DeviceStore(disk.as_ref());
    let mut committer = Committer::new(initial.clone());
    let mut files = Files::new(store, &initial, 1, true).unwrap();
    files.create_empty_root(b"staged", Time::default()).unwrap();
    for i in 0..count {
        files
            .create_empty_root(std::format!("dead-{i}").as_bytes(), Time::default())
            .unwrap();
    }
    let created = files.fsync(disk.as_ref(), &mut committer).unwrap();
    let mut files = Files::new(DeviceStore(disk.as_ref()), &created, 1, true).unwrap();
    for i in 0..count {
        files
            .delete_root(std::format!("dead-{i}").as_bytes())
            .unwrap();
    }
    let installed = files.fsync(disk.as_ref(), &mut committer).unwrap();
    assert_eq!(
        space::dead_nodes(&DeviceStore(disk.as_ref()), installed.space_root)
            .unwrap()
            .len(),
        count as usize,
    );
    (disk, installed)
}

fn publish_reap(
    disk: &RecordingDevice,
    installed: &Superblock,
    ledger: &mut Ledger,
    step: SettledStep,
) -> Result<Superblock, Error> {
    let mut txn = Transaction::new_owned(
        DeviceStore(disk),
        installed.space_root,
        installed.generation + 1,
    )
    .unwrap();
    let blocks = txn.reap_reservation_blocks().unwrap();
    let dead = txn.reap_step().unwrap().unwrap();
    txn.settle().unwrap();
    let step = SettledStep {
        before: PricedCut { generation: installed.generation, ..step.before },
        after: PricedCut { generation: installed.generation + 1, ..step.after },
        ..step
    };
    let grant = ledger.reserve_settled(
        installed.generation,
        step.before.free,
        blocks,
        Operation::DeleteSnapshot,
        step,
    )?;
    let mut committer = Committer::new(installed.clone());
    let selected = committer.commit(disk, &mut txn, &BTreeMap::new()).unwrap();
    ledger.release(grant);
    assert!(!space::dead_nodes(&DeviceStore(disk), selected.space_root)
        .unwrap()
        .contains(&dead));
    Ok(selected)
}

#[test]
fn fourteenth_reap_defers_before_write() {
    let (disk, mut installed) = disk_with_dead(14);
    let mut ledger = Ledger::new(10_485);
    let mut before = cut(2621, FLOOR);
    for _ in 0..13 {
        let after = cut(before.free.units - REAP.units, FLOOR);
        installed = publish_reap(&disk, &installed, &mut ledger, reap(before, after)).unwrap();
        before = after;
    }
    assert_eq!(before.free.units, 554);
    let d = disk.as_ref();
    let dead = space::dead_nodes(&DeviceStore(d), installed.space_root).unwrap();
    assert_eq!(dead.len(), 1);
    let events = disk.events().len();
    let result = publish_reap(d, &installed, &mut ledger, reap(before, cut(395, FLOOR)));
    assert_eq!(
        result.err(),
        Some(Error::ENOSPC),
        "395 units would strand the next route"
    );
    assert_eq!(ledger.outstanding(), 0);
    assert_eq!(disk.events().len(), events);
    assert_eq!(recover::recover(d, false).unwrap(), installed);
    let surviving = space::dead_nodes(&DeviceStore(d), installed.space_root).unwrap();
    assert_eq!(surviving.first(), dead.first());
}

fn reserve_result(
    ledger: &mut Ledger,
    operation: Operation,
    step: SettledStep,
) -> Result<(), Error> {
    let grant =
        ledger.reserve_settled(step.before.generation, step.before.free, step.peak.blocks, operation, step)?;
    ledger.release(grant);
    Ok(())
}

// The formula is the plan's envelope for this fixture, not a general route
// price. Each argument describes the corresponding cut's settled SPACE.
fn route_envelope(space_height: u64, space_nodes: u64) -> Stock {
    let blocks = 3 * Estimate {
        space_height,
        space_nodes,
        space_changes: 884,
        ..Estimate::default()
    }
    .blocks()
    .unwrap();
    Stock {
        blocks,
        units: blocks / 4,
    }
}

#[test]
fn admission_compares_with_the_successor_price() {
    let before = cut(640, route_envelope(1, 79));
    let join = cut(481, route_envelope(1, 79));
    let split = cut(481, route_envelope(2, 80));
    assert_eq!(
        (join.deletion_floor.units, split.deletion_floor.units),
        (477, 486)
    );
    let mut ledger = Ledger::new(10_485);
    assert_eq!(
        reserve_result(&mut ledger, Operation::Allocate, reap(before, join)),
        Ok(())
    );
    assert_eq!(
        reserve_result(&mut ledger, Operation::Allocate, reap(before, split)),
        Err(Error::ENOSPC),
        "the same candidate stock funds the old SPACE price but not the successor's",
    );
    assert_eq!(ledger.outstanding(), 0);
}

struct NoWait;
impl Wait for NoWait {
    fn generation(&self) -> u64 {
        0
    }
    fn wait(&self, _: u64) {
        panic!("the staging fixture has no concurrent I/O")
    }
    fn wake_all(&self) {}
}

#[test]
fn a_staged_roots_floor_survives_attach_and_detach() {
    let (device, _) = disk_with_dead(0);
    let fs =
        BreenFs::mount_writable(device.clone(), Arc::new(BufferCache::new(NoWait)), 97, 1).unwrap();
    fs.init_service().unwrap();
    // The recorder starts with one named root besides the permanent root.
    // VFS changes only the claim, while the price comes from the durable ROOT.
    let floor = || {
        let sb = recover::recover(device.as_ref(), false).unwrap();
        let roots = crate::btree::range(
            &DeviceStore(device.as_ref()),
            sb.space_root,
            ops::key(0xffff_ffff_ffff_ff10, format::ROOT, 2),
            ops::key(0xffff_ffff_ffff_ff10, format::ROOT, u64::MAX),
        )
        .unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(format::Root::decode(&roots[0].1).unwrap().name, b"staged");
        let txn = Transaction::new_owned(
            DeviceStore(device.as_ref()), sb.space_root, sb.generation + 1,
        ).unwrap();
        route_envelope(u64::from(sb.space_root.level), txn.space_node_count())
    };
    let mut ledger = Ledger::new(10_485);
    let mut outcomes = Vec::new();
    let detached_floor = floor();
    assert_ne!(detached_floor, FLOOR, "fixture has its own installed SPACE geometry");
    for action in [0, 1, 2] {
        match action {
            1 => {
                assert_eq!(fs.attach_staging(b"staged"), Ok(ops::STAGING_TREE | 2));
            }
            2 => fs.detach_staging().unwrap(),
            _ => (),
        }
        assert_eq!(
            fs.check_root_unmounted(2),
            if action == 1 {
                Err(Errno(EBUSY))
            } else {
                Ok(())
            }
        );
        let deletion_floor = floor();
        assert_eq!(deletion_floor, detached_floor);
        let after = deletion_floor.units - 1;
        let step = reap(cut(after + REAP.units, deletion_floor), cut(after, deletion_floor));
        outcomes.push(reserve_result(&mut ledger, Operation::DeleteSnapshot, step));
    }
    assert_eq!(outcomes, [Err(Error::ENOSPC); 3]);
    assert_eq!(ledger.outstanding(), 0);
}

#[test]
fn below_floor_only_funded_nondecreasing_steps_rebuild() {
    let mut ledger = Ledger::new(10_485);
    let mut before = cut(200, FLOOR);
    for (units, peak) in [(200, 0), (350, 159), (477, 159)] {
        let after = cut(units, FLOOR);
        let step = SettledStep {
            before,
            after,
            peak: Stock {
                blocks: 4 * peak,
                units: peak,
            },
            kind: StepKind::Rebuild,
        };
        assert_eq!(
            reserve_result(&mut ledger, Operation::DeleteSnapshot, step),
            Ok(())
        );
        before = after;
    }
    assert_eq!(before.free.units, before.deletion_floor.units);

    let before = cut(200, FLOOR);
    let rebuild = SettledStep {
        kind: StepKind::Rebuild,
        ..reap(before, cut(350, FLOOR))
    };
    let lower_blocks = Stock {
        blocks: before.free.blocks - 1,
        ..rebuild.after.free
    };
    let higher_floor = Stock {
        blocks: FLOOR.blocks + 1,
        ..FLOOR
    };
    let cases = [
        (
            "reap lowers units",
            SettledStep {
                after: cut(41, FLOOR),
                ..rebuild
            },
        ),
        (
            "units grow but gross FREE falls",
            SettledStep {
                after: PricedCut {
                    generation: rebuild.after.generation,
                    free: lower_blocks,
                    deletion_floor: FLOOR,
                },
                ..rebuild
            },
        ),
        (
            "successor raises a floor",
            SettledStep {
                after: cut(350, higher_floor),
                ..rebuild
            },
        ),
        (
            "grant counts its own promotion credit",
            SettledStep {
                peak: Stock {
                    blocks: 804,
                    units: 201,
                },
                ..rebuild
            },
        ),
        (
            "no certified rebuilding suffix",
            SettledStep {
                kind: StepKind::Ordinary,
                ..rebuild
            },
        ),
    ];
    let outcomes = cases.map(|(why, step)| {
        (
            why,
            reserve_result(&mut ledger, Operation::DeleteSnapshot, step),
        )
    });
    assert_eq!(outcomes, cases.map(|(why, _)| (why, Err(Error::ENOSPC))));
    assert_eq!(ledger.outstanding(), 0);
}

#[test]
fn deletion_suffix_has_priority_and_only_installed_promotion_funds_retry() {
    let mut ledger = Ledger::new(10_485);
    let operation = Operation::DeleteSnapshot;
    let start = cut(554, FLOOR);
    // The protected prefix can install below the floor, and until its
    // promotion installs even a stock-neutral unrelated step must wait.
    let protected = SettledStep {
        kind: StepKind::DeletionRoute(2),
        ..reap(start, cut(395, FLOOR))
    };
    let after_drop = protected.after;
    let fence = SettledStep {
        kind: StepKind::Rebuild,
        peak: Stock {
            blocks: 0,
            units: 0,
        },
        ..reap(after_drop, after_drop)
    };
    let retry = reap(after_drop, cut(236, FLOOR));
    let promotion = SettledStep {
        kind: StepKind::DeletionRoute(2),
        ..reap(after_drop, cut(636, FLOOR))
    };
    let installed = promotion.after;
    let retried = reap(installed, cut(477, FLOOR));
    ledger.begin_deletion(2).unwrap();
    let decisions = [protected, fence, retry, promotion, retried]
        .map(|step| reserve_result(&mut ledger, operation, step));
    ledger.end_deletion(2);
    assert_eq!(
        decisions,
        [
            Ok(()),
            Err(Error::ENOSPC),
            Err(Error::ENOSPC),
            Ok(()),
            Ok(())
        ]
    );
    assert_eq!(ledger.outstanding(), 0);
}

#[test]
fn settled_candidates_cannot_share_an_installed_cut() {
    let mut ledger = Ledger::new(0);
    let before = cut(640, FLOOR);
    let step = reap(before, cut(481, FLOOR));
    let first = ledger.reserve_settled(
        before.generation, before.free, REAP.blocks, Operation::Allocate, step,
    ).unwrap();
    let second = ledger.reserve_settled(
        before.generation, before.free, REAP.blocks, Operation::Allocate, step,
    );
    assert_eq!(second.err(), Some(Error::ENOSPC));
    ledger.release(first);
    let stale = ledger.reserve_settled(before.generation + 1, before.free,
        REAP.blocks, Operation::Allocate, step);
    assert_eq!(stale.err(), Some(Error::ENOSPC), "a fence keeps stock but changes the cut");
}

#[test]
fn protected_route_excludes_a_second_route_but_allows_funded_ordinary_work() {
    let mut ledger = Ledger::new(0);
    let before = cut(640, FLOOR);
    let ordinary = reap(before, cut(481, FLOOR));
    let other = SettledStep {
        kind: StepKind::DeletionRoute(3),
        ..ordinary
    };
    ledger.begin_deletion(2).unwrap();
    assert_eq!(ledger.begin_deletion(3), Err(Error::ENOSPC));
    let decisions = [other, ordinary]
        .map(|step| reserve_result(&mut ledger, Operation::DeleteSnapshot, step));
    assert_eq!(decisions, [Err(Error::ENOSPC), Ok(())]);
    ledger.end_deletion(2);
}

#[test]
fn settled_grant_requires_blocks_even_when_units_fit() {
    let mut ledger = Ledger::new(0);
    let start = PricedCut {
        generation: 1,
        free: Stock { blocks: 1000, units: 250 },
        deletion_floor: Stock { blocks: 0, units: 0 },
    };
    // The exact metadata and data placement costs 1001 blocks.
    let step = SettledStep {
        before: start,
        after: start,
        peak: Stock { blocks: 1001, units: 1 },
        kind: StepKind::Ordinary,
    };
    assert_eq!(step.check(), Err(Error::ENOSPC));
    let after = PricedCut {
        generation: 2,
        free: Stock { blocks: 900, units: 225 },
        deletion_floor: Stock { blocks: 901, units: 220 },
    };
    let step = SettledStep {
        after,
        peak: Stock { blocks: 100, units: 25 },
        ..step
    };
    assert_eq!(reserve_result(&mut ledger, Operation::Allocate, step), Err(Error::ENOSPC));
}

fn edge_mount(kind: &str, mount: usize) -> (Arc<RecordingDevice>, Arc<BreenFs<NoWait>>) {
    let path = std::env::temp_dir().join(std::format!(
        "breenfs-recovery-edge-{}-{mount}.img", std::process::id()
    ));
    let generated = std::process::Command::new("python3")
        .args([concat!(env!("CARGO_MANIFEST_DIR"), "/../breenfs-host-tests/tests/fixtures/recovery_space.py")])
        .arg(&path).arg(kind).output().unwrap();
    assert!(generated.status.success(), "{generated:?}");
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let disk = Arc::new(RecordingDevice::new(bytes).unwrap());
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(NoWait)), mount, 1).unwrap();
    fs.init_service().unwrap();
    (disk, fs)
}

#[test]
fn fragmented_hold_limits_create_and_write_before_visibility() {
    let (disk, fs) = edge_mount("hold-edge", 7303);
    let selected = recover::recover(disk.as_ref(), false).unwrap();
    assert_eq!(Files::new(DeviceStore(disk.as_ref()), &selected, 1, false)
        .unwrap().free_capacity(), (8192, 1024));
    let inode = fs.open(fs.lookup(2, b"next").unwrap()).unwrap();
    let available = fs.statfs().unwrap().available_blocks;
    let create = fs.create(2, b"extra", NewNode::Regular { attrs: InodeAttrs::new(0o600, 0, 0) });
    let write = super::staging_tree::write(&fs, &inode, 0, b"x");
    assert_eq!((available, create, write),
               (0, Err(Errno(ENOSPC)), Err(Errno(ENOSPC))));
    assert_eq!(fs.lookup(2, b"extra"), Err(Errno(ENOENT)));
    assert_eq!(fs.getattr(inode.ino).unwrap().size, 0);
}

#[test]
fn a_zero_block_settled_grant_excludes_a_competing_candidate() {
    let mut ledger = Ledger::new(0);
    let before = cut(640, FLOOR);
    let fence = SettledStep { peak: Stock { blocks: 0, units: 0 }, ..reap(before, before) };
    let grant = ledger.reserve_settled(1, before.free, 0, Operation::Allocate, fence).unwrap();
    assert_eq!(
        ledger.reserve_settled(1, before.free, 0, Operation::Allocate, fence).err(),
        Some(Error::ENOSPC)
    );
    ledger.release(grant);
    assert!(reserve_result(&mut ledger, Operation::Allocate, fence).is_ok());
}

#[test]
fn an_ordinary_grant_invalidates_a_gross_free_receipt() {
    let mut ledger = Ledger::new(0);
    let before = cut(640, FLOOR);
    let step = reap(before, cut(481, FLOOR));
    let grant = ledger.reserve(before.free.blocks, 4, Operation::Allocate).unwrap();
    assert_eq!(
        ledger.reserve_settled(1, before.free, REAP.blocks, Operation::Allocate, step).err(),
        Some(Error::ENOSPC)
    );
    ledger.release(grant);
    assert!(reserve_result(&mut ledger, Operation::Allocate, step).is_ok());
}

#[test]
fn charged_units_must_match_even_when_charged_blocks_match() {
    let mut ledger = Ledger::new(0);
    let gross = cut(640, FLOOR);
    let grant = ledger.reserve(gross.free.blocks, 4, Operation::Allocate).unwrap();
    let uncharged = ledger.uncharged(gross.free);
    assert_eq!(uncharged, Stock { blocks: gross.free.blocks - 4, units: gross.free.units - 4 });
    let before = PricedCut {
        free: Stock { blocks: uncharged.blocks, units: gross.free.units },
        ..gross
    };
    let mut step = reap(before, cut(481, FLOOR));
    assert_eq!(ledger.reserve_settled(1, gross.free, REAP.blocks, Operation::Allocate, step).err(),
               Some(Error::ENOSPC));
    step.before.free = uncharged;
    let candidate = ledger.reserve_settled(1, gross.free, REAP.blocks, Operation::Allocate, step).unwrap();
    ledger.release(candidate);
    ledger.release(grant);
}

fn low_stock_request(name: &[u8], flags: u32) -> SnapshotRequest {
    let mut req = SnapshotRequest { flags, name_len: name.len() as u32, name: [0; 256] };
    req.name[..name.len()].copy_from_slice(name);
    req
}
fn low_stock_control(fs: &dyn FileSystem, node: &VNode, op: u64, name: &[u8], flags: u32) -> Result<u64, Errno> {
    fs.ioctl(node, op, &low_stock_request(name, flags) as *const _ as u64)
}
fn low_stock_status(fs: &dyn FileSystem, node: &VNode) -> SnapshotStatus {
    let mut status = SnapshotStatus::default();
    assert_eq!(fs.ioctl(node, SNAPSHOT_STATUS, &mut status as *mut _ as u64), Ok(0));
    status
}
fn mount_fixture(disk: Arc<RecordingDevice>) -> Arc<BreenFs<NoWait>> {
    BreenFs::mount_writable(disk, Arc::new(BufferCache::new(NoWait)), 149, 1).unwrap()
}

fn recovery_fixture(kind: &str) -> Arc<RecordingDevice> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(std::format!("breenfs-{kind}-{}-{sequence}.img", std::process::id()));
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"),
        "/../breenfs-host-tests/tests/fixtures/recovery_space.py");
    let output = std::process::Command::new("python3")
        .arg(fixture).arg(&path).arg(kind).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let image = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    Arc::new(RecordingDevice::new(image).unwrap())
}

fn installed_stock(recorder: &Arc<RecordingDevice>) -> (u64, u64) {
    let sb = recover::recover(recorder.as_ref(), false).unwrap();
    let files = Files::new(DeviceStore(recorder.as_ref()), &sb, 1, false).unwrap();
    (files.free_capacity().1, files.single_root_floor().unwrap().units)
}

// DEV-250(2a): with stock far above the hold, a one-ROOT volume reports
// main's availability less at most the hold's blocks and what the next small
// change needs beside its data, and an ordinary
// metadata grant up to that figure is admitted.
#[test]
fn single_root_statfs_is_main_less_at_most_the_hold() {
    let disk = Arc::new(RecordingDevice::new(test_image::image()).unwrap());
    let fs = mount_fixture(disk.clone());
    let (units, floor) = installed_stock(&disk);
    let available = fs.statfs().unwrap().available_blocks;
    let mut state = fs.inner.state.lock();
    let main = state.reservations.available(state.durable.free_blocks);
    let hold = (state.durable.global_reserve / 4).max(floor);
    assert!(units > 2 * hold, "the image must start far above the hold: {units} units, hold {hold}");
    assert!(available <= main && main - available <= 4 * hold + state.room_beside(u64::MAX),
        "f_bavail {available} against main's {main}, hold {hold}");
    let estimate = Estimate { fs_levels: available / 8, ..Estimate::default() };
    let grant = state.reserve_namespace(estimate, Operation::Allocate).unwrap();
    state.reservations.release(grant);
}

// DEV-250(2e): three units, below R, with only a stock-lowering reap
// available. No schedule reaches the floor, so recovery reports EIO before
// any write, and a mount asked for writing is read-only (#3576): its files
// can be read, and a change is refused.
#[test]
fn single_root_below_floor_without_a_schedule_mounts_read_only() {
    let recorder = recovery_fixture("dead-edge");
    let (initial, floor) = installed_stock(&recorder);
    assert_eq!(initial, 3);
    assert!(initial < floor);
    assert_eq!(recover::recover(recorder.as_ref(), true).err(), Some(super::super::commit::Error::EIO));
    assert!(recorder.events().is_empty());
    let fs = BreenFs::mount_writable(recorder.clone(), Arc::new(BufferCache::new(NoWait)), 151, 1).unwrap();
    let ino = fs.lookup(2, b"next").unwrap();
    assert!(fs.getattr(ino).is_ok());
    assert_eq!(fs.create(2, b"again", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }), Err(Errno(EROFS)));
    assert!(recorder.events().is_empty());
}

// DEV-250(2b): a release may spend down to R (7 units at this one-leaf
// geometry, DEV-251(2)). A closed one-block unlink at R + 4 units is admitted from its settled post-image, which keeps R, even
// though its whole-path estimate exceeds 4(U - R) blocks.
#[test]
fn single_root_closed_unlink_spends_down_to_the_floor() {
    let recorder = recovery_fixture("unlink-edge-11");
    let fs = mount_fixture(recorder.clone());
    assert_eq!(installed_stock(&recorder), (11, 7));
    assert_eq!(fs.unlink_file(2, b"next", &|_, _| Ok(())), Some(Ok(())));
    assert_eq!(fs.lookup(2, b"next"), Err(Errno(ENOENT)));
    fs.sync().unwrap();
    let (units, floor) = installed_stock(&recorder);
    assert!(units >= floor, "the release left {units} units against floor {floor}");
    fs.shutdown("unlink-edge-11", u64::MAX).unwrap();
}

// #3576: recovery can leave a volume between R0 (139 units at heights (2, 1))
// and R (971), and a closed file is deleted there. This one has 1,800
// extents, so it goes to the cleanup service, a batch at a time. Every
// publication keeps R0, so a cut after it mounts writable as it is, and the
// volume ends above R. With the file open none of its blocks return yet: the
// unlink is refused, and nothing changes.
#[test]
fn single_root_between_the_floors_deletes_a_closed_file() {
    let recorder = recovery_fixture("linked-300");
    let fs = mount_fixture(recorder.clone());
    let (units, floor) = installed_stock(&recorder);
    assert!(units == 300 && units < floor, "{units} units, R = {floor}");
    let open = fs.open(fs.lookup(2, b"next").unwrap()).unwrap();
    assert_eq!(fs.unlink_file(2, b"next", &|_, _| Ok(())), Some(Err(Errno(ENOSPC))));
    assert_eq!(fs.lookup(2, b"next").unwrap(), open.ino);
    drop(open);
    assert_eq!(fs.unlink_file(2, b"next", &|_, _| Ok(())), Some(Ok(())));
    assert_eq!(fs.lookup(2, b"next"), Err(Errno(ENOENT)));
    fs.sync().unwrap();
    let mut publications = 0;
    loop {
        let sb = recover::recover(recorder.as_ref(), false).unwrap();
        let files = Files::new(DeviceStore(recorder.as_ref()), &sb, 1, false).unwrap();
        assert!(files.free_capacity().1 >= files.single_root_service_floor().unwrap().units);
        if !files.has_orphans() { break; }
        assert!(publications < 200, "the deletion does not end");
        if publications % 16 == 0 {
            let cut = RecordingDevice::new(recorder.durable_image()).unwrap();
            assert_eq!(recover::recover(&cut, true), Ok(sb), "the cut mounts writable as it is");
        }
        publications += 1;
        measurement::service_at(&fs, publications * COMMIT_INTERVAL_NS).unwrap();
    }
    fs.sync().unwrap();
    let (units, floor) = installed_stock(&recorder);
    assert!(units > floor, "{units} units after {publications} publications, R = {floor}");
    fs.create(2, b"again", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    fs.shutdown("linked-300", u64::MAX).unwrap();
}

// DEV-250(2b), DEV-222(3): at U = R any release would leave less than R. A
// pinned last-link unlink returns ENOSPC with its name, link and data intact,
// and ordinary allocation is refused at the hold.
#[test]
fn single_root_pinned_unlink_at_the_floor_is_refused_intact() {
    let recorder = recovery_fixture("unlink-edge-7");
    let fs = mount_fixture(recorder.clone());
    assert_eq!(installed_stock(&recorder), (7, 7));
    assert_eq!(fs.statfs().unwrap().available_blocks, 0);
    let ino = fs.lookup(2, b"next").unwrap();
    let pin = fs.open(ino).unwrap();
    assert_eq!(fs.unlink_file(2, b"next", &|_, _| Ok(())), Some(Err(Errno(ENOSPC))));
    assert_eq!(fs.lookup(2, b"next").unwrap(), pin.ino);
    assert_eq!(fs.getattr(pin.ino).unwrap().nlink, 1);
    let mut content = [0; 32];
    assert_eq!(fs.read(&pin, 0, &mut content).unwrap(), content.len());
    assert_eq!(content, [b'A'; 32]);
    assert_eq!(fs.create(2, b"no-space", NewNode::Regular {
        attrs: InodeAttrs::new(0o644, 0, 0),
    }), Err(Errno(ENOSPC)));
    fs.sync().unwrap();
    assert_eq!(installed_stock(&recorder), (7, 7));
    drop(pin);
    fs.shutdown("unlink-edge-7", u64::MAX).unwrap();
}

// DEV-250(2e): a cut below R mounts writable only through a certified
// non-decreasing schedule that reaches R. Here, at 4 units against R = 7, a
// fence matures the fixture's PENDING range and its promotion restores the
// floor.
#[test]
fn single_root_recovery_restores_the_floor_before_handoff() {
    let recorder = recovery_fixture("promote-edge-4");
    let before = recover::recover(recorder.as_ref(), false).unwrap();
    let selected = Files::new(DeviceStore(recorder.as_ref()), &before, 1, false).unwrap();
    assert_eq!((selected.free_capacity().1, selected.single_root_floor().unwrap().units), (4, 7));
    drop(selected);
    let fs = mount_fixture(recorder.clone());
    let (units, floor) = installed_stock(&recorder);
    assert!(units >= floor, "handoff at {units} units against floor {floor}");
    fs.shutdown("promote-edge-4", u64::MAX).unwrap();
}

// BreenFS v2 (review Minor 2 on #3594): the same below-R cut with one
// journal entry. The replay commits M+1 before the cleanup service runs, so
// the certificate must be priced on M+1; one priced on M is stale and
// refused the mount.
#[test]
fn single_root_recovery_certifies_after_the_journal_replay() {
    let recorder = recovery_fixture("promote-edge-4-j");
    let before = recover::recover(recorder.as_ref(), false).unwrap();
    let selected = Files::new(DeviceStore(recorder.as_ref()), &before, 1, false).unwrap();
    assert_eq!((selected.free_capacity().1, selected.single_root_floor().unwrap().units), (4, 7));
    drop(selected);
    let fs = mount_fixture(recorder.clone());
    assert_eq!(fs.getattr(2).unwrap().times.mtime.sec, 1_700_000_000, "the entry's TOUCH was replayed");
    let (units, floor) = installed_stock(&recorder);
    assert!(units >= floor, "handoff at {units} units against floor {floor}");
    fs.shutdown("promote-edge-4-j", u64::MAX).unwrap();
}

// BreenFS v2: the journal region's REF (kind 4) decodes and is a valid
// allocation to the scrubber, which skips its blocks (the entries
// carry their own CRCs). Before, REF decode refused kind 4, so the image did
// not load, and the scrubber recorded the region as a bad node. The
// fixture's own nodes are compared with the same cut without a journal.
#[test]
fn scrub_passes_the_journal_region() {
    let scrub = |kind: &str| {
        let recorder = recovery_fixture(kind);
        let sb = recover::recover(recorder.as_ref(), false).unwrap();
        let mut scrub = super::super::scrub::Scrub::new();
        while scrub.completion().is_none() {
            scrub.step(&DeviceStore(recorder.as_ref()), sb.space_root, sb.generation, 1 << 20).unwrap();
        }
        (sb.incompat & super::super::format::INCOMPAT_JOURNAL != 0, scrub.bad().to_vec())
    };
    let (plain, plain_bad) = scrub("promote-edge-4");
    let (journal, journal_bad) = scrub("promote-edge-4-j");
    assert!(!plain && journal);
    assert_eq!(journal_bad, plain_bad, "the journal region added scrub errors");
}

// DEV-250(2c): the cleanup service runs under R, not H, so it reaps
// between the two thresholds.
#[test]
fn single_root_service_reaps_between_floor_and_hold() {
    let recorder = recovery_fixture("dead-edge-200");
    let fs = mount_fixture(recorder.clone());
    let dir = fs.open(2).unwrap();
    let (initial, floor) = installed_stock(&recorder);
    let hold = 4096 / 4;
    assert!(floor < initial && initial < hold, "{floor} < {initial} < {hold}");
    assert_eq!(low_stock_status(fs.as_ref(), &dir).dead_remaining, 1);
    measurement::service_at(&fs, COMMIT_INTERVAL_NS).unwrap();
    assert_eq!(low_stock_status(fs.as_ref(), &dir).dead_remaining, 0);
    assert!(installed_stock(&recorder).0 >= floor);
}

#[test]
fn single_root_release_waits_for_publication() {
    use super::super::preempt::context::{self, Event};
    use std::{cell::RefCell, rc::Rc, sync::mpsc, thread, time::Duration};

    let disk = recovery_fixture("unlink-edge-11");
    let fs = mount_fixture(disk.clone());
    assert_eq!(installed_stock(&disk), (11, 7));
    let (frozen, await_freeze) = mpsc::channel();
    let (resume, await_resume) = mpsc::channel();
    let worker_fs = fs.clone();
    let publisher = thread::spawn(move || {
        let mut frozen = Some(frozen);
        context::observer(Some(Box::new(move |event| {
            if matches!(event, Event::Phase { op: "commit", phase: "apply-touches", begin: true }) {
                if let Some(frozen) = frozen.take() {
                    frozen.send(()).unwrap();
                    await_resume.recv_timeout(Duration::from_secs(5)).unwrap();
                }
            }
        })));
        let result = measurement::as_worker(&worker_fs, || {
            worker_fs.commit_generation_up_to(0, u64::MAX, true)
        });
        context::observer(None);
        result
    });
    await_freeze.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(fs.inner.state.lock().pending.is_some());

    let resume = Rc::new(RefCell::new(Some(resume)));
    let on_wait = resume.clone();
    context::observer(Some(Box::new(move |event| {
        if matches!(event, Event::CommitWait { .. }) {
            if let Some(sender) = on_wait.borrow_mut().take() {
                sender.send(()).unwrap();
            }
        }
    })));
    let result = fs.unlink_file(2, b"next", &|_, _| Ok(()));
    context::observer(None);
    let before_wait = resume.borrow_mut().take();
    let waited = before_wait.is_none();
    if let Some(sender) = before_wait {
        sender.send(()).unwrap();
    }
    assert_eq!(publisher.join().unwrap(), Ok(true));
    assert_eq!(result, Some(Ok(())));
    assert!(waited);
    assert_eq!(fs.lookup(2, b"next"), Err(Errno(ENOENT)));
}

// DEV-241(3), ledger line 835: deleting the last additional ROOT is a
// transition into the single-root contract. With four COW units, main's
// exact delete installs (4,080 blocks, 0 units), a cut that writable
// recovery under the contract rejects. The successor's FS and SPACE trees
// are level 1, so its R0 is 100 units and its R 690. This ROOT leaves no
// DEAD node, so its release keeps R0 (#3576), the floor of a writable mount:
// a delete that would leave less is refused intact, and one from 110 units
// up installs a successor that mounts writable as it is.
#[test]
fn single_root_snapshot_delete_prices_the_installed_successor() {
    for (units, expected) in [(4, Err(Errno(ENOSPC))), (100, Err(Errno(ENOSPC))), (110, Ok(0)), (690, Ok(0)), (1024, Ok(0))] {
        let path = std::env::temp_dir()
            .join(std::format!("breenfs-snapshot-exit-{}-{units}.img", std::process::id()));
        let fixture = concat!(env!("CARGO_MANIFEST_DIR"),
            "/../breenfs-host-tests/tests/fixtures/snapshot_exit.py");
        let output = std::process::Command::new("python3")
            .arg(fixture).arg(&path).arg(units.to_string()).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let image = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let recorder = Arc::new(RecordingDevice::new(image).unwrap());
        let before = recover::recover(recorder.as_ref(), false).unwrap();
        let fs = mount_fixture(recorder.clone());
        let dir = fs.open(2).unwrap();
        assert_eq!(low_stock_status(fs.as_ref(), &dir).roots, 2);
        assert_eq!(low_stock_control(fs.as_ref(), &dir, SNAPSHOT_DELETE, b"kept", 0), expected, "{units} units");
        let after = recover::recover(recorder.as_ref(), false).unwrap();
        if expected.is_err() {
            assert_eq!(low_stock_status(fs.as_ref(), &dir).roots, 2);
            assert_eq!((after.generation, after.space_root), (before.generation, before.space_root));
            let store = DeviceStore(recorder.as_ref());
            assert!(recover::space_items(&store, &after).unwrap().iter().any(|(key, bytes)|
                key.item_type == format::ROOT && Root::decode(bytes).unwrap().name == b"kept"));
        } else {
            assert_eq!(low_stock_status(fs.as_ref(), &dir).roots, 1);
            assert!(after.generation > before.generation);
            let files = Files::new(DeviceStore(recorder.as_ref()), &after, 1, false).unwrap();
            let (left, floor) = (files.free_capacity().1, files.single_root_service_floor().unwrap().units);
            assert!(left >= floor, "installed {left} units against floor {floor}");
            drop(files);
            // The single-root successor opens writable under the contract.
            assert_eq!(recover::recover(recorder.as_ref(), true), Ok(after));
            let cold = Arc::new(RecordingDevice::new(recorder.durable_image()).unwrap());
            mount_fixture(cold).shutdown("snapshot-exit", u64::MAX).unwrap();
        }
        fs.shutdown("snapshot-exit", u64::MAX).unwrap();
    }
}

// BreenFS v2 group commit (design 3.8): one entry is in flight at a time, so
// a second reservation waits for the first to complete; the witness covers
// the completed entry only, and a failed write gives no witness and frees the
// slot for the next entry.
#[test]
fn journal_slots_complete_one_at_a_time() {
    use super::super::journal::JournalState;
    struct Ram(std::sync::Mutex<Vec<u8>>, AtomicU64);
    impl BlockDevice for Ram {
        fn block_size(&self) -> usize { BLOCK_SIZE }
        fn num_blocks(&self) -> u64 { 16384 }
        fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
            let start = block as usize * BLOCK_SIZE;
            bytes.copy_from_slice(&self.0.lock().unwrap()[start..start + bytes.len()]);
            Ok(())
        }
        fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
            let start = block as usize * BLOCK_SIZE;
            self.0.lock().unwrap()[start..start + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }
        fn flush(&self) -> Result<(), BlockError> { self.1.fetch_add(1, Ordering::Relaxed); Ok(()) }
    }
    let ram = Ram(std::sync::Mutex::new(vec![0; 16384 * BLOCK_SIZE]), AtomicU64::new(0));
    let mut journal = JournalState::new(8, 16, 5, 0);
    let first = journal.reserve_entry(2).unwrap();
    assert_eq!(first.seq(), 5);
    assert!(journal.writing() && journal.reserve_entry(1).is_none(), "a second entry started while one was in flight");
    let flushes = AtomicU64::new(0);
    let written = JournalState::write(&ram, &first, &vec![0xa5; 2 * BLOCK_SIZE], &[], &flushes);
    assert_eq!(journal.complete(first, written).unwrap().through(), 6);
    assert_eq!(ram.1.load(Ordering::Relaxed), 1);
    assert_eq!(flushes.load(Ordering::Relaxed), 1, "the journal's flush counter differs from the device's flushes");
    assert_eq!(ram.0.lock().unwrap()[8 * BLOCK_SIZE], 0xa5);
    let second = journal.reserve_entry(1).unwrap();
    assert_eq!(second.seq(), 6);
    assert!(journal.complete(second, Err(super::super::commit::Error::EIO)).is_err());
    assert!(!journal.writing());
    assert_eq!(journal.flushed().through(), 6, "a failed entry was counted durable");
}

// DEV-330(2): T1 (design 6) keeps room for one entry with a full run area and
// a full inline payload, rather than asking at half the region. On the rig, a
// service's fsync carried one 10,000-file create burst's records in an entry
// of 1,105 to 1,214 blocks; at half the 2,048-block region that asked for a
// checkpoint in the middle of the burst. A region too small for that room
// keeps the half.
#[test]
fn journal_checkpoint_threshold_keeps_room_for_one_full_entry() {
    use super::super::journal::{entry_blocks, JournalState, CHECKPOINT_ROOM_BLOCKS};
    assert_eq!(CHECKPOINT_ROOM_BLOCKS, 576);
    let mut journal = JournalState::new(8, 2048, 1, 0);
    assert_eq!(journal.reserve_entry(1214).map(|slot| slot.seq()), Some(1));
    assert!(!journal.wants_checkpoint(0), "one burst's entry asked for a checkpoint");
    let below = (2048 - 576 - 1214 - 1) * BLOCK_SIZE as u64;
    assert_eq!(entry_blocks(below as usize - 72), 2048 - 576 - 1214 - 1);
    assert!(!journal.wants_checkpoint(below as usize - 72));
    assert!(journal.wants_checkpoint(below as usize - 72 + BLOCK_SIZE),
        "T1 left fewer than CHECKPOINT_ROOM_BLOCKS free");
    let mut small = JournalState::new(8, 16, 1, 0);
    // Pending bytes count with an entry's header: 0 bytes is one block.
    assert_eq!(small.reserve_entry(6).map(|slot| slot.seq()), Some(1));
    assert!(!small.wants_checkpoint(0));
    assert!(small.wants_checkpoint(BLOCK_SIZE), "a small region did not keep T1 at half");
}
