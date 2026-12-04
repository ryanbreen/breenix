//! DEV-251: R from the cleanup step's own bound, and the capped evaluation
//! of a cut below R.
use breenfs_host_tests::{
    recording::RecordingDevice,
    recover,
    recovery_service::{self, Geometry},
    reserve::{single_root_floor, Stock},
};
use std::{cell::Cell, fs, process::Command};

fn fixture(kind: &str) -> RecordingDevice {
    let path = std::env::temp_dir().join(format!("breenfs-recovery-bounds-{}-{kind}.img", std::process::id()));
    let generator = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/recovery_space.py");
    let generated = Command::new("python3").arg(generator).arg(&path).arg(kind).output().unwrap();
    assert!(generated.status.success(), "{generated:?}");
    let image = fs::read(&path).unwrap();
    fs::remove_file(path).unwrap();
    RecordingDevice::new(image).unwrap()
}

// DEV-251(2): R is recovery's first COW edit plus one 16-item cleanup step,
// a constant of the FS and SPACE tree heights. A step that grows SPACE at
// the same heights leaves R unchanged.
#[test]
fn single_root_floor_is_the_step_bound_at_each_height() {
    // One-leaf FS and SPACE (the 64 MiB suite scratch): the FS leaf and the
    // TRIM insert's split and root, the SPACE leaf with its split and root,
    // and the first edit's node.
    assert_eq!(single_root_floor(0, 0).unwrap(), Stock { blocks: 28, units: 7 });
    // The 8 GiB rig seed (FS level 1, SPACE level 1): 44 FS nodes, 321
    // SPACE changes on 322 nodes, each able to split, and a new root.
    assert_eq!(single_root_floor(1, 1).unwrap(), Stock { blocks: 2_760, units: 690 });
    // The fragmented 8 GiB fixture (FS level 2, SPACE level 2): its level-1
    // SPACE copies stop at the 441 nodes a level-2 tree can hold there.
    assert_eq!(single_root_floor(2, 2).unwrap(), Stock { blocks: 8_420, units: 2_105 });
}

fn promotion_price(_: Geometry) -> Result<Stock, recovery_service::Error> {
    Ok(Stock { blocks: 4 * 56, units: 56 })
}

// DEV-251(1), DEV-259(3a): below the mount's price the evaluation is
// capped. A cap reached before the certified handoff refuses the cut, which
// a writable mount reports as recovery-space EIO before any write; the same
// cut certifies uncapped.
#[test]
fn below_r0_evaluation_stops_at_its_cap() {
    let disk = fixture("low-8");
    let selected = recover::recover(&disk, false).unwrap();
    let polls = Cell::new(0);
    let capped = recovery_service::evaluate_within(&disk, &selected, &promotion_price, &|| {
        polls.set(polls.get() + 1);
        true
    });
    assert_eq!(capped.err(), Some(recovery_service::Error::Deadline));
    assert_eq!(polls.get(), 1);
    let certified = recovery_service::evaluate_within(&disk, &selected, &promotion_price, &|| false).unwrap();
    assert_eq!(certified.receipts().len(), 1);
    assert!(disk.events().is_empty());

    // A one-ROOT cut below R0 (139 units at heights (2, 1)): the
    // 1,800-extent orphan with 100 units.
    let below = fixture("orphan-100");
    assert_eq!(recover::recover_within(&below, true, &|| true),
        Err(breenfs_host_tests::commit::Error::EIO));
    assert!(below.events().is_empty(), "writable recovery wrote before refusing");
}

// DEV-251(1), DEV-259(3a): a one-ROOT cut whose FREE stock holds R0 mounts
// writable from the selection walk's count alone. The evaluator, the only
// caller of the cap, does not run (the test counts its polls), even with
// the 1,800-extent orphan still on disk: above R (2,048 units), and between
// R0 and R (512 units, R0 = 139 and R = 971 at heights (2, 1)).
#[test]
fn writable_mount_at_r0_evaluates_no_schedule() {
    for kind in ["orphan-2048", "orphan-512"] {
        let disk = fixture(kind);
        let selected = recover::recover(&disk, false).unwrap();
        let polls = Cell::new(0);
        let mounted = recover::recover_within(&disk, true, &|| {
            polls.set(polls.get() + 1);
            true
        });
        assert_eq!(mounted, Ok(selected), "{kind}");
        assert_eq!(polls.get(), 0, "{kind} ran the schedule evaluation");
    }
}
