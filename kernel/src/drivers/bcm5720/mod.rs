//! Broadcom BCM5720 Gigabit Ethernet, one driver instance per PCI function.
//!
//! Clean-room: written only from Broadcom's "BCM5718 Family Programmer's
//! Reference Guide" (5718-PG107-R, 2013-07-17, which covers the BCM5719 and
//! BCM5720), the PCI Local Bus 3.0 and PCI Express Base specifications, and
//! IEEE 802.3 clauses 22, 28 and 40. No other driver's source, and no trace of
//! one, was read. Section and page references are to the guide.
//!
//! Each of the controller's two ports is its own PCI function with its own
//! DMA engines, MAC and PHY (Section 2, "Overview of Features", p. 53), so a
//! `Port` owns exactly one function's registers, rings and PHY. Each port is an
//! interface of its own (`net::ports`), in the order of the PCI functions, with
//! or without a cable. The first whose PHY reports link at handoff attaches at
//! driver initialization, with interrupts off; the others attach in their
//! network threads, so that no boot waits for them. What fails there is tried a few
//! times more, and then the port is left alone until the machine's next start.
//!
//! No port waits for another: each has its thread, its lock, and its registers. The
//! thread alone uses the PHY, without the lock, since an MDIO transaction takes much
//! longer than a frame and the receive drain, which serves every port, takes the lock.
//!
//! Attaching a function:
//! the guide's "Device Reset Procedure" (Section 7, p. 147), including its
//! bootcode mailbox handshake, then the "Initialization Procedure" (Section 7,
//! pp. 140-147) with one send ring, one standard receive producer ring and one
//! receive return ring in host memory, MSI through the local APIC
//! (`arch_impl::x86_64::msi`), keeping the PHY's negotiated firmware link when
//! operational and restarting autonegotiation otherwise.
//!
//! Frames pass through the common network stack. MSI masks the device and
//! raises NetRx; the bounded bottom half returns receive buffers and rearms
//! interrupts after checking the status block. Each TX slot owns its buffer
//! until the controller's send consumer index retires it.
//!
//! Management coexistence: this driver implements no driver/APE handshake,
//! and never resets or writes APE state. The guide documents the APE register
//! window but supplies no driver/APE handshake protocol. The retained
//! driver/bootcode handshake is the
//! bootcode mailbox at internal memory 0x0b50 around each reset (Section 7,
//! p. 147; Section 10, "Firmware Mailbox", p. 219). The guide does not specify
//! the management processor's own register block (Table 97 gives only its
//! range, 0x10000-0x18fff, p. 271), so the driver does not touch it, and it
//! keeps the EMAC and Mode Control bits that route management traffic as the
//! firmware set them. claim-lint:ok: #1707 coordinator ruling of 2026-10-17;
//! APE access is excluded by this driver's register definitions and reset path.

mod phy;
mod carrier;
mod hold;
mod regs;

use alloc::vec::Vec;
use core::fmt;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, AtomicBool, AtomicU64, AtomicUsize, Ordering};
use spin::{Mutex, Once};

use crate::arch_impl::x86_64::timer;
use crate::drivers::pci::{
    self, pci_read_config_dword, pci_read_config_word, pci_write_config_dword,
    pci_write_config_word, Device,
};
use crate::memory::dma::DmaBuffer;
use crate::net::interface::Link;
use crate::net::{dhcp, dns_probe, mii, ports};
use crate::sync::SleepLock;
use regs::*;

pub const BROADCOM_VENDOR_ID: u16 = 0x14e4;
pub const BCM5720_DEVICE_ID: u16 = 0x165f;

/// The ports this drives, at most. A BCM5720 has two, each a PCI function
/// (Section 2, p. 53).
const MAX_PORTS: usize = crate::net::interface::CARDS;

/// Ring sizes: the smallest the rings take (Section 4, "Ring Control Blocks",
/// p. 72), except the return ring, which must hold at least the producer
/// rings' combined entries (Section 6, "Ring Control Blocks", p. 123) and
/// fills one page.
const SEND_RING_ENTRIES: u32 = 64;
/// The free entries at which who waits for room in the full send ring goes on.
const SEND_ROOM: u32 = 16;
const STD_RING_ENTRIES: u32 = 64;
const RETURN_RING_ENTRIES: u32 = 128;
/// A producer ring is full one entry short of its size (Section 4, "Producer
/// and Consumer Indices", p. 71).
const RX_BUFFERS: usize = STD_RING_ENTRIES as usize - 1;
/// Each receive buffer is its own page, so a buffer cannot cross a 4 GiB boundary
/// (Section 4, "Descriptor Rings", p. 70).
const RX_BUFFER_SIZE: u32 = 1536;
/// 1518 bytes plus an 802.1Q tag.
const RX_MTU_BYTES: u32 = 1522;
const SEND_BD_WORDS: usize = 4;
const RX_BD_WORDS: usize = 8;
const PAGE: usize = 4096;

const PCI_COMMAND: u8 = 0x04;
const PCI_COMMAND_MEMORY: u16 = 1 << 1;
const PCI_COMMAND_BUS_MASTER: u16 = 1 << 2;
const PCI_CAP_POWER_MANAGEMENT: u8 = 0x01;
const PCI_CAP_EXPRESS: u8 = 0x10;

/// The bootcode answers within 1 s from flash and 10 s from SEEPROM
/// (Section 7, "Device Reset Procedure", step 11, p. 147).
const BOOTCODE_TIMEOUT_MS: u64 = 10_000;
const LINK_TIMEOUT_MS: u64 = 15_000;
#[cfg(not(feature = "testing"))]
const CENSUS_TIMEOUT_MS: u64 = 60_000;
/// One port, in the order in which the functions were found.
struct Slot {
    /// Its MAC address, known from driver initialization on.
    mac: Once<[u8; 6]>,
    /// The port, or its function, from driver initialization until its thread
    /// takes it.
    waiting: Mutex<Option<Waiting>>,
    /// The port in service: its link has been up once.
    port: Mutex<Option<Port>>,
    ready: AtomicBool,
    /// Its register window, for its interrupt handler, which takes no lock; 0
    /// until the port's rings are live.
    irq_regs: AtomicUsize,
    /// MSI interrupts it has taken.
    interrupts: AtomicU64,
    /// Whether it receives multicast frames to any group, kept for init
    /// step 73.
    all_multicast: AtomicBool,
    /// Whether it receives the frames for other hosts, kept likewise.
    promiscuous: AtomicBool,
    /// Its function, once its thread has it, for who asks for the PHY.
    function: Once<Function>,
    /// Somebody else than its thread read the PHY's status since the thread looked.
    phy_read: AtomicBool,
}

/// Held for each use of a PHY from when its port's thread has it: a transaction must not
/// begin during another (p. 212).
static MDIO: SleepLock<()> = SleepLock::new(());

enum Waiting {
    Attached(Port),
    Found(Function),
}

impl Waiting {
    /// Nobody will take care of it. A function that has not attached has no memory of
    /// this machine's to write to.
    fn stop(self) {
        if let Self::Attached(port) = self {
            port.stop();
        }
    }
}

static SLOTS: [Slot; MAX_PORTS] = [const {
    Slot {
        mac: Once::new(),
        waiting: Mutex::new(None),
        port: Mutex::new(None),
        ready: AtomicBool::new(false),
        irq_regs: AtomicUsize::new(0),
        interrupts: AtomicU64::new(0),
        all_multicast: AtomicBool::new(false),
        promiscuous: AtomicBool::new(false),
        function: Once::new(),
        phy_read: AtomicBool::new(false),
    }
}; MAX_PORTS];

/// MSI handlers take no argument, so each port slot has its own.
const HANDLERS: [fn(); MAX_PORTS] = [interrupt::<0>, interrupt::<1>, interrupt::<2>, interrupt::<3>];

/// Acknowledge the port's interrupt (Section 11, "ISR Flow", step 1,
/// p. 231): a nonzero interrupt mailbox holds further interrupts until the
/// receive drain has serviced the status block and writes 0 to it.
fn interrupt<const SLOT: usize>() {
    let slot = &SLOTS[SLOT];
    let regs = slot.irq_regs.load(Ordering::Acquire);
    if regs == 0 {
        return;
    }
    // SAFETY: the port's mapped register window, published once it was live.
    unsafe { write_volatile((regs + MBOX_INTERRUPT_0) as *mut u32, 1) };
    slot.interrupts.fetch_add(1, Ordering::Release);
    crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::NetRx);
}

