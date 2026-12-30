//! What is on a disk is replaced only when that was asked for, and what replaces it is whole.
use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};

const SIZE: u64 = 64 << 20;

/// An image file with an ext2's magic number, and a GPT at its end.
fn disk(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("mkfs-breenfs-{name}-{}", std::process::id()));
    let file = File::create(&path).unwrap();
    file.set_len(SIZE).unwrap();
    file.write_all_at(&[0x53, 0xef], 1080).unwrap();
    file.write_all_at(b"EFI PART", SIZE - 512).unwrap();
    path
}
fn mkfs(args: &[&str], disk: &Path) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_mkfs-breenfs"));
    command.args(args).arg(disk).stdin(Stdio::null()).output().unwrap()
}
fn fsck(disk: &Path) -> ExitCode {
    fsck_breenfs::main(["fsck.breenfs", "-f", disk.to_str().unwrap()].map(Into::into).into_iter())
}
fn found(disk: &Path) -> Vec<(&'static str, Vec<u8>, String)> {
    let all = bu_probe::probe(&mut File::open(disk).unwrap()).unwrap();
    let mut all: Vec<_> = all.into_iter().map(|s| (s.kind, s.label, s.uuid)).collect();
    all.dedup(); // A superblock is on the disk twice.
    all
}

#[test]
fn only_force_replaces_what_is_there_and_leaves_nothing_of_it() {
    let disk = disk("force");
    let before = fs::read(&disk).unwrap();
    for (args, reason) in [
        (&["-n"][..], ""),
        (&[], "-f replaces it"),
        (&["-f", "-U", "1234"], "no UUID"),
        (&["-f", "-L", &"x".repeat(65)], "64 fit"),
    ] {
        let output = mkfs(args, &disk);
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains(reason), "{args:?}: {error}");
        assert_eq!(output.status.success(), reason.is_empty(), "{args:?}: {error}");
        assert!(fs::read(&disk).unwrap() == before, "{args:?} wrote to the disk");
    }

    // An older BreenFS must not come back either.
    let uuid = "12345678-1234-1234-1234-123456789001";
    assert!(mkfs(&["-f", "-L", "old"], &disk).status.success());
    let output = mkfs(&["-f", "-L", "photos", "-U", uuid], &disk);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(found(&disk), [("breenfs", b"photos".to_vec(), uuid.to_string())]);
    assert_eq!(format!("{:?}", fsck(&disk)), format!("{:?}", ExitCode::SUCCESS));

    // Without a superblock there is nothing to check.
    let file = File::options().write(true).open(&disk).unwrap();
    for block in 16..20 {
        file.write_all_at(&[0xff; 64], block * 4096 + 100).unwrap();
    }
    for block in SIZE / 4096 - 4..SIZE / 4096 {
        file.write_all_at(&[0xff; 64], block * 4096 + 100).unwrap();
    }
    assert_eq!(format!("{:?}", fsck(&disk)), format!("{:?}", ExitCode::from(8)));
    fs::remove_file(disk).unwrap();
}

#[test]
fn a_disk_that_is_too_small_is_refused() {
    let disk = disk("small");
    File::options().write(true).open(&disk).unwrap().set_len(SIZE - 4096).unwrap();
    let output = mkfs(&["-f"], &disk);
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr).unwrap().contains("at least 64 MiB"));
    fs::remove_file(disk).unwrap();
}
