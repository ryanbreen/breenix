//! One kernel-owned frame, mapped read-only in each user address space.

#[cfg(target_arch = "aarch64")]
use crate::memory::arch_stub::{Page, PageTableFlags, PhysFrame, VirtAddr};
use crate::memory::frame_allocator::{
    allocate_frame, deallocate_frame, register_external_leaf_frame,
};
use crate::memory::process_memory::ProcessPageTable;
use core::sync::atomic::{fence, AtomicI64, AtomicU64, Ordering};
#[cfg(target_arch = "x86_64")]
use x86_64::{structures::paging::{Page, PageTableFlags, PhysFrame}, VirtAddr};

#[path = "../../../libs/libbreenix/src/clock_page.rs"]
mod abi;
use abi::ClockPage;

// Outside the mmap, ELF, and stack-growth ranges on both architectures.
const ADDRESS: u64 = crate::memory::layout::MMAP_REGION_END;
const PAGE_SIZE: u64 = 4096;
const _: () = assert!(core::mem::size_of::<ClockPage>() <= PAGE_SIZE as usize);
const _: () = assert!(
    ADDRESS + PAGE_SIZE <= crate::memory::layout::USER_STACK_REGION_START
        - crate::memory::layout::MAX_USER_STACK_SIZE
);

static SHARED: spin::Once<(PhysFrame, &'static ClockPage)> = spin::Once::new();

/// Initialize after counter calibration and the boot RTC read, before userspace.
pub(crate) fn init() {
    let Some(frame) = allocate_frame() else { return };
    if register_external_leaf_frame(frame).is_err() {
        deallocate_frame(frame);
        return;
    }
    let (frequency, monotonic_base_ticks) =
        crate::arch_impl::current::timer::user_clock_calibration().unwrap_or((0, 0));
    let address = crate::memory::physical_memory_offset() + frame.start_address().as_u64();
    // SAFETY: the kernel owns this frame for the rest of the boot. Zero the
    // entire frame before making any byte of it readable from userspace.
    let page = unsafe {
        address.as_mut_ptr::<u8>().write_bytes(0, PAGE_SIZE as usize);
        let page = address.as_mut_ptr::<ClockPage>();
        page.write(ClockPage {
            frequency,
            monotonic_base_ticks,
            sequence: AtomicU64::new(0),
            realtime_seconds: AtomicI64::new(super::rtc::get_boot_wall_time() as i64),
            realtime_nanos: AtomicU64::new(0),
            slew_start: AtomicU64::new(0),
            slew_delta: AtomicI64::new(0),
        });
        &*page
    };
    SHARED.call_once(|| (frame, page));
}

pub(crate) fn address() -> u64 {
    if SHARED.get().is_some() { ADDRESS } else { 0 }
}

#[inline]
pub(crate) fn intersects(start: u64, end: u64) -> bool {
    start < ADDRESS + PAGE_SIZE && ADDRESS < end && SHARED.get().is_some()
}

pub(crate) fn map(table: &mut ProcessPageTable) -> Result<(), &'static str> {
    if let Some((frame, _)) = SHARED.get() {
        table.map_page(
            Page::containing_address(VirtAddr::new(ADDRESS)),
            *frame,
            PageTableFlags::PRESENT | PageTableFlags::USER_ACCESSIBLE | PageTableFlags::NO_EXECUTE,
        )?;
    }
    Ok(())
}

/// Called by the serialized kernel wall-clock writer.
pub(super) fn publish_wall(offset_seconds: i64, nanos: u64, slew_start: u64, slew_delta: i64) {
    let Some((_, page)) = SHARED.get() else { return };
    let seq = page.sequence.load(Ordering::Relaxed);
    page.sequence.store(seq.wrapping_add(1), Ordering::Relaxed);
    fence(Ordering::Release);
    page.realtime_seconds.store(
        (super::rtc::get_boot_wall_time() as i64).wrapping_add(offset_seconds),
        Ordering::Relaxed,
    );
    page.realtime_nanos.store(nanos, Ordering::Relaxed);
    page.slew_start.store(slew_start, Ordering::Relaxed);
    page.slew_delta.store(slew_delta, Ordering::Relaxed);
    page.sequence.store(seq.wrapping_add(2), Ordering::Release);
}
