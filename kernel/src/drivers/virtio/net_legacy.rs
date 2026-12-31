//! VirtIO network devices on the PCI bus of an x86-64 machine, through the
//! legacy interface or the modern one (`pci_x86`). Each is a unit, in the order
//! of the bus, and an interface of its own (`net::ports`).
//!
//! One receive queue (0) and one transmit queue (1), without mergeable receive
//! buffers, so each received frame is in one buffer behind a `virtio_net_hdr`
//! (VirtIO 1.0 section 5.1.6). Each buffer is one 4 KiB page.
//!
//! A frame is sent from a buffer with its headers and the page fragments of its
//! payload, which stay referenced until the device is done with them. A device
//! that offers it completes the TCP checksum and cuts a TCPv4 batch of up to
//! 64 KiB into segments, for one notice.
//!
//! The interrupt handler only raises NetRx, after it acknowledged the device
//! where the interrupt came by its pin. The first frame of a run turns receive
//! interrupts off, and the empty queue turns them on again. The transmit queue
//! raises none: its buffers are taken back when the next frame is sent and when
//! the receive queue is empty. Receive, refill, and transmit reclaim run in
//! thread or softirq context under the device lock with interrupts masked.

use super::net_offload::{offload_header, OffloadError, TxOffload, CSUM, HOST_TSO4, MAX_TSO_FRAME};
use super::pci_x86::{Interrupt, Transport, VERSION_1};
use super::queue::{Virtqueue, MAX_DESCRIPTORS};
use crate::memory::dma::DmaBuffer;
use crate::net::packet::{Fragments, Frame, MAX_FRAGMENTS};
use crate::task::deferred_work::{post_deferred, DeferredKind};
use alloc::vec::Vec;
use spin::{Mutex, Once};

/// The device has a MAC address in its configuration space.
const VIRTIO_NET_F_MAC: u64 = 1 << 5;
/// The device tells in its configuration space whether it has a link (5.1.4).
const VIRTIO_NET_F_STATUS: u64 = 1 << 16;
const CONFIG_STATUS: u16 = 6;
const S_LINK_UP: u16 = 1;
/// The device takes `virtio_net_hdr` and the frame in any split of descriptors.
/// Without it a legacy device wants the header in one of its own (5.1.6.6).
const VIRTIO_F_ANY_LAYOUT: u64 = 1 << 27;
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
/// Receive buffers posted before the device is told, while more frames wait.
const RX_NOTICE_BATCH: usize = 64;
/// Descriptors of the longest transmit chain: the header, the head, and the
/// fragments.
const TX_CHAIN: usize = 2 + MAX_FRAGMENTS;
/// Largest Ethernet frame sent, without FCS.
const FRAME_MAX: usize = 1514;
/// No buffer is posted on this descriptor.
const NO_BUFFER: u16 = u16::MAX;

/// What is used without the lock: by the interrupt handler, and to notify.
struct Shared {
    transport: Transport,
    interrupt: Interrupt,
    mac: [u8; 6],
    features: u64,
    /// The transmit queue has room for the longest chain.
    gathers: bool,
}

struct Queues {
    header: usize,
    /// The header goes into a descriptor of its own.
    separate_header: bool,
    rx: Virtqueue,
    tx: Virtqueue,
    rx_buffers: Vec<DmaBuffer>,
    /// The receive buffer posted on each descriptor.
    rx_by_desc: [u16; 256],
    /// Receive interrupts are off, until the queue is found empty.
    rx_quiet: bool,
    /// Buffers posted since the device was last told of them.
    rx_unannounced: usize,
    tx_buffers: Vec<DmaBuffer>,
    /// The payload pages in flight behind each transmit buffer, from the front.
    tx_pins: Vec<[Option<Frame>; MAX_FRAGMENTS]>,
    /// The transmit buffer in flight on each descriptor.
    tx_by_desc: [u16; 256],
    tx_free: Vec<u16>,
}

// SAFETY: the buffers are kernel pages reached through the direct map, used
// only under `Unit::queues`' lock.
unsafe impl Send for Queues {}

struct Unit {
    shared: Once<Shared>,
    queues: Mutex<Option<Queues>>,
}

