//! Host checks of the virtio-net drivers: MMIO for ARM64, and PCI for x86-64,
//! whose device is `drivers::virtio::pci_x86`. `drivers::virtio` mounts the
//! kernel's own driver files unchanged; the modules beside it stand in for the
//! kernel services those files call. Register accesses reach `device`, a fake
//! virtio-mmio network device that keeps its registers and reads and writes
//! the driver's rings in host memory, as a device would by DMA. The direct map
//! offset is 0 here, so a ring's "physical" address is its host address.
//!
//! Each file in `tests/` is one scenario in its own process: the driver keeps
//! its device in statics and is initialised once.

extern crate alloc;
// The names by which the x86-64 driver knows two crates.
extern crate self as log;
extern crate self as x86_64;

pub mod device;
#[path = "../../../kernel/src/sync/line.rs"]
mod line;
mod sync {
    pub(crate) use super::line;
}
pub mod net;
pub mod support;

/// The kernel's `serial_println!`, discarded.
#[macro_export]
macro_rules! serial_println {
    ($($arg:tt)*) => {{
        let _ = format_args!($($arg)*);
    }};
}

/// `log::info!`, discarded.
#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => {{
        let _ = format_args!($($arg)*);
    }};
}

pub mod instructions {
    pub mod interrupts {
        pub fn without_interrupts<R>(f: impl FnOnce() -> R) -> R {
            f()
        }
    }
}

pub mod drivers;

pub mod arch_impl {
    pub mod aarch64 {
        /// Device-register accesses go to the fake device.
        pub mod mmio {
            pub unsafe fn read8(address: *const u8) -> u8 {
                crate::device::read8(address as u64)
            }
            pub unsafe fn read16(address: *const u16) -> u16 {
                crate::device::read16(address as u64)
            }
            pub unsafe fn read32(address: *const u32) -> u32 {
                crate::device::read32(address as u64)
            }
            pub unsafe fn write32(address: *mut u32, value: u32) {
                crate::device::write32(address as u64, value)
            }
        }
        pub mod gic {
            pub struct Gicv2;
            impl crate::arch_impl::traits::InterruptController for Gicv2 {
                fn enable_irq(irq: u8) {
                    crate::device::note_irq_enabled(irq);
                }
            }
        }
        pub mod smp {
            pub const MAX_CPUS: usize = 8;
            /// The CPUs firmware reports, as PSCI enumeration reports them on QEMU.
            pub fn reported_cpus() -> (u64, &'static str) {
                (crate::device::reported_cpus(), "psci")
            }
        }
    }
    pub mod traits {
        pub trait InterruptController {
            fn enable_irq(irq: u8);
        }
    }
}

pub mod memory {
    pub mod dma {
        use std::alloc::{alloc_zeroed, dealloc, Layout};

        pub enum Limit { Any }
        pub struct DmaBuffer {
            ptr: *mut u8,
            layout: Layout,
        }
        unsafe impl Send for DmaBuffer {}
        unsafe impl Sync for DmaBuffer {}
        impl DmaBuffer {
            pub fn virt(&self) -> *mut u8 { self.ptr }
            pub fn bus(&self) -> u64 { self.ptr as u64 }
            pub fn leak(self) -> (*mut u8, u64) { (self.ptr, self.bus()) }
            pub fn free(self) {
                unsafe { dealloc(self.ptr, self.layout) };
            }
        }
        pub fn alloc(bytes: usize, _: Limit) -> Option<DmaBuffer> {
            let frames = bytes.div_ceil(4096);
            if frames == 0 || !crate::device::allocation_allowed(frames) { return None; }
            let layout = Layout::from_size_align(frames * 4096, 4096).ok()?;
            let ptr = unsafe { alloc_zeroed(layout) };
            (!ptr.is_null()).then_some(DmaBuffer { ptr, layout })
        }
        pub fn bus_of(virt: u64) -> u64 { virt }
        pub fn queue_page_number(bus: u64) -> Result<u32, &'static str> {
            u32::try_from(bus >> 12).map_err(|_| "DMA address out of range")
        }
    }

    #[derive(Clone, Copy)]
    pub struct VirtAddr(u64);
    impl VirtAddr {
        pub fn as_u64(self) -> u64 {
            self.0
        }
    }
    /// The direct map is the identity here.
    pub fn physical_memory_offset() -> VirtAddr {
        VirtAddr(0)
    }

    pub mod frame_allocator {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct PhysAddr(u64);
        impl PhysAddr {
            pub fn as_u64(self) -> u64 {
                self.0
            }
        }
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct PhysFrame(u64);
        impl PhysFrame {
            pub fn start_address(self) -> PhysAddr {
                PhysAddr(self.0)
            }
        }

        /// `count` adjacent 4 KiB frames from the host heap, kept for the
        /// process, and filled with 0xA5 as freshly allocated frames hold old data.
        pub fn allocate_contiguous_frames(
            count: usize,
            out: &mut [Option<PhysFrame>],
        ) -> Option<PhysFrame> {
            if count == 0 || out.len() < count || !crate::device::allocation_allowed(count) {
                return None;
            }
            let layout = std::alloc::Layout::from_size_align(count * 4096, 4096).ok()?;
            // SAFETY: `count` is at least 1; the memory is kept for the process.
            let base = unsafe { std::alloc::alloc(layout) };
            if base.is_null() {
                return None;
            }
            unsafe { core::ptr::write_bytes(base, 0xA5, count * 4096) };
            for (i, slot) in out[..count].iter_mut().enumerate() {
                *slot = Some(PhysFrame(base as u64 + 4096 * i as u64));
            }
            Some(PhysFrame(base as u64))
        }
    }
}

pub mod irq_safe_mutex {
    /// No interrupts on the host: the kernel's lock is the spin lock it wraps.
    pub struct IrqSafeMutex<T>(spin::Mutex<T>);
    impl<T> IrqSafeMutex<T> {
        pub const fn new(value: T) -> Self {
            Self(spin::Mutex::new(value))
        }
        pub fn lock(&self) -> spin::MutexGuard<'_, T> {
            self.0.lock()
        }
        pub fn try_lock(&self) -> Option<spin::MutexGuard<'_, T>> {
            self.0.try_lock()
        }
    }
}

pub mod task {
    pub mod deferred_work {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum DeferredKind {
            NetRx,
        }
        pub fn post_deferred(kind: DeferredKind) {
            crate::device::note_softirq(kind);
        }
    }
}