/// Run `f` on the port in service in `slot`.
// The mutex guard is named after the BH guard: Rust 2021 tail temporaries
// otherwise outlive locals, allowing BH exit to dispatch NetRx into this lock.
fn with_port<R>(slot: usize, f: impl FnOnce(&mut Port) -> R) -> Option<R> {
    let slot = SLOTS.get(slot)?;
    let _guard = crate::net::net_lock_guard();
    let mut port = slot.port.lock();
    let done = port.as_mut().map(f);
    done
}

fn now_ms() -> u64 {
    let hz = u128::from(timer::frequency_hz().max(1));
    (u128::from(timer::rdtsc()) * 1000 / hz) as u64
}

/// Spin for at least `us` microseconds of TSC time.
fn delay_us(us: u64) {
    let end = timer::rdtsc() + timer::frequency_hz() * us / 1_000_000;
    while timer::rdtsc() < end {
        core::hint::spin_loop();
    }
}

/// Block the network worker on the scheduler timer, releasing its CPU while it
/// sleeps. Halting as the current thread instead kept the CPU, counted busy and
/// passed over by placement, for up to a whole one-second sleep whenever the
/// switch away was declined; the processes suite's idle-CPU case found no idle
/// processor on the R240 (#1999).
pub(crate) fn sleep_ms(ms: u64) {
    use crate::task::{scheduler, thread::ThreadState};
    let tid = scheduler::current_thread_id().expect("network worker has a scheduler identity");
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    let deadline = seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
        .saturating_add(ms.saturating_mul(1_000_000));
    scheduler::with_current(|sched| sched.block_current_for_timer(deadline));
    scheduler::yield_current();
    while scheduler::thread_state(tid) == Some(ThreadState::BlockedOnTimer) {
        crate::arch_halt_while_blocked();
    }
}

struct Bdf(u8, u8, u8);

impl fmt::Display for Bdf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02x}:{:02x}.{}", self.0, self.1, self.2)
    }
}

/// One zeroed, physically contiguous page reachable through the physical
/// memory map. x86 DMA is cache-coherent, so the cacheable mapping is used.
///
/// Dropping one gives it back, so a controller that has been given its address must
/// have stopped (`hold::Held`).
struct DmaPage {
    phys: u64,
    virt: usize,
    buffer: Option<DmaBuffer>,
}

impl Drop for DmaPage {
    fn drop(&mut self) {
        if let Some(buffer) = self.buffer.take() {
            buffer.free();
        }
    }
}

impl DmaPage {
    fn allocate() -> Result<Self, &'static str> {
        // The controller's host addresses are 64 bits, written as the high
        // and low words of each ring and buffer address (`high`, `low`), so
        // the page may be anywhere.
        let page = crate::memory::dma::alloc(PAGE, crate::memory::dma::Limit::Any).ok_or("out of DMA frames")?;
        Ok(Self { phys: page.bus(), virt: page.virt() as usize, buffer: Some(page) })
    }

    /// `count` pages.
    fn several(count: usize) -> Result<Vec<Self>, &'static str> {
        let mut pages = Vec::new();
        pages.try_reserve_exact(count).map_err(|_| "out of memory")?;
        for _ in 0..count {
            pages.push(Self::allocate()?);
        }
        Ok(pages)
    }

    fn word(&self, index: usize) -> u32 {
        // SAFETY: `index` stays within the page; the controller writes it by DMA.
        unsafe { read_volatile((self.virt as *const u32).add(index)) }
    }

    fn set_word(&self, index: usize, value: u32) {
        // SAFETY: `index` stays within the page, which this driver owns.
        unsafe { write_volatile((self.virt as *mut u32).add(index), value) }
    }

    fn high(&self) -> u32 {
        (self.phys >> 32) as u32
    }

    fn low(&self) -> u32 {
        self.phys as u32
    }
}

/// One PCI function's registers, internal memory window and PHY.
#[derive(Clone)]
struct Function {
    device: Device,
    regs: usize,
    phy: u8,
}

impl Function {
    fn bdf(&self) -> Bdf {
        Bdf(self.device.bus, self.device.device, self.device.function)
    }

    fn read32(&self, offset: usize) -> u32 {
        // SAFETY: an offset within the mapped 64 KiB register window.
        unsafe { read_volatile((self.regs + offset) as *const u32) }
    }

    fn write32(&self, offset: usize, value: u32) {
        // SAFETY: an offset within the mapped 64 KiB register window.
        unsafe { write_volatile((self.regs + offset) as *mut u32, value) }
    }

    fn set_bits(&self, offset: usize, bits: u32) {
        self.write32(offset, self.read32(offset) | bits);
    }

    fn config_read(&self, offset: u8) -> u32 {
        pci_read_config_dword(
            self.device.bus,
            self.device.device,
            self.device.function,
            offset,
        )
    }

    fn config_write(&self, offset: u8, value: u32) {
        pci_write_config_dword(
            self.device.bus,
            self.device.device,
            self.device.function,
            offset,
            value,
        );
    }

    fn command(&self) -> u16 {
        pci_read_config_word(
            self.device.bus,
            self.device.device,
            self.device.function,
            PCI_COMMAND,
        )
    }

    fn set_command(&self, value: u16) {
        pci_write_config_word(
            self.device.bus,
            self.device.device,
            self.device.function,
            PCI_COMMAND,
            value,
        );
    }

    /// Point the memory window at `address`'s 32 KiB and return where it
    /// appears in the register window (Section 9, "Standard Mode", p. 180).
    fn window(&self, address: u32) -> usize {
        self.config_write(PCI_MEMORY_BASE, address & !(MEMORY_WINDOW_SIZE - 1));
        MEMORY_WINDOW + (address & (MEMORY_WINDOW_SIZE - 1)) as usize
    }

    fn mem_read(&self, address: u32) -> u32 {
        let at = self.window(address);
        self.read32(at)
    }

    fn mem_write(&self, address: u32, value: u32) {
        let at = self.window(address);
        self.write32(at, value);
    }

