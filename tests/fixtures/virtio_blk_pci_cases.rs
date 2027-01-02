use super::*;
use crate::blk_queue::{request_type, status, Limits};
use crate::{
    block_wait_host, fence, AtomicUsize, StdMutex, CAN_SLEEP, PARK_HOOK, REFUSE_WAITER_ALLOCATION,
    SHARED_PUBLISH,
};
use crate::virtio::pci_transport::VirtioPciDevice;
use core::ptr::{read_volatile, write_volatile};
static DEV: StdMutex<Option<&'static VirtioBlockDevice>> = StdMutex::new(None);
fn dev() -> &'static VirtioBlockDevice {
    DEV.lock().unwrap().expect("a device")
}

struct Device {
    desc: usize,
    avail: usize,
    used: usize,
    size: u16,
    seen: u16,
    taken: Vec<u16>,
    used_idx: u16,
    disk: Vec<u8>,
    log: Vec<(u32, u64)>,
    scsi: bool,
    block_bytes: usize,
}
static DEVICE: StdMutex<Option<Device>> = StdMutex::new(None);

fn rd<T: Copy>(addr: usize) -> T {
    unsafe { read_volatile(addr as *const T) }
}
fn wr<T: Copy>(addr: usize, value: T) {
    unsafe { write_volatile(addr as *mut T, value) }
}

pub(crate) fn device_take() {
    let mut guard = DEVICE.lock().unwrap();
    let dev = guard.as_mut().unwrap();
    let idx: u16 = rd(dev.avail + 2);
    while dev.seen != idx {
        let head: u16 = rd(dev.avail + 4 + 2 * (dev.seen % dev.size) as usize);
        dev.taken.push(head);
        dev.seen = dev.seen.wrapping_add(1);
    }
}

fn device_complete_all() {
    device_take();
    let mut guard = DEVICE.lock().unwrap();
    let dev = guard.as_mut().unwrap();
    for head in core::mem::take(&mut dev.taken) {
        let desc = |i: u16| {
            let a = dev.desc + 16 * i as usize;
            (
                rd::<u64>(a) as usize,
                rd::<u32>(a + 8) as usize,
                rd::<u16>(a + 12),
                rd::<u16>(a + 14),
            )
        };
        let mut chain = Vec::new();
        let mut index = head;
        loop {
            let d = desc(index);
            chain.push(d);
            if d.2 & 1 == 0 {
                break;
            }
            index = d.3;
        }
        if dev.scsi {
            let written = scsi_answer(&mut dev.disk, dev.block_bytes, &mut dev.log, &chain);
            let pos = dev.used + 4 + 8 * (dev.used_idx % dev.size) as usize;
            wr::<u32>(pos, u32::from(head));
            wr::<u32>(pos + 4, written);
            fence(Ordering::SeqCst);
            dev.used_idx = dev.used_idx.wrapping_add(1);
            wr::<u16>(dev.used + 2, dev.used_idx);
            continue;
        }
        let kind: u32 = rd(chain[0].0);
        let sector: u64 = rd(chain[0].0 + 8);
        let mut offset = sector as usize * 512;
        let mut written = 1u32;
        for &(addr, len, _, _) in &chain[1..chain.len() - 1] {
            let bytes = unsafe { std::slice::from_raw_parts_mut(addr as *mut u8, len) };
            if kind == request_type::IN {
                bytes.copy_from_slice(&dev.disk[offset..offset + len]);
                written += len as u32;
            } else {
                dev.disk[offset..offset + len].copy_from_slice(bytes);
            }
            offset += len;
        }
        wr::<u8>(chain[chain.len() - 1].0, status::OK);
        dev.log.push((kind, sector));
        let pos = dev.used + 4 + 8 * (dev.used_idx % dev.size) as usize;
        wr::<u32>(pos, u32::from(head));
        wr::<u32>(pos + 4, written);
        fence(Ordering::SeqCst);
        dev.used_idx = dev.used_idx.wrapping_add(1);
        wr::<u16>(dev.used + 2, dev.used_idx);
    }
}

