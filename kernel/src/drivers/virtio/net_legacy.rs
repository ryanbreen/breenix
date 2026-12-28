//! VirtIO network device on the PCI bus of an x86-64 machine, through the
//! legacy interface or the modern one (`pci_x86`).
//!
//! One receive queue (0) and one transmit queue (1), without offloads and
//! without mergeable receive buffers, so each frame is in one buffer behind a
//! `virtio_net_hdr` (VirtIO 1.0 section 5.1.6). Each buffer is one 4 KiB page.
//!
//! The interrupt handler only raises NetRx, after it acknowledged the device
//! where the interrupt came by its pin. The transmit queue raises none: its
//! buffers are taken back when the next frame is sent. Receive, refill, and
//! transmit reclaim run in thread or softirq context under the device lock with
//! interrupts masked.

use super::pci_x86::{Interrupt, Transport, VERSION_1};
use super::queue::Virtqueue;
use crate::memory::dma::DmaBuffer;
use crate::task::deferred_work::{post_deferred, DeferredKind};
use alloc::vec::Vec;
use spin::{Mutex, Once};

/// The device has a MAC address in its configuration space.
const VIRTIO_NET_F_MAC: u64 = 1 << 5;
/// `virtio_net_hdr` without `num_buffers`, which the legacy interface has only
/// with mergeable buffers and the modern one always.
const LEGACY_HEADER: usize = 10;
const MODERN_HEADER: usize = 12;
const RX_QUEUE: u16 = 0;
const TX_QUEUE: u16 = 1;
/// Receive buffers kept posted to the device.
const RX_BUFFERS: usize = 256;
/// Transmit buffers, each reused once the device has consumed it.
const TX_BUFFERS: usize = 128;
/// Bytes of each buffer offered to the device: header plus a full frame.
const BUFFER_LEN: u32 = 2048;
/// Largest Ethernet frame sent, without FCS.
const FRAME_MAX: usize = 1514;
/// No buffer is posted on this descriptor.
const NO_BUFFER: u16 = u16::MAX;

/// What is used without the lock: by the interrupt handler, and to notify.
struct Shared {
    transport: Transport,
    interrupt: Interrupt,
    mac: [u8; 6],
}

struct Queues {
    header: usize,
    rx: Virtqueue,
    tx: Virtqueue,
    rx_buffers: Vec<DmaBuffer>,
    /// The receive buffer posted on each descriptor.
    rx_by_desc: [u16; 256],
    tx_buffers: Vec<DmaBuffer>,
    /// The transmit buffer in flight on each descriptor.
    tx_by_desc: [u16; 256],
    tx_free: Vec<u16>,
}

// SAFETY: the buffers are kernel pages reached through the direct map, used
// only under `QUEUES`' lock.
unsafe impl Send for Queues {}

static SHARED: Once<Shared> = Once::new();
static QUEUES: Mutex<Option<Queues>> = Mutex::new(None);

fn with_queues<R>(f: impl FnOnce(&Shared, &mut Queues) -> R) -> Option<R> {
    let shared = SHARED.get()?;
    x86_64::instructions::interrupts::without_interrupts(|| QUEUES.lock().as_mut().map(|queues| f(shared, queues)))
}

impl Queues {
    /// Post receive buffer `index` to the device.
    fn post_rx(&mut self, index: u16) -> Result<(), &'static str> {
        let address = self.rx_buffers[index as usize].bus();
        let desc = self
            .rx
            .post_buffer(address, BUFFER_LEN, true)
            .ok_or("VirtIO net: receive queue full")?;
        self.rx_by_desc[desc as usize] = index;
        Ok(())
    }

    /// Post the receive buffers and set up the transmit buffers.
    fn fill_buffers(&mut self) -> Result<(), &'static str> {
        // Descriptor addresses are 64 bits (virtio 1.0, 2.4.5), so a packet
        // buffer may be anywhere.
        let buffer = || {
            crate::memory::dma::alloc(4096, crate::memory::dma::Limit::Any).ok_or("VirtIO net: no memory for a buffer")
        };
        for index in 0..RX_BUFFERS.min(self.rx.queue_size() as usize) {
            self.rx_buffers.push(buffer()?);
            self.post_rx(index as u16)?;
        }
        for index in 0..TX_BUFFERS.min(self.tx.queue_size() as usize) {
            self.tx_buffers.push(buffer()?);
            self.tx_free.push(index as u16);
        }
        Ok(())
    }

    /// Free the memory. The device was reset, so it no longer uses it.
    fn release(self) {
        self.rx.release();
        self.tx.release();
        self.rx_buffers.into_iter().chain(self.tx_buffers).for_each(DmaBuffer::free);
    }

    /// Return every transmit buffer the device has finished with.
    fn reclaim_tx(&mut self) {
        while let Some((desc, _)) = self.tx.take_completed() {
            self.tx.release_chain(desc);
            let buffer = core::mem::replace(&mut self.tx_by_desc[desc as usize], NO_BUFFER);
            if buffer != NO_BUFFER {
                self.tx_free.push(buffer);
            }
        }
    }
}

