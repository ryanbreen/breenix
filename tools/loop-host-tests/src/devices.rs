//! Loop devices over a backing file in memory. The registry of devices is one
//! for the process, so each test takes numbers of its own.
use crate::block::claims::Claim;
use crate::block::loop_abi::*;
use crate::block::loop_channel::Backing;
use crate::block::loops::{self, FileId, Handle};
use crate::block::{stacked, BlockDevice, BlockError};
use crate::syscall::errno::{EBUSY, EEXIST, EINVAL, ENODEV, ENXIO};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;

#[derive(Default)]
struct Shared {
    bytes: Mutex<Vec<u8>>,
    syncs: AtomicUsize,
    /// The next write fails.
    fail: AtomicBool,
    /// The threads that did I/O, and whether each was known as a worker.
    callers: Mutex<Vec<(ThreadId, bool)>>,
    closed: AtomicBool,
}

struct File(Arc<Shared>);

impl File {
    fn note(&self) {
        let caller = (std::thread::current().id(), stacked::is_worker(loops::thread_token()));
        self.0.callers.lock().unwrap().push(caller);
    }
}

impl Backing for File {
    fn read(&self, offset: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        self.note();
        let bytes = self.0.bytes.lock().unwrap();
        let at = offset as usize;
        buf.copy_from_slice(bytes.get(at..at + buf.len()).ok_or(BlockError::IoError)?);
        Ok(())
    }
    fn write(&self, offset: u64, data: &[u8]) -> Result<(), BlockError> {
        self.note();
        if self.0.fail.swap(false, Ordering::SeqCst) {
            return Err(BlockError::IoError);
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
        Ok(())
    }
    fn size(&self) -> Result<u64, BlockError> {
        Ok(self.0.bytes.lock().unwrap().len() as u64)
    }
}

impl Drop for File {
    fn drop(&mut self) {
        self.0.closed.store(true, Ordering::SeqCst);
    }
}

fn image(len: usize) -> Arc<Shared> {
    let shared = Arc::new(Shared::default());
    *shared.bytes.lock().unwrap() = (0..len).map(|at| (at / 512) as u8).collect();
    shared
}

const FILE: FileId = FileId { device: 1, inode: 2 };

fn attach(number: u8, shared: &Arc<Shared>, settings: Settings) -> Result<(), i32> {
    loops::attach(number, File(shared.clone()), FILE, settings)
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
    assert_eq!(loops::set_status(13, &Info64 { offset: 512, ..status }), Err(EBUSY));
    assert_eq!(loops::set_block_size(13, 4096), Err(EBUSY));
    // What does not move a block is allowed.
    loops::set_status(13, &Info64 { file_name: [b'n'; 64], ..status }).unwrap();
    let identity = mounted.identity();
    shared.bytes.lock().unwrap().resize(12 * 512, 0);
    loops::set_capacity(13).unwrap();
    assert_eq!((mounted.num_blocks(), mounted.identity()), (12, identity));
    shared.bytes.lock().unwrap().truncate(4 * 512);
    assert_eq!(loops::set_capacity(13), Err(EBUSY));
    assert_eq!(mounted.num_blocks(), 12);
    assert_eq!(mounted.read_block(6, &mut [0; 512]), Err(BlockError::IoError), "a read past the file's end");

    drop((mount, mounted));
    loops::set_capacity(13).unwrap();
    assert_eq!(node.num_blocks(), 4);
    assert_ne!(node.identity(), identity);
    loops::detach(13).unwrap();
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

    // GET_FREE gives an existing device without a file, or a new one.
    let free = loops::get_free().unwrap();
    assert!(loops::attached(free).is_none() && loops::open(free).is_some());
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

#[test]
fn k40_a_block_size_change_starts_a_new_cache_identity() {
    let (node, shared) = (opened(24), image(16 * 512));
    assert_eq!(loops::set_block_size(24, 512), Err(ENXIO));
    attach(24, &shared, Settings::NEW).unwrap();
    let identity = node.identity();
    loops::set_block_size(24, 4096).unwrap();
    assert_eq!((node.block_size(), node.num_blocks()), (4096, 2));
    assert_ne!(node.identity(), identity);
    assert_eq!(loops::set_block_size(24, 8192), Err(EINVAL));
    loops::detach(24).unwrap();
}