    /// Map BAR0 and select the register access a little-endian host uses:
    /// endian word swap, indirect access and PCI State writes, interrupts
    /// masked (Section 7, "Device Reset Procedure", step 4, p. 147).
    fn map(device: Device) -> Result<(Self, u32, u16), &'static str> {
        let bar = device.get_mmio_bar().ok_or("no memory BAR")?;
        let regs = crate::memory::map_mmio(bar.address, bar.size as usize)?;
        let phy = PHY_ADDRESS_PORT_0 + device.function;
        let function = Self { device, regs, phy };
        let host_control = function.config_read(PCI_MISC_HOST_CONTROL);
        let command = function.command();
        function.set_host_control();
        function.set_command(command | PCI_COMMAND_MEMORY);
        Ok((function, host_control, command))
    }

    /// Put back what `map` changed, for a function this driver does not attach.
    fn release(&self, host_control: u32, command: u16) {
        self.config_write(PCI_MISC_HOST_CONTROL, host_control & 0xffff);
        self.set_command(command);
    }

    fn set_host_control(&self) {
        self.config_write(
            PCI_MISC_HOST_CONTROL,
            MHC_ENDIAN_WORD_SWAP | MHC_INDIRECT_ACCESS | MHC_PCI_STATE_RW | MHC_MASK_INTERRUPT,
        );
    }

    /// The guide's Device Reset Procedure (Section 7, p. 147). Returns how long
    /// the bootcode took to answer the mailbox.
    fn reset(&self) -> Result<u64, &'static str> {
        // 1. Tell the bootcode this is a driver-initiated warm reset.
        self.mem_write(NIC_FIRMWARE_MAILBOX, T3_MAGIC_NUMBER);
        // 2. The core-clock reset clears the command register's memory enable.
        let command = self.command();
        // 3. Clear the fast boot program counter; enable the memory arbiter.
        self.write32(FAST_BOOT_PC, 0);
        self.set_bits(MEMORY_ARBITER_MODE, MODE_ENABLE);
        // 4. Host control, as before.
        self.set_host_control();
        // 5. Reset the core clocks, sparing the PCI Express block.
        self.set_bits(MISC_CONFIG, MISC_CONFIG_KEEP_PCIE | MISC_CONFIG_GRC_RESET);
        // 6. The reset cannot be polled: wait at least 1 ms.
        delay_us(2_000);
        // 7. Memory space decode and bus mastering.
        self.set_command(command | PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER);
        // 8. The memory arbiter again.
        self.set_bits(MEMORY_ARBITER_MODE, MODE_ENABLE);
        // 9. Host control again.
        self.set_host_control();
        // 10. Swap frame data and descriptors for a little-endian host
        //     (Section 9, "Endian Control", pp. 194-203): frames arrive in wire
        //     order, and descriptors and the status block in the 32-bit word
        //     order of the guide's tables (Table 67, p. 202). The management
        //     pass-through data swaps a little-endian host needs as well
        //     (Mode Control, bits 7:6, p. 473).
        let mode = self.read32(MODE_CONTROL) & !MODE_BYTE_SWAP_BD;
        self.write32(
            MODE_CONTROL,
            mode | MODE_WORD_SWAP_DATA
                | MODE_BYTE_SWAP_DATA
                | MODE_WORD_SWAP_BD
                | MODE_WORD_SWAP_B2HRX
                | MODE_BYTE_SWAP_B2HRX,
        );
        // 11. Wait for the bootcode's answer: the one's complement of the magic.
        let start = now_ms();
        loop {
            if self.mem_read(NIC_FIRMWARE_MAILBOX) == !T3_MAGIC_NUMBER {
                return Ok(now_ms() - start);
            }
            if now_ms() - start > BOOTCODE_TIMEOUT_MS {
                return Err("the bootcode did not answer the reset mailbox within 10 s");
            }
            delay_us(100);
        }
    }

    /// Stop the function: a reset stops its DMA engines, its MAC, and its
    /// interrupts, and the bootcode's answer says that it was carried out. Without
    /// that the function may run on, though it is told not to use the bus.
    fn stop(&self) -> Result<(), &'static str> {
        let stopped = self.reset();
        self.set_command(self.command() & !PCI_COMMAND_BUS_MASTER);
        stopped.map(|_| ())
    }

    /// MAC address 0 as the bootcode loaded it from NVRAM (Section 6, "MAC
    /// Address Setup/Configuration", Table 36, p. 136).
    fn mac_address(&self) -> Result<[u8; 6], &'static str> {
        let high = self.read32(MAC_ADDRESS_0_HIGH);
        let low = self.read32(MAC_ADDRESS_0_HIGH + 4);
        let mac = [
            (high >> 8) as u8,
            high as u8,
            (low >> 24) as u8,
            (low >> 16) as u8,
            (low >> 8) as u8,
            low as u8,
        ];
        if mac == [0; 6] || mac[0] & 1 != 0 {
            return Err("MAC address 0 holds no unicast address");
        }
        Ok(mac)
    }

    /// The configuration the link resolved to: GMII at 1000 Mb/s, MII below,
    /// and half duplex where negotiated (Section 10, "Configuring the Ethernet
    /// Controller for GMII and MII Modes", p. 204). After initialization nothing
    /// else writes this register.
    fn set_link(&self, link: phy::Resolved) {
        let mut emac = self.read32(EMAC_MODE) & !(EMAC_MODE_PORT_MODE_MASK | EMAC_MODE_HALF_DUPLEX);
        emac |= if link.mbps == 1000 {
            EMAC_MODE_PORT_MODE_GMII
        } else {
            EMAC_MODE_PORT_MODE_MII
        };
        if !link.full_duplex {
            emac |= EMAC_MODE_HALF_DUPLEX;
        }
        self.write32(EMAC_MODE, emac);
    }
}

/// The rings and buffers of a port in host memory.
struct Memory {
    status: DmaPage,
    send_ring: DmaPage,
    std_ring: DmaPage,
    return_ring: DmaPage,
    rx_buffers: Vec<DmaPage>,
    tx_buffers: Vec<DmaPage>,
}

impl Memory {
    fn allocate() -> Result<Self, &'static str> {
        Ok(Self {
            status: DmaPage::allocate()?,
            send_ring: DmaPage::allocate()?,
            std_ring: DmaPage::allocate()?,
            return_ring: DmaPage::allocate()?,
            rx_buffers: DmaPage::several(RX_BUFFERS)?,
            tx_buffers: DmaPage::several(SEND_RING_ENTRIES as usize)?,
        })
    }
}

/// An attached port: its function, its rings and buffers, and the driver's ring
/// indices.
struct Port {
    f: Function,
    slot: usize,
    vector: u8,
    mac: [u8; 6],
    memory: hold::Held<Memory>,
    tx_reported: bool,
    rx_reported: bool,
    rx_irq_baseline: u64,
    send_producer: u32,
    std_producer: u32,
    return_consumer: u32,
    /// When the PHY was configured, and how. Neither before `start` has done so.
    phy_configured: Option<(u64, phy::Setup)>,
    negotiated_at_handoff: bool,
    /// The Receive BD Initiator Mode register before initialization set it.
    rbdi_at_init: u32,
    /// Return ring entries flagged in error, and the last one's error flags.
    rx_errored: u32,
    tx_ring_full: u64,
    /// The stack was told that the send ring has no room (`note_room`).
    full: bool,
    rx_last_error_flags: u32,
}

impl Port {
    /// Reset the function, and give it its rings. `start` has it run.
    fn attach(f: &Function, slot: usize) -> Result<Self, &'static str> {
        let asic = f.config_read(PCI_MISC_HOST_CONTROL) >> 16;
        let phy_id = f.phy_id()?;
        // Keep a positive handoff observation across the warm MAC reset.
        // If the optional sample fails, setup can still assess the live PHY.
        let negotiated_at_handoff = f.phy_negotiated_at_handoff().unwrap_or(false);
        let bootcode_ms = f.reset()?;
        // After the first step that fails, so that a port that never attaches fills no log.
        log::info!(
            "[bcm5720] found {} rev {} asic {:#06x} phy {:#010x} at address {}",
            f.bdf(),
            f.device.revision_id,
            asic,
            phy_id,
            f.phy
        );
        log::info!("[bcm5720] reset complete: the bootcode answered in {bootcode_ms} ms");
        let mac = f.mac_address()?;
        let memory = Memory::allocate()?;
        // The last that can fail: from here on the controller has the memory.
        let vector = crate::arch_impl::x86_64::msi::enable(&f.device, HANDLERS[slot], "bcm5720")?;