/// Find the VirtIO network device and bring it up.
pub fn init() -> Result<(), &'static str> {
    let pci = crate::drivers::pci::find_virtio_net_devices()?
        .into_iter()
        .next()
        .ok_or("VirtIO net: no device on the PCI bus")?;
    let mut rx_buffers = Vec::new();
    rx_buffers.try_reserve_exact(RX_BUFFERS).map_err(|_| "VirtIO net RX buffer tracking")?;
    let mut tx_buffers = Vec::new();
    tx_buffers.try_reserve_exact(TX_BUFFERS).map_err(|_| "VirtIO net TX buffer tracking")?;
    let mut tx_free = Vec::new();
    tx_free.try_reserve_exact(TX_BUFFERS).map_err(|_| "VirtIO net TX free list")?;

    let (mut transport, features, interrupt) =
        Transport::open(&pci, VIRTIO_NET_F_MAC, message_interrupt, "virtio-net")?;
    if features & VIRTIO_NET_F_MAC == 0 {
        transport.reset();
        return Err("VirtIO net: device has no MAC address");
    }
    let mac = core::array::from_fn(|offset| transport.read_config_u8(offset as u16));
    let rx = transport.setup_queue(RX_QUEUE, interrupt, true).inspect_err(|_| transport.reset())?;
    let mut tx = match transport.setup_queue(TX_QUEUE, interrupt, false) {
        Ok(tx) => tx,
        Err(error) => {
            transport.reset();
            rx.release();
            return Err(error);
        }
    };
    // Behind a pin, the device has no other way to be told so.
    tx.suppress_interrupts();
    let mut queues = Queues {
        header: if features & VERSION_1 != 0 { MODERN_HEADER } else { LEGACY_HEADER },
        rx,
        tx,
        rx_buffers,
        rx_by_desc: [NO_BUFFER; 256],
        tx_buffers,
        tx_by_desc: [NO_BUFFER; 256],
        tx_free,
    };
    if let Err(error) = queues.fill_buffers() {
        transport.reset();
        queues.release();
        return Err(error);
    }
    log::info!(
        "VirtIO net: MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, {} interface, {:?}, queues of {} and {}, {} receive buffers",
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5],
        if transport.is_modern() { "modern" } else { "legacy" },
        interrupt,
        queues.rx.queue_size(),
        queues.tx.queue_size(),
        queues.rx_buffers.len()
    );
    transport.driver_ok();
    transport.notify_queue(RX_QUEUE);
    x86_64::instructions::interrupts::without_interrupts(|| *QUEUES.lock() = Some(queues));
    SHARED.call_once(|| Shared { transport, interrupt, mac });
    pci.claim("virtio-net");
    // A frame that came before this was reported to nobody.
    post_deferred(DeferredKind::NetRx);
    Ok(())
}

pub fn is_initialized() -> bool {
    SHARED.get().is_some()
}

/// The interrupt line of the device, if its interrupts come by its pin.
pub fn irq_line() -> Option<u8> {
    match SHARED.get()?.interrupt {
        Interrupt::Line(line) => Some(line),
        Interrupt::Message(_) => None,
    }
}

pub fn mac_address() -> Option<[u8; 6]> {
    SHARED.get().map(|shared| shared.mac)
}

/// Queue one Ethernet frame for transmission.
pub fn transmit(data: &[u8]) -> Result<(), &'static str> {
    if data.len() > FRAME_MAX {
        return Err("Packet too large");
    }
    with_queues(|shared, net| {
        net.reclaim_tx();
        let buffer = net.tx_free.pop().ok_or("TX ring full")?;
        let target = &net.tx_buffers[buffer as usize];
        // SAFETY: the buffer is a page the device is not using: it is on the
        // free list until it is posted below.
        unsafe {
            core::ptr::write_bytes(target.virt(), 0, net.header);
            core::ptr::copy_nonoverlapping(data.as_ptr(), target.virt().add(net.header), data.len());
        }
        let Some(desc) = net.tx.post_buffer(target.bus(), (net.header + data.len()) as u32, false) else {
            net.tx_free.push(buffer);
            return Err("TX ring full");
        };
        net.tx_by_desc[desc as usize] = buffer;
        if net.tx.wants_notification() {
            shared.transport.notify_queue(TX_QUEUE);
        }
        Ok(())
    })
    .unwrap_or(Err("VirtIO net not initialized"))
}

/// Copy the next received frame into `out` and give its buffer back to the
/// device. Returns the frame length, or `None` when no frame is waiting.
pub fn receive(out: &mut [u8]) -> Option<usize> {
    with_queues(|shared, net| {
        let (desc, written) = net.rx.take_completed()?;
        net.rx.release_chain(desc);
        let buffer = core::mem::replace(&mut net.rx_by_desc[desc as usize], NO_BUFFER);
        if buffer == NO_BUFFER {
            return None;
        }
        let len = (written.min(BUFFER_LEN) as usize).saturating_sub(net.header).min(out.len());
        // SAFETY: the device has returned the buffer; it is not reposted until
        // the copy is done.
        unsafe {
            core::ptr::copy_nonoverlapping(
                net.rx_buffers[buffer as usize].virt().add(net.header),
                out.as_mut_ptr(),
                len,
            );
        }
        if net.post_rx(buffer).is_ok() && net.rx.wants_notification() {
            shared.transport.notify_queue(RX_QUEUE);
        }
        Some(len)
    })
    .flatten()
}

/// Interrupt on line `irq`: acknowledge the device and raise NetRx if it has
/// returned buffers.
///
/// CRITICAL: hard-IRQ context. One register read, no lock, no logging.
pub fn handle_interrupt(irq: u8) {
    if let Some(shared) = SHARED.get() {
        if shared.interrupt == Interrupt::Line(irq) && shared.transport.read_isr() & 1 != 0 {
            post_deferred(DeferredKind::NetRx);
        }
    }
}

/// The device's message: the receive queue has frames.
fn message_interrupt() {
    post_deferred(DeferredKind::NetRx);
}
