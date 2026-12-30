//! A disk is clean only when a mount gives the newest state that was written to it.
use breenfs::block::BlockDevice;
use breenfs::format::{Inode, Superblock, Time, BLOCK_SIZE};
use breenfs::journal::{encode_entry, Cursor, Writer};
use breenfs::journal_apply::{self, Record};
use breenfs::{populate::ImageRuns, recover, volume::Volume};
use std::fs::{self, File};
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

#[path = "../../../../tools/breenfs/src/image_device.rs"]
mod image_device;
use image_device::ImageDevice;
#[allow(dead_code)]
#[path = "../src/newest.rs"]
mod newest;
#[allow(dead_code)]
#[path = "../../../../tools/breenfs/src/recovery_space.rs"]
mod recovery_space;

const BLOCKS: u64 = 16384;
const ROOT_FOLDER: u64 = 2;
const FIRST_FILE: u64 = 16;
const TIME: Time = Time { seconds: 1, nanos: 0 };

/// Write an entry of the journal as an fsync does: a new file, with its data after the entry.
fn append(device: &ImageDevice, chosen: &Superblock, at: Cursor, name: &[u8], ino: u64) -> Cursor {
    let data = [name[0]; BLOCK_SIZE];
    let mut payload = Vec::new();
    let mut writer = Writer::new(&mut payload);
    let inode = Inode { mode: 0o100644, ..Inode::default() };
    Record::Create { dir: ROOT_FOLDER, name, inode, target: None, at: TIME, ino }.encode(&mut writer);
    let (len, crc) = (BLOCK_SIZE as u32, breenfs::crc32c::checksum(&data));
    Record::DataRef { ino, offset: 0, mtime: TIME, ctime: TIME, len, block: 0, crc }.encode(&mut writer);
    let entry = encode_entry(chosen.fs_uuid, at.record, at.seq, 1, (2, 1), &payload, 1).unwrap();
    assert_eq!(entry.len(), BLOCK_SIZE);
    device.write_block(chosen.journal_start + at.head, &entry).unwrap();
    device.write_block(chosen.journal_start + at.head + 1, &data).unwrap();
    Cursor { head: at.head + 2, seq: at.seq + 1, record: at.record + 1 }
}

/// A file system without files.
fn made(disk: &Path) -> ImageDevice {
    let file = File::options().read(true).write(true).create(true).truncate(true).open(disk).unwrap();
    file.set_len(BLOCKS * BLOCK_SIZE as u64).unwrap();
    let device = ImageDevice { file: Mutex::new(file), blocks: BLOCKS, written: Mutex::new(None) };
    let volume = Volume {
        blocks: BLOCKS,
        uuid: [7; 16],
        hash_key: [9; 16],
        label: [0; 64],
        time: TIME,
        writer: b"test",
        journal: true,
        used: false,
    };
    let mut open = volume.begin(&device).unwrap();
    ImageRuns::new(&device).commit(open.files, &mut open.committer).unwrap();
    device
}

#[test]
fn no_byte_of_the_last_entry_changes_unseen() {
    let disk = std::env::temp_dir().join(format!("fsck-breenfs-bytes-{}", std::process::id()));
    let device = made(&disk);
    let first = recover::recover(&device, false).unwrap();
    let journal = first.journal().unwrap();
    let start = Cursor { head: journal.head, seq: journal.seq, record: journal.record };
    let next = append(&device, &first, start, b"a", FIRST_FILE);
    let clean = || matches!(newest::look(&disk), newest::Newest::Mounted);
    let mut whole = [0; BLOCK_SIZE];
    // The only entry, and one after another, where the scan asks for more of the header.
    for (block, bytes) in [(journal.start, BLOCK_SIZE), (journal.start + next.head, 72)] {
        if block != journal.start {
            append(&device, &first, next, b"b", FIRST_FILE + 1);
        }
        assert!(clean());
        device.read_block(block, &mut whole).unwrap();
        let seen: Vec<_> = (0..bytes)
            .filter(|&at| {
                let mut bytes = whole;
                bytes[at] ^= 1;
                device.write_block(block, &bytes).unwrap();
                clean()
            })
            .collect();
        assert_eq!(seen, [], "clean with another byte there");
        device.write_block(block, &whole).unwrap();
    }
    // What an earlier round of the journal left there is whole, and so is what is no entry.
    let old = encode_entry(first.fs_uuid, start.record, 0, 1, (0, 0), &[], 0).unwrap();
    for bytes in [&old[..], &[7; BLOCK_SIZE]] {
        device.write_block(journal.start + next.head + 2, bytes).unwrap();
        assert!(clean());
    }
    fs::remove_file(disk).unwrap();
}

#[test]
fn what_a_mount_leaves_out_is_not_clean() {
    let disk = std::env::temp_dir().join(format!("fsck-breenfs-newest-{}", std::process::id()));
    let device = made(&disk);
    let check = |status: i32, sentence: &str| {
        for full in [&[][..], &["-f"]] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_fsck-breenfs"));
            let output = command.args(full).arg(&disk).output().unwrap();
            let said = String::from_utf8(output.stdout).unwrap();
            assert_eq!(output.status.code(), Some(status), "{sentence}: {said}");
            assert!(said.contains(sentence), "{sentence}: {said}");
        }
    };
    let damaged = |block: u64, sentence: &str| {
        let mut whole = [0; BLOCK_SIZE];
        device.read_block(block, &mut whole).unwrap();
        let mut bytes = whole;
        bytes[200] ^= 1;
        device.write_block(block, &bytes).unwrap();
        check(4, sentence);
        device.write_block(block, &whole).unwrap();
    };

    let first = recover::recover(&device, false).unwrap();
    let journal = first.journal().unwrap();
    let start = Cursor { head: journal.head, seq: journal.seq, record: journal.record };
    let next = append(&device, &first, start, b"a", FIRST_FILE);
    check(0, ": clean");
    damaged(journal.start, "the last of the journal, is not whole");
    damaged(journal.start + 1, "the last of the journal, has not all of its data");
    append(&device, &first, next, b"b", FIRST_FILE + 1);
    check(0, ": clean");
    damaged(journal.start, "is damaged: a mount leaves it out, and what follows it");
    damaged(journal.start + 1, "is damaged: a mount leaves it out, and what follows it");

    // A mount makes the second generation from the journal.
    let (second, _) = journal_apply::replay(&device, first.clone()).unwrap();
    assert!(second.generation > first.generation);
    check(0, ": clean");
    damaged(second.space_root.addr, &format!("generation {} is the newest and is damaged", second.generation));
    check(0, ": clean");
    fs::remove_file(disk).unwrap();
}
