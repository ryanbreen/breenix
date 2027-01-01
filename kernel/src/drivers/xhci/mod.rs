//! xHCI host controller, written from Intel xHCI revision 1.2.
//!
//! Source authority: Intel's published xHCI 1.2 (4.2-4.6, 4.9, 4.17,
//! 4.19, 4.22.1 and chapters 5-7); USB 2.0 chapter 9 for descriptors.
//! The existing ARM USB stack is neither used nor a reference.
//! DMA is coherent on x86; ARM64 maintains caches at the ownership boundaries. One worker owns the rings and device contexts;
//! the MSI handler accesses only published MMIO addresses and atomic work.
//! `keyboard` adds HID boot keyboards, hot-plug and slot reclamation.
//! `fault` is the recovery exercise, built only into fault-test kernels.
//! Serial suite input lives in input::host; procfs retains its counter export.
#[cfg(target_arch = "x86_64")]
pub use crate::input::host as host_keys;
mod hub;
mod keyboard;
mod suite_replay;
mod wait_evidence;
mod recovery;
#[cfg(feature = "xhci_fault_inject")]
mod fault;
#[cfg(target_arch = "aarch64")]
mod firmware;
#[cfg(target_arch = "aarch64")]
pub use firmware::set_rsdp as set_firmware_rsdp;
mod platform;
mod pointer;
mod ports;
mod programs;
mod raw;
#[cfg(target_arch = "aarch64")]
pub use platform::get_irq;
pub use pointer::describe as describe_pointers;
#[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
pub use pointer::replay;
mod spec;

use crate::{
    drivers::pci,
    task::{kthread, scheduler, thread::ThreadState},
};
use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
use super::usb_config::Path;
use super::usb_inventory::{decode, UsbDevice};
use super::usbfs;
use ports::NO_ROOM;
use recovery::Untold;

// USB 2.0 §9.4.6 assigns addresses 1..127. A snapshot survives detach
// only while a reader holds it. No control transfers run under this lock.
static USB: crate::sync::SpinLock<[Option<Arc<UsbDevice>>; 128]> =
    crate::sync::SpinLock::new([const { None }; 128]);

pub(crate) fn usb_device(address: u8) -> Option<Arc<UsbDevice>> {
    USB.lock().get(address as usize)?.clone()
}
use core::{
    ptr::{read_volatile, write_volatile},
    sync::atomic::{fence, AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering},
};
use spec::{Consumer, Contexts, Producer, Trb, Work, EVENT_TRBS, PORT_CHANGES, TRBS};

const SECOND: u64 = 1_000_000_000;
/// How long the worker waits for one request to a device that is in use, and for a device to
/// take its address.
const PATIENCE: u64 = SECOND;
/// After a request that took so long the other devices have their turn.
const SLOW: u64 = SECOND / 20;
/// The configurations that are read of a device.
const CONFIGURATIONS: u8 = 8;
/// How long the devices behind hubs may take at boot before the driver says that it is ready.
const HUBS_READY: u64 = 10 * SECOND;
/// The error for a STALL, with which a device refuses a request.
const REFUSED: &str = "the device refuses the descriptor";
const USBCMD: usize = 0;
const USBSTS: usize = 4;
const CNR: u32 = 1 << 11;
const HALTED: u32 = 1;
const RUN: u32 = 1;
const INTE: u32 = 1 << 2;
const EINT: u32 = 1 << 3;
const IMAN: usize = 0;
const ERDP: usize = 0x18;
const EHB: u64 = 1 << 3; // RW1C, not a bit to preserve (5.5.2.3.3).
static OP: AtomicUsize = AtomicUsize::new(0);
static IR: AtomicUsize = AtomicUsize::new(0);
// Controller-owned event DMA stays pinned, including after a command failure.
static WAIT_EVENT: AtomicUsize = AtomicUsize::new(0);
static WAIT_CYCLE: AtomicU64 = AtomicU64::new(0);
static WAIT_HARDWARE: crate::log_notice::Record = crate::log_notice::Record::new();

fn report_wait_hardware() {
    let op = OP.load(Ordering::Acquire);
    let ir = IR.load(Ordering::Acquire);
    let at = WAIT_EVENT.load(Ordering::Acquire);
    if op == 0 || ir == 0 || at == 0 { return; }
    let cycle = WAIT_CYCLE.load(Ordering::Relaxed);
    WAIT_HARDWARE.post_again(format_args!("XHCI_REPLAY_HARDWARE usbsts={:#x} iman={:#x} erdp={:#x}/{:#x} cycle={cycle} event={:#x}/{:#x}/{:#x}/{:#x}",
        rd(op, USBSTS), rd(ir, IMAN), rd(ir, ERDP), rd(ir, ERDP + 4),
        rd(at, 0), rd(at, 4), rd(at, 8), rd(at, 12)));
}
static INITIALIZED: AtomicBool = AtomicBool::new(false);

/// The controller's own ports.
#[derive(Clone, Copy)]
pub struct RootHub {
    pub ports: u8,
    /// Bits a second of its fastest port
    pub speed: u64,
    /// The controller's PCI bus, device, and function
    pub place: (u8, u8, u8),
}

static ROOT_HUB: crate::sync::SpinLock<Option<RootHub>> = crate::sync::SpinLock::new(None);

/// The ports of the controller that runs, if one does.
pub fn root_hub() -> Option<RootHub> {
    *ROOT_HUB.lock()
}

/// True after the controller has completed commands and device enumeration.
pub fn is_initialized() -> bool {
    INITIALIZED.load(Ordering::Acquire)
}

/// The driver's progress for `/proc/xhci/trace`: no controller, enumerating the
/// root ports and attaching their class drivers, attached, or stopped by a failure.
/// PID 1 starts while the worker enumerates, so a program that needs a USB keyboard
/// (a suite's host keys) waits for `ready` (`breenix_suite::suite::hostkeys`).
static STATE: AtomicU8 = AtomicU8::new(STATE_ABSENT);
const STATE_ABSENT: u8 = 0;
const STATE_ENUMERATING: u8 = 1;
const STATE_READY: u8 = 2;
const STATE_FAILED: u8 = 3;

pub fn state() -> &'static str {
    match STATE.load(Ordering::Acquire) {
        STATE_ENUMERATING => "enumerating",
        STATE_READY => "ready",
        STATE_FAILED => "failed",
        _ => "absent",
    }
}

static INTERRUPTS: AtomicU64 = AtomicU64::new(0);
pub fn interrupt_count() -> u64 {
    INTERRUPTS.load(Ordering::Acquire)
}

static WORK: Work = Work::new();
// Unlike WORK.waiter(), this identity remains published while the worker runs.
static WORKER_TID: AtomicU64 = AtomicU64::new(0);
/// A thread-context console request, serviced after initial keyboard attach.
static CONSOLE_START: AtomicBool = AtomicBool::new(false);
static REPLUG: AtomicBool = AtomicBool::new(false);
static AVAILABLE: AtomicBool = AtomicBool::new(false);
static FAILED: AtomicBool = AtomicBool::new(false);
static CONSOLE_READY: crate::task::completion::Completion = crate::task::completion::Completion::new();

/// A thread-context request: the console's lock state changed without a
/// keyboard report (a switch to a terminal with other locks), so the worker
/// sends attached keyboards their LEDs (`keyboard::sync_leds`).
static LEDS: AtomicBool = AtomicBool::new(false);

/// A thread-context request: a program wrote a report for a device (`raw`).
static REPORTS: AtomicBool = AtomicBool::new(false);

/// `drivers::hidraw` has reports for its devices.
pub fn reports_wait() {
    request(&REPORTS);
}

/// A request: a program wants something of a device, or not any more (`programs`).
static PROGRAMS: AtomicBool = AtomicBool::new(false);

/// `drivers::usbfs` has requests for its devices.
pub fn programs_wait() {
    request(&PROGRAMS);
}

/// The same from where nothing may be woken: a file's last reference can drop in the
/// scheduler.
pub fn programs_closed() {
    PROGRAMS.store(true, Ordering::SeqCst);
    if WORK.signal() != 0 {
        crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::UsbWake);
    }
}

/// A thread-context request: the pointer replay control has a report for the
/// worker (`pointer::replay`, measurement kernels only).
#[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
static REPLAY: AtomicBool = AtomicBool::new(false);

#[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
fn replay_requested() -> bool {
    REPLAY.load(Ordering::SeqCst)
}
#[cfg(not(all(target_arch = "aarch64", feature = "usb_pointer_replay")))]
fn replay_requested() -> bool {
    false
}

/// Prepare input before init starts getty. Only measured boot targets request
/// the destructive replug exercise; ordinary sessions only arm input markers.
pub fn console_session_starting(replug: bool) {
    if !AVAILABLE.load(Ordering::Acquire) {
        CONSOLE_READY.complete(1);
        return;
    }
    REPLUG.store(replug, Ordering::Relaxed);
    request(&CONSOLE_START);
}

/// The foreground terminal changed: its lock state is what keyboards show.
pub fn lock_state_changed() {
    request(&LEDS);
}

fn request(flag: &AtomicBool) {
    // Store, then read the waiter: the worker publishes, then checks the flag.
    flag.store(true, Ordering::SeqCst);
    let tid = WORK.waiter();
    if tid != 0 {
        scheduler::wake_waitqueue_thread(tid);
    }
}

