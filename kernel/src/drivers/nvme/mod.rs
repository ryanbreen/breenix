//! NVMe (NVM Express) storage driver for x86-64.
//!
//! One controller per PCI function (class 01, subclass 08, prog-if 02). Each
//! controller is reset, given an admin queue pair, identified, and given one
//! I/O queue pair. The first active namespace becomes a block device in its
//! validated 512-byte or 4 KiB format.
//!
//! # Commands
//!
//! Admin commands (Identify, Set Features, Create I/O CQ/SQ) run during
//! `init()`, before interrupts are enabled, and complete by polling the admin
//! completion queue with the controller's interrupt masked (INTMS).
//!
//! I/O commands (Read, Write, Flush) are serialized: one command is in flight
//! per controller, and each moves at most one 4 KiB page through a single
//! PRP entry, so no PRP lists are needed.
//!
//! # Completion
//!
//! When firmware routed the function's INTx pin to IRQ 10 or 11 (the lines
//! the x86 IRQ handlers dispatch), the I/O completion queue is created with
//! interrupts enabled and the submitter sleeps on a `Completion` that the IRQ
//! handler signals. With no scheduler thread and interrupts masked (early
//! boot), or when the pin is routed anywhere else, the submitter polls the
//! completion queue instead; a scheduler thread polls briefly and then sleeps
//! between polls, so the CPU keeps taking interrupts. Every
//! consumer of the I/O completion queue goes through `drain_io_cq()`, which
//! always consumes new entries and rings the head doorbell so a level-triggered
//! INTx line is deasserted.
//!
//! Every wait is bounded by an elapsed-time deadline on the TSC monotonic
//! clock, which `kernel_main` calibrates before drivers are initialized.

use super::block_wait::AdmissionWait;
use crate::block::topology::{About, Bus, Topology};
use crate::drivers::pci::{self, Device as PciDevice};
use crate::task::completion::Completion;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{fence, AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};

mod identify;

/// Largest transfer per command: one memory page, one PRP entry.
const PAGE_SIZE: usize = 4096;

/// PCI class code for an NVM Express controller.
const PCI_SUBCLASS_NVM: u8 = 0x08;
const PCI_PROG_IF_NVME: u8 = 0x02;

/// Queue depths. Both queues fit in one page:
/// SQ entries are 64 bytes, CQ entries 16 bytes.
///
/// `init` sends one admin command at a time, so any depth from 2 on would do
/// (NVMe 1.4, 3.1.8). It is not above the I/O depth, so it excludes no controller.
const ADMIN_QUEUE_DEPTH: u16 = 16;
const IO_QUEUE_DEPTH: u16 = 32;
const IO_QUEUE_ID: u16 = 1;

const IO_COMPLETION_TIMEOUT_NS: u64 = 5_000_000_000;
const EARLY_IO_COMPLETION_TIMEOUT_NS: u64 = 100_000_000_000;
/// `init` sends only Identify, Set Features, and queue creation. None of them
/// waits for the medium, so they get the bound of one I/O command.
const ADMIN_COMMAND_TIMEOUT_NS: u64 = IO_COMPLETION_TIMEOUT_NS;
/// CAP.TO is in units of 500 milliseconds.
const READY_TIMEOUT_UNIT_NS: u64 = 500_000_000;
/// A polled command is busy-polled this long before a scheduler thread
/// starts sleeping between polls.
const POLL_SPIN_NS: u64 = 100_000;
/// Sleep between polls of a slow polled command (rounded up to a tick).
const POLL_SLEEP_NS: u64 = 1_000_000;

const NO_STATUS: u32 = u32::MAX;

/// Maximum controllers the driver attaches.
const MAX_CONTROLLERS: usize = 8;

/// Controller register offsets (NVMe 1.4, section 3.1).
mod reg {
    pub const CAP: usize = 0x00;
    pub const VS: usize = 0x08;
    pub const INTMS: usize = 0x0C;
    pub const INTMC: usize = 0x10;
    pub const CC: usize = 0x14;
    pub const CSTS: usize = 0x1C;
    pub const AQA: usize = 0x24;
    pub const ASQ: usize = 0x28;
    pub const ACQ: usize = 0x30;
    pub const DOORBELL_BASE: usize = 0x1000;
}

/// Controller Configuration fields.
mod cc {
    pub const EN: u32 = 1 << 0;
    /// I/O submission queue entry size: 2^6 = 64 bytes.
    pub const IOSQES_64: u32 = 6 << 16;
    /// I/O completion queue entry size: 2^4 = 16 bytes.
    pub const IOCQES_16: u32 = 4 << 20;
}

/// Controller Status fields.
mod csts {
    pub const RDY: u32 = 1 << 0;
    pub const CFS: u32 = 1 << 1;
}

