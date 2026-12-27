//! Run the VirGL wire builder and split queue against host DMA and PCI fixtures.
extern crate alloc;

const PAGE: usize = 4096;
const POISON: u32 = 0x3C5A_A5C3;

mod gpu {
    pub mod arch {
        pub fn counter() -> u64 {
            unreachable!("terminal submission is outside this fixture")
        }
    }

    pub mod panic {
        pub struct Access;
        impl Access {
            pub fn enter() -> Self {
                Self
            }
        }
    }

    pub mod dma {
        use std::cell::{Cell, UnsafeCell};

        pub const PAGE: usize = 4096;
        thread_local! {
            static FRAMES_REFUSED: Cell<bool> = const { Cell::new(false) };
            static REFUSE_AT: Cell<usize> = const { Cell::new(0) };
            static FRAME_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
        }

        pub fn refuse_frames() {
            FRAMES_REFUSED.set(true);
        }

        pub fn refuse_frame_at(ordinal: usize) {
            FRAME_ATTEMPTS.set(0);
            REFUSE_AT.set(ordinal);
        }

        pub fn frame_attempts() -> usize {
            FRAME_ATTEMPTS.get()
        }

        pub fn clean(_: u64, _: usize) {}
        pub fn invalidate(_: u64, _: usize) {}

        pub struct DmaBox(Box<[UnsafeCell<u64>]>, usize);
        impl DmaBox {
            pub fn try_new(len: usize) -> Option<Self> {
                let attempt = FRAME_ATTEMPTS.get() + 1;
                FRAME_ATTEMPTS.set(attempt);
                (!FRAMES_REFUSED.get() && REFUSE_AT.get() != attempt).then(|| {
                    Self(
                        (0..len.div_ceil(8)).map(|_| UnsafeCell::new(0)).collect(),
                        len,
                    )
                })
            }

            #[cfg(target_arch = "aarch64")]
            pub fn as_ref(&self) -> &[u8] {
                unsafe { std::slice::from_raw_parts(self.0.as_ptr().cast(), self.1) }
            }
            pub fn addr(&self) -> u64 {
                self.0.as_ptr() as u64
            }
            pub fn len(&self) -> usize {
                self.1
            }
            pub fn as_mut(&mut self) -> &mut [u8] {
                // The pinned host allocation covers the logical buffer.
                unsafe { std::slice::from_raw_parts_mut(self.0.as_mut_ptr().cast(), self.1) }
            }
            pub fn put_u32(&mut self, at: usize, v: u32) {
                self.as_mut()[at..at + 4].copy_from_slice(&v.to_le_bytes());
            }
            pub fn put_u64(&mut self, at: usize, v: u64) {
                self.as_mut()[at..at + 8].copy_from_slice(&v.to_le_bytes());
            }
            pub fn u32_at(&self, at: usize) -> u32 {
                unsafe {
                    (self.addr() as *const u8)
                        .add(at)
                        .cast::<u32>()
                        .read_unaligned()
                        .to_le()
                }
            }
            pub fn u64_at(&self, at: usize) -> u64 {
                unsafe {
                    (self.addr() as *const u8)
                        .add(at)
                        .cast::<u64>()
                        .read_unaligned()
                        .to_le()
                }
            }
            pub fn publish(&self) {}
            pub fn observe(&self) {}
        }

        pub struct Pages(Vec<DmaBox>);
        impl Pages {
            pub fn new(count: usize) -> Option<Self> {
                (0..count)
                    .map(|_| DmaBox::try_new(PAGE))
                    .collect::<Option<_>>()
                    .map(Self)
            }
            pub fn count(&self) -> usize {
                self.0.len()
            }
            pub fn page_addr(&self, index: usize) -> u64 {
                self.0[index].addr()
            }
            pub fn page_va(&self, index: usize) -> u64 {
                self.page_addr(index)
            }
            pub fn maintain(&self, _: usize, _: usize, _: bool) {}
            pub fn fill(&self, _: usize, _: usize, _: u8) {
                // Queue construction starts with already zeroed pages.
            }
            pub fn write(&self, _: usize, _: &[u8]) {
                // No test reads what a command's own pages hold.
            }
            /// No two pages are next to each other.
            pub fn try_runs(&self) -> Option<Vec<(u64, u32)>> {
                Some(self.0.iter().map(|page| (page.addr(), PAGE as u32)).collect())
            }
        }

