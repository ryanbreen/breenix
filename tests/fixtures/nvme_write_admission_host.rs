use std::sync::atomic::{fence, AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

#[allow(dead_code)] // The shared host hooks also serve multi-waiter fixtures.
mod block_wait_host;
#[allow(dead_code)] // This controller has no IRQ-side admission wake.
mod block_wait;
use block_wait::AdmissionWait;

mod sync {
    pub struct IrqSpinLock<T>(std::sync::Mutex<T>);
    impl<T> IrqSpinLock<T> {
        pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
        pub fn try_lock(&self) -> Option<std::sync::MutexGuard<'_, T>> { self.0.try_lock().ok() }
    }
}

mod task {
    pub mod event_queue { pub use crate::block_wait_host::Hooks; }
    pub mod park_core { pub use crate::block_wait_host::ParkHooks; }
    pub mod thread {
        pub use crate::block_wait_host::{current_kill_pending, KillCustody};
        pub fn current_wait_must_unwind() -> bool { current_kill_pending() }
    }
    pub mod park {
        pub use crate::block_wait_host::Arrival;
        pub fn release_baseline() {}
        pub fn retake_baseline(_: ()) {}
        use super::waitqueue::WaitQueueHead;

        #[derive(Clone, Copy, PartialEq)]
        pub enum IoContext {
            Sleepable,
        }
        pub enum WaitMode {
            Uninterruptible,
        }
        #[allow(dead_code)] // The fixture injects only the allocation-refused wait end.
        pub enum WaitEnd {
            NoMemory,
            Killed,
            Woken,
        }

        pub fn io_context() -> Result<IoContext, ()> {
            Ok(IoContext::Sleepable)
        }
        pub fn wait(
            _: &WaitQueueHead,
            ready: impl FnOnce() -> bool,
            _: Option<u64>,
            _: WaitMode,
        ) -> Result<WaitEnd, ()> {
            assert!(
                !ready(),
                "the owner must hold the gate during waiter allocation"
            );
            Ok(WaitEnd::NoMemory)
        }
    }

    pub mod waitqueue {
        pub use crate::block_wait_host::KernelHooks;
        pub struct WaitQueueHead;
        impl WaitQueueHead {
            pub const fn new() -> Self {
                Self
            }
            pub fn wake_up(&self) {}
            pub fn wake_up_one(&self) {}
        }
    }

    pub mod scheduler {
        pub fn current_thread_id() -> Option<u64> {
            Some(2)
        }
    }
}

mod block {
    pub enum HardwareDisk {
        Nvme(usize),
    }
    pub fn hardware_write_allowed(
        HardwareDisk::Nvme(controller): HardwareDisk,
        _: u64,
        _: usize,
    ) -> bool {
        controller != 0
    }
}

mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        unreachable!("the fixture completes the command on its interrupt path")
    }
}

struct Completion(AtomicU32);
impl Completion {
    fn reset(&self) {
        self.0.store(0, Ordering::Release);
    }
    fn complete(&self, token: u32) {
        self.0.store(token, Ordering::Release);
    }
    fn wait_timeout_uninterruptible(&self, token: u32, _: u64) -> Result<bool, i32> {
        complete_device_write();
        Ok(self.0.load(Ordering::Acquire) == token)
    }
}

include!("production.rs");

const SECTOR: u32 = 8;
const PAYLOAD: [u8; 512] = [0xa5; 512];
static CONTROLLER: OnceLock<NvmeController> = OnceLock::new();
static OWNER: Mutex<Option<RequestGuard<'static>>> = Mutex::new(None);

// Retire the existing owner through the controller guard.
fn run_park_hook() {
    let owner = OWNER.lock().unwrap().take().expect("one busy admission");
    match std::env::args().nth(1).as_deref() {
        Some("release") => drop(owner),
        Some("wedge") => owner.wedge(),
        _ => unreachable!("unknown NVMe wake case"),
    }
}

fn complete_device_write() {
    let controller = CONTROLLER.get().unwrap();
    assert_eq!(controller.read32(controller.sq_doorbell(IO_QUEUE_ID)), 1);
    // SAFETY: the fixture owns initialized queue and data memory for this command.
    let command = unsafe { std::slice::from_raw_parts(controller.io_sq.virt as *const u32, 16) };
    assert_eq!(command[0] & 0xff, u32::from(io_op::WRITE));
    assert_eq!(command[1], 1);
    assert_eq!(
        u64::from(command[6]) | (u64::from(command[7]) << 32),
        controller.data.phys
    );
    assert_eq!(&command[10..13], &[SECTOR, 0, 0]);
    let bytes =
        unsafe { std::slice::from_raw_parts(controller.data.virt as *const u8, PAYLOAD.len()) };
    assert_eq!(bytes, PAYLOAD);
    let cid = command[0] >> 16;
    unsafe {
        // DW3 of the first CQ entry: success, phase one, matching CID.
        std::ptr::write_volatile((controller.io_cq.virt as *mut u32).add(3), (1 << 16) | cid);
    }
    controller.drain_io_cq();
}

fn page() -> DmaPage {
    let words = Box::leak(Box::new([0u32; PAGE_SIZE / 4]));
    let addr = words.as_mut_ptr() as u64;
    DmaPage {
        phys: addr,
        virt: addr,
    }
}

fn main() {
    let mut identify_data = [0u8; PAGE_SIZE];
    identify_data[..8].copy_from_slice(&64u64.to_le_bytes());
    identify_data[130] = 9;
    let regs = Box::leak(Box::new([0u32; 2 * PAGE_SIZE / 4]));
    let controller = CONTROLLER.get_or_init(|| NvmeController {
        regs: regs.as_mut_ptr() as usize,
        doorbell_stride: 4,
        bus: 0,
        device: 0,
        function: 0,
        io_sq: page(),
        io_cq: page(),
        data: page(),
        sq_tail: AtomicU16::new(0),
        cq_head: AtomicU16::new(0),
        cq_phase: AtomicBool::new(true),
        cq_claim: AtomicBool::new(false),
        irq_driven: true,
        nsid: 1,
        namespace: identify::parse_namespace(&identify_data).unwrap(),
        volatile_write_cache: false,
        request_gate: RequestGate::new(),
        completion: Completion(AtomicU32::new(0)),
        next_token: AtomicU32::new(0),
        pending_token: AtomicU32::new(0),
        pending_cid: AtomicU32::new(0),
        completed_status: AtomicU32::new(NO_STATUS),
        ops_completed: AtomicU64::new(0),
    });
    controller
        .request_gate
        .locked
        .store(true, Ordering::Release);
    *OWNER.lock().unwrap() = Some(RequestGuard {
        gate: &controller.request_gate,
        release_on_drop: true,
        io: task::park::IoContext::Sleepable,
    });
    let result = controller.write_sectors(u64::from(SECTOR), &PAYLOAD);
    if std::env::args().nth(1).as_deref() == Some("wedge") {
        assert_eq!(result, Err("NVMe controller wedged after an abandoned command"));
        assert_eq!(controller.read32(controller.sq_doorbell(IO_QUEUE_ID)), 0);
        return;
    }
    assert_eq!(result, Ok(()));
    assert!(OWNER.lock().unwrap().is_none());
    assert_eq!(controller.read32(controller.cq_doorbell(IO_QUEUE_ID)), 1);
    assert_eq!(controller.ops_completed.load(Ordering::Relaxed), 1);
    assert!(!controller.request_gate.locked.load(Ordering::Acquire));
}
