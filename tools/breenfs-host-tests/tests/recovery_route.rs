//! Ledger line 819. A write grows SPACE before a 441-edge snapshot deletion.
use breenfs_host_tests::{
    block::{BlockDevice, BlockError},
    btree::{self, NodeStore},
    commit::{Committer, DeviceStore},
    format::{self, InternalEntry, NodeHeader, Root, Superblock, Time, BLOCK_SIZE},
    ops::{self, Files},
    recover, space,
    txn::Transaction,
};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    os::unix::fs::FileExt,
    path::PathBuf,
    process::Command,
};

struct SparseDisk {
    file: File,
    path: PathBuf,
}

impl Drop for SparseDisk {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl BlockDevice for SparseDisk {
    fn block_size(&self) -> usize {
        BLOCK_SIZE
    }

    fn num_blocks(&self) -> u64 {
        self.file.metadata().unwrap().len() / BLOCK_SIZE as u64
    }

    fn read_block(&self, block: u64, out: &mut [u8]) -> Result<(), BlockError> {
        self.file
            .read_exact_at(out, block * BLOCK_SIZE as u64)
            .map_err(|_| BlockError::IoError)
    }

    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.file
            .write_all_at(bytes, block * BLOCK_SIZE as u64)
            .map_err(|_| BlockError::IoError)
    }

    fn flush(&self) -> Result<(), BlockError> {
        self.file.sync_data().map_err(|_| BlockError::IoError)
    }
}

fn child_counts(disk: &SparseDisk, sb: &Superblock, children: &[u64]) -> Vec<u32> {
    let store = DeviceStore(disk);
    children
        .iter()
        .map(|&child| {
            space::reference(&store, sb.space_root, child, 4)
                .unwrap()
                .map_or(0, |reference| reference.refcount)
        })
        .collect()
}

#[test]
fn space_growing_write_keeps_snapshot_deletion_bounded() {
    let path =
        std::env::temp_dir().join(format!("breenfs-space-growth-{}.raw", std::process::id()));
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    let disk = SparseDisk { file, path };
    let fixture = Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/shared_space_growth.py"
        ))
        .arg(&disk.path)
        .output()
        .unwrap();
    assert!(fixture.status.success(), "{fixture:?}");

    let store = DeviceStore(&disk);
    let initial = recover::recover(&disk, false).unwrap();
    assert_eq!(initial.space_root.level, 1);
    let key = ops::key(0xffff_ffff_ffff_ff10, format::ROOT, 2);
    let root = Root::decode(
        &btree::search(&store, initial.space_root, key)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let bytes = store.get(root.root.addr).unwrap();
    let header = NodeHeader::decode(&bytes).unwrap();
    assert_eq!((header.level, header.nitems), (1, 441));
    let children: Vec<_> = bytes[48..48 + 37 * usize::from(header.nitems)]
        .chunks_exact(37)
        .map(|entry| InternalEntry::decode(entry).unwrap().child_addr)
        .collect();

    let mut files = Files::new(DeviceStore(&disk), &initial, 1, true).unwrap();
    let data = [42; BLOCK_SIZE];
    let offset = 16_031_744;
    assert_eq!(
        files
            .write(&disk, 18, offset, &data, Time::default())
            .unwrap(),
        data.len()
    );
    let mut committer = Committer::new(initial);
    let grown = files.fsync(&disk, &mut committer).unwrap();
    assert_eq!(grown.space_root.level, 2);
    let mut files = Files::new(DeviceStore(&disk), &grown, 1, true).unwrap();
    let mut read = [0; BLOCK_SIZE];
    assert_eq!(
        files.read(&disk, 18, offset, &mut read).unwrap(),
        BLOCK_SIZE
    );
    assert_eq!(read, data);

    files.delete_root(b"dense").unwrap();
    let mut cut = files.fsync(&disk, &mut committer).unwrap();
    assert!(btree::search(&store, cut.space_root, key)
        .unwrap()
        .is_none());
    assert!(space::dead_nodes(&store, cut.space_root)
        .unwrap()
        .contains(&root.root.addr));

    let mut counts = child_counts(&disk, &cut, &children);
    let mut released = 0;
    for _ in 0..441_usize.div_ceil(16) {
        cut = recover::recover(&disk, false).unwrap();
        let mut txn =
            Transaction::new_recovery(DeviceStore(&disk), cut.space_root, cut.generation + 1)
                .unwrap();
        txn.begin_recovery(cut.global_reserve / 4).unwrap();
        assert!(txn.reap_step().unwrap().is_some());
        cut = committer.commit(&disk, &mut txn, &BTreeMap::new()).unwrap();
        let next = child_counts(&disk, &cut, &children);
        let delta: usize = counts
            .iter()
            .zip(&next)
            .map(|(&before, &after)| usize::try_from(before.checked_sub(after).unwrap()).unwrap())
            .sum();
        assert!(
            (1..=16).contains(&delta),
            "reap released {delta} of 441 edges in one step"
        );
        released += delta;
        counts = next;
    }
    assert_eq!(released, 441);
    assert!(!space::dead_nodes(&store, cut.space_root)
        .unwrap()
        .contains(&root.root.addr));
    let checked = Command::new(env!("CARGO_BIN_FILE_BREENFS_breenfs-check"))
        .arg("--full")
        .arg(&disk.path)
        .output()
        .unwrap();
    assert!(matches!(checked.status.code(), Some(0 | 1)), "{checked:?}");
    assert!(checked.stderr.is_empty(), "{checked:?}");
    assert!(String::from_utf8(checked.stdout)
        .unwrap()
        .lines()
        .all(|line| line.starts_with("warning ")));
}