/// An answer of the SCSI disk, and whether the command was done. The sense data
/// is in the fixed form: its code, key, additional code, and qualifier.
#[derive(Clone, Copy)]
struct Trouble {
    status: u8,
    response: u8,
    residual: u32,
    sense: [u8; 4],
    done: bool,
}
const NO_TROUBLE: Trouble = Trouble { status: 0, response: 0, residual: 0, sense: [0; 4], done: true };
const BUSY: Trouble = Trouble { status: 8, done: false, ..NO_TROUBLE };
/// The disk was reset since the last command.
const WAS_RESET: Trouble = Trouble { status: 2, sense: [0x70, 6, 0x29, 0], done: false, ..NO_TROUBLE };
/// An earlier write failed after it was reported as completed.
const DEFERRED: Trouble = Trouble { status: 2, sense: [0x71, 3, 0x0c, 0], done: false, ..NO_TROUBLE };
const MEDIUM: Trouble = Trouble { status: 2, sense: [0x70, 3, 0x11, 0], done: false, ..NO_TROUBLE };
static TROUBLES: StdMutex<Vec<Trouble>> = StdMutex::new(Vec::new());

/// Do one SCSI command, or answer with the next trouble. Returns the bytes written.
fn scsi_answer(disk: &mut [u8], block_bytes: usize, log: &mut Vec<(u32, u64)>, chain: &[(usize, usize, u16, u16)]) -> u32 {
    let request = unsafe { std::slice::from_raw_parts(chain[0].0 as *const u8, chain[0].1) };
    assert_eq!((request.len(), chain[0].2 & 2), (51, 0), "the request is 51 bytes that the device reads");
    assert_eq!(request[..8], [1, 3, 0x40, 2, 0, 0, 0, 0], "the address of target 3, unit 2");
    let block = &request[19..];
    let sector = u64::from(u32::from_be_bytes(block[2..6].try_into().unwrap()));
    let blocks = usize::from(u16::from_be_bytes(block[7..9].try_into().unwrap()));
    // A read's answer comes before its data, a write's after it.
    let read = block[0] == 0x28;
    let (answer, data) = if read { (chain[1], &chain[2..]) } else { (chain[chain.len() - 1], &chain[1..chain.len() - 1]) };
    assert_eq!((answer.1, answer.2 & 2), (108, 2), "the answer is 108 bytes that the device writes");
    assert_eq!(data.iter().map(|part| part.1).sum::<usize>(), blocks * block_bytes);
    let trouble = TROUBLES.lock().unwrap().pop().unwrap_or(NO_TROUBLE);
    if trouble.done {
        log.push((block[0].into(), sector));
        let mut at = sector as usize * block_bytes;
        for &(addr, len, flags, _) in data {
            let bytes = unsafe { std::slice::from_raw_parts_mut(addr as *mut u8, len) };
            assert_eq!(flags & 2 != 0, read);
            if read { bytes.copy_from_slice(&disk[at..at + len]) } else { disk[at..at + len].copy_from_slice(bytes) }
            at += len;
        }
    }
    let mut out = [0u8; 108];
    out[0..4].copy_from_slice(&(if trouble.status == 2 { 18u32 } else { 0 }).to_le_bytes());
    out[4..8].copy_from_slice(&trouble.residual.to_le_bytes());
    out[10..13].copy_from_slice(&[trouble.status, trouble.response, trouble.sense[0]]);
    out[14] = trouble.sense[1];
    out[24..26].copy_from_slice(&trouble.sense[2..]);
    unsafe { core::ptr::copy_nonoverlapping(out.as_ptr(), answer.0 as *mut u8, 108) };
    108 + if read { (blocks * block_bytes) as u32 } else { 0 }
}

fn device_log() -> Vec<(u32, u64)> {
    DEVICE.lock().unwrap().as_ref().unwrap().log.clone()
}

fn leak(bytes: usize) -> u64 {
    let layout = std::alloc::Layout::from_size_align(bytes, 4096).unwrap();
    unsafe { std::alloc::alloc_zeroed(layout) as u64 }
}