/// Admin command opcodes.
mod admin_op {
    pub const CREATE_IO_SQ: u8 = 0x01;
    pub const CREATE_IO_CQ: u8 = 0x05;
    pub const IDENTIFY: u8 = 0x06;
    pub const SET_FEATURES: u8 = 0x09;
}

/// NVM command set opcodes.
mod io_op {
    pub const FLUSH: u8 = 0x00;
    pub const WRITE: u8 = 0x01;
    pub const READ: u8 = 0x02;
}

/// Identify CNS values.
mod cns {
    pub const NAMESPACE: u32 = 0x00;
    pub const CONTROLLER: u32 = 0x01;
    pub const ACTIVE_NAMESPACES: u32 = 0x02;
}

const FEATURE_NUMBER_OF_QUEUES: u32 = 0x07;

/// One physically contiguous, zeroed page reachable through the physical
/// memory map. x86 DMA is cache-coherent, so the cacheable mapping is used.
#[derive(Clone, Copy)]
struct DmaPage {
    phys: u64,
    virt: u64,
}

impl DmaPage {
    fn allocate() -> Result<Self, &'static str> {
        // NVMe 1.4, 3.1 and 4.3: ASQ, ACQ and PRP entries are 64-bit
        // physical addresses, so the page may be anywhere.
        let page = crate::memory::dma::alloc(PAGE_SIZE, crate::memory::dma::Limit::Any)
            .ok_or("NVMe: out of DMA frames")?;
        let phys = page.bus();
        let (virt, _) = page.leak();
        Ok(Self { phys, virt: virt as u64 })
    }

    fn read_u32(&self, offset: usize) -> u32 {
        unsafe { core::ptr::read_volatile((self.virt as usize + offset) as *const u32) }
    }

    fn read_u8(&self, offset: usize) -> u8 {
        unsafe { core::ptr::read_volatile((self.virt as usize + offset) as *const u8) }
    }
}

/// A 64-byte submission queue entry.
#[derive(Clone, Copy, Default)]
struct Command {
    opcode: u8,
    cid: u16,
    nsid: u32,
    prp1: u64,
    cdw10: u32,
    cdw11: u32,
    cdw12: u32,
}

impl Command {
    fn write_to(&self, slot: u64) {
        let dwords: [u32; 16] = [
            self.opcode as u32 | ((self.cid as u32) << 16),
            self.nsid,
            0,
            0,
            0,
            0,
            self.prp1 as u32,
            (self.prp1 >> 32) as u32,
            0,
            0,
            self.cdw10,
            self.cdw11,
            self.cdw12,
            0,
            0,
            0,
        ];
        let base = slot as *mut u32;
        for (i, dword) in dwords.iter().enumerate() {
            unsafe { core::ptr::write_volatile(base.add(i), *dword) };
        }
    }
}

/// Status field of a completion entry (DW3 bits 31:17), zero on success.
fn completion_status(dw3: u32) -> u32 {
    (dw3 >> 17) & 0x7FFF
}

/// Nanoseconds on the TSC monotonic clock.
fn now_ns() -> u64 {
    let (secs, nanos) = crate::time::get_monotonic_time_ns();
    secs * 1_000_000_000 + nanos
}

/// Bound on an I/O command: longer before the scheduler runs, where early
/// boot under emulation is slow and nothing else needs the CPU.
fn io_timeout_ns() -> u64 {
    if crate::task::scheduler::current_thread_id().is_some() {
        IO_COMPLETION_TIMEOUT_NS
    } else {
        EARLY_IO_COMPLETION_TIMEOUT_NS
    }
}

/// Serializes the controller's single in-flight I/O command and its shared
/// data page. A command abandoned on timeout leaves the gate held and the
/// controller wedged, since the device may still DMA into the page.
struct RequestGate {
    locked: AtomicBool,
    wedged: AtomicBool,
    waiters: crate::task::waitqueue::WaitQueue,
    write_waiters: AdmissionWait,
}

struct RequestGuard<'a> {
    gate: &'a RequestGate,
    release_on_drop: bool,
    /// The admitted caller's context: it sleeps for its command, or polls it
    /// in early boot.
    io: crate::task::park::IoContext,
}

impl RequestGate {
    const fn new() -> Self {
        Self {
            locked: AtomicBool::new(false),
            wedged: AtomicBool::new(false),
            waiters: crate::task::waitqueue::WaitQueue::new(),
            write_waiters: AdmissionWait::new(),
        }
    }

