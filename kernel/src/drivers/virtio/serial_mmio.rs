//! VirtIO serial port (Virtio 1.2, section 5.3) on the MMIO transport: the port
//! that the host has named `PORT_NAME`, behind `/dev/host-clipboard`
//! (`crate::fs::devfs::host_clipboard`).
//!
//! The interrupt only wakes whoever sleeps. Everything else is done by the
//! program that has the port open, inside its own calls. So a port that nobody
//! uses costs nothing, and what arrives waits in the device's 16 pages, after
//! which the host waits too.

use super::barrier;
use super::mmio::{device_id, VirtioMmioDevice, VIRTIO_MMIO_BASE, VIRTIO_MMIO_COUNT, VIRTIO_MMIO_SIZE};
use super::small_queue::{attach, has_used, offer, take_used, Descriptor, Queue, QUEUE_SIZE, WRITE};
use crate::arch_impl::aarch64::gic;
use crate::arch_impl::traits::InterruptController;
use crate::memory::dma::{self, bus_of};
use crate::sync::IrqSpinLock;
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// What the published SPICE agent protocol calls the port that it runs on.
const PORT_NAME: &[u8] = b"com.redhat.spice.0";

const VIRTIO_IRQ_BASE: u32 = 48;
const MULTIPORT: u64 = 1 << 1;
/// Port 0 is always a console's, so the named port is the next one.
const PORTS: u32 = 2;
const PAGE: usize = 4096;
/// A control message is 8 bytes, and the longest has a port's name after them.
const NOTICE: usize = 64;

// The queues (5.3.2), as indexes into `Shared::queues` too.
const CONTROL_RECEIVE: usize = 2;
const CONTROL_SEND: usize = 3;
const QUEUES: usize = 2 + 2 * PORTS as usize;

/// The control messages (5.3.6.2).
mod event {
    pub const DEVICE_READY: u16 = 0;
    pub const DEVICE_ADD: u16 = 1;
    pub const DEVICE_REMOVE: u16 = 2;
    pub const PORT_READY: u16 = 3;
    pub const CONSOLE_PORT: u16 = 4;
    pub const PORT_OPEN: u16 = 6;
    pub const PORT_NAME: u16 = 7;
}

/// All that the device reads and writes. A buffer has the number of its descriptor.
#[repr(C)]
struct Shared {
    queues: [Queue; QUEUES],
    receive: [[u8; PAGE]; QUEUE_SIZE],
    send: [[u8; PAGE]; QUEUE_SIZE],
    notices: [[u8; NOTICE]; QUEUE_SIZE],
    messages: [[u8; 8]; QUEUE_SIZE],
}

pub struct Device {
    memory: *mut Shared,
    /// The used entries read so far on each queue.
    seen: [u16; QUEUES],
    /// The control messages sent so far.
    sent: u16,
    /// The named port, once the device has told of it, and whether the host has it open.
    port: Option<u32>,
    host_open: bool,
    /// Whether the host counts the port as open on this side.
    opened: bool,
    /// The buffer being read, and what of it is still to read.
    reading: Option<(usize, usize, usize)>,
    /// Bit n: the device does not hold send buffer n.
    free: u16,
    /// Bit n: queue n has buffers that the device has not been told of.
    unannounced: u32,
}

// SAFETY: `memory` is the device's for good, and only the one `Device` uses it.
unsafe impl Send for Device {}

pub static DEVICE: IrqSpinLock<Option<Device>> = IrqSpinLock::new(None);
static IRQ: AtomicU32 = AtomicU32::new(0);
static REGISTERS: AtomicU64 = AtomicU64::new(0);
static WAKE: spin::Once<Arc<WaitQueue>> = spin::Once::new();

/// The device's interrupt, if there is a device.
pub fn irq() -> Option<u32> {
    Some(IRQ.load(Ordering::Acquire)).filter(|&irq| irq != 0)
}

/// What the interrupt wakes. There is one whenever there is a device.
pub fn wake() -> Option<&'static Arc<WaitQueue>> {
    WAKE.get()
}

