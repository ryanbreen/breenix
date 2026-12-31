//! A virtio network device on a PCI bus, behind the interface of the kernel's
//! `pci_x86`. It reads and writes the driver's rings in host memory, by virtio
//! 1.0 sections 2.4 and 5.1, and counts what costs the guest an exit or an
//! interrupt.
use super::queue::Virtqueue;
use crate::drivers::pci::Device as PciDevice;
use std::sync::Mutex;

pub const VERSION_1: u64 = 1 << 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interrupt {
    Message(u8),
    Line(u8),
}

/// Where the driver put one queue.
#[derive(Clone, Copy, Default)]
struct Ring {
    desc: u64,
    avail: u64,
    used: u64,
    size: u16,
    /// Chains taken from the available ring, modulo 2^16.
    seen: u16,
}

/// A frame the driver sent: the lengths of its descriptors, and their bytes.
pub struct Sent {
    pub parts: Vec<usize>,
    pub bytes: Vec<u8>,
}

pub struct Device {
    offered: u64,
    handler: Option<fn()>,
    rings: [Ring; 2],
    /// Transmitted chains stay with the device until `finish_tx`.
    pub holds_tx: bool,
    held: Vec<u16>,
    pub sent: Vec<Sent>,
    /// Doorbell writes per queue.
    pub notices: [usize; 2],
    pub interrupts: usize,
}

static DEVICE: Mutex<Device> = Mutex::new(Device {
    offered: 0,
    handler: None,
    rings: [Ring { desc: 0, avail: 0, used: 0, size: 0, seen: 0 }; 2],
    holds_tx: false,
    held: Vec::new(),
    sent: Vec::new(),
    notices: [0; 2],
    interrupts: 0,
});

pub fn with<R>(f: impl FnOnce(&mut Device) -> R) -> R {
    f(&mut DEVICE.lock().unwrap())
}

/// The features the device offers from now on.
pub fn offer(features: u64) {
    with(|d| d.offered = features);
}

unsafe fn load16(address: u64) -> u16 {
    core::ptr::read_volatile(address as *const u16)
}

impl Ring {
    /// The head of the next chain the driver offered.
    fn next(&mut self) -> Option<u16> {
        unsafe {
            if load16(self.avail + 2) == self.seen {
                return None;
            }
            let head = load16(self.avail + 4 + 2 * u64::from(self.seen % self.size));
            self.seen = self.seen.wrapping_add(1);
            Some(head)
        }
    }

    /// The descriptors of the chain at `head`: address, length, and flags.
    fn chain(&self, head: u16) -> Vec<(u64, u32, u16)> {
        let mut chain = Vec::new();
        let mut at = head;
        loop {
            assert!(at < self.size && chain.len() < usize::from(self.size));
            let desc = self.desc + 16 * u64::from(at);
            let (address, len, flags) = unsafe {
                (*(desc as *const u64), *((desc + 8) as *const u32), load16(desc + 12))
            };
            chain.push((address, len, flags));
            if flags & 1 == 0 {
                return chain;
            }
            at = unsafe { load16(desc + 14) };
        }
    }

    fn finish(&self, head: u16, written: u32) {
        unsafe {
            let index = load16(self.used + 2);
            let entry = (self.used + 4 + 8 * u64::from(index % self.size)) as *mut u32;
            entry.write_volatile(head.into());
            entry.add(1).write_volatile(written);
            ((self.used + 2) as *mut u16).write_volatile(index.wrapping_add(1));
        }
    }
}

impl Device {
    fn transmit(&mut self) {
        while let Some(head) = self.rings[1].next() {
            let chain = self.rings[1].chain(head);
            let mut bytes = Vec::new();
            for &(address, len, flags) in &chain {
                assert_eq!(flags & 2, 0, "a transmit buffer is read by the device");
                bytes.extend_from_slice(unsafe { core::slice::from_raw_parts(address as *const u8, len as usize) });
            }
            self.sent.push(Sent { parts: chain.iter().map(|part| part.1 as usize).collect(), bytes });
            if self.holds_tx {
                self.held.push(head);
            } else {
                self.rings[1].finish(head, 0);
            }
        }
    }

    /// Return the transmitted chains that `holds_tx` kept.
    pub fn finish_tx(&mut self) {
        for head in std::mem::take(&mut self.held) {
            self.rings[1].finish(head, 0);
        }
    }
}

/// A frame arrives behind a header of `header` bytes; the device interrupts
/// unless the driver asked it not to. False when no buffer is posted.
pub fn deliver(header: usize, frame: &[u8]) -> bool {
    let handler = with(|d| {
        let ring = &mut d.rings[0];
        let head = ring.next()?;
        let chain = ring.chain(head);
        let (address, len, flags) = chain[0];
        assert!(chain.len() == 1 && flags & 2 != 0 && len as usize >= header + frame.len());
        unsafe {
            core::ptr::write_bytes(address as *mut u8, 0, header);
            core::ptr::copy_nonoverlapping(frame.as_ptr(), (address as *mut u8).add(header), frame.len());
        }
        ring.finish(head, (header + frame.len()) as u32);
        let quiet = unsafe { load16(ring.avail) } & 1 != 0;
        d.interrupts += usize::from(!quiet);
        Some(d.handler.filter(|_| !quiet))
    });
    if let Some(Some(handler)) = handler {
        handler();
    }
    handler.is_some()
}

pub struct Transport {
    modern: bool,
}

impl Transport {
    pub fn open(
        _pci: &PciDevice,
        wanted: u64,
        handler: fn(),
        _name: &'static str,
    ) -> Result<(Self, u64, Interrupt), &'static str> {
        with(|d| {
            d.handler = Some(handler);
            let features = d.offered & (wanted | VERSION_1);
            Ok((Self { modern: features & VERSION_1 != 0 }, features, Interrupt::Message(64)))
        })
    }

    pub fn setup_queue(&mut self, index: u16, _: Interrupt, _: bool) -> Result<Virtqueue, &'static str> {
        let queue = Virtqueue::new(256)?;
        with(|d| {
            d.rings[usize::from(index)] = Ring {
                desc: queue.phys_addr(),
                avail: queue.avail_phys_addr(),
                used: queue.used_phys_addr(),
                size: 256,
                seen: 0,
            };
        });
        Ok(queue)
    }

    pub fn notify_queue(&self, queue: u16) {
        with(|d| {
            d.notices[usize::from(queue)] += 1;
            if queue == 1 {
                d.transmit();
            }
        });
    }

    pub fn read_config_u8(&self, offset: u16) -> u8 {
        [0x52, 0x54, 0, 0x12, 0x34, 0x56][usize::from(offset)]
    }

    /// Its status: a link.
    pub fn read_config_u16(&self, _: u16) -> u16 {
        1
    }

    pub fn read_isr(&self) -> u8 {
        1
    }

    pub fn is_modern(&self) -> bool {
        self.modern
    }

    pub fn reset(&self) {}
    pub fn driver_ok(&self) {}
}