    fn lock(&self, write: bool) -> Result<RequestGuard<'_>, &'static str> {
        use crate::task::park::{self, IoContext, WaitEnd, WaitMode};
        let io = park::io_context().map_err(|_| "NVMe command from a context that may not sleep")?;
        loop {
            if self.wedged.load(Ordering::Acquire) {
                return Err("NVMe controller wedged after an abandoned command");
            }
            if self
                .locked
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Ok(RequestGuard {
                    gate: self,
                    release_on_drop: true,
                    io,
                });
            }
            // The block I/O caller rule (design §6): a context that may park
            // waits its turn; early boot, the only thread, does not wait; any
            // other context was refused with a receipt above.
            if io != IoContext::Sleepable {
                return Err("NVMe command already in progress");
            }
            let ready = || !self.locked.load(Ordering::Acquire) || self.wedged.load(Ordering::Acquire);
            if write {
                if !self.write_waiters.wait(None, ready) {
                    return Err(crate::block::read_failure::KILLED_ERROR);
                }
                continue;
            }
            match park::wait(
                &self.waiters,
                ready,
                None,
                WaitMode::Uninterruptible,
            ) {
                Ok(WaitEnd::NoMemory) => return Err("NVMe command already in progress"),
                Ok(WaitEnd::Killed) => return Err(crate::block::read_failure::KILLED_ERROR),
                Ok(_) => {}
                Err(_) => return Err("NVMe command from a context that may not sleep"),
            }
        }
    }
}

impl RequestGuard<'_> {
    fn wedge(mut self) {
        self.release_on_drop = false;
        self.gate.wedged.store(true, Ordering::Release);
        self.gate.write_waiters.wake_all();
        self.gate.waiters.notify_all();
    }
}

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        if self.release_on_drop {
            self.gate.locked.store(false, Ordering::Release);
            self.gate.write_waiters.wake_one();
            self.gate.waiters.notify_one();
        }
    }
}

/// An attached NVMe controller and its namespace.
pub struct NvmeController {
    /// Virtual address of BAR0.
    regs: usize,
    /// Distance between doorbell registers, in bytes.
    doorbell_stride: usize,
    bus: u8,
    device: u8,
    function: u8,

    io_sq: DmaPage,
    io_cq: DmaPage,
    data: DmaPage,
    /// Next free submission slot; written only by the gate holder.
    sq_tail: AtomicU16,
    /// Next completion slot to inspect and its expected phase tag; written
    /// only by the holder of `cq_claim`.
    cq_head: AtomicU16,
    cq_phase: AtomicBool,
    cq_claim: AtomicBool,

    /// Whether the I/O completion queue raises INTx on IRQ 10 or 11.
    irq_driven: bool,

    nsid: u32,
    /// Size and address unit of the active namespace.
    namespace: identify::Namespace,
    /// The serial and the model number, bytes 4 to 23 and 24 to 63 of Identify
    /// Controller (Figure 275 of NVMe Base 2.0c).
    about: About,
    /// Whether the controller has a volatile write cache to flush.
    volatile_write_cache: bool,

    request_gate: RequestGate,
    completion: Completion,
    next_token: AtomicU32,
    /// Token of the command in flight; 0 when none is armed.
    pending_token: AtomicU32,
    /// Command identifier the in-flight command was submitted with.
    pending_cid: AtomicU32,
    /// Status of the in-flight command once its completion was consumed.
    completed_status: AtomicU32,
    ops_completed: AtomicU64,
}

/// Polled admin queue pair, used only while the controller is initialized.
struct AdminQueue {
    sq: DmaPage,
    cq: DmaPage,
    sq_tail: u16,
    cq_head: u16,
    cq_phase: bool,
    next_cid: u16,
}

impl NvmeController {
    fn read32(&self, offset: usize) -> u32 {
        unsafe { core::ptr::read_volatile((self.regs + offset) as *const u32) }
    }

    fn write32(&self, offset: usize, value: u32) {
        unsafe { core::ptr::write_volatile((self.regs + offset) as *mut u32, value) }
    }

    fn sq_doorbell(&self, qid: u16) -> usize {
        reg::DOORBELL_BASE + (2 * qid as usize) * self.doorbell_stride
    }

    fn cq_doorbell(&self, qid: u16) -> usize {
        reg::DOORBELL_BASE + (2 * qid as usize + 1) * self.doorbell_stride
    }

    /// Namespace size in its active LBA format.
    pub fn capacity(&self) -> u64 {
        self.namespace.sectors
    }

    pub fn logical_bytes(&self) -> usize {
        self.namespace.logical_bytes
    }

    pub fn topology(&self) -> Topology {
        let block = self.namespace.logical_bytes as u32;
        let (least, best) = self.namespace.writes.unwrap_or((1, 0));
        Topology { least: block.saturating_mul(least), best: block.saturating_mul(best), ..Topology::plain(block) }
    }