/// Find the device and set it up. Its port is looked for when it is first opened.
pub fn init() -> Result<(), &'static str> {
    for slot in 0..VIRTIO_MMIO_COUNT {
        let base = VIRTIO_MMIO_BASE + slot as u64 * VIRTIO_MMIO_SIZE;
        let Some(mut mmio) = VirtioMmioDevice::probe(base).filter(|device| device.device_id() == device_id::CONSOLE)
        else {
            continue;
        };
        mmio.init(MULTIPORT)?;
        if mmio.device_features() & MULTIPORT == 0 || mmio.read_config_u32(4) < PORTS {
            return Err("it has no named ports");
        }
        let (memory, _) = dma::alloc(core::mem::size_of::<Shared>(), dma::Limit::Any).ok_or("no memory for it")?.leak();
        let mut device = Device {
            memory: memory.cast(),
            seen: [0; QUEUES],
            sent: 0,
            port: None,
            host_open: false,
            opened: false,
            reading: None,
            free: u16::MAX,
            unannounced: 0,
        };
        for queue in 0..QUEUES {
            attach(&mmio, queue as u32, device.queue(queue))?;
        }
        let wake = Arc::try_new(WaitQueue::new()).map_err(|_| "no memory for its wait queue")?;
        WAKE.call_once(|| wake);
        REGISTERS.store(mmio.base(), Ordering::Relaxed);
        mmio.driver_ok();
        for buffer in 0..QUEUE_SIZE {
            device.offer_notice(buffer);
        }
        device.tell(0, event::DEVICE_READY, 1);
        *DEVICE.lock() = Some(device);
        let irq = VIRTIO_IRQ_BASE + slot as u32;
        IRQ.store(irq, Ordering::Release);
        gic::Gicv2::enable_irq(irq as u8);
        announce();
        return Ok(());
    }
    Err("no serial device")
}

/// Hard IRQ path: no logging, allocation, locks, or unbounded work.
pub fn handle_interrupt() {
    let registers = REGISTERS.load(Ordering::Relaxed);
    // SAFETY: the device's own InterruptStatus and InterruptACK registers.
    unsafe {
        let status = crate::arch_impl::aarch64::mmio::read32((registers + 0x60) as *const u32);
        if status == 0 {
            return;
        }
        crate::arch_impl::aarch64::mmio::write32((registers + 0x64) as *mut u32, status);
    }
    barrier::full();
    if let Some(wake) = WAKE.get() {
        wake.try_notify_from_irq(u32::MAX);
    }
}

/// Tell the device of the buffers it was given. The host can do all of its work
/// for them inside this store, so no lock is held.
pub fn announce() {
    let mut queues = DEVICE.lock().as_mut().map_or(0, |device| core::mem::take(&mut device.unannounced));
    while queues != 0 {
        let registers = REGISTERS.load(Ordering::Relaxed);
        // SAFETY: the device's own QueueNotify register.
        unsafe {
            crate::arch_impl::aarch64::mmio::write32((registers + 0x50) as *mut u32, queues.trailing_zeros());
        }
        queues &= queues - 1;
    }
}

/// The receive queue of a port. Its send queue is the next one.
fn receive_queue(port: u32) -> usize {
    if port == 0 { 0 } else { 2 + 2 * port as usize }
}

impl Device {
    fn queue(&self, index: usize) -> *mut Queue {
        assert!(index < QUEUES);
        // SAFETY: only an address inside the device's memory is taken.
        unsafe { &raw mut (*self.memory).queues[index] }
    }

    /// Give the device `len` bytes at `memory` as buffer `buffer` of a queue.
    fn give(&mut self, queue: usize, buffer: usize, memory: *const u8, len: usize, flags: u16) {
        let index = queue;
        let queue = self.queue(index);
        // SAFETY: the device does not hold this buffer, so its descriptor is the driver's.
        unsafe {
            let descriptor = Descriptor { addr: bus_of(memory as u64), len: len as u32, flags, next: 0 };
            write_volatile(&raw mut (*queue).desc[buffer], descriptor);
        }
        offer(queue, buffer);
        self.unannounced |= 1 << index;
    }

    fn take(&mut self, queue: usize) -> Option<(usize, usize)> {
        let (buffer, len) = take_used(self.queue(queue), &mut self.seen[queue])?;
        (buffer < QUEUE_SIZE).then_some((buffer, len as usize))
    }

    fn offer_notice(&mut self, buffer: usize) {
        // SAFETY: only an address inside the device's memory is taken.
        let memory = unsafe { (&raw const (*self.memory).notices[buffer]).cast() };
        self.give(CONTROL_RECEIVE, buffer, memory, NOTICE, WRITE);
    }

    fn offer_page(&mut self, port: u32, buffer: usize) {
        // SAFETY: as in `offer_notice`.
        let memory = unsafe { (&raw const (*self.memory).receive[buffer]).cast() };
        self.give(receive_queue(port), buffer, memory, PAGE, WRITE);
    }

    /// Whether the device is done with all the control messages it was sent.
    fn told(&mut self) -> bool {
        while self.take(CONTROL_SEND).is_some() {}
        self.seen[CONTROL_SEND] == self.sent
    }

    /// Send a control message. A device that is behind by a whole queue of them
    /// takes nothing any more, and gets no more.
    fn tell(&mut self, port: u32, event: u16, value: u16) {
        self.told();
        if self.sent.wrapping_sub(self.seen[CONTROL_SEND]) as usize >= QUEUE_SIZE {
            return;
        }
        let buffer = usize::from(self.sent) % QUEUE_SIZE;
        let message = u64::from(port) | u64::from(event) << 32 | u64::from(value) << 48;
        // SAFETY: the device is done with this message's buffer.
        let memory = unsafe {
            let memory = &raw mut (*self.memory).messages[buffer];
            write_volatile(memory, message.to_le_bytes());
            memory
        };
        self.sent = self.sent.wrapping_add(1);
        self.give(CONTROL_SEND, buffer, memory.cast(), 8, 0);
    }