/// One modern device with FLUSH: a 16-entry ring and two one-frame chains.
fn setup() {
    setup_disk(None, 512);
}

fn setup_disk(scsi: Option<scsi_command::Disk>, block_bytes: usize) {
    const SIZE: u16 = 16;
    let desc = leak(16 * 256) as *mut VirtqDesc;
    let avail = leak(core::mem::size_of::<VirtqAvail>()) as *mut VirtqAvail;
    let used = leak(core::mem::size_of::<VirtqUsed>()) as *mut VirtqUsed;
    let mut storage = Vec::new();
    for _ in 0..2 {
        let mut chain = ChainStorage::EMPTY;
        chain.header = leak(64);
        chain.status = leak(128);
        chain.frames[0] = leak(4096);
        chain.frame_count = 1;
        storage.push(chain);
    }
    let limits = Limits {
        seg_max: 0,
        size_max: 0,
        exact_used_len: true,
    };
    let engine =
        BlkQueue::new(PciRing { desc, avail, used }, SIZE, limits, &storage).expect("engine");
    let chain_bytes = engine.chain_bytes();
    let is_scsi = scsi.is_some();
    let channel = Arc::new(Channel {
        device: Transport::Modern(VirtioPciDevice),
        interrupt: Interrupt::Line(11),
        queue_index: 0,
        _queue: Virtqueue,
        engine: IrqSpinLock::new(engine),
        completions: [const { SlotCompletion::new() }; MAX_CHAINS],
        next_token: AtomicU32::new(0),
        chain_bytes,
        waiters: crate::WaitQueue::new(),
        write_chains: AdmissionWait::new(),
    });
    let device = Box::leak(Box::new(VirtioBlockDevice {
        channel,
        scsi,
        request_gate: BlockRequestGate::new(),
        capacity: 4096,
        block_bytes,
        chain_bytes,
        flush_supported: true,
        read_only: false,
        writes_pending: AtomicBool::new(true),
        ops_completed: AtomicU64::new(0),
        cache: None,
        topology: Topology::plain(block_bytes as u32),
        about: spin::Once::new(),
    }));
    *DEV.lock().unwrap() = Some(device);
    *DEVICE.lock().unwrap() = Some(Device {
        desc: desc as usize,
        avail: avail as usize,
        used: used as usize,
        size: SIZE,
        seen: 0,
        taken: Vec::new(),
        used_idx: 0,
        disk: vec![0; 4096 * 512],
        log: Vec::new(),
        scsi: is_scsi,
        block_bytes,
    });
}

/// The driver polls: the device has done its work by the next look at the ring.
static POLLED: AtomicBool = AtomicBool::new(false);

/// shared_publish: just before writer W's own publish, with W's chain
/// staged, a reader on sectors 200..208 stages and publishes its chain.
pub(crate) fn before_masked_section() {
    if POLLED.load(Ordering::SeqCst) {
        device_complete_all();
    }
    if !SHARED_PUBLISH.load(Ordering::SeqCst) {
        return;
    }
    let staged = {
        let engine = dev().channel.engine.raw_lock();
        engine.outstanding() > engine.published_idx().wrapping_sub(engine.last_used())
    };
    if !staged || !SHARED_PUBLISH.swap(false, Ordering::SeqCst) {
        return;
    }
    let device = dev();
    let entry = device
        .request_gate
        .try_admit(200, 208, request_type::IN)
        .expect("the reader's range");
    device.channel.with_engine(|engine| {
        let slot = engine.reserve(0x99).expect("a slot for the reader");
        device.channel.completions[slot].completion.reset();
        engine
            .submit(&mut DirectMap, slot, request_type::IN, 200, None, 512)
            .unwrap();
    });
    assert!(
        device.channel.with_engine(|engine| engine.publish()),
        "the reader published nothing"
    );
    device.channel.device.notify_queue(0);
    device.request_gate.release(entry);
}

