extern crate libbreenix as breenix_sys;
extern crate self as libbreenix;
use std::{
    collections::BTreeSet,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};
#[path = "../../../libs/libuitest/src/arena.rs"]
pub mod arena;
#[path = "../../../libs/libuitest/src/artifacts.rs"]
pub mod artifacts;
#[path = "../../../libs/libbreenix/src/suite_collection.rs"]
pub mod collection;
#[path = "../../../libs/libbreenix/src/suite_result.rs"]
pub mod result;
extern crate self as breenix_suite;
pub mod suite {
    pub use crate::collection;
    pub mod control {
        pub const HANG_MS: u64 = 10_000;
    }
}
#[path = "../../../libs/libuitest/src/collect.rs"]
pub mod collect;
pub mod errno {
    #[derive(Debug)]
    pub enum Errno {
        ENOENT,
        EIO,
    }
}
pub mod error {
    #[derive(Debug)]
    pub enum Error {
        Os(super::errno::Errno),
    }
    impl std::fmt::Display for Error {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{:?}", self)
        }
    }
}
pub mod gpu {
    pub struct Mode {
        pub width: u32,
        pub height: u32,
    }
    pub fn current_mode() -> Result<Mode, i64> {
        Ok(Mode {
            width: 8,
            height: 4,
        })
    }
}
static LIVE: AtomicBool = AtomicBool::new(true);
static COMMIT: AtomicU64 = AtomicU64::new(7);
pub mod window {
    pub use crate::breenix_sys::window::{validate_scanout_observation, ObservationKind};
    pub use breengel_abi as abi;

