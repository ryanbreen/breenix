//! The DMA API (E1 plan, 5.6). E1-7 adds `bus_address`, the checked
//! translation that replaces the drivers' private `virt_to_phys` helpers;
//! E1-8 adds `dma::alloc` with address limits. The check is in
//! `dma_core.rs`, which the host tests include.

#[path = "dma_core.rs"]
mod core_impl;
pub use core_impl::DmaError;
use core_impl::{AddressSpace, Region};

/// The kernel's address space: the VA windows, the kernel image and the
/// direct map, translated by the CPU (`AT S1E1R` on ARM64, whose output is
/// the IPA a device sees in a virtual machine, and a table walk on x86).
struct KernelSpace;

/// The kernel image's VA ranges, from its linker symbols.
#[cfg(target_arch = "aarch64")]
fn image() -> [(u64, u64); 2] {
    // SAFETY: each is a one-byte symbol of the linker script. No code here
    // reads one; `addr_of!` takes its address, which is safe.
    extern "C" {
        static __kernel_virt_start: u8;
        static __kernel_writable_end: u8;
        static __dma_start: u8;
        static __dma_end: u8;
    }
    core_impl::image_ranges(core_impl::ImageLayout {
        start: core::ptr::addr_of!(__kernel_virt_start) as u64,
        loaded_end: core::ptr::addr_of!(__kernel_writable_end) as u64,
        dma_start: core::ptr::addr_of!(__dma_start) as u64,
        dma_end: core::ptr::addr_of!(__dma_end) as u64,
    })
}

/// The kernel image's VA ranges, from its linker symbols.
#[cfg(target_arch = "x86_64")]
fn image() -> [(u64, u64); 2] {
    // SAFETY: each is a one-byte symbol of the linker. No code here reads
    // one; `addr_of!` takes its address, which is safe.
    extern "C" {
        static __ehdr_start: u8;
        static _end: u8;
    }
    let end = core::ptr::addr_of!(_end) as u64;
    core_impl::image_ranges(core_impl::ImageLayout {
        start: core::ptr::addr_of!(__ehdr_start) as u64,
        loaded_end: end,
        dma_start: end,
        dma_end: end,
    })
}

impl AddressSpace for KernelSpace {
    fn region(&self, va: u64) -> Region {
        if let Some(id) = super::kva::window_of(va) {
            return Region::Window { window: id as u8 };
        }
        if core_impl::in_ranges(&image(), va) {
            return Region::Image;
        }
        // Direct-map RAM is the RAM the frame allocator tracks: each such
        // frame has a metadata entry (4.2).
        let ram = super::direct_map_offset()
            .and_then(|offset| va.checked_sub(offset))
            .map(|pa| super::PhysFrame::containing_address(super::PhysAddr::new(pa)))
            .and_then(super::frame_allocator::frame_entry);
        if ram.is_some() {
            Region::DirectMap
        } else {
            Region::Other
        }
    }

    fn bus(&self, va: u64) -> Option<u64> {
        super::PhysAddrWrapper::from_kernel_virt(va as usize).ok()
    }
}

/// The device address of `[virt, virt + len)`. It must be one physically
/// contiguous run in the direct map or the kernel image; a span or vmap
/// address, a range that leaves usable RAM, and a range whose pages do not
/// follow each other in the device's address space are refused.
pub fn bus_address(virt: *const u8, len: usize) -> Result<u64, DmaError> {
    core_impl::bus_address(&KernelSpace, virt as u64, len as u64)
}

/// The device address of driver memory at `virt`: a static of the kernel
/// image or memory from `dma::alloc`, whose pages the direct map and the
/// image hold in one run, so the page at `virt` names the rest. This
/// replaces the drivers' private `virt_to_phys` helpers (5.6). Heap memory
/// is neither since E1-9: a span or vmap address, or one outside RAM and the
/// image, panics here with `bus_address`'s reason, at the call that would
/// have given the device another buffer's memory.
#[track_caller]
pub fn bus_of(virt: u64) -> u64 {
    bus_address(virt as *const u8, 1)
        .unwrap_or_else(|error| panic!("dma: {virt:#x} is not DMA memory: {error:?}"))
}

/// The value a legacy VirtIO queue register takes for a queue at bus
/// address `bus` (`dma_core::page_number_32`). A driver fails its
/// initialization on an error rather than program another page.
pub fn queue_page_number(bus: u64) -> Result<u32, &'static str> {
    core_impl::page_number_32(bus).map_err(|_| "VirtIO queue is above the 32-bit page-number register's reach")
}

/// The device addresses a buffer may use (5.6): below 4 GiB for a device
/// that addresses 32 bits, or anywhere.
pub use super::zone::Want as Limit;

/// Physically contiguous, zeroed memory for a device (5.6), from
/// `dma::alloc`. It holds its frames until `free`; it is neither `Copy` nor
/// `Clone`, so it is freed once.
///
/// It holds addresses only. Whoever reads or writes through `virt`, or gives
/// `bus` to a device, answers for the order of those accesses.
#[derive(Debug)]
pub struct DmaBuffer {
    virt: u64,
    bus: u64,
    phys: u64,
    frames: usize,
}

impl DmaBuffer {
    /// The CPU's address of the buffer, in the direct map.
    pub fn virt(&self) -> *mut u8 {
        self.virt as *mut u8
    }

    /// The address the device uses: the physical address, or the IPA in a
    /// virtual machine.
    pub fn bus(&self) -> u64 {
        self.bus
    }

    /// The buffer's first physical frame address.
    pub fn phys(&self) -> u64 {
        self.phys
    }

    /// The buffer's length in bytes: whole frames.
    pub fn len(&self) -> usize {
        self.frames * 4096
    }

    /// Keep the buffer for the rest of the boot, as a device's rings are.
    pub fn leak(self) -> (*mut u8, u64) {
        (self.virt(), self.bus)
    }

    /// Return the buffer's frames. The device must no longer use them, which
    /// each driver answers for: nothing here can check it.
    pub fn free(self) {
        for index in 0..self.frames as u64 {
            let frame = super::PhysFrame::containing_address(super::PhysAddr::new(self.phys + index * 4096));
            super::frame_allocator::deallocate_frame(frame);
        }
    }
}

/// `bytes` of physically contiguous, zeroed memory whose device addresses
/// `limit` allows, rounded up to whole frames, with the CPU's and the
/// device's address of it (5.6). The run is exact, not rounded to a power of
/// two. An empty result means the zones had no such run after the slow
/// path; a driver then fails its own initialization.
#[track_caller]
pub fn alloc(bytes: usize, limit: Limit) -> Option<DmaBuffer> {
    let frames = bytes.div_ceil(4096);
    let base = super::frame_allocator::allocate_dma_run(frames, limit)?;
    let phys = base * 4096;
    let Some(offset) = super::direct_map_offset() else {
        DmaBuffer { virt: 0, bus: 0, phys, frames }.free();
        return None;
    };
    let virt = offset + phys;
    // SAFETY: `allocate_dma_run` just claimed these `frames` frames, one after
    // another, for this call alone, and the direct map holds them, writable.
    unsafe { core::ptr::write_bytes(virt as *mut u8, 0, frames * 4096) };
    #[cfg(target_arch = "aarch64")]
    let bus = crate::platform_config::kernel_va_to_ipa(virt);
    #[cfg(target_arch = "x86_64")]
    let bus = phys;
    Some(DmaBuffer { virt, bus, phys, frames })
}