fn shared_publish() {
    setup();
    let device = dev();
    // The device starts clean: the first flush covers nothing yet written.
    assert_eq!(device.flush(0, 0..4096), Ok(()));
    assert_eq!(device_log(), [(request_type::FLUSH, 0)]);
    let place = pin!(Place::new(Request { start: 0, end: 8, kind: request_type::OUT }));
    let guard = device.request_gate.admit(place.as_ref()).unwrap();
    SHARED_PUBLISH.store(true, Ordering::SeqCst);
    assert_eq!(device.transfer(guard, 0, Data::Write(&[0x33; 512])), Ok(()));
    assert!(
        !SHARED_PUBLISH.load(Ordering::SeqCst),
        "the reader never ran"
    );
    let log = device_log();
    assert!(
        log.contains(&(request_type::OUT, 0)),
        "the write did not reach the device: {log:?}"
    );
    // fsync after the completed write.
    assert_eq!(device.flush(0, 0..4096), Ok(()));
    let flushes = device_log()
        .iter()
        .filter(|(kind, _)| *kind == request_type::FLUSH)
        .count();
    assert_eq!(
        flushes, 2,
        "the flush after a completed write returned without sending FLUSH"
    );
}

/// The harness's own requests, which do not wait.
impl BlockRequestGate {
    fn try_admit(&self, start: u64, end: u64, kind: u32) -> Option<usize> {
        let place = pin!(Place::new(Request { start, end, kind }));
        self.with_table(|table| {
            let entry = table.try_admit(place.as_ref());
            table.leave_line(&place);
            entry
        })
    }
}

static HELD: AtomicUsize = AtomicUsize::new(usize::MAX);
static LATER: AtomicUsize = AtomicUsize::new(usize::MAX);
static PARKS: AtomicU32 = AtomicU32::new(0);

/// While the flush is parked: a new write on other sectors gets in, then the
/// write the flush waits for completes.
fn flush_park() {
    let gate = &dev().request_gate;
    match PARKS.fetch_add(1, Ordering::SeqCst) {
        0 => {
            LATER.store(gate.try_admit(100, 108, request_type::OUT).expect("a write beside a waiting flush"), Ordering::SeqCst);
            gate.release(HELD.load(Ordering::SeqCst));
        }
        _ => panic!("the flush waited for a write that came after it"),
    }
}

/// While the flush waits for a chain slot, a read that came after it asks for
/// the one that gets free, before the flush runs again.
fn flush_slot_park() {
    assert_eq!(PARKS.fetch_add(1, Ordering::SeqCst), 0, "the flush did not get the free slot");
    let gate = &dev().request_gate;
    let entry = gate.try_admit(200, 208, request_type::IN).expect("the later read");
    let place = pin!(Place::new(Request { start: 200, end: 208, kind: request_type::IN }));
    LATER.store(entry, Ordering::SeqCst);
    dev().channel.with_engine(|engine| {
        engine.unreserve(1);
        assert_eq!(engine.reserve_in_turn(0x99, place.as_ref(), false), None, "a later read took the flush's slot");
    });
    dev().channel.slot_freed();
}

fn flush_slot() {
    setup();
    let device = dev();
    device.channel.with_engine(|engine| {
        assert_eq!((engine.reserve(0x51), engine.reserve(0x52), engine.free_slots()), (Some(0), Some(1), 0));
    });
    *PARK_HOOK.lock().unwrap() = Some(flush_slot_park);
    assert_eq!(device.flush(0, 0..4096), Ok(()));
    *PARK_HOOK.lock().unwrap() = None;
    assert_eq!(device_log(), [(request_type::FLUSH, 0)]);
    device.request_gate.release(LATER.load(Ordering::SeqCst));
    assert!(device.request_gate.ranges.lock().is_empty(), "the flush left a claim behind it");
}