/// The devices this drives, at most.
const MAX_UNITS: usize = crate::net::interface::CARDS;

static UNITS: [Unit; MAX_UNITS] =
    [const { Unit { shared: Once::new(), queues: Mutex::new(None) } }; MAX_UNITS];

fn shared(unit: usize) -> Option<&'static Shared> {
    UNITS.get(unit)?.shared.get()
}

fn with_queues<R>(unit: usize, f: impl FnOnce(&Shared, &mut Queues) -> R) -> Option<R> {
    let shared = shared(unit)?;
    x86_64::instructions::interrupts::without_interrupts(|| {
        UNITS[unit].queues.lock().as_mut().map(|queues| f(shared, queues))
    })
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
            self.tx_pins.push([const { None }; MAX_FRAGMENTS]);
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
                self.tx_pins[buffer as usize].iter_mut().map_while(Option::take).for_each(drop);
                self.tx_free.push(buffer);
            }
        }
    }

    /// Queue a frame, `head` and then `fragments`, behind the virtio header
    /// `header`, and tell the device if it wants that.
    fn send(
        &mut self,
        transport: &Transport,
        header: &[u8; MODERN_HEADER],
        head: &[u8],
        fragments: Option<&Fragments>,
    ) -> Result<(), &'static str> {
        self.reclaim_tx();
        let buffer = self.tx_free.pop().ok_or("TX ring full")?;
        let target = &self.tx_buffers[buffer as usize];
        // SAFETY: the buffer is a page the device is not using: it is on the
        // free list until it is posted below. The callers bound `head`.
        unsafe {
            core::ptr::copy_nonoverlapping(header.as_ptr(), target.virt(), self.header);
            core::ptr::copy_nonoverlapping(head.as_ptr(), target.virt().add(self.header), head.len());
        }
        let mut chain = [(0, 0, false); TX_CHAIN];
        let mut count = 1;
        if self.separate_header {
            chain[0] = (target.bus(), self.header as u32, false);
            chain[1] = (target.bus() + self.header as u64, head.len() as u32, false);
            count = 2;
        } else {
            chain[0] = (target.bus(), (self.header + head.len()) as u32, false);
        }
        for fragment in fragments.into_iter().flat_map(Fragments::iter) {
            chain[count] = (fragment.bus(), fragment.len() as u32, false);
            count += 1;
        }
        let Some(desc) = self.tx.post_chain(&chain[..count]) else {
            self.tx_free.push(buffer);
            return Err("TX ring full");
        };
        self.tx_by_desc[desc as usize] = buffer;
        // The buffer comes back only through `reclaim_tx`, which needs the lock
        // that this caller holds.
        let pins = &mut self.tx_pins[buffer as usize];
        for (pin, fragment) in pins.iter_mut().zip(fragments.into_iter().flat_map(Fragments::iter)) {
            *pin = Some(fragment.frame.clone());
        }
        if self.tx.wants_notification() {
            transport.notify_queue(TX_QUEUE);
        }
        Ok(())
    }

    /// The next receive buffer that the device filled, and the bytes in it. With
    /// none left, receive interrupts are on.
    fn take_rx(&mut self) -> Option<(u16, u32)> {
        loop {
            if let Some((desc, written)) = self.rx.take_completed() {
                if !self.rx_quiet {
                    self.rx.suppress_interrupts();
                    self.rx_quiet = true;
                }
                self.rx.release_chain(desc);
                let buffer = core::mem::replace(&mut self.rx_by_desc[desc as usize], NO_BUFFER);
                if buffer != NO_BUFFER {
                    return Some((buffer, written));
                }
            } else if self.rx_quiet {
                // Then look once more: what came before this raises nothing.
                self.rx.allow_interrupts();
                self.rx_quiet = false;
            } else {
                return None;
            }
        }
    }

    /// Tell the device of the receive buffers posted since the last time.
    fn announce_rx(&mut self, transport: &Transport) {
        if core::mem::take(&mut self.rx_unannounced) != 0 && self.rx.wants_notification() {
            transport.notify_queue(RX_QUEUE);
        }
    }
}

