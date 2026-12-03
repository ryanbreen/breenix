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
        deletion_in_progress: false,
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
    let grant = ledger.reserve_settled(
        step.before.free.blocks,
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
        ledger.reserve_settled(step.before.free.blocks, step.peak.blocks, operation, step)?;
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
        route_envelope(1, 79)
    };
    let mut ledger = Ledger::new(10_485);
    let mut outcomes = Vec::new();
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
        let step = reap(cut(554, deletion_floor), cut(395, deletion_floor));
        outcomes.push(reserve_result(&mut ledger, Operation::DeleteSnapshot, step));
    }
    assert_eq!(outcomes, [Err(Error::ENOSPC); 3]);
    assert_eq!(ledger.outstanding(), 0);
}
