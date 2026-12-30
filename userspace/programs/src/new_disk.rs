//! What a person does with a new disk, by the programs that they have for it. A loop device is the disk.
use super::storage_needs::{blkpg, ioctl, size_of_node, BLKPG_ADD_PARTITION, BLKPG_DEL_PARTITION, BLKPG_RESIZE_PARTITION};
use breenix_suite::suite::{check, CaseResult};
use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::Command;

const O_EXCL: i32 = 0o200;
/// blockdev(8) --rereadpt.
const BLKRRPART: u64 = 0x125f;
const EBUSY: i32 = 16;
const MIB: u64 = 1 << 20;

struct Disk {
    folder: PathBuf,
    device: String,
}

/// What `line` prints on both outputs, and whether it succeeded.
fn run(line: &str) -> Result<(bool, String), String> {
    let mut words = line.split(' ');
    let program = words.next().unwrap_or_default();
    let output = Command::new(program).args(words).output().map_err(|e| format!("{program}: {e}"))?;
    let text = [output.stdout, output.stderr].concat();
    Ok((output.status.success(), String::from_utf8_lossy(&text).into_owned()))
}

fn works(line: &str) -> Result<String, String> {
    match run(line)? {
        (true, text) => Ok(text),
        (false, text) => Err(format!("{line}: {text:?}")),
    }
}

impl Disk {
    fn new(name: &str) -> Result<Self, String> {
        let folder = PathBuf::from(format!("/tmp/filesystem-{name}-{}", std::process::id()));
        fs::create_dir_all(folder.join("mount")).map_err(|e| e.to_string())?;
        let mut disk = Self { folder, device: String::new() };
        let file = disk.path("disk");
        fs::File::create(&file).and_then(|file| file.set_len(128 << 20)).map_err(|e| e.to_string())?;
        disk.device = works(&format!("losetup --find --show {file}"))?.trim().to_owned();
        Ok(disk)
    }

