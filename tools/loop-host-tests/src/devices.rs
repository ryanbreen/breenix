//! Loop devices over a backing file in memory. The registry of devices is one
//! for the process, so each test takes numbers of its own.
use crate::block::claims::{Claim, Extent, Refused};
use crate::block::loop_abi::*;
use crate::block::loop_channel::Backing;
use crate::block::loops::{self, FileId, Handle};
use crate::block::{stacked, BlockDevice, BlockError};
use crate::fs::vfs::held_names::HeldName;
use crate::syscall::errno::{EACCES, EBUSY, EEXIST, EINVAL, EIO, ENODEV, ENOSPC, ENXIO};
use crate::task::thread::{claim_for_kill, custody_word};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;

#[derive(Default)]
struct Shared {
    bytes: Mutex<Vec<u8>>,
    /// The bytes as of the last sync. The rest is lost when the file closes.
    durable: Mutex<Vec<u8>>,
    syncs: AtomicUsize,
    /// The next write fails.
    fail: AtomicBool,
    /// The next sync fails.
    fail_sync: AtomicBool,
    /// Writes and syncs find no room.
    full: AtomicBool,
    /// A sync waits, as on a frozen filesystem.
    frozen: AtomicBool,
    /// This many more calls find no memory.
    no_memory: AtomicUsize,
    /// How many of the calls may use the memory that is set aside for swap.
    paging: AtomicUsize,
    /// The threads that did I/O, and whether each was known as a worker.
    callers: Mutex<Vec<(ThreadId, bool)>>,
    closed: AtomicBool,
    /// Others than root may open the file.
    open_to_others: AtomicBool,
    /// Another descriptor can write the file.
    written_elsewhere: AtomicBool,
}

struct File(Arc<Shared>);

impl File {
    fn memory(&self) -> Result<(), BlockError> {
        let left = self.0.no_memory.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1));
        if left.is_ok() { Err(BlockError::OutOfMemory) } else { Ok(()) }
    }

    fn note(&self) {
        let caller = (std::thread::current().id(), stacked::is_worker(loops::thread_token()));
        self.0.callers.lock().unwrap().push(caller);
        self.0.paging.fetch_add(usize::from(crate::task::park::paging()), Ordering::SeqCst);
    }
}

impl Backing for File {
    fn read(&self, offset: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.note();
        self.memory()?;
        let bytes = self.0.bytes.lock().unwrap();
        let at = offset as usize;
        buf.copy_from_slice(bytes.get(at..at + buf.len()).ok_or(BlockError::IoError)?);
        Ok(())
    }
    fn write(&self, offset: u64, data: &[u8]) -> Result<(), BlockError> {
        self.note();
        self.memory()?;
        if self.0.fail.swap(false, Ordering::SeqCst) {
            return Err(BlockError::IoError);
        }
        if self.0.full.load(Ordering::SeqCst) {
            return Err(BlockError::BackingFull);
        }
        let mut bytes = self.0.bytes.lock().unwrap();
        let at = offset as usize;
        if bytes.len() < at + data.len() {
            bytes.resize(at + data.len(), 0);
        }
        bytes[at..at + data.len()].copy_from_slice(data);
        Ok(())
    }
    fn sync(&self) -> Result<(), BlockError> {
        self.note();
        self.0.syncs.fetch_add(1, Ordering::SeqCst);
        while self.0.frozen.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        self.memory()?;
        if self.0.fail_sync.swap(false, Ordering::SeqCst) {
            return Err(BlockError::IoError);
        }
        if self.0.full.load(Ordering::SeqCst) {
            return Err(BlockError::BackingFull);
        }
        *self.0.durable.lock().unwrap() = self.0.bytes.lock().unwrap().clone();
        Ok(())
    }
    fn size(&self) -> Result<u64, BlockError> {
        Ok(self.0.bytes.lock().unwrap().len() as u64)
    }
    fn private(&self) -> Result<bool, BlockError> {
        Ok(!self.0.open_to_others.load(Ordering::SeqCst))
    }
    fn written_elsewhere(&self) -> Result<bool, BlockError> {
        Ok(self.0.written_elsewhere.load(Ordering::SeqCst))
    }
    fn name(&self) -> Option<Arc<HeldName>> {
        Some(Arc::new(HeldName("/images/a")))
    }
}

impl Drop for File {
    fn drop(&mut self) {
        *self.0.bytes.lock().unwrap() = self.0.durable.lock().unwrap().clone();
        self.0.closed.store(true, Ordering::SeqCst);
    }
}

fn image(len: usize) -> Arc<Shared> {
    let shared = Arc::new(Shared::default());
    let bytes: Vec<u8> = (0..len).map(|at| (at / 512) as u8).collect();
    *shared.durable.lock().unwrap() = bytes.clone();
    *shared.bytes.lock().unwrap() = bytes;
    shared
}

const FILE: FileId = FileId { mount: 3, device: 1, inode: 2, on: None };

fn attach(number: u8, shared: &Arc<Shared>, settings: Settings) -> Result<(), i32> {
    loops::attach(number, File(shared.clone()), FILE, settings)
}

#[test]
fn what_sysfs_shows_of_a_device_follows_its_settings() {
    let device = opened(200);
    assert!(loops::shown(200).is_none(), "no file yet");
    let settings = Settings { offset: 512, size_limit: 1024, ..Settings::NEW };
    attach(200, &image(4096), settings).unwrap();
    let other = loops::open(200).unwrap();
    // With another open it is detached at the last close, and says so.
    loops::detach(200).unwrap();
    let (name, now) = loops::shown(200).unwrap();
    assert_eq!((name.unwrap().0, now.offset, now.size_limit, now.autoclear), ("/images/a", 512, 1024, true));
    drop((device, other));
    assert!(loops::shown(200).is_none());
}

