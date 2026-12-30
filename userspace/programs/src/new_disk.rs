//! What a person does with a new disk, by the programs that they have for it. A loop device is the disk.
use breenix_suite::suite::{check, CaseResult};
use std::fs;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::Command;

const O_EXCL: i32 = 0o200;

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
    // Another device with the same bytes is no way around that.
    let other = works(&format!("losetup --find --show {}", disk.path("disk")))?.trim().to_owned();
    let refused = run(&format!("mkfs.breenfs -f {other}"));
    let gone = works(&format!("losetup -d {other}"));
    let (went, said) = refused?;
    check(!went && said.contains("busy"), &format!("a disk mounted through {device} was not refused: {said:?}"))?;
    gone?;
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

/// An ext4 that the system does not write becomes read-only, and mount says it.
pub fn ext4_told_read_only() -> CaseResult {
    let disk = Disk::new("new-ext4")?;
    let mount = disk.path("mount");
    works(&format!("mkfs.ext4 -q {}", disk.device))?;
    let said = works(&format!("mount -o rw {} {mount}", disk.device))?;
    check(["source write-protected, mounted read-only", "extent", "mkfs.breenfs"].iter().all(|word| said.contains(word)),
        &format!("mount said {said:?}"))?;
    let refused = fs::write(format!("{mount}/letter"), "").map_err(|e| e.raw_os_error());
    check(refused == Err(Some(30)), &format!("a write gave {refused:?}"))
}