fn flush_turn() {
    setup();
    let device = dev();
    let gate = &device.request_gate;
    // A write on sectors 0..8 is in flight when the flush arrives.
    HELD.store(
        gate.try_admit(0, 8, request_type::OUT).expect("the write"),
        Ordering::SeqCst,
    );
    *PARK_HOOK.lock().unwrap() = Some(flush_park);
    assert_eq!(device.flush(0, 0..4096), Ok(()));
    *PARK_HOOK.lock().unwrap() = None;
    assert_eq!(PARKS.load(Ordering::SeqCst), 1);
    assert_eq!(device_log(), [(request_type::FLUSH, 0)]);
    gate.release(LATER.load(Ordering::SeqCst));
    assert!(gate.ranges.lock().is_empty(), "the flush left a claim behind it");
    // A flush that cannot wait is refused.
    let held = gate.try_admit(0, 8, request_type::OUT).unwrap();
    CAN_SLEEP.store(false, Ordering::SeqCst);
    assert!(device.flush(0, 0..4096).is_err());
    CAN_SLEEP.store(true, Ordering::SeqCst);
    let entry = gate
        .try_admit(200, 208, request_type::OUT)
        .expect("a write after a refused flush");
    gate.release(entry);
    gate.release(held);
}

/// The writer's two admission sleeps. `block_wait_host` fails a sleep that
/// returns without a wake, so each step must reach the writer through one
/// production wake: the held range is released, and a chain retires.
fn release_write_blocker() {
    let device = dev();
    match PARKS.fetch_add(1, Ordering::SeqCst) {
        0 => device.request_gate.release(HELD.load(Ordering::SeqCst)),
        // Slot 1's stand-in owner lets go outside the driver: that slot is
        // the sleeping writer's, and no later one takes it. Slot 0's lets go
        // too: a writer on other sectors (thread 3) takes the second slot
        // and retires its chain through the driver.
        1 => {
            device.channel.with_engine(|engine| {
                assert_eq!(engine.free_slots(), 0);
                engine.unreserve(1);
                let later = pin!(Place::new(Request { start: 200, end: 201, kind: request_type::OUT }));
                assert_eq!(engine.reserve_in_turn(0x99, later.as_ref(), false), None, "a later write took the slot");
                engine.unreserve(0);
            });
            block_wait_host::as_thread(3, || assert_eq!(device.write_sectors(200, &[0x5a; 512]), Ok(())));
        }
        _ => panic!("unexpected third admission wait"),
    }
}

fn write_under_refusal() {
    setup();
    let device = dev();
    HELD.store(device.request_gate.try_admit(0, 8, request_type::OUT).unwrap(), Ordering::SeqCst);
    device.channel.with_engine(|engine| {
        assert_eq!(engine.reserve(0x51), Some(0));
        assert_eq!(engine.reserve(0x52), Some(1));
    });
    *PARK_HOOK.lock().unwrap() = Some(release_write_blocker);
    REFUSE_WAITER_ALLOCATION.store(true, Ordering::SeqCst);

    assert_eq!(device.write_sectors(0, &[0xa5; 512]), Ok(()));
    assert_eq!(PARKS.load(Ordering::SeqCst), 2);
    assert_eq!(device_log(), [(request_type::OUT, 200), (request_type::OUT, 0)]);
    assert_eq!(DEVICE.lock().unwrap().as_ref().unwrap().disk[..512], [0xa5; 512]);
}

/// A commit's write (thread 2, in a section) is killed while it sleeps for its
/// range, and again finds the kill at its wait for a chain. It keeps its place
/// in both queues, sleeps there, and reaches the disk. Then the same thread
/// writes outside the section: the kill ends that wait.
fn release_killed_commit() {
    let device = dev();
    match PARKS.fetch_add(1, Ordering::SeqCst) {
        0 => device.request_gate.release(HELD.load(Ordering::SeqCst)),
        1 => {
            device.channel.with_engine(|engine| engine.unreserve(1));
            device.channel.write_chains.wake_one();
        }
        _ => panic!("the killed write did not sleep for its turn"),
    }
}