        let mut port = Self {
            f: f.clone(),
            slot,
            vector,
            mac,
            memory: hold::Held::new(memory),
            tx_reported: false,
            rx_reported: false,
            rx_irq_baseline: 0,
            send_producer: 0,
            std_producer: 0,
            return_consumer: 0,
            phy_configured: None,
            negotiated_at_handoff,
            rbdi_at_init: 0,
            rx_errored: 0,
            tx_ring_full: 0,
            full: false,
            rx_last_error_flags: 0,
        };
        port.initialize();
        Ok(port)
    }

    /// Stop a port that is not in service. Its memory is given back when the
    /// controller confirms that, and stays taken for good when it does not.
    fn stop(self) {
        SLOTS[self.slot].irq_regs.store(0, Ordering::Release);
        let stopped = self.f.stop();
        if let Err(error) = stopped {
            log::warn!("[bcm5720] {}: not stopped, and its memory stays taken: {error}", self.f.bdf());
        }
        self.memory.end(stopped.is_ok());
    }

    /// Configure the PHY and let the port receive. After a failure it can be called
    /// again.
    fn start(&mut self) -> Result<(), &'static str> {
        if self.phy_configured.is_some() {
            return Ok(());
        }
        let setup = self.f.phy_configure(self.negotiated_at_handoff)?;
        self.phy_configured = Some((now_ms(), setup));
        self.post_receive_buffers();
        SLOTS[self.slot].irq_regs.store(self.f.regs, Ordering::Release);
        self.enable_interrupts();
        log::info!(
            "[bcm5720] {}: MSI vector {:#x}; send ring {}, standard receive ring {}, return ring {}; receive BD initiator found {:#x}; PHY configured",
            self.f.bdf(),
            self.vector,
            SEND_RING_ENTRIES,
            STD_RING_ENTRIES,
            RETURN_RING_ENTRIES,
            self.rbdi_at_init
        );
        Ok(())
    }

    /// The guide's Initialization Procedure (Section 7, pp. 140-147), step by
    /// step, for one host send ring, one standard producer ring and return
    /// ring 0. Steps 1 (the reset) and 72 (the PHY) run around it.
    fn initialize(&mut self) {
        let f = &self.f;
        // 2. Errata bug-fix bits: the guide defers to the family errata
        //    documents (5720-ES10X-R), which are not public; this driver sets
        //    no errata bits.
        // 3. Tagged status mode stays off.
        // 4. The status block page was zeroed when it was allocated.
        // 5-6. The DMA write watermark from the PCI Express maximum payload
        //      size, and 64-byte cache alignment for DMA writes.
        let mut dma = f.config_read(PCI_DMA_RW_CONTROL)
            & !(DMA_RW_WRITE_WATERMARK_MASK | DMA_RW_CACHE_ALIGNMENT_MASK);
        let watermark = if self.max_payload_bytes() <= 128 {
            DMA_RW_WRITE_WATERMARK_128
        } else {
            DMA_RW_WRITE_WATERMARK_256
        };
        dma |= watermark << DMA_RW_WRITE_WATERMARK_SHIFT;
        f.config_write(PCI_DMA_RW_CONTROL, dma);
        // 7. Byte swapping for big-endian hosts only. 8-9. Host-based send
        //    BDs; the host stack is ready.
        f.set_bits(MODE_CONTROL, MODE_HOST_SEND_BDS | MODE_HOST_STACK_UP);
        // 10. No checksum offload is used.
        // 11-12. Mbuf watermarks, and frames received past the low watermark.
        f.write32(MAC_RX_MBUF_LOW_WATERMARK, 0x2a);
        f.write32(MBUF_HIGH_WATERMARK, 0xa0);
        f.write32(
            LOW_WATERMARK_MAX_RX_FRAMES,
            (f.read32(LOW_WATERMARK_MAX_RX_FRAMES) & !0xffff) | 1,
        );
        // 13. The buffer manager.
        f.set_bits(BUFFER_MANAGER_MODE, MODE_ENABLE | MODE_ATTN_ENABLE);
        // 14. Standard ring replenish threshold.
        f.write32(STD_RING_REPLENISH_THRESHOLD, 0x19);
        // 15-16. The standard producer ring's control block; its NIC address
        //        keeps its default on this family. The jumbo ring is not used.
        f.write32(STD_RING_RCB + RCB_HOST_HIGH as usize, self.memory.std_ring.high());
        f.write32(STD_RING_RCB + RCB_HOST_LOW as usize, self.memory.std_ring.low());
        f.write32(
            STD_RING_RCB + RCB_LENGTH_FLAGS as usize,
            (STD_RING_ENTRIES << RCB_MAX_LEN_SHIFT) | (RX_BUFFER_SIZE << RCB_MAX_FRAME_SHIFT),
        );
        f.write32(
            JUMBO_RING_RCB + RCB_LENGTH_FLAGS as usize,
            RCB_FLAG_RING_DISABLED,
        );
        // 17. The standard producer index starts at 0.
        f.write32(MBOX_STD_PRODUCER, 0);
        // 18. Standard ring replenish watermark.
        f.write32(STD_RING_REPLENISH_WATERMARK, 0x20);
        // 19. The send producer index starts at 0, and the host send ring's
        //     control block in internal memory (Section 6, "Ring Control
        //     Block" and "Host-Based Send Ring", pp. 108-109); the other send rings
        //     are disabled.
        f.write32(MBOX_SEND_PRODUCER, 0);
        f.mem_write(NIC_SEND_RCB + RCB_HOST_HIGH, self.memory.send_ring.high());
        f.mem_write(NIC_SEND_RCB + RCB_HOST_LOW, self.memory.send_ring.low());
        f.mem_write(
            NIC_SEND_RCB + RCB_LENGTH_FLAGS,
            SEND_RING_ENTRIES << RCB_MAX_LEN_SHIFT,
        );
        f.mem_write(NIC_SEND_RCB + RCB_NIC_ADDRESS, NIC_SEND_BD_STAGING);
        for ring in 1..SEND_RINGS {
            f.mem_write(
                NIC_SEND_RCB + ring * 0x10 + RCB_LENGTH_FLAGS,
                RCB_FLAG_RING_DISABLED,
            );
        }
        // 20. Disable the unused return rings. 21. Return ring 0.
        for ring in 1..RETURN_RINGS {
            f.mem_write(
                NIC_RETURN_RCB + ring * 0x10 + RCB_LENGTH_FLAGS,
                RCB_FLAG_RING_DISABLED,
            );
        }
        f.mem_write(NIC_RETURN_RCB + RCB_HOST_HIGH, self.memory.return_ring.high());
        f.mem_write(NIC_RETURN_RCB + RCB_HOST_LOW, self.memory.return_ring.low());
        f.mem_write(
            NIC_RETURN_RCB + RCB_LENGTH_FLAGS,
            RETURN_RING_ENTRIES << RCB_MAX_LEN_SHIFT,
        );
        f.mem_write(NIC_RETURN_RCB + RCB_NIC_ADDRESS, 0);
        // 22. The standard producer mailbox, cleared.
        f.write32(MBOX_STD_PRODUCER, 0);
        // 23. MAC address registers 0-3 hold the port's address (p. 136).
        let mac = self.mac;
        for index in 0..MAC_ADDRESSES {
            let at = MAC_ADDRESS_0_HIGH + index * 8;
            f.write32(at, (u32::from(mac[0]) << 8) | u32::from(mac[1]));
            f.write32(at + 4, u32::from_be_bytes([mac[2], mac[3], mac[4], mac[5]]));
        }
        // 24. The transmit backoff seed.
        let seed = mac.iter().map(|&octet| u32::from(octet)).sum::<u32>() & 0x3ff;
        f.write32(TX_RANDOM_BACKOFF, seed);
        // 25. The largest frame accepted.
        f.write32(RX_MTU, RX_MTU_BYTES);
        // 26. Inter-packet gap and slot time.
        f.write32(
            TX_MAC_LENGTHS,
            (f.read32(TX_MAC_LENGTHS) & !0xffff) | TX_MAC_LENGTHS_INIT,
        );
        // 27. Frames no rule matches go to class 1.
        f.write32(RX_RULES_CONFIG, RX_RULES_DEFAULT_CLASS_1);
        // 28-30. Receive lists and their statistics.
        f.write32(RX_LIST_PLACEMENT_CONFIG, RX_LIST_PLACEMENT_CONFIG_INIT);
        f.write32(RX_LIST_PLACEMENT_STATS_MASK, 0x7b_ffff);
        f.write32(RX_LIST_PLACEMENT_STATS_CONTROL, 1);
        // 31-32. Send statistics.
        f.write32(SEND_DATA_INITIATOR_STATS_MASK, 0xff_ffff);
        f.write32(SEND_DATA_INITIATOR_STATS_CONTROL, SDI_STATS_ENABLE_FASTER);
        // 33-34. Stop host coalescing, then wait up to 20 ms for it to stop.
        f.write32(HC_MODE, 0);
        for _ in 0..200 {
            if f.read32(HC_MODE) == 0 {
                break;
            }
            delay_us(100);
        }
        // 35-37. Coalescing ticks and frame counts. The guide's step 37 names
        //        0x3c20 and 0x3c24; the register definitions place the
        //        during-interrupt counts at 0x3c18 and 0x3c1c (pp. 421-422).
        f.write32(HC_RX_TICKS, 0x48);
        f.write32(HC_TX_TICKS, 0x14);
        f.write32(HC_RX_MAX_FRAMES, 0x05);
        f.write32(HC_TX_MAX_FRAMES, 0x35);
        f.write32(HC_RX_MAX_FRAMES_DURING_INT, 0x05);
        f.write32(HC_TX_MAX_FRAMES_DURING_INT, 0x05);
        // 38. Where the status block goes.
        f.write32(HC_STATUS_BLOCK_HIGH, self.memory.status.high());
        f.write32(HC_STATUS_BLOCK_LOW, self.memory.status.low());
        // 39. Host coalescing on. The low three bits of the MSI data come from
        //     Host Coalescing Mode bits 6:4 (Section 11, "MSI", p. 240), so
        //     they carry the vector's own.
        f.write32(
            HC_MODE,
            MODE_ENABLE | (u32::from(self.vector & 0b111) << HC_MODE_MSI_BITS_SHIFT),
        );
        // 40-41. Receive BD completion and receive list placement.
        f.write32(RX_BD_COMPLETION_MODE, MODE_ENABLE | MODE_ATTN_ENABLE);
        f.write32(RX_LIST_PLACEMENT_MODE, MODE_ENABLE);
        // 42-43. DMA engines and statistics, GMII until the link resolves,
        //        keeping the management firmware's EMAC paths.
        let emac = (f.read32(EMAC_MODE) & !(EMAC_MODE_PORT_MODE_MASK | EMAC_MODE_HALF_DUPLEX))
            | EMAC_MODE_PORT_MODE_GMII;
        f.write32(
            EMAC_MODE,
            emac | EMAC_MODE_ENABLE_FHDE
                | EMAC_MODE_ENABLE_RDE
                | EMAC_MODE_ENABLE_TDE
                | EMAC_MODE_CLEAR_TX_STATS
                | EMAC_MODE_ENABLE_TX_STATS
                | EMAC_MODE_CLEAR_RX_STATS
                | EMAC_MODE_ENABLE_RX_STATS,
        );
        // 44-46. Interrupt on attention.
        delay_us(40);
        f.set_bits(MISC_LOCAL_CONTROL, MLC_INTERRUPT_ON_ATTENTION);
        delay_us(100);
        // 47-49. Write DMA, with the status block sent before the interrupt.
        f.write32(
            WRITE_DMA_MODE,
            MODE_ENABLE | DMA_MODE_ATTENTIONS | WRITE_DMA_STATUS_BEFORE_INTERRUPT,
        );
        delay_us(40);
        // 50. Limit BD fetches to 256 bytes.
        f.set_bits(READ_DMA_RESERVED_CONTROL, READ_DMA_FIFO_OVERRUN_FIX);
        // 51-54. Read DMA, multiple outstanding reads, 4 KiB LSO bursts.
        let read_dma = f.read32(READ_DMA_MODE) & !READ_DMA_DISABLE_MULTIPLE_OUTSTANDING;
        f.write32(READ_DMA_MODE, read_dma | MODE_ENABLE | DMA_MODE_ATTENTIONS);
        delay_us(40);
        let read_dma = f.read32(READ_DMA_MODE) & !READ_DMA_DISABLE_MULTIPLE_OUTSTANDING;
        f.write32(READ_DMA_MODE, read_dma | READ_DMA_LSO_BURST_4K);
        // 55. 4 KiB bursts for standard frames.
        f.set_bits(READ_DMA_CORRUPTION_CONTROL, READ_DMA_NON_LSO_BURST_4K);
        // 56-62. The remaining receive and send blocks. The receive BD
        //        initiator, which the procedure leaves at its reset value, is
        //        enabled explicitly, its value as found recorded first.
        self.rbdi_at_init = f.read32(RX_BD_INITIATOR_MODE);
        f.set_bits(RX_BD_INITIATOR_MODE, MODE_ENABLE);
        f.write32(RX_DATA_COMPLETION_MODE, MODE_ENABLE | MODE_ATTN_ENABLE);
        f.write32(SEND_DATA_COMPLETION_MODE, MODE_ENABLE);
        f.write32(SEND_BD_COMPLETION_MODE, MODE_ENABLE | MODE_ATTN_ENABLE);
        f.write32(
            RX_DATA_BD_INITIATOR_MODE,
            MODE_ENABLE | RDI_MODE_ILLEGAL_RETURN_RING_SIZE,
        );
        f.write32(SEND_DATA_INITIATOR_MODE, MODE_ENABLE);
        f.write32(SEND_BD_INITIATOR_MODE, MODE_ENABLE | MODE_ATTN_ENABLE);
        f.write32(SEND_BD_SELECTOR_MODE, MODE_ENABLE | MODE_ATTN_ENABLE);
        // 63-64. The transmit MAC, keeping its management arbitration.
        f.set_bits(
            TX_MAC_MODE,
            TX_MAC_MODE_ENABLE | TX_MAC_MODE_MBUF_LOCKUP_FIX,
        );
        delay_us(100);
        // 65-66. The receive MAC.
        f.set_bits(RX_MAC_MODE, RX_MAC_MODE_ENABLE);
        delay_us(10);
        // 67. LEDs.
        f.write32(LED_CONTROL, LED_CONTROL_INIT);
        // 68-69. A link attention, and link state from the PHY's link signal
        //        rather than auto-polling (Section 10, "Configuring How MAC
        //        Detects Link Up/Down", p. 204).
        f.write32(MI_STATUS, MI_STATUS_LINK);
        f.write32(MI_MODE, f.read32(MI_MODE) & !MI_MODE_PORT_POLLING);
        // 70. Done at step 12. 71. Power state D0.
        self.set_d0();
        // 73. Multicast filters: the hash registers set to ones while the
        //     interface's list (SIOCADDMULTI) has a group, else left at their
        //     reset zeros (p. 137).
        self.write_receive_filter();
        // MSI with untagged status (the MSI Mode register's note, p. 470).
        f.set_bits(MSI_MODE, MODE_ENABLE | MSI_MODE_SINGLE_SHOT_DISABLE);
    }

    /// The PCI Express maximum payload size, from Device Control bits 7:5.
    fn max_payload_bytes(&self) -> u32 {
        let Some(express) = self.f.device.find_capability(PCI_CAP_EXPRESS) else {
            return 128;
        };
        let control = self.f.config_read(express + 8);
        128 << ((control >> 5) & 0b111)
    }

    /// Step 71: the power management control/status register's state field
    /// to D0 (PCI Bus Power Management Interface).
    fn set_d0(&self) {
        if let Some(pm) = self.f.device.find_capability(PCI_CAP_POWER_MANAGEMENT) {
            let control = self.f.config_read(pm + 4);
            if control & 0b11 != 0 {
                self.f.config_write(pm + 4, control & !0b11);
            }
        }
    }

    /// Step 74: clear and unmask the host interrupt, and write 0 to interrupt
    /// mailbox 0.
    fn enable_interrupts(&self) {
        let control = self.f.config_read(PCI_MISC_HOST_CONTROL) & 0xffff;
        self.f.config_write(
            PCI_MISC_HOST_CONTROL,
            (control & !MHC_MASK_INTERRUPT) | MHC_CLEAR_INTERRUPT,
        );
        self.f.write32(MBOX_INTERRUPT_0, 0);
    }

    /// Write standard ring entry `slot` to describe receive buffer `buffer`
    /// (Section 4, Table 11, p. 79, in the word order of Table 67).
    fn describe_receive_buffer(&self, slot: u32, buffer: usize) {
        let page = &self.memory.rx_buffers[buffer];
        let base = slot as usize * RX_BD_WORDS;
        self.memory.std_ring.set_word(base, page.high());
        self.memory.std_ring.set_word(base + 1, page.low());
        self.memory.std_ring
            .set_word(base + 2, ((buffer as u32) << 16) | RX_BUFFER_SIZE);
        self.memory.std_ring.set_word(base + 3, 0);
        self.memory.std_ring.set_word(base + 4, 0);
        self.memory.std_ring.set_word(base + 5, 0);
        self.memory.std_ring.set_word(base + 6, 0);
        self.memory.std_ring.set_word(base + 7, buffer as u32);
    }

    fn post_receive_buffers(&mut self) {
        for buffer in 0..RX_BUFFERS {
            self.describe_receive_buffer(buffer as u32, buffer);
        }
        self.std_producer = RX_BUFFERS as u32;
        fence(Ordering::SeqCst);
        self.f.write32(MBOX_STD_PRODUCER, self.std_producer);
    }

    /// Queue one frame on the send ring (Section 4, Table 8, p. 76, in the word
    /// order of Table 67) and ring the producer mailbox. The descriptor asks
    /// for an immediate status block update.
    fn send(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        if frame.is_empty() || frame.len() > PAGE {
            return Err("frame length out of range");
        }
        let next = (self.send_producer + 1) % SEND_RING_ENTRIES;
        // Section 4, p. 71: keep one entry empty. A consumer advance is the
        // only permission to reuse the corresponding DMA buffer.
        if next == self.send_consumer() {
            self.tx_ring_full += 1;
            return Err("send ring full");
        }
        let tx_buffer = &self.memory.tx_buffers[self.send_producer as usize];
        // SAFETY: this slot's page is no longer owned by the controller.
        unsafe {
            core::ptr::copy_nonoverlapping(
                frame.as_ptr(),
                tx_buffer.virt as *mut u8,
                frame.len(),
            );
        }
        let base = self.send_producer as usize * SEND_BD_WORDS;
        self.memory.send_ring.set_word(base, tx_buffer.high());
        self.memory.send_ring.set_word(base + 1, tx_buffer.low());
        self.memory.send_ring.set_word(
            base + 2,
            ((frame.len() as u32) << 16) | SEND_BD_PACKET_END | SEND_BD_COAL_NOW,
        );
        self.memory.send_ring.set_word(base + 3, 0);
        self.send_producer = (self.send_producer + 1) % SEND_RING_ENTRIES;
        fence(Ordering::SeqCst);
        self.f.write32(MBOX_SEND_PRODUCER, self.send_producer);
        self.note_room();
        Ok(())
    }

    /// Tell the stack when the last free entry of the send ring is taken, and when
    /// `SEND_ROOM` are free again. Each frame that leaves interrupts, so the receive
    /// drain gets here for it.
    fn note_room(&mut self) {
        let taken = (self.send_producer + SEND_RING_ENTRIES - self.send_consumer()) % SEND_RING_ENTRIES;
        let free = SEND_RING_ENTRIES - 1 - taken;
        let full = if self.full { free < SEND_ROOM } else { free == 0 };
        if core::mem::replace(&mut self.full, full) != full {
            ports::note_full(ports::Card::Bcm5720(self.slot as u8), full);
        }
    }

    /// The send consumer index from the status block (Section 4, Table 14,
    /// p. 84: word 4, bits 31:16).
    fn send_consumer(&self) -> u32 {
        self.memory.status.word(4) >> 16
    }

    /// One bounded return-ring drain (guide Section 11, pp. 231-234).
    /// Packet delivery happens after releasing the port lock, so replies can TX.
    fn receive(&mut self, output: &mut [u8]) -> Option<usize> {
        self.drain(output, true)
    }

    fn drain(&mut self, output: &mut [u8], report: bool) -> Option<usize> {
        self.f.write32(MBOX_INTERRUPT_0, 1);
        self.memory.status.set_word(0, self.memory.status.word(0) & !STATUS_WORD_UPDATED);
        fence(Ordering::SeqCst);
        self.note_room();
        if report && !self.tx_reported && self.send_consumer() != 0
            && self.f.read32(STAT_OUT_BROADCAST) != 0 {
            self.tx_reported = true;
            static SENT: crate::log_notice::Node = crate::log_notice::Node::new();
            SENT.post_again("[bcm5720] frame sent: controller consumed and MAC counted the broadcast");
        }
        for _ in 0..RETURN_RING_ENTRIES {
            let produced = self.memory.status.word(4) & 0xffff;
            fence(Ordering::Acquire);
            if self.return_consumer == produced % RETURN_RING_ENTRIES {
                self.f.write32(MBOX_INTERRUPT_0, 0);
                let _ = self.f.read32(MBOX_INTERRUPT_0);
                // A status update concurrent with rearm must schedule a drain
                // even if its interrupt was cleared by the mailbox write.
                if self.memory.status.word(0) & STATUS_WORD_UPDATED != 0 {
                    crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::NetRx);
                }
                return None;
            }
            let base = self.return_consumer as usize * RX_BD_WORDS;
            let buffer = (self.memory.return_ring.word(base + 2) >> 16) as usize;
            let length = (self.memory.return_ring.word(base + 2) & 0xffff) as usize;
            let flags = self.memory.return_ring.word(base + 3) & 0xffff;
            self.return_consumer = (self.return_consumer + 1) % RETURN_RING_ENTRIES;
            if buffer >= RX_BUFFERS {
                self.rx_errored += 1;
                fence(Ordering::SeqCst);
                self.f.write32(MBOX_RETURN_0_CONSUMER, self.return_consumer);
                continue;
            }
            let good = flags & RX_BD_FRAME_HAS_ERROR == 0
                && flags & RX_BD_PACKET_END != 0
                && length >= 4 && length <= RX_BUFFER_SIZE as usize
                && length - 4 <= output.len();
            if good {
                // Receive length includes Ethernet FCS (guide Section 4,
                // Table 11); it is not part of the network-layer packet.
                // SAFETY: the checked length fits the DMA buffer and output; the ring
                // descriptor owns this buffer until it is reposted below.
                unsafe { core::ptr::copy_nonoverlapping(
                    self.memory.rx_buffers[buffer].virt as *const u8,
                    output.as_mut_ptr(), length - 4); }
            } else {
                self.rx_errored += 1;
                self.rx_last_error_flags = self.memory.return_ring.word(base + 5);
            }
            self.describe_receive_buffer(self.std_producer, buffer);
            self.std_producer = (self.std_producer + 1) % STD_RING_ENTRIES;
            fence(Ordering::SeqCst);
            self.f.write32(MBOX_RETURN_0_CONSUMER, self.return_consumer);
            self.f.write32(MBOX_STD_PRODUCER, self.std_producer);
            if good {
                if report && !self.rx_reported && self.tx_reported
                    && self.interrupts() > self.rx_irq_baseline {
                    self.rx_reported = true;
                    static RECEIVED: crate::log_notice::Node = crate::log_notice::Node::new();
                    RECEIVED.post_again("[bcm5720] first frame received");
                }
                return Some(length - 4);
            }
        }
        crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::NetRx);
        None
    }

    fn interrupts(&self) -> u64 {
        SLOTS[self.slot].interrupts.load(Ordering::Acquire)
    }

    /// Ones in the four hash registers pass any multicast group; zeros pass no
    /// group (Section 6, "Setup multicast filters", p. 137). The stack's own
    /// list then decides what it keeps, so no hash of each group is needed.
    fn write_receive_filter(&self) {
        let slot = &SLOTS[self.slot];
        let value = if slot.all_multicast.load(Ordering::Acquire) { u32::MAX } else { 0 };
        for register in 0..MAC_HASH_REGISTERS {
            self.f.write32(MAC_HASH_0 + 4 * register, value);
        }
        let mode = self.f.read32(RX_MAC_MODE) & !RX_MAC_MODE_PROMISCUOUS;
        let promiscuous = if slot.promiscuous.load(Ordering::Acquire) { RX_MAC_MODE_PROMISCUOUS } else { 0 };
        self.f.write32(RX_MAC_MODE, mode | promiscuous);
    }

    /// From the port's thread, whose carrier is unsettled afterwards.
    fn report_failure(slot: usize, f: &Function, reason: &str) {
        let phy = {
            let _one = MDIO.lock();
            f.phy_status()
        };
        // Take the snapshot under the port and bottom-half guards.
        // Release both guards before using the logger.
        let snapshot = with_port(slot, |port| (
            port.interrupts(),
            port.memory.status.word(0), port.memory.status.word(4), port.f.read32(MBOX_INTERRUPT_0),
            port.memory.status.word(4) & 0xffff, port.return_consumer,
            port.std_producer, port.rx_errored, port.rx_last_error_flags,
            port.f.read32(STAT_IN_OCTETS), port.f.read32(STAT_IN_DISCARDS),
            port.f.read32(RX_BD_INITIATOR_MODE), port.f.read32(RX_MAC_MODE),
        ));
        if let Some((irqs, status, indices, mailbox, return_producer, consumer, producer, errors, flags,
                     octets, discards, rbdi, rx_mode)) = snapshot {
            log::warn!("[bcm5720] {reason} failure: slot={slot} MSI={irqs} status={status:#x} indices={indices:#x} mailbox={mailbox:#x} return_producer={return_producer} return={consumer} posted={producer} errors={errors} flags={flags:#x} rx_octets={octets} discards={discards} rbdi={rbdi:#x} rx_mode={rx_mode:#x} phy={phy:x?}");
        }
    }

    /// Wait `ms` before the port is in service. What an administrator asks of its
    /// DHCP client stands when the cable comes.
    fn wait(interface: Link, mac: [u8; 6], ms: u64) {
        let end = now_ms() + ms;
        loop {
            dhcp::maintain(interface, mac, false);
            let left = end.saturating_sub(now_ms());
            if left == 0 {
                return;
            }
            sleep_ms(left.min(1000));
        }
    }

    /// The port of `waiting`, started. A step that fails is tried a few times again,
    /// less and less often: the port is an interface, which a passing failure must not
    /// leave without a driver. After that the card is left alone, and this only
    /// answers what an administrator asks of the DHCP client.
    fn started(mut waiting: Waiting, slot: usize, interface: Link, mac: [u8; 6]) -> Self {
        let mut failures = 0;
        loop {
            let attached = match waiting {
                Waiting::Attached(port) => Ok(port),
                Waiting::Found(function) => Self::attach(&function, slot).map_err(|error| (function, error)),
            };
            let error;
            (waiting, error) = match attached {
                Ok(mut port) => match port.start() {
                    Ok(()) => return port,
                    Err(error) => (Waiting::Attached(port), error),
                },
                Err((function, error)) => (Waiting::Found(function), error),
            };
            failures += 1;
            let Some(again) = hold::next_try(failures) else {
                log::warn!("[bcm5720] port {slot}: not attached in {failures} tries, and left alone until the next start: {error}");
                waiting.stop();
                loop {
                    Self::wait(interface, mac, LINK_TIMEOUT_MS);
                }
            };
            Self::wait(interface, mac, again);
        }
    }

    /// The speed that the link has, by negotiation or as it is set without.
    fn resolved(mut f: &Function, interface: Link) -> Result<Option<phy::Resolved>, &'static str> {
        let _one = MDIO.lock();
        let set = ports::set_speed(interface, &mut f)?;
        f.phy_resolved(set.map(|(mbps, full_duplex)| phy::Resolved { mbps, full_duplex }))
    }

    /// Wait for the first link. A port without a cable has none, maybe for good,
    /// and then asks once a second.
    fn first_link(&self, interface: Link) -> phy::Resolved {
        let bdf = self.f.bdf();
        let (configured_ms, setup) = self.phy_configured.as_ref().map_or((0, None), |(at, setup)| (*at, Some(setup)));
        let mut waited = false;
        let mut failures = 0;
        loop {
            let resolved = Self::resolved(&self.f, interface);
            match resolved {
                Ok(Some(link)) => return link,
                Ok(None) => {}
                Err(error) => {
                    failures += 1;
                    if carrier::tell(failures) {
                        log::warn!("[bcm5720] {bdf}: PHY unreadable while waiting for link, {failures} times: {error}");
                    }
                }
            }
            if !waited && now_ms() - configured_ms > LINK_TIMEOUT_MS {
                waited = true;
                let _one = MDIO.lock();
                let control = self.f.phy_read(MII_BMCR);
                let latched_status = self.f.phy_read(MII_BMSR);
                let current_status = self.f.phy_read(MII_BMSR);
                let auxiliary = self.f.phy_read(MII_AUX_STATUS);
                log::info!(
                    "[bcm5720] {bdf}: no link {LINK_TIMEOUT_MS} ms after PHY configuration, and still looking: setup={setup:?} handoff={} BMCR={control:04x?} BMSR={latched_status:04x?}/{current_status:04x?} AUX={auxiliary:04x?}",
                    self.negotiated_at_handoff
                );
            }
            ports::tend(interface);
            Self::wait(interface, self.mac, if waited { 1000 } else { 20 });
        }
    }

    /// Bring the port of `slot` into service, and maintain its DHCP
    /// configuration.
    fn run(slot: usize) {
        let Some(waiting) = SLOTS[slot].waiting.lock().take() else { return };
        let (Some(interface), Some(mac)) = (ports::of(ports::Card::Bcm5720(slot as u8)), mac_address(slot)) else {
            log::warn!("[bcm5720] port {slot} is no interface, since the machine has too many");
            return waiting.stop();
        };
        let mut port = Self::started(waiting, slot, interface, mac);
        // The thread's own, for the PHY and for what follows its link.
        let f = port.f.clone();
        SLOTS[slot].function.call_once(|| f.clone());
        let first = port.first_link(interface);
        f.set_link(first);
        log::info!(
            "[bcm5720] link up {} Mb/s {} duplex, {} ms after PHY configuration, {}",
            first.mbps,
            if first.full_duplex { "full" } else { "half" },
            now_ms() - port.phy_configured.as_ref().map_or(0, |(at, _)| *at),
            f.bdf()
        );

        // Only production starts the tick census. Where it runs (no fw_cfg),
        // it reports the interrupt and SMP milestones' last stages once boot
        // is idle; this probe's lines follow them.
        #[cfg(not(feature = "testing"))]
        if !crate::drivers::fw_cfg::present() {
            let start = now_ms();
            while !crate::arch_impl::x86_64::tick_census::reported()
                && now_ms() - start < CENSUS_TIMEOUT_MS
            {
                sleep_ms(20);
            }
        }

        let _ = port.f.read32(STAT_OUT_BROADCAST);
        // Frames queued during link negotiation and the census already own
        // receive buffers, even when no interrupt has been recorded yet.
        // Return them before DHCP with runtime reporting disabled.
        let mut scratch = [0u8; RX_BUFFER_SIZE as usize];
        let mut recycled = 0;
        for _ in 0..RETURN_RING_ENTRIES {
            if port.drain(&mut scratch, false).is_none() { break; }
            recycled += 1;
        }
        port.rx_irq_baseline = port.interrupts();
        if recycled != 0 {
            log::info!("[bcm5720] {recycled} startup frames recycled, uncounted");
        }
        {
            let _guard = crate::net::net_lock_guard();
            let mut service = SLOTS[slot].port.lock();
            // What the interface asked for while the port waited for its link.
            port.write_receive_filter();
            *service = Some(port);
            SLOTS[slot].ready.store(true, Ordering::Release);
        }
        crate::net::register_net_softirq();
        crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::NetRx);
        ports::set_linked(interface, true);
        let mut carrier = carrier::Carrier::linked();
        let mut running = true;
        let mut unconfirmed = 0u64;
        let mut asked = false;
        let mut leased = false;
        let mut probe = None;
        let address = Address(interface);
        log::info!("[bcm5720] carrier up; address={address} down debounce={} successful samples", carrier::DOWN_SAMPLES);
        loop {
            let (sample, low) = Self::look(&f);
            let previous_failures = carrier.failures;
            carrier.sample(sample);
            if !matches!(sample, Ok(carrier::Sample::Up { dropped: false } | carrier::Sample::Down)) {
                ports::doubt(interface);
            }
            if SLOTS[slot].phy_read.swap(false, Ordering::AcqRel) {
                carrier.unsettle();
            }
            match sample {
                Err(error) => {
                    crate::tracing::providers::net_rx::BCM5720_PHY_READ_FAILED.increment();
                    if carrier::tell(carrier.failures) {
                        log::warn!("[bcm5720] carrier unknown: address={address} PHY read failed streak={} last-carrier={} error={error}",
                            carrier.failures, if carrier.up { "up" } else { "down" });
                    }
                }
                Ok(_) if previous_failures != 0 => {
                    log::info!("[bcm5720] PHY reads recovered after {previous_failures} failures; address={address}");
                }
                Ok(_) => {}
            }
            // A reading without a link that the next ones do not bear out.
            if let (Ok(carrier::Sample::Up { .. }), Some(low)) = (sample, low) {
                unconfirmed += 1;
                if carrier::tell(unconfirmed) {
                    log::warn!("[bcm5720] link reading not confirmed, {unconfirmed} times: address={address} the PHY's status {:x?}, the MAC's {:#x}; the link stays up",
                        low.phy, low.mac);
                }
            }
            if running && !carrier.up {
                running = false;
                log::warn!("[bcm5720] carrier down: address={address} after {} samples; readings {low:x?}", carrier::DOWN_SAMPLES);
            } else if carrier.unsettled() {
                // The link was away, maybe for a moment, and can have another speed.
                if let Ok(Some(link)) = Self::resolved(&f, interface) {
                    f.set_link(link);
                    carrier.settle();
                    if !core::mem::replace(&mut running, true) {
                        log::info!("[bcm5720] carrier up again: address={address} {} Mb/s {} duplex",
                            link.mbps, if link.full_duplex { "full" } else { "half" });
                    }
                }
            }
            // A bond has another port, so it hears of the first sample, whose readings
            // confirm each other; how long a drop is to last there is its `downdelay`.
            let monitor = crate::net::bond::monitor(interface);
            ports::set_linked(interface, running && (monitor.is_none() || sample != Ok(carrier::Sample::Down)));
            // A PHY that does not answer is asked once a turn, and not for more.
            if sample.is_ok() {
                ports::tend(interface);
            }
            // The bond's client asks for its ports. An administrator can have stopped this
            // one before the cable came.
            if !ports::is_bonded(interface) {
                dhcp::maintain(interface, mac, running);
            }
            let lease = dhcp::lease(interface);
            if !core::mem::replace(&mut asked, true) && lease.is_none() && !dhcp::held(interface) {
                log::warn!("[dhcp] no lease acquired; interface remains unconfigured");
                Self::report_failure(slot, &f, "DHCP");
                carrier.unsettle();
                // A switch can drop what is sent just after the link came up.
                dhcp::ask_at_once(interface);
                continue;
            }
            if let Some(lease) = lease.filter(|_| !leased) {
                leased = true;
                Self::report_lease(slot, interface, lease);
                probe = dns_probe::Probe::new(interface, lease);
                if probe.is_none() {
                    log::warn!("[bcm5720] the lease has no name server to ask");
                }
            }
            if let Some(works) = probe.as_mut().and_then(dns_probe::Probe::turn) {
                probe = None;
                if !works {
                    Self::report_failure(slot, &f, "connectivity");
                    carrier.unsettle();
                }
            }
            sleep_ms(monitor.unwrap_or(1000));
        }
    }

    /// Look at the link: a sample, and the first reading without a link.
    fn look(f: &Function) -> (Result<carrier::Sample, &'static str>, Option<Low>) {
        let mut low = None;
        let mut again = false;
        let sample = carrier::look(|| {
            if core::mem::replace(&mut again, true) {
                sleep_ms(carrier::CONFIRM_MS);
            }
            let status = {
                let _one = MDIO.lock();
                f.phy_status()?
            };
            if !status.link() && low.is_none() {
                low = Some(Low { phy: status, mac: f.read32(TX_MAC_STATUS) });
            }
            Ok(carrier::Reading { up: status.link(), dropped: status.dropped() })
        });
        (sample, low)
    }

    /// Say that the port has its first lease.
    fn report_lease(slot: usize, interface: Link, lease: dhcp::Lease) {
        log::info!("[bcm5720] reply received: DHCP server acknowledged the requested lease");
        log::info!("[dhcp] lease acquired");
        if let Some((interrupts, errors, flags)) =
            with_port(slot, |port| (port.interrupts(), port.rx_errored, port.rx_last_error_flags))
        {
            log::info!("[bcm5720] MSI interrupts {interrupts}, receive errors {errors}, last flags {flags:#x}");
        }
        match crate::net::arp::request(interface, &lease.gateway) {
            Ok(()) => log::info!("ARP request sent successfully"),
            Err(error) => log::warn!("[bcm5720] gateway ARP request failed: {error}"),
        }
    }
}