    fn path(&self, name: &str) -> String {
        format!("{}/{name}", self.folder.display())
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let _ = run(&format!("umount {}", self.path("mount")));
        if !self.device.is_empty() {
            let _ = run(&format!("losetup -d {}", self.device));
        }
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// Make a BreenFS, find it by its name, write to it, and read that after another mount.
pub fn breenfs_made_here() -> CaseResult {
    let disk = Disk::new("new-breenfs")?;
    let (device, mount, uuid) = (&disk.device, disk.path("mount"), "5a1f9d0c-3c6b-4f0e-9d55-0f2f6a7f1b01");
    works(&format!("mkfs.breenfs -L new-disk -U {uuid} {device}"))?;
    let found = works(&format!("blkid {device}"))?;
    check(["LABEL=\"new-disk\"", "TYPE=\"breenfs\"", uuid].iter().all(|word| found.contains(word)), &found)?;
    works(&format!("mount LABEL=new-disk {mount}"))?;
    let (went, said) = run(&format!("mkfs.breenfs -f {device}"))?;
    check(!went && said.contains("mounted"), &format!("a mounted disk was not refused: {said:?}"))?;
    let file = format!("{mount}/letter");
    fs::write(&file, "kept").map_err(|e| e.to_string())?;
    works(&format!("umount {mount}"))?;
    works(&format!("fsck.breenfs {device}"))?;
    // One program has the disk from before it looks at it until it is done.
    let first = fs::OpenOptions::new().read(true).write(true).custom_flags(O_EXCL).open(device).map_err(|e| e.to_string())?;
    let (went, said) = run(&format!("mkfs.breenfs -f {device}"))?;
    drop(first);
    check(!went && said.contains("in use"), &format!("a second one had the disk too: {said:?}"))?;
    let (went, said) = run(&format!("mkfs.breenfs {device}"))?;
    check(!went && said.contains("breenfs"), &format!("a file system was replaced unasked: {said:?}"))?;
    works(&format!("mount UUID={uuid} {mount}"))?;
    let kept = fs::read_to_string(&file).map_err(|e| e.to_string())?;
    check(kept == "kept", &format!("the file has {kept:?}"))
}

/// A disk of ext4 as mkfs.ext4 makes it is written, filled to its end, and whole after that.
pub fn ext4_made_here() -> CaseResult {
    let disk = Disk::new("made-ext4")?;
    let (device, mount) = (&disk.device, disk.path("mount"));
    let error = |what: &str| { let what = what.to_owned(); move |e: std::io::Error| format!("{what}: {e}") };
    works(&format!("mkfs.ext4 -q {device}"))?;
    let said = works(&format!("mount {device} {mount}"))?;
    check(!said.contains("read-only"), &format!("mount said {said:?}"))?;
    fs::create_dir(format!("{mount}/folder")).map_err(error("mkdir"))?;
    for index in 0..300 {
        fs::write(format!("{mount}/folder/{index}"), vec![index as u8; index * 20]).map_err(error("write a small file"))?;
    }
    let large = fs::File::create(format!("{mount}/large")).map_err(error("make a large file"))?;
    let (mut end, part) = (0, vec![7; 1 << 20]);
    let full = loop {
        match large.write_at(&part, end) {
            Ok(count) => end += count as u64,
            Err(e) => break e.raw_os_error(),
        }
    };
    check(full == Some(28) && end > 100 * MIB, &format!("{end} bytes were written, and then {full:?}"))?;
    large.sync_all().map_err(error("fsync"))?;
    drop(large);
    let clean = || -> CaseResult {
        works(&format!("umount {mount}"))?;
        works(&format!("e2fsck -fn {device}"))?;
        works(&format!("mount {device} {mount}"))?;
        Ok(())
    };
    clean()?;
    check(fs::metadata(format!("{mount}/large")).map_err(error("stat"))?.len() == end, "the large file has another length")?;
    fs::remove_file(format!("{mount}/large")).map_err(error("remove the large file"))?;
    for index in (0..300).step_by(2) {
        fs::remove_file(format!("{mount}/folder/{index}")).map_err(error("remove a small file"))?;
    }
    fs::write(format!("{mount}/again"), vec![8; 9 << 20]).map_err(error("write once more"))?;
    clean()?;
    for index in (1..300).step_by(2) {
        let bytes = fs::read(format!("{mount}/folder/{index}")).map_err(error("read a small file"))?;
        check(bytes == vec![index as u8; index * 20], &format!("file {index} has other bytes"))?;
    }
    let bytes = fs::read(format!("{mount}/again")).map_err(error("read"))?;
    check(bytes == vec![8; 9 << 20], "the last file has other bytes")
}

/// A person deletes a file as their disk is full, and goes on at once.
pub fn ext4_room_of_deleted() -> CaseResult {
    const PART: usize = 256 << 10;
    let disk = Disk::new("full-ext4")?;
    let (device, mount) = (&disk.device, disk.path("mount"));
    works(&format!("mkfs.ext4 -q {device}"))?;
    works(&format!("mount {device} {mount}"))?;
    let make = |name: &str| fs::File::create(format!("{mount}/{name}")).map_err(|e| format!("make {name}: {e}"));
    // Until the disk is full, or has `most` bytes of it.
    let fill = |name: &str, most: u64| -> CaseResult {
        let (file, part, mut end) = (make(name)?, vec![7; 1 << 20], 0);
        while end < most {
            match file.write_at(&part, end) {
                Ok(count) => end += count as u64,
                Err(e) => return check(e.raw_os_error() == Some(28), &format!("{name} at {end}: {e}")),
            }
        }
        file.sync_all().map_err(|e| format!("fsync {name}: {e}"))?;
        Ok(())
    };
    let open = make("open")?;
    fill("large", 100 * MIB)?;
    for round in 0..10 {
        fill("rest", u64::MAX)?;
        works("sync")?;
        fs::remove_file(format!("{mount}/rest")).map_err(|e| format!("round {round}, remove: {e}"))?;
        let write = || open.write_all_at(&vec![round as u8; PART], (round * PART) as u64).map_err(|e| format!("round {round}, write: {e}"));
        let mkdir = || fs::create_dir(format!("{mount}/folder {round}")).map_err(|e| format!("round {round}, mkdir: {e}"));
        if round % 2 == 0 { write()?; mkdir()? } else { mkdir()?; write()? }
    }
    drop(open);
    works(&format!("umount {mount}"))?;
    works(&format!("e2fsck -fn {device}"))?;
    Ok(())
}

/// An ext4 that the system does not write becomes read-only, and mount says it.
pub fn ext4_told_read_only() -> CaseResult {
    let disk = Disk::new("new-ext4")?;
    let mount = disk.path("mount");
    works(&format!("mkfs.ext4 -q -O mmp {}", disk.device))?;
    let said = works(&format!("mount -o rw {} {mount}", disk.device))?;
    check(["source write-protected, mounted read-only", "mmp", "mkfs.breenfs"].iter().all(|word| said.contains(word)),
        &format!("mount said {said:?}"))?;
    let refused = fs::write(format!("{mount}/letter"), "").map_err(|e| e.raw_os_error());
    check(refused == Err(Some(30)), &format!("a write gave {refused:?}"))
}

/// Records of a partition table at `at`: a type, a start from there, and a size, in MiB.
fn write_records(disk: &fs::File, at: u64, records: &[(u8, u64, u64)]) -> Result<(), String> {
    let mut sector = [0u8; 512];
    for (record, &(kind, first, size)) in sector[446..510].chunks_exact_mut(16).zip(records) {
        record[4] = kind;
        record[8..12].copy_from_slice(&((first * MIB / 512) as u32).to_le_bytes());
        record[12..].copy_from_slice(&((size * MIB / 512) as u32).to_le_bytes());
    }
    sector[510..].copy_from_slice(&[0x55, 0xaa]);
    disk.write_all_at(&sector, at * MIB).map_err(|e| format!("write the table at {at} MiB: {e}"))
}

/// A person makes room on the disk of a mounted partition, and uses it without a restart.
pub fn partition_beside_a_mounted_one() -> CaseResult {
    let disk = Disk::new("disk-in-use")?;
    let (device, mount) = (&disk.device, disk.path("mount"));
    let error = |what: &str| { let what = what.to_owned(); move |e: std::io::Error| format!("{what}: {e}") };
    let open = |flags| fs::OpenOptions::new().read(true).write(true).custom_flags(flags).open(device);
    let whole = open(0).map_err(error("open the disk"))?;
    // Partition 1 from 1 to 17 MiB, and an extended one from 64 MiB with one logical in it.
    write_records(&whole, 0, &[(0x83, 1, 16), (5, 64, 32)])?;
    write_records(&whole, 64, &[(0x83, 1, 8)])?;
    drop(whole);
    works(&format!("losetup -d {device}"))?;
    works(&format!("losetup --partscan {device} {}", disk.path("disk")))?;
    let first = format!("{device}p1");
    check(size_of_node(&format!("{device}p5"))? == 8 * MIB, "the logical partition's size")?;
    works(&format!("mkfs.ext2 -q {first}"))?;
    works(&format!("mount {first} {mount}"))?;
    fs::write(format!("{mount}/letter"), "kept").map_err(error("write a file"))?;

    let whole = open(0).map_err(error("open the disk of a mounted partition"))?;
    check(open(O_EXCL).is_err_and(|e| e.raw_os_error() == Some(EBUSY)), "the disk opened with O_EXCL")?;
    let busy = |at: u64, len: usize| -> CaseResult {
        let mut before = vec![0; len];
        whole.read_exact_at(&mut before, at).map_err(error("read the disk"))?;
        let other: Vec<u8> = before.iter().map(|byte| !byte).collect();
        let refused = whole.write_at(&other, at).map_err(|e| e.raw_os_error());
        check(refused == Err(Some(EBUSY)), &format!("{len} bytes at {at}: {refused:?}"))?;
        let mut after = vec![0; len];
        whole.read_exact_at(&mut after, at).map_err(error("read the disk"))?;
        check(before == after, &format!("the refused {len} bytes at {at} changed the disk"))
    };
    // The first and the last byte of the mounted one, and writes that begin before it.
    for (at, len) in [(MIB, 1), (17 * MIB - 1, 1), (MIB - 512, 1024), (MIB - 1, 2), (17 * MIB - 1, 4096)] {
        busy(at, len)?;
    }
    let raw = whole.as_raw_fd();
    let is_busy = |what: &str, got: i64| check(got == -i64::from(EBUSY), &format!("{what} gave {got}"));
    is_busy("BLKRRPART", ioctl(raw, BLKRRPART, 0))?;
    is_busy("a delete of the mounted one", blkpg(raw, BLKPG_DEL_PARTITION, 1, 0, 0))?;
    is_busy("a shorter mounted one", blkpg(raw, BLKPG_RESIZE_PARTITION, 1, MIB, 15 * MIB))?;

    // The mounted one is made longer, and another comes behind it.
    write_records(&whole, 0, &[(0x83, 1, 24), (5, 64, 32), (0x83, 32, 16)])?;
    check(blkpg(raw, BLKPG_RESIZE_PARTITION, 1, MIB, 24 * MIB) == 0, "the mounted one does not grow")?;
    check(size_of_node(&first)? == 24 * MIB, "the grown partition's size")?;
    busy(24 * MIB, 512)?;
    let third = format!("{device}p3");
    check(blkpg(raw, BLKPG_ADD_PARTITION, 3, 32 * MIB, 16 * MIB) == 0, "no partition beside the mounted one")?;

    // What is written through the disk is in the partition, and the other way around.
    let part = fs::OpenOptions::new().read(true).write(true).open(&third).map_err(error("open the new partition"))?;
    let mut found = [0; 9];
    whole.write_all_at(b"by a disk", 32 * MIB + 700).map_err(error("write to a free partition"))?;
    part.read_exact_at(&mut found, 700).map_err(error("read the new partition"))?;
    check(&found == b"by a disk", "the partition does not show the disk's write")?;
    part.write_all_at(b"by itself", 700).map_err(error("write to the new partition"))?;
    whole.read_exact_at(&mut found, 32 * MIB + 700).map_err(error("read the disk"))?;
    check(&found == b"by itself", "the disk does not show the partition's write")?;
    drop(part);

    works(&format!("mkfs.ext2 -q {third}"))?;
    let second = disk.path("second");
    fs::create_dir(&second).map_err(error("mkdir"))?;
    works(&format!("mount {third} {second}"))?;
    let written = fs::write(format!("{second}/letter"), "new").map_err(error("write to the new file system"));
    let refused = busy(40 * MIB, 512);
    works(&format!("umount {second}"))?;
    written?;
    refused?;
    let kept = fs::read_to_string(format!("{mount}/letter")).map_err(error("read the file"))?;
    check(kept == "kept", &format!("the file has {kept:?}"))?;

    works(&format!("umount {mount}"))?;
    drop(whole);
    works(&format!("e2fsck -fn {first}"))?;
    // It is longer for the file system too once that is made so.
    works(&format!("resize2fs {first}"))?;
    works(&format!("mount {first} {mount}"))?;
    let kept = fs::read_to_string(format!("{mount}/letter")).map_err(error("read the file"))?;
    check(kept == "kept", &format!("after it was made longer, the file has {kept:?}"))
}