/// Wait from the startup kthread with preemption disabled so Completion uses
/// its sleeping path. Report failure or timeout so the caller can retain
/// serial login when USB input is unavailable.
pub fn wait_console_ready() -> bool {
    // A braked level selects the completion's sleeping wait on the
    // console-start kernel thread (park::Braked); a bare preemption_hold()
    // would make it spin that CPU for up to a minute.
    let braked = crate::task::park::Braked::new();
    let completed = CONSOLE_READY.wait_timeout_uninterruptible(1, 60 * SECOND);
    drop(braked);
    matches!(completed, Ok(true)) && !FAILED.load(Ordering::Acquire)
}

fn rd(base: usize, offset: usize) -> u32 {
    unsafe { read_volatile((base + offset) as *const u32) }
}
fn wr(base: usize, offset: usize, value: u32) {
    unsafe { write_volatile((base + offset) as *mut u32, value) }
}
fn wr64(base: usize, offset: usize, value: u64) {
    // xHCI 5.1: low Dword first, then high Dword, for split 64-bit writes.
    wr(base, offset, value as u32);
    wr(base, offset + 4, (value >> 32) as u32);
}
fn now() -> u64 {
    let (s, ns) = crate::time::get_monotonic_time_ns();
    s * SECOND + ns
}
fn delay(ns: u64) {
    let end = now().saturating_add(ns);
    while now() < end {
        scheduler::yield_current();
    }
}
fn until(base: usize, offset: usize, mask: u32, value: u32, ns: u64) -> Result<(), &'static str> {
    let end = now().saturating_add(ns);
    loop {
        if rd(base, offset) & mask == value {
            return Ok(());
        }
        if now() >= end {
            return Err("register transition timed out");
        }
        scheduler::yield_current();
    }
}

/// Hard IRQ: bounded MMIO acknowledgements and atomic publication only.
/// EHB stays set until the worker has advanced the dequeue pointer.
pub fn handle_interrupt() {
    let op = OP.load(Ordering::Acquire);
    let ir = IR.load(Ordering::Acquire);
    if op == 0 || ir == 0 {
        return;
    }
    wr(op, USBSTS, EINT);
    wr(ir, IMAN, 3); // IP RW1C; retain IE. MSI may already have cleared IP.
    let _ = rd(ir, IMAN); // flush posted acknowledgements before APIC EOI
    INTERRUPTS.fetch_add(1, Ordering::Relaxed);
    crate::tracing::providers::xhci::count_irq_entry();
    let tid = WORK.signal();
    wait_evidence::irq(tid);
    if tid != 0 {
        // A persistent per-CPU bit cannot overflow the shared ISR TID queue.
        crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::UsbWake);
    }
}

/// The IRQ-exit softirq callback runs outside hard IRQ context. Wake through
/// the scheduler's owner-queue path, which retains a busy-owner wake, rather
/// than the bounded ISR TID buffer. No hardware polling occurs here.
fn deferred_wake(_: crate::task::deferred_work::DeferredKind) {
    wait_evidence::wake();
    let tid = WORK.waiter();
    if tid != 0 && WORK.pending() {
        scheduler::wake_waitqueue_thread(tid);
    }
}

/// Permanent controller-owned DMA allocation. Frames are deliberately pinned
/// for this controller's lifetime, including failed commands: an unresponsive
/// DMA engine must retain ownership of its pages. C2 keeps the controller
/// attached. Device hot-unplug/reclamation belongs to the class-driver lane.
struct Dma {
    phys: u64,
    virt: usize,
    bytes: usize,
}
impl Dma {
    fn new(bytes: usize, address64: bool) -> Result<Self, &'static str> {
        let pages = (bytes + 4095) / 4096;
        // xHCI 1.2, 5.3.6: without HCCPARAMS1.AC64 the controller uses only
        // the low 32 bits of each address, so the run comes from DMA32. The
        // frames' physical addresses are what this driver programs and
        // returns, as before; dma::alloc zeroes them.
        let limit = if address64 { crate::memory::dma::Limit::Any } else { crate::memory::dma::Limit::Dma32 };
        let run = crate::memory::dma::alloc(pages * 4096, limit).ok_or(NO_ROOM)?;
        let phys = run.phys();
        if !address64 && phys + (pages * 4096) as u64 > 1u64 << 32 {
            run.free();
            return Err("controller requires DMA memory below 4 GiB");
        }
        let virt = run.leak().0 as usize;
        platform::clean(virt, pages * 4096);
        Ok(Self {
            phys,
            virt,
            bytes: pages * 4096,
        })
    }
    fn put32(&self, offset: usize, value: u32) {
        assert!(offset + 4 <= self.bytes);
        wr(self.virt, offset, value);
        platform::clean(self.virt + offset, 4);
    }
    fn put64(&self, offset: usize, value: u64) {
        assert!(offset + 8 <= self.bytes);
        wr64(self.virt, offset, value);
        platform::clean(self.virt + offset, 8);
    }
    fn get32(&self, offset: usize) -> u32 {
        assert!(offset + 4 <= self.bytes);
        platform::invalidate(self.virt + offset, 4);
        rd(self.virt, offset)
    }
    fn read(&self, offset: usize, out: &mut [u8]) {
        assert!(offset + out.len() <= self.bytes);
        platform::invalidate(self.virt + offset, out.len());
        for (i, byte) in out.iter_mut().enumerate() {
            // SAFETY: the range is inside the DMA buffer.
            *byte = unsafe { read_volatile((self.virt + offset + i) as *const u8) };
        }
    }
    fn put8(&self, offset: usize, value: u8) {
        assert!(offset < self.bytes);
        unsafe { write_volatile((self.virt + offset) as *mut u8, value) }
        platform::clean(self.virt + offset, 1);
    }
    fn write(&self, offset: usize, bytes: &[u8]) {
        assert!(offset + bytes.len() <= self.bytes);
        for (i, byte) in bytes.iter().enumerate() {
            // SAFETY: the range is inside the DMA buffer.
            unsafe { write_volatile((self.virt + offset + i) as *mut u8, *byte) }
        }
        platform::clean(self.virt + offset, bytes.len());
    }
    /// Return the frames. Only for memory the controller no longer owns: a
    /// device's, after its Disable Slot command completed (4.6.4).
    fn release(self) -> usize {
        let pages = self.bytes / 4096;
        for page in 0..pages {
            #[cfg(target_arch = "aarch64")]
            use crate::memory::arch_stub::{PhysAddr, PhysFrame};
            #[cfg(target_arch = "x86_64")]
            use x86_64::{structures::paging::PhysFrame, PhysAddr};
            let address = PhysAddr::new(self.phys + (page * 4096) as u64);
            crate::memory::frame_allocator::deallocate_frame(PhysFrame::containing_address(
                address,
            ));
        }
        pages
    }
}
impl recovery::Pages for Dma {
    fn give_back(self) {
        self.release();
    }
}
struct Ring {
    memory: Dma,
    producer: Producer,
}
impl Ring {
    fn new(address64: bool) -> Result<Self, &'static str> {
        Ok(Self::on(Dma::new(4096, address64)?))
    }
    fn on(memory: Dma) -> Self {
        Self { memory, producer: Producer::new() }
    }
    fn push(&mut self, mut trb: Trb) -> u64 {
        let index = self.producer.index;
        trb.control = (trb.control & !1) | self.producer.cycle as u32;
        let addr = self.memory.phys + (index * 16) as u64;
        self.store(index, trb);
        let old_cycle = self.producer.cycle;
        if self.producer.advance() {
            // TC toggles the controller's consumer cycle on following the link.
            self.store(
                TRBS - 1,
                Trb::new(
                    6,
                    self.memory.phys,
                    0,
                    2 | (trb.control & (1 << 4)) | old_cycle as u32,
                ),
            );
        }
        addr
    }
    /// Where the next TRB goes and its cycle bit, for Set TR Dequeue Pointer.
    fn enqueue(&self) -> (u64, bool) {
        self.producer.next(self.memory.phys)
    }
    fn store(&self, index: usize, trb: Trb) {
        let at = index * 16;
        self.memory.put64(at, trb.parameter);
        self.memory.put32(at + 8, trb.status);
        fence(Ordering::Release);
        self.memory.put32(at + 12, trb.control);
    }
}
#[derive(Clone, Copy, Default)]
struct Protocol {
    major: u8,
    minor: u8,
    slot_type: u8,
    speeds: [u64; 16],
}
struct Device {
    slot: u8,
    port: u8,
    path: Path,
    /// The address of the hub that it is behind, and the hub that speaks for it to a faster
    /// bus (`hub::Place`).
    parent: u8,
    tt: Option<(u8, u8)>,
    output: Dma,
    input: Dma,
    ep0: Ring,
    data: Dma,
    packet: u16,
    speed: u64,
    /// The first configuration's full descriptor, for class drivers.
    config: Vec<u8>,
    address: u8,
    inventory: Option<UsbDevice>,
    keyboard: Option<keyboard::Pipe>,
    pointers: Vec<pointer::Pipe>,
    /// The programs' report that is on its way by EP0 (`raw`).
    line: crate::drivers::hidraw::Line<raw::Report>,
    programs: programs::Programs,
    hub: Option<hub::Hub>,
    /// EP0 requests sent again since Address Device.
    ep0_retries: u32,
    /// Device resets the census used before this enumeration succeeded.
    census_resets: u32,
}
struct Controller {
    pci: pci::Device,
    op: usize,
    ir: usize,
    doorbells: usize,
    ports: u8,
    slots: u8,
    hcc: u32,
    address64: bool,
    contexts: Contexts,
    dcbaa: Dma,
    command: Ring,
    events: Dma,
    erst: Dma,
    consumer: Consumer,
    completions: VecDeque<Trb>,
    /// Port IDs from Port Status Change Events, handled by the worker loop.
    port_events: VecDeque<u8>,
    protocols: Vec<Protocol>,
    devices: Vec<Device>,
    branches: Vec<hub::Branch>,
    console: crate::drivers::hid_boot::Console,
    /// The LED state last sent to the keyboards: the console's lock state.
    keyboard_leds: u8,
    /// When what is done now has used up its time (`by`).
    limit: Option<u64>,
    /// The other devices have their turn (`others`).
    looking: bool,
    /// `STATE_READY` waits for the devices behind hubs, and until then at the latest.
    ready_by: Option<u64>,
    /// The replay request whose Transfer Event is queued, and its TD
    /// (`pointer::replay_pointer`).
    #[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
    replay_at: Option<(u64, u64)>,
    #[cfg(feature = "xhci_fault_inject")]
    fault: fault::Injection,
    #[cfg(all(feature = "testing", target_arch = "x86_64"))]
    address_fault: AddressFault,
}