/// A reading without a link: the two readings of the PHY's status, and the MAC's
/// transmit status, whose Link Up bit follows the PHY's link signal (p. 204).
#[derive(Clone, Copy, Debug)]
struct Low {
    phy: phy::Status,
    mac: u32,
}

/// The address of an interface, in the log.
struct Address(Link);

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d] = dhcp::lease(self.0).map(|lease| lease.ip_addr).unwrap_or([0; 4]);
        write!(f, "{a}.{b}.{c}.{d}")
    }
}

pub struct ReceiveCounters {
    pub msi: u64,
    pub no_rx_bd: u32,
    pub in_discards: u32,
    pub in_errors: u32,
    pub bad_completions: u32,
    pub tx_ring_full: u64,
}

/// Cold procfs snapshot of the port of `slot`, once it is in service. Read only
/// the host receive list placement counters, outside the interrupt path.
pub fn receive_counters(slot: usize) -> Option<ReceiveCounters> {
    with_port(slot, |port| ReceiveCounters {
        msi: port.interrupts(),
        no_rx_bd: port.f.read32(STAT_NO_RX_BD),
        in_discards: port.f.read32(STAT_IN_DISCARDS),
        in_errors: port.f.read32(STAT_IN_ERRORS),
        bad_completions: port.rx_errored,
        tx_ring_full: port.tx_ring_full,
    })
}