    pub fn about(&self) -> About {
        self.about
    }

    /// This path accepts CAP.MPSMIN=0 and uses one 4 KiB data page per command.
    /// A nonzero MDTS permits at least two minimum pages (NVMe Base 2.0).
    pub fn blocks_per_command(&self) -> usize {
        PAGE_SIZE / self.logical_bytes()
    }

    /// Reset, configure and identify one controller.
    fn new(pci_dev: &PciDevice) -> Result<Self, &'static str> {
        let bar = pci_dev.bars[0];
        if !bar.is_valid() || bar.is_io {
            return Err("BAR0 is not a memory BAR");
        }

        pci_dev.enable_memory_space();
        pci_dev.enable_bus_master();
        // The controller signals only through INTx here: firmware's MSI or
        // MSI-X setup, if any, is turned off so the pin is the one vector.
        if let Some(cap) = pci_dev.find_msix_capability() {
            pci_dev.disable_msix(cap);
        }
        pci_dev.disable_msi();

        let regs = crate::memory::map_mmio(bar.address, bar.size as usize)?;

        let irq_driven = matches!(pci_dev.interrupt_line, 10 | 11) && pci_dev.interrupt_pin != 0;
        if irq_driven {
            pci_dev.enable_intx();
        } else {
            pci_dev.disable_intx();
        }

        let mut ctrl = NvmeController {
            regs,
            doorbell_stride: 4,
            bus: pci_dev.bus,
            device: pci_dev.device,
            function: pci_dev.function,
            io_sq: DmaPage::allocate()?,
            io_cq: DmaPage::allocate()?,
            data: DmaPage::allocate()?,
            sq_tail: AtomicU16::new(0),
            cq_head: AtomicU16::new(0),
            cq_phase: AtomicBool::new(true),
            cq_claim: AtomicBool::new(false),
            irq_driven,
            nsid: 0,
            namespace: identify::Namespace { sectors: 0, logical_bytes: 512, writes: None },
            about: About::new(Bus::Nvme, None, b"", b"", b""),
            volatile_write_cache: false,
            request_gate: RequestGate::new(),
            completion: Completion::new(),
            next_token: AtomicU32::new(0),
            pending_token: AtomicU32::new(0),
            pending_cid: AtomicU32::new(0),
            completed_status: AtomicU32::new(NO_STATUS),
            ops_completed: AtomicU64::new(0),
        };

        let cap = ctrl.read32(reg::CAP) as u64 | ((ctrl.read32(reg::CAP + 4) as u64) << 32);
        let version = ctrl.read32(reg::VS);
        // CAP.MQES is zero-based: 0xFFFF means 65,536 entries.
        let max_queue_entries = (cap & 0xFFFF) as u32 + 1;
        let timeout_units = ((cap >> 24) & 0xFF) + 1;
        let doorbell_stride_shift = ((cap >> 32) & 0xF) as usize;
        let mps_min = (cap >> 48) & 0xF;
        let nvm_command_set = (cap >> 37) & 0x1 != 0;
        if mps_min != 0 {
            return Err("controller does not support 4 KiB memory pages");
        }
        if !nvm_command_set {
            return Err("controller does not support the NVM command set");
        }
        if max_queue_entries < ADMIN_QUEUE_DEPTH.max(IO_QUEUE_DEPTH) as u32 {
            return Err("controller queues are too small");
        }
        ctrl.doorbell_stride = 4 << doorbell_stride_shift;
        let ready_timeout_ns = timeout_units * READY_TIMEOUT_UNIT_NS;

        log::info!(
            "NVMe {:02x}:{:02x}.{}: version {}.{}, max queue entries {}, IRQ {} ({})",
            ctrl.bus,
            ctrl.device,
            ctrl.function,
            version >> 16,
            (version >> 8) & 0xFF,
            max_queue_entries,
            pci_dev.interrupt_line,
            if irq_driven { "INTx" } else { "polled" }
        );

        // Firmware may have left the controller enabled with its own queues.
        if ctrl.read32(reg::CC) & cc::EN != 0 {
            ctrl.write32(reg::CC, ctrl.read32(reg::CC) & !cc::EN);
        }
        ctrl.wait_ready(false, ready_timeout_ns)?;

        // Mask the pin while the admin queue is in use; it is polled.
        ctrl.write32(reg::INTMS, 1);

