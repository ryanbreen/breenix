use super::*;
use crate::preempt::context::{self, Event};
use crate::recording::RecordingDevice;
use std::{cell::RefCell, rc::Rc, sync::Mutex};

#[path = "../../../../libs/libbreenix/src/crypto/sha256.rs"]
mod sha256;

// Complete 64 MiB durable images, in publication order (generations 2 and
// 3). Generation 2 is detached main's at 0c371a51c. Generation 3 removes 96
// closed symlinks; since DEV-329(2) each removal deletes its items in place
// instead of queuing an orphan for the checkpoint, so its bytes are the
// image that change publishes, recovered below like generation 2's.
const MAIN_IMAGE_SHA256: [[u8; 32]; 2] = [
    [
        0xe4, 0xe5, 0xc7, 0x4b, 0xfc, 0x11, 0xd0, 0xd8, 0x81, 0x55, 0x18, 0x73, 0x29, 0xd0, 0xe9,
        0xd4, 0x0c, 0xa2, 0x50, 0xab, 0xa7, 0xa9, 0x29, 0x85, 0x68, 0x9e, 0xcd, 0xcf, 0x09, 0x98,
        0x7e, 0xa5,
    ],
    [
        0x39, 0x67, 0xd4, 0xf9, 0x2f, 0xde, 0x68, 0xcc, 0xfb, 0x16, 0x26, 0xa9, 0x37, 0xd9, 0x0b,
        0xd1, 0x7e, 0xc1, 0x65, 0x88, 0x9b, 0x28, 0xba, 0x7c, 0x7a, 0xc1, 0x22, 0x87, 0x60, 0xea,
        0x53, 0x34,
    ],
];

type Fs = BreenFs<outstanding_grants::NoWait>;

fn mounted(id: usize) -> (Arc<Fs>, Arc<RecordingDevice>) {
    let image = incremental_files_view::populated_image(80, 1, 16_384);
    let disk = Arc::new(RecordingDevice::new(image).unwrap());
    let fs = BreenFs::mount_writable(
        disk.clone(),
        Arc::new(BufferCache::new(outstanding_grants::NoWait)),
        id,
        1,
    ).unwrap();
    (fs, disk)
}

fn name(index: usize) -> String {
    alloc::format!("child-{index:03}-{}", "q".repeat(index % 37))
}

fn grow(fs: &Fs) {
    let attrs = InodeAttrs { mode: 0o777, uid: 0, gid: 0 };
    for i in 0..120 {
        let target = [b't'; 351];
        fs.create(2, name(i).as_bytes(), NewNode::Symlink {
            attrs, target: &target[..43 + i % 309],
        }).unwrap();
    }
}

fn shrink(fs: &Fs) {
    for i in 0..96 {
        fs.remove_entry(2, name(i).as_bytes(), false, |_, _, _| Ok(())).unwrap();
    }
}

fn publish(fs: &Fs, generation: u64) {
    assert_eq!(fs.inner.state.lock().durable.generation, generation - 1);
    assert!(fs.commit_generation_up_to(0, generation, true).unwrap());
    assert_eq!(fs.inner.state.lock().durable.generation, generation);
}

fn recovered(image: Vec<u8>, generation: u64, id: usize) {
    let disk = Arc::new(incremental_files_view::Disk(Mutex::new(image)));
    let fs = BreenFs::mount(
        disk, Arc::new(BufferCache::new(outstanding_grants::NoWait)), id, 1,
    ).unwrap();
    assert_eq!(fs.inner.state.lock().durable.generation, generation);
    for i in 0..120 {
        let found = fs.lookup(2, name(i).as_bytes());
        if generation == 1 || (generation == 3 && i < 96) {
            assert_eq!(found, Err(Errno(ENOENT)), "unexpected child {i}");
        } else {
            let inode = fs.getattr(found.unwrap()).unwrap();
            assert_eq!(inode.size, (43 + i % 309) as u64);
        }
    }
    assert!(fs.lookup(2, b"file-0000").is_ok());
}

#[test]
fn leaf_edits_recover_across_publication_cuts() {
    let (fs, disk) = mounted(2_183_002);
    for generation in 2..=3 {
        if generation == 2 { grow(&fs); } else { shrink(&fs); }
        let cuts = Rc::new(RefCell::new(Vec::new()));
        let record = cuts.clone();
        let device = disk.clone();
        context::observer(Some(Box::new(move |event| {
            if let Event::Phase { op: "commit", phase, begin: false } = event {
                if matches!(phase, "prepare-files" | "device-flush") {
                    record.borrow_mut().push((phase, device.durable_image()));
                }
            }
        })));
        publish(&fs, generation);
        context::observer(None);
        let observed = cuts.take();
        assert_eq!(
            observed.iter().map(|(phase, _)| *phase).collect::<Vec<_>>(),
            ["prepare-files", "device-flush", "device-flush"],
        );
        for (index, (_, image)) in observed.into_iter().enumerate() {
            let durable = if index == 2 { generation } else { generation - 1 };
            recovered(image, durable, 2_183_010 + 3 * generation as usize + index);
        }
    }
}

#[test]
fn leaf_edit_publications_match_main_bytes() {
    let (fs, disk) = mounted(2_183_003);

    fs.xattr(2, Xattr::Set {
        name: b"user.occupancy", value: b"initial", mode: XattrSet::Upsert,
    }).unwrap();
    for (generation, expected) in (2..=3).zip(MAIN_IMAGE_SHA256) {
        // Replace the value before admitting the generation's namespace edits,
        // which can consume the free-space grant available to a later xattr.
        let payload = [generation as u8; 86];
        let length = if generation == 2 { payload.len() } else { 29 };
        fs.xattr(2, Xattr::Set {
            name: b"user.occupancy", value: &payload[..length], mode: XattrSet::Replace,
        }).unwrap();
        if generation == 2 { grow(&fs); } else { shrink(&fs); }
        publish(&fs, generation);

        let image = disk.durable_image();
        assert_eq!(sha256::sha256(&image), expected, "generation {generation} differs from main");
        recovered(image, generation, 2_183_030 + generation as usize);
    }
}
