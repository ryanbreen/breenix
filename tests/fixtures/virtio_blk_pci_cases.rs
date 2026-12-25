use super::*;
use crate::blk_queue::{request_type, status, Limits};
use crate::{
    block_wait_host, fence, AtomicUsize, OnceLock, StdMutex, CAN_SLEEP, PARK_HOOK, REFUSE_WAITER_ALLOCATION,
    SHARED_PUBLISH,
};
use core::ptr::{read_volatile, write_volatile};
static DEV: OnceLock<&'static VirtioBlockDevice> = OnceLock::new();
fn dev() -> &'static VirtioBlockDevice {
    DEV.get().unwrap()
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

fn device_log() -> Vec<(u32, u64)> {
    DEVICE.lock().unwrap().as_ref().unwrap().log.clone()
}

fn leak(bytes: usize) -> u64 {
    let layout = std::alloc::Layout::from_size_align(bytes, 4096).unwrap();
    unsafe { std::alloc::alloc_zeroed(layout) as u64 }
}

/// One modern device with FLUSH: a 16-entry ring and two one-frame chains.
fn setup() {
    const SIZE: u16 = 16;
    let desc = leak(16 * 256) as *mut VirtqDesc;
    let avail = leak(core::mem::size_of::<VirtqAvail>()) as *mut VirtqAvail;
    let used = leak(core::mem::size_of::<VirtqUsed>()) as *mut VirtqUsed;
    let mut storage = Vec::new();
    for _ in 0..2 {
        let mut chain = ChainStorage::EMPTY;
        chain.header = leak(16);
        chain.status = leak(16);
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
    let device = Box::leak(Box::new(VirtioBlockDevice {
        device: BlockTransport::Modern(VirtioPciDevice),
        _queue: Virtqueue,
        interrupt_line: 11,
        engine: IrqSpinLock::new(engine),
        request_gate: BlockRequestGate::new(),
        completions: [const { SlotCompletion::new() }; MAX_CHAINS],
        next_token: AtomicU32::new(0),
        capacity: 4096,
        flush_supported: true,
        read_only: false,
        chain_bytes,
        writes_pending: AtomicBool::new(true),
        ops_completed: AtomicU64::new(0),
        cache: None,
    }));
    let _ = DEV.set(device);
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
    });
}

/// shared_publish: just before writer W's own publish, with W's chain
/// staged, a reader on sectors 200..208 stages and publishes its chain.
pub(crate) fn before_masked_section() {
    if !SHARED_PUBLISH.load(Ordering::SeqCst) {
        return;
    }
    let staged = {
        let engine = dev().engine.raw_lock();
        engine.outstanding() > engine.published_idx().wrapping_sub(engine.last_used())
    };
    if !staged || !SHARED_PUBLISH.swap(false, Ordering::SeqCst) {
        return;
    }
    let device = dev();
    let entry = device
        .request_gate
        .try_admit(200, 208, false)
        .expect("the reader's range");
    device.with_engine(|engine| {
        let slot = engine.reserve(0x99).expect("a slot for the reader");
        device.completions[slot].completion.reset();
        engine
            .submit(&mut DirectMap, slot, request_type::IN, 200, None, 512)
            .unwrap();
    });
    assert!(
        device.with_engine(|engine| engine.publish()),
        "the reader published nothing"
    );
    device.device.notify_queue(0);
    device.request_gate.release(entry);
}

fn shared_publish() {
    setup();
    let device = dev();
    // The device starts clean: the first flush covers nothing yet written.
    assert_eq!(device.flush(), Ok(()));
    assert_eq!(device_log(), [(request_type::FLUSH, 0)]);
    let guard = device.request_gate.admit(0, 8, true).unwrap();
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
    assert_eq!(device.flush(), Ok(()));
    let flushes = device_log()
        .iter()
        .filter(|(kind, _)| *kind == request_type::FLUSH)
        .count();
    assert_eq!(
        flushes, 2,
        "the flush after a completed write returned without sending FLUSH"
    );
}

static HELD: AtomicUsize = AtomicUsize::new(usize::MAX);
static OVERTAKER: AtomicUsize = AtomicUsize::new(usize::MAX);
static PARKS: AtomicU32 = AtomicU32::new(0);

/// While the flush is parked: a new request on other sectors tries to get
/// in, then the write the flush waits for completes.
fn flush_park() {
    let gate = &dev().request_gate;
    match PARKS.fetch_add(1, Ordering::SeqCst) {
        0 => {
            if let Some(entry) = gate.try_admit(100, 108, true) {
                OVERTAKER.store(entry, Ordering::SeqCst);
            }
            gate.release(HELD.load(Ordering::SeqCst));
        }
        1 => {
            // Only reached when the newcomer got in; it completes too.
            gate.release(OVERTAKER.load(Ordering::SeqCst));
        }
        _ => panic!("the flush parked a third time"),
    }
}