/// The same of all ports in service, added up.
pub fn all_receive_counters() -> Option<ReceiveCounters> {
    (0..count()).filter_map(receive_counters).reduce(|sum, port| ReceiveCounters {
        msi: sum.msi + port.msi,
        no_rx_bd: sum.no_rx_bd.wrapping_add(port.no_rx_bd),
        in_discards: sum.in_discards.wrapping_add(port.in_discards),
        in_errors: sum.in_errors.wrapping_add(port.in_errors),
        bad_completions: sum.bad_completions.wrapping_add(port.bad_completions),
        tx_ring_full: sum.tx_ring_full + port.tx_ring_full,
    })
}

/// How many ports were found.
pub fn count() -> usize {
    SLOTS.iter().take_while(|slot| slot.mac.get().is_some()).count()
}

/// Receive multicast frames to any group, or to no group, and with
/// `promiscuous` every frame, on one port.
pub fn set_receive_filter(slot: usize, all: bool, promiscuous: bool) {
    SLOTS[slot].all_multicast.store(all, Ordering::Release);
    SLOTS[slot].promiscuous.store(promiscuous, Ordering::Release);
    with_port(slot, |port| port.write_receive_filter());
}

/// How many entries the rings for receiving and for sending have.
pub const RINGS: (u32, u32) = (STD_RING_ENTRIES, SEND_RING_ENTRIES);

