//! A virtio device on the PCI bus of an x86-64 machine, through the modern
//! interface (virtio 1.0, 4.1.4: registers in memory, found by capabilities)
//! or the legacy one (4.1.4.8: registers in the I/O space of BAR 0). A
//! transitional device has both, and the modern one is used then.
//!
//! The device interrupts by MSI-X, which needs no knowledge of how the machine
//! wires its interrupt pins. A function without MSI-X uses its pin, where the
//! chipset's wiring is known (`irq::pci_intx_routing_known`).

use super::pci_transport::VirtioPciDevice;
use super::VirtioDevice;
#[cfg(not(test))]
use super::{blk_queue::split_queue_size, queue::{Virtqueue, MAX_DESCRIPTORS}};
#[cfg(not(test))]
use crate::drivers::pci::Device as PciDevice;

/// The device follows virtio 1.0, which the modern interface requires.
pub const VERSION_1: u64 = 1 << 32;
/// No entry of the MSI-X table: the event raises no interrupt (4.1.5.1.2).
#[cfg(not(test))]
const NO_VECTOR: u16 = 0xffff;

/// The registers of one device.
pub enum Transport {
    Legacy(VirtioDevice),
    Modern(VirtioPciDevice),
}

/// How a device reports the buffers it returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interrupt {
    /// By entry 0 of its MSI-X table, on this vector of the CPU.
    Message(u8),
    /// By its pin, on this shared line; its ISR register says whether it did.
    Line(u8),
}

impl Transport {
    pub fn notify_queue(&self, queue: u16) {
        match self {
            Self::Legacy(device) => device.notify_queue(queue),
            Self::Modern(device) => device.notify_queue_fast(queue as u32),
        }
    }

    /// Read the ISR register, which acknowledges an interrupt by the pin.
    pub fn read_isr(&self) -> u8 {
        match self {
            Self::Legacy(device) => device.read_isr(),
            Self::Modern(device) => device.read_interrupt_status() as u8,
        }
    }

    /// The device can no longer complete the requests it was given: it asks
    /// for a reset, it has been reset (DRIVER_OK is gone), or it no longer
    /// answers (a function that has gone away reads as all ones).
    pub fn has_failed(&self) -> bool {
        use super::status::{DEVICE_NEEDS_RESET, DRIVER_OK};
        let status = match self {
            Self::Legacy(device) => device.read_status(),
            Self::Modern(device) => device.read_status(),
        };
        status == u8::MAX || status & DRIVER_OK == 0 || status & DEVICE_NEEDS_RESET != 0
    }
}