        pub struct WordBuf;
        impl WordBuf {
            pub fn new() -> Self {
                Self
            }
            pub fn len(&self) -> usize {
                0
            }
            pub fn page_count(&self) -> usize {
                0
            }
            pub fn page(&self, _: usize) -> &Pages {
                unreachable!()
            }
            pub fn word(&self, _: usize) -> u32 {
                unreachable!()
            }
            pub fn push(&mut self, _: u32) -> bool {
                unreachable!()
            }
        }
    }
}

mod drivers {
    #[cfg(target_arch = "aarch64")]
    pub mod pci {
        pub struct Device;
        impl Device {
            pub(crate) fn claim(&self, driver: &'static str) {
                unreachable!("the queue fixture cannot claim a PCI device for {driver}")
            }
        }
        pub const VIRTIO_VENDOR_ID: u16 = 0x1af4;
        pub fn find_device(_: u16, _: u16) -> Option<Device> {
            unreachable!()
        }
    }
    pub mod virtio {
        pub mod pci_transport {
            pub struct VirtioPciDevice;
            #[cfg(target_arch = "aarch64")]
            impl VirtioPciDevice {
                pub fn probe(_: crate::drivers::pci::Device) -> Option<Self> {
                    unreachable!()
                }
                pub fn pci_device(&self) -> &crate::drivers::pci::Device {
                    unreachable!("the queue fixture has no PCI device")
                }
                pub fn isr_address(&self) -> Option<u64> {
                    unreachable!()
                }
                pub fn device_features(&self) -> u64 {
                    unreachable!()
                }
                pub fn read_config_u32(&self, _: usize) -> u32 {
                    unreachable!()
                }
                pub fn notify_queue_fast(&self, _: u16) {
                    unreachable!()
                }
            }
            impl VirtioPciDevice {
                pub fn init(&mut self, _: u64) -> Result<(), &'static str> {
                    unreachable!()
                }
                pub fn select_queue(&mut self, _: u16) {
                    unreachable!()
                }
                pub fn get_queue_num_max(&self) -> u32 {
                    unreachable!()
                }
                pub fn set_config_msix_vector(&mut self, _: u16) -> u16 {
                    unreachable!()
                }
                pub fn set_queue_num(&mut self, _: u32) {
                    unreachable!()
                }
                pub fn set_queue_desc(&mut self, _: u64) {
                    unreachable!()
                }
                pub fn set_queue_avail(&mut self, _: u64) {
                    unreachable!()
                }
                pub fn set_queue_used(&mut self, _: u64) {
                    unreachable!()
                }
                pub fn set_queue_msix_vector(&mut self, _: u16) -> u16 {
                    unreachable!()
                }
                pub fn set_queue_ready(&mut self, _: bool) {
                    unreachable!()
                }
                pub fn cache_queue_notify_addr(&mut self, _: u16) {
                    unreachable!()
                }
                pub fn driver_ok(&mut self) {
                    unreachable!()
                }
                pub fn cached_notify_address(&self, _: u16) -> Option<u64> {
                    unreachable!()
                }
                pub fn read_status(&self) -> u8 {
                    unreachable!()
                }
                pub fn reset(&mut self) {
                    unreachable!()
                }
            }
        }
    }
}

// The platform's PCI probe is outside the fixture. Run the real queue and
// resource command on the host, regardless of the host architecture.
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/gpu/virgl/mod.rs"]
mod virgl;

mod arch {
    #[cfg(target_arch = "aarch64")]
    pub fn route(_: &crate::drivers::pci::Device) -> Result<crate::virgl::Irq, &'static str> {
        unreachable!()
    }
}

#[cfg(target_arch = "aarch64")]
mod signal {
    pub fn monotonic_nanos() -> u64 {
        unreachable!()
    }
}
