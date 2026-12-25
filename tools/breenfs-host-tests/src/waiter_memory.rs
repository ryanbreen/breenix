//! #3384 review (Critical): the ARM64 VirtIO read gate could not allocate a
//! waiter, so its read was refused before issue for want of memory. That is a
//! memory refusal: it must reach BreenFS as ENOMEM, which the background
//! preparation and the replay retry once memory frees. Mapped to EAGAIN (or
//! EIO), the preparation abandoned frozen N, the replay dropped N+1's accepted
//! changes, and either latched the mount read-only.
use super::*;
use crate::block::read_failure::VirtioReadFailure;
use alloc::vec;
use std::sync::Mutex as HostMutex;

const ROOT_DIR: u64 = 2;
const SECTOR: usize = 512;
const FIRST: &[u8] = b"acknowledged before the refusal";
const NEXT: &[u8] = b"accepted while N was published";

struct YieldWait;
impl Wait for YieldWait {
    fn generation(&self) -> u64 { 0 }
    fn wait(&self, _: u64) { std::thread::yield_now(); }
    fn wake_all(&self) {}
}

/// A disk whose reads the driver refuses, with the receipt the read gate
/// leaves when its waiter could not be allocated, while `refuse` is set.
struct Disk {
    bytes: HostMutex<Vec<u8>>,
    refuse: AtomicBool,
    refused: AtomicU64,
}
impl Disk {
    fn image(&self) -> Vec<u8> { self.bytes.lock().unwrap().clone() }
}
fn waiter_receipt(sector: u64) -> VirtioReadFailure {
    VirtioReadFailure {
        reason: "Block MMIO request waiter could not be allocated", stage: "gate-waiter-no-memory",
        device: 0, sector, bytes: SECTOR, thread: Some(21), context_count: 0, kill_custody: None,
        in_irq_context: false, interrupts_enabled: true, timer_ready: true,
        gate_locked: true, gate_wedged: false, pending_token: 3, completed_token: 2, waiter_thread: 0,
        completed_desc: u32::MAX, completed_status: u32::MAX, used_idx: 9, last_used_idx: 9, device_status: 15,
    }
}
impl BlockDevice for Disk {
    fn block_size(&self) -> usize { SECTOR }
    fn num_blocks(&self) -> u64 { self.bytes.lock().unwrap().len() as u64 / SECTOR as u64 }
    fn read_block(&self, n: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        if self.refuse.load(Ordering::Acquire) {
            self.refused.fetch_add(1, Ordering::AcqRel);
            return Err(BlockError::VirtioRead(waiter_receipt(n)));
        }
        let at = n as usize * SECTOR;
        bytes.copy_from_slice(&self.bytes.lock().unwrap()[at..at + bytes.len()]);
        Ok(())
    }
    fn write_block(&self, n: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let at = n as usize * SECTOR;
        self.bytes.lock().unwrap()[at..at + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}
type Fs = BreenFs<YieldWait>;

fn image() -> Vec<u8> {
    let disk = Disk { bytes: HostMutex::new(vec![0; 16384 * BLOCK_SIZE]), refuse: AtomicBool::new(false),
        refused: AtomicU64::new(0) };
    let sb = Superblock { fs_uuid: [0x5d; 16], generation: 1, slot: 1, total_blocks: 16384, global_reserve: 64,
        next_root_id: 2, dirhash_key: [0x34; 16], ..Superblock::default() };
    let at = Time { seconds: 0, nanos: 0 };
    {
        let mut view = Files::format(super::super::commit::DeviceStore(&disk), &sb).unwrap();
        // Enough files that the tree has nodes a fresh mount has not read.
        for i in 0..400u32 {
            let name = alloc::format!("file-{i:04}");
            let ino = view.create(ROOT_DIR, name.as_bytes(), 0o644, at).unwrap();
            view.write(&disk, ino, 0, &[b'A'; 64], at).unwrap();
        }
        view.fsync(&disk, &mut Committer::format(sb)).unwrap();
    }
    disk.bytes.into_inner().unwrap()
}
fn mount(bytes: Vec<u8>, writable: bool, id: usize) -> (Arc<Disk>, Arc<Fs>) {
    let disk = Arc::new(Disk { bytes: HostMutex::new(bytes), refuse: AtomicBool::new(false),
        refused: AtomicU64::new(0) });
    let cache = Arc::new(BufferCache::new(YieldWait));
    let fs = if writable { BreenFs::mount_writable(disk.clone(), cache, id, 1) }
        else { BreenFs::mount(disk.clone(), cache, id, 1) };
    (disk, fs.unwrap())
}
fn open(fs: &Fs, name: &[u8]) -> Arc<VNode> {
    fs.open(fs.lookup(ROOT_DIR, name).unwrap()).unwrap()
}
fn write_at(fs: &Fs, node: &VNode, offset: u64, bytes: &[u8]) -> Result<usize, WriteError> {
    fs.write(node, WriteReq { at: WriteAt::Offset(offset), limit: u64::MAX, clear_setid: false }, bytes)
        .map(|written| written.bytes)
}
fn read_at(fs: &Fs, node: &VNode, offset: u64, length: usize) -> Vec<u8> {
    let mut bytes = vec![0; length];
    let read = fs.read(node, offset, &mut bytes).unwrap();
    bytes.truncate(read);
    bytes
}
/// Drop the clean decoded nodes and cached blocks, so the next pass reads
/// its tree nodes from the disk.
fn cold_caches(fs: &Fs) {
    fs.inner.decoded.clear();
    fs.inner.cache.buffers().discard_clean(fs.inner.device.as_ref());
}

/// The receipt itself: ENOMEM, refused before issue, so no latch.
#[test]
fn a_read_waiter_memory_refusal_is_enomem_before_issue() {
    use super::super::btree::{ReadCause, ReadFailure};
    let receipt = waiter_receipt(64);
    assert!(receipt.pre_issue(), "the refusal came before the read was issued");
    assert_eq!(read_cause_errno(ReadCause::Driver(receipt)), Errno(ENOMEM));
    let failure = ReadFailure { cause: ReadCause::Driver(receipt), addr: 8 };
    assert!(!latches_on_read(ops::Error::Metadata(failure)));
    assert_eq!(commit_errno(super::super::commit::Error::NodeRead(failure)), Errno(ENOMEM));
    assert_eq!(commit_errno(super::super::commit::Error::BlockRead(BlockError::VirtioRead(receipt))), Errno(ENOMEM));
}

/// The background preparation reads a cold node and the gate refuses it for
/// want of a waiter: N parks for memory and publishes once reads go through.
#[test]
fn a_waiter_refusal_in_preparation_parks_n_and_keeps_its_writes() {
    let (disk, fs) = mount(image(), true, 2_415_384_001);
    let node = open(&fs, b"file-0399");
    assert_eq!(write_at(&fs, &node, 0, FIRST), Ok(FIRST.len()));
    let generation = fs.inner.state.lock().durable.generation + 1;
    cold_caches(&fs);
    disk.refuse.store(true, Ordering::Release);
    let refused = super::measurement::as_worker(&fs, || fs.commit_generation_up_to(0, generation, true));
    disk.refuse.store(false, Ordering::Release);
    assert!(disk.refused.load(Ordering::Acquire) != 0, "the preparation read no cold node");
    assert_eq!(refused, Err(Errno(ENOMEM)), "{:?}", fs.failure());
    assert_eq!(fs.failure(), None);
    assert_eq!(fs.read_only(), Ok(false));
    assert!(fs.inner.state.lock().parked.is_some(), "N was not kept for a retry");
    assert_eq!(read_at(&fs, &node, 0, FIRST.len()), FIRST);
    // The host's memory is ready again once no check holds it short.
    assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true), "N did not publish on its retry");
    let (_, cold) = mount(disk.image(), false, 2_415_384_002);
    assert_eq!(read_at(&cold, &open(&cold, b"file-0399"), 0, FIRST.len()), FIRST);
}