/// Find the VirtIO network devices and bring them up. An error is why the first
/// that failed did, when none is up.
pub fn init() -> Result<(), &'static str> {
    let mut failed = None;
    for pci in crate::drivers::pci::find_virtio_net_devices()? {
        let Some(unit) = UNITS.get(count()) else { break };
        if let Err(error) = attach(unit, pci) {
            failed = failed.or(Some(error));
        }
    }
    if count() != 0 { Ok(()) } else { Err(failed.unwrap_or("VirtIO net: no device on the PCI bus")) }
}

fn attach(unit: &'static Unit, pci: crate::drivers::pci::Device) -> Result<(), &'static str> {
    let mut rx_buffers = Vec::new();
    rx_buffers.try_reserve_exact(RX_BUFFERS).map_err(|_| "VirtIO net RX buffer tracking")?;
    let mut tx_buffers = Vec::new();
    tx_buffers.try_reserve_exact(TX_BUFFERS).map_err(|_| "VirtIO net TX buffer tracking")?;
    let mut tx_pins = Vec::new();
    tx_pins.try_reserve_exact(TX_BUFFERS).map_err(|_| "VirtIO net TX page tracking")?;
    let mut tx_free = Vec::new();
    tx_free.try_reserve_exact(TX_BUFFERS).map_err(|_| "VirtIO net TX free list")?;

    let wanted = VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS | VIRTIO_F_ANY_LAYOUT | CSUM | HOST_TSO4;
    let (mut transport, features, interrupt) = Transport::open(&pci, wanted, message_interrupt, "virtio-net")?;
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
        separate_header: features & (VERSION_1 | VIRTIO_F_ANY_LAYOUT) == 0,
        rx,
        tx,
        rx_buffers,
        rx_by_desc: [NO_BUFFER; 256],
        rx_quiet: false,
        rx_unannounced: 0,
        tx_buffers,
        tx_pins,
        tx_by_desc: [NO_BUFFER; 256],
        tx_free,
    };
    if let Err(error) = queues.fill_buffers() {
        transport.reset();
        queues.release();
        return Err(error);
    }
    log::info!(
        "VirtIO net: MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, {} interface, features {:#x}, {:?}, queues of {} and {}, {} receive buffers",
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5],
        if transport.is_modern() { "modern" } else { "legacy" },
        features,
        interrupt,
        queues.rx.queue_size(),
        queues.tx.queue_size(),
        queues.rx_buffers.len()
    );
    transport.driver_ok();
    transport.notify_queue(RX_QUEUE);
    let gathers = queues.tx.queue_size().min(MAX_DESCRIPTORS) as usize >= TX_CHAIN;
    x86_64::instructions::interrupts::without_interrupts(|| *unit.queues.lock() = Some(queues));
    unit.shared.call_once(|| Shared { transport, interrupt, mac, features, gathers });
    pci.claim("virtio-net");
    // A frame that came before this was reported to nobody.
    post_deferred(DeferredKind::NetRx);
    Ok(())
}

/// How many devices are up.
pub fn count() -> usize {
    UNITS.iter().take_while(|unit| unit.shared.get().is_some()).count()
}

/// The interrupt line of the device, if its interrupts come by its pin.
pub fn irq_line(unit: usize) -> Option<u8> {
    match shared(unit)?.interrupt {
        Interrupt::Line(line) => Some(line),
        Interrupt::Message(_) => None,
    }
}

pub fn mac_address(unit: usize) -> Option<[u8; 6]> {
    shared(unit).map(|shared| shared.mac)
}

/// Whether the device has a link. One without the STATUS feature always has
/// (5.1.4.2).
pub fn link_up(unit: usize) -> bool {
    shared(unit).is_some_and(|shared| {
        shared.features & VIRTIO_NET_F_STATUS == 0
            || shared.transport.read_config_u16(CONFIG_STATUS) & S_LINK_UP != 0
    })
}

/// Whether nothing tells of a change of the link: with messages the device has one
/// for its queues alone.
pub fn link_is_silent(unit: usize) -> bool {
    shared(unit).is_some_and(|shared| {
        shared.features & VIRTIO_NET_F_STATUS != 0 && matches!(shared.interrupt, Interrupt::Message(_))
    })
}