    /// Whether `service` has something to do.
    pub fn has_news(&self) -> bool {
        has_used(self.queue(CONTROL_RECEIVE), self.seen[CONTROL_RECEIVE])
            || has_used(self.queue(CONTROL_SEND), self.seen[CONTROL_SEND])
    }

    /// Answer the device's control messages.
    pub fn service(&mut self) {
        while let Some((buffer, len)) = self.take(CONTROL_RECEIVE) {
            // SAFETY: the device is done with this buffer until it is offered again.
            let notice = unsafe { read_volatile(&raw const (*self.memory).notices[buffer]) };
            self.offer_notice(buffer);
            self.hear(&notice[..len.min(NOTICE)]);
        }
    }

    fn hear(&mut self, notice: &[u8]) {
        let Some((head, name)) = notice.split_first_chunk::<8>() else { return };
        let message = u64::from_le_bytes(*head);
        let (port, event, value) = (message as u32, (message >> 32) as u16, (message >> 48) as u16);
        match event {
            event::DEVICE_ADD => self.tell(port, event::PORT_READY, u16::from(port < PORTS)),
            event::DEVICE_REMOVE if self.port == Some(port) => (self.port, self.host_open) = (None, false),
            event::CONSOLE_PORT => self.tell(port, event::PORT_OPEN, 1),
            // Some devices end the name with a NUL.
            event::PORT_NAME if name.strip_suffix(b"\0").unwrap_or(name) == PORT_NAME => {
                if port < PORTS && self.port.is_none() {
                    self.port = Some(port);
                    for buffer in 0..QUEUE_SIZE {
                        self.offer_page(port, buffer);
                    }
                }
            }
            event::PORT_OPEN if self.port == Some(port) => self.host_open = value != 0,
            _ => {}
        }
    }

    /// Close the port, if this side had it open. The device sends nothing more
    /// once `is_closed`.
    pub fn close(&mut self) {
        if let Some(port) = self.port.filter(|_| self.opened) {
            self.opened = false;
            self.tell(port, event::PORT_OPEN, 0);
        }
    }

    pub fn is_closed(&mut self) -> bool {
        self.port.is_some() && !self.opened && self.told()
    }

    /// Open the closed port. What it still held for the last reader is dropped.
    pub fn open(&mut self) {
        let Some(port) = self.port else { return };
        if let Some((buffer, ..)) = self.reading.take() {
            self.offer_page(port, buffer);
        }
        while let Some((buffer, _)) = self.take(receive_queue(port)) {
            self.offer_page(port, buffer);
        }
        self.opened = true;
        self.tell(port, event::PORT_OPEN, 1);
    }

    /// Whether the host has the port open.
    pub fn host_is_there(&self) -> bool {
        self.port.is_some() && self.host_open
    }

    pub fn can_read(&self) -> bool {
        self.reading.is_some()
            || self.port.map(receive_queue).is_some_and(|queue| has_used(self.queue(queue), self.seen[queue]))
    }

    /// Read what there is into `out`, up to a page. The number of bytes.
    pub fn read(&mut self, out: &mut [u8]) -> usize {
        let Some(port) = self.port else { return 0 };
        let next = self.reading.take().or_else(|| {
            let (buffer, len) = self.take(receive_queue(port))?;
            Some((buffer, 0, len.min(PAGE)))
        });
        let Some((buffer, from, to)) = next else { return 0 };
        let count = out.len().min(to - from);
        // SAFETY: the device is done with this buffer until it is offered again.
        unsafe {
            let page = (&raw const (*self.memory).receive[buffer]).cast::<u8>();
            core::ptr::copy_nonoverlapping(page.add(from), out.as_mut_ptr(), count);
        }
        if from + count < to {
            self.reading = Some((buffer, from + count, to));
        } else {
            self.offer_page(port, buffer);
        }
        count
    }

    pub fn can_write(&mut self) -> bool {
        if let Some(port) = self.port {
            while let Some((buffer, _)) = self.take(receive_queue(port) + 1) {
                self.free |= 1 << buffer;
            }
        }
        self.port.is_some() && self.free != 0
    }

    /// Send the start of `bytes`, up to a page. The number of bytes.
    pub fn write(&mut self, bytes: &[u8]) -> usize {
        let Some(port) = self.port.filter(|_| !bytes.is_empty()) else { return 0 };
        if !self.can_write() {
            return 0;
        }
        let buffer = self.free.trailing_zeros() as usize;
        self.free &= !(1 << buffer);
        let count = bytes.len().min(PAGE);
        // SAFETY: the device does not hold this buffer.
        let page = unsafe {
            let page = (&raw mut (*self.memory).send[buffer]).cast::<u8>();
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), page, count);
            page
        };
        self.give(receive_queue(port) + 1, buffer, page, count, 0);
        count
    }
}