impl mii::Registers for &Function {
    fn read(&mut self, register: u8) -> Result<u16, &'static str> {
        self.phy_read(register)
    }

    fn write(&mut self, register: u8, value: u16) -> Result<(), &'static str> {
        self.phy_write(register, value)
    }
}

/// Run `f` on the PHY, from when the port's thread has started the port. Thread context.
/// The thread reads the speed again afterwards. `ports::with_keeper` calls it, and the
/// thread alone reads the status beside that.
pub fn with_phy<R>(slot: usize, f: impl FnOnce(&mut dyn mii::Registers) -> R) -> Option<R> {
    let slot = SLOTS.get(slot)?;
    let mut function = slot.function.get()?;
    let _one = MDIO.lock();
    let done = f(&mut function);
    slot.phy_read.store(true, Ordering::Release);
    Some(done)
}

pub fn mac_address(slot: usize) -> Option<[u8; 6]> {
    SLOTS.get(slot)?.mac.get().copied()
}

pub fn transmit(slot: usize, frame: &[u8]) -> Result<(), &'static str> {
    if !SLOTS[slot].ready.load(Ordering::Acquire) { return Err("link not ready"); }
    with_port(slot, |port| port.send(frame)).unwrap_or(Err("no port"))
}

pub fn receive(slot: usize, output: &mut [u8]) -> Option<usize> {
    if !SLOTS[slot].ready.load(Ordering::Acquire) { return None; }
    with_port(slot, |port| port.receive(output)).flatten()
}