fn flush_turn() {
    setup();
    let device = dev();
    let gate = &device.request_gate;
    // A write on sectors 0..8 is in flight when the flush arrives.
    HELD.store(
        gate.try_admit(0, 8, true).expect("the write"),
        Ordering::SeqCst,
    );
    *PARK_HOOK.lock().unwrap() = Some(flush_park);
    assert_eq!(device.flush(), Ok(()));
    *PARK_HOOK.lock().unwrap() = None;
    assert_eq!(
        OVERTAKER.load(Ordering::SeqCst),
        usize::MAX,
        "a request that arrived after the flush was admitted ahead of it"
    );
    assert_eq!(PARKS.load(Ordering::SeqCst), 1);
    assert_eq!(device_log(), [(request_type::FLUSH, 0)]);
    // The flush left no claim behind it.
    let entry = gate
        .try_admit(100, 108, true)
        .expect("a request after the flush");
    gate.release(entry);
    // A flush that cannot wait gives its turn back.
    let held = gate.try_admit(0, 8, true).unwrap();
    CAN_SLEEP.store(false, Ordering::SeqCst);
    assert!(device.flush().is_err());
    CAN_SLEEP.store(true, Ordering::SeqCst);
    let entry = gate
        .try_admit(200, 208, true)
        .expect("a refused flush kept its turn");
    gate.release(entry);
    gate.release(held);
}

/// The writer's three admission sleeps. `block_wait_host` fails a sleep that
/// returns without a wake, so each step must reach the writer through one
/// production wake: a flush queued ahead of it gives its turn back
/// (`cancel_flush`), the held range is released, and a chain retires.
fn release_write_blocker() {
    let device = dev();
    match PARKS.fetch_add(1, Ordering::SeqCst) {
        // A flush (thread 2) queues behind the held write and is killed
        // while it waits.
        0 => block_wait_host::as_thread(2, || {
            let flush = block_wait_host::during_sleep(block_wait_host::cancel_current, || device.flush());
            assert!(flush.is_err());
        }),
        1 => device.request_gate.release(HELD.load(Ordering::SeqCst)),
        // Slot 1's stand-in owner lets go outside the driver. A writer on
        // other sectors (thread 3) takes the slot and retires its chain
        // through the driver.
        2 => {
            device.with_engine(|engine| {
                assert_eq!(engine.free_slots(), 0);
                engine.unreserve(1);
            });
            block_wait_host::as_thread(3, || assert_eq!(device.write_sectors(200, &[0x5a; 512]), Ok(())));
        }
        _ => panic!("unexpected fourth admission wait"),
    }
}

fn write_under_refusal() {
    setup();
    let device = dev();
    HELD.store(device.request_gate.try_admit(0, 8, true).unwrap(), Ordering::SeqCst);
    device.with_engine(|engine| {
        assert_eq!(engine.reserve(0x51), Some(0));
        assert_eq!(engine.reserve(0x52), Some(1));
    });
    *PARK_HOOK.lock().unwrap() = Some(release_write_blocker);
    REFUSE_WAITER_ALLOCATION.store(true, Ordering::SeqCst);

    assert_eq!(device.write_sectors(0, &[0xa5; 512]), Ok(()));
    assert_eq!(PARKS.load(Ordering::SeqCst), 3);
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
            device.with_engine(|engine| engine.unreserve(1));
            device.request_gate.write_chains.wake_one();
        }
        _ => panic!("the killed write did not sleep for its turn"),
    }
}

fn killed_commit() {
    setup();
    let device = dev();
    HELD.store(device.request_gate.try_admit(0, 8, true).unwrap(), Ordering::SeqCst);
    device.with_engine(|engine| {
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
        let held = device.request_gate.try_admit(0, 8, true).unwrap();
        assert_eq!(device.write_sectors(0, &[0x5a; 512]), Err(crate::block::read_failure::KILLED_ERROR));
        assert_eq!(device.flush(), Err(crate::block::read_failure::KILLED_ERROR));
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
    HELD.store(device.request_gate.try_admit(0, 8, true).unwrap(), Ordering::SeqCst);
    device.with_engine(|engine| {
        assert_eq!(engine.reserve(0x51), Some(0));
        assert_eq!(engine.reserve(0x52), Some(1));
    });
    *PARK_HOOK.lock().unwrap() = Some(wait_for_range_then_stop);
    assert_eq!(device.write_sectors(100, &[0x11; 512]), Err(WEDGED_ERROR));
    assert_eq!(PARKS.load(Ordering::SeqCst), 1);
    assert!(device_log().is_empty());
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
        "write_under_refusal" => write_under_refusal(),
        "killed_commit" => killed_commit(),
        "stop_wakes_writers" => stop_wakes_writers(false),
        "broken_ring_wakes_writers" => stop_wakes_writers(true),
        case => panic!("unknown case {case}"),
    }
}