#[cfg(not(test))]
impl Transport {
    /// Reset the device of `pci`, agree on those of the features `wanted` that
    /// it has, and choose its interrupt, whose handler is `handler`. Returns
    /// the features in force: VERSION_1 is one of them with the modern
    /// interface only. `name` is what /proc/interrupts calls the device.
    pub fn open(
        pci: &PciDevice,
        wanted: u64,
        handler: fn(),
        name: &'static str,
    ) -> Result<(Self, u64, Interrupt), &'static str> {
        let (mut transport, features) = Self::negotiate(pci, wanted)?;
        let interrupt = match crate::arch_impl::x86_64::msi::enable_msix(pci, handler, name) {
            Ok(vector) => {
                if let Self::Legacy(device) = &mut transport {
                    device.msix_enabled();
                }
                Interrupt::Message(vector)
            }
            Err(reason) => {
                let known = crate::arch_impl::x86_64::irq::pci_intx_routing_known();
                if !known || !matches!(pci.interrupt_line, 10 | 11) {
                    log::warn!("VirtIO: no interrupt for {:02x}:{:02x}.{}: {}", pci.bus, pci.device, pci.function, reason);
                    transport.reset();
                    return Err("VirtIO: the device can raise no interrupt that this machine delivers");
                }
                pci.enable_intx();
                Interrupt::Line(pci.interrupt_line)
            }
        };
        if matches!(interrupt, Interrupt::Message(_)) {
            // Changes of the configuration are not followed.
            match &transport {
                Self::Legacy(device) => device.set_config_msix_vector(NO_VECTOR),
                Self::Modern(device) => device.set_config_msix_vector(NO_VECTOR),
            };
        }
        Ok((transport, features, interrupt))
    }

    fn negotiate(pci: &PciDevice, wanted: u64) -> Result<(Self, u64), &'static str> {
        if let Some(mut device) = VirtioPciDevice::probe(pci.clone()) {
            if device.read_device_features() & VERSION_1 != 0 {
                let wanted = wanted | VERSION_1;
                device.init(wanted)?;
                let features = device.device_features() & wanted;
                return Ok((Self::Modern(device), features));
            }
        }
        let registers = pci.bars[0];
        if !registers.is_valid() || !registers.is_io {
            return Err("VirtIO: the device has neither the modern nor the legacy interface");
        }
        pci.enable_bus_master();
        pci.enable_io_space();
        let mut device = VirtioDevice::new(registers.address as u16);
        let wanted = wanted as u32;
        device.init(wanted)?;
        let features = u64::from(device.read_device_features() & wanted);
        Ok((Self::Legacy(device), features))
    }

    /// Set up queue `index` and give it to the device. With `interrupts`, the
    /// device interrupts for the buffers it returns.
    pub fn setup_queue(&mut self, index: u16, interrupt: Interrupt, interrupts: bool) -> Result<Virtqueue, &'static str> {
        let entry = if interrupts { 0 } else { NO_VECTOR };
        let by_message = matches!(interrupt, Interrupt::Message(_));
        match self {
            Self::Modern(device) => {
                device.select_queue(index as u32);
                // The size can be lowered, to a power of two.
                let size = split_queue_size(device.get_queue_num_max(), MAX_DESCRIPTORS);
                if size < 4 {
                    return Err("VirtIO: a queue is missing or too small");
                }
                device.set_queue_num(size as u32);
                let queue = Virtqueue::new(size)?;
                device.set_queue_desc(queue.phys_addr());
                device.set_queue_avail(queue.avail_phys_addr());
                device.set_queue_used(queue.used_phys_addr());
                if by_message && device.set_queue_msix_vector(entry) != entry {
                    queue.release();
                    return Err("VirtIO: the device took no interrupt vector for a queue");
                }
                if !device.queue_notify_addr_valid(index as u32) {
                    queue.release();
                    return Err("VirtIO: a queue's doorbell is outside the notification registers");
                }
                device.set_queue_ready(true);
                device.cache_queue_notify_addr(index as u32);
                Ok(queue)
            }
            Self::Legacy(device) => {
                device.select_queue(index);
                // The device's size stands: its register is read-only.
                let size = device.get_queue_size();
                if size < 4 {
                    return Err("VirtIO: a queue is missing or too small");
                }
                let queue = Virtqueue::new(size)?;
                let set = device.set_queue_address(queue.phys_addr()).and_then(|page| {
                    if device.get_queue_address() != page {
                        Err("VirtIO: the device did not take a queue's address")
                    } else if by_message && device.set_queue_msix_vector(entry) != entry {
                        Err("VirtIO: the device took no interrupt vector for a queue")
                    } else {
                        Ok(())
                    }
                });
                if let Err(error) = set {
                    // Address 0 tells a legacy device that the queue is not in use.
                    device.set_queue_address(0)?;
                    queue.release();
                    return Err(error);
                }
                Ok(queue)
            }
        }
    }

    /// Stop the device's use of its queues and buffers.
    pub fn reset(&self) {
        match self {
            Self::Legacy(device) => device.reset(),
            Self::Modern(device) => device.reset(),
        }
    }

    /// The queues are set up: the device may use them.
    pub fn driver_ok(&self) {
        match self {
            Self::Legacy(device) => device.driver_ok(),
            Self::Modern(device) => device.driver_ok(),
        }
    }

    pub fn is_modern(&self) -> bool {
        matches!(self, Self::Modern(_))
    }

    /// Bytes of the device's own configuration that can be read. The legacy
    /// interface does not tell.
    pub fn config_bytes(&self) -> usize {
        match self {
            Self::Legacy(_) => usize::MAX,
            Self::Modern(device) => device.config_bytes(),
        }
    }

    /// Changes with the configuration; the legacy interface has no such number.
    pub fn config_generation(&self) -> Option<u32> {
        match self {
            Self::Legacy(_) => None,
            Self::Modern(device) => Some(device.config_generation()),
        }
    }

    // The device's own configuration, each field read at its width (4.1.3.1).

    pub fn read_config_u8(&self, offset: u16) -> u8 {
        match self {
            Self::Legacy(device) => device.read_config_u8(offset),
            Self::Modern(device) => device.read_config_u8(offset.into()),
        }
    }

    pub fn read_config_u16(&self, offset: u16) -> u16 {
        match self {
            Self::Legacy(device) => device.read_config_u16(offset),
            Self::Modern(device) => device.read_config_u16(offset.into()),
        }
    }

    pub fn read_config_u32(&self, offset: u16) -> u32 {
        match self {
            Self::Legacy(device) => device.read_config_u32(offset),
            Self::Modern(device) => device.read_config_u32(offset.into()),
        }
    }
}