fn killed_commit() {
    setup();
    let device = dev();
    HELD.store(device.request_gate.try_admit(0, 8, request_type::OUT).unwrap(), Ordering::SeqCst);
    device.channel.with_engine(|engine| {
        assert_eq!(engine.reserve(0x51), Some(0));
        assert_eq!(engine.reserve(0x52), Some(1));
    });
    *PARK_HOOK.lock().unwrap() = Some(release_killed_commit);
    block_wait_host::as_thread(2, || {
        let section = block_wait_host::KillCustody::try_enter();
        let written = block_wait_host::during_sleep(block_wait_host::cancel_current, || device.write_sectors(0, &[0xa5; 512]));
        assert_eq!(written, Ok(()));
        assert_eq!(PARKS.load(Ordering::SeqCst), 2);
        assert_eq!(device_log(), [(request_type::OUT, 0)]);
        drop(section);
        let held = device.request_gate.try_admit(0, 8, request_type::OUT).unwrap();
        assert_eq!(device.write_sectors(0, &[0x5a; 512]), Err(crate::block::read_failure::KILLED_ERROR));
        assert_eq!(device.flush(0, 0..4096), Err(crate::block::read_failure::KILLED_ERROR));
        device.request_gate.release(held);
    });
    assert_eq!(PARKS.load(Ordering::SeqCst), 2);
}

/// The stop the case drives: the abandoned-wait stop, or a used ring whose
/// index runs past the chains published.
static STOP_BY_INTERRUPT: AtomicBool = AtomicBool::new(false);

fn stop_queue() {
    let device = dev();
    if STOP_BY_INTERRUPT.load(Ordering::SeqCst) {
        {
            let mut guard = DEVICE.lock().unwrap();
            let fake = guard.as_mut().unwrap();
            fake.used_idx = fake.used_idx.wrapping_add(1);
            wr::<u16>(fake.used + 2, fake.used_idx);
        }
        assert!(device.handle_interrupt());
    } else {
        device.stop(BlockRequestGuard {
            gate: &device.request_gate,
            entry: HELD.load(Ordering::SeqCst),
            place: pin!(Place::new(Request::FLUSH)).as_ref(),
            release_on_drop: true,
            io: IoContext::Sleepable,
        });
    }
}

/// While writer 1 waits for a chain, writer 2 waits for the held range, then
/// the queue stops. Each must be woken to return the device error; writer 2
/// has no range of its own to release, so only the stop can wake writer 1.
fn wait_for_range_then_stop() {
    assert_eq!(PARKS.fetch_add(1, Ordering::SeqCst), 0, "writer 1 slept twice");
    let device = dev();
    block_wait_host::as_thread(2, || {
        let second = block_wait_host::during_sleep(stop_queue, || device.write_sectors(0, &[0x22; 512]));
        assert_eq!(second, Err(WEDGED_ERROR));
    });
}

fn stop_wakes_writers(by_interrupt: bool) {
    setup();
    let device = dev();
    STOP_BY_INTERRUPT.store(by_interrupt, Ordering::SeqCst);
    HELD.store(device.request_gate.try_admit(0, 8, request_type::OUT).unwrap(), Ordering::SeqCst);
    device.channel.with_engine(|engine| {
        assert_eq!(engine.reserve(0x51), Some(0));
        assert_eq!(engine.reserve(0x52), Some(1));
    });
    *PARK_HOOK.lock().unwrap() = Some(wait_for_range_then_stop);
    assert_eq!(device.write_sectors(100, &[0x11; 512]), Err(WEDGED_ERROR));
    assert_eq!(PARKS.load(Ordering::SeqCst), 1);
    assert!(device_log().is_empty());
}