        let mut admin = AdminQueue {
            sq: DmaPage::allocate()?,
            cq: DmaPage::allocate()?,
            sq_tail: 0,
            cq_head: 0,
            cq_phase: true,
            next_cid: 1,
        };
        let depth = (ADMIN_QUEUE_DEPTH - 1) as u32;
        ctrl.write32(reg::AQA, (depth << 16) | depth);
        ctrl.write32(reg::ASQ, admin.sq.phys as u32);
        ctrl.write32(reg::ASQ + 4, (admin.sq.phys >> 32) as u32);
        ctrl.write32(reg::ACQ, admin.cq.phys as u32);
        ctrl.write32(reg::ACQ + 4, (admin.cq.phys >> 32) as u32);
        ctrl.write32(reg::CC, cc::EN | cc::IOSQES_64 | cc::IOCQES_16);
        ctrl.wait_ready(true, ready_timeout_ns)?;

        // The data page is idle until the I/O queues exist; Identify uses it.
        let identify = ctrl.data;

        // Identify Controller: volatile write cache (byte 525, bit 0).
        ctrl.admin_command(
            &mut admin,
            Command {
                opcode: admin_op::IDENTIFY,
                prp1: identify.phys,
                cdw10: cns::CONTROLLER,
                ..Command::default()
            },
        )?;
        ctrl.volatile_write_cache = identify.read_u8(525) & 0x1 != 0;
        let model: [u8; 40] = core::array::from_fn(|at| identify.read_u8(24 + at));
        let serial: [u8; 20] = core::array::from_fn(|at| identify.read_u8(4 + at));
        ctrl.about = About::new(Bus::Nvme, Some(false), b"", &model, &serial);

        // The first active namespace becomes the block device.
        ctrl.admin_command(
            &mut admin,
            Command {
                opcode: admin_op::IDENTIFY,
                prp1: identify.phys,
                cdw10: cns::ACTIVE_NAMESPACES,
                ..Command::default()
            },
        )?;
        let nsid = identify.read_u32(0);
        if nsid == 0 {
            return Err("controller has no active namespace");
        }

        ctrl.admin_command(
            &mut admin,
            Command {
                opcode: admin_op::IDENTIFY,
                nsid,
                prp1: identify.phys,
                cdw10: cns::NAMESPACE,
                ..Command::default()
            },
        )?;
        // Successful admin completion releases the Identify buffer to the CPU.
        let data = unsafe { &*(identify.virt as *const [u8; PAGE_SIZE]) };
        ctrl.namespace = identify::parse_namespace(data)?;
        ctrl.nsid = nsid;

        // One I/O submission queue and one I/O completion queue.
        ctrl.admin_command(
            &mut admin,
            Command {
                opcode: admin_op::SET_FEATURES,
                cdw10: FEATURE_NUMBER_OF_QUEUES,
                cdw11: 0,
                ..Command::default()
            },
        )?;

        let io_depth = (IO_QUEUE_DEPTH - 1) as u32;
        // Physically contiguous; interrupts enabled on vector 0 when the pin
        // is dispatched.
        let cq_flags = 0x1 | if irq_driven { 0x2 } else { 0 };
        ctrl.admin_command(
            &mut admin,
            Command {
                opcode: admin_op::CREATE_IO_CQ,
                prp1: ctrl.io_cq.phys,
                cdw10: (io_depth << 16) | IO_QUEUE_ID as u32,
                cdw11: cq_flags,
                ..Command::default()
            },
        )?;
        ctrl.admin_command(
            &mut admin,
            Command {
                opcode: admin_op::CREATE_IO_SQ,
                prp1: ctrl.io_sq.phys,
                cdw10: (io_depth << 16) | IO_QUEUE_ID as u32,
                cdw11: ((IO_QUEUE_ID as u32) << 16) | 0x1,
                ..Command::default()
            },
        )?;

        if irq_driven {
            ctrl.write32(reg::INTMC, 1);
        }

        log::info!(
            "NVMe {:02x}:{:02x}.{}: namespace {} has {} sectors ({} MB), write cache {}",
            ctrl.bus,
            ctrl.device,
            ctrl.function,
            ctrl.nsid,
            ctrl.capacity(),
            ctrl.capacity() * ctrl.logical_bytes() as u64 / (1024 * 1024),
            if ctrl.volatile_write_cache {
                "present"
            } else {
                "absent"
            }
        );