/// A testing kernel provokes a real Address Device transaction error: first
/// address the device, disable its slot, then address it on a fresh slot
/// without a USB reset. It no longer answers address 0 (USB 2.0 9.1.1.4).
/// Require the code-4 completion and Default slot state (xHCI 4.6.5), then
/// exercise the census's ordinary reclaim/reset path (#2495).
#[cfg(all(feature = "testing", target_arch = "x86_64"))]
struct AddressFault {
    armed: bool,
    /// The port whose Address Device failed; 0 before it fires.
    port: u8,
    witnessed: bool,
}
#[cfg(all(feature = "testing", target_arch = "x86_64"))]
impl AddressFault {
    fn arm(&mut self) {
        self.armed = true;
        log::info!("[TEST:xhci:census_address_recovery:START]");
    }
    /// True once, for the first Address Device while armed.
    fn fail(&mut self, port: u8) -> bool {
        if !self.armed || self.port != 0 {
            return false;
        }
        self.port = port;
        true
    }
    /// Disarm, and report whether the census enumerated the port whose Address
    /// Device failed, which it did when the port is among `devices`.
    fn report(&mut self, census: Result<u32, &'static str>, devices: &[Device]) {
        self.armed = false;
        match (census, self.port, self.witnessed) {
            (Err(error), _, _) => {
                log::error!("[TEST:xhci:census_address_recovery:FAIL:{error}]")
            }
            (Ok(_), 0, _) => log::error!(
                "[TEST:xhci:census_address_recovery:FAIL:no connected port reached Address Device]"
            ),
            (Ok(_), _, false) => log::error!(
                "[TEST:xhci:census_address_recovery:FAIL:code-4 completion and Default state not witnessed]"
            ),
            (Ok(_), port, true) if !devices.iter().any(|d| d.port == port) => log::error!(
                "[TEST:xhci:census_address_recovery:FAIL:port {port} not enumerated after its Address Device failed]"
            ),
            (Ok(_), port, true) => log::info!(
                "[TEST:xhci:census_address_recovery:PASS] port {port} enumerated after its Address Device failed"
            ),
        }
    }
}

/// The census side of `recovery::reset_while_refused` for one root port: a
/// reset enumerates the device again (`enumerate` resets the port first);
/// `serve` configures it afterwards, with the resets that remain.
struct Census<'a> {
    controller: &'a mut Controller,
    port: u8,
}
impl recovery::Port for Census<'_> {
    fn connected(&self) -> bool {
        self.controller.portsc(self.port) & 1 != 0 && !self.controller.is_late()
    }
    fn reset(&mut self, reset: u32) -> recovery::Attach {
        log::warn!(
            "[xhci] port {}: resetting the device ({reset} of {})",
            self.port,
            recovery::DEVICE_RESETS
        );
        self.controller.census_enumerate(self.port, reset)
    }
}

impl recovery::Ports for Controller {
    fn connected(&mut self, port: u8) -> bool {
        let connected = self.portsc(port) & 1 != 0;
        if !connected {
            log::info!(
                "[xhci] port {port}: USB {}.{:02x} empty",
                self.protocols[port as usize].major,
                self.protocols[port as usize].minor
            );
        }
        connected
    }
    /// Resets a device whose enumeration failed as an attach does
    /// (`recovery::reset_while_refused`).
    fn attach(&mut self, port: u8) -> bool {
        let resets = self.within(ports::BUDGET, |controller| {
            let first = controller.census_enumerate(port, 0);
            recovery::reset_while_refused(&mut Census { controller, port }, first, 0)
        });
        let enumerated = self.devices.iter().any(|d| d.port == port);
        if !enumerated {
            log::error!(
                "[xhci] port {port}: not served, enumeration FAILED after {resets} device resets; PORTSC={:#x}",
                self.portsc(port)
            );
        }
        enumerated
    }
    fn answers(&mut self) -> Result<(), &'static str> {
        self.command(Trb::new(23, 0, 0, 0)).map(drop)
    }
}

/// One x86-metal attach hook, after clocks and the interrupt controller exist.
pub fn init() {
    if platform::skip_controller() {
        return;
    }
    if let Some(device) = pci::find_by_class(pci::DeviceClass::SerialBus, 3, 0x30) {
        crate::task::deferred_work::set_deferred_handler(
            crate::task::deferred_work::DeferredKind::UsbWake,
            deferred_wake,
        );
        STATE.store(STATE_ENUMERATING, Ordering::Release);
        AVAILABLE.store(true, Ordering::Release);
        if let Err(error) = kthread::kthread_run(
            move || {
                if let Err(error) = start(device) {
                    STATE.store(STATE_FAILED, Ordering::Release);
                    FAILED.store(true, Ordering::Release);
                    CONSOLE_READY.complete(1);
                    log::error!("[xhci] FAILED: {error}");
                }
            },
            "xhci",
        ) {
            STATE.store(STATE_FAILED, Ordering::Release);
            FAILED.store(true, Ordering::Release);
            CONSOLE_READY.complete(1);
            log::error!("[xhci] FAILED: cannot create worker: {error:?}");
        }
    } else {
        log::error!("[xhci] FAILED: no xHCI PCI function");
    }
}

// PCI Local Bus 3.0 6.2.5.1: size both halves with decoding disabled,
// restore the exact BARs and command register before mapping anything.
#[cfg(target_arch = "x86_64")]
fn size_bar(device: &pci::Device) -> Result<(u64, usize), &'static str> {
    let (bus, dev, fun) = (device.bus, device.device, device.function);
    let command = pci::pci_read_config_word(bus, dev, fun, 4);
    let low = pci::pci_read_config_dword(bus, dev, fun, 0x10);
    if low & 1 != 0 || !matches!(low & 6, 0 | 4) {
        return Err("BAR0 is not a memory BAR");
    }
    let wide = low & 6 == 4;
    let high = if wide {
        pci::pci_read_config_dword(bus, dev, fun, 0x14)
    } else {
        0
    };
    pci::pci_write_config_word(bus, dev, fun, 4, command & !6);
    pci::pci_write_config_dword(bus, dev, fun, 0x10, u32::MAX);
    if wide {
        pci::pci_write_config_dword(bus, dev, fun, 0x14, u32::MAX);
    }
    let mask_low = pci::pci_read_config_dword(bus, dev, fun, 0x10) & !15;
    let mask_high = if wide {
        pci::pci_read_config_dword(bus, dev, fun, 0x14)
    } else {
        u32::MAX
    };
    pci::pci_write_config_dword(bus, dev, fun, 0x10, low);
    if wide {
        pci::pci_write_config_dword(bus, dev, fun, 0x14, high);
    }
    pci::pci_write_config_word(bus, dev, fun, 4, command);
    let mask = ((mask_high as u64) << 32) | mask_low as u64;
    let size = (!mask).wrapping_add(1);
    let base = ((high as u64) << 32) | (low & !15) as u64;
    if base == 0
        || size < 4096
        || size > 16 * 1024 * 1024
        || !size.is_power_of_two()
        || base & (size - 1) != 0
    {
        return Err("invalid BAR0 base or size");
    }
    Ok((base, size as usize))
}

