//! VirtIO sound device (Virtio 1.2, section 5.14) on the MMIO transport:
//! playback on stream 0, 16-bit stereo at `sound::mixer::RATE`.
//!
//! One thread, `crate::sound`'s player, owns the device, so no request waits
//! for another. What the device keeps comes back only from the device: a buffer
//! when its stream is released, and a control request without an answer when the
//! device is reset, before which there is no other one.

use super::barrier;
use super::mmio::{device_id, VirtioMmioDevice, VIRTIO_MMIO_BASE, VIRTIO_MMIO_COUNT, VIRTIO_MMIO_SIZE};
use crate::arch_impl::aarch64::gic;
use crate::arch_impl::traits::InterruptController;
use crate::memory::dma::{bus_of, queue_page_number};
use crate::sound::mixer::{Frame, PERIOD};
use crate::sync::SpinLock;
use crate::window::events::now_ns;
use core::cell::UnsafeCell;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

const VIRTIO_IRQ_BASE: u32 = 48;
/// How long the device may take to answer a control request. Starting a stream
/// can wake the host's sound hardware.
const CONTROL_TIMEOUT_NS: u64 = 2_000_000_000;

const CONTROL: u32 = 0;
const TRANSMIT: u32 = 2;
const QUEUE_SIZE: usize = 16;
/// The periods in the device's hands: 11 ms of sound.
pub const BUFFERS: usize = 2;
/// A buffer is three descriptors: the stream, the samples, and the status.
const CHAIN: usize = 3;
const PERIOD_BYTES: u32 = core::mem::size_of::<[Frame; PERIOD]>() as u32;

// Control requests, their answer, and the parameters (5.14.6).
const SET_PARAMS: u32 = 0x0101;
const PREPARE: u32 = 0x0102;
const RELEASE: u32 = 0x0103;
const START: u32 = 0x0104;
const STOP: u32 = 0x0105;
const OK: u32 = 0x8000;
const CHANNELS: u8 = 2;
const FORMAT_S16: u8 = 5;
const RATE_48000: u8 = 7;