        Ok(ctrl)
    }

    /// Wait for CSTS.RDY to reach `ready`. A reset (`ready == false`) clears
    /// a fatal status, so CFS is judged only once the reset has finished.
    fn wait_ready(&self, ready: bool, timeout_ns: u64) -> Result<(), &'static str> {
        let deadline = now_ns().saturating_add(timeout_ns);
        loop {
            let status = self.read32(reg::CSTS);
            let fatal = status & csts::CFS != 0;
            if (status & csts::RDY != 0) == ready {
                return if fatal {
                    Err("controller fatal status")
                } else {
                    Ok(())
                };
            }
            if ready && fatal {
                return Err("controller fatal status");
            }
            if now_ns() >= deadline {
                return Err(if ready {
                    "controller did not become ready"
                } else {
                    "controller did not stop"
                });
            }
            core::hint::spin_loop();
        }
    }

    /// Submit one admin command and poll for its completion.
    fn admin_command(&self, admin: &mut AdminQueue, mut cmd: Command) -> Result<(), &'static str> {
        cmd.cid = admin.next_cid;
        admin.next_cid = admin.next_cid.wrapping_add(1).max(1);
        cmd.write_to(admin.sq.virt + admin.sq_tail as u64 * 64);
        admin.sq_tail = (admin.sq_tail + 1) % ADMIN_QUEUE_DEPTH;
        fence(Ordering::SeqCst);
        self.write32(self.sq_doorbell(0), admin.sq_tail as u32);

        let entry = admin.cq.virt as usize + admin.cq_head as usize * 16;
        let deadline = now_ns().saturating_add(ADMIN_COMMAND_TIMEOUT_NS);
        loop {
            let dw3 = unsafe { core::ptr::read_volatile((entry + 12) as *const u32) };
            if ((dw3 >> 16) & 1 != 0) == admin.cq_phase {
                fence(Ordering::SeqCst);
                admin.cq_head += 1;
                if admin.cq_head == ADMIN_QUEUE_DEPTH {
                    admin.cq_head = 0;
                    admin.cq_phase = !admin.cq_phase;
                }
                self.write32(self.cq_doorbell(0), admin.cq_head as u32);
                if dw3 & 0xFFFF != cmd.cid as u32 {
                    return Err("admin completion for an unexpected command");
                }
                if completion_status(dw3) != 0 {
                    log::warn!(
                        "NVMe {:02x}:{:02x}.{}: admin opcode {:#x} failed with status {:#x}",
                        self.bus,
                        self.device,
                        self.function,
                        cmd.opcode,
                        completion_status(dw3)
                    );
                    return Err("admin command failed");
                }
                return Ok(());
            }
            if now_ns() >= deadline {
                return Err("admin command timed out");
            }
            core::hint::spin_loop();
        }
    }

    /// Consume every new I/O completion entry and ring the head doorbell.
    ///
    /// Called from the IRQ handler and from polling submitters; `cq_claim`
    /// keeps one consumer at a time. No logging, no allocation, no locks.
    fn drain_io_cq(&self) {
        if self
            .cq_claim
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return;
        }

        let mut head = self.cq_head.load(Ordering::Relaxed);
        let mut phase = self.cq_phase.load(Ordering::Relaxed);
        let mut consumed = false;
        loop {
            let entry = self.io_cq.virt as usize + head as usize * 16;
            let dw3 = unsafe { core::ptr::read_volatile((entry + 12) as *const u32) };
            if ((dw3 >> 16) & 1 != 0) != phase {
                break;
            }
            fence(Ordering::Acquire);
            consumed = true;
            head += 1;
            if head == IO_QUEUE_DEPTH {
                head = 0;
                phase = !phase;
            }

            let token = self.pending_token.load(Ordering::Acquire);
            if token != 0 && dw3 & 0xFFFF == self.pending_cid.load(Ordering::Acquire) {
                self.completed_status
                    .store(completion_status(dw3), Ordering::Release);
                self.completion.complete(token);
            }
        }

        if consumed {
            self.cq_head.store(head, Ordering::Relaxed);
            self.cq_phase.store(phase, Ordering::Relaxed);
            self.write32(self.cq_doorbell(IO_QUEUE_ID), head as u32);
        }
        self.cq_claim.store(false, Ordering::Release);
    }

    fn next_completion_token(&self) -> u32 {
        loop {
            let token = self
                .next_token
                .fetch_add(1, Ordering::AcqRel)
                .wrapping_add(1);
            if token != 0 {
                return token;
            }
        }
    }

    /// Whether the IRQ handler completes the admitted caller's command
    /// while the caller sleeps (design §6): a context that may park, on a
    /// controller whose completion queue raises INTx. A sleeping caller with
    /// interrupts masked (a syscall) is serviced while it sleeps, as for
    /// VirtIO block. Early boot polls the completion queue instead.
    fn irq_completion_available(&self, io: crate::task::park::IoContext) -> bool {
        self.irq_driven && io == crate::task::park::IoContext::Sleepable
    }

    /// Poll the I/O completion queue for the in-flight command until
    /// `timeout_ns` passes. A sleeping caller busy-polls only for
    /// `POLL_SPIN_NS` and then sleeps between polls: a syscall arrives with
    /// interrupts masked, and polling there for the whole command would keep
    /// the timer and every other interrupt off the CPU. Early boot, the only
    /// thread, spins.
    fn poll_io_completion(&self, token: u32, timeout_ns: u64, io: crate::task::park::IoContext) -> bool {
        let start = now_ns();
        let deadline = start.saturating_add(timeout_ns);
        let can_sleep = io == crate::task::park::IoContext::Sleepable;
        loop {
            self.drain_io_cq();
            if self.completed_status.load(Ordering::Acquire) != NO_STATUS {
                return true;
            }
            let now = now_ns();
            if now >= deadline {
                return false;
            }
            if can_sleep && now - start >= POLL_SPIN_NS {
                // Only this wait's own timeout ends it: no interrupt
                // completes a polled command. Its result is re-read from the
                // queue on the next pass.
                let _ = self
                    .completion
                    .wait_timeout_uninterruptible(token, POLL_SLEEP_NS.min(deadline - now));
            } else {
                core::hint::spin_loop();
            }
        }
    }

    /// Submit one I/O command and wait for it. The caller holds the gate and
    /// has staged any write data in the data page.
    fn execute_io<'a>(
        &'a self,
        guard: RequestGuard<'a>,
        mut cmd: Command,
    ) -> Result<RequestGuard<'a>, &'static str> {
        let token = self.next_completion_token();
        cmd.cid = token as u16;
        self.completion.reset();
        self.completed_status.store(NO_STATUS, Ordering::Release);
        self.pending_cid.store(cmd.cid as u32, Ordering::Release);
        self.pending_token.store(token, Ordering::Release);

        let tail = self.sq_tail.load(Ordering::Relaxed);
        cmd.write_to(self.io_sq.virt + tail as u64 * 64);
        let tail = (tail + 1) % IO_QUEUE_DEPTH;
        self.sq_tail.store(tail, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        self.write32(self.sq_doorbell(IO_QUEUE_ID), tail as u32);

        // The command is already published to the device, so abandoning
        // either wait would leave the data page live for DMA.
        let timeout_ns = io_timeout_ns();
        let completed = if self.irq_completion_available(guard.io) {
            matches!(
                self.completion
                    .wait_timeout_uninterruptible(token, timeout_ns),
                Ok(true)
            )
        } else {
            self.poll_io_completion(token, timeout_ns, guard.io)
        };

        self.pending_token.store(0, Ordering::Release);
        if !completed {
            guard.wedge();
            return Err("NVMe command timed out");
        }
        let status = self.completed_status.swap(NO_STATUS, Ordering::AcqRel);
        if status != 0 {
            return Err("NVMe command failed");
        }
        self.ops_completed.fetch_add(1, Ordering::Relaxed);
        Ok(guard)
    }

    fn check_range(&self, sector: u64, count: usize) -> Result<(), &'static str> {
        if count == 0 || count > self.blocks_per_command() {
            return Err("Invalid sector count");
        }
        let end = sector
            .checked_add(count as u64)
            .ok_or("Sector out of range")?;
        if end > self.capacity() {
            return Err("Sector out of range");
        }
        Ok(())
    }

    /// Read consecutive native LBAs into one data page.
    pub fn read_sectors(&self, sector: u64, buffer: &mut [u8]) -> Result<(), &'static str> {
        if buffer.is_empty() || buffer.len() % self.logical_bytes() != 0 {
            return Err("Buffer size must be a non-zero multiple of the logical block size");
        }
        let count = buffer.len() / self.logical_bytes();
        self.check_range(sector, count)?;

        let guard = self.request_gate.lock(false)?;
        let guard = self.execute_io(
            guard,
            Command {
                opcode: io_op::READ,
                nsid: self.nsid,
                prp1: self.data.phys,
                cdw10: sector as u32,
                cdw11: (sector >> 32) as u32,
                cdw12: (count - 1) as u32,
                ..Command::default()
            },
        )?;
        unsafe {
            core::ptr::copy_nonoverlapping(
                self.data.virt as *const u8,
                buffer.as_mut_ptr(),
                buffer.len(),
            );
        }
        drop(guard);
        Ok(())
    }

    /// Write consecutive native LBAs from one data page.
    pub fn write_sectors(&self, sector: u64, buffer: &[u8]) -> Result<(), &'static str> {
        if buffer.is_empty() || buffer.len() % self.logical_bytes() != 0 {
            return Err("Buffer size must be a non-zero multiple of the logical block size");
        }
        let count = buffer.len() / self.logical_bytes();
        self.check_range(sector, count)?;
        let disk = crate::block::HardwareDisk::Nvme(self as *const Self as usize);
        if !crate::block::hardware_write_allowed(disk, sector, count) {
            return Err("Hardware disks are read-only outside the chosen partitions");
        }

        let guard = self.request_gate.lock(true)?;
        unsafe {
            core::ptr::copy_nonoverlapping(
                buffer.as_ptr(),
                self.data.virt as *mut u8,
                buffer.len(),
            );
        }
        let guard = self.execute_io(
            guard,
            Command {
                opcode: io_op::WRITE,
                nsid: self.nsid,
                prp1: self.data.phys,
                cdw10: sector as u32,
                cdw11: (sector >> 32) as u32,
                cdw12: (count - 1) as u32,
                ..Command::default()
            },
        )?;
        drop(guard);
        Ok(())
    }

    /// Commit the volatile write cache, when the controller has one.
    pub fn flush(&self) -> Result<(), &'static str> {
        if crate::block::hardware_disk_read_only(crate::block::HardwareDisk::Nvme(self as *const Self as usize)) { return Ok(()); }
        if !self.volatile_write_cache {
            return Ok(());
        }
        let guard = self.request_gate.lock(true)?;
        let guard = self.execute_io(
            guard,
            Command {
                opcode: io_op::FLUSH,
                nsid: self.nsid,
                ..Command::default()
            },
        )?;
        drop(guard);
        Ok(())
    }
}

