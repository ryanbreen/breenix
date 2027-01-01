//! Files of very many extents: one image grown from 10 extents to 100,000 and
//! to a million. At each size a mounted file is read, written, looked up,
//! punched, cut short, grown again, and removed, with the kernel's heap for
//! it bounded, and the checker finds no fault in the image.
//!
//! The first 100,000 extents each name a data run of their own. The rest are
//! what alternate punched pages leave of 1 MiB runs.
//!
//! Then the rule of docs/fs/breenfs-read-only.md: a request that is refused
//! before the device takes it, and memory that is refused, fail one call and
//! leave the volume writable, whatever step they stop.
use super::*;
use super::dirty_heap_bound::{live, peak, reset_peak, sweep_allocation, unswept};
use super::fill_interface::YieldWait;
use super::super::commit::DeviceStore;
use crate::block::read_failure::AhciReadError;
use crate::memory::file_map::{host_frame_scope, HostFrameScope};
use std::collections::BTreeMap;
use std::io::{Seek, SeekFrom, Write};
use std::sync::Mutex as HostMutex;
use std::vec::Vec;
use std::{format, println, vec};

const BLOCK: u64 = BLOCK_SIZE as u64;
const ROOT_DIR: u64 = 2;
const RUN: u64 = 256;
type Fs = BreenFs<YieldWait>;

type Held = BTreeMap<u64, std::boxed::Box<[u8]>>;
/// A RAM disk that holds the blocks that are not all 00.
struct Disk {
    blocks: u64,
    held: HostMutex<Held>,
    /// The requests since `refuse`, which of them to refuse, and the answer.
    reads: HostMutex<(usize, usize, BlockError)>,
    writes: HostMutex<(usize, usize, BlockError)>,
}
impl Disk {
    fn of(blocks: u64, held: Held) -> Self {
        let none = || HostMutex::new((0, 0, BlockError::IoError));
        Self { blocks, held: HostMutex::new(held), reads: none(), writes: none() }
    }
    fn new(blocks: u64) -> Self { Self::of(blocks, BTreeMap::new()) }
    fn copy(&self) -> Self { Self::of(self.blocks, self.held.lock().unwrap().clone()) }
    /// An empty volume of 64 MiB as breenfs-mkfs makes it, with a journal.
    fn formatted() -> Self {
        let path = std::env::temp_dir().join(format!("breenfs-many-{}-mkfs.img", std::process::id()));
        let output = std::process::Command::new(env!("CARGO_BIN_FILE_BREENFS_breenfs-mkfs"))
            .args(["--size", "67108864", "--time", "0", "--uuid", "00112233445566778899aabbccddee91",
                "--hash-key", "000102030405060708090a0b0c0d0e0f"]).arg(&path).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let held = bytes.chunks_exact(BLOCK_SIZE).zip(0..)
            .filter(|(block, _)| block.iter().any(|&byte| byte != 0))
            .map(|(block, number)| (number, block.into())).collect();
        Self::of(bytes.len() as u64 / BLOCK, held)
    }
    fn answer(requests: &HostMutex<(usize, usize, BlockError)>) -> Result<(), BlockError> {
        let (seen, refused, error) = &mut *requests.lock().unwrap();
        *seen += 1;
        if seen == refused { Err(*error) } else { Ok(()) }
    }
    /// `breenfs-check --full` finds no fault.
    fn check(&self, tag: &str) {
        static IMAGE: AtomicU64 = AtomicU64::new(0);
        let image = IMAGE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("breenfs-many-{}-{image}.img", std::process::id()));
        let mut file = std::fs::File::create(&path).unwrap();
        file.set_len(self.blocks * BLOCK).unwrap();
        for (block, bytes) in self.held.lock().unwrap().iter() {
            file.seek(SeekFrom::Start(block * BLOCK)).unwrap();
            file.write_all(bytes).unwrap();
        }
        drop(file);
        let output = std::process::Command::new(env!("CARGO_BIN_FILE_BREENFS_breenfs-check"))
            .arg("--full").arg(&path).output().unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(output.status.code(), Some(0), "{tag}: {output:?}");
    }
}
impl BlockDevice for Disk {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        self.read_blocks(block, 1, bytes)
    }
    fn read_blocks(&self, block: u64, _: usize, bytes: &mut [u8]) -> Result<(), BlockError> {
        Self::answer(&self.reads)?;
        let held = self.held.lock().unwrap();
        for (block, bytes) in (block..).zip(bytes.chunks_exact_mut(BLOCK_SIZE)) {
            match held.get(&block) {
                Some(held) => bytes.copy_from_slice(held),
                None => bytes.fill(0),
            }
        }
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.write_blocks(block, 1, bytes)
    }
    fn write_blocks(&self, block: u64, _: usize, bytes: &[u8]) -> Result<(), BlockError> {
        Self::answer(&self.writes)?;
        let mut held = self.held.lock().unwrap();
        // The disk's own memory is not the kernel's heap.
        unswept(|| host_frame_scope(HostFrameScope::Metadata, || {
            for (block, bytes) in (block..).zip(bytes.chunks_exact(BLOCK_SIZE)) {
                if bytes.iter().all(|&byte| byte == 0) {
                    held.remove(&block);
                } else if let Some(old) = held.get_mut(&block) {
                    old.copy_from_slice(bytes);
                } else {
                    held.insert(block, bytes.into());
                }
            }
        }));
        Ok(())
    }
    fn block_size(&self) -> usize { BLOCK_SIZE }
    fn num_blocks(&self) -> u64 { self.blocks }
    fn flush(&self) -> Result<(), BlockError> { Self::answer(&self.writes) }
}