fn start(device: pci::Device) -> Result<(), &'static str> {
    WORKER_TID.store(scheduler::current_thread_id().ok_or("worker has no thread identity")?, Ordering::Release);
    let (phys, size) = platform::bar(&device)?;
    #[cfg(target_arch = "x86_64")]
    pci::publish_xhci_bar0(&device, phys, size as u64);
    device.enable_memory_space();
    let base = platform::map_registers(phys, size)?;
    let cap = rd(base, 0);
    let caplen = (cap & 255) as usize;
    let hcs1 = rd(base, 4);
    let hcc = rd(base, 0x10);
    let ports = (hcs1 >> 24) as u8;
    let slots = hcs1 as u8;
    let ir_offset = (rd(base, 0x18) & !31) as usize + 0x20;
    let db_offset = (rd(base, 0x14) & !3) as usize;
    if caplen < 0x20
        || ports == 0
        || slots == 0
        || (hcs1 >> 8) & 0x7ff == 0
        || caplen + 0x400 + ports as usize * 16 > size
        || ir_offset + 0x20 > size
        || db_offset + (slots as usize + 1) * 4 > size
    {
        return Err("capability registers exceed BAR0 or have no resources");
    }
    log::info!(
        "[xhci] found {:02x}:{:02x}.{} version={:x}.{:02x} ports={} slots={} BAR0={} bytes",
        device.bus,
        device.device,
        device.function,
        cap >> 24,
        (cap >> 16) & 255,
        ports,
        slots,
        size
    );
    let op = base + caplen;
    let mut protocols = Vec::new();
    protocols.try_reserve_exact(ports as usize + 1).map_err(|_| "xHCI protocol table allocation")?;
    protocols.resize(ports as usize + 1, Protocol::default());
    handoff_and_protocols(base, size, hcc, op, &mut protocols)?;
    // 4.2, 5.4.1: no Operational/Runtime writes while CNR; stop and wait
    // for HCHalted before HCRST; then wait for HCRST=0 AND CNR=0.
    until(op, USBSTS, CNR, 0, SECOND)?;
    wr(op, USBCMD, rd(op, USBCMD) & !(RUN | INTE));
    until(op, USBSTS, HALTED, HALTED, SECOND)?;
    wr(op, USBCMD, 2);
    until(op, USBCMD, 2, 0, SECOND)?;
    until(op, USBSTS, CNR, 0, SECOND)?;
    if rd(op, 8) & 1 == 0 {
        return Err("controller does not support 4 KiB pages");
    }
    let address64 = hcc & 1 != 0;
    let dcbaa = Dma::new((slots as usize + 1) * 8, address64)?;
    // HCSPARAMS2: Max Scratchpad Buffers Hi[25:21], Lo[31:27] (5.3.4).
    let hcs2 = rd(base, 8);
    let scratchpads = (((hcs2 >> 21) & 31) << 5) | ((hcs2 >> 27) & 31);
    if scratchpads != 0 {
        let array = Dma::new(scratchpads as usize * 8, address64)?;
        for i in 0..scratchpads as usize {
            let buffer = Dma::new(4096, address64)?;
            array.put64(i * 8, buffer.phys);
        }
        dcbaa.put64(0, array.phys);
    }
    let command = Ring::new(address64)?;
    let events = Dma::new(4096, address64)?;
    let erst = Dma::new(4096, address64)?;
    erst.put64(0, events.phys);
    erst.put32(8, EVENT_TRBS as u32);
    let port_events = recovery::port_queue().map_err(|_| "xHCI port queue allocation")?;
    let mut controller = Controller {
        pci: device,
        op,
        ir: base + ir_offset,
        doorbells: base + db_offset,
        ports,
        slots,
        hcc,
        address64,
        contexts: Contexts::new(hcc & 4 != 0),
        dcbaa,
        command,
        events,
        erst,
        consumer: Consumer::new(),
        completions: VecDeque::new(),
        port_events,
        protocols,
        devices: Vec::new(),
        branches: Vec::new(),
        console: crate::drivers::hid_boot::Console::new(),
        keyboard_leds: 0,
        limit: None,
        looking: false,
        ready_by: None,
        #[cfg(all(target_arch = "aarch64", feature = "usb_pointer_replay"))]
        replay_at: None,
        #[cfg(feature = "xhci_fault_inject")]
        fault: fault::Injection::new(),
        #[cfg(all(feature = "testing", target_arch = "x86_64"))]
        address_fault: AddressFault { armed: false, port: 0, witnessed: false },
    };
    *ROOT_HUB.lock() = Some(RootHub {
        ports: controller.ports,
        speed: controller.protocols.iter().flat_map(|protocol| protocol.speeds).max().unwrap_or(0),
        place: (controller.pci.bus, controller.pci.device, controller.pci.function),
    });
    let result = controller.run(scratchpads);
    if result.is_err() {
        *ROOT_HUB.lock() = None;
        // Nobody serves them any more.
        crate::drivers::hidraw::devices().iter().flatten().for_each(|device| device.pull_out());
        usbfs::pull_all_out();
        // Stop the failed controller; Dma retains its pages if the halt fails.
        wr(
            controller.op,
            USBCMD,
            rd(controller.op, USBCMD) & !(RUN | INTE),
        );
        let stopped = until(controller.op, USBSTS, HALTED, HALTED, SECOND).is_ok();
        controller.pci.disable_msi();
        log::error!(
            "[xhci] stopped after failure: halted={stopped} status={:#x}",
            rd(controller.op, USBSTS)
        );
    }
    result
}

fn handoff_and_protocols(
    base: usize,
    size: usize,
    hcc: u32,
    op: usize,
    protocols: &mut [Protocol],
) -> Result<(), &'static str> {
    let mut offset = ((hcc >> 16) * 4) as usize;
    let mut legacy = false;
    let mut visited = 0;
    while offset != 0 {
        visited += 1;
        if offset < 0x20 || offset + 4 > size || visited > size / 4 {
            return Err("invalid extended capability chain");
        }
        let header = rd(base, offset);
        match header & 255 {
            1 => {
                if legacy || offset + 8 > size {
                    return Err("invalid legacy capability");
                }
                legacy = true;
                let began = now();
                // 7.1.1: update the OS-owned byte, preserving its RsvdP bits.
                // The adjacent BIOS-owned byte is not written.
                unsafe {
                    let owned = (base + offset + 3) as *mut u8;
                    write_volatile(owned, read_volatile(owned) | 1);
                }
                let released = until(base, offset, 1 << 16, 0, SECOND).is_ok();
                // 7.1.2: 0xe011 selects the five defined SMI enables;
                // 0xe0000000 acknowledges the three RW1C status flags.
                // Preserve the reserved fields.
                let ctl = rd(base, offset + 4);
                wr(base, offset + 4, (ctl & !0x0000_e011) | 0xe000_0000);
                let own = rd(base, offset);
                let smi = rd(base, offset + 4);
                if !released || own & 0x0101_0000 != 0x0100_0000 || smi & 0xe011 != 0 {
                    log::error!(
                        "[xhci] firmware handoff FAILED: ownership={own:#x} control={smi:#x}"
                    );
                    return Err("firmware ownership/quiescence not demonstrated");
                }
                // Ownership alone is insufficient: firmware must stop DMA too.
                until(op, USBSTS, CNR, 0, SECOND)?;
                wr(op, USBCMD, rd(op, USBCMD) & !(RUN | INTE));
                until(op, USBSTS, HALTED, HALTED, SECOND)?;
                log::info!(
                    "[xhci] firmware handoff: released in {} ms; SMI disabled, halted",
                    (now() - began) / 1_000_000
                );
            }
            2 => {
                if offset + 16 > size || rd(base, offset + 4) != 0x2042_5355 {
                    return Err("invalid USB protocol capability");
                }
                let info = rd(base, offset + 8);
                let first = (info & 255) as usize;
                let count = ((info >> 8) & 255) as usize;
                let psi_count = (info >> 28) as usize;
                if first == 0
                    || count == 0
                    || first + count > protocols.len()
                    || offset + 16 + psi_count * 4 > size
                {
                    return Err("invalid protocol port range");
                }
                let mut protocol = Protocol {
                    major: (header >> 24) as u8,
                    minor: (header >> 16) as u8,
                    slot_type: (rd(base, offset + 12) & 31) as u8,
                    speeds: [0; 16],
                };
                if psi_count == 0 {
                    match protocol.major {
                        2 => {
                            protocol.speeds[1] = 12_000_000;
                            protocol.speeds[2] = 1_500_000;
                            protocol.speeds[3] = 480_000_000;
                        }
                        3 => {
                            protocol.speeds[4] = 5_000_000_000;
                        }
                        _ => return Err("unsupported USB protocol major revision"),
                    }
                }
                for i in 0..psi_count {
                    let psi = rd(base, offset + 16 + i * 4);
                    let id = (psi & 15) as usize;
                    let exponent = (psi >> 4) & 3;
                    let rate = (psi >> 16) as u64 * 1000u64.pow(exponent);
                    if id == 0 || rate == 0 {
                        return Err("invalid protocol speed ID");
                    }
                    protocol.speeds[id] = rate;
                }
                for entry in &mut protocols[first..first + count] {
                    if entry.major != 0 {
                        return Err("overlapping supported protocol ranges");
                    }
                    *entry = protocol;
                }
                log::info!(
                    "[xhci] protocol USB {}.{:02x}: ports {}-{} slot-type={}",
                    protocol.major,
                    protocol.minor,
                    first,
                    first + count - 1,
                    protocol.slot_type
                );
            }
            _ => {}
        }
        let next = ((header >> 8) & 255) as usize * 4;
        offset = if next == 0 {
            0
        } else {
            offset
                .checked_add(next)
                .ok_or("extended capability overflow")?
        };
    }
    if protocols[1..].iter().any(|p| p.major == 0) {
        return Err("port without a supported protocol");
    }
    if !legacy {
        until(op, USBSTS, CNR, 0, SECOND)?;
        wr(op, USBCMD, rd(op, USBCMD) & !(RUN | INTE));
        until(op, USBSTS, HALTED, HALTED, SECOND)?;
        log::info!("[xhci] firmware handoff: no legacy capability; halted");
    }
    Ok(())
}

