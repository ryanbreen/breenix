//! DEV-286(b): a publication in flight does not make the open generation
//! ask for the next one.
//!
//! E24 ledger 558(x2)'s trigger asks the worker for a background publication
//! once retained grants pass half of FREE above the reserve, so foreground
//! admission is not the one to run out. It compared the ledger's whole
//! outstanding total, which keeps a frozen generation's grants until its
//! install retires them. Every edit made while generation N publishes then
//! saw N's grants above the trigger and asked again, so N+1 froze as soon as
//! N installed, with N+1's edits replayed onto N first. On the rig a fresh
//! small-files sample made chains of up to seven such publications, and
//! foreground operations waited behind each one's replay.
use super::*;
use super::outstanding_grants::populated_image;
use std::sync::{
    atomic::AtomicBool as HostBool,
    Condvar, Mutex as HostMutex,
};
use std::time::{Duration, Instant};

pub(super) struct YieldWait;
impl Wait for YieldWait {
    fn generation(&self) -> u64 { 0 }
    fn wait(&self, _: u64) { std::thread::yield_now(); }
    fn wake_all(&self) {}
}

/// A disk whose writes wait while the gate is closed, so a publication can
/// be held between its freeze and its install.
struct GateDisk {
    bytes: HostMutex<Vec<u8>>,
    closed: HostMutex<bool>,
    opened: Condvar,
    blocked: HostBool,
}
impl GateDisk {
    fn set(&self, closed: bool) {
        *self.closed.lock().unwrap() = closed;
        self.opened.notify_all();
    }
}
impl BlockDevice for GateDisk {
    fn block_size(&self) -> usize { 512 }
    fn num_blocks(&self) -> u64 { self.bytes.lock().unwrap().len() as u64 / 512 }
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let start = block as usize * 512;
        bytes.copy_from_slice(&self.bytes.lock().unwrap()[start..start + bytes.len()]);
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let mut closed = self.closed.lock().unwrap();
        while *closed {
            self.blocked.store(true, Ordering::SeqCst);
            closed = self.opened.wait(closed).unwrap();
        }
        drop(closed);
        let start = block as usize * 512;
        self.bytes.lock().unwrap()[start..start + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
    fn flush(&self) -> Result<(), BlockError> { Ok(()) }
}

fn small_file(fs: &BreenFs<YieldWait>, dir: u64, name: &[u8]) {
    let ino = fs.create(dir, name, NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    let node = fs.open(ino).unwrap();
    let req = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    assert_eq!(fs.write(&node, req, &[0xa5; 128]).unwrap().bytes, 128);
}

fn trigger(fs: &BreenFs<YieldWait>) -> (u64, u64, u64) {
    let s = fs.inner.state.lock();
    (s.reservations.outstanding(), s.grants.blocks,
        s.durable.free_blocks.saturating_sub(s.durable.global_reserve) / 2)
}

#[test]
fn a_publication_in_flight_asks_for_no_second_one() {
    let disk = Arc::new(GateDisk {
        bytes: HostMutex::new(populated_image(80000)),
        closed: HostMutex::new(false),
        opened: Condvar::new(),
        blocked: HostBool::new(false),
    });
    let fs = BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), 0x286_0001, 1).unwrap();
    let tmp = fs.lookup(2, b"tmp").unwrap();
    let requested = || fs.inner.signal.requested.load(Ordering::Acquire);
    fs.inner.signal.requested.store(false, Ordering::Release);

    // Generation N retains grants until the trigger asks for a publication.
    let mut files = 0;
    while !requested() {
        small_file(&fs, tmp, alloc::format!("n-{files:04}").as_bytes());
        files += 1;
        assert!(files < 2000, "the trigger never asked for a publication");
    }
    let (outstanding, _, limit) = trigger(&fs);
    println!("CASCADE asked after {files} files outstanding={outstanding} trigger={limit}");
    assert!(outstanding > limit);

    // Publish N on a worker and hold it at its first device write: N is
    // frozen and keeps its grants until install.
    let generation = fs.inner.state.lock().durable.generation;
    disk.set(true);
    let worker_fs = fs.clone();
    let worker = std::thread::spawn(move || worker_fs.commit_due(0));
    let start = Instant::now();
    while !disk.blocked.load(Ordering::SeqCst) {
        assert!(start.elapsed() < Duration::from_secs(30), "the publication never reached the device");
        std::thread::yield_now();
    }
    assert!(!requested(), "the freeze takes the request");

    // One small file in N+1 while N publishes. N+1's own grants are far
    // below the trigger; only N's grants, which install retires, are above it.
    small_file(&fs, tmp, b"n1-0000");
    let (outstanding, open, limit) = trigger(&fs);
    println!("CASCADE during publication outstanding={outstanding} open={open} trigger={limit}");
    assert!(outstanding > limit && open < limit, "the shape: N's grants above the trigger, N+1's below");
    let asked = requested();

    disk.set(false);
    assert_eq!(worker.join().unwrap(), Ok(true), "N publishes");
    assert_eq!(fs.inner.state.lock().durable.generation, generation + 1);
    assert!(!asked, "an edit during N's publication asked for N+1's: \
        outstanding={outstanding} counts N's retiring grants, open={open} trigger={limit}");

    // The trigger still asks once the open generation's own grants pass it.
    let mut more = 0;
    while !requested() {
        small_file(&fs, tmp, alloc::format!("n1-{:04}", more + 1).as_bytes());
        more += 1;
        assert!(more < 2000, "the open generation never asked for its publication");
    }
    let (_, open, limit) = trigger(&fs);
    println!("CASCADE N+1 asked after {more} more files open={open} trigger={limit}");
    assert!(open > limit);
    assert_eq!(fs.commit_due(0), Ok(true), "N+1 publishes");
}