fn at(tick: i64) -> Time { Time { seconds: tick, nanos: 5 } }

/// The bytes of page `page` where the file has it: one page in 61 is not 00,
/// and past the first 100,000 extents only in two runs of 128, so that
/// the images stay small on a host that fills short holes.
fn content(page: u64) -> [u8; BLOCK_SIZE] {
    let mut bytes = [0; BLOCK_SIZE];
    if page % 61 == 0 && (page < 200_000 || matches!(page / RUN % 128, 5 | 66)) {
        for (n, chunk) in bytes.chunks_mut(8).enumerate() {
            chunk.copy_from_slice(&(page * 512 + n as u64 + 1).to_le_bytes());
        }
    }
    bytes
}

/// A volume with the file `torn`, whose even pages are mapped up to twice its
/// number of extents and whose odd pages are holes.
struct Torn {
    disk: Arc<Disk>,
    sb: Superblock,
    committer: Committer,
    extents: u64,
}
impl Torn {
    /// With `roots`, the volume holds a second, empty root.
    fn new(blocks: u64, tag: u8, roots: bool) -> Self {
        let disk = Arc::new(Disk::new(blocks));
        let sb = Superblock { fs_uuid: [tag; 16], generation: 1, slot: 1, total_blocks: blocks,
            global_reserve: (blocks / 200).clamp(4096, 262_144), next_root_id: 2, dirhash_key: [tag; 16], ..Superblock::default() };
        let mut committer = Committer::format(sb.clone());
        let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
        files.create(ROOT_DIR, b"torn", 0o100644, at(1)).unwrap();
        if roots { files.create_empty_root(b"other", at(1)).unwrap(); }
        let sb = files.fsync(disk.as_ref(), &mut committer).unwrap();
        drop(files);
        Self { disk, sb, committer, extents: 0 }
    }
    /// Append extents until there are `extents`: each its own run, or the
    /// even pages left of punched runs when `punched`.
    fn grow(&mut self, extents: u64, punched: bool) {
        let disk = self.disk.clone();
        while self.extents < extents {
            let mut files = Files::new(DeviceStore(disk.as_ref()), &self.sb, 1, true).unwrap();
            let ino = files.lookup(ROOT_DIR, b"torn").unwrap();
            let stop = extents.min(self.extents + 25_600);
            while self.extents < stop {
                let page = 2 * self.extents;
                if punched {
                    let bytes: Vec<u8> = (page..page + RUN)
                        .flat_map(|page| content(if page % 2 == 0 { page } else { 1 })).collect();
                    files.write(disk.as_ref(), ino, page * BLOCK, &bytes, at(2)).unwrap();
                    let mut removed = 0;
                    for odd in (page + 1..page + RUN).step_by(2) {
                        removed += files.remove_range(ino, odd * BLOCK, (odd + 1) * BLOCK).unwrap();
                    }
                    let mut inode = files.inode(ino).unwrap();
                    inode.nblocks -= removed;
                    files.put_inode(ino, inode).unwrap();
                    self.extents += RUN / 2;
                } else {
                    files.write(disk.as_ref(), ino, page * BLOCK, &content(page), at(2)).unwrap();
                    self.extents += 1;
                }
            }
            self.sb = files.fsync(disk.as_ref(), &mut self.committer).unwrap();
        }
    }
}