    pub fn readback(rb: &mut abi::Readback) -> Result<(), super::error::Error> {
        call(abi::op::SCANOUT_READBACK, rb).map(|_| ())
    }
    pub fn list(rows: &mut [abi::WinInfo]) -> Result<usize, super::error::Error> {
        if !super::LIVE.load(super::Ordering::SeqCst) {
            return Ok(0);
        }
        rows[0] = abi::WinInfo {
            id: 17,
            owner: 1234,
            width: 8,
            height: 4,
            commit_id: 7,
            ..abi::WinInfo::default()
        };
        Ok(1)
    }
    pub fn call<T: abi::Plain>(op: u32, arg: &mut T) -> Result<u64, super::error::Error> {
        unsafe {
            match op {
                abi::op::HOLD_EVIDENCE | abi::op::RELEASE_REMNANT => {}
                abi::op::SCANOUT_READBACK => {
                    assert_eq!(
                        std::mem::size_of::<T>(),
                        std::mem::size_of::<abi::Readback>()
                    );
                    let rb = &mut *(arg as *mut T as *mut abi::Readback);
                    let pixels =
                        std::slice::from_raw_parts_mut(rb.dst as *mut u8, rb.dst_len as usize);
                    pixels.fill(255);
                    let record = std::slice::from_raw_parts_mut(rb.record as *mut u8, 1024);
                    for (at, n) in [
                        (0, 2u32),
                        (4, 1024),
                        (16, 4),
                        (20, 4),
                        (24, 1),
                        (40, 8),
                        (44, 4),
                        (56, 32),
                        (128, 0x1100),
                        (132, 0x206),
                        (192, 0x1100),
                    ] {
                        record[at..at + 4].copy_from_slice(&n.to_le_bytes());
                    }
                    for at in [80, 120, 184] {
                        record[at..at + 8].copy_from_slice(&1u64.to_le_bytes());
                    }
                }
                abi::op::CAPTURE | abi::op::READ_REMNANT => {
                    assert_eq!(
                        std::mem::size_of::<T>(),
                        std::mem::size_of::<abi::Capture>()
                    );
                    let c = &mut *(arg as *mut T as *mut abi::Capture);
                    c.width = 8;
                    c.height = 4;
                    c.commit_id = super::COMMIT.load(super::Ordering::SeqCst);
                    let p = std::slice::from_raw_parts_mut(c.dst as *mut u8, 128);
                    for pixel in p.chunks_exact_mut(4) {
                        pixel.copy_from_slice(&[21, 31, 41, 255]);
                    }
                    std::slice::from_raw_parts_mut(c.tree_dst as *mut u8, 4)
                        .copy_from_slice(b"tree");
                }
                _ => panic!("unexpected op {op}"),
            }
        }
        Ok(0)
    }
}
#[test]
fn local_sources_and_remnants() {
    let dir = std::env::temp_dir().join(format!("collection-{}", std::process::id()));
    let root = &dir.join("out");
    let input = &dir.join("input-ledger");
    let composites = &dir.join("composites");
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(input, b"serial=9 delivered\n").unwrap();
    std::fs::write(composites, b"1 100 17 7 1\n").unwrap();
    let paths = collect::EvidencePaths {
        root,
        input,
        composites,
    };
    // Check-owned files must survive the collector opening this same case path.
    let mut saved = artifacts::Store::new(root, "test", "runner/live").unwrap();
    saved.write("pixels.got.png", b"check-owned").unwrap();
    let config = root.join("config");
    std::fs::create_dir(&config).unwrap();
    let mut evidence = collect::Evidence::new().unwrap();
    evidence.configure(&config).unwrap();
    let mut case = arena::Arena::open(&config.join("evidence.arena")).unwrap();
    let mut frame = case.begin(arena::Slot::Frame).unwrap();
    frame.bytes_mut()[0] = 3;
    drop(frame);
    evidence.observe(999, &BTreeSet::from([1234])).unwrap();
    assert!(evidence.holds(17));
    let reply = evidence.collect_with_paths(
        "test",
        "runner/live",
        collection::Trigger::Crash,
        &[(1234, 4, b"stderr".to_vec())],
        &paths,
    );
    assert_eq!(reply,"SUITE test COLLECT runner/live trigger=crash screen=at-collection windows=1 remnants=0 artifacts=complete\n");
    let out = root.join("test/runner/live");
    assert_eq!(
        std::fs::read(out.join("pixels.got.png")).unwrap(),
        b"check-owned"
    );
    assert_eq!(
        libimg::png::decode(&std::fs::read(out.join("screen.png")).unwrap())
            .unwrap()
            .pixels,
        vec![255; 128]
    );
    let image = libimg::png::decode(&std::fs::read(out.join("window-17-7.png")).unwrap()).unwrap();
    assert!(image.pixels.chunks_exact(4).all(|p| p == [21, 31, 41, 255]));
    assert_eq!(
        &std::fs::read(out.join("window-17-7.tree")).unwrap()[..4],
        b"tree"
    );
    assert_eq!(
        std::fs::read(out.join("stderr-1234.log")).unwrap(),
        b"stderr"
    );
    assert_eq!(
        std::fs::read(out.join("input.log")).unwrap(),
        b"serial=9 delivered\n"
    );
    let manifest = std::fs::read_to_string(out.join("collection.txt")).unwrap();
    assert!(
        manifest.contains("frame=partial:case-died") && manifest.contains("stderr-1234-dropped=4")
    );
    let mut slot = case.begin(arena::Slot::Screen).unwrap();
    slot.bytes_mut()[..128].fill(19);
    slot.publish(
        arena::Record {
            check: "failure-screen".into(),
            width: 8,
            height: 4,
            observation: std::fs::read(out.join("screen.record")).unwrap(),
            ..arena::Record::default()
        },
        128,
    )
    .unwrap();
    LIVE.store(false, Ordering::SeqCst);
    let reply = evidence.collect_with_paths(
        "test",
        "runner/dead",
        collection::Trigger::Timeout,
        &[],
        &paths,
    );
    assert!(
        reply.contains("windows=0 remnants=1 artifacts=complete"),
        "{reply}"
    );
    assert!(root.join("test/runner/dead/remnant-17-7.png").is_file());
    let dead = root.join("test/runner/dead");
    assert!(reply.contains("screen=at-failure"));
    let failure = libimg::png::decode(&std::fs::read(dead.join("screen.png")).unwrap()).unwrap();
    assert!(failure
        .pixels
        .chunks_exact(4)
        .all(|p| p == [19, 19, 19, 255]));
    assert_eq!(
        libimg::png::decode(&std::fs::read(dead.join("screen-at-collection.png")).unwrap())
            .unwrap()
            .pixels,
        vec![255; 128]
    );

    evidence.release_remnants();
    let config = root.join("history-config");
    std::fs::create_dir(&config).unwrap();
    let mut history = collect::Evidence::new().unwrap();
    history.configure(&config).unwrap();
    LIVE.store(true, Ordering::SeqCst);
    history.observe(999, &BTreeSet::from([1234])).unwrap();
    let mut case = arena::Arena::open(&config.join("evidence.arena")).unwrap();
    case.write_frame_tree(|pixels, tree| {
        for pixel in pixels[..128].chunks_exact_mut(4) {
            pixel.copy_from_slice(&[1, 2, 3, 255]);
        }
        tree[..10].copy_from_slice(b"commit=7\0\0");
        Ok((
            arena::Record {
                check: "failure".into(),
                window: 17,
                commit: 7,
                width: 8,
                height: 4,
                ..Default::default()
            },
            128,
        ))
    })
    .unwrap();
    let mut screen = case.begin(arena::Slot::Screen).unwrap();
    for pixel in screen.bytes_mut()[..128].chunks_exact_mut(4) {
        pixel.copy_from_slice(&[9, 8, 7, 255]);
    }
    screen
        .publish(
            arena::Record {
                check: "failure".into(),
                width: 8,
                height: 4,
                observation: std::fs::read(out.join("screen.record")).unwrap(),
                ..Default::default()
            },
            128,
        )
        .unwrap();
    for commit in 8..=37 {
        COMMIT.store(commit, Ordering::SeqCst);
        history.observe(999, &BTreeSet::from([1234])).unwrap();
    }
    drop(case); // The case never wrote an artifact file.
    for (name, live) in [("history-live", true), ("history-dead", false)] {
        LIVE.store(live, Ordering::SeqCst);
        let reply = history.collect_with_paths(
            "test",
            &format!("runner/{name}"),
            collection::Trigger::Crash,
            &[],
            &paths,
        );
        assert!(reply.contains("screen=at-failure"), "{reply}");
        assert!(reply.contains("artifacts=complete"), "{reply}");
        let saved = root.join("test/runner").join(name);
        assert_eq!(
            &std::fs::read(saved.join("tree-at-failure.bin")).unwrap()[..10],
            b"commit=7\0\0"
        );
        assert!(
            std::fs::read_to_string(saved.join("tree-at-failure.record"))
                .unwrap()
                .contains("commit=7 ")
        );
        assert_eq!(
            libimg::png::decode(&std::fs::read(saved.join("frame-at-failure.png")).unwrap())
                .unwrap()
                .pixels,
            [1, 2, 3, 255].repeat(32)
        );
        assert_eq!(
            libimg::png::decode(&std::fs::read(saved.join("screen.png")).unwrap())
                .unwrap()
                .pixels,
            [9, 8, 7, 255].repeat(32)
        );
        assert_eq!(
            libimg::png::decode(&std::fs::read(saved.join("screen-at-collection.png")).unwrap())
                .unwrap()
                .pixels,
            vec![255; 128]
        );
        let prefix = if live { "window" } else { "remnant" };
        assert!(saved.join(format!("{prefix}-17-37.tree")).is_file());
    }
    history.release_remnants();
    let config = root.join("interrupted-config");
    std::fs::create_dir(&config).unwrap();
    let mut interrupted = collect::Evidence::new().unwrap();
    interrupted.configure(&config).unwrap();
    let mut case = arena::Arena::open(&config.join("evidence.arena")).unwrap();
    drop(case.begin(arena::Slot::Frame).unwrap());
    let tree = case.begin(arena::Slot::Tree).unwrap();
    tree.publish(
        arena::Record {
            check: "failure".into(),
            window: 17,
            commit: 7,
            ..Default::default()
        },
        0,
    )
    .unwrap();
    drop(case.begin(arena::Slot::Screen).unwrap());
    drop(case);
    let reply = interrupted.collect_with_paths(
        "test",
        "runner/interrupted",
        collection::Trigger::Crash,
        &[],
        &paths,
    );
    assert!(reply.contains("artifacts=complete"), "{reply}");
    let summary =
        std::fs::read_to_string(root.join("test/runner/interrupted/collection.txt")).unwrap();
    for slot in ["screen", "frame", "tree"] {
        assert!(
            summary.contains(&format!("{slot}=partial:case-died")),
            "{summary}"
        );
    }
    assert!(!root
        .join("test/runner/interrupted/tree-at-failure.bin")
        .exists());

    let config = root.join("oversize-config");
    std::fs::create_dir(&config).unwrap();
    let mut oversize = collect::Evidence::new().unwrap();
    oversize.configure(&config).unwrap();
    let mut case = arena::Arena::open(&config.join("evidence.arena")).unwrap();
    let mut slot = case.begin(arena::Slot::Screen).unwrap();
    slot.bytes_mut().fill(27);
    slot.publish(
        arena::Record {
            width: 16,
            height: 4,
            ..arena::Record::default()
        },
        256,
    )
    .unwrap();
    oversize.collect_with_paths(
        "test",
        "runner/oversize",
        collection::Trigger::Crash,
        &[],
        &paths,
    );
    let out = root.join("test/runner/oversize");
    assert!(std::fs::read_to_string(out.join("collection.txt"))
        .unwrap()
        .contains("screen=partial:oversize"));
    assert_eq!(
        std::fs::read(out.join("screen-at-failure.partial.bgrx")).unwrap(),
        vec![27; 128]
    );
    std::fs::remove_dir_all(dir).unwrap();
}