impl Controller {
    fn run(&mut self, scratchpads: u32) -> Result<(), &'static str> {
        // 4.2: program DMA resources and interrupt enables before Run/Stop.
        wr(self.op, 0x38, self.slots as u32);
        wr64(self.op, 0x30, self.dcbaa.phys);
        wr64(self.op, 0x18, self.command.memory.phys | 1);
        wr(self.ir, 8, 1); // ERSTSZ
        wr64(self.ir, ERDP, self.events.phys);
        fence(Ordering::Release);
        wr64(self.ir, 0x10, self.erst.phys); // ERSTBA enables the ring
        wr(self.ir, 4, 4000); // 1 ms moderation, 250 ns units (5.5.2.2)
        OP.store(self.op, Ordering::Release);
        IR.store(self.ir, Ordering::Release);
        let vector = platform::enable_interrupt(&self.pci, handle_interrupt)?;
        self.pci.enable_bus_master();
        wr(self.op, USBSTS, EINT | (1 << 4));
        wr(self.ir, IMAN, 3);
        wr(self.op, USBCMD, RUN | INTE);
        until(self.op, USBSTS, HALTED, 0, SECOND)?;
        log::info!("[xhci] running: scratchpads={scratchpads} context={} page=4096 interrupt={vector:#x}", self.contexts.stride);
        // 4.3 / 5.4.8.1: explicitly power each root port before the census.
        // PP is read-only one when per-port power switching is absent.
        for port in 1..=self.ports {
            if self.portsc(port) & (1 << 9) == 0 {
                self.port_action(port, 1 << 9);
            }
        }
        delay(100_000_000);
        // Sequential completed commands require repeated MSI rearming. More
        // than two segment lengths also exercises consumer-cycle inversion.
        let began = INTERRUPTS.load(Ordering::Acquire);
        for _ in 0..EVENT_TRBS * 2 + 1 {
            self.command(Trb::new(23, 0, 0, 0))?;
        }
        let interrupts = INTERRUPTS.load(Ordering::Acquire) - began;
        if interrupts < 3 || self.consumer.wraps < 2 {
            return Err("MSI repetition/event-ring wrap proof missing");
        }
        log::info!(
            "[xhci] no-op completed by MSI: interrupts={interrupts} event-wraps={}",
            self.consumer.wraps
        );
        #[cfg(all(feature = "testing", target_arch = "x86_64"))]
        self.address_fault.arm();
        let ports = self.ports;
        let census = recovery::census(self, ports);
        #[cfg(all(feature = "testing", target_arch = "x86_64"))]
        self.address_fault.report(census, &self.devices);
        let connected = census?;
        // A boot's acceptance reads the first line, which stands for each
        // connected device.
        if connected as usize == self.devices.len() {
            log::info!("[xhci] port census: ports={} connected={connected} enumerated={}; descriptors complete", self.ports, self.devices.len());
        } else {
            log::error!("[xhci] port census incomplete: ports={} connected={connected} enumerated={}", self.ports, self.devices.len());
        }
        self.pci.claim("xhci");
        INITIALIZED.store(true, Ordering::Release);
        // Keep owning the event ring: class drivers, port changes, reclamation.
        self.serve()
    }
    /// Retry only when enumeration has returned the failed slot. An
    /// unreclaimed slot settles the reset loop and leaves the port unserved.
    fn census_enumerate(&mut self, port: u8, resets: u32) -> recovery::Attach {
        match self.enumerate(port) {
            Ok(()) => {
                if let Some(device) = self.devices.last_mut() {
                    device.census_resets = resets;
                }
                recovery::Attach::Settled
            }
            Err(error) => {
                log::error!(
                    "[xhci] port {port}: enumeration FAILED: {}; PORTSC={:#x}",
                    error.reason(), self.portsc(port)
                );
                error.outcome()
            }
        }
    }
    fn ring_doorbell(&self, slot: u8, target: u32) {
        fence(Ordering::Release);
        wr(self.doorbells, slot as usize * 4, target);
    }
    fn service(&mut self) -> Result<(), &'static str> {
        // Only called after the MSI handler published pending work. Do not
        // poll a completion into existence when interrupt delivery is broken.
        let mut failed = false;
        loop {
            let at = self.consumer.index * 16;
            let control = self.events.get32(at + 12);
            if control & 1 != self.consumer.cycle as u32 {
                break;
            }
            fence(Ordering::Acquire);
            let parameter =
                self.events.get32(at) as u64 | ((self.events.get32(at + 4) as u64) << 32);
            let event = Trb {
                parameter,
                status: self.events.get32(at + 8),
                control,
            };
            crate::tracing::providers::xhci::count_msi_event();
            match event.kind() {
                // Command Ring Stopped has the address of the next command, which is not done.
                33 if event.code() == 24 => {}
                32 | 33 => self.completions.push_back(event),
                // PORTSC changes stay latched until `port_changed` acknowledges them.
                34 => recovery::queue_port(&mut self.port_events, (event.parameter >> 24) as u8),
                37 => {
                    log::error!("[xhci] host controller event code={}", event.code());
                    failed = true;
                }
                _ => {
                    log::error!("[xhci] unexpected event type={}", event.kind());
                    failed = true;
                }
            }
            self.consumer.advance();
        }
        fence(Ordering::Release);
        // EHB is RW1C: this service exit writes one, even for an empty ring.
        wr64(
            self.ir,
            ERDP,
            (self.events.phys + (self.consumer.index * 16) as u64) | EHB,
        );
        let _ = rd(self.ir, ERDP);
        if failed || rd(self.op, USBSTS) & ((1 << 2) | (1 << 12)) != 0 {
            Err("controller reported a host error")
        } else {
            Ok(())
        }
    }
    /// Wait for MSI-published work (true), or until `deadline` passes or, when
    /// `requests` is set, a thread-context request arrives (false).
    fn wait_work(&self, deadline: Option<u64>, requests: bool) -> Result<bool, &'static str> {
        let tid = scheduler::current_thread_id().ok_or("worker has no thread identity")?;
        let requested = || {
            requests
                && (CONSOLE_START.load(Ordering::SeqCst)
                    || LEDS.load(Ordering::SeqCst)
                    || REPORTS.load(Ordering::SeqCst)
                    || PROGRAMS.load(Ordering::SeqCst)
                    || replay_requested()
                    || suite_replay::pending())
        };
        loop {
            WORK.publish(tid);
            if WORK.take() {
                WORK.withdraw();
                wait_evidence::returned(true);
                return Ok(true);
            }
            if requested() || deadline.is_some_and(|end| now() >= end) {
                WORK.withdraw();
                wait_evidence::returned(false);
                return Ok(false);
            }
            let published = scheduler::with_current(|sched| {
                if WORK.pending() || requested() {
                    return false;
                }
                sched.block_current_for_io_with_timeout(deadline)
            })
            .unwrap_or(false);
            if published { wait_evidence::blocked(deadline.unwrap_or(0)); }
            // A wake can race the blocked-state publication. Normalizing the
            // state is necessary even when pending lets us skip the sleep.
            if published && !WORK.pending() && !requested() {
                while scheduler::with_current(|s| {
                    s.current_thread_mut()
                        .map(|t| t.state == ThreadState::BlockedOnIO)
                        .unwrap_or(false)
                })
                .unwrap_or(false)
                {
                    #[cfg(target_arch = "x86_64")]
                    crate::task::waitqueue::halt_blocked_current();
                    // The blocked handoff saves this continuation without the
                    // deferred reclamation an ordinary reschedule runs first.
                    #[cfg(target_arch = "aarch64")]
                    crate::arch_halt_while_blocked();
                }
            }
            scheduler::with_current(|sched| {
                if let Some(thread) = sched.current_thread_mut() {
                    if thread.state == ThreadState::BlockedOnIO {
                        thread.set_running();
                    }
                    thread.wake_time_ns = None;
                    thread.blocked_in_syscall = false;
                }
            });
            WORK.withdraw();
            if WORK.take() {
                wait_evidence::returned(true);
                return Ok(true);
            }
            if requested() || deadline.is_some_and(|end| now() >= end) {
                wait_evidence::returned(false);
                return Ok(false);
            }
        }
    }
    /// Do something that is over at `limit`: what still waits for a device then waits no
    /// longer, and nothing more is asked of one.
    fn by<T>(&mut self, limit: u64, act: impl FnOnce(&mut Self) -> T) -> T {
        let outer = self.limit.replace(limit);
        let done = act(self);
        self.limit = outer;
        done
    }
    fn within<T>(&mut self, time: u64, act: impl FnOnce(&mut Self) -> T) -> T {
        self.by(now().saturating_add(time), act)
    }
    /// `end`, or the limit if that comes first.
    fn bound(&self, end: u64) -> u64 {
        self.limit.map_or(end, |limit| limit.min(end))
    }
    fn is_late(&self) -> bool {
        self.limit.is_some_and(|limit| now() >= limit)
    }
    /// Let time pass. What keyboards and others send goes on.
    fn pause(&mut self, ns: u64) -> Result<(), &'static str> {
        let end = now().saturating_add(ns);
        while self.wait_work(Some(end), false)? {
            self.service()?;
            self.deliver_reports();
        }
        Ok(())
    }
    /// A request to a device that began at `began` has ended. If that took long, what programs
    /// want of the other devices comes before the next one. Every device is in the list, and
    /// stays there.
    fn others(&mut self, began: u64) {
        if self.looking || now().saturating_sub(began) < SLOW {
            return;
        }
        self.looking = true;
        let limit = self.limit.take();
        self.end_programs();
        self.serve_programs();
        self.limit = limit;
        self.looking = false;
    }
    /// The completion for one of `pointers`, whatever its completion code. While a device is
    /// waited for, what others send is delivered. A command is short, and its callers read
    /// what an endpoint has sent themselves.
    fn event_any(&mut self, pointers: &[u64], kind: u32) -> Result<Trb, &'static str> {
        let deadline = now().saturating_add(3 * SECOND);
        if kind == 32 {
            self.event_by(pointers, kind, self.bound(deadline), true)
        } else {
            self.event_by(pointers, kind, deadline, false)
        }
    }
    fn event_by(&mut self, pointers: &[u64], kind: u32, deadline: u64, deliver: bool) -> Result<Trb, &'static str> {
        let began_irq = INTERRUPTS.load(Ordering::Acquire);
        let wanted = pointers.first().copied().unwrap_or(0);
        let command = wanted.checked_sub(self.command.memory.phys)
            .filter(|at| kind == 33 && *at < self.command.memory.bytes as u64 && at % 16 == 0)
            .map(|at| self.command.memory.get32(at as usize + 12)).unwrap_or(0);
        wait_evidence::begin(wanted, kind, command, deadline, began_irq);
        loop {
            WAIT_CYCLE.store(self.consumer.cycle as u64, Ordering::Relaxed);
            WAIT_EVENT.store(self.events.virt + self.consumer.index * 16, Ordering::Release);
            if let Some(i) = self
                .completions
                .iter()
                .position(|e| e.kind() == kind && pointers.contains(&(e.parameter & !15)))
            {
                let event = self.completions.remove(i).ok_or("completion queue changed")?;
                wait_evidence::end(event.code());
                return Ok(event);
            }
            if deliver {
                self.deliver_reports();
            }
            if !self.wait_work(Some(deadline), false)? {
                wait_evidence::end(255);
                self.completion_timeout(pointers, kind, began_irq, deadline);
                return Err("MSI completion timed out");
            }
            self.service()?;
        }
    }
    /// Observe a failed task-context wait without consuming or accepting an event.
    fn completion_timeout(&self, pointers: &[u64], kind: u32, began_irq: u64, deadline: u64) {
        let wanted = pointers.first().copied().unwrap_or(0);
        let command = wanted.checked_sub(self.command.memory.phys)
            .filter(|at| kind == 33 && *at < self.command.memory.bytes as u64 && at % 16 == 0)
            .map(|at| self.command.memory.get32(at as usize + 12)).unwrap_or(0);
        let slot = (command >> 24) as u8;
        let dci = ((command >> 16) & 31) as usize;
        let endpoint = self.devices.iter().find(|d| d.slot == slot).filter(|_| dci != 0)
            .map(|d| {
                let at = self.contexts.output(dci);
                (d.output.get32(at), d.output.get32(at + 8) as u64
                    | (d.output.get32(at + 12) as u64) << 32)
            }).unwrap_or((0, 0));
        let at = self.consumer.index * 16;
        log::warn!("[xhci] wait snapshot kind={kind} wanted={wanted:#x} command={command:#x} endpoint={:#x} dequeue={:#x} consumer={} cycle={} event={:#x}/{:#x}/{:#x} irq={began_irq}->{} pending={} usbsts={:#x} iman={:#x} erdp={:#x}/{:#x} now={} deadline={deadline}",
            endpoint.0, endpoint.1, self.consumer.index, self.consumer.cycle,
            self.events.get32(at), self.events.get32(at + 8), self.events.get32(at + 12),
            INTERRUPTS.load(Ordering::Acquire), WORK.pending(), rd(self.op, USBSTS),
            rd(self.ir, IMAN), rd(self.ir, ERDP), rd(self.ir, ERDP + 4), now());
        platform::interrupt_delivery_snapshot(&self.pci, |snapshot| {
            log::warn!("[xhci] delivery snapshot {} gpu_irq_masked_max_us={}", snapshot,
                crate::tracing::providers::gpu::GPU_IRQ_MASKED_MAX_US.aggregate());
        });
        let next = ((self.consumer.index + 1) % EVENT_TRBS) * 16;
        log::warn!("[xhci] following event={:#x}/{:#x}/{:#x}",
            self.events.get32(next), self.events.get32(next + 8), self.events.get32(next + 12));
    }
    fn event(&mut self, pointers: &[u64], kind: u32) -> Result<Trb, &'static str> {
        let event = self.event_any(pointers, kind)?;
        if event.code() != 1 {
            log::error!(
                "[xhci] completion type={kind} code={} slot={}",
                event.code(),
                event.slot()
            );
            return Err("command/transfer completion failed");
        }
        Ok(event)
    }
    fn command(&mut self, trb: Trb) -> Result<Trb, &'static str> {
        let pointer = self.command.push(trb);
        self.ring_doorbell(0, 0);
        self.event(&[pointer], 33)
    }
    /// A command's completion code, for commands whose failure codes the
    /// caller handles (Stop Endpoint's Context State Error, for one).
    fn command_code(&mut self, trb: Trb) -> Result<u8, &'static str> {
        let pointer = self.command.push(trb);
        self.ring_doorbell(0, 0);
        Ok(self.event_any(&[pointer], 33)?.code())
    }
    /// Address Device (4.6.5), the one command that waits for a device: the controller sends
    /// SET_ADDRESS. A device that does not take its address has the command aborted, so that
    /// the next ones are done.
    fn address(&mut self, input: u64, slot: u8) -> Result<(), &'static str> {
        let pointer = self.command.push(Trb::new(11, input, 0, u32::from(slot) << 24));
        self.ring_doorbell(0, 0);
        let end = self.bound(now().saturating_add(PATIENCE));
        let Ok(event) = self.event_by(&[pointer], 33, end, true) else {
            self.abort_command()?;
            return Err("the device does not take its address");
        };
        if event.code() != 1 {
            log::error!("[xhci] slot {slot}: Address Device code={}", event.code());
            return Err("command/transfer completion failed");
        }
        Ok(())
    }
    /// Abort the command that the controller is at, and have its ring begin again behind it
    /// (4.6.1.2 and 5.4.5).
    fn abort_command(&mut self) -> Result<(), &'static str> {
        const CRCR: usize = 0x18;
        const ABORT: u64 = 1 << 2;
        const RUNNING: u32 = 1 << 3;
        wr64(self.op, CRCR, ABORT);
        let end = now().saturating_add(5 * SECOND);
        while rd(self.op, CRCR) & RUNNING != 0 {
            if now() >= end {
                return Err("the command ring does not stop");
            }
            self.pause(SECOND / 1000)?;
        }
        // It can begin at each fourth TRB. Those before that are not done.
        while self.command.enqueue().0 & 63 != 0 {
            self.command.push(Trb::new(23, 0, 0, 0));
        }
        let (next, cycle) = self.command.enqueue();
        fence(Ordering::Release);
        wr64(self.op, CRCR, next | u64::from(cycle));
        Ok(())
    }
    fn portsc(&self, port: u8) -> u32 {
        rd(self.op, 0x400 + (port as usize - 1) * 16)
    }
    fn port_action(&self, port: u8, action: u32) {
        wr(
            self.op,
            0x400 + (port as usize - 1) * 16,
            spec::port_write(self.portsc(port), action),
        );
    }
    fn reset_port(&mut self, port: u8) -> Result<(u8, u64), &'static str> {
        // USB 2.0 9.1.2 and xHCI 4.3.1: 100 ms stable connection, bounded
        // debounce, reset-complete+PED, then 10 ms recovery before traffic.
        let end = self.bound(now() + 2 * SECOND);
        let mut stable = now();
        loop {
            let sc = self.portsc(port);
            if sc & 1 == 0 {
                return Err("device disconnected during debounce");
            }
            if sc & (1 << 17) != 0 {
                self.port_action(port, 1 << 17);
                stable = now();
            }
            if now() - stable >= 100_000_000 {
                break;
            }
            if now() >= end {
                return Err("port debounce did not stabilize");
            }
            self.pause(SECOND / 500)?;
        }
        let protocol = self.protocols[port as usize];
        if protocol.major == 2 {
            self.port_action(port, PORT_CHANGES);
            self.port_action(port, 1 << 4);
            let end = self.bound(now() + SECOND);
            loop {
                let sc = self.portsc(port);
                if sc & 1 == 0 {
                    return Err("device disconnected during reset");
                }
                if sc & (1 << 4) == 0 && sc & (1 << 21) != 0 {
                    if sc & 2 == 0 || sc & (15 << 5) != 0 {
                        return Err("reset completed without enabled U0 port");
                    }
                    self.port_action(port, 1 << 21);
                    break;
                }
                if now() >= end {
                    return Err("port reset timed out");
                }
                self.pause(SECOND / 500)?;
            }
        } else {
            // SuperSpeed link training performs the attach reset (4.3).
            let end = self.bound(now() + SECOND);
            while self.portsc(port) & (3 | (15 << 5)) != 3 {
                if now() >= end {
                    return Err("register transition timed out");
                }
                self.pause(SECOND / 500)?;
            }
        }
        self.pause(SECOND / 100)?;
        let sc = self.portsc(port);
        if sc & 3 != 3 {
            return Err("port lost enable during reset recovery");
        }
        let speed_id = ((sc >> 10) & 15) as u8;
        let speed = protocol.speeds[speed_id as usize];
        if speed == 0 {
            return Err("port reported undefined speed ID");
        }
        self.port_action(port, PORT_CHANGES);
        Ok((speed_id, speed))
    }
    /// Reset the port, give the device a slot and an address, and read its
    /// descriptors. A device that fails after Enable Slot is reclaimed.
    fn enumerate(&mut self, port: u8) -> Result<(), recovery::EnumerationError> {
        use recovery::EnumerationError::{Retry, Unreclaimed};
        self.devices.try_reserve(1).map_err(|_| Retry(NO_ROOM))?;
        let (speed_id, speed) = self.reach(port).map_err(Retry)?;
        let hub::Place { path, parent, tt } = self.place(port, speed).map_err(Unreclaimed)?;
        let protocol = self.protocols[path.ports()[0] as usize];
        let slot = self
            .command(Trb::new(9, 0, 0, (protocol.slot_type as u32) << 16))
            .map_err(Unreclaimed)?
            .slot();
        if slot == 0 || slot > self.slots {
            return Err(Unreclaimed("Enable Slot returned invalid slot"));
        }
        let stride = self.contexts.stride;
        let pages = Untold::all([32 * stride, 33 * stride, 4096, 65536], |bytes| Dma::new(bytes, self.address64));
        let [output, input, ep0, data] = match pages {
            // The slot is the device's from here on, and `reclaim` gives both back.
            Ok(pages) => pages.map(Untold::told),
            Err(error) => {
                // The controller has no contexts for this slot yet; free the slot.
                return match self.command_code(spec::disable_slot(slot)) {
                    Ok(1) => Err(Retry(error)),
                    _ => Err(Unreclaimed("failed to disable uninitialized slot")),
                };
            }
        };
        let mut device = Device {
            slot,
            port,
            path,
            parent,
            tt,
            output,
            input,
            ep0: Ring::on(ep0),
            data,
            packet: if speed >= 5_000_000_000 {
                512
            } else if speed == 480_000_000 {
                64
            } else {
                8
            },
            speed,
            config: Vec::new(),
            address: 0,
            inventory: None,
            keyboard: None,
            pointers: Vec::new(),
            line: crate::drivers::hidraw::Line::new(),
            programs: programs::Programs::default(),
            hub: None,
            ep0_retries: 0,
            census_resets: 0,
        };
        match self.address_and_describe(&mut device, port, speed_id, protocol) {
            Ok(()) => {
                self.devices.push(device);
                Ok(())
            }
            Err(error) => {
                match self.reclaim(device) {
                    Some(_) => Err(Retry(error)),
                    None => Err(Unreclaimed(error)),
                }
            }
        }
    }
    #[cfg(all(feature = "testing", target_arch = "x86_64"))]
    fn fail_address_on_wire(
        &mut self,
        device: &mut Device,
        port: u8,
        protocol: Protocol,
    ) -> Result<(), &'static str> {
        let old = device.slot;
        self.command(Trb::new(11, device.input.phys, 0, (old as u32) << 24))?;
        delay(spec::SET_ADDRESS_RECOVERY_NS);
        // EP0 is idle: no transfers were submitted. Disable Slot returns
        // its contexts but does not reset the USB device's address (4.6.4).
        self.command(spec::disable_slot(old))?;
        self.dcbaa.put64(old as usize * 8, 0);
        let slot = self.command(Trb::new(9, 0, 0, (protocol.slot_type as u32) << 16))?.slot();
        device.slot = slot;
        if slot == 0 || slot > self.slots {
            return Err("fault preparation Enable Slot returned invalid slot");
        }
        for offset in (0..32 * self.contexts.stride).step_by(4) {
            device.output.put32(offset, 0);
        }
        self.dcbaa.put64(slot as usize * 8, device.output.phys);
        fence(Ordering::Release);
        // Populate a Default output context with BSR=1 (4.6.5) before the
        // on-wire failure. A failed command from Enabled need not copy the
        // input contexts, so its output context can remain uninitialized.
        self.command(Trb::new(11, device.input.phys, 0, (slot as u32) << 24 | (1 << 9)))?;
        // No responder remains at address 0: consume the real command
        // completion through the same MSI/event queue as ordinary commands.
        let code = self.command_code(Trb::new(11, device.input.phys, 0, (slot as u32) << 24))?;
        let state = (device.output.get32(self.contexts.output(0) + 12) >> 27) & 31;
        log::info!("[xhci] port {port}: testing Address Device completion code={code} slot={slot} state={state}");
        if code != 4 || state != 1 {
            return Err("fault did not produce code 4 in Default state");
        }
        self.address_fault.witnessed = true;
        Err("command/transfer completion failed")
    }
    fn address_and_describe(
        &mut self,
        device: &mut Device,
        port: u8,
        speed_id: u8,
        protocol: Protocol,
    ) -> Result<(), &'static str> {
        let (slot, speed) = (device.slot, device.speed);
        let input = &device.input;
        input.put32(4, 3); // Add Slot + EP0 contexts (6.2.5).
        let slot_at = self.contexts.input(0);
        input.put32(slot_at, (1 << 27) | ((speed_id as u32) << 20) | device.path.route());
        input.put32(slot_at + 4, (device.path.ports()[0] as u32) << 16);
        let (hub, at) = device.tt.unwrap_or((0, 0));
        input.put32(slot_at + 8, hub as u32 | (at as u32) << 8);
        let ep_at = self.contexts.input(1);
        input.put32(
            ep_at + 4,
            (3 << 1) | (4 << 3) | ((device.packet as u32) << 16),
        );
        input.put64(ep_at + 8, device.ep0.memory.phys | 1);
        input.put32(ep_at + 16, 8); // Average TRB length for control, 6.2.3.
        self.dcbaa.put64(slot as usize * 8, device.output.phys);
        fence(Ordering::Release);
        #[cfg(all(feature = "testing", target_arch = "x86_64"))]
        if self.address_fault.fail(port) {
            return self.fail_address_on_wire(device, port, protocol);
        }
        self.address(device.input.phys, slot)?;
        // The SetAddress() recovery interval is software's to time (4.6.5).
        self.pause(spec::SET_ADDRESS_RECOVERY_NS)?;
        // Read the first eight bytes; FS needs Evaluate Context before
        // the full descriptor if firmware/device chose a different packet size.
        let first = self.descriptor(device, 1, 0, 8)?;
        if first.len() != 8 || first[0] != 18 || first[1] != 1 {
            return Err("invalid initial device descriptor");
        }
        let actual = spec::packet_size(device.speed, first[7])?;
        if actual != device.packet {
            // Preserve the output EP0 context, updating only MaxPacketSize.
            for offset in (0..self.contexts.stride).step_by(4) {
                device.input.put32(
                    ep_at + offset,
                    device.output.get32(self.contexts.output(1) + offset),
                );
            }
            device.input.put32(4, 2);
            let dw1 = device.input.get32(ep_at + 4);
            device
                .input
                .put32(ep_at + 4, (dw1 & 0xffff) | ((actual as u32) << 16));
            self.command(Trb::new(13, device.input.phys, 0, (slot as u32) << 24))?;
            device.packet = actual;
        }
        let desc = self.descriptor(device, 1, 0, 18)?;
        if desc.len() != 18 || desc[0] != 18 || desc[1] != 1 || desc[17] == 0 {
            return Err("invalid device descriptor");
        }
        log::info!("[xhci] port {port}: path={} USB {}.{:02x} speed={} bit/s id={} slot={} address={} class={:02x}/{:02x}/{:02x} EP0={} configurations={}",
            device.path, protocol.major, protocol.minor, speed, speed_id, slot, device.output.get32(self.contexts.output(0) + 12) & 255,
            desc[4], desc[5], desc[6], device.packet, desc[17]);
        // xHCI §6.2.2, Slot Context DW3, USB Device Address.
        let address = device.output.get32(self.contexts.output(0) + 12) as u8;
        if !(1..=127).contains(&address) { return Err("invalid USB address"); }
        device.address = address;
        let mut info = UsbDevice::new(address, device.path, device.parent, speed);
        info.raw = desc;
        for index in 0..info.raw[17].min(CONFIGURATIONS) {
            let header = self.descriptor(device, 2, index, 9)?;
            if header.len() != 9 || header[0] != 9 || header[1] != 2 {
                return Err("invalid configuration header");
            }
            let total = u16::from_le_bytes([header[2], header[3]]);
            if total < 9 {
                return Err("configuration shorter than its header");
            }
            let config = self.descriptor(device, 2, index, total)?;
            if config.len() != total as usize || config[..9] != header {
                return Err("configuration length/header changed");
            }
            self.report_configuration(port, &config)?;
            info.raw.try_reserve(config.len()).map_err(|_| "USB configuration inventory")?;
            info.raw.extend_from_slice(&config);
            if crate::drivers::hid_boot::interface::prefer_configuration(&device.config, &config) {
                device.config = config;
            }
        }
        // USB 2.0 §9.6.7: string descriptor index 0 lists supported LANGIDs.
        // Optional strings cannot veto an otherwise usable device. Only a full memory ends the attach.
        if info.raw[14..17].iter().any(|&id| id != 0) {
            if let Some(langs) = self.string_bytes(device, 0, 0)? {
                let lang = u16::from_le_bytes([langs[2], langs[3]]);
                for (s, &id) in info.strings.iter_mut().zip(&info.raw[14..17]) {
                    if id != 0 {
                        if let Some(bytes) = self.string_bytes(device, id, lang)? {
                            *s = decode(&bytes).map_err(|_| NO_ROOM)?.unwrap_or_default();
                        }
                    }
                }
            }
        }
        device.inventory = Some(info);
        Ok(())
    }

    /// A string as the device gives it, None if it gives no good one, and an error only without memory.
    fn string_bytes(&mut self, device: &mut Device, index: u8, lang: u16) -> Result<Option<Vec<u8>>, &'static str> {
        // GET_DESCRIPTOR, device-to-host standard request, STRING type 3.
        let setup = |len| spec::setup(0x80, 6, 0x0300 | u16::from(index), lang, len);
        let mut read = |len| {
            let began = now();
            let bytes = self.read_descriptor(device, &setup, len, len);
            self.others(began);
            match bytes {
                Err(NO_ROOM) => Err(NO_ROOM),
                bytes => Ok(bytes.ok()),
            }
        };
        let Some(header) = read(2)? else { return Ok(None) };
        let len = u16::from(header[0]);
        if header[1] != 3 || len < 4 || len % 2 != 0 { return Ok(None); }
        Ok(read(len)?.filter(|bytes| bytes[..2] == header))
    }

    /// Tell the inventory and the programs' side of the device, once all is there that they
    /// need. After an error neither of them knows it.
    fn publish_device(&mut self, index: usize) -> Result<(), &'static str> {
        let d = &mut self.devices[index];
        let Some(mut info) = d.inventory.take() else { return Ok(()) };
        info.drivers.try_reserve_exact(2 + d.pointers.len()).map_err(|_| NO_ROOM)?;
        info.drivers.extend(d.keyboard.as_ref().map(|keyboard| (keyboard.interface, "keyboard")));
        info.drivers.extend(d.pointers.iter().filter_map(pointer::Pipe::driver));
        info.drivers.extend(d.hub.as_ref().map(|hub| (hub.pipe.endpoint.interface, "hub")));
        let snapshot = Arc::try_new(info).map_err(|_| NO_ROOM)?;
        let desk = usbfs::prepare(snapshot.clone()).map_err(|_| NO_ROOM)?;
        USB.lock()[d.address as usize] = Some(snapshot);
        usbfs::plug(&desk);
        d.programs.desk = Some(desk);
        Ok(())
    }

    fn descriptor(
        &mut self,
        device: &mut Device,
        kind: u8,
        index: u8,
        len: u16,
    ) -> Result<Vec<u8>, &'static str> {
        // Fault-test only: the device descriptor is 18 bytes. Requesting 19
        // produces a real Short Packet; the resend asks for 18 again.
        #[cfg(feature = "xhci_fault_inject")]
        let first = if self.fault.short_descriptor(device.port, kind, len) { len + 1 } else { len };
        #[cfg(not(feature = "xhci_fault_inject"))]
        let first = len;
        let began = now();
        let read = self.read_descriptor(
            device,
            &|len| spec::get_descriptor(kind, index, len).parameter,
            len,
            first,
        );
        self.others(began);
        read
    }
    /// A control IN transfer of `len` bytes, which fails with `REFUSED` when the device
    /// answers with a STALL; the first attempt asks for
    /// `first` (fault-test kernels make it one longer). `setup` gives the
    /// setup packet for a length.
    fn read_descriptor(
        &mut self,
        device: &mut Device,
        setup: &dyn Fn(u16) -> u64,
        len: u16,
        first: u16,
    ) -> Result<Vec<u8>, &'static str> {
        let mut descriptor = Vec::new();
        descriptor.try_reserve_exact(len as usize).map_err(|_| NO_ROOM)?;
        descriptor.resize(len as usize, 0);
        let attempt = core::cell::Cell::new(first);
        let request = setup(len);
        let event = self.ep0_transfer(device, request, &|device: &mut Device| {
            // Each Data Stage TRB is contained in a 64 KiB boundary (4.11.2.2).
            // The DMA allocation need not itself be 64 KiB aligned, so split there.
            let len = attempt.replace(len);
            let mut pointers = Vec::new();
            // A 16-bit transfer spans at most two 64 KiB data fragments.
            pointers.try_reserve_exact(4).map_err(|_| NO_ROOM)?;
            pointers.push(device.ep0.push(Trb::new(2, setup(len), 8, (1 << 6) | (3 << 16))));
            let mut offset = 0usize;
            while offset < len as usize {
                let phys = device.data.phys + offset as u64;
                let count = (len as usize - offset).min(65536 - (phys as usize & 65535));
                let remaining = len as usize - offset - count;
                let packets = remaining.div_ceil(device.packet as usize).min(31) as u32;
                // First is Data Stage; following fragments are Normal TRBs (4.11.2.2).
                let kind = if offset == 0 { 3 } else { 1 };
                // ISP reports a short packet at its Data/Normal TRB. Reject it
                // rather than parsing unwritten bytes from an earlier descriptor.
                let flags = (1 << 2)
                    | (if remaining != 0 { 1 << 4 } else { 0 })
                    | if offset == 0 { 1 << 16 } else { 0 };
                pointers.push(device.ep0.push(Trb::new(
                    kind,
                    phys,
                    count as u32 | (packets << 17),
                    flags,
                )));
                offset += count;
            }
            pointers.push(device.ep0.push(Trb::new(4, 0, 0, 1 << 5))); // OUT status + IOC
            Ok(pointers)
        })?;
        if event.code() != 1 {
            log::error!(
                "[xhci] slot {}: GET_DESCRIPTOR completion code={}",
                device.slot,
                event.code()
            );
            return Err(if event.code() == 6 { REFUSED } else { "command/transfer completion failed" });
        }
        if event.status & 0x00ff_ffff != 0 {
            return Err("EP0 transfer identity or length mismatch");
        }
        device.data.read(0, &mut descriptor);
        Ok(descriptor)
    }
    /// One control transfer on EP0, its TDs queued by `queue` (which returns
    /// their TRB addresses), for the setup packet `request`. A transfer that
    /// halts EP0 or reads short is sent again (`spec::ep0_next`); the
    /// completion returned is the last attempt's.
    fn ep0_transfer(
        &mut self,
        device: &mut Device,
        request: u64,
        queue: &dyn Fn(&mut Device) -> Result<Vec<u64>, &'static str>,
    ) -> Result<Trb, &'static str> {
        if self.is_late() {
            return Err("its time is up");
        }
        recovery::transfer(&mut Ep0 { controller: self, device, request, queue })
    }
    /// 4.6.8: Reset Endpoint, then a Set TR Dequeue Pointer onto the next
    /// Setup TD, past the halted TD's remaining stages.
    fn recover_ep0(&mut self, device: &Device) -> Result<(), &'static str> {
        self.reset_endpoint(device.slot, 1)?;
        let address = device.output.get32(self.contexts.output(0) + 12) as u8;
        self.clear_translator(device.tt, address, 1);
        self.set_dequeue(device.slot, 1, device.ep0.enqueue())
    }
    /// Take back the TDs of a request that the device has not answered:
    /// Stop Endpoint (4.6.9), then a Set TR Dequeue Pointer past them (4.6.10).
    fn cancel_ep0(&mut self, device: &Device) -> Result<(), &'static str> {
        let slot = device.slot;
        match self.command_code(spec::stop_endpoint(slot, 1))? {
            1 => {}
            // Not running, for the request ended just now. An error halts the
            // endpoint (Endpoint Context, EP State 2; 6.2.3).
            19 if device.output.get32(self.contexts.output(1)) & 7 == 2 => self.reset_endpoint(slot, 1)?,
            19 => {}
            code => {
                log::error!("[usb] slot {slot}: Stop Endpoint 1 code={code}");
                return Err("Stop Endpoint refused");
            }
        }
        // Its late or Stopped completion is nobody's.
        self.completions.retain(|e| !(e.kind() == 32 && e.slot() == slot && (e.control >> 16) & 31 == 1));
        self.set_dequeue(slot, 1, device.ep0.enqueue())
    }
    /// Reset Endpoint with TSP 0, for a halted endpoint (4.6.8).
    fn reset_endpoint(&mut self, slot: u8, dci: u8) -> Result<(), &'static str> {
        let code = self.command_code(spec::reset_endpoint(slot, dci))?;
        if code != 1 {
            log::error!("[usb] slot {slot}: Reset Endpoint {dci} code={code}");
            return Err("Reset Endpoint failed");
        }
        Ok(())
    }
    /// Point a stopped endpoint's dequeue at `next`, a ring's next free TRB (4.6.10).
    fn set_dequeue(&mut self, slot: u8, dci: u8, next: (u64, bool)) -> Result<(), &'static str> {
        self.command(spec::set_dequeue(slot, dci, next.0, next.1))?;
        Ok(())
    }
    fn report_configuration(&self, port: u8, config: &[u8]) -> Result<(), &'static str> {
        let mut offset = 0;
        while offset < config.len() {
            if offset + 2 > config.len() {
                return Err("truncated descriptor header");
            }
            let len = config[offset] as usize;
            if len < 2 || offset + len > config.len() {
                return Err("invalid descriptor boundary");
            }
            if config[offset + 1] == 4 {
                if len < 9 {
                    return Err("short interface descriptor");
                }
                log::info!("[xhci] port {port}: configuration={} interface={} alternate={} class={:02x}/{:02x}/{:02x} endpoints={}",
                    config[5], config[offset+2], config[offset+3], config[offset+5], config[offset+6], config[offset+7], config[offset+4]);
            }
            offset += len;
        }
        Ok(())
    }
}