fn mount(disk: &Arc<Disk>, id: usize) -> Arc<Fs> {
    BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap()
}
fn open(fs: &Fs) -> Arc<VNode> { fs.open(fs.lookup(ROOT_DIR, b"torn").unwrap()).unwrap() }
fn create(fs: &Fs, name: &[u8]) -> Arc<VNode> {
    fs.open(fs.create(ROOT_DIR, name, NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap()).unwrap()
}
fn read(fs: &Fs, node: &VNode, page: u64, pages: u64) -> Vec<u8> {
    let mut bytes = vec![0xa5; (pages * BLOCK) as usize];
    let read = fs.read(node, page * BLOCK, &mut bytes).unwrap();
    bytes.truncate(read);
    bytes
}
fn write(fs: &Fs, node: &VNode, page: u64, bytes: &[u8]) -> Result<usize, Errno> {
    fs.write(node, WriteReq { at: WriteAt::Offset(page * BLOCK), limit: u64::MAX, clear_setid: false }, bytes)
        .map(|written| written.bytes).map_err(WriteError::errno)
}
fn expected(pages: core::ops::Range<u64>) -> Vec<u8> {
    pages.flat_map(|page| if page % 2 == 0 { content(page) } else { [0; BLOCK_SIZE] }).collect()
}
fn publish(fs: &Fs) { assert_eq!(fs.commit_due(u64::MAX), Ok(true)); }
fn assert_writable(fs: &Fs, step: &str) {
    let state = fs.inner.state.lock();
    assert!(!state.failed, "{step}: the volume became read-only: {:?}", state.failure.get());
}
fn unlink(fs: &Fs) -> Result<(), Errno> {
    let expected = fs.lookup(ROOT_DIR, b"torn")?;
    fs.remove(ROOT_DIR, b"torn", Remove { directory: false, expected, owner: Kuid::ROOT,
        parent: fs.getattr(ROOT_DIR)?.attrs })
}
/// Publish until the removed file is gone. Returns the publications.
fn reap(fs: &Fs) -> usize {
    let mut publications = 0;
    while fs.inner.state.lock().files.orphans_held() != 0 {
        publish(fs);
        publications += 1;
        assert_writable(fs, "removal");
    }
    publications
}
/// Remove the file and publish until it is gone. Returns the publications.
fn remove(fs: &Fs) -> usize {
    unlink(fs).unwrap();
    publish(fs);
    1 + reap(fs)
}
/// Run `run` and return the most this thread's heap grew while it ran.
fn grown<T>(run: impl FnOnce() -> T) -> (T, usize) {
    let before = live();
    reset_peak();
    let result = run();
    (result, (peak() - before).max(0) as usize)
}

/// What each use of the file may add to the heap: the extent map's budget,
/// the buffer cache's nodes, and a commit's copies, none of which grow with
/// the file.
const HEAP: usize = 24 * 1024 * 1024;

fn use_and_remove(torn: &Torn, id: usize) {
    let extents = torn.extents;
    let pages = 2 * extents;
    let disk = Arc::new(torn.disk.copy());
    let fs = mount(&disk, id);
    let node = open(&fs);
    let mut worst = 0;
    let mut step = |name: &str, run: &mut dyn FnMut()| {
        let clock = std::time::Instant::now();
        let ((), heap) = grown(run);
        println!("MANY_EXTENTS extents={extents} step={name} ms={} heap_kib={}",
            clock.elapsed().as_millis(), heap / 1024);
        assert_writable(&fs, name);
        assert!(heap <= HEAP, "{extents} extents: {name} grew the heap by {heap} bytes");
        worst = worst.max(heap);
    };
    step("read", &mut || {
        for first in [0, pages / 2, pages.saturating_sub(64)] {
            let last = (first + 64).min(pages);
            let mut wanted = expected(first..last);
            wanted.truncate((node.size.load(Ordering::Acquire) - first * BLOCK) as usize);
            assert!(read(&fs, &node, first, 64) == wanted, "pages from {first} are wrong");
        }
    });
    let stored = fs.getattr(node.ino).unwrap().blocks / 8;
    assert_eq!(stored, extents);
    let middle = pages / 4 * 2;
    step("write", &mut || {
        assert_eq!(write(&fs, &node, middle, &[b'w'; 3 * BLOCK_SIZE]), Ok(3 * BLOCK_SIZE));
        assert_eq!(write(&fs, &node, 1, &[b'h'; BLOCK_SIZE]), Ok(BLOCK_SIZE));
    });
    // The pages written over holes count; those over mapped pages did before.
    step("stat", &mut || assert_eq!(fs.getattr(node.ino).unwrap().blocks / 8, extents + 2));
    step("sync", &mut || assert_eq!(fs.fsync(&node, false), Ok(())));
    step("publish", &mut || { fs.commit_due(u64::MAX).unwrap(); });
    assert_eq!(fs.getattr(node.ino).unwrap().blocks / 8, extents + 2);
    step("read-back", &mut || {
        assert!(read(&fs, &node, middle, 3) == [b'w'; 3 * BLOCK_SIZE]);
        assert!(read(&fs, &node, 0, 2)[BLOCK_SIZE..] == [b'h'; BLOCK_SIZE]);
    });
    step("punch", &mut || {
        // FALLOC_FL_KEEP_SIZE | FALLOC_FL_PUNCH_HOLE.
        fs.fallocate(&node, 3, middle * BLOCK, 3 * BLOCK, false).unwrap();
        assert!(read(&fs, &node, middle, 3) == [0; 3 * BLOCK_SIZE]);
    });
    // Cut more than one batch off, and grow again before the cut is done.
    let cut = pages - (extents / 4).min(200) * 2;
    step("truncate", &mut || fs.resize(&node, cut * BLOCK, false, &|_| Ok(())).unwrap());
    step("grow", &mut || fs.resize(&node, pages * BLOCK, false, &|_| Ok(())).unwrap());
    step("read-cut", &mut || {
        let count = (pages - cut).min(64);
        assert!(read(&fs, &node, cut, count) == vec![0; (count * BLOCK) as usize], "cut pages came back");
    });
    step("publish-cut", &mut || publish(&fs));
    disk.check(&format!("used-{extents}"));
    drop(node);
    let mut publications = 0;
    step("remove", &mut || publications = remove(&fs));
    println!("MANY_EXTENTS extents={extents} publications={publications} worst_heap_kib={}", worst / 1024);
    assert!(publications as u64 <= 8 + extents / 500, "{extents} extents took {publications} publications to remove");
    // What the last releases left PENDING becomes FREE.
    for _ in 0..3 { fs.commit_due(u64::MAX).unwrap(); }
    disk.check(&format!("removed-{extents}"));
}

/// vfs-host-tests compiles this module too. The long steps run in one of them.
const LONG: bool = matches!(env!("CARGO_PKG_NAME").as_bytes(), b"breenfs-host-tests");

#[test]
fn a_file_of_any_number_of_extents_reads_writes_punches_cuts_and_goes() {
    let mut torn = Torn::new(3_000_000, 0x91, false);
    let sizes = [(10, false), (100_000, false), (1_000_064, true)];
    for (step, (extents, punched)) in sizes.into_iter().enumerate().take(if LONG { 3 } else { 2 }) {
        let clock = std::time::Instant::now();
        torn.grow(extents, punched);
        println!("MANY_EXTENTS grown to {} in {} ms", torn.extents, clock.elapsed().as_millis());
        use_and_remove(&torn, 0x9100 + step);
    }
}

/// More extents than the map in memory holds, and than one commit removes.
const MANY: u64 = 30_000;

/// A crash in the middle of a removal and of a cut: the image is whole, and
/// the next mount finishes what was begun. With a second root on the volume
/// too, whose commits remove nothing by themselves.
#[test]
fn a_restart_in_the_middle_finishes_a_removal_and_a_cut() {
    for roots in [false, true] {
        let mut torn = Torn::new(200_000, 0x92, roots);
        torn.grow(MANY, false);
        let id = 0x9200 + 16 * usize::from(roots);
        let removed = Arc::new(torn.disk.copy());
        let fs = mount(&removed, id);
        unlink(&fs).unwrap();
        for _ in 0..4 { publish(&fs); }
        assert_ne!(fs.inner.state.lock().files.orphans_held(), 0, "the removal took four commits only");
        let crashed = Arc::new(removed.copy());
        assert!(reap(&fs) > 4);
        crashed.check(&format!("removal-{roots}"));
        let fs = mount(&crashed, id + 1);
        assert_eq!(fs.lookup(ROOT_DIR, b"torn"), Err(Errno(ENOENT)));
        reap(&fs);
        for _ in 0..3 { fs.commit_due(u64::MAX).unwrap(); }
        assert_writable(&fs, "the removal after a restart");
        crashed.check(&format!("removed-{roots}"));

        let cut = Arc::new(torn.disk.copy());
        let fs = mount(&cut, id + 2);
        let node = open(&fs);
        fs.resize(&node, 64 * BLOCK, false, &|_| Ok(())).unwrap();
        for _ in 0..4 { publish(&fs); }
        let crashed = Arc::new(cut.copy());
        crashed.check(&format!("cut-{roots}"));
        let fs = mount(&crashed, id + 3);
        let node = open(&fs);
        let left = || fs.getattr(node.ino).unwrap().blocks / 8;
        assert!(left() > 32, "the cut took four commits only");
        assert!(read(&fs, &node, 0, 80) == expected(0..64));
        // The file grows over what is still to go: it reads as 00.
        fs.resize(&node, 2 * MANY * BLOCK, false, &|_| Ok(())).unwrap();
        assert!(read(&fs, &node, 64, 64) == vec![0; 64 * BLOCK_SIZE], "cut pages came back");
        while left() > 32 { publish(&fs); }
        for _ in 0..3 { fs.commit_due(u64::MAX).unwrap(); }
        assert!(read(&fs, &node, 0, 64) == expected(0..64));
        assert_writable(&fs, "the cut after a restart");
        crashed.check(&format!("cut-done-{roots}"));
    }
}

/// A file written in pieces into what single free blocks leave of a nearly
/// full volume, read back by the next mount.
#[test]
fn a_file_written_in_pieces_over_a_torn_volume_reads_back() {
    let mut torn = Torn::new(60_000, 0x93, false);
    // Alternate blocks of these runs are free.
    torn.grow(18_000, true);
    let fs = mount(&torn.disk, 0x9300);
    let pieces = create(&fs, b"pieces");
    let page = |page: u64| {
        let mut bytes = [0; BLOCK_SIZE];
        bytes[..8].copy_from_slice(&(page + 1).to_le_bytes());
        bytes
    };
    let (mut written, mut size) = (Vec::new(), 1);
    loop {
        // Pieces of 1 to 64 pages, and a hole after each.
        size = size * 7 % 65;
        let first = written.last().map_or(0, |&page: &u64| page + 2);
        let bytes: Vec<u8> = (first..first + size).flat_map(page).collect();
        match write(&fs, &pieces, first, &bytes) {
            Ok(length) => {
                written.extend(first..first + length as u64 / BLOCK);
                if length < bytes.len() { break; }
            }
            Err(Errno(ENOSPC)) => break,
            Err(error) => panic!("a write of {size} pages at {first}: {error:?}"),
        }
    }
    println!("MANY_EXTENTS pieces={} left={}", written.len(), fs.statfs().unwrap().available_blocks);
    assert!(written.len() > 15_000, "the volume took {} pages", written.len());
    fs.fsync(&pieces, false).unwrap();
    assert_writable(&fs, "a full volume");
    for _ in 0..3 { fs.commit_due(u64::MAX).unwrap(); }
    torn.disk.check("pieces");
    drop((pieces, fs));
    let fs = mount(&torn.disk, 0x9301);
    let pieces = fs.open(fs.lookup(ROOT_DIR, b"pieces").unwrap()).unwrap();
    for &first in &written {
        assert!(read(&fs, &pieces, first, 1) == page(first), "page {first} is not what was written");
    }
    let node = open(&fs);
    assert!(read(&fs, &node, 0, 64) == expected(0..64));
    assert!(fs.getattr(pieces.ino).unwrap().blocks / 8 == written.len() as u64);
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step { Read, Stat, Write, Sync, Punch, Cut, CutOn, Remove, Publish, RemoveOn }
#[derive(Clone, Copy, Debug)]
enum Fault { Memory, Reads, Writes(BlockError) }

/// What a step does, or does once more.
fn run(fs: &Fs, node: &VNode, step: Step) -> Result<(), Errno> {
    let middle = MANY / 2 * 2;
    match step {
        Step::Read => {
            let mut bytes = [0xa5; BLOCK_SIZE];
            fs.read(node, middle * BLOCK, &mut bytes).map(|_| assert!(bytes == content(middle)))
        }
        Step::Stat => fs.getattr(node.ino).map(drop),
        Step::Write => write(fs, node, middle + 1, &[b'w'; BLOCK_SIZE]).map(drop),
        Step::Sync => fs.fsync(node, false),
        Step::Punch => fs.fallocate(node, 3, middle * BLOCK, 2 * BLOCK, false).map(drop),
        Step::Cut => fs.resize(node, middle * BLOCK, false, &|_| Ok(())),
        Step::Remove => unlink(fs),
        Step::Publish | Step::CutOn | Step::RemoveOn => fs.commit_due(u64::MAX).map(drop),
    }
}

/// Run `step` on a fresh mount with its `nth` request refused. Returns how
/// many requests the step made.
fn refused(torn: &Torn, step: Step, fault: Fault, nth: usize) -> usize {
    let disk = Arc::new(torn.disk.copy());
    let fs = mount(&disk, 0x9400);
    let node = open(&fs);
    match step {
        Step::Stat | Step::Sync | Step::Publish => run(&fs, &node, Step::Write).unwrap(),
        Step::CutOn => run(&fs, &node, Step::Cut).unwrap(),
        Step::RemoveOn => run(&fs, &node, Step::Remove).unwrap(),
        _ => {}
    }
    // The change to publish again below, with the nodes it needs cold.
    fs.inner.cache.buffers().discard_clean(disk.as_ref());
    *disk.reads.lock().unwrap() = (0, 0, BlockError::IoError);
    *disk.writes.lock().unwrap() = (0, 0, BlockError::IoError);
    let (result, requests) = match fault {
        Fault::Memory => sweep_allocation(nth, || run(&fs, &node, step)),
        Fault::Reads => {
            *disk.reads.lock().unwrap() = (0, nth, BlockError::AhciRead(AhciReadError::AdmissionTimeout));
            (run(&fs, &node, step), disk.reads.lock().unwrap().0)
        }
        Fault::Writes(error) => {
            *disk.writes.lock().unwrap() = (0, nth, error);
            (run(&fs, &node, step), disk.writes.lock().unwrap().0)
        }
    };
    let case = format!("{step:?} {fault:?} {nth} of {requests}: {result:?}");
    assert!(matches!(result, Ok(()) | Err(Errno(ENOMEM | ETIMEDOUT | EAGAIN))), "{case}");
    assert_writable(&fs, &case);
    // It works now, and what it did is on the disk and whole.
    if result.is_err() {
        assert_eq!(run(&fs, &node, step), Ok(()), "once more after {case}");
    }
    if step == Step::Remove {
        assert_eq!(fs.lookup(ROOT_DIR, b"torn"), Err(Errno(ENOENT)), "{case}");
    }
    create(&fs, b"after");
    while fs.commit_due(u64::MAX).unwrap_or_else(|error| panic!("{case}: {error:?}")) {
        if fs.inner.state.lock().files.orphans_held() == 0 { break; }
    }
    assert_writable(&fs, &case);
    drop((node, fs));
    let again = mount(&disk, 0x9401);
    assert!(again.lookup(ROOT_DIR, b"after").is_ok(), "{case}");
    match step {
        Step::Write | Step::Sync | Step::Publish | Step::Stat => {
            assert!(read(&again, &open(&again), MANY / 2 * 2, 2)
                == [content(MANY / 2 * 2), [b'w'; BLOCK_SIZE]].concat(), "{case}");
        }
        Step::Punch => assert!(read(&again, &open(&again), MANY / 2 * 2, 2) == [0; 2 * BLOCK_SIZE], "{case}"),
        Step::Cut | Step::CutOn => assert_eq!(open(&again).size.load(Ordering::Acquire), MANY / 2 * 2 * BLOCK),
        _ => {}
    }
    if nth <= 1 || nth == requests { disk.check("refused"); }
    requests
}

/// Each request of each step in turn, or at most 24 of them evenly.
fn each_refused(torn: &Torn, step: Step, fault: Fault) {
    let requests = refused(torn, step, fault, 0);
    println!("MANY_EXTENTS refused step={step:?} fault={fault:?} requests={requests}");
    for nth in (1..=requests).step_by(requests / 24 + 1) { refused(torn, step, fault, nth); }
}

#[test]
fn refused_memory_stops_one_call_on_a_file_of_many_extents() {
    let mut torn = Torn::new(200_000, 0x94, false);
    torn.grow(MANY, false);
    for step in [Step::Read, Step::Stat, Step::Write, Step::Sync, Step::Punch, Step::Cut, Step::CutOn, Step::Remove,
        Step::Publish, Step::RemoveOn] {
        each_refused(&torn, step, Fault::Memory);
    }
}

/// The disk did not take a read or a write, as its queue stayed busy or there
/// was no memory to wait for it. Nothing on the disk is wrong.
#[test]
fn a_refused_request_stops_one_call() {
    let mut torn = Torn::new(200_000, 0x95, false);
    torn.grow(MANY, false);
    for step in [Step::Read, Step::Write, Step::Sync, Step::Punch, Step::Cut, Step::CutOn, Step::Remove, Step::Publish,
        Step::RemoveOn] {
        each_refused(&torn, step, Fault::Reads);
    }
    for error in [BlockError::OutOfMemory, BlockError::AhciRead(AhciReadError::AdmissionTimeout)] {
        for step in [Step::Publish, Step::CutOn] { each_refused(&torn, step, Fault::Writes(error)); }
    }
}

/// An fsync whose journal entry the disk did not take publishes instead, and
/// the changes after it are durable too.
#[test]
fn a_journal_entry_that_is_refused_becomes_a_checkpoint() {
    for nth in 1..=3 {
        let disk = Arc::new(Disk::formatted());
        let fs = mount(&disk, 0x9500 + nth);
        fs.init_service().unwrap();
        let file = create(&fs, b"file");
        fs.fsync(&file, false).unwrap();
        assert_ne!(fs.inner.journal_flushes.load(Ordering::Relaxed), 0, "the volume has no journal");
        for (page, refuse) in [(0, nth), (1, 0), (2, 0)] {
            write(&fs, &file, page, &[b'0' + page as u8; BLOCK_SIZE]).unwrap();
            *disk.writes.lock().unwrap() = (0, refuse, BlockError::OutOfMemory);
            fs.fsync(&file, false).unwrap();
            assert_writable(&fs, "a refused journal entry");
            // The machine stops after any of them.
            let crashed = Arc::new(disk.copy());
            let again = mount(&crashed, 0x9510 + nth);
            let file = again.open(again.lookup(ROOT_DIR, b"file").unwrap()).unwrap();
            for page in 0..=page {
                assert!(read(&again, &file, page, 1) == [b'0' + page as u8; BLOCK_SIZE], "{nth}: page {page} is lost");
            }
            crashed.check("journal");
        }
    }
}

/// A change that turns out to owe more blocks than it was granted takes the
/// rest, as long as the volume has them.
#[test]
fn a_change_that_owes_more_than_its_grant_takes_the_rest() {
    let mut torn = Torn::new(200_000, 0x96, false);
    torn.grow(1000, false);
    let fs = mount(&torn.disk, 0x9600);
    let node = open(&fs);
    {
        let mut state = fs.inner.state.lock();
        let free = state.durable.free_blocks;
        let grant = state.reservations.reserve(free, 1, Operation::Allocate).unwrap();
        let result = state.files.setattr(node.ino, &ops::SetAttr { mode: Some(0o600), ..Default::default() }, at(3));
        assert_eq!(state.finish_metadata(&[node.ino], grant, result), Ok(()));
        assert!(state.grants.blocks > 1 && state.grants.blocks == state.metadata_reserved);
    }
    assert_writable(&fs, "an edit beyond its grant");
    publish(&fs);
    torn.disk.check("unfunded");
}

/// Two extents that overlap are EIO in a file whose map is not kept, as they
/// are in a small one, also where the one that the read asks for begins last.
#[test]
fn overlapping_extents_are_an_error_in_a_file_of_any_size() {
    let mut torn = Torn::new(200_000, 0x93, false);
    for extents in [10, 30_000] {
        torn.grow(extents, false);
        let mut files = Files::new(DeviceStore(torn.disk.as_ref()), &torn.sb, 1, true).unwrap();
        let ino = files.lookup(ROOT_DIR, b"torn").unwrap();
        // Eight blocks past the others, and two extents inside of theirs.
        let base = 2 * extents + 300;
        files.write(torn.disk.as_ref(), ino, base * BLOCK, &vec![7; 8 * BLOCK_SIZE], at(3)).unwrap();
        let mut bytes = [0; BLOCK_SIZE];
        assert_eq!(files.read(torn.disk.as_ref(), ino, (base + 5) * BLOCK, &mut bytes), Ok(BLOCK_SIZE));
        let (_, run) = files.extents(ino).unwrap().pop().unwrap();
        assert_eq!(run.num_blocks, 8);
        for inside in [2, 5] {
            files.put_extent(ino, (base + inside) * BLOCK, format::Extent { num_blocks: 1, ..run });
        }
        for page in [2, 5, 6] {
            assert_eq!(files.read(torn.disk.as_ref(), ino, (base + page) * BLOCK, &mut bytes), Err(ops::Error::EIO),
                "block {page} of eight, after {extents} extents");
        }
    }
}

/// An EXTENT item and an inode whose numbers no file can have are damage,
/// wherever they are met, and no sum of them overflows.
#[test]
fn numbers_that_no_file_can_have_are_damage() {
    let torn = {
        let mut torn = Torn::new(65_536, 0x94, false);
        torn.grow(4, false);
        torn
    };
    let disk = torn.disk.as_ref();
    let open = || Files::new(DeviceStore(disk), &torn.sb, 1, true).unwrap();
    let ino = open().lookup(ROOT_DIR, b"torn").unwrap();
    let run = open().extents(ino).unwrap().pop().unwrap().1;
    let end = (1 << 63) - BLOCK;
    for (offset, extent) in [
        (u64::MAX - BLOCK + 1, format::Extent { num_blocks: 2, phys_len: 2, ..run }),
        (u64::MAX - 1, run),
        (end, run),
        (64 * BLOCK + 1, run),
        (64 * BLOCK, format::Extent { num_blocks: 0, ..run }),
        (64 * BLOCK, format::Extent { num_blocks: 2, ..run }),
        (64 * BLOCK, format::Extent { num_blocks: u32::MAX, phys_len: u32::MAX, ..run }),
        (64 * BLOCK, format::Extent { extent_offset: u32::MAX, ..run }),
        (64 * BLOCK, format::Extent { phys_start: u64::MAX - 1, ..run }),
    ] {
        let hostile = || {
            let mut files = open();
            files.put_extent(ino, offset, extent);
            files
        };
        let tag = format!("{extent:?} at {offset}");
        let eio = Err(ops::Error::EIO);
        assert_eq!(hostile().batch_paths(ino, 0, 16, false).map(drop), eio, "batch_paths, {tag}");
        assert_eq!(hostile().batch_paths(ino, offset, 16, true).map(drop), eio, "batch_paths of an orphan, {tag}");
        assert_eq!(hostile().backs(ino, offset).map(drop), eio, "backs, {tag}");
        assert_eq!(hostile().owns_blocks(ino, 0, u64::MAX, |_| true).map(drop), eio, "owns_blocks, {tag}");
        assert_eq!(hostile().extents(ino).map(drop), eio, "extents, {tag}");
        assert_eq!(hostile().unmapped(ino, [offset / BLOCK].into_iter()).map(drop), eio, "unmapped, {tag}");
        assert_eq!(hostile().seek_region::<ops::Error>(ino, u64::MAX, 32 * BLOCK, true, core::iter::empty())
            .map(drop), eio, "seek_region, {tag}");
        assert_eq!(hostile().mapping::<ops::Error, _>(ino, u64::MAX, 32 * BLOCK, core::iter::empty(), 9, |_, _, _| ())
            .map(drop), eio, "mapping, {tag}");
        assert_eq!(hostile().trim(ino, 0).map(drop), eio, "trim, {tag}");
        assert_eq!(hostile().remove_range(ino, 0, u64::MAX).map(drop), eio, "remove_range, {tag}");
    }
    for (size, nblocks) in [(u64::MAX, 4), (end + 1, 4), (BLOCK, u64::MAX)] {
        let mut files = open();
        let inode = files.inode(ino).unwrap();
        files.put_inode(ino, Inode { size, nblocks, ..inode }).unwrap();
        assert_eq!(files.inode(ino).map(drop), Err(ops::Error::EIO), "an inode of {size} bytes and {nblocks} blocks");
    }
}