/// Commands to a SCSI disk, and what the driver makes of its answers.
fn scsi_disk() {
    setup_disk(Some(scsi_command::Disk::new(scsi_command::Unit { target: 3, lun: 2 }, true, 512).unwrap()), 512);
    let device = dev();
    let flush = |known| device.flush(known, 0..4096);
    let losses = || device.hold(0..4096);
    // Troubles come back in the order they are listed here.
    let trouble = |list: &[Trouble]| *TROUBLES.lock().unwrap() = list.iter().rev().copied().collect();
    let pattern = |seed: u8, bytes: usize| (0..bytes).map(|at| seed ^ (at / 512) as u8 ^ at as u8).collect::<Vec<u8>>();
    let on_disk = |sector: usize, bytes: usize| DEVICE.lock().unwrap().as_ref().unwrap().disk[sector * 512..][..bytes].to_vec();

    // Three chains of a write, and the data back.
    let data = pattern(0x5a, 2 * 4096 + 512);
    assert_eq!(device.write_sectors(40, &data), Ok(()));
    assert_eq!(on_disk(40, data.len()), data);
    let mut back = vec![0; data.len()];
    assert_eq!(device.read_sectors(40, &mut back), Ok(()));
    assert_eq!(back, data);
    assert_eq!(flush(0), Ok(()));
    assert_eq!(device_log(), [(0x2a, 40), (0x2a, 48), (0x2a, 56), (0x28, 40), (0x28, 48), (0x28, 56), (0x35, 0)]);

    // A busy disk is asked again, and the data is whole.
    let data = pattern(0x11, 3 * 4096);
    trouble(&[BUSY, BUSY, NO_TROUBLE, BUSY]);
    assert_eq!(device.write_sectors(100, &data), Ok(()));
    assert_eq!(on_disk(100, data.len()), data);
    assert_eq!(flush(0), Ok(()));

    // A reset between a write and its flush: the next flush of each holder of
    // the disk says so, whichever is the first. One that opens it then is not
    // told.
    let (root, home) = (losses(), losses());
    assert_eq!(device.write_sectors(200, &data), Ok(()));
    trouble(&[WAS_RESET]);
    assert_eq!(device.read_sectors(100, &mut back), Ok(()));
    assert_eq!(back, data[..back.len()]);
    for known in [root, home, root] {
        assert!(flush(known).unwrap_err().contains("may have lost"));
    }
    assert_eq!(flush(losses()), Ok(()));
    // A holder of other sectors lost nothing, and its flush says that.
    let (ours, theirs) = (0..1024, 1024..4096);
    let (known, other) = (device.hold(ours.clone()), device.hold(theirs.clone()));
    assert_eq!(device.write_sectors(200, &data), Ok(()));
    trouble(&[WAS_RESET]);
    assert_eq!(device.flush(other, theirs.clone()), Ok(()));
    assert!(device.flush(known, ours).unwrap_err().contains("may have lost"));
    assert_eq!(device.flush(other, theirs), Ok(()));
    // One after a flush lost nothing.
    let known = losses();
    trouble(&[WAS_RESET]);
    assert_eq!(device.read_sectors(100, &mut back), Ok(()));
    assert_eq!(device.write_sectors(100, &data), Ok(()));
    assert_eq!(flush(known), Ok(()));
    // The flush itself may be the command that learns of the reset.
    assert_eq!(device.write_sectors(100, &data), Ok(()));
    trouble(&[WAS_RESET]);
    assert!(flush(known).is_err());
    let known = losses();
    assert_eq!(flush(known), Ok(()));
    // An error that comes after a write's answer belongs to the next flush.
    assert_eq!(device.write_sectors(300, &data), Ok(()));
    trouble(&[DEFERRED]);
    assert_eq!(device.write_sectors(400, &data), Ok(()));
    assert_eq!(on_disk(400, data.len()), data);
    assert!(flush(known).is_err());
    let known = losses();
    assert_eq!(flush(known), Ok(()));
    // A flush that failed is news to the others too, and its error is its own.
    let (known, other) = (losses(), losses());
    assert_eq!(device.write_sectors(300, &data), Ok(()));
    trouble(&[MEDIUM]);
    assert!(flush(known).unwrap_err().contains("medium"));
    let known = losses();
    assert_eq!(flush(known), Ok(()));
    assert!(flush(other).unwrap_err().contains("may have lost"));
    // Nothing is left to flush, and the next flush says it all the same.
    trouble(&[DEFERRED]);
    assert_eq!(device.read_sectors(100, &mut back), Ok(()));
    assert!(flush(known).is_err());

    // Errors, each of the command that had it: a bad block, a transfer that
    // moved too little, and a disk that never does what it is told.
    trouble(&[NO_TROUBLE, MEDIUM]);
    assert!(device.read_sectors(100, &mut back).unwrap_err().contains("medium"));
    trouble(&[Trouble { residual: 512, ..NO_TROUBLE }]);
    assert!(device.write_sectors(100, &data).unwrap_err().contains("fewer"));
    trouble(&[Trouble { status: 2, sense: [0x70, 0xb, 0, 0], done: false, ..NO_TROUBLE }; 64]);
    assert!(device.write_sectors(100, &data).unwrap_err().contains("again and again"));
    trouble(&[Trouble { response: 3, done: false, ..NO_TROUBLE }]);
    assert!(device.read_sectors(500, &mut back).unwrap_err().contains("gone"));
    // At start too, the data of a recovered error is the command's.
    trouble(&[Trouble { status: 2, sense: [0x70, 1, 0x17, 0], ..NO_TROUBLE }, MEDIUM]);
    let request = scsi_command::request(scsi_command::Unit { target: 3, lun: 2 }, 0, &scsi_command::Command::read(400, 1));
    let mut sector = [0; 512];
    POLLED.store(true, Ordering::SeqCst);
    assert_eq!(device.channel.poll_command(&request, &mut sector), Ok(Verdict::Good));
    assert_eq!(sector, data[..512]);
    let mut sector = [0; 512];
    assert!(matches!(device.channel.poll_command(&request, &mut sector), Ok(Verdict::Failed(_))));
    assert_eq!(sector, [0; 512]);
    POLLED.store(false, Ordering::SeqCst);
    trouble(&[]);
    assert_eq!(device.write_sectors(100, &data), Ok(()));
    assert_eq!(on_disk(100, data.len()), data);
    assert_eq!(device.channel.with_engine(|engine| (engine.free_slots(), engine.free_descriptors())), (2, 16));
}

