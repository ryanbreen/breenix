//! Disk and partition node cases for the users suite. They only read: they run
//! on machines whose disks hold real data. `disk_write_test.rs` writes, to a
//! disk the ARM64 launcher marks for it.
use super::{
    as_user, close, ok, open, refused, sc, stat, try_open, want, Checked, A, EACCES, EPERM, O_CLOEXEC, O_EXCL, O_RDONLY,
    O_RDWR, O_WRONLY,
};
use breenix_suite::suite::CaseResult;
use libbreenix::syscall::nr;
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};

const EBUSY: i64 = 16;
const EINVAL: i64 = 22;
const S_IFBLK: u32 = 0o060000;

/// The ioctl numbers: ioctl_list(2) and blockdev(8).
const BLKROSET: u64 = 0x125d;
const BLKRRPART: u64 = 0x125f;
const BLKSSZGET: u64 = 0x1268;
const BLKGETSIZE64: u64 = 0x8008_1272;

const SEEK_SET: u64 = 0;
const SEEK_END: u64 = 2;

struct Line {
    major: u64,
    minor: u64,
    blocks: u64,
    name: String,
}

impl Line {
    fn path(&self) -> String {
        format!("/dev/{}", self.name)
    }

    /// A partition's name is its disk's, `p`, and its number.
    fn is_partition(&self) -> bool {
        self.name.trim_start_matches("disk").contains('p')
    }
}

/// `/proc/partitions` in the form proc(5) shows, which lsblk and blkid read.
fn partitions() -> Result<Vec<Line>, String> {
    let text = fs::read_to_string("/proc/partitions").map_err(|e| format!("reading /proc/partitions: {e}"))?;
    let rows = text.strip_prefix("major minor  #blocks  name\n\n").ok_or(format!("/proc/partitions heading: {text}"))?;
    let lines: Option<Vec<Line>> = rows.lines().map(|row| {
        let fields: Vec<&str> = row.split_whitespace().collect();
        let [major, minor, blocks, name] = fields[..] else { return None };
        Some(Line { major: major.parse().ok()?, minor: minor.parse().ok()?, blocks: blocks.parse().ok()?, name: name.into() })
    }).collect();
    let lines = lines.ok_or(format!("/proc/partitions rows: {text}"))?;
    want(!lines.is_empty(), "/proc/partitions lists no disk")?;
    Ok(lines)
}

/// An open descriptor, closed when the check ends however it ends.
struct Node(i64);

impl Node {
    fn open(path: &str, flags: u64) -> Result<Self, String> {
        ok(&format!("open {path}"), open(path, flags | O_CLOEXEC, 0)).map(Self)
    }

    fn ioctl(&self, request: u64, arg: u64) -> i64 {
        sc(nr::IOCTL, &[self.0 as u64, request, arg])
    }