/// N+1's accepted write replays onto installed N; the replay's cold read is
/// refused for want of a waiter. The replay waits for memory and runs again,
/// so the write is neither dropped nor the mount latched.
#[test]
fn a_waiter_refusal_in_replay_keeps_n_plus_1() {
    waiter_refusal_in_replay(super::measurement::ReplayMode::Shares);
}

/// The same refusal in the worker's replay without the mount lock (design
/// 6.1): the round parks and the next pass replays the record again.
#[test]
fn a_waiter_refusal_in_the_off_lock_replay_keeps_n_plus_1() {
    waiter_refusal_in_replay(super::measurement::ReplayMode::Deferred);
}

fn waiter_refusal_in_replay(mode: super::measurement::ReplayMode) {
    let shares = mode == super::measurement::ReplayMode::Shares;
    let step = |fs: &Fs| if shares {
        fs.inner.state.lock().materialize()
    } else {
        super::measurement::replay_away(fs).is_ok() && !fs.inner.state.lock().replaying()
    };
    let (disk, fs) = mount(image(), true, 2_415_384_003);
    super::measurement::set_replay_mode(&fs, mode);
    let node = open(&fs, b"file-0399");
    assert_eq!(write_at(&fs, &node, 0, FIRST), Ok(FIRST.len()));
    let generation = fs.inner.state.lock().durable.generation + 1;
    let other = open(&fs, b"file-0001");
    let (live, handle) = (fs.clone(), other.clone());
    let lock_id = &fs.inner.state as *const _ as usize;
    let (mut armed, mut held, mut during) = (false, false, Some(move || {
        assert_eq!(write_at(&live, &handle, 0, NEXT), Ok(NEXT.len()));
    }));
    use super::super::preempt::context::{self, Event};
    context::observer(Some(Box::new(move |event| match event {
        Event::Acquire(id) if id == lock_id => held = true,
        Event::Release(id) if id == lock_id => held = false,
        Event::Phase { op: "commit", phase: "publication", begin: true } => armed = true,
        Event::Point if armed && !held => { if let Some(run) = during.take() { run(); } }
        _ => (),
    })));
    let published = fs.commit_generation_up_to(0, generation, true);
    context::observer(None);
    assert_eq!(published, Ok(true));
    assert!(fs.inner.state.lock().replaying(), "N+1's write left no replay");
    cold_caches(&fs);
    disk.refuse.store(true, Ordering::Release);
    assert!(!step(&fs), "the replay completed with its cold read refused");
    disk.refuse.store(false, Ordering::Release);
    assert!(disk.refused.load(Ordering::Acquire) != 0, "the replay read no cold node");
    assert_eq!(fs.failure(), None);
    assert_eq!(fs.read_only(), Ok(false));
    while !step(&fs) {}
    assert_eq!(read_at(&fs, &other, 0, NEXT.len()), NEXT, "N+1's accepted write was dropped");
    let generation = fs.inner.state.lock().durable.generation + 1;
    assert_eq!(fs.commit_generation_up_to(0, generation, true), Ok(true));
    let (_, cold) = mount(disk.image(), false, 2_415_384_004);
    assert_eq!(read_at(&cold, &open(&cold, b"file-0001"), 0, NEXT.len()), NEXT);
    assert_eq!(read_at(&cold, &open(&cold, b"file-0399"), 0, FIRST.len()), FIRST);
}