/// Find the BCM5720 functions, and attach the first whose PHY has link at
/// handoff. Called at driver initialization, interrupts off. Returns how many
/// ports there are.
pub fn init() -> usize {
    let mut attached = false;
    for device in pci::get_devices().into_iter().flatten().filter(|device| {
        device.vendor_id == BROADCOM_VENDOR_ID && device.device_id == BCM5720_DEVICE_ID
    }) {
        let number = count();
        let Some(slot) = SLOTS.get(number) else { break };
        let bdf = Bdf(device.bus, device.device, device.function);
        let (function, host_control, command) = match Function::map(device) {
            Ok(mapped) => mapped,
            Err(error) => {
                log::warn!("[bcm5720] {bdf}: not attached: {error}");
                continue;
            }
        };
        let mac = match function.mac_address() {
            Ok(mac) => mac,
            Err(error) => {
                function.release(host_control, command);
                log::warn!("[bcm5720] {bdf}: not attached: {error}");
                continue;
            }
        };
        slot.mac.call_once(|| mac);
        pci::claim(bdf.0, bdf.1, bdf.2, "bcm5720");
        let linked = function.phy_status().map(|status| status.link());
        let waiting = if !attached && linked == Ok(true) {
            // What fails here is tried again by the port's thread.
            match Port::attach(&function, number) {
                Ok(mut port) => {
                    if let Err(error) = port.start() {
                        log::warn!("[bcm5720] {bdf}: not started yet: {error}");
                    }
                    Waiting::Attached(port)
                }
                Err(error) => {
                    log::warn!("[bcm5720] {bdf}: not attached yet: {error}");
                    Waiting::Found(function)
                }
            }
        } else {
            log::info!("[bcm5720] {bdf}: link at handoff {linked:?}; its thread attaches it");
            Waiting::Found(function)
        };
        attached |= matches!(waiting, Waiting::Attached(_));
        *slot.waiting.lock() = Some(waiting);
    }
    count()
}

/// Start each port's link and DHCP maintenance thread. Called once the scheduler runs
/// and interrupts are enabled.
pub fn start_networking() {
    for (number, slot) in SLOTS.iter().enumerate().take(count()) {
        if slot.waiting.lock().is_none() {
            continue;
        }
        let started = hold::employ(
            || crate::task::kthread::kthread_run(move || Port::run(number), "kbcm5720").map(|_| ()),
            || slot.waiting.lock().take(),
            Waiting::stop,
        );
        if let Err(error) = started {
            log::warn!("[bcm5720] port {number}: network thread not started, so the port is stopped: {error:?}");
        }
    }
}