/// Attached controllers in PCI order, published once by `init()` and read
/// without locking by the IRQ handler.
static CONTROLLERS: spin::Once<Vec<Arc<NvmeController>>> = spin::Once::new();

fn is_nvme(dev: &PciDevice) -> bool {
    dev.class == pci::DeviceClass::MassStorage
        && dev.subclass == PCI_SUBCLASS_NVM
        && dev.prog_if == PCI_PROG_IF_NVME
}

/// Attach every NVMe controller on the PCI bus. Returns the number attached.
pub fn init() -> Result<usize, &'static str> {
    if !crate::time::tsc::is_calibrated() {
        CONTROLLERS.call_once(Vec::new);
        return Err("TSC not calibrated; command deadlines cannot be measured");
    }
    let devices = pci::get_devices().unwrap_or_default();
    let candidates = devices.iter().filter(|device| is_nvme(device)).take(MAX_CONTROLLERS);
    let count = candidates.clone().count();
    if count == 0 {
        CONTROLLERS.call_once(Vec::new);
        return Err("No NVMe controllers found");
    }

    let mut attached = Vec::new();
    attached.try_reserve_exact(count).map_err(|_| "no memory for NVMe controllers")?;
    for dev in candidates {
        let mut slot = match Arc::<NvmeController>::try_new_uninit() {
            Ok(slot) => slot,
            // Keep already initialized controllers available to their IRQs.
            Err(_) => {
                log::warn!("NVMe: no memory for another controller");
                break;
            }
        };
        match NvmeController::new(dev) {
            Ok(ctrl) => {
                Arc::get_mut(&mut slot).expect("new NVMe controller slot").write(ctrl);
                // The private slot was initialized above.
                attached.push(unsafe { slot.assume_init() });
                dev.claim("nvme");
            }
            Err(e) => log::warn!(
                "NVMe {:02x}:{:02x}.{}: not attached: {}",
                dev.bus,
                dev.device,
                dev.function,
                e
            ),
        }
    }
    let count = attached.len();
    CONTROLLERS.call_once(|| attached);
    log::info!("NVMe: Driver initialized with {} controller(s)", count);
    crate::drivers::device_class::storage_initialized("nvme", count);
    if count == 0 {
        return Err("No NVMe controller could be attached");
    }
    Ok(count)
}

/// Number of attached controllers.
pub fn controller_count() -> usize {
    CONTROLLERS.get().map_or(0, |list| list.len())
}

/// The controller at `index`, in PCI order.
pub fn controller(index: usize) -> Option<Arc<NvmeController>> {
    CONTROLLERS.get()?.get(index).cloned()
}

/// IRQ 10/11 dispatch: drain every INTx-driven controller's I/O completion
/// queue. No logging, no allocation, no locks.
pub fn handle_interrupt() {
    let Some(list) = CONTROLLERS.get() else {
        return;
    };
    for ctrl in list.iter() {
        if ctrl.irq_driven {
            ctrl.drain_io_cq();
        }
    }
}

/// Read sector 0 of the first controller's namespace.
pub fn test_read() -> Result<(), &'static str> {
    let ctrl = controller(0).ok_or("No NVMe controller attached")?;
    let mut buffer = [0u8; PAGE_SIZE];
    ctrl.read_sectors(0, &mut buffer[..ctrl.logical_bytes()])?;
    log::info!("NVMe test: Read successful!");
    log::info!("  First 16 bytes: {:02x?}", &buffer[..16]);
    Ok(())
}