/// Add device `number` and open it.
fn opened(number: u8) -> Handle {
    assert_eq!(loops::add(i64::from(number)), Ok(number));
    loops::open(number).unwrap()
}

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let start = std::time::Instant::now();
    while !done() {
        assert!(start.elapsed().as_secs() < 10, "{what}");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
fn k40_the_worker_does_the_io_at_the_files_offset() {
    let (node, shared) = (opened(10), image(16 * 512));
    assert_eq!((node.num_blocks(), node.block_size()), (0, 512));
    assert_eq!(node.read_blocks(0, 1, &mut [0; 512]), Err(BlockError::OutOfBounds));

    attach(10, &shared, Settings { offset: 1024, size_limit: 8 * 512, ..Settings::NEW }).unwrap();
    assert_eq!(node.num_blocks(), 8);
    let mut read = [0; 1024];
    node.read_blocks(3, 2, &mut read).unwrap();
    assert_eq!((read[0], read[1023]), (5, 6));
    node.write_blocks(7, 1, &[0xee; 512]).unwrap();
    assert_eq!(shared.bytes.lock().unwrap()[9 * 512..11 * 512], [[0xee; 512], [10; 512]].concat());
    assert_eq!(node.write_blocks(7, 2, &[0; 1024]), Err(BlockError::OutOfBounds));
    assert_eq!(node.read_blocks(u64::MAX, 2, &mut read), Err(BlockError::OutOfBounds));
    assert_eq!(node.read_blocks(0, 3, &mut read), Err(BlockError::IoError), "a buffer shorter than the request");
    node.flush().unwrap();
    assert_eq!(shared.syncs.load(Ordering::SeqCst), 1);

    let callers = shared.callers.lock().unwrap().clone();
    let here = std::thread::current().id();
    assert!(!callers.is_empty() && callers.iter().all(|&(id, worker)| id != here && worker), "{callers:?}");
    assert!(!stacked::is_worker(loops::thread_token()));
    assert!(node.stacked());
    loops::detach(10).unwrap();
    assert!(shared.closed.load(Ordering::SeqCst), "a detach returned with the file still held");
}

/// Data written before a detach is there after the next attach, and the two
/// attachments do not share cached blocks.
#[test]
fn k40_data_is_intact_after_a_detach_and_an_attach() {
    let (node, shared) = (opened(11), image(8 * 512));
    attach(11, &shared, Settings::NEW).unwrap();
    let first = (node.identity(), node.extent());
    node.write_blocks(2, 1, &[0xab; 512]).unwrap();
    loops::detach(11).unwrap();
    assert_eq!(node.num_blocks(), 0);
    assert_eq!(loops::detach(11), Err(ENXIO));

    attach(11, &shared, Settings::NEW).unwrap();
    assert_ne!(node.identity(), first.0, "the buffer cache is keyed by identity");
    assert_eq!(node.extent(), first.1, "claims exclude by extent");
    let mut read = [0; 512];
    node.read_block(2, &mut read).unwrap();
    assert_eq!(read, [0xab; 512]);
    loops::detach(11).unwrap();
}

/// A detach syncs the file, and says so when that fails. The device
/// was not flushed, so no earlier call could have.
#[test]
fn k40_a_detach_reports_a_failed_sync() {
    let (node, shared) = (opened(25), image(8 * 512));
    attach(25, &shared, Settings::NEW).unwrap();
    node.write_blocks(2, 1, &[0xab; 512]).unwrap();
    shared.fail_sync.store(true, Ordering::SeqCst);
    assert_eq!(loops::detach(25), Err(EIO));
    assert_eq!(loops::status(25).unwrap_err(), ENXIO, "the file stayed attached");

    attach(25, &shared, Settings::NEW).unwrap();
    node.write_blocks(2, 1, &[0xab; 512]).unwrap();
    shared.full.store(true, Ordering::SeqCst);
    assert_eq!(loops::detach(25), Err(ENOSPC), "the file's blocks are allocated by its sync");
}

/// A full filesystem refuses the blocks of an image. The writes say so, and the
/// next flush. The detach lost nothing, so it goes through, and what the file
/// had room for is in it.
#[test]
fn a_file_without_room_fails_its_writes_and_not_the_detach() {
    let (node, shared) = (opened(27), image(8 * 512));
    attach(27, &shared, Settings::NEW).unwrap();
    node.write_blocks(1, 1, &[0xcd; 512]).unwrap();
    shared.full.store(true, Ordering::SeqCst);
    assert_eq!(node.write_blocks(2, 1, &[0xab; 512]), Err(BlockError::BackingFull));
    shared.full.store(false, Ordering::SeqCst);
    assert_eq!(node.flush(), Err(BlockError::BackingFull));
    shared.full.store(true, Ordering::SeqCst);
    assert_eq!(node.write_blocks(2, 1, &[0xab; 512]), Err(BlockError::BackingFull));
    shared.full.store(false, Ordering::SeqCst);
    assert_eq!(loops::detach(27), Ok(()));
    let bytes = shared.bytes.lock().unwrap();
    assert_eq!((bytes[512], bytes[1024]), (0xcd, 2));
}

/// The sync that the device makes by itself, before the first write after 8 MiB,
/// fails for the bytes of the writers before. Defect: the device forgot them, and
/// a detach was a success.
#[test]
fn a_detach_tells_of_a_sync_that_failed_before_it() {
    const BLOCKS: usize = 8 << 11;
    let node = opened(120);
    let full = || {
        let shared = image((BLOCKS + 8) * 512);
        attach(120, &shared, Settings::NEW).unwrap();
        for at in (0..BLOCKS).step_by(128) {
            node.write_blocks(at as u64, 128, &[0xab; 128 * 512]).unwrap();
        }
        assert_eq!(shared.syncs.load(Ordering::SeqCst), 0);
        shared.fail_sync.store(true, Ordering::SeqCst);
        assert_eq!(node.write_blocks(0, 1, &[1; 512]), Err(BlockError::IoError));
        shared
    };
    let shared = full();
    assert_eq!(loops::detach(120), Err(EIO));
    assert_eq!(shared.syncs.load(Ordering::SeqCst), 2, "the bytes were forgotten");
    assert!(shared.durable.lock().unwrap()[..BLOCKS * 512].iter().all(|byte| *byte == 0xab));
    assert_eq!(loops::status(120).unwrap_err(), ENXIO, "the file stayed attached");

    // A write between them, whose sync works, does not hide it.
    full();
    node.write_blocks(0, 1, &[1; 512]).unwrap();
    assert_eq!(loops::detach(120), Err(EIO));

    // A flush tells it, and then nothing is left to say.
    full();
    assert_eq!((node.flush(), node.flush()), (Err(BlockError::IoError), Ok(())));
    assert_eq!(loops::detach(120), Ok(()));
}

/// Many threads share one device: each request gets its own answer.
#[test]
fn k40_concurrent_requests_do_not_mix() {
    let (node, shared) = (opened(12), image(64 * 512));
    attach(12, &shared, Settings::NEW).unwrap();
    std::thread::scope(|scope| {
        for thread in 0..8u8 {
            let node = &node;
            scope.spawn(move || {
                for round in 0..200u8 {
                    let block = u64::from(thread) * 8 + u64::from(round % 8);
                    let bytes = [thread ^ round; 512];
                    node.write_block(block, &bytes).unwrap();
                    let mut read = [0; 512];
                    node.read_block(block, &mut read).unwrap();
                    assert_eq!(read, bytes);
                }
            });
        }
    });
    loops::detach(12).unwrap();
}

#[test]
fn k40_a_mounted_device_keeps_its_file_and_geometry() {
    let (node, shared) = (opened(13), image(8 * 512));
    attach(13, &shared, Settings::NEW).unwrap();
    let mounted = loops::attached(13).unwrap();
    let mount = Claim::mount(mounted.extent()).unwrap();

    assert_eq!(attach(13, &shared, Settings::NEW), Err(EBUSY));
    assert_eq!(loops::detach(13), Err(EBUSY));
    let status = loops::status(13).unwrap();
    assert_eq!(status.flags & LO_FLAGS_AUTOCLEAR, 0, "a refused detach left the device marked");
    assert_eq!(loops::set_status(13, &Info64 { offset: 512, ..status }, 0), Err(EBUSY));
    assert_eq!(loops::set_block_size(13, 4096, 0), Err(EBUSY));
    // What does not move a block is allowed.
    loops::set_status(13, &Info64 { file_name: [b'n'; 64], ..status }, 0).unwrap();
    let identity = mounted.identity();
    shared.bytes.lock().unwrap().resize(12 * 512, 0);
    loops::set_capacity(13, 0).unwrap();
    assert_eq!((mounted.num_blocks(), mounted.identity()), (12, identity));
    shared.bytes.lock().unwrap().truncate(4 * 512);
    assert_eq!(loops::set_capacity(13, 0), Err(EBUSY));
    assert_eq!(mounted.num_blocks(), 12);
    assert_eq!(mounted.read_block(6, &mut [0; 512]), Err(BlockError::IoError), "a read past the file's end");

    drop((mount, mounted));
    loops::set_capacity(13, 0).unwrap();
    assert_eq!(node.num_blocks(), 4);
    assert_ne!(node.identity(), identity);
    loops::detach(13).unwrap();
}

/// A partition of a loop device is a part of its blocks as they were when it
/// was opened, and never of others of the file.
#[test]
fn a_device_in_use_does_not_move() {
    let shared = image(64 * 512);
    let _node = opened(63);
    attach(63, &shared, Settings::NEW).unwrap();
    let status = loops::status(63).unwrap();
    // Sectors 8 to 15 as a partition that is open for writing.
    let part = loops::attached(63).unwrap();
    let claim = Claim::writer(Extent { first: 8, sectors: 8, ..part.extent() }).unwrap();
    for own in [0, 1] {
        assert_eq!(loops::set_status(63, &Info64 { offset: 4096, ..status }, own), Err(EBUSY));
        assert_eq!(loops::set_status(63, &Info64 { size_limit: 4096, ..status }, own), Err(EBUSY));
        assert_eq!(loops::set_block_size(63, 4096, own), Err(EBUSY));
    }
    part.write_block(8, &[0xaa; 512]).unwrap();
    assert_eq!(shared.bytes.lock().unwrap()[8 * 512], 0xaa);
    // The node, open for writing by the caller, and by another.
    drop(claim);
    let mine = Claim::writer(part.extent()).unwrap();
    let other = Claim::writer(part.extent()).unwrap();
    assert_eq!(loops::set_status(63, &Info64 { offset: 4096, ..status }, 1), Err(EBUSY));
    drop(other);
    loops::set_status(63, &Info64 { offset: 4096, ..status }, 1).unwrap();
    drop(mine);
    // One that was open for reading has ended.
    assert_eq!(part.read_block(8, &mut [0; 512]), Err(BlockError::OutOfBounds));
    assert_eq!(part.num_blocks(), 0);
    let mut bytes = [0; 512];
    loops::attached(63).unwrap().read_block(8, &mut bytes).unwrap();
    assert_eq!(bytes[0], 16);
    loops::set_status(63, &status, 0).unwrap();
    drop(part);
    loops::detach(63).unwrap();
}

/// swapoff(2) and then umount(2) of the file's filesystem.
#[test]
fn a_device_that_was_given_up_has_closed_its_file() {
    let shared = image(4 * 512);
    let node = opened(64);
    attach(64, &shared, Settings { autoclear: true, ..Settings::NEW }).unwrap();
    node.write_block(0, &[1; 512]).unwrap();
    // The worker takes its time.
    shared.frozen.store(true, Ordering::SeqCst);
    drop(node);
    assert!(!shared.closed.load(Ordering::SeqCst));
    let asked = AtomicUsize::new(0);
    loops::wait_closed(64, || asked.fetch_add(1, Ordering::SeqCst) == 3);
    assert_eq!(asked.load(Ordering::SeqCst), 4, "a kill did not end the wait");
    let thawed = shared.clone();
    loops::wait_closed(64, move || {
        thawed.frozen.store(false, Ordering::SeqCst);
        false
    });
    assert!(shared.closed.load(Ordering::SeqCst));
}

/// losetup(8): a device in use when it is detached "is marked by autoclear
/// flag and destroyed later".
#[test]
fn k40_a_detach_with_other_opens_waits_for_the_last_close() {
    let (node, shared) = (opened(14), image(4 * 512));
    attach(14, &shared, Settings::NEW).unwrap();
    let other = loops::open(14).unwrap();
    loops::detach(14).unwrap();
    assert_eq!(loops::status(14).unwrap().flags, LO_FLAGS_AUTOCLEAR);
    other.write_block(0, &[7; 512]).unwrap();
    drop(node);
    other.write_block(1, &[8; 512]).unwrap();
    assert!(!shared.closed.load(Ordering::SeqCst));
    drop(other);
    wait_for("the last close did not detach the device", || shared.closed.load(Ordering::SeqCst));
    assert!(loops::attached(14).is_none());
    assert!(shared.syncs.load(Ordering::SeqCst) > 0, "the file was not synced as it was detached");
}

#[test]
fn k40_autoclear_waits_for_a_mount_too() {
    let (node, shared) = (opened(15), image(4 * 512));
    attach(15, &shared, Settings { autoclear: true, ..Settings::NEW }).unwrap();
    let mounted = loops::attached(15).unwrap();
    drop(node);
    mounted.read_block(0, &mut [0; 512]).unwrap();
    assert!(!shared.closed.load(Ordering::SeqCst));
    drop(mounted);
    wait_for("the unmount did not detach the device", || shared.closed.load(Ordering::SeqCst));
}

/// loop(4) ties autoclear to the last close, so an open right after it does not
/// keep the file, whatever the worker is doing meanwhile.
#[test]
fn k40_an_open_after_the_last_close_does_not_find_the_file() {
    let (node, shared) = (opened(45), image(4 * 512));
    attach(45, &shared, Settings { autoclear: true, ..Settings::NEW }).unwrap();
    // The worker is held in a sync, so it cannot see the last close before the
    // next open.
    shared.frozen.store(true, Ordering::SeqCst);
    let view = loops::view(45);
    let busy = std::thread::spawn(move || view.flush());
    wait_for("the worker did not get the flush", || shared.syncs.load(Ordering::SeqCst) == 1);
    drop(node);
    let node = loops::open(45).unwrap();
    let found = (loops::status(45).err(), node.num_blocks());
    let next = image(8 * 512);
    let early = attach(45, &next, Settings::NEW);
    shared.frozen.store(false, Ordering::SeqCst);
    assert_eq!(found, (Some(ENXIO), 0));
    assert_eq!(node.read_block(0, &mut [0; 512]), Err(BlockError::OutOfBounds));
    assert_eq!(early, Err(EBUSY), "the last file is still being closed");
    assert_eq!(busy.join().unwrap(), Ok(()), "a request from before the close");

    wait_for("the worker did not close the file", || attach(45, &next, Settings::NEW).is_ok());
    assert!(shared.closed.load(Ordering::SeqCst));
    assert_eq!((node.num_blocks(), loops::status(45).unwrap().flags), (8, 0));
    loops::detach(45).unwrap();
}

/// A page fault is not in a syscall, so a SIGKILL could take its thread as it
/// waits here, and the device's turn with it.
#[test]
fn k40_a_kill_waits_for_a_request_to_end() {
    let (node, shared) = (opened(46), image(4 * 512));
    attach(46, &shared, Settings::NEW).unwrap();
    shared.frozen.store(true, Ordering::SeqCst);
    let (send, word) = std::sync::mpsc::channel();
    let view = loops::view(46);
    let caller = std::thread::spawn(move || {
        send.send(custody_word()).unwrap();
        view.flush()
    });
    let word = word.recv().unwrap();
    wait_for("the worker did not get the flush", || shared.syncs.load(Ordering::SeqCst) == 1);
    let taken = claim_for_kill(&word);
    shared.frozen.store(false, Ordering::SeqCst);
    assert_eq!(caller.join().unwrap(), Ok(()));
    assert!(!taken, "a kill took the thread that has the device's turn");
    assert!(claim_for_kill(&word), "the request ended and the kill still waits");

    // A thread that a kill took first does not begin a request, and its error
    // is not the device's: BreenFS fails a mount for one of those.
    let view = loops::view(46);
    let refused = std::thread::spawn(move || {
        assert!(claim_for_kill(&custody_word()));
        view.read_block(0, &mut [0; 512])
    });
    assert_eq!(refused.join().unwrap(), Err(BlockError::KillClaimed));
    assert_eq!(node.read_block(0, &mut [0; 512]), Ok(()));
    loops::detach(46).unwrap();
}

#[test]
fn k40_control_requests_add_find_and_remove_devices() {
    assert_eq!(loops::add(20), Ok(20));
    assert_eq!(loops::add(20), Err(EEXIST));
    assert_eq!(loops::add(-1), Err(EINVAL));
    assert_eq!(loops::add(256), Err(EINVAL));
    assert_eq!(loops::remove(21), Err(ENODEV));
    assert_eq!(loops::remove(-1), Err(EINVAL));

    let node = loops::open(20).unwrap();
    assert_eq!(loops::remove(20), Err(EBUSY), "an open device");
    let shared = image(512);
    attach(20, &shared, Settings::NEW).unwrap();
    drop(node);
    assert_eq!(loops::remove(20), Err(EBUSY), "an attached device");
    assert!(loops::numbers().unwrap().contains(&20));
    let node = loops::open(20).unwrap();
    loops::detach(20).unwrap();
    drop(node);
    assert_eq!(loops::remove(20), Ok(20));
    assert!(loops::open(20).is_none());

    // GET_FREE gives the first device without a file. No other test has a
    // number as low as this one.
    assert_eq!(loops::add(5), Ok(5));
    assert_eq!(loops::get_free(), Ok(5));
    assert!(loops::open(5).is_some());
    assert_eq!(loops::status(5).err(), Some(ENXIO));
}

#[test]
fn k40_a_read_only_device_refuses_writes() {
    let (node, shared) = (opened(22), image(4 * 512));
    attach(22, &shared, Settings { read_only: true, ..Settings::NEW }).unwrap();
    assert!(node.is_read_only());
    assert_eq!(node.write_block(0, &[1; 512]), Err(BlockError::IoError));
    assert_eq!(shared.bytes.lock().unwrap()[0], 0);
    loops::detach(22).unwrap();
}

/// A device's worker writes past the dirty limit's queue, so it syncs the
/// file itself before the unsynced bytes grow without bound. A write that
/// failed is reported again by the next flush, once.
#[test]
fn k40_the_worker_bounds_unsynced_writes_and_keeps_an_error_for_the_flush() {
    let (node, shared) = (opened(23), image(0));
    shared.bytes.lock().unwrap().resize(32 << 20, 0);
    attach(23, &shared, Settings::NEW).unwrap();
    let mebibyte = vec![1; 1 << 20];
    for at in 0..20 {
        node.write_blocks(at * 2048, 2048, &mebibyte).unwrap();
    }
    assert_eq!(shared.syncs.load(Ordering::SeqCst), 2, "20 MiB at one sync for each 8 MiB");

    shared.fail.store(true, Ordering::SeqCst);
    assert_eq!(node.write_block(0, &[1; 512]), Err(BlockError::IoError));
    assert_eq!(node.flush(), Err(BlockError::IoError));
    assert_eq!(node.flush(), Ok(()));
    loops::detach(23).unwrap();
}

/// The sync of swap's writes can have little memory, so there are more of them.
#[test]
fn k41_the_worker_syncs_swaps_writes_more_often() {
    let (_node, shared) = (opened(29), image(0));
    shared.bytes.lock().unwrap().resize(4 << 20, 0);
    loops::attach(29, File(shared.clone()), FileId { mount: 0x6d, ..FILE }, Settings::NEW).unwrap();
    let swap = Claim::swap(loops::extent(29)).unwrap();
    let device = loops::attached(29).unwrap();
    for at in 0..1024 {
        device.write_blocks(at * 8, 8, &[1; 4096]).unwrap();
    }
    assert_eq!(shared.syncs.load(Ordering::SeqCst), 3, "4 MiB at one sync after each 1 MiB but the last");

    // The write before it is done when a sync finds no memory, and the next is
    // not made, as the pages written wait for that sync.
    shared.no_memory.store(2, Ordering::SeqCst);
    let calls = shared.callers.lock().unwrap().len();
    for _ in 0..2 {
        assert_eq!(device.write_blocks(0, 8, &[2; 4096]), Err(BlockError::OutOfMemory));
    }
    assert_eq!(shared.callers.lock().unwrap().len(), calls + 2, "a write reached the file");
    assert_eq!(shared.bytes.lock().unwrap()[0], 1);
    assert_eq!(device.write_blocks(0, 8, &[2; 4096]), Ok(()));
    assert_eq!(shared.syncs.load(Ordering::SeqCst), 6, "the two that found no memory, and one more");
    assert_eq!(device.flush(), Ok(()), "a write made again is not a lost one");
    drop((device, swap));
    loops::detach(29).unwrap();
}

#[test]
fn k40_a_block_size_change_starts_a_new_cache_identity() {
    let (node, shared) = (opened(24), image(16 * 512));
    assert_eq!(loops::set_block_size(24, 512, 0), Err(ENXIO));
    assert_eq!(loops::set_block_size(24, 3000, 0), Err(ENXIO));
    attach(24, &shared, Settings::NEW).unwrap();
    let identity = node.identity();
    loops::set_block_size(24, 4096, 0).unwrap();
    assert_eq!((node.block_size(), node.num_blocks()), (4096, 2));
    assert_ne!(node.identity(), identity);
    assert_eq!(loops::set_block_size(24, 8192, 0), Err(EINVAL));
    loops::detach(24).unwrap();
}

/// A transfer reads the block size and then names blocks by it. One that keeps
/// its view stays at the bytes it began with when the device is changed.
#[test]
fn k40_a_view_keeps_its_geometry() {
    let (_node, shared) = (opened(26), image(16 * 512));
    assert_eq!((loops::view(26).num_blocks(), loops::view(26).block_size()), (0, 512));
    attach(26, &shared, Settings { block_size: 4096, ..Settings::NEW }).unwrap();
    let view = loops::view(26);
    loops::set_block_size(26, 512, 0).unwrap();
    let status = loops::status(26).unwrap();
    loops::set_status(26, &Info64 { offset: 512, ..status }, 0).unwrap();

    assert_eq!((view.block_size(), view.num_blocks()), (4096, 2));
    view.write_block(1, &[0xcd; 4096]).unwrap();
    assert_eq!(shared.bytes.lock().unwrap()[8 * 512..], [0xcd; 4096]);
    assert_eq!((loops::view(26).block_size(), loops::view(26).num_blocks()), (512, 15));

    // It does not keep the file, nor write to a later one.
    loops::detach(26).unwrap();
    assert!(shared.closed.load(Ordering::SeqCst));
    attach(26, &shared, Settings::NEW).unwrap();
    assert_eq!(view.write_block(1, &[0; 4096]), Err(BlockError::DeviceNotReady));
    loops::detach(26).unwrap();
}

/// Two filesystems on the same bytes of one file would each write them.
#[test]
fn k40_a_part_of_a_file_is_mounted_through_one_device() {
    let file = FileId { mount: 0x51, device: 1, inode: 9, on: None };
    let shared = image(16 * 512);
    let window = |offset, sectors: u64| Settings { offset, size_limit: sectors * 512, ..Settings::NEW };
    let attach = |number, id, settings| loops::attach(number, File(shared.clone()), id, settings);
    let nodes = [30, 31, 32, 33, 34].map(opened);
    attach(30, file, window(0, 8)).unwrap();
    attach(31, file, window(7 * 512, 8)).unwrap();
    attach(32, file, window(8 * 512, 8)).unwrap();
    // The same inode number on another filesystem, and the same file with
    // another device number in its stat, as a bind can show.
    attach(33, FileId { mount: 0x52, ..file }, window(0, 8)).unwrap();
    attach(34, FileId { device: 2, ..file }, window(0, 8)).unwrap();

    let mounted = Claim::mount(loops::extent(30)).unwrap();
    assert_eq!(loops::sole_mount(30), Ok(()));
    assert_eq!([31, 32, 33, 34].map(loops::sole_mount), [Err(EBUSY), Ok(()), Ok(()), Err(EBUSY)]);

    // Neither grows into the other.
    let second = Claim::mount(loops::extent(32)).unwrap();
    let status = loops::status(30).unwrap();
    drop(mounted);
    loops::set_status(30, &Info64 { size_limit: 0, ..status }, 0).unwrap();
    assert_eq!(loops::sole_mount(30), Err(EBUSY));
    drop(second);
    assert_eq!(loops::sole_mount(30), Ok(()));

    // A swap area writes its bytes as a mount does.
    let swap = Claim::swap(loops::extent(32)).unwrap();
    assert_eq!([30, 32].map(loops::sole_mount), [Err(EBUSY), Ok(())]);
    drop(swap);
    for number in 30..=34 {
        loops::detach(number).unwrap();
    }
    drop(nodes);
}

/// Another device with the same bytes could change a page that is in swap, or
/// show it to whoever may read that device. One that is only attached counts,
/// since it can be opened later.
#[test]
fn k41_no_other_device_has_the_bytes_of_a_swap_area() {
    let file = FileId { mount: 0x67, device: 1, inode: 9, on: None };
    let shared = image(16 * 512);
    let window = |offset, sectors: u64| Settings { offset, size_limit: sectors * 512, ..Settings::NEW };
    let attach = |number, settings| loops::attach(number, File(shared.clone()), file, settings);
    let _nodes = [50, 51, 52].map(opened);
    attach(50, window(0, 8)).unwrap();
    for read_only in [false, true] {
        attach(51, Settings { read_only, ..window(7 * 512, 8) }).unwrap();
        assert_eq!(loops::sole_swap(50), Err(EBUSY), "read_only {read_only}");
        loops::detach(51).unwrap();
    }
    attach(51, window(8 * 512, 4)).unwrap();
    let swap = Claim::swap(loops::extent(50)).unwrap();
    assert_eq!(loops::sole_swap(50), Ok(()));

    // Nor does one get them while the area is on.
    for read_only in [false, true] {
        assert_eq!(attach(52, Settings { read_only, ..window(0, 1) }), Err(EBUSY), "read_only {read_only}");
    }
    let status = loops::status(51).unwrap();
    assert_eq!(loops::set_status(51, &Info64 { offset: 7 * 512, ..status }, 0), Err(EBUSY));
    loops::set_status(51, &Info64 { offset: 9 * 512, ..status }, 0).unwrap();
    drop(swap);
    attach(52, window(0, 1)).unwrap();
    let _: [(); 3] = [50, 51, 52].map(|number| loops::detach(number).unwrap());
}

/// A device grows when its file does, which must not reach a swap area's bytes.
#[test]
fn k41_a_device_does_not_grow_into_a_swap_area() {
    let file = FileId { mount: 0x68, device: 1, inode: 9, on: None };
    let shared = image(4 * 512);
    let nodes = [53, 54].map(opened);
    let attach = |number, settings| loops::attach(number, File(shared.clone()), file, settings);
    attach(53, Settings::NEW).unwrap();
    shared.bytes.lock().unwrap().resize(8 * 512, 0);
    attach(54, Settings { offset: 4 * 512, ..Settings::NEW }).unwrap();
    let swap = Claim::swap(loops::extent(54)).unwrap();
    assert_eq!(loops::sole_swap(54), Ok(()));
    assert_eq!(loops::set_capacity(53, 0), Err(EBUSY));
    assert_eq!(nodes[0].num_blocks(), 4);
    drop(swap);
    loops::set_capacity(53, 0).unwrap();
    assert_eq!(nodes[0].num_blocks(), 8);
    let _: [(); 2] = [53, 54].map(|number| loops::detach(number).unwrap());
}

/// A write to a device that was detached can still be on its way to the file.
#[test]
fn k41_a_device_that_closes_the_file_still_has_its_bytes() {
    let file = FileId { mount: 0x6b, device: 1, inode: 9, on: None };
    let shared = image(512);
    let nodes = [57, 58].map(opened);
    for number in [57, 58] {
        loops::attach(number, File(shared.clone()), file, Settings::NEW).unwrap();
    }
    nodes[1].write_block(0, &[1; 512]).unwrap();
    shared.frozen.store(true, Ordering::SeqCst);
    let detached = std::thread::spawn(|| loops::detach(58));
    wait_for("the detach did not sync the file", || shared.syncs.load(Ordering::SeqCst) == 1);
    let closing = loops::sole_swap(57);
    shared.frozen.store(false, Ordering::SeqCst);
    detached.join().unwrap().unwrap();
    assert_eq!((closing, loops::sole_swap(57)), (Err(EBUSY), Ok(())));
    loops::detach(57).unwrap();
}

/// Swap makes a request that the file had no memory for again itself. Others
/// wait for the device's next request, so this one does not wait here.
#[test]
fn k41_swap_without_memory_is_answered_at_once() {
    let (_node, shared) = (opened(56), image(8 * 512));
    loops::attach(56, File(shared.clone()), FileId { mount: 0x6a, ..FILE }, Settings::NEW).unwrap();
    let swap = Claim::swap(loops::extent(56)).unwrap();
    let device = loops::attached(56).unwrap();
    shared.no_memory.store(1, Ordering::SeqCst);
    assert_eq!(device.write_blocks(0, 1, &[7; 512]), Err(BlockError::OutOfMemory));
    assert_eq!(device.write_blocks(0, 1, &[7; 512]), Ok(()));
    assert_eq!(device.flush(), Ok(()), "a write made again is not a lost one");
    shared.no_memory.store(1, Ordering::SeqCst);
    let mut bytes = [0; 512];
    assert_eq!(device.read_blocks(0, 1, &mut bytes), Err(BlockError::OutOfMemory));
    assert_eq!(device.read_blocks(0, 1, &mut bytes), Ok(()));
    assert_eq!(bytes, [7; 512]);
    let calls = shared.callers.lock().unwrap().len();
    assert_eq!((calls, shared.paging.load(Ordering::SeqCst)), (5, 5), "a call without the memory set aside for swap");
    drop((device, swap));
    loops::detach(56).unwrap();
}

/// Whoever can read the file can read each page that goes to swap in it.
#[test]
fn k41_a_file_open_to_others_is_not_for_swap() {
    let (_node, shared) = (opened(55), image(4 * 512));
    loops::attach(55, File(shared.clone()), FileId { mount: 0x69, ..FILE }, Settings::NEW).unwrap();
    shared.open_to_others.store(true, Ordering::SeqCst);
    assert_eq!(loops::sole_swap(55), Err(EACCES));
    shared.open_to_others.store(false, Ordering::SeqCst);
    assert_eq!(loops::sole_swap(55), Ok(()));
    loops::detach(55).unwrap();
}

/// The file's mode does not stop a descriptor opened before it was root's.
#[test]
fn k41_a_file_that_another_can_write_is_not_for_swap() {
    let (_node, shared) = (opened(59), image(4 * 512));
    loops::attach(59, File(shared.clone()), FileId { mount: 0x6c, ..FILE }, Settings::NEW).unwrap();
    shared.written_elsewhere.store(true, Ordering::SeqCst);
    assert_eq!(loops::sole_swap(59), Err(EBUSY));
    shared.written_elsewhere.store(false, Ordering::SeqCst);
    assert_eq!(loops::sole_swap(59), Ok(()));
    loops::detach(59).unwrap();
}

/// mkfs(8) has the device alone, and the file can have others (mkfs.breenfs(8)).
#[test]
fn an_exclusive_writer_is_that_of_one_device() {
    let nodes = [73, 74].map(opened);
    let shared = image(16 * 512);
    for number in [73, 74] {
        loops::attach(number, File(shared.clone()), FileId { mount: 0x55, device: 1, inode: 9, on: None }, Settings::NEW).unwrap();
    }
    let sole = Claim::sole(loops::extent(73)).unwrap();
    assert_eq!(Claim::mount(loops::extent(73)).unwrap_err(), Refused::Busy);
    drop(Claim::mount(loops::extent(74)).unwrap());
    assert_eq!(loops::sole_mount(74), Ok(()));
    drop((sole, nodes));
    let _: [(); 2] = [73, 74].map(|number| loops::detach(number).unwrap());
}

#[test]
fn k40_a_mounted_device_does_not_grow_into_another() {
    let file = FileId { mount: 0x53, device: 1, inode: 9, on: None };
    let shared = image(4 * 512);
    let nodes = [35, 36].map(opened);
    let attach = |number, settings| loops::attach(number, File(shared.clone()), file, settings);
    attach(35, Settings::NEW).unwrap();
    shared.bytes.lock().unwrap().resize(8 * 512, 0);
    attach(36, Settings { offset: 4 * 512, ..Settings::NEW }).unwrap();
    let _mounts = [35, 36].map(|number| Claim::mount(loops::extent(number)).unwrap());
    assert_eq!([35, 36].map(loops::sole_mount), [Ok(()); 2]);
    assert_eq!(loops::set_capacity(35, 0), Err(EBUSY));
    assert_eq!(nodes[0].num_blocks(), 4);
    drop(_mounts);
    let _: [(); 2] = [35, 36].map(|number| loops::detach(number).unwrap());
}

/// Two that cannot be written share a file: neither changes it.
#[test]
fn k40_read_only_devices_share_a_file() {
    let file = FileId { mount: 0x54, device: 1, inode: 9, on: None };
    let shared = image(4 * 512);
    let _nodes = [37, 38, 39].map(opened);
    for (number, read_only) in [(37, true), (38, true), (39, false)] {
        loops::attach(number, File(shared.clone()), file, Settings { read_only, ..Settings::NEW }).unwrap();
    }
    let mounted = Claim::mount(loops::extent(37)).unwrap();
    assert_eq!([38, 39].map(loops::sole_mount), [Ok(()), Err(EBUSY)]);
    drop(mounted);
    let _: [(); 3] = [37, 38, 39].map(|number| loops::detach(number).unwrap());
}

/// BLKROSET is about the file the device has.
#[test]
fn k40_a_read_only_mark_goes_with_the_file() {
    let (_node, shared) = (opened(28), image(512));
    assert_eq!(loops::mark_read_only(28, true), Err(ENXIO));
    attach(28, &shared, Settings::NEW).unwrap();
    assert!(!loops::marked_read_only(28));
    loops::mark_read_only(28, true).unwrap();
    assert!(loops::marked_read_only(28));
    loops::detach(28).unwrap();
    attach(28, &shared, Settings::NEW).unwrap();
    assert!(!loops::marked_read_only(28));
    loops::detach(28).unwrap();
    assert_eq!((loops::number_of(loops::extent(28).disk), loops::number_of(28)), (Some(28), None));
}

/// The file's filesystem can be frozen as a detach syncs it. The other devices
/// go on meanwhile, and the file is still open.
#[test]
fn k40_a_detach_that_waits_holds_up_no_other_device() {
    let (node, shared) = (opened(40), image(512));
    let _other = opened(41);
    attach(40, &shared, Settings::NEW).unwrap();
    node.write_block(0, &[1; 512]).unwrap();
    shared.frozen.store(true, Ordering::SeqCst);
    let detached = std::thread::spawn(|| loops::detach(40));
    wait_for("the detach did not sync the file", || shared.syncs.load(Ordering::SeqCst) == 1);
    let closed = shared.clone();

    let elsewhere = std::thread::spawn(move || {
        let shared = image(512);
        attach(41, &shared, Settings::NEW).unwrap();
        loops::status(41).unwrap();
        loops::detach(41).unwrap();
        (loops::status(40).unwrap_err(), attach(40, &shared, Settings::NEW), closed.closed.load(Ordering::SeqCst))
    });
    let start = std::time::Instant::now();
    while !elsewhere.is_finished() && start.elapsed().as_secs() < 5 {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let waited = !elsewhere.is_finished();
    shared.frozen.store(false, Ordering::SeqCst);
    detached.join().unwrap().unwrap();
    let answers = elsewhere.join().unwrap();
    assert!(!waited, "another device waited for the detach");
    assert_eq!(answers, (ENXIO, Err(EBUSY), false));
    attach(40, &shared, Settings::NEW).unwrap();
    loops::detach(40).unwrap();
}

/// Its number is not given up while the last file is being closed: a device
/// added there would not take a file.
#[test]
fn k40_a_device_is_not_removed_while_it_closes_its_file() {
    let (node, shared) = (opened(43), image(512));
    attach(43, &shared, Settings { autoclear: true, ..Settings::NEW }).unwrap();
    node.write_block(0, &[1; 512]).unwrap();
    shared.frozen.store(true, Ordering::SeqCst);
    drop(node);
    wait_for("the last close did not sync the file", || shared.syncs.load(Ordering::SeqCst) == 1);
    let removed = loops::remove(43);
    shared.frozen.store(false, Ordering::SeqCst);
    assert_eq!(removed, Err(EBUSY));
    wait_for("the device kept its file", || loops::remove(43).is_ok());
}

/// A sync can wait for a thaw, so a device that did not write does not ask.
#[test]
fn k40_a_file_that_was_not_written_is_closed_without_a_sync() {
    let (node, shared) = (opened(44), image(512));
    attach(44, &shared, Settings::NEW).unwrap();
    node.read_block(0, &mut [0; 512]).unwrap();
    loops::detach(44).unwrap();
    assert_eq!((shared.syncs.load(Ordering::SeqCst), shared.closed.load(Ordering::SeqCst)), (0, true));
}

/// The filesystem on the device fails for good on a write error, and memory
/// comes back, so the worker outlasts a shortage.
#[test]
fn k40_a_memory_shortage_is_waited_out() {
    let (node, shared) = (opened(42), image(8 * 512));
    attach(42, &shared, Settings::NEW).unwrap();
    for refusals in [1, 5000] {
        shared.no_memory.store(refusals, Ordering::SeqCst);
        assert_eq!(node.write_block(1, &[7; 512]), Ok(()), "a write after {refusals} refusals");
        shared.no_memory.store(refusals, Ordering::SeqCst);
        assert_eq!(node.flush(), Ok(()), "a flush after {refusals} refusals");
        shared.no_memory.store(refusals, Ordering::SeqCst);
        assert_eq!(node.read_block(1, &mut [0; 512]), Ok(()), "a read after {refusals} refusals");
    }
    loops::detach(42).unwrap();
    assert_eq!(shared.paging.load(Ordering::SeqCst), 0, "a mounted device used the memory set aside for swap");
    assert_eq!(shared.bytes.lock().unwrap()[512..1024], [7; 512]);
}

/// Defect: any BreenFS mount took the memory set aside for swap for its commits, and
/// had a process ended for them, when swap was in a file of another one. The mounts
/// that serve swap are the one that holds the file and those further down. A swapon
/// that has its claim and is not finished counts for none: it can still fail.
#[test]
fn a_mount_serves_swap_only_if_pages_go_through_it() {
    // Swap is a file of 0x71, which is on device 71, a file of 0x72. 0x73 holds a
    // file of no concern to swap.
    let _nodes = [70, 71, 72].map(opened);
    for (number, mount, on) in [(70, 0x71, Some(71)), (71, 0x72, None), (72, 0x73, None)] {
        loops::attach(number, File(image(512)), FileId { mount, on, ..FILE }, Settings::NEW).unwrap();
    }
    let serving = |area| [0x71, 0x72, 0x73].map(|mount| loops::serves_swap(mount, |number| Some(number) == area));
    assert_eq!(serving(None), [false; 3]);
    // Device 70 is an area, and a swapon of device 72 is at work.
    let claims = [70, 72].map(|number| Claim::swap(loops::extent(number)).unwrap());
    assert_eq!(serving(Some(70)), [true, true, false]);
    drop(claims);
    assert_eq!(serving(None), [false; 3]);
    let _: [(); 3] = [70, 71, 72].map(|number| loops::detach(number).unwrap());
}
