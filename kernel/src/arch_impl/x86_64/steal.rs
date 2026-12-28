//! The time that a KVM host held this machine's processors back: a virtual
//! processor that had work to run waited for a real one.
//!
//! The host writes it for each processor into a record whose address the
//! processor gives it (Linux's Documentation/virt/kvm/x86/msr.rst,
//! MSR_KVM_STEAL_TIME): the nanoseconds (u64) at 0 and a version (u32) at 8,
//! which is odd while the host writes.
use core::sync::atomic::{fence, AtomicUsize, Ordering};

use crate::task::scheduler::MAX_CPUS;

const MSR_KVM_STEAL_TIME: u32 = 0x4b56_4d03;
/// The feature bit that offers the MSR (cpuid.rst, KVM_FEATURE_STEAL_TIME).
const FEATURE_STEAL_TIME: u32 = 1 << 5;
const ENABLE: u64 = 1;
/// The size of a record, which is also its alignment.
const RECORD: usize = 64;
const _: () = assert!(MAX_CPUS * RECORD <= 4096);

/// The page that holds a record for each processor; 0 where no host offers them.
static RECORDS: AtomicUsize = AtomicUsize::new(0);

/// Give the host the record of the executing processor, `cpu`. The boot
/// processor comes first and allocates them.
pub(super) fn init_local(cpu: usize) {
    if cpu >= MAX_CPUS || super::timer::kvm_features() & FEATURE_STEAL_TIME == 0 {
        return;
    }
    let offset = crate::memory::physical_memory_offset().as_u64();
    if cpu == 0 && RECORDS.load(Ordering::Relaxed) == 0 {
        let Some(frame) = crate::memory::frame_allocator::allocate_frame() else { return };
        let page = (offset + frame.start_address().as_u64()) as *mut u8;
        // SAFETY: `page` maps the frame just allocated, which is this module's
        // for good.
        unsafe { core::ptr::write_bytes(page, 0, 4096) };
        RECORDS.store(page as usize, Ordering::Release);
    }
    let records = RECORDS.load(Ordering::Acquire);
    if records == 0 {
        return;
    }
    let record = (records + cpu * RECORD) as u64 - offset;
    // SAFETY: the host offers the MSR, and it writes this processor's record alone.
    unsafe { x86_64::registers::model_specific::Msr::new(MSR_KVM_STEAL_TIME).write(record | ENABLE) };
}

/// For how many nanoseconds the host has held `cpu` back since it started.
pub fn stolen_ns(cpu: usize) -> u64 {
    let records = RECORDS.load(Ordering::Acquire);
    if records == 0 || cpu >= MAX_CPUS {
        return 0;
    }
    let record = records + cpu * RECORD;
    loop {
        // SAFETY: the record is in the page `init_local` allocated for good.
        let (version, ns, again) = unsafe {
            let version = core::ptr::read_volatile((record + 8) as *const u32);
            fence(Ordering::Acquire);
            let ns = core::ptr::read_volatile(record as *const u64);
            fence(Ordering::Acquire);
            (version, ns, core::ptr::read_volatile((record + 8) as *const u32))
        };
        if version & 1 == 0 && version == again {
            return ns;
        }
        core::hint::spin_loop();
    }
}