const NEXT: u16 = 1;
const WRITE: u16 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct Descriptor {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
struct Available {
    flags: u16,
    idx: u16,
    ring: [u16; QUEUE_SIZE],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UsedElement {
    id: u32,
    len: u32,
}

#[repr(C, align(4096))]
struct Used {
    flags: u16,
    idx: u16,
    ring: [UsedElement; QUEUE_SIZE],
}

/// A split virtqueue as the legacy interface lays it out (2.7.2).
#[repr(C, align(4096))]
struct Queue {
    desc: [Descriptor; QUEUE_SIZE],
    avail: Available,
    used: Used,
}

/// All that the device reads and writes.
#[repr(C)]
struct Shared {
    control: Queue,
    transmit: Queue,
    request: [u32; 6],
    response: u32,
    stream: u32,
    status: [[u32; 2]; BUFFERS],
    periods: [[Frame; PERIOD]; BUFFERS],
}

struct Memory(UnsafeCell<Shared>);
// SAFETY: only the one `Device` and the device itself touch it.
unsafe impl Sync for Memory {}

const EMPTY: Queue = Queue {
    desc: [Descriptor { addr: 0, len: 0, flags: 0, next: 0 }; QUEUE_SIZE],
    avail: Available { flags: 0, idx: 0, ring: [0; QUEUE_SIZE] },
    used: Used { flags: 0, idx: 0, ring: [UsedElement { id: 0, len: 0 }; QUEUE_SIZE] },
};

static MEMORY: Memory = Memory(UnsafeCell::new(Shared {
    control: EMPTY,
    transmit: EMPTY,
    request: [0; 6],
    response: 0,
    stream: 0,
    status: [[0; 2]; BUFFERS],
    periods: [[[0; 2]; PERIOD]; BUFFERS],
}));

/// The attached device until the player takes it, and what its interrupt needs.
static DEVICE: SpinLock<Option<Device>> = SpinLock::new(None);
static IRQ: AtomicU32 = AtomicU32::new(0);
static REGISTERS: AtomicU64 = AtomicU64::new(0);

pub struct Device {
    mmio: VirtioMmioDevice,
    /// The used entries read so far on each queue.
    answered: u16,
    returned: u16,
    /// Bit n: the device holds buffer n.
    held: u8,
    /// The device has a control request that it did not answer.
    asked: bool,
}

/// Find the device and set it up. It plays nothing until `crate::sound` asks.
pub fn init() -> Result<(), &'static str> {
    for slot in 0..VIRTIO_MMIO_COUNT {
        let base = VIRTIO_MMIO_BASE + slot as u64 * VIRTIO_MMIO_SIZE;
        let Some(mmio) = VirtioMmioDevice::probe(base).filter(|device| device.device_id() == device_id::SOUND) else {
            continue;
        };
        REGISTERS.store(mmio.base(), Ordering::Relaxed);
        let mut device = Device { mmio, answered: 0, returned: 0, held: 0, asked: false };
        device.reset()?;
        *DEVICE.lock() = Some(device);
        let irq = VIRTIO_IRQ_BASE + slot as u32;
        IRQ.store(irq, Ordering::Release);
        gic::Gicv2::enable_irq(irq as u8);
        return Ok(());
    }
    Err("no sound device")
}

/// The device, for its one owner.
pub fn take() -> Option<Device> {
    DEVICE.lock().take()
}

/// The device's interrupt, if there is a device.
pub fn irq() -> Option<u32> {
    Some(IRQ.load(Ordering::Acquire)).filter(|&irq| irq != 0)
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
    crate::sound::device_event();
}

/// Hand the device the chain that begins at descriptor `head`.
fn offer(queue: *mut Queue, head: usize) {
    // SAFETY: the driver's side of a queue in `MEMORY`, which the caller owns.
    unsafe {
        let idx = (*queue).avail.idx;
        write_volatile(&raw mut (*queue).avail.ring[usize::from(idx) % QUEUE_SIZE], head as u16);
        barrier::write();
        write_volatile(&raw mut (*queue).avail.idx, idx.wrapping_add(1));
    }
    barrier::full();
}

/// The head of the next chain the device is done with, after `seen` of them.
fn take_used(queue: *const Queue, seen: &mut u16) -> Option<usize> {
    // SAFETY: the device's side of a queue in `MEMORY`, read only.
    unsafe {
        if read_volatile(&raw const (*queue).used.idx) == *seen {
            return None;
        }
        // The entry below the index is read after it (2.7.14).
        barrier::read();
        let id = read_volatile(&raw const (*queue).used.ring[usize::from(*seen) % QUEUE_SIZE].id);
        *seen = seen.wrapping_add(1);
        Some(id as usize)
    }
}

impl Device {
    /// Bring the device to its first state, with nothing in its hands.
    pub fn reset(&mut self) -> Result<(), &'static str> {
        let version = self.mmio.version();
        self.mmio.init(0)?;
        (self.answered, self.returned, self.held, self.asked) = (0, 0, 0, false);
        if version == 1 {
            self.mmio.set_guest_page_size(4096);
        }
        let memory = MEMORY.0.get();
        // SAFETY: the reset device has no queue, and `self` is the one owner.
        let queues = unsafe {
            (*memory).control = EMPTY;
            (*memory).transmit = EMPTY;
            [(CONTROL, &raw const (*memory).control), (TRANSMIT, &raw const (*memory).transmit)]
        };
        for (index, queue) in queues {
            self.mmio.select_queue(index);
            if (self.mmio.get_queue_num_max() as usize) < QUEUE_SIZE {
                return Err("its queues are too short");
            }
            self.mmio.set_queue_num(QUEUE_SIZE as u32);
            // SAFETY: only the addresses of the parts are taken.
            let [desc, avail, used] = unsafe {
                [&raw const (*queue).desc as u64, &raw const (*queue).avail as u64, &raw const (*queue).used as u64]
            }
            .map(bus_of);
            if version == 1 {
                self.mmio.set_queue_align(4096);
                self.mmio.set_queue_pfn(queue_page_number(desc)?);
            } else {
                self.mmio.set_queue_desc(desc);
                self.mmio.set_queue_avail(avail);
                self.mmio.set_queue_used(used);
                self.mmio.set_queue_ready(true);
            }
        }
        self.mmio.driver_ok();
        Ok(())
    }

    /// Send one control request and wait for its answer. After one that got none
    /// the device can still use the request's memory, so there is no other until
    /// `reset`.
    fn control(&mut self, request: &[u32]) -> Result<(), &'static str> {
        if self.asked {
            return Err("it has yet to answer a control request");
        }
        let memory = MEMORY.0.get();
        // SAFETY: the device has no control request, so this memory is ours.
        unsafe {
            for (word, &value) in (*memory).request.iter_mut().zip(request) {
                write_volatile(word, value);
            }
            write_volatile(&raw mut (*memory).response, 0);
            (*memory).control.desc[0] = Descriptor {
                addr: bus_of(&raw const (*memory).request as u64),
                len: core::mem::size_of_val(request) as u32,
                flags: NEXT,
                next: 1,
            };
            (*memory).control.desc[1] =
                Descriptor { addr: bus_of(&raw const (*memory).response as u64), len: 4, flags: WRITE, next: 0 };
            offer(&raw mut (*memory).control, 0);
        }
        self.asked = true;
        self.mmio.notify_queue(CONTROL);
        let until = now_ns() + CONTROL_TIMEOUT_NS;
        // SAFETY: as in `take_used`.
        while take_used(unsafe { &raw const (*memory).control }, &mut self.answered).is_none() {
            if now_ns() >= until {
                return Err("no answer to a control request");
            }
            crate::sound::wait(Some(until));
        }
        self.asked = false;
        // SAFETY: the device is done with the response.
        match unsafe { read_volatile(&raw const (*memory).response) } {
            OK => Ok(()),
            _ => Err("a control request was refused"),
        }
    }

    /// Set the stream up, after which it takes buffers.
    pub fn prepare(&mut self) -> Result<(), &'static str> {
        self.control(&[
            SET_PARAMS,
            0,
            PERIOD_BYTES * BUFFERS as u32,
            PERIOD_BYTES,
            0,
            u32::from_le_bytes([CHANNELS, FORMAT_S16, RATE_48000, 0]),
        ])?;
        self.control(&[PREPARE, 0])
    }

    pub fn start(&mut self) -> Result<(), &'static str> {
        self.control(&[START, 0])
    }

    /// Stop the stream and take back what it holds.
    pub fn stop(&mut self) -> Result<(), &'static str> {
        self.control(&[STOP, 0])?;
        self.control(&[RELEASE, 0])?;
        self.reclaim();
        if self.held == 0 { Ok(()) } else { Err("it kept samples of a released stream") }
    }

    /// How many buffers the device holds.
    pub fn holds(&self) -> u32 {
        self.held.count_ones()
    }

    /// A buffer that the device does not hold.
    pub fn free(&self) -> Option<usize> {
        (0..BUFFERS).find(|buffer| self.held & 1 << buffer == 0)
    }

    /// The samples of a free buffer.
    pub fn period(&mut self, buffer: usize) -> &mut [Frame; PERIOD] {
        assert!(self.held & 1 << buffer == 0, "the device holds this buffer");
        // SAFETY: the device does not hold it, and `self` is the one owner.
        unsafe { &mut (*MEMORY.0.get()).periods[buffer] }
    }

    /// Give the device a buffer to play after those it holds.
    pub fn queue(&mut self, buffer: usize) {
        let memory = MEMORY.0.get();
        let head = buffer * CHAIN;
        // SAFETY: the device does not hold the buffer's descriptors.
        unsafe {
            let part = |addr: u64, len: u32, flags: u16, next: usize| Descriptor {
                addr: bus_of(addr),
                len,
                flags,
                next: next as u16,
            };
            let desc = &raw mut (*memory).transmit.desc;
            (*desc)[head] = part(&raw const (*memory).stream as u64, 4, NEXT, head + 1);
            (*desc)[head + 1] = part(&raw const (*memory).periods[buffer] as u64, PERIOD_BYTES, NEXT, head + 2);
            (*desc)[head + 2] = part(&raw const (*memory).status[buffer] as u64, 8, WRITE, 0);
            offer(&raw mut (*memory).transmit, head);
        }
        self.held |= 1 << buffer;
        self.mmio.notify_queue(TRANSMIT);
    }

    /// Take back the buffers the device has played. Whether there were any. A
    /// buffer that it does not hold, as one from before a reset, is no news.
    pub fn reclaim(&mut self) -> bool {
        let before = self.held;
        // SAFETY: as in `take_used`.
        while let Some(head) = take_used(unsafe { &raw const (*MEMORY.0.get()).transmit }, &mut self.returned) {
            self.held &= !(1u8.checked_shl((head / CHAIN) as u32).unwrap_or(0));
        }
        self.held != before
    }
}