    fn size(&self) -> Result<u64, String> {
        let mut size = 0u64;
        ok("BLKGETSIZE64", self.ioctl(BLKGETSIZE64, &mut size as *mut u64 as u64))?;
        Ok(size)
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> i64 {
        sc(nr::PREAD64, &[self.0 as u64, buf.as_mut_ptr() as u64, buf.len() as u64, offset])
    }

    fn seek(&self, offset: u64, whence: u64) -> i64 {
        sc(nr::LSEEK, &[self.0 as u64, offset, whence])
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        close(self.0);
    }
}

pub(super) fn nodes() -> CaseResult {
    let lines = partitions()?;
    let listed: BTreeSet<String> = lines.iter().map(|line| line.name.clone()).collect();
    let mut present = BTreeSet::new();
    let listing = |e: std::io::Error| format!("listing /dev: {e}");
    for entry in fs::read_dir("/dev").map_err(listing)? {
        let name = entry.map_err(listing)?.file_name().to_string_lossy().into_owned();
        if name.starts_with("disk") {
            present.insert(name);
        }
    }
    want(present == listed, format!("/dev has {present:?} and /proc/partitions {listed:?}"))?;

    for line in &lines {
        let path = line.path();
        let st = stat(&path)?;
        want((st.st_mode, st.st_uid, st.st_gid) == (S_IFBLK | 0o600, 0, 0),
            format!("{path} has mode {:o} and owner {}:{}", st.st_mode, st.st_uid, st.st_gid))?;
        let rdev = st.st_rdev as u64;
        let numbers = (rdev >> 8 & 0xfff, rdev & 0xff | rdev >> 12 & 0xfff00);
        want(numbers == (line.major, line.minor), format!("{path} is {numbers:?}, listed as {}:{}", line.major, line.minor))?;

        let node = Node::open(&path, O_RDONLY)?;
        let size = node.size()?;
        want(size / 1024 == line.blocks, format!("{path} holds {size} bytes, listed as {} KiB", line.blocks))?;
        let mut sector = 0i32;
        ok("BLKSSZGET", node.ioctl(BLKSSZGET, &mut sector as *mut i32 as u64))?;
        want(matches!(sector, 512 | 4096) && size % sector as u64 == 0, format!("{path}: {sector}-byte sectors, {size} bytes"))?;

        // The last bytes are there, and the disk ends after them (read(2), lseek(2)).
        let end = ok("lseek to the end", node.seek(0, SEEK_END))? as u64;
        want(end == size, format!("{path} ends at {end}, not {size}"))?;
        let mut tail = [0u8; 100];
        let read = ok("read the last bytes", node.read_at(&mut tail, size - 7))?;
        want(read == 7, format!("{path}: {read} of the last 7 bytes"))?;
        want(node.read_at(&mut tail, size) == 0, format!("{path}: a read at the end gave bytes"))?;
        refused("lseek past the end", node.seek(size + 1, SEEK_SET), EINVAL)?;
        if line.is_partition() {
            refused("BLKRRPART on a partition", node.ioctl(BLKRRPART, 0), EINVAL)?;
        }
    }

    // A user opens no node, and one handed to a user still changes no disk.
    let node = Node::open(&lines[0].path(), O_RDONLY)?;
    as_user(A, || {
        for line in &lines {
            refused(&format!("{}: a user's open", line.name), try_open(&line.path(), O_RDONLY), EACCES)?;
        }
        let read_only = 1i32;
        refused("a user's BLKROSET", node.ioctl(BLKROSET, &read_only as *const i32 as u64), EPERM)?;
        refused("a user's BLKRRPART", node.ioctl(BLKRRPART, 0), EPERM)
    })
}

/// The fields after the name, from `/proc/diskstats`.
fn fields(line: &Line) -> Result<Vec<u64>, String> {
    let text = fs::read_to_string("/proc/diskstats").map_err(|e| format!("reading /proc/diskstats: {e}"))?;
    let row: Vec<&str> = text.lines().map(|row| row.split_whitespace().collect::<Vec<_>>())
        .find(|row| row.get(2) == Some(&line.name.as_str()))
        .ok_or(format!("/proc/diskstats has no {}: {text}", line.name))?;
    let numbers = [line.major.to_string(), line.minor.to_string()];
    want(row[..2] == numbers, format!("{} is {:?} in /proc/diskstats", line.name, &row[..2]))?;
    let fields: Option<Vec<u64>> = row[3..].iter().map(|field| field.parse().ok()).collect();
    let fields = fields.ok_or(format!("{}: {row:?}", line.name))?;
    want(fields.len() == 17, format!("{} has {} fields", line.name, fields.len()))?;
    Ok(fields)
}

/// Each disk and partition has the 17 fields of the kernel's iostats document.
/// A read of it adds at least that request and those sectors to fields 1 and 3.
pub(super) fn stats() -> CaseResult {
    const LEN: usize = 64 * 1024;
    for line in partitions()? {
        let before = fields(&line)?;
        let node = Node::open(&line.path(), O_RDONLY)?;
        let len = LEN.min(node.size()? as usize);
        let mut data = vec![0u8; len];
        let read = ok("read the disk", node.read_at(&mut data, 0))?;
        want(read == len as i64, format!("{}: read {read} of {len} bytes", line.name))?;
        let after = fields(&line)?;
        want(after[0] > before[0] && after[2] >= before[2] + len as u64 / 512,
            format!("{}: a {len}-byte read took {before:?} to {after:?}", line.name))?;
        // The fields only grow, except the ninth, the requests in progress.
        want((0..17).all(|i| i == 8 || after[i] >= before[i]), format!("{}: {before:?}, then {after:?}", line.name))?;
    }
    Ok(())
}

/// Write a file on the root and sync it. The root's partition and disk are the
/// nodes whose sectors written, field 7, grow by the file's length.
fn root_nodes(lines: &[Line]) -> Result<Vec<&Line>, String> {
    const LEN: usize = 1 << 20;
    let written = || lines.iter().map(|line| Ok(fields(line)?[6])).collect::<Result<Vec<u64>, String>>();
    let mut data = vec![0u8; LEN];
    let random = fs::File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut data));
    random.map_err(|e| format!("reading /dev/urandom: {e}"))?;
    let path = format!("/.disk-busy-{}", std::process::id());
    let before = written()?;
    let wrote = fs::File::create(&path).and_then(|mut file| file.write_all(&data).and_then(|()| file.sync_all()));
    let after = written();
    let _ = fs::remove_file(&path);
    wrote.map_err(|e| format!("writing {path}: {e}"))?;
    let grew = before.iter().zip(after?).map(|(before, after)| after - before >= LEN as u64 / 512);
    Ok(lines.iter().zip(grew).filter(|(_, grew)| *grew).map(|(line, _)| line).collect())
}

/// O_EXCL without O_CREAT finds a disk in use without opening one for writing
/// (open(2)), so only a disk or partition that must refuse is asked to.
pub(super) fn busy() -> CaseResult {
    let lines = partitions()?;
    let root = root_nodes(&lines)?;
    want(root.iter().any(|line| !line.is_partition()), "no disk took a write to the root")?;
    for line in &lines {
        let path = line.path();
        let node = Node::open(&path, O_RDONLY)?;
        let is_root = root.iter().any(|root| root.name == line.name);
        match try_open(&path, O_RDONLY | O_EXCL) {
            0 if !is_root => continue,
            refusal => refused(&format!("{path} (root: {is_root}): open with O_EXCL"), refusal, EBUSY)?,
        }
        // The disk of a root partition opens for writing, and refuses each write to that. Nothing is
        // written here.
        if line.is_partition() || !root.iter().any(|root| root.is_partition()) {
            refuses_writers(&path)?;
        }
        if !line.is_partition() {
            refused(&format!("{path}: BLKRRPART"), node.ioctl(BLKRRPART, 0), EBUSY)?;
        }
    }
    Ok(())
}

fn refuses_writers(path: &str) -> Checked {
    refused(&format!("{path}: open for writing"), try_open(path, O_WRONLY), EBUSY)?;
    refused(&format!("{path}: open for reading and writing"), try_open(path, O_RDWR), EBUSY)
}