/// Disks with blocks of 4096 bytes, by either protocol: a transfer is at the
/// place that its sector names, and a part of a block is refused.
fn blocks_of_4096() {
    let unit = scsi_command::Unit { target: 3, lun: 2 };
    for (disk, first) in [(None, 40), (Some(scsi_command::Disk::new(unit, true, 4096).unwrap()), 5)] {
        let (read, write) = if disk.is_some() { (0x28, 0x2a) } else { (request_type::IN, request_type::OUT) };
        setup_disk(disk, 4096);
        let device = dev();
        let data: Vec<u8> = (0..2 * 4096).map(|at| (at / 512 * 16 + at % 13) as u8).collect();
        assert_eq!(device.write_sectors(40, &data), Ok(()));
        let mut back = vec![0; 2 * 4096];
        assert_eq!(device.read_sectors(40, &mut back), Ok(()));
        assert_eq!(back, data);
        assert_eq!(DEVICE.lock().unwrap().as_ref().unwrap().disk[40 * 512..][..data.len()], data);
        let next = first * 6 / 5;
        assert_eq!(device_log(), [(write, first), (write, next), (read, first), (read, next)]);
        assert!(device.write_sectors(41, &data).is_err() && device.write_sectors(40, &data[..512]).is_err());
        assert!(device.read_sectors(40, &mut back[..4096 + 512]).is_err());
        assert_eq!(device_log().len(), 4, "a refused transfer does not reach the disk");
    }
}

pub(crate) fn complete_device_request() {
    device_complete_all();
    assert!(dev().handle_interrupt());
}

#[test]
fn pci_interleaving() {
    match std::env::var("VIRTIO_PCI_CASE").unwrap().as_str() {
        "shared_publish" => shared_publish(),
        "flush_turn" => flush_turn(),
        "flush_slot" => flush_slot(),
        "write_under_refusal" => write_under_refusal(),
        "killed_commit" => killed_commit(),
        "stop_wakes_writers" => stop_wakes_writers(false),
        "broken_ring_wakes_writers" => stop_wakes_writers(true),
        "scsi_disk" => scsi_disk(),
        "blocks_of_4096" => blocks_of_4096(),
        case => panic!("unknown case {case}"),
    }
}