/// How many frames the receive queue and the transmit queue hold.
pub fn rings(unit: usize) -> Option<(u32, u32)> {
    with_queues(unit, |_, queues| (queues.rx_buffers.len() as u32, queues.tx_buffers.len() as u32))
}

/// Whether `transmit_fragments` takes frames.
pub fn gathers(unit: usize) -> bool {
    shared(unit).is_some_and(|shared| shared.gathers)
}

/// The largest frame `transmit_fragments` segments in one request, when the
/// device offers TCPv4 segmentation, which goes with its checksums (5.1.3.1).
pub fn tso_max_frame(unit: usize) -> Option<usize> {
    let shared = shared(unit)?;
    let segments = shared.features & (CSUM | HOST_TSO4) == CSUM | HOST_TSO4;
    (shared.gathers && segments).then_some(MAX_TSO_FRAME)
}

/// Queue one Ethernet frame for transmission.
pub fn transmit(unit: usize, data: &[u8]) -> Result<(), &'static str> {
    if data.len() > FRAME_MAX {
        return Err("Packet too large");
    }
    with_queues(unit, |shared, net| net.send(&shared.transport, &[0; MODERN_HEADER], data, None))
        .unwrap_or(Err("VirtIO net not initialized"))
}

/// Queue a frame of `head` and the page fragments of its payload, which are not
/// copied. With `offload` it is a TCPv4 frame, or a batch of segments, whose
/// checksum the device completes.
pub fn transmit_fragments(
    unit: usize,
    head: &[u8],
    fragments: &Fragments,
    offload: Option<TxOffload>,
) -> Result<(), OffloadError> {
    let shared = shared(unit).ok_or(OffloadError::Device("VirtIO net not initialized"))?;
    let len = head.len() + fragments.len();
    if !shared.gathers || head.len() > FRAME_MAX {
        return Err(OffloadError::Unsupported("Packet too large"));
    }
    let header = match offload {
        Some(offload) => offload_header(shared.features, head, len, offload).map_err(OffloadError::Unsupported)?,
        None if len <= FRAME_MAX => [0; MODERN_HEADER],
        None => return Err(OffloadError::Unsupported("Packet too large")),
    };
    with_queues(unit, |shared, net| net.send(&shared.transport, &header, head, Some(fragments)))
        .unwrap_or(Err("VirtIO net not initialized"))
        .map_err(OffloadError::Device)
}

/// Copy the next received frame into `out` and give its buffer back to the
/// device. Returns the frame length, or `None` when no frame is waiting: the
/// next one then interrupts.
pub fn receive(unit: usize, out: &mut [u8]) -> Option<usize> {
    with_queues(unit, |shared, net| {
        let Some((buffer, written)) = net.take_rx() else {
            net.announce_rx(&shared.transport);
            net.reclaim_tx();
            return None;
        };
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
        if net.post_rx(buffer).is_ok() {
            net.rx_unannounced += 1;
        }
        if net.rx_unannounced >= RX_NOTICE_BATCH {
            net.announce_rx(&shared.transport);
        }
        Some(len)
    })
    .flatten()
}

/// Interrupt on line `irq`: acknowledge the devices, raise NetRx if one has
/// returned buffers, and wake the thread of one whose link may have changed.
///
/// CRITICAL: hard-IRQ context. One register read a device, no lock, no logging.
pub fn handle_interrupt(irq: u8) {
    for (unit, shared) in UNITS.iter().map_while(|unit| unit.shared.get()).enumerate() {
        if shared.interrupt != Interrupt::Line(irq) {
            continue;
        }
        // 4.1.4.5: a queue's, and a change of the configuration.
        let status = shared.transport.read_isr();
        if status & 1 != 0 {
            post_deferred(DeferredKind::NetRx);
        }
        if status & 2 != 0 {
            crate::net::ports::link_changed(crate::net::ports::Card::VirtioPci(unit as u8));
        }
    }
}

/// A device's message: its receive queue has frames.
fn message_interrupt() {
    post_deferred(DeferredKind::NetRx);
}