/// Hardware operations used by the host-tested EP0 orchestration.
struct Ep0<'a> {
    controller: &'a mut Controller,
    device: &'a mut Device,
    request: u64,
    queue: &'a dyn Fn(&mut Device) -> Result<Vec<u64>, &'static str>,
}
impl recovery::Control for Ep0<'_> {
    fn slot(&self) -> u8 { self.device.slot }
    fn submit(&mut self) -> Result<Vec<u64>, &'static str> {
        let pointers = (self.queue)(self.device)?;
        self.controller.ring_doorbell(self.device.slot, 1);
        Ok(pointers)
    }
    fn wait(&mut self, pointers: &[u64]) -> Result<Trb, &'static str> {
        self.controller.event_any(pointers, 32)
    }
    fn recover(&mut self) -> Result<(), &'static str> {
        self.controller.recover_ep0(self.device)
    }
    fn cancel(&mut self) -> Result<(), &'static str> {
        log::warn!("[usb] slot {}: EP0 request {:#018x} not answered; taking it back", self.device.slot, self.request);
        self.controller.cancel_ep0(self.device)
    }
    fn retry(&mut self, event: Trb, attempt: u32, after_ns: u64) {
        self.device.ep0_retries += 1;
        log::warn!(
            "[usb] slot {}: EP0 request {:#018x} completed with code={} on attempt {attempt}; sending it again",
            self.device.slot, self.request, event.code()
        );
        // An error of the controller comes again with the next wait.
        let _ = self.controller.pause(after_ns);
    }
}
