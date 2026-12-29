//! #4563: a volume that nothing changes writes nothing. The commit worker
//! runs at the deadlines its own loop waits for, over a minute of them.
use crate::fs::attrs::Kuid;
use super::journal_space::{file, journalled, read};
use crate::{
    block::{cache::BufferCache, BlockDevice, BlockError},
    breenfs::vfs::{measurement, BreenFs},
    read_conformance::{Disk, NoWait},
    time::with_unix_time,
    vfs::*,
};
use std::sync::{atomic::{AtomicU64, Ordering}, Arc};

const MINUTE: usize = 12;

struct Counting { disk: Arc<Disk>, written: AtomicU64 }
impl BlockDevice for Counting {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> { self.disk.read_block(block, bytes) }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.written.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        self.disk.write_block(block, bytes)
    }
    fn block_size(&self) -> usize { self.disk.block_size() }
    fn num_blocks(&self) -> u64 { self.disk.num_blocks() }
    fn flush(&self) -> Result<(), BlockError> { self.disk.flush() }
}

fn mounted(id: usize) -> (Arc<BreenFs<NoWait>>, Arc<Counting>) {
    let device = Arc::new(Counting { disk: journalled(), written: AtomicU64::new(0) });
    (BreenFs::mount_writable(device.clone(), Arc::new(BufferCache::new(NoWait)), id, 1).unwrap(), device)
}

/// The bytes and the commits of `intervals` waits of the worker.
fn wait(fs: &BreenFs<NoWait>, device: &Counting, now: &mut u64, intervals: usize) -> (u64, usize) {
    let before = device.written.load(Ordering::Relaxed);
    let mut commits = 0;
    for _ in 0..intervals {
        let deadline = measurement::worker_deadline(fs, *now);
        assert!(deadline > *now, "the worker would run again at once");
        *now = deadline;
        commits += usize::from(measurement::service_at(fs, *now).unwrap().0);
    }
    (device.written.load(Ordering::Relaxed) - before, commits)
}

fn free(fs: &BreenFs<NoWait>) -> u64 { fs.statfs().unwrap().free_blocks }

#[test]
fn a_volume_at_rest_writes_nothing() {
    let (fs, device) = mounted(811);
    let mut now = 0;
    file(&fs, b"log", &[0x5a; 8192]);
    let (bytes, commits) = wait(&fs, &device, &mut now, MINUTE);
    println!("the minute after a change: {commits} commits, {bytes} bytes");
    let (bytes, commits) = wait(&fs, &device, &mut now, MINUTE);
    println!("a minute at rest: {commits} commits, {bytes} bytes");
    assert_eq!((bytes, commits), (0, 0));
}

/// relatime: the first read after a change stores its time, and the next
/// ones change nothing, whether the files are looked up again or stay open.
#[test]
fn a_file_read_again_is_still_at_rest() {
    let (fs, device) = mounted(812);
    let (mut now, mut clock) = (0, 1000);
    let names: Vec<_> = (0..100).map(|n| format!("f{n}")).collect();
    with_unix_time(clock, || for name in &names { file(&fs, name.as_bytes(), b"text"); });
    let nodes: Vec<_> = names.iter().map(|name| fs.open(fs.lookup(2, name.as_bytes()).unwrap()).unwrap()).collect();
    wait(&fs, &device, &mut now, MINUTE);
    let mut a_minute = |open: bool| {
        let mut done = (0, 0);
        for _ in 0..MINUTE {
            clock += 5;
            with_unix_time(clock, || {
                for (name, node) in names.iter().zip(&nodes) {
                    if !open { assert_eq!(read(&fs, name.as_bytes()), b"text"); }
                    fs.touch(node, true);
                }
                let (bytes, commits) = wait(&fs, &device, &mut now, 1);
                done = (done.0 + bytes, done.1 + commits);
            });
        }
        done
    };
    assert!(a_minute(true).1 >= 1, "the first times of access are stored");
    assert_eq!(a_minute(true), (0, 0), "read through open files");
    assert_eq!(a_minute(false), (0, 0), "opened and read");
    assert_eq!(fs.getattr(nodes[7].ino).unwrap().times.atime.sec, 1005);
}

/// What changes after a rest goes out at the next interval, and the blocks
/// that it freed are free again without another change.
#[test]
fn a_change_after_a_rest_commits_and_gives_its_blocks_back() {
    let (fs, device) = mounted(813);
    let mut now = 0;
    wait(&fs, &device, &mut now, MINUTE);
    let empty = free(&fs);
    let ino = file(&fs, b"big", &vec![0xa5; 1 << 20]);
    assert_eq!(wait(&fs, &device, &mut now, 1).1, 1);
    wait(&fs, &device, &mut now, MINUTE);
    assert!(free(&fs) + 256 <= empty);
    let parent = fs.getattr(2).unwrap().attrs;
    fs.remove(2, b"big", Remove { directory: false, expected: ino, owner: Kuid::ROOT, parent }).unwrap();
    assert_eq!(wait(&fs, &device, &mut now, 1).1, 1);
    wait(&fs, &device, &mut now, MINUTE);
    let mut text = String::new();
    fs.report(Report::State, "home", &mut text).unwrap();
    println!("{text}");
    assert!(free(&fs) + 16 >= empty, "{} of {empty} blocks are free", free(&fs));
    assert_eq!(wait(&fs, &device, &mut now, MINUTE), (0, 0));
}
